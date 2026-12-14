use std::fs;
use std::path::Path;

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) != Some("target") {
                collect_rs_files(&path, out);
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

// @REQ-SEC-001
#[test]
#[allow(clippy::expect_used)]
fn workspace_enforces_no_unsafe_and_supply_chain_policies() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");

    let root_cargo = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");
    assert!(root_cargo.contains("unsafe_code = \"deny\""));

    let deny_toml = fs::read_to_string(root.join("deny.toml")).expect("read deny.toml");
    assert!(deny_toml.contains("yanked = \"deny\""));
    assert!(deny_toml.contains("unmaintained = \"all\""));
    assert!(deny_toml.contains("unknown-registry = \"deny\""));

    let mut rs_files = Vec::new();
    collect_rs_files(&root.join("crates"), &mut rs_files);
    collect_rs_files(&root.join("bins"), &mut rs_files);
    assert!(!rs_files.is_empty());

    let forbidden_block = concat!("unsafe", " {");
    let forbidden_fn = concat!("unsafe", " fn ");
    let forbidden_cmd = concat!("Command", "::new(");
    for file in rs_files {
        if file.ends_with("security_boundaries.rs") {
            continue;
        }
        let content = fs::read_to_string(&file).expect("read rs file");
        assert!(
            !content.contains(forbidden_block) && !content.contains(forbidden_fn),
            "unexpected unsafe code in {}",
            file.display()
        );
        assert!(
            !content.contains(forbidden_cmd),
            "unexpected shell/process execution in {}",
            file.display()
        );
    }
}

// @REQ-SEC-007
#[test]
fn zero_shell_execution_policy_holds() {
    workspace_enforces_no_unsafe_and_supply_chain_policies();
}
