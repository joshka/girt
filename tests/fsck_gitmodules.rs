//! `.gitmodules` checks compared with `git fsck` on original fixtures under isolated configuration.
#[path = "support/apply_git.rs"]
mod support;

use std::collections::BTreeSet;
use std::path::Path;

use girt::fsck::{ObjectFinding, Options, Severity};
use girt::{ObjectFormat, ObjectId, Repository};
use rstest::rstest;

const URL: &[u8] = b"[submodule \"a\"]\n\turl = -x\n";

#[rstest]
#[case::accepted(b"[submodule \"a\"]\n\tpath = a\n\turl = ../a\n", &[])]
#[case::name(b"[submodule \"../../x\"]\n\turl = x\n", &["gitmodulesName"])]
#[case::url(URL, &["gitmodulesUrl"])]
#[case::path(b"[submodule \"a\"]\n\tpath = -x\n", &["gitmodulesPath"])]
#[case::update(b"[submodule \"a\"]\n\tupdate = !x\n", &["gitmodulesUpdate"])]
#[case::syntax(b"[submodule\n", &["gitmodulesParse"])]
#[case::before_syntax_error(
    b"[submodule \"a\"]\n\turl = -x\n[bad\n",
    &["gitmodulesParse", "gitmodulesUrl"],
)]
#[case::before_first_section(b"x\n[submodule \"a\"]\n\turl = -x\n", &["gitmodulesUrl"])]
#[case::after_unnamed_section(b"[.x]\n[submodule \"a\"]\n\turl = -x\n", &["gitmodulesUrl"])]
#[case::after_carriage_return(b"\r[submodule\r\"a\"]\rurl =\r-x\n", &["gitmodulesUrl"])]
#[case::after_nul(b"[submodule \"a\"]\n\tx = a\0b\n\turl = -x\n", &["gitmodulesUrl"])]
fn contents_match_git(#[case] contents: &[u8], #[case] expected: &[&str]) {
    let root = repository();
    let blob = write(root.path(), "blob", contents);
    write_tree(root.path(), &[("100644", ".gitmodules", blob)]);

    let findings = git_findings(root.path());

    assert_eq!(ids(&findings), expected);
    assert_eq!(girt_findings(root.path()), findings);
}

#[rstest]
#[case::file("100644", ".gitmodules", &["gitmodulesUrl"])]
#[case::executable("100755", ".gitmodules", &["gitmodulesUrl"])]
#[case::symlink("120000", ".gitmodules", &["gitmodulesSymlink"])]
#[case::ascii_case("100644", ".GITMODULES", &["gitmodulesUrl"])]
#[case::ntfs_stream("100644", ".gitmodules::$DATA", &["gitmodulesUrl"])]
#[case::ntfs_short_name("100644", "gitmod~1", &["gitmodulesUrl"])]
#[case::hfs_ignorable("100644", ".git\u{200c}modules", &["gitmodulesUrl"])]
#[case::hfs_symlink("120000", ".git\u{200c}modules", &["gitmodulesSymlink"])]
#[case::other_name("100644", "modules", &[])]
fn names_match_git(#[case] mode: &str, #[case] name: &str, #[case] expected: &[&str]) {
    let root = repository();
    let blob = write(root.path(), "blob", URL);
    write_tree(root.path(), &[(mode, name, blob)]);

    let findings = git_findings(root.path());

    assert_eq!(ids(&findings), expected);
    assert_eq!(girt_findings(root.path()), findings);
}

#[test]
fn subdirectory_file_matches_git() {
    let root = repository();
    let blob = write(root.path(), "blob", URL);
    let tree = write_tree(root.path(), &[("100644", ".gitmodules", blob)]);
    write_tree(root.path(), &[("40000", "a", tree)]);

    let findings = git_findings(root.path());

    assert_eq!(ids(&findings), ["gitmodulesUrl"]);
    assert_eq!(girt_findings(root.path()), findings);
}

#[test]
fn directory_matches_git() {
    let root = repository();
    let tree = write_tree(root.path(), &[]);
    write_tree(root.path(), &[("40000", ".gitmodules", tree)]);

    let findings = git_findings(root.path());

    assert_eq!(ids(&findings), ["gitmodulesBlob"]);
    assert_eq!(girt_findings(root.path()), findings);
}

#[test]
fn missing_file_matches_git() {
    let root = repository();
    let blob = ObjectId::for_blob(ObjectFormat::Sha1, b"missing");
    write_tree(root.path(), &[("100644", ".gitmodules", blob)]);

    let findings = git_findings(root.path());

    assert_eq!(ids(&findings), ["gitmodulesMissing"]);
    assert_eq!(girt_findings(root.path()), findings);
}

