//! Machine-verifiable requirements parser and `@REQ-*` test traceability auditor.

mod parser;
mod scanner;

use std::collections::BTreeSet;
use std::path::Path;

use thiserror::Error;

pub use parser::{EpicSpec, RequirementSpec, load_epics};
pub use scanner::{scan_workspace_tags, verify_matrix};

/// Errors produced during requirements specification validation or traceability auditing.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReqCheckError {
    /// Filesystem I/O failure.
    #[error("i/o error: {0}")]
    Io(String),
    /// No requirement specification files were found.
    #[error("no epic requirement files found in '{0}'")]
    NoEpicsFound(String),
    /// Structural or semantic validation error in a requirement file.
    #[error("{file}: {message}")]
    InvalidSpec {
        /// Source file path or name.
        file: String,
        /// Validation failure message.
        message: String,
    },
    /// Duplicate requirement or epic identifier detected.
    #[error("duplicate identifier '{0}'")]
    DuplicateId(String),
    /// Traceability matrix is out of sync with requirement files.
    #[error("traceability matrix mismatch: {0}")]
    MatrixMismatch(String),
    /// A test annotation references a requirement ID that does not exist.
    #[error("unknown @REQ tag '{tag}' in '{file}'")]
    UnknownRequirementTag {
        /// Unknown requirement ID.
        tag: String,
        /// Test file containing the tag.
        file: String,
    },
}

/// Summary report returned after validating requirements and scanning test tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceabilityReport {
    /// Total validated domain epics.
    pub total_epics: usize,
    /// Total validated requirements across all epics.
    pub total_requirements: usize,
    /// Distinct `@REQ-*` IDs referenced in workspace tests.
    pub verified_requirements: BTreeSet<String>,
}

/// Validates all requirement files in `req_dir`, cross-checks `traceability-matrix.md`,
/// and audits `@REQ-*` test tags under `workspace_root`.
pub fn verify_workspace(
    req_dir: &Path,
    workspace_root: &Path,
) -> Result<TraceabilityReport, ReqCheckError> {
    let epics = load_epics(req_dir)?;
    let req_ids: BTreeSet<String> = epics
        .iter()
        .flat_map(|e| e.requirements.iter().map(|r| r.id.clone()))
        .collect();

    let matrix_path = req_dir.join("traceability-matrix.md");
    if matrix_path.is_file() {
        verify_matrix(&matrix_path, &req_ids)?;
    }

    let verified_requirements = scan_workspace_tags(workspace_root, &req_ids)?;
    Ok(TraceabilityReport {
        total_epics: epics.len(),
        total_requirements: req_ids.len(),
        verified_requirements,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-CFG-001
    #[test]
    fn verifies_repository_requirements_directory_end_to_end() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        let req_dir = root.join("docs").join("requirements");

        let report = verify_workspace(&req_dir, root).expect("repo requirements valid");
        assert_eq!(report.total_epics, 15);
        assert_eq!(report.total_requirements, 93);
        assert!(report.verified_requirements.contains("REQ-FND-002"));
        assert!(report.verified_requirements.contains("REQ-SEC-005"));
    }
}
