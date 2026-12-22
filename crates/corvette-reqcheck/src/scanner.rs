use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::ReqCheckError;
use crate::parser::is_valid_req_id;

/// Verifies that `traceability-matrix.md` contains every requirement ID and no unknown IDs.
pub fn verify_matrix(
    matrix_path: &Path,
    expected_ids: &BTreeSet<String>,
) -> Result<(), ReqCheckError> {
    let content = fs::read_to_string(matrix_path).map_err(|e| ReqCheckError::Io(e.to_string()))?;
    let matrix_ids = extract_req_tokens(&content, "REQ-");

    let missing: Vec<&String> = expected_ids.difference(&matrix_ids).collect();
    if !missing.is_empty() {
        return Err(ReqCheckError::MatrixMismatch(format!(
            "missing from matrix: {}",
            missing
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }

    let extra: Vec<&String> = matrix_ids.difference(expected_ids).collect();
    if !extra.is_empty() {
        return Err(ReqCheckError::MatrixMismatch(format!(
            "unknown IDs in matrix: {}",
            extra
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Ok(())
}

/// Scans `.rs`, `.ts`, and `.tsx` source/test files under `crates/`, `bins/`, `tests/`, and `web/`
/// for `@REQ-*` tags, returning verified requirement IDs and rejecting unknown tags.
pub fn scan_workspace_tags(
    workspace_root: &Path,
    valid_ids: &BTreeSet<String>,
) -> Result<BTreeSet<String>, ReqCheckError> {
    let mut verified = BTreeSet::new();
    for dir_name in ["crates", "bins", "tests", "web"] {
        let dir = workspace_root.join(dir_name);
        if dir.is_dir() {
            scan_dir_recursive(&dir, valid_ids, &mut verified)?;
        }
    }
    Ok(verified)
}

fn scan_dir_recursive(
    dir: &Path,
    valid_ids: &BTreeSet<String>,
    verified: &mut BTreeSet<String>,
) -> Result<(), ReqCheckError> {
    let entries = fs::read_dir(dir).map_err(|e| ReqCheckError::Io(e.to_string()))?;
    for entry in entries {
        let entry = entry.map_err(|e| ReqCheckError::Io(e.to_string()))?;
        let path = entry.path();
        if path.is_dir() {
            if !is_ignored_dir(&path) {
                scan_dir_recursive(&path, valid_ids, verified)?;
            }
            continue;
        }
        if is_scannable_file(&path) {
            scan_file_tags(&path, valid_ids, verified)?;
        }
    }
    Ok(())
}

fn is_ignored_dir(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|n| n.to_str()),
        Some("target" | "node_modules" | ".git")
    )
}

fn is_scannable_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("rs" | "ts" | "tsx")
    )
}

fn scan_file_tags(
    path: &Path,
    valid_ids: &BTreeSet<String>,
    verified: &mut BTreeSet<String>,
) -> Result<(), ReqCheckError> {
    let content = fs::read_to_string(path).map_err(|e| ReqCheckError::Io(e.to_string()))?;
    let tags = extract_req_tokens(&content, "@REQ-");
    let file_str = path.display().to_string();
    for tag in tags {
        if !valid_ids.contains(&tag) {
            return Err(ReqCheckError::UnknownRequirementTag {
                tag,
                file: file_str,
            });
        }
        verified.insert(tag);
    }
    Ok(())
}

/// Extracts valid `REQ-XXX-NNN` tokens prefixed by `prefix` (`"REQ-"` or `"@REQ-"`).
pub(crate) fn extract_req_tokens(text: &str, prefix: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut rest = text;
    while let Some(idx) = rest.find(prefix) {
        let after_at = &rest[idx..];
        let req_slice = after_at.strip_prefix('@').unwrap_or(after_at);
        let token_len = req_slice
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
            .count();
        let candidate = &req_slice[..token_len];
        if is_valid_req_id(candidate) {
            found.insert(candidate.to_owned());
        }
        let advance = prefix.len().min(after_at.len());
        rest = &after_at[advance..];
    }
    found
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn extracts_req_tokens_with_and_without_at_prefix() {
        let text = "// @REQ-FND-001 and @REQ-SEC-005 and @REQ-BAD-12";
        let at_tokens = extract_req_tokens(text, "@REQ-");
        assert_eq!(
            at_tokens,
            BTreeSet::from(["REQ-FND-001".to_owned(), "REQ-SEC-005".to_owned()])
        );
    }

    #[test]
    fn detects_matrix_mismatches() {
        let root = tempfile::tempdir().expect("matrix workspace");
        let matrix = root.path().join("traceability-matrix.md");
        fs::write(&matrix, "| `REQ-FND-001` |").expect("write matrix");

        let expected = BTreeSet::from(["REQ-FND-001".to_owned(), "REQ-FND-002".to_owned()]);
        assert!(matches!(
            verify_matrix(&matrix, &expected),
            Err(ReqCheckError::MatrixMismatch(_))
        ));

        fs::write(&matrix, "| `REQ-FND-001` | `REQ-FND-002` | `REQ-XYZ-999` |")
            .expect("write extra matrix");
        assert!(matches!(
            verify_matrix(&matrix, &expected),
            Err(ReqCheckError::MatrixMismatch(_))
        ));
    }

    #[test]
    fn scans_only_sources_in_its_own_workspace() {
        const UNKNOWN: &str = concat!("// @", "REQ-NOPE-999\n");
        let expected = BTreeSet::from(["REQ-FND-001".to_owned()]);
        let stale = tempfile::tempdir().expect("sibling workspace");
        let stale_crates = stale.path().join("crates");
        fs::create_dir(&stale_crates).expect("sibling crates");
        let invalid = stale_crates.join("lib.rs");
        fs::write(&invalid, UNKNOWN).expect("stale source");

        let root = tempfile::tempdir().expect("clean workspace");
        let demo = root.path().join("crates/demo");
        let ignored = demo.join("target");
        fs::create_dir_all(&ignored).expect("ignored target");
        fs::write(ignored.join("ignored.rs"), UNKNOWN).expect("ignored source");
        fs::write(demo.join("notes.md"), UNKNOWN).expect("ignored notes");
        fs::write(demo.join("lib.rs"), concat!("// @", "REQ-FND-001")).expect("valid source");
        assert_eq!(
            scan_workspace_tags(root.path(), &expected),
            Ok(expected.clone())
        );
        assert_eq!(
            scan_workspace_tags(stale.path(), &expected),
            Err(ReqCheckError::UnknownRequirementTag {
                tag: "REQ-NOPE-999".to_owned(),
                file: invalid.display().to_string(),
            })
        );
    }
}