/// Git applies the threshold to a packed object's size; for loose objects it depends on zlib.
#[test]
fn oversized_file_matches_git() {
    let root = repository();
    let blob = write(root.path(), "blob", &[URL, &[b'#'; 1024]].concat());
    let tree = write_tree(root.path(), &[("100644", ".gitmodules", blob)]);
    let tree = tree.to_string();
    support::git(root.path(), &["update-ref", "refs/tags/tree", &tree], b"");
    support::git(root.path(), &["repack", "-adq"], b"");
    support::git(root.path(), &["config", "core.bigFileThreshold", "1k"], b"");

    let findings = git_findings(root.path());

    assert_eq!(ids(&findings), ["gitmodulesLarge"]);
    assert_eq!(girt_findings(root.path()), findings);
}

#[rstest]
#[case::warning("fsck.gitmodulesUrl", "warn", &["gitmodulesUrl"])]
#[case::ignored("fsck.gitmodulesUrl", "ignore", &[])]
fn severity_matches_git(#[case] key: &str, #[case] value: &str, #[case] expected: &[&str]) {
    let root = repository();
    let blob = write(root.path(), "blob", URL);
    write_tree(root.path(), &[("100644", ".gitmodules", blob)]);
    support::git(root.path(), &["config", key, value], b"");

    let findings = git_findings(root.path());

    assert_eq!(ids(&findings), expected);
    assert_eq!(girt_findings(root.path()), findings);
}

/// Skipping the tree does not excuse the file it names, but skipping the file does.
#[rstest]
#[case::file(|blob, _| blob, &[])]
#[case::tree(|_, tree| tree, &["gitmodulesUrl"])]
fn skip_list_matches_git(
    #[case] skipped: fn(ObjectId, ObjectId) -> ObjectId,
    #[case] expected: &[&str],
) {
    let root = repository();
    let blob = write(root.path(), "blob", URL);
    let tree = write_tree(root.path(), &[("100644", ".gitmodules", blob)]);
    let list = root.path().join("skip-list");
    std::fs::write(&list, skipped(blob, tree).to_string()).unwrap();
    let list = list.to_str().unwrap();
    support::git(root.path(), &["config", "fsck.skipList", list], b"");

    let findings = git_findings(root.path());

    assert_eq!(ids(&findings), expected);
    assert_eq!(girt_findings(root.path()), findings);
}

#[test]
fn connectivity_only_skips_contents() {
    let root = repository();
    let blob = write(root.path(), "blob", URL);
    write_tree(root.path(), &[("100644", ".gitmodules", blob)]);
    let mut options = Options::default();
    options.connectivity_only = true;

    let report = Repository::open(root.path())
        .unwrap()
        .fsck_with(&options, &false.into())
        .unwrap();

    assert!(report.findings.is_empty(), "{:?}", report.findings);
}

fn repository() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    support::git(root.path(), &["init", "--bare", "--template=", "."], b"");
    root
}

fn write(root: &Path, kind: &str, payload: &[u8]) -> ObjectId {
    let args = ["hash-object", "-t", kind, "--literally", "-w", "--stdin"];
    let id = support::git(root, &args, payload);
    let id = std::str::from_utf8(&id).unwrap().trim();
    ObjectId::from_hex(ObjectFormat::Sha1, id).unwrap()
}

fn write_tree(root: &Path, entries: &[(&str, &str, ObjectId)]) -> ObjectId {
    let mut payload = Vec::new();
    for (mode, name, id) in entries {
        payload.extend_from_slice(format!("{mode} {name}\0").as_bytes());
        payload.extend_from_slice(id.as_bytes());
    }
    write(root, "tree", &payload)
}

/// `(message ID, severity, object)` for each `.gitmodules` diagnostic.
type Findings = BTreeSet<(String, String, String)>;

fn ids(findings: &Findings) -> Vec<&str> {
    findings.iter().map(|(id, ..)| id.as_str()).collect()
}

/// Reads lines such as `error in blob <id>: gitmodulesUrl: disallowed submodule url: -x`.
fn git_findings(root: &Path) -> Findings {
    let output = support::git_output(root, &["fsck", "--no-dangling"], b"");
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ": ");
            let (object, message) = (parts.next()?, parts.next()?);
            let mut words = object.split(' ');
            let (severity, id) = (words.next()?, words.next_back()?);
            message
                .starts_with("gitmodules")
                .then(|| (message.to_owned(), severity.to_owned(), id.to_owned()))
        })
        .collect()
}

fn girt_findings(root: &Path) -> Findings {
    let report = Repository::open(root).unwrap().fsck().unwrap();
    report
        .findings
        .iter()
        .filter_map(|finding| match finding {
            ObjectFinding::Payload { id, finding } => Some((id, finding)),
            _ => None,
        })
        .map(|(id, finding)| {
            let severity = match finding.severity {
                Severity::Error => "error",
                _ => "warning",
            };
            let message = finding.message_id.as_str().to_owned();
            (message, severity.to_owned(), id.to_string())
        })
        .collect()
}
