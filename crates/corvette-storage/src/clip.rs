//! Confined, read-only access to one published recording file.
use std::{fs::File, io, path::Path};

use crate::StorageError;

pub(crate) fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// Blocking. Open one native recording without following links, and return its
/// size. The name must match the file, so a damaged recording is never served.
pub fn open(root: &Path, relative: &Path) -> Result<(File, u64), StorageError> {
    #[cfg(unix)]
    return open_confined(root, relative);
    #[cfg(not(unix))]
    {
        let _ = (root, relative);
        Err(io::Error::from(io::ErrorKind::Unsupported).into())
    }
}

#[cfg(unix)]
fn open_confined(root: &Path, relative: &Path) -> Result<(File, u64), StorageError> {
    use rustix::fs::{Mode, OFlags, open, openat};
    corvette_security::confine_relative_path(root, relative)?;
    let path = relative.to_str().ok_or_else(invalid)?;
    let (id, name) = path.split_once('/').ok_or_else(invalid)?;
    let camera = corvette_domain::CameraId::new(id).map_err(|_| invalid())?;
    let segment = crate::segment_file::parse_name(&camera, name).ok_or_else(invalid)?;
    let flags = OFlags::RDONLY
        .union(OFlags::CLOEXEC)
        .union(OFlags::NOFOLLOW);
    let dirflags = flags.union(OFlags::DIRECTORY);
    let base = open(root, dirflags, Mode::empty()).map_err(io::Error::from)?;
    let dir = openat(base, id, dirflags, Mode::empty()).map_err(io::Error::from)?;
    let file = File::from(
        openat(dir, name, flags.union(OFlags::NONBLOCK), Mode::empty()).map_err(io::Error::from)?,
    );
    let meta = file.metadata()?;
    validate(meta.is_file(), meta.len(), segment.segment_size_bytes)?;
    Ok((file, meta.len()))
}

// Recorder payload budget plus bounded box headers and parameter sets.
#[cfg_attr(not(unix), allow(dead_code))]
fn validate(regular: bool, len: u64, expected: u64) -> io::Result<()> {
    if !regular || len != expected || !matches!(len, 1..=9_437_184) {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-SEC-009 @REQ-TRK-005 @REQ-REC-008
    #[test]
    fn only_sized_regular_recordings_are_read() {
        assert!(validate(true, 9_437_184, 9_437_184).is_ok());
        for (regular, len, expected) in [
            (false, 1, 1),
            (true, 1, 2),
            (true, 0, 0),
            (true, 9_437_185, 9_437_185),
        ] {
            assert_eq!(
                validate(regular, len, expected).expect_err("reject").kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    // @REQ-REC-008 @REQ-SEC-007
    #[cfg(unix)]
    #[test]
    fn links_and_foreign_names_are_refused_and_an_expired_file_is_not_found() {
        let root = tempfile::tempdir().expect("root");
        let dir = root.path().join("door");
        std::fs::create_dir(&dir).expect("camera");
        let name = |token| format!("door/cv1_1_2_4_{token}.mp4");
        let kept = name("0123456789ABCDEF");
        std::fs::write(root.path().join(&kept), b"clip").expect("clip");
        let (_, len) = open(root.path(), Path::new(&kept)).expect("open");
        assert_eq!(len, 4);
        let link = name("0123456789ABCDEG");
        std::os::unix::fs::symlink(root.path().join(&kept), root.path().join(&link)).expect("link");
        assert!(open(root.path(), Path::new(&link)).is_err());
        assert!(open(root.path(), Path::new("door/index.sqlite")).is_err());
        let gone = open(root.path(), Path::new(&name("0123456789ABCDEH")));
        assert!(matches!(gone, Err(StorageError::Io(e)) if e.kind() == io::ErrorKind::NotFound));
    }
}
