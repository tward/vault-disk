//! Invariant checks for the crate itself:
//!
//! 1. the dependency tree has no C-toolchain crate, so the crate builds
//!    without a C compiler;
//! 2. every fsync call in `src/` is counted through
//!    `vault_disk::atomic::testkit`;
//! 3. the library alone, built without dev-dependencies, compiles and lints
//!    clean.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

const FORBIDDEN: [&str; 4] = ["cc", "cmake", "bindgen", "pkg-config"];

/// Extract crate names from `cargo tree --prefix none` output: the first
/// token of every line that is neither blank nor a bracketed section header.
fn crate_names(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('[') {
                return None;
            }
            trimmed.split_whitespace().next()
        })
        .collect()
}

/// Parse the output of `cargo tree --prefix none` and return the forbidden
/// crate names that appear as whole-name matches, in output order.
fn find_violations(output: &str) -> Vec<&'static str> {
    crate_names(output)
        .iter()
        .filter_map(|name| {
            FORBIDDEN
                .iter()
                .copied()
                .find(|forbidden| name == forbidden)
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
    let names = crate_names(&stdout);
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

/// The configuration a consumer builds, the library alone, must compile and
/// lint clean. Building only the library target leaves dev-dependencies out,
/// so the `failpoints` feature the self dev-dependency enables for test
/// targets is off here.
#[test]
fn library_alone_compiles_and_lints_clean() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let output = Command::new(&cargo)
        .args(["clippy", "--lib", "--locked", "--manifest-path"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .args(["--", "-D", "warnings"])
        .output()
        .expect("failed to run cargo clippy");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "the library built alone, without the failpoints feature, must compile and lint clean:\n{stderr}"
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

#[test]
fn violation_check_reads_lines_after_a_header() {
    let output = "vault-disk v0.1.0\n[build-dependencies]\ncc v1.2.3\n";
    assert_eq!(find_violations(output), vec!["cc"]);
    assert_eq!(crate_names(output), vec!["vault-disk", "cc"]);
}

#[test]
fn violation_check_reports_cmake() {
    let output = "vault-disk v0.1.0\ncmake v0.8.7\n";
    assert_eq!(find_violations(output), vec!["cmake"]);
}

#[test]
fn violation_check_reports_bindgen() {
    let output = "vault-disk v0.1.0\nbindgen v0.69.5\n";
    assert_eq!(find_violations(output), vec!["bindgen"]);
}

/// Whether `line` contains `sync_all` or `sync_data` as a whole identifier.
/// `sync_file_data`, `resync_data`, and `my_sync_all` are not matches.
fn contains_sync_identifier(line: &str) -> bool {
    ["sync_all", "sync_data"].iter().any(|needle| {
        line.match_indices(needle).any(|(idx, match_str)| {
            let before_ok = idx == 0 || {
                let c = line.as_bytes()[idx - 1];
                !c.is_ascii_alphanumeric() && c != b'_'
            };
            let after = idx + match_str.len();
            let after_ok = after == line.len() || {
                let c = line.as_bytes()[after];
                !c.is_ascii_alphanumeric() && c != b'_'
            };
            before_ok && after_ok
        })
    })
}

/// Line numbers (1-based) of non-comment lines that call `sync_all` or
/// `sync_data` but whose nearest preceding non-blank line is not a call to
/// `count_fsync()`.
fn uncounted_sync_violations(source: &str) -> Vec<usize> {
    let mut violations = Vec::new();
    let mut last_nonblank: Option<&str> = None;
    for (i, line) in source.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let is_comment = line.trim_start().starts_with("//");
        if !is_comment && contains_sync_identifier(line) {
            let counted = last_nonblank.is_some_and(|prev| {
                !prev.trim_start().starts_with("//") && prev.contains("count_fsync(")
            });
            if !counted {
                violations.push(i + 1);
            }
        }
        last_nonblank = Some(line);
    }
    violations
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for name in support::dir_entry_names(dir) {
        let path = dir.join(name);
        if std::fs::metadata(&path)
            .unwrap_or_else(|err| panic!("cannot read entry {}: {err}", path.display()))
            .is_dir()
        {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn every_sync_call_in_src_is_counted() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src, &mut files);
    files.sort();
    let mut sync_sites = 0usize;
    let mut violations: Vec<(PathBuf, usize)> = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file)
            .unwrap_or_else(|e| panic!("failed to read {file:?}: {e}"));
        for line in text.lines() {
            if !line.trim_start().starts_with("//") && contains_sync_identifier(line) {
                sync_sites += 1;
            }
        }
        for line in uncounted_sync_violations(&text) {
            violations.push((file.clone(), line));
        }
    }
    assert!(
        sync_sites > 0,
        "no sync_all/sync_data calls found under {}: scanning the wrong directory?",
        src.display()
    );
    assert!(
        violations.is_empty(),
        "uncounted fsync calls (each must be preceded by count_fsync()):\n{}",
        violations
            .iter()
            .map(|(file, line)| format!("{}:{}", file.display(), line))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn fsync_check_reports_only_uncounted_calls() {
    let uncounted = "fn main() {\n    f.sync_all();\n}\n";
    assert_eq!(uncounted_sync_violations(uncounted), vec![2]);

    let counted = "fn main() {\n    testkit::count_fsync();\n    f.sync_data();\n}\n";
    assert!(uncounted_sync_violations(counted).is_empty());

    let commented = "// f.sync_all();\nfn main() {}\n";
    assert!(uncounted_sync_violations(commented).is_empty());

    let commented_count = "fn main() {\n    // count_fsync();\n    f.sync_all();\n}\n";
    assert_eq!(uncounted_sync_violations(commented_count), vec![3]);

    let whole_identifier = "fn main() {\n    resync_data();\n    my_sync_all();\n}\n";
    assert!(uncounted_sync_violations(whole_identifier).is_empty());
}
