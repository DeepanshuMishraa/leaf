use std::process::Command;

fn leaf(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_leaf"))
        .args(args)
        .output()
        .expect("run leaf")
}

#[test]
fn app_help_exposes_the_preview_workflow() {
    let output = leaf(&["app", "help"]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    for command in ["open", "snapshot", "tap", "fill", "screenshot", "relaunch"] {
        assert!(help.contains(command), "missing {command} in {help}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn app_watch_requires_a_build_command() {
    let output = leaf(&["app", "open", "Example.app", "--watch", "."]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--watch requires --build"));
}
