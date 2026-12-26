//! The installed Git's version, for comparisons whose expected output depends on it.
use std::process::Command;

/// Whether the installed Git is at least `major.minor`.
pub fn git_at_least(major: u32, minor: u32) -> bool {
    let output = Command::new("git").arg("version").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let mut parts = text
        .trim_start_matches("git version ")
        .split('.')
        .map(|part| part.trim().parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (major, minor)
}
