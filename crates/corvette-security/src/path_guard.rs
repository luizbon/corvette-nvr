//! Filesystem path confinement preventing directory traversal and symlink escapes.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::SecurityError;

/// Confines `relative` strictly beneath `root`, rejecting traversal, absolute paths, and symlink escapes.
pub fn confine_relative_path(root: &Path, relative: &Path) -> Result<PathBuf, SecurityError> {
    let raw_str = relative.to_string_lossy();
    if raw_str.is_empty() || raw_str.contains('\0') {
        return Err(SecurityError::PathTraversal(
            "relative path must be non-empty and NUL-free".to_owned(),
        ));
    }
    if relative.is_absolute() {
        return Err(SecurityError::PathTraversal(
            "absolute paths are forbidden".to_owned(),
        ));
    }

    let canonical_root = fs::canonicalize(root)
        .map_err(|e| SecurityError::PathTraversal(format!("invalid root directory: {e}")))?;

    let mut clean = PathBuf::new();
    for comp in relative.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(SecurityError::PathTraversal(
                    "parent or root path components are forbidden".to_owned(),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(SecurityError::PathTraversal(
            "relative path resolved to empty".to_owned(),
        ));
    }

    let candidate = canonical_root.join(&clean);
    verify_existing_ancestor_confined(&canonical_root, &candidate)?;
    Ok(candidate)
}

fn verify_existing_ancestor_confined(
    canonical_root: &Path,
    candidate: &Path,
) -> Result<(), SecurityError> {
    let mut probe = candidate;
    while !probe.exists() {
        let Some(parent) = probe.parent() else {
            break;
        };
        probe = parent;
    }
    if probe.exists() {
        let resolved = fs::canonicalize(probe).map_err(|e| {
            SecurityError::PathTraversal(format!("cannot canonicalise ancestor: {e}"))
        })?;
        if !resolved.starts_with(canonical_root) {
            return Err(SecurityError::PathTraversal(
                "symlink or ancestor escapes confined root".to_owned(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-SEC-007
    #[test]
    fn confines_safe_paths_and_rejects_traversal_and_absolute_paths() {
        let base = std::env::temp_dir().join(format!("corvette_path_guard_{}", std::process::id()));
        let root = base.join("media");
        let sub = root.join("front_door");
        fs::create_dir_all(&sub).expect("create media root");

        let ok = confine_relative_path(&root, Path::new("front_door/clip.mp4")).expect("safe path");
        assert!(ok.ends_with("front_door/clip.mp4"));

        assert!(matches!(
            confine_relative_path(&root, Path::new("")),
            Err(SecurityError::PathTraversal(_))
        ));
        assert!(matches!(
            confine_relative_path(&root, Path::new(".")),
            Err(SecurityError::PathTraversal(_))
        ));
        assert!(matches!(
            confine_relative_path(&root, Path::new("../etc/passwd")),
            Err(SecurityError::PathTraversal(_))
        ));
        assert!(matches!(
            confine_relative_path(&root, Path::new("/etc/passwd")),
            Err(SecurityError::PathTraversal(_))
        ));
        assert!(matches!(
            confine_relative_path(&root, Path::new("a\0b")),
            Err(SecurityError::PathTraversal(_))
        ));

        #[cfg(unix)]
        {
            let outside = base.join("outside");
            fs::create_dir_all(&outside).expect("create outside dir");
            let link_path = root.join("escape_link");
            std::os::unix::fs::symlink(&outside, &link_path).expect("create symlink");
            assert!(matches!(
                confine_relative_path(&root, Path::new("escape_link/secret.txt")),
                Err(SecurityError::PathTraversal(_))
            ));
        }

        let _ = fs::remove_dir_all(&base);
    }
}
