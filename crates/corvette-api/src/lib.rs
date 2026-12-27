//! Opt-in, loopback-only HTTPS and authenticated RTSP transports for the NVR.
// The flat stats object exceeds the default macro depth.
#![recursion_limit = "256"]
mod accounts;
mod attributes;
pub use attributes::AttributeRequest;
mod auth;
mod catalog;
mod favorites;
mod home;
pub use home::HomeAssistant;
mod mqtt;
pub use mqtt::{MqttCamera, MqttSource};
mod objects;
mod playback;
mod privacy;
pub use objects::ObjectWriter;
pub use privacy::{Lease, Privacy};
mod rest;
pub mod restream;
pub use catalog::{Catalog, DecodeStats, HealthFeed};
mod identity;
mod limits;
mod live;
mod render;
mod sessions;
mod snapshots;
mod ui;
mod ws;

use axum::{Extension, Router};
use corvette_config::HttpsConfig;
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto,
    service::TowerToHyperService,
};
use identity::{Files, Identity};
use std::{net::Ipv4Addr, path::Path, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::{self, timeout},
};
use tokio_rustls::TlsAcceptor;

/// Bound before starting cameras. Dropping `serve` closes the listener and its tasks.
pub struct Https {
    app: Router,
    socket: TcpListener,
    files: Arc<Files>,
    identity: Identity,
}

impl Https {
    pub async fn bind(
        base: &Path,
        config: HttpsConfig,
        catalog: Arc<Catalog>,
    ) -> Result<Self, &'static str> {
        let address = (Ipv4Addr::LOCALHOST, config.port.get());
        let files = Arc::new(Files {
            base: base
                .canonicalize()
                .map_err(|_| "invalid configuration directory")?,
            config,
        });
        let identity = files
            .load(None)
            .await
            .ok()
            .flatten()
            .ok_or("invalid TLS identity")?;
        let socket = TcpListener::bind(address)
            .await
            .map_err(|_| "loopback bind failed")?;
        let source = files.clone();
        let users = tokio::task::spawn_blocking(move || {
            accounts::load(&source.base, &source.config, catalog)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("invalid account file")?;
        Ok(Self {
            app: auth::routes(users),
            socket,
            files,
            identity,
        })
    }

    pub async fn serve(mut self) -> ! {
        let mut clients = JoinSet::new();
        let mut renew = time::interval(Duration::from_millis(500));
        renew.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut failed = false;
        loop {
            tokio::select! {
                _ = renew.tick() => {
                    let update = self.files.load(Some(&self.identity)).await;
                    let warn = !failed;
                    failed = update.is_err();
                    match update {
                        Ok(Some(next)) => {
                            self.identity = next;
                            tracing::info!("HTTPS certificate reloaded");
                        }
                        Err(()) if warn => tracing::warn!("HTTPS renewal failed; keeping previous TLS identity"),
                        _ => {}
                    }
                }
                _ = clients.join_next(), if !clients.is_empty() => {}
                incoming = self.socket.accept(), if clients.len() < 32 => match incoming {
                    Ok((tcp, peer)) => {
                        let app = self.app.clone().layer(Extension(peer.ip()));
                        clients.spawn(connection(tcp, self.identity.acceptor.clone(), app));
                    }
                    Err(_) => time::sleep(Duration::from_millis(100)).await,
                }
            }
        }
    }
}

async fn connection(tcp: TcpStream, acceptor: TlsAcceptor, app: Router) {
    let Ok(Ok(tls)) = timeout(Duration::from_secs(5), acceptor.accept(tcp)).await else {
        return;
    };
    let mut http = auto::Builder::new(TokioExecutor::new());
    http.http2().max_concurrent_streams(16);
    let request =
        http.serve_connection_with_upgrades(TokioIo::new(tls), TowerToHyperService::new(app));
    let _ = timeout(Duration::from_secs(30), request).await;
}

#[cfg(test)]
#[allow(clippy::expect_used)]
fn test_tls(name: &str) -> (tokio_rustls::TlsAcceptor, String) {
    use tokio_rustls::rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivatePkcs8KeyDer};
    let pair = rcgen::generate_simple_self_signed(vec![name.into()]).expect("cert");
    let key = PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der());
    let server = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![pair.cert.der().clone()], key.into())
        .expect("identity");
    (
        tokio_rustls::TlsAcceptor::from(Arc::new(server)),
        pair.cert.pem(),
    )
}

#[cfg(test)]
const TEST_CAMERAS: &str = "https: {port: 9443, certificate: chain.pem, private_key: key.pem}
cameras:
  door: {streams: [{url: rtsp://camera.example.org/door, roles: [live]}]}
  yard: {streams: [{url: rtsp://camera.example.org/yard, roles: [live]}]}";
