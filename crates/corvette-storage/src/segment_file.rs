//! Same-directory publication. Only a fully synced file gets a final name.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use corvette_domain::CameraId;
use corvette_security::confine_relative_path;

use crate::{NewRecordingSegment, StorageDb, StorageError};

const PREFIX: &str = ".corvette-";
const TOKEN_LEN: usize = 16;

pub(crate) fn camera_dir(root: &Path, camera: &CameraId) -> Result<PathBuf, StorageError> {
    let dir = confine_relative_path(root, Path::new(camera.as_str()))?;
    if dir.is_symlink() {
        return Err(StorageError::InvalidConfig(
            "symlinked camera directory".into(),
        ));
    }
    Ok(dir)
}

const WHOLE: &str = "cv1_";
const CONTINUED: &str = "cv1c_";

/// How far back a continued recording may depend on earlier ones. A camera that
/// never repeats its keyframe must not keep its whole archive from expiring.
pub(crate) const LONGEST_CHAIN_S: i64 = 3600;

/// Whether this recording starts without a keyframe, and so needs the
/// recordings before it to be decoded.
pub(crate) fn continues(relative_path: &str) -> bool {
    relative_path
        .rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with(CONTINUED))
}

fn metadata(
    camera: &CameraId,
    (start, end): (i64, i64),
    continued: bool,
    size: u64,
    token: &str,
) -> NewRecordingSegment {
    // Versioned names make the file-to-WAL crash window recoverable without a sidecar.
    let kind = if continued { CONTINUED } else { WHOLE };
    let name = format!("{kind}{start}_{end}_{size}_{token}.mp4");
    NewRecordingSegment {
        camera_id: camera.clone(),
        relative_path: format!("{}/{name}", camera.as_str()),
        start_time_s: start,
        end_time_s: end,
        motion_count: 0,
        object_count: 0,
        has_alert: false,
        has_detection: false,
        segment_size_bytes: size,
        protected: false,
    }
}

