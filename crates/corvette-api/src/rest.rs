//! Camera-scoped REST handlers. Mutations are mounted separately under Manage.
use crate::catalog::{Catalog, VERSION};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use corvette_domain::CameraId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{num::NonZeroU16, sync::Arc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NoParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventParams {
    #[serde(alias = "camera")]
    cameras: Option<String>,
    limit: Option<NonZeroU16>,
}

type View = Extension<Arc<Catalog>>;

pub(crate) fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/api/version", get(version))
        .route(
            "/api/config",
            get(|_: Query<NoParams>, Extension(view): View| async move { Json(view.config()) }),
        )
        .route(
            "/api/stats",
            get(|_: Query<NoParams>, Extension(view): View| async move { Json(view.stats()) }),
        )
        .route("/api/live-view", get(live_view))
        .route("/api/events", get(events))
        .route("/api/events/{id}/snapshot.jpg", get(crate::snapshots::jpeg))
        .route("/api/{camera}/recordings", get(recordings))
        .route(
            "/api/{camera}/recordings/{clip}",
            get(crate::playback::clip),
        )
}

async fn live_view(
    _: Query<NoParams>,
    Extension(view): View,
    Extension(profile): Extension<crate::auth::Profile>,
) -> Json<Value> {
    Json(json!({"username":profile.username,"cameras":view.live_view()}))
}

async fn version(_: Query<NoParams>, headers: HeaderMap) -> Response {
    if headers
        .get(header::ACCEPT)
        .is_some_and(|v| v == "text/plain")
    {
        VERSION.into_response()
    } else {
        Json(VERSION).into_response()
    }
}

async fn events(
    Extension(view): View,
    params: Result<Query<EventParams>, QueryRejection>,
) -> Result<Json<Vec<corvette_storage::events::Event>>, StatusCode> {
    let Query(params) = params.map_err(|_| StatusCode::BAD_REQUEST)?;
    let cameras = if let Some(ids) = params.cameras
        && ids != "all"
    {
        let mut allowed = Vec::new();
        for id in ids.split(',') {
            let camera = CameraId::new(id).map_err(|_| StatusCode::BAD_REQUEST)?;
            view.authorize(&camera)?;
            allowed.push(String::from(camera));
        }
        allowed
    } else {
        view.grants()
    };
    view.events(cameras, params.limit.map_or(100, NonZeroU16::get))
        .await
        .map(Json)
}

async fn recordings(
    Extension(view): View,
    Path(camera): Path<CameraId>,
    params: Result<Query<crate::playback::Params>, QueryRejection>,
) -> Result<Json<Value>, StatusCode> {
    let Query(params) = params.map_err(|_| StatusCode::BAD_REQUEST)?;
    view.recordings(camera, params.range()?).await.map(Json)
}

pub(crate) async fn privacy(
    Extension(view): View,
    Extension(profile): Extension<crate::auth::Profile>,
    Path(camera): Path<CameraId>,
    _: Query<NoParams>,
    method: axum::http::Method,
) -> Result<StatusCode, StatusCode> {
    if method == axum::http::Method::POST {
        return view.approve(&camera, &profile.username);
    }
    view.set_hold(camera, profile.username, method == axum::http::Method::PUT)
        .await
}

// @REQ-SEC-009
#[test]
fn parser_contract_http_query_scope_and_limit() -> Result<(), Box<dyn std::error::Error>> {
    use axum::http::Uri;
    for (key, limit) in [("camera", 1u16), ("cameras", u16::MAX)] {
        let uri: Uri = format!("/api/events?{key}=door%2Cyard&limit={limit}").parse()?;
        let Query(params) = Query::<EventParams>::try_from_uri(&uri)?;
        assert_eq!(params.cameras.as_deref(), Some("door,yard"));
        assert_eq!(params.limit, NonZeroU16::new(limit));
        assert!(Query::<NoParams>::try_from_uri(&uri).is_err());
    }
    for query in ["limit=0", "limit=65536", "camera=a&cameras=b", "unknown=x"] {
        let uri: Uri = format!("/api/events?{query}").parse()?;
        assert!(Query::<EventParams>::try_from_uri(&uri).is_err());
    }
    Ok(())
}
