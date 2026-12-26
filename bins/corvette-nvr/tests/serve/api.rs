use super::*;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::{Request, body::Bytes, client::conn::http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{Value, json};
use tokio_tungstenite::{
    WebSocketStream, client_async,
    tungstenite::{Message, client::IntoClientRequest},
};

const ORIGIN: &str = "https://localhost";
const VIEWER: &str = "separate viewer password";

type Ws = WebSocketStream<TlsStream<TcpStream>>;
struct Rest(http2::SendRequest<Full<Bytes>>);
impl Client {
    async fn rest(&self) -> Rest {
        let tls = connect_alpn(self.addr, &self.roots, &version::TLS13, b"h2").await;
        let (sender, conn) = http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
            .await
            .expect("h2");
        tokio::spawn(conn);
        Rest(sender)
    }
    async fn get(&self, path: &str, cookie: &str, status: u16) -> Value {
        let mut rest = self.rest().await;
        rest.get(path, cookie, status).await
    }
    async fn call(&self, method: &str, path: &str, cookie: &str, status: u16) -> Value {
        let mut rest = self.rest().await;
        rest.call(method, path, cookie, status).await
    }
    async fn socket(&self, cookie: &str, origin: &str) -> Result<Ws, u16> {
        self.upgrade(cookie, origin, "/ws").await
    }
    async fn upgrade(&self, cookie: &str, origin: &str, path: &str) -> Result<Ws, u16> {
        let tls = connect(self.addr, &self.roots, &version::TLS13).await;
        let mut req = format!("wss://localhost{path}")
            .into_client_request()
            .expect("ws request");
        for (k, v) in [("cookie", cookie), ("origin", origin)] {
            req.headers_mut().insert(k, v.parse().expect("header"));
        }
        match client_async(req, tls).await {
            Ok((ws, _)) => Ok(ws),
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                Err(response.status().as_u16())
            }
            Err(e) => panic!("upgrade failed: {e}"),
        }
    }
}
impl Rest {
    async fn get(&mut self, path: &str, cookie: &str, status: u16) -> Value {
        self.call("GET", path, cookie, status).await
    }
    async fn call(&mut self, method: &str, path: &str, cookie: &str, status: u16) -> Value {
        let bytes = self
            .fetch(method, path, cookie, status, "application/json")
            .await;
        if status == 200 {
            redacted_json(&bytes)
        } else {
            Value::Null
        }
    }
    async fn send(
        &mut self,
        method: &str,
        path: &str,
        cookie: &str,
        mime: &str,
    ) -> hyper::Response<hyper::body::Incoming> {
        let path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/api/{path}")
        };
        let req = Request::builder()
            .method(method)
            .uri(format!("https://localhost{path}"))
            .header("cookie", cookie)
            .header("accept", mime)
            .body(Full::default())
            .expect("request");
        let res = self.0.send_request(req).await.expect("response");
        assert_eq!(res.version(), hyper::Version::HTTP_2);
        res
    }
    async fn fetch(
        &mut self,
        method: &str,
        path: &str,
        cookie: &str,
        status: u16,
        mime: &str,
    ) -> Bytes {
        let res = self.send(method, path, cookie, mime).await;
        assert_eq!(res.status(), status, "{path}");
        if status != 200 {
            return Bytes::new();
        }
        assert_eq!(res.headers()["cache-control"], "no-store");
        assert_eq!(res.headers()["content-type"], mime);
        res.into_body().collect().await.expect("body").to_bytes()
    }
}
fn redacted_json(bytes: &[u8]) -> Value {
    let raw = std::str::from_utf8(bytes).expect("utf8");
    for banned in [
        "rtsp://",
        "camera-secret",
        "chain.pem",
        "key.pem",
        "private-path",
    ] {
        assert!(!raw.contains(banned), "unexpected data: {banned}");
    }
    serde_json::from_slice(bytes).expect("json")
}
fn safe_json(bytes: &[u8]) -> Value {
    let data = redacted_json(bytes);
    assert!(!data.to_string().contains("yard"), "unexpected camera");
    data
}
async fn send(ws: &mut Ws, command: Value) {
    ws.send(Message::text(command.to_string()))
        .await
        .expect("send");
}
async fn next(ws: &mut Ws, topic: &str) -> Value {
    let message = ws.next().await.expect("frame").expect("received");
    let data = safe_json(&message.into_data());
    assert_eq!(data["topic"], topic);
    safe_json(data["payload"].as_str().expect("JSON text").as_bytes())
}
async fn closed(ws: &mut Ws) {
    assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
}

