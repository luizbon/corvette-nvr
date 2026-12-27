//! Stored footage, addressed by camera and time. Never decoded, never buffered whole.
use crate::{catalog::Catalog, rest::NoParams};
use axum::{
    Extension,
    body::{Body, Bytes},
    extract::{Path, Query},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use corvette_domain::CameraId;
use corvette_storage::{StorageDb, StorageError, clip::open};
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const LONGEST_RANGE_S: u32 = 3600;
const CHUNK: usize = 65_536;
const READERS: usize = 4;
const QUEUE: Duration = Duration::from_secs(5);

/// Shared by every account, so playback cannot crowd out the recorder's disk.
#[derive(Clone)]
pub(crate) struct Clips {
    index: Arc<StorageDb>,
    root: Arc<PathBuf>,
    slots: Arc<Semaphore>,
}

impl Clips {
    pub(crate) fn new(index: Arc<StorageDb>, root: PathBuf) -> Self {
        Self {
            index,
            root: Arc::new(root),
            slots: Arc::new(Semaphore::new(READERS)),
        }
    }

    /// Blocking. None when the footage expired or never existed.
    fn find(&self, camera: &CameraId, span: Span) -> Result<Option<(File, u64)>, StorageError> {
        let Some(path) = self.index.recording_path(camera, span.start, span.end)? else {
            return Ok(None);
        };
        match open(&self.root, path.as_ref()) {
            Ok(found) => Ok(Some(found)),
            // Retention unlinks a file before it removes the row.
            Err(StorageError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn fetch(&self, camera: CameraId, span: Span) -> Result<Response, StatusCode> {
        let slot = tokio::time::timeout(QUEUE, self.slots.clone().acquire_owned())
            .await
            .map_err(|_| BUSY)?
            .map_err(|_| BUSY)?;
        let clips = self.clone();
        let (file, len) = tokio::task::spawn_blocking(move || clips.find(&camera, span))
            .await
            .map_err(|_| BUSY)?
            .map_err(|error| {
                tracing::warn!(%error, "recording not readable");
                BUSY
            })?
            .ok_or(StatusCode::NOT_FOUND)?;
        let headers = [
            (header::CONTENT_TYPE, "video/mp4".to_owned()),
            (header::CONTENT_LENGTH, len.to_string()),
        ];
        Ok((headers, stream(file, slot)).into_response())
    }
}

// The slot travels with the file and is released when the client finishes,
// disconnects or reaches the connection deadline.
fn stream(file: File, slot: OwnedSemaphorePermit) -> Body {
    Body::from_stream(futures_util::stream::try_unfold(
        (file, slot),
        |(mut file, slot)| async move {
            tokio::task::spawn_blocking(move || -> io::Result<_> {
                let mut chunk = vec![0; CHUNK];
                let read = file.read(&mut chunk)?;
                chunk.truncate(read);
                Ok((read != 0).then(|| (Bytes::from(chunk), (file, slot))))
            })
            .await
            .map_err(io::Error::other)?
        },
    ))
}

/// Both bounds or neither, in Unix seconds.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Params {
    start: Option<u32>,
    end: Option<u32>,
}

impl Params {
    pub(crate) fn range(&self) -> Result<Option<(u32, u32)>, StatusCode> {
        match (self.start, self.end) {
            (None, None) => Ok(None),
            (Some(start), Some(end)) if start < end && end - start <= LONGEST_RANGE_S => {
                Ok(Some((start, end)))
            }
            _ => Err(StatusCode::BAD_REQUEST),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    start: u32,
    end: u32,
}

/// `{start}-{end}.mp4` with the bounds from the listing, in canonical form only.
fn parse(name: &str) -> Option<Span> {
    let (start, end) = name.strip_suffix(".mp4")?.split_once('-')?;
    let span = Span {
        start: start.parse().ok()?,
        end: end.parse().ok()?,
    };
    (format!("{}-{}.mp4", span.start, span.end) == name).then_some(span)
}

pub(crate) async fn clip(
    Extension(view): Extension<Arc<Catalog>>,
    Path((camera, name)): Path<(CameraId, String)>,
    _: Query<NoParams>,
) -> Result<Response, StatusCode> {
    view.authorize(&camera)?;
    let span = parse(&name).ok_or(StatusCode::NOT_FOUND)?;
    let clips = view.clips.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    clips.fetch(camera, span).await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    // @REQ-REC-008 @REQ-SEC-009
    #[test]
    fn parser_contract_playback_ranges_and_names_are_strict() {
        let range = |query: &str| {
            let uri = format!("/x?{query}").parse().expect("uri");
            let Query(params) = Query::<Params>::try_from_uri(&uri).ok()?;
            params.range().ok()
        };
        assert_eq!(range(""), Some(None));
        assert_eq!(range("start=5&end=6"), Some(Some((5, 6))));
        assert_eq!(range("start=5&end=3605"), Some(Some((5, 3605))));
        for bad in [
            "start=5",
            "end=5",
            "start=5&end=5",
            "start=6&end=5",
            "start=5&end=3606",
            "start=-1&end=5",
            "start=1&end=4294967296",
            "start=1&end=2&start=1",
            "start=1&end=2&path=x",
        ] {
            assert_eq!(range(bad), None, "{bad}");
        }
        assert_eq!(parse("10-21.mp4"), Some(Span { start: 10, end: 21 }));
        for bad in [
            "10-21",
            "10.mp4",
            "010-21.mp4",
            "+10-21.mp4",
            "-1-2.mp4",
            "../a.mp4",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    // @REQ-REC-008
    #[tokio::test(start_paused = true)]
    async fn readers_are_bounded_until_each_body_ends() {
        let root = tempfile::tempdir().expect("root");
        let path = root.path().join("clip");
        let content = vec![7; CHUNK + 1];
        std::fs::write(&path, &content).expect("clip");
        let db = Arc::new(StorageDb::open_in_memory().expect("db"));
        let clips = Clips::new(db, root.path().to_path_buf());
        let door = || CameraId::new("door").expect("camera");
        let span = Span { start: 1, end: 2 };
        let mut open = Vec::new();
        for _ in 0..READERS {
            let slot = clips.slots.clone().try_acquire_owned().expect("slot");
            open.push(stream(File::open(&path).expect("open"), slot));
        }
        assert_eq!(clips.fetch(door(), span).await.err(), Some(BUSY));
        let body = open.pop().expect("body");
        assert_eq!(
            axum::body::to_bytes(body, usize::MAX).await.expect("read"),
            content
        );
        assert_eq!(
            clips.fetch(door(), span).await.err(),
            Some(StatusCode::NOT_FOUND)
        );
        open.clear();
        assert_eq!(clips.slots.available_permits(), READERS);
    }
}
