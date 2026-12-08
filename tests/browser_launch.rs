#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn leaf(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_leaf"));
    command
        .env_clear()
        .env("HOME", dir)
        .env("PATH", dir)
        .current_dir(dir)
        .arg("browser");
    command
}

fn terminal_browser_stub(dir: &Path) {
    let path = dir.join("terminal-browser");
    fs::write(&path, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 42\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn the_browser_hands_the_pane_and_address_to_terminal_browser() {
    let dir = tempfile::tempdir().unwrap();
    terminal_browser_stub(dir.path());
    let output = leaf(dir.path()).arg("./local demo.html").output().unwrap();
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(output.stdout, b"open\n./local demo.html\n");

    let output = leaf(dir.path()).output().unwrap();
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(output.stdout, b"open\n");
}

#[test]
fn the_webkit_option_skips_terminal_browser() {
    let dir = tempfile::tempdir().unwrap();
    terminal_browser_stub(dir.path());
    let output = leaf(dir.path()).arg("--webkit").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

#[test]
fn a_missing_terminal_browser_uses_webkit_on_macos_and_reports_the_dependency_on_linux() {
    let dir = tempfile::tempdir().unwrap();
    let output = leaf(dir.path()).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let webkit = leaf(dir.path()).arg("--webkit").output().unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(output.stderr, webkit.stderr);
    } else {
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("Run `leaf browser setup` to install it"));
    }
}

#[test]
fn browser_setup_reuses_an_existing_install_and_preserves_the_install_alias() {
    let dir = tempfile::tempdir().unwrap();
    terminal_browser_stub(dir.path());
    for command in ["setup", "install"] {
        let output = leaf(dir.path()).arg(command).output().unwrap();
        assert!(output.status.success());
        assert!(
            output
                .stdout
                .starts_with(b"Terminal Browser is already installed.")
        );
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn post_install_version_is_safe_for_scripts_without_a_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_leaf"))
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", dir.path())
        .env("LEAF_OFFER_TERMINAL_BROWSER", "1")
        .arg("version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        concat!("leaf ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    assert!(output.stderr.is_empty());
}