/// Stage either media type under the same crash-recovery naming convention.
pub(crate) fn stage(
    dir: &Path,
    write: impl FnOnce(&mut tempfile::NamedTempFile) -> io::Result<()>,
) -> io::Result<tempfile::NamedTempFile> {
    let mut temp = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(TOKEN_LEN)
        .suffix(".part")
        .tempfile_in(dir)?;
    write(&mut temp)?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

pub(crate) fn publish(
    root: &Path,
    camera: &CameraId,
    span: (i64, i64),
    continued: bool,
    write: impl FnOnce(&mut tempfile::NamedTempFile) -> io::Result<()>,
) -> Result<NewRecordingSegment, StorageError> {
    let dir = camera_dir(root, camera)?;
    let temp = stage(&dir, write)?;
    let token = partial_token(temp.path().file_name().unwrap_or_default())
        .ok_or_else(|| io::Error::other("invalid temporary name"))?;
    let seg = metadata(
        camera,
        span,
        continued,
        temp.as_file().metadata()?.len(),
        token,
    );
    let path = confine_relative_path(root, Path::new(&seg.relative_path))?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(seg)
}

fn valid_token(token: &str) -> bool {
    token.len() == TOKEN_LEN && token.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn partial_token(name: &std::ffi::OsStr) -> Option<&str> {
    let token = name.to_str()?.strip_prefix(PREFIX)?.strip_suffix(".part")?;
    valid_token(token).then_some(token)
}

pub(crate) fn parse_name(camera: &CameraId, name: &str) -> Option<NewRecordingSegment> {
    let continued = continues(name);
    let kind = if continued { CONTINUED } else { WHOLE };
    let stem = name.strip_prefix(kind)?.strip_suffix(".mp4")?;
    let mut fields = stem.splitn(4, '_');
    let start = fields.next()?.parse().ok()?;
    let end = fields.next()?.parse().ok()?;
    let size = fields.next()?.parse().ok()?;
    let token = fields.next()?;
    if start < 0 || end <= start || size == 0 || !valid_token(token) {
        return None;
    }
    let seg = metadata(camera, (start, end), continued, size, token);
    Path::new(&seg.relative_path).ends_with(name).then_some(seg)
}

fn matching_file(path: &Path, expected: u64) -> io::Result<bool> {
    let info = fs::symlink_metadata(path)?;
    Ok(info.is_file() && info.len() == expected)
}

impl NewRecordingSegment {
    // Analytics and protection flags may be enriched between publication and indexing.
    fn file_identity(&self) -> (&str, i64, i64, u64) {
        (
            &self.relative_path,
            self.start_time_s,
            self.end_time_s,
            self.segment_size_bytes,
        )
    }
}

impl StorageDb {
    /// Verify every published path before opening one transaction for all cameras.
    /// On failure retain the batch for retry; unindexed files are also discoverable on restart.
    pub fn commit_recordings(
        &self,
        root: &Path,
        segments: &[NewRecordingSegment],
    ) -> Result<usize, StorageError> {
        for seg in segments {
            let dir = camera_dir(root, &seg.camera_id)?;
            let path = confine_relative_path(root, Path::new(&seg.relative_path))?;
            let name = path
                .file_name()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            let expected = parse_name(&seg.camera_id, name)
                .ok_or_else(|| StorageError::InvalidConfig("invalid recording name".into()))?;
            if expected.file_identity() != seg.file_identity()
                || !matching_file(&dir.join(name), seg.segment_size_bytes)?
            {
                return Err(StorageError::InvalidConfig(
                    "recording metadata mismatch".into(),
                ));
            }
        }
        self.insert_segments_batch(segments)
    }

    /// Run at exclusive startup before writers or retention. Recover only our
    /// completed versioned files. Partial files are never promoted to recordings.
    pub fn recover_recordings(
        &self,
        root: &Path,
        camera: &CameraId,
    ) -> Result<usize, StorageError> {
        let dir = camera_dir(root, camera)?;
        fs::create_dir_all(&dir)?;
        let mut entries = fs::read_dir(dir)?;
        let mut inserted = 0;
        loop {
            let chunk = entries.by_ref().take(64).collect::<io::Result<Vec<_>>>()?;
            if chunk.is_empty() {
                return Ok(inserted);
            }
            let mut batch = Vec::new();
            for entry in chunk {
                if let Some(seg) = recover_entry(camera, entry)? {
                    batch.push(seg);
                }
            }
            inserted += self.write_batch(&batch, true)?;
        }
    }
}

fn recover_entry(
    camera: &CameraId,
    entry: fs::DirEntry,
) -> Result<Option<NewRecordingSegment>, StorageError> {
    let file_name = entry.file_name();
    if partial_token(&file_name).is_some() && entry.file_type()?.is_file() {
        fs::remove_file(entry.path())?;
        return Ok(None);
    }
    let Some(name) = file_name.to_str() else {
        return Ok(None);
    };
    if let Some(seg) = parse_name(camera, name)
        && matching_file(&entry.path(), seg.segment_size_bytes)?
    {
        return Ok(Some(seg));
    }
    Ok(None)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::Write;

    // @REQ-REC-001
    #[test]
    fn failed_mid_write_and_existing_destination_never_publish_partial_data() {
        let root = tempfile::tempdir().expect("root");
        let cam = CameraId::new("atomic").expect("camera");
        let dir = root.path().join(cam.as_str());
        fs::create_dir(&dir).expect("camera dir");
        let result = publish(root.path(), &cam, (1, 2), false, |temp| {
            temp.write_all(b"init")?;
            assert_eq!(temp.path().parent(), Some(dir.canonicalize()?.as_path()));
            assert_eq!(
                temp.path().extension().and_then(|s| s.to_str()),
                Some("part")
            );
            Err(io::ErrorKind::StorageFull.into())
        });
        assert!(
            matches!(result, Err(StorageError::Io(e)) if e.kind() == io::ErrorKind::StorageFull)
        );
        assert_eq!(fs::read_dir(&dir).expect("empty").count(), 0);
        let result = publish(root.path(), &cam, (1, 2), false, |temp| {
            let token = partial_token(temp.path().file_name().expect("name")).expect("token");
            let path = root
                .path()
                .join(metadata(&cam, (1, 2), false, 3, token).relative_path);
            fs::write(path, b"old")?;
            temp.write_all(b"new")
        });
        assert!(
            matches!(result, Err(StorageError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists)
        );
        let names = fs::read_dir(dir)
            .expect("files")
            .collect::<io::Result<Vec<_>>>()
            .expect("entries");
        assert_eq!(names.len(), 1);
        assert_eq!(fs::read(names[0].path()).expect("existing file"), b"old");
    }

    // @REQ-REC-001
    #[test]
    fn recovery_accepts_only_canonical_timed_recording_names() {
        let cam = CameraId::new("door").expect("camera");
        let token = "0123456789ABCDEF";
        let parsed = parse_name(&cam, &format!("cv1_0_2_234_{token}.mp4")).expect("epoch start");
        assert_eq!(parsed, metadata(&cam, (0, 2), false, 234, token));
        assert!(!continues(&parsed.relative_path));
        let next = parse_name(&cam, &format!("cv1c_2_4_234_{token}.mp4")).expect("continued");
        assert_eq!(next, metadata(&cam, (2, 4), true, 234, token));
        assert!(continues(&next.relative_path));
        assert!(!continues("cv1c_/other.mp4"));
        for fields in ["-1_1_2", "2_2_2", "3_2_2", "1_2_0", "01_2_2"] {
            assert!(parse_name(&cam, &format!("cv1_{fields}_{token}.mp4")).is_none());
        }
        assert!(parse_name(&cam, "cv1_0_1_2_short.mp4").is_none());
        assert!(parse_name(&cam, "cv1_0_1_2_0123456789ABCDE!.mp4").is_none());
    }
}
