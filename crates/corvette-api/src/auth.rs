//! Deny by default. Public routes serve the shell, session presence and password exchange only.
use crate::{
    accounts::{Accounts, MANAGE, READ, Role},
    limits::Limits,
    sessions::{self, DigestId, Sessions},
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use corvette_security::{SecretValue, admin::ADMIN};
use serde::Deserialize;
use std::{net::IpAddr, sync::Arc, time::Instant};
use tokio::sync::Mutex;

const COOKIE: &str = "__Host-corvette=";
const DENIED: StatusCode = StatusCode::UNAUTHORIZED;
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

#[derive(Clone)]
struct Auth {
    accounts: Arc<Accounts>,
    limits: Arc<Mutex<Limits>>,
    sessions: Arc<Mutex<Sessions>>,
}

pub(crate) fn routes(accounts: Accounts) -> Router {
    let auth = Auth::new(accounts);
    // Register only scoped, read-only handlers in this group. The fallback requires
    // management rights, including unimplemented media and administrative paths.
    crate::rest::routes()
        .merge(crate::live::routes())
        .route("/api/favorites", get(crate::favorites::read))
        .route("/ws", get(crate::ws::upgrade))
        .route(
            "/api/profile",
            get(|Extension(profile): Extension<Profile>| async move { Json(profile) }),
        )
        .layer(Extension(Arc::new(tokio::sync::Semaphore::new(32))))
        .route_layer(middleware::from_fn_with_state(
            (auth.clone(), Policy::Read),
            require_session,
        ))
        .merge(
            Router::new()
                .route("/api/logout", post(logout))
                .route(
                    "/api/favorites",
                    post(crate::favorites::replace).layer(DefaultBodyLimit::max(16384)),
                )
                .route_layer(middleware::from_fn_with_state(
                    (auth.clone(), Policy::SelfService),
                    require_session,
                )),
        )
        .merge(
            Router::new()
                .route(
                    "/api/events/{camera}/{label}/create",
                    post(crate::catalog::events::create).layer(DefaultBodyLimit::max(1024)),
                )
                .route(
                    "/api/events/{camera}/{id}/sub_label",
                    post(crate::attributes::assign).layer(DefaultBodyLimit::max(1024)),
                )
                .route(
                    "/api/events/{id}/end",
                    axum::routing::put(crate::catalog::events::end),
                )
                .route(
                    "/api/{camera}/privacy",
                    axum::routing::put(crate::rest::privacy)
                        .delete(crate::rest::privacy)
                        .post(crate::rest::privacy),
                )
                .route_layer(middleware::from_fn(check_origin))
                .route_layer(middleware::from_fn_with_state(
                    (auth.clone(), Policy::Manage),
                    require_session,
                )),
        )
        .fallback(
            axum::routing::any(|| async { StatusCode::NOT_FOUND }).layer(
                middleware::from_fn_with_state((auth.clone(), Policy::Manage), require_session),
            ),
        )
        .merge(crate::ui::routes())
        .route("/session", get(session_present))
        .route("/api/login", post(login).layer(DefaultBodyLimit::max(4096)))
        .with_state(auth)
}

async fn check_origin(request: Request, next: Next) -> Result<Response, StatusCode> {
    if !crate::ws::same_origin(request.headers()) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

#[derive(Clone, Copy)]
enum Policy {
    Read,
    SelfService,
    Manage,
}

#[derive(Clone, serde::Serialize)]
pub(crate) struct Profile {
    pub(crate) username: String,
    role: Role,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    user: String,
    password: SecretValue,
}

enum Outcome {
    Granted(String),
    Rejected,
    Throttled(u64),
}

impl Auth {
    fn new(accounts: Accounts) -> Self {
        Self {
            accounts: Arc::new(accounts),
            limits: Arc::default(),
            sessions: Arc::default(),
        }
    }

    async fn verify(&self, peer: IpAddr, input: Login) -> Result<Outcome, StatusCode> {
        // Unknown users still pay the cost of one password check.
        let account = self.accounts.get(&input.user);
        let name = account.map(|_| input.user);
        let check = account
            .or_else(|| self.accounts.get(ADMIN))
            .ok_or(DENIED)?
            .clone();
        // Hold the sole verification slot through failure accounting, even if the
        // HTTP request is cancelled. Never queue passwords behind other hashes.
        let Ok(mut limits) = self.limits.clone().try_lock_owned() else {
            return Ok(Outcome::Throttled(1));
        };
        let delay = limits.retry(peer, name.as_deref(), Instant::now());
        if delay != 0 {
            return Ok(Outcome::Throttled(delay));
        }
        tokio::task::spawn_blocking(move || {
            // Always verify, including unknown usernames.
            if check.verifier.accepts(&input.password)
                && let Some(user) = name
            {
                limits.success(peer, &user);
                return Outcome::Granted(user);
            }
            match limits.failure(peer, name.as_deref(), Instant::now()) {
                0 => Outcome::Rejected,
                seconds => Outcome::Throttled(seconds),
            }
        })
        .await
        .map_err(|_| BUSY)
    }
}

async fn login(
    State(auth): State<Auth>,
    Extension(peer): Extension<IpAddr>,
    body: Result<Json<Login>, JsonRejection>,
) -> Result<Response, StatusCode> {
    // Do not reflect parser diagnostics (which may include user input).
    let Json(input) = body.map_err(|error| error.status())?;
    match auth.verify(peer, input).await? {
        Outcome::Granted(user) => {
            let token = auth
                .sessions
                .lock()
                .await
                .issue(Instant::now(), user)
                .map_err(|_| BUSY)?;
            Ok(set_cookie(&token, sessions::LIFETIME.as_secs()))
        }
        Outcome::Rejected => Err(DENIED),
        Outcome::Throttled(seconds) => {
            tracing::warn!(target:"audit", %peer, retry_seconds=seconds, "login_throttled");
            Ok((
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, seconds.to_string())],
            )
                .into_response())
        }
    }
}

