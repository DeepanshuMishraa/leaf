//! `leaf review` run without a terminal, as an agent runs it, checks the
//! changes before it opens a pane.
//!
//! These runs have no multiplexer to open a pane in. A review that gets as far
//! as opening one fails with exit code 2 and says there's nowhere to open it.

#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

const NOWHERE: &str = "There's nowhere to open the review";

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=Leaf", "-c", "user.email=leaf@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A Git repository on `main` with one commit and no changes.
fn repository() -> TempDir {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(repo.path().join("file.txt"), "before\n").unwrap();
    git(repo.path(), &["add", "file.txt"]);
    git(repo.path(), &["commit", "--quiet", "--message=First"]);
    repo
}

/// Runs `leaf review` in `repo` with no terminal and no multiplexer.
fn review(repo: &Path, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_leaf"));
    command
        .arg("review")
        .args(args)
        .current_dir(repo)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("XDG_DATA_HOME", home.path());
    // Without these, leaf can't reach the panes of whoever runs the tests.
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if ["REX_", "TMUX", "HERDR_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            command.env_remove(name.as_ref());
        }
    }
    command.output().unwrap()
}

/// Checks that the review failed with `message` before trying to open a pane.
fn assert_refused(output: &Output, message: &str) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(message), "{error}");
    assert!(!error.contains(NOWHERE), "{error}");
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn a_range_that_does_not_resolve_is_reported_before_a_pane_opens() {
    let repo = repository();
    assert_refused(
        &review(repo.path(), &["main...nosuch"]),
        "diff main...nosuch",
    );
}

#[test]
fn a_review_with_no_changes_is_reported_before_a_pane_opens() {
    let repo = repository();
    assert_refused(
        &review(repo.path(), &[]),
        "leaf: there are no changes to review in uncommitted changes. Name another source, such as --staged or --branch.",
    );
}

#[test]
fn waiting_for_a_review_that_cannot_load_reports_the_failure() {
    let repo = repository();
    assert_refused(
        &review(repo.path(), &["--wait", "main...nosuch"]),
        "diff main...nosuch",
    );
    assert_refused(
        &review(repo.path(), &["--wait"]),
        "there are no changes to review",
    );
}

#[test]
fn a_review_with_changes_goes_on_to_open_a_pane() {
    let repo = repository();
    std::fs::write(repo.path().join("file.txt"), "after\n").unwrap();
    for args in [&[][..], &["--wait"]] {
        let output = review(repo.path(), args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(NOWHERE), "{args:?}: {error}");
        assert_eq!(output.status.code(), Some(2), "{args:?}: {error}");
    }
}