async fn verify_rest(rest: &mut Rest, cookie: &str) -> Value {
    assert_eq!(
        rest.get("version", cookie, 200).await,
        env!("CARGO_PKG_VERSION")
    );
    let request = Request::get("https://localhost/api/version")
        .header("cookie", cookie)
        .header("accept", "text/plain")
        .body(Full::default())
        .expect("plain version");
    let response = rest.0.send_request(request).await.expect("version");
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes(),
        env!("CARGO_PKG_VERSION")
    );
    let cfg = rest.get("config", cookie, 200).await;
    safe_json(cfg.to_string().as_bytes());
    assert_eq!(cfg["cameras"]["door"]["detect"]["fps"], 7);
    assert_eq!(cfg["cameras"]["door"]["record"]["enabled"], true);
    for route in [
        "events",
        "events?cameras=all",
        "events?cameras=door&limit=10",
    ] {
        assert_eq!(rest.get(route, cookie, 200).await, json!([]));
    }
    for bad in [
        "events?limit=0",
        "events?extra=1",
        "events?limit=1&limit=2",
        "events?cameras=door,",
        "config?unexpected=1",
        "stats?unexpected=1",
        "version?unexpected=1",
    ] {
        rest.get(bad, cookie, 400).await;
    }
    for bad in [
        "events?cameras=door,yard",
        "events?camera=yard",
        "events?camera=unknown",
    ] {
        rest.get(bad, cookie, 403).await;
    }
    let stats = rest.get("stats", cookie, 200).await;
    safe_json(stats.to_string().as_bytes());
    assert_eq!(stats["cameras"]["door"]["status"], "online");
    assert_eq!(stats["cameras"]["door"]["packets_received"], 6);
    assert_eq!(stats["cameras"]["door"]["camera_fps"], 2.0);
    assert_eq!(stats["service"]["version"], env!("CARGO_PKG_VERSION"));
    stats
}

fn config(port: u16, addr: SocketAddr, grants: &str) -> String {
    format!(
        r#"https:
  port: {port}
  certificate: chain.pem
  private_key: key.pem
  {grants}
storage: {{segment_seconds: 2}}
cameras:
  door:
    detect_fps: 7
    record: {{enabled: true, continuous_days: 1}}
    streams: [{{url: 'rtsp://test:camera-secret@{addr}/private-path/', roles: [record]}}]
  yard: {{enabled: false}}
  lobby: {{enabled: false}}
"#
    )
}

async fn camera_fixture(dir: &Path, grants: &str) -> (Client, TcpListener, std::path::PathBuf) {
    let camera = listener().await;
    let addr = camera.local_addr().expect("rtsp");
    let client = fixture(dir, |port| config(port, addr, grants)).await;
    (client, camera, dir.join("config.yml"))
}

async fn exercise_api() {
    let root = tempfile::tempdir().expect("root");
    let dir = root.path();
    let (client, camera, path) = camera_fixture(dir, "allowed_cameras: [door]").await;
    bootstrap(&path, PASSWORD, true);
    let server = client.start(&path).await;
    let active = rtsp::camera(&camera, rtsp::h264(), &rtsp::AVC[..6]).await;
    recorded(&dir.join("recordings"), "door", 1).await;
    let mut rest = client.rest().await;
    for route in ["version", "config", "events", "stats"] {
        rest.get(route, "", 401).await;
    }
    let cookie = client.session().await;
    let stats = verify_rest(&mut rest, &cookie).await;
    let origin = "https://localhost";
    assert!(matches!(client.socket("", origin).await, Err(401)));
    assert!(matches!(
        client.socket(&cookie, "https://other").await,
        Err(403)
    ));
    let mut a = client.socket(&cookie, origin).await.expect("first socket");
    let mut b = client.socket(&cookie, origin).await.expect("second socket");
    send(
        &mut a,
        json!({"topic":"subscribe","payload":["reviews","stats"]}),
    )
    .await;
    send(
        &mut b,
        json!({"topic":"subscribe","payload":["camera_activity","door/record/status"]}),
    )
    .await;
    assert_eq!(next(&mut a, "stats").await["cameras"], stats["cameras"]);
    assert_eq!(
        next(&mut b, "camera_activity").await["door"]["status"],
        "online"
    );
    assert_eq!(next(&mut b, "door/record/status").await, "online");
    drop(active);
    assert_eq!(
        next(&mut b, "camera_activity").await["door"]["status"],
        "offline"
    );
    assert_eq!(next(&mut b, "door/record/status").await, "offline");
    assert_eq!(
        next(&mut a, "stats").await["cameras"]["door"]["status"],
        "offline"
    );
    send(
        &mut a,
        json!({"topic":"subscribe","payload":["stats","yard/record/status"]}),
    )
    .await;
    closed(&mut a).await;
    // Replace both previous topics, including the camera-specific one.
    send(&mut b, json!({"topic":"subscribe","payload":["stats"]})).await;
    assert_eq!(
        next(&mut b, "stats").await["cameras"]["door"]["quality_score"],
        0
    );
    let idle = rest.get("stats", &cookie, 200).await;
    assert_eq!(idle["cameras"]["door"]["camera_fps"], 0.0);
    client.request("logout", &cookie, "", 204).await;
    closed(&mut b).await;
    rest.get("stats", &cookie, 401).await;
    server.stop(Signal::TERM, true).await;
}

// @REQ-INT-002 @REQ-SEC-006 @REQ-ING-005
#[tokio::test]
async fn protected_http2_and_multiplexed_topics_use_the_same_camera_grants() {
    timeout(Duration::from_secs(15), exercise_api())
        .await
        .expect("API deadline");
}

#[path = "rbac.rs"]
mod rbac;

#[path = "live.rs"]
mod live;

#[path = "dashboard.rs"]
mod dashboard;

#[path = "events.rs"]
mod events;

#[path = "objects.rs"]
mod objects;
