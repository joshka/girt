//! `girt remote heads` over smart HTTP compared with `git ls-remote`, against a
//! loopback server that requires Basic authentication. Credentials come from a recording askpass
//! script; no real credential helper or terminal is used.
#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

use rstest::rstest;

// Stops the loopback server when the test ends, including on panic.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn server(repository: &Path, requests: &Path) -> (Server, String) {
    let mut child = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/fixtures/http/server.py"
        ))
        .arg(repository)
        .args(["--authorization", "Basic dTpw", "--requests"])
        .arg(requests)
        .arg("--owner")
        .arg(std::process::id().to_string())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3 required for the HTTP fixture");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port: u16 = line.trim().parse().expect("server port");
    (Server(child), format!("http://127.0.0.1:{port}/repo"))
}

// Runs `program` with isolated configuration, no inherited Git or proxy variables, and `askpass`.
fn run(program: &str, args: &[&str], directory: &Path, askpass: &Path) -> Output {
    isolated(program, directory)
        .env("HOME", directory)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", askpass)
        .env_remove("SSH_AUTH_SOCK")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

// `program` in `directory` without inherited Git, proxy or askpass variables, and with isolated
// configuration.
fn isolated(program: &str, directory: &Path) -> Command {
    let mut command = Command::new(program);
    for (key, _) in std::env::vars_os() {
        let key_text = key.to_string_lossy().to_ascii_lowercase();
        if key_text.starts_with("git_") || key_text.ends_with("_proxy") || key_text == "ssh_askpass"
        {
            command.env_remove(key);
        }
    }
    command
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", directory.join("absent-config"));
    command
}

fn git(directory: &Path, args: &[&str]) {
    let output = isolated("git", directory)
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[rstest]
#[case::remote("local", "origin")]
#[case::url_in_repository("local", "URL")]
#[case::url_outside_repository(".", "URL")]
fn remote_heads_authenticates_like_git_ls_remote(#[case] directory: &str, #[case] target: &str) {
    let fixture = Fixture::new();
    let target = target.replace("URL", &fixture.url);

    let (git_output, git_questions) = fixture.run("git", &["ls-remote", &target], directory);
    let (girt_output, girt_questions) = fixture.run(
        env!("CARGO_BIN_EXE_girt"),
        &["remote", "heads", &target],
        directory,
    );

    assert!(git_output.contains("refs/tags/v1^{}"));
    assert_eq!(girt_output, git_output);
    assert_eq!(git_questions.lines().count(), 2);
    assert_eq!(girt_questions, git_questions);
}

#[test]
fn remote_heads_applies_url_settings_like_git_ls_remote() {
    let fixture = Fixture::new();
    let local = fixture.root().join("local");
    let server = fixture.url.strip_suffix("repo").unwrap();
    git(
        &local,
        &[
            "config",
            &format!("http.{server}.extraHeader"),
            "Authorization: Basic dTpw",
        ],
    );
    git(
        &local,
        &["config", &format!("url.{server}.insteadOf"), "short:"],
    );

    let (git_output, git_questions) = fixture.run("git", &["ls-remote", "short:repo"], "local");
    let (girt_output, girt_questions) = fixture.run(
        env!("CARGO_BIN_EXE_girt"),
        &["remote", "heads", "short:repo"],
        "local",
    );

    assert!(git_output.contains("refs/heads/main"));
    assert_eq!(girt_output, git_output);
    assert_eq!((girt_questions.as_str(), git_questions.as_str()), ("", ""));
}

#[rstest]
#[case::http("http://alice:secret@127.0.0.1:1/repo")]
#[case::unsupported("git://alice:secret@example.invalid/repo")]
fn remote_heads_failure_hides_the_password_in_a_url(#[case] url: &str) {
    let directory = tempfile::tempdir().unwrap();

    let output = run(
        env!("CARGO_BIN_EXE_girt"),
        &["remote", "heads", url],
        directory.path(),
        Path::new("/nonexistent/askpass"),
    );

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("listing the given URL"), "{stderr}");
    assert!(!stderr.contains("secret"), "{stderr}");
}

#[test]
fn remote_heads_refuses_a_url_in_an_unreadable_repository() {
    let directory = tempfile::tempdir().unwrap();
    git(
        directory.path(),
        &["init", "--quiet", "--bare", "upstream.git"],
    );
    git(directory.path(), &["init", "--quiet", "local"]);
    let local = directory.path().join("local");
    std::fs::write(local.join(".git/config"), "[broken\n").unwrap();

    for (program, arguments) in [
        ("git", ["ls-remote", "../upstream.git"].as_slice()),
        (
            env!("CARGO_BIN_EXE_girt"),
            &["remote", "heads", "../upstream.git"],
        ),
    ] {
        let output = run(
            program,
            arguments,
            &local,
            Path::new("/nonexistent/askpass"),
        );
        assert!(!output.status.success(), "{program}");
    }
}

/// A served repository, a `local` one whose `origin` is that server, and a recording askpass.
struct Fixture {
    scratch: tempfile::TempDir,
    _server: Server,
    url: String,
}

impl Fixture {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        let source = root.join("source");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "--quiet", "--initial-branch=main", "."]);
        git(
            &source,
            &["commit", "--quiet", "--allow-empty", "-m", "first"],
        );
        git(&source, &["tag", "-a", "-m", "tag", "v1"]);
        let bare = root.join("bare.git");
        git(root, &["clone", "--quiet", "--bare", "source", "bare.git"]);
        let (server, url) = server(&bare, &root.join("requests"));

        let local = root.join("local");
        std::fs::create_dir(&local).unwrap();
        git(&local, &["init", "--quiet", "."]);
        git(&local, &["remote", "add", "origin", &url]);
        let askpass = root.join("askpass");
        std::fs::write(
            &askpass,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{}/questions\"\n\
                 case \"$1\" in Username*) echo u;; *) echo p;; esac\n",
                root.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            scratch,
            _server: server,
            url,
        }
    }

    fn root(&self) -> &Path {
        self.scratch.path()
    }

    /// The output of a successful run in `directory`, and the questions it asked.
    fn run(&self, program: &str, args: &[&str], directory: &str) -> (String, String) {
        let questions = self.root().join("questions");
        std::fs::write(&questions, "").unwrap();
        let output = run(
            program,
            args,
            &self.root().join(directory),
            &self.root().join("askpass"),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        (
            String::from_utf8(output.stdout).unwrap(),
            std::fs::read_to_string(questions).unwrap(),
        )
    }
}
