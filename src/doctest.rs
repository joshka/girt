//! Checks how documentation examples include the shared setup in this directory.

use std::path::{Path, PathBuf};

/// Rustdoc compiles the examples as one program, where a relative path does not resolve. It then
/// compiles every example separately, which is slow but doesn't fail.
#[test]
fn examples_include_shared_setup_by_absolute_path() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    assert_eq!(relative_includes(&root), Vec::<(PathBuf, String)>::new());
}

/// Finds doc comment lines that include a file by a plain string.
fn relative_includes(directory: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(relative_includes(&path));
            continue;
        }
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }

        let text = std::fs::read_to_string(&path).unwrap();
        let lines = text.lines().map(str::trim).filter(|line| {
            (line.starts_with("///") || line.starts_with("//!")) && line.contains("include!(\"")
        });
        found.extend(lines.map(|line| (path.clone(), line.to_owned())));
    }
    found
}