fn set_cookie(token: &str, seconds: u64) -> Response {
    let value =
        format!("{COOKIE}{token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={seconds}");
    let Ok(mut value) = HeaderValue::from_maybe_shared(value) else {
        return BUSY.into_response();
    };
    value.set_sensitive(true);
    (
        StatusCode::NO_CONTENT,
        [
            (header::SET_COOKIE, value),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response()
}

// No cookie, username or camera information is exposed to the public shell.
async fn session_present(State(auth): State<Auth>, headers: HeaderMap) -> impl IntoResponse {
    let sessions = auth.sessions.lock().await;
    let active = session_id(&headers)
        .and_then(|id| sessions.owner(id, Instant::now()))
        .is_some();
    ([(header::CACHE_CONTROL, "no-store")], Json(active))
}

fn session_id(headers: &HeaderMap) -> Option<DigestId> {
    let mut tokens = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|kv| kv.trim().strip_prefix(COOKIE));
    let token = tokens.next()?;
    tokens.next().is_none().then(|| sessions::digest(token))
}

#[derive(Clone)]
pub(crate) struct Session {
    id: DigestId,
    sessions: Arc<Mutex<Sessions>>,
}
impl Session {
    pub(crate) async fn valid(&self) -> bool {
        self.sessions
            .lock()
            .await
            .owner(self.id, Instant::now())
            .is_some()
    }
}

async fn require_session(
    State((auth, policy)): State<(Auth, Policy)>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let id = session_id(request.headers()).ok_or(DENIED)?;
    let username = auth
        .sessions
        .lock()
        .await
        .owner(id, Instant::now())
        .ok_or(DENIED)?
        .to_owned();
    let account = auth.accounts.get(&username).ok_or(DENIED)?;
    let needed = match (policy, request.method().as_str()) {
        (Policy::Read, "GET" | "HEAD") | (Policy::SelfService, "POST") => READ,
        _ => MANAGE,
    };
    if !account.role.permits(needed) {
        return Err(StatusCode::FORBIDDEN);
    }
    request.extensions_mut().insert(Profile {
        username,
        role: account.role,
    });
    request.extensions_mut().insert(account.view.clone());
    request.extensions_mut().insert(account.favorites.clone());
    let session = Session {
        id,
        sessions: auth.sessions,
    };
    request.headers_mut().remove(header::COOKIE);
    request.extensions_mut().insert(session);
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn logout(Extension(session): Extension<Session>) -> Response {
    session.sessions.lock().await.revoke(session.id);
    set_cookie("", 0)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use corvette_domain::HardwareTier;
    use corvette_security::admin::Verifier;

    // @REQ-SEC-003
    #[tokio::test]
    async fn busy_verifier_rejects_immediately_instead_of_queuing_passwords() {
        let base = tempfile::tempdir().expect("directory");
        let password = SecretValue::new("fixture password").expect("password");
        Verifier::create(base.path(), None, &password, HardwareTier::EcoLegacy).expect("admin");
        let config = corvette_config::CorvetteConfig::from_yaml_str(
            "https: {port: 8971, certificate: a, private_key: b}",
        )
        .expect("config");
        let auth = Auth::new(
            crate::accounts::load(base.path(), &config.https.expect("https"), Arc::default())
                .expect("accounts"),
        );
        let _held = auth.limits.lock().await;
        let result = auth
            .verify(
                [127, 0, 0, 1].into(),
                Login {
                    user: ADMIN.into(),
                    password,
                },
            )
            .await;
        assert!(matches!(result, Ok(Outcome::Throttled(1))));
    }

    // @REQ-SEC-005
    #[test]
    fn session_headers_are_sensitive() {
        let response = set_cookie("not-for-debug", 3600);
        let header = &response.headers()[header::SET_COOKIE];
        assert!(header.is_sensitive());
        assert!(!format!("{header:?}").contains("not-for-debug"));
    }
}
