//! Invariant checks for the crate itself: the dependency tree must stay free
//! of C-toolchain crates so the crate builds without a C compiler.

use std::process::Command;

const FORBIDDEN: [&str; 4] = ["cc", "cmake", "bindgen", "pkg-config"];

/// Parse the output of `cargo tree --prefix none` and return the forbidden
/// crate names that appear as whole-name matches.
fn find_violations(output: &str) -> Vec<&'static str> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('[') {
                return None;
            }
            let name = trimmed.split_whitespace().next()?;
            FORBIDDEN
                .iter()
                .copied()
                .find(|forbidden| name == *forbidden)
        })
        .collect()
}

#[test]
fn dependency_tree_has_no_c_toolchain_crates() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let output = Command::new(&cargo)
        .args([
            "tree",
            "-e",
            "normal,build",
            "--prefix",
            "none",
            "--locked",
            "--manifest-path",
        ])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .output()
        .expect("failed to run cargo tree");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "cargo tree failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let names = stdout
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('['))
        .filter_map(|line| line.split_whitespace().next())
        .collect::<Vec<_>>();
    assert!(
        names.contains(&"vault-disk"),
        "cargo tree output does not include vault-disk:\n{stdout}"
    );
    let violations = find_violations(&stdout);
    assert!(
        violations.is_empty(),
        "C-toolchain crates found in the dependency tree: {violations:?}\n{stdout}"
    );
}

#[test]
fn violation_check_rejects_listed_crates() {
    let dirty = "vault-disk v0.1.0\ncc v1.2.3\n";
    assert_eq!(find_violations(dirty), vec!["cc"]);

    let dirty_multi = "vault-disk v0.1.0\ncc v1.2.3\npkg-config v0.3.31\n";
    assert_eq!(find_violations(dirty_multi), vec!["cc", "pkg-config"]);
}

#[test]
fn violation_check_accepts_substring_names() {
    let output = "vault-disk v0.1.0\nlibcc v0.1.0\npackage-config v9.9.9\ncmake-format v0.1.0\n";
    assert!(find_violations(output).is_empty());
}

#[test]
fn violation_check_accepts_clean_output() {
    let output = "vault-disk v0.1.0\nserde v1.0.229\nsha2 v0.11.2\nthiserror v2.0.21\n";
    assert!(find_violations(output).is_empty());
}
