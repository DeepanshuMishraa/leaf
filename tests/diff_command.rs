//! `leaf diff` reports a checkout it can't read before it opens a view.

#![cfg(unix)]

use std::process::{Command, Output};

/// Runs `leaf diff` in a Sapling checkout with no `sl` on `PATH`.
fn diff_without_sapling(args: &[&str]) -> Output {
    let checkout = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    std::fs::create_dir(checkout.path().join(".sl")).unwrap();
    std::fs::write(checkout.path().join("file.txt"), "hello\n").unwrap();
    Command::new(env!("CARGO_BIN_EXE_leaf"))
        .arg("diff")
        .args(args)
        .current_dir(checkout.path())
        .env("PATH", bin.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("XDG_DATA_HOME", home.path())
        .output()
        .unwrap()
}

#[test]
fn a_sapling_checkout_without_sl_says_to_install_it() {
    for args in [&[][..], &["file.txt"], &["some-bookmark"], &["--branch"]] {
        let output = diff_without_sapling(args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(
            error.contains("Sapling (`sl`) isn't installed"),
            "{args:?}: {error}"
        );
    }
}
