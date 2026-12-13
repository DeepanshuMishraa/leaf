//! The Git workspace is a separate command with its own help and diagnostics.

use std::process::Command;

#[test]
fn git_help_works_outside_a_repository() {
    let temp = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_leaf"))
        .args(["git", "--help"])
        .current_dir(temp.path())
        .env("HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path())
        .env("XDG_DATA_HOME", temp.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: leaf git"));
}

#[test]
fn proposing_and_handing_off_are_local_and_leave_git_untouched() {
    use std::io::Write;
    use std::process::Stdio;
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cmd = |program: &str| {
        let mut c = Command::new(program);
        c.current_dir(root.path())
            .env("HOME", data.path())
            .env("XDG_CONFIG_HOME", data.path())
            .env("XDG_DATA_HOME", data.path())
            .env("GIT_CONFIG_NOSYSTEM", "1");
        c
    };
    let git = |args: &[&str]| {
        let out = cmd("git").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(root.path().join("file"), "before\n").unwrap();
    git(&["add", "file"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "Base",
    ]);
    std::fs::write(root.path().join("file"), "after\n").unwrap();
    let before = git(&["status", "--porcelain=v2", "-z"]);
    let output = cmd(env!("CARGO_BIN_EXE_leaf"))
        .args(["git", "status", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data_json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data_json["branch"], "main");
    let id = data_json["changes"][0]["hunks"][0]["id"].as_str().unwrap();
    let submit = |json: &str| {
        let mut child = cmd(env!("CARGO_BIN_EXE_leaf"))
            .args(["git", "propose"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(json.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let proposal =
        serde_json::json!({"groups":[{"message":"Update file","hunks":[id]}]}).to_string();
    let output = submit(&proposal);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!submit("{}").status.success());
    let report = cmd(env!("CARGO_BIN_EXE_leaf"))
        .args([
            "git",
            "handoff",
            "Change file",
            "--checks",
            "local tests passed",
            "--reply-to",
            "block:demo",
            "--message",
            "fix(file): Change it",
        ])
        .output()
        .unwrap();
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    assert_eq!(before, git(&["status", "--porcelain=v2", "-z"]));
    assert_eq!(git(&["show", ":file"]), b"before\n");
    std::fs::write(root.path().join("file"), "revised\n").unwrap();
    assert!(!submit(&proposal).status.success());
    assert_eq!(git(&["show", ":file"]), b"before\n");
}
