//! Rendered variants of stored clean images. Nothing is cached or written.
use crate::{
    catalog::Catalog,
    render::{self, Options},
};
use axum::{
    Extension,
    extract::{Path, Query, rejection::QueryRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use corvette_domain::CameraId;
use corvette_storage::{StorageDb, StorageError, snapshot};
use std::{
    num::{NonZeroU8, NonZeroU16},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const QUEUE: Duration = Duration::from_secs(5);

/// Shared by every account, so one viewer cannot multiply decoding work.
#[derive(Clone)]
pub(crate) struct Images {
    index: Arc<StorageDb>,
    root: Arc<PathBuf>,
    turn: Arc<Semaphore>,
}

struct Jpeg {
    time_us: i64,
    body: Vec<u8>,
}

impl Images {
    pub(crate) fn new(index: Arc<StorageDb>, root: PathBuf) -> Self {
        Self {
            index,
            root: Arc::new(root),
            turn: Arc::new(Semaphore::new(1)),
        }
    }

    /// Blocking. None for unknown, ungranted and already expired images alike.
    fn render(
        &self,
        object: &CameraId,
        cameras: &[String],
        options: &Options,
    ) -> Result<Option<Jpeg>, StorageError> {
        let Some((camera, info)) = self.index.find_snapshot(object, cameras)? else {
            return Ok(None);
        };
        let Some(picture) = snapshot::open(&self.root, &camera, object)? else {
            return Ok(None);
        };
        let body = render::jpeg(picture, &info, options)
            .ok_or_else(|| StorageError::InvalidConfig("snapshot rendering".into()))?;
        Ok(Some(Jpeg {
            time_us: info.time_us,
            body,
        }))
    }

    /// Wait briefly for the single renderer. The turn stays with the blocking
    /// job, so a disconnected client cannot start a second one.
    async fn fetch(
        &self,
        object: CameraId,
        cameras: Vec<String>,
        options: Options,
    ) -> Result<Jpeg, StatusCode> {
        let turn = tokio::time::timeout(QUEUE, self.turn.clone().acquire_owned())
            .await
            .map_err(|_| BUSY)?
            .map_err(|_| BUSY)?;
        let images = self.clone();
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            images.render(&object, &cameras, &options)
        })
        .await
        .map_err(|_| BUSY)?
        .map_err(|error| {
            tracing::warn!(%error, "snapshot not rendered");
            BUSY
        })?
        .ok_or(StatusCode::NOT_FOUND)
    }
}

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(try_from = "u8")]
struct Flag(bool);

impl TryFrom<u8> for Flag {
    type Error = &'static str;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self(false)),
            1 => Ok(Self(true)),
            _ => Err("expected 0 or 1"),
        }
    }
}

/// Frigate's names and short aliases. Values above a limit are capped.
#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Params {
    #[serde(alias = "bbox")]
    bounding_box: Flag,
    timestamp: Flag,
    crop: Flag,
    #[serde(alias = "h")]
    height: Option<NonZeroU16>,
    quality: Option<NonZeroU8>,
}

impl Params {
    fn options(&self) -> Options {
        Options {
            bounding_box: self.bounding_box.0,
            timestamp: self.timestamp.0,
            crop: self.crop.0,
            height: self
                .height
                .map(|value| u32::from(value.get()).min(render::MAX_HEIGHT)),
            quality: self
                .quality
                .map_or(70, |value| value.get().min(render::MAX_QUALITY)),
        }
    }
}

pub(crate) async fn jpeg(
    Extension(view): Extension<Arc<Catalog>>,
    Path(id): Path<CameraId>,
    params: Result<Query<Params>, QueryRejection>,
) -> Result<Response, StatusCode> {
    let Query(params) = params.map_err(|_| StatusCode::BAD_REQUEST)?;
    let images = view.images().ok_or(StatusCode::NOT_FOUND)?;
    let jpeg = images.fetch(id, view.grants(), params.options()).await?;
    let time = format!(
        "{}.{:06}",
        jpeg.time_us / 1_000_000,
        jpeg.time_us % 1_000_000
    );
    let headers = [
        (header::CONTENT_TYPE, "image/jpeg".to_owned()),
        (header::HeaderName::from_static("x-frame-time"), time),
    ];
    Ok((headers, jpeg.body).into_response())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    fn parse(query: &str) -> Option<Options> {
        let uri = format!("/x?{query}").parse().expect("uri");
        let Query(params) = Query::<Params>::try_from_uri(&uri).ok()?;
        Some(params.options())
    }

    // @REQ-REC-004 @REQ-SEC-009
    #[test]
    fn parser_contract_snapshot_options_are_strict_and_capped() {
        let plain = Options {
            bounding_box: false,
            timestamp: false,
            crop: false,
            height: None,
            quality: 70,
        };
        assert_eq!(parse(""), Some(plain));
        assert_eq!(
            parse("bounding_box=1&timestamp=1&crop=1&height=480&quality=1"),
            Some(Options {
                bounding_box: true,
                timestamp: true,
                crop: true,
                height: Some(480),
                quality: 1,
            })
        );
        assert_eq!(
            parse("bbox=1&h=65535&quality=255&crop=0"),
            Some(Options {
                bounding_box: true,
                height: Some(1080),
                quality: 95,
                ..plain
            })
        );
        for bad in [
            "height=0",
            "height=65536",
            "height=-1",
            "quality=0",
            "quality=256",
            "crop=2",
            "crop=true",
            "crop=",
            "bbox=1&bounding_box=1",
            "path=x",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    // @REQ-REC-004
    #[tokio::test(start_paused = true)]
    async fn one_renderer_is_shared_and_waiting_is_bounded() {
        let root = tempfile::tempdir().expect("root");
        let db = Arc::new(StorageDb::open_in_memory().expect("db"));
        let images = Images::new(db, root.path().to_path_buf());
        let account = images.clone();
        let options = parse("").expect("options");
        let fetch = || {
            let id = CameraId::new("a").expect("id");
            account.fetch(id, vec!["door".into()], options)
        };
        assert_eq!(fetch().await.err(), Some(StatusCode::NOT_FOUND));
        let busy = images.turn.clone().acquire_owned().await.expect("turn");
        assert!(images.turn.try_acquire().is_err());
        assert_eq!(fetch().await.err(), Some(BUSY));
        drop(busy);
        assert_eq!(fetch().await.err(), Some(StatusCode::NOT_FOUND));
    }
}
