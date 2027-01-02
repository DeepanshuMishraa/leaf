#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn leaf(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_leaf"));
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .current_dir(home);
    command
}

fn read_frame(from: &mut impl Read) -> Option<(u8, Vec<u8>)> {
    let mut header = [0u8; 5];
    if from.read_exact(&mut header).is_err() {
        return None;
    }
    let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    let mut body = vec![0u8; length];
    from.read_exact(&mut body).ok()?;
    Some((header[0], body))
}

#[test]
fn overlay_mode_requires_rex_outside_a_rex_pane() {
    let home = tempfile::tempdir().unwrap();
    let output = leaf(home.path())
        .args(["sim", "open", "--overlay", "TEST-UDID"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the overlay simulator floats over a Rex pane"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn terminal_mode_reports_missing_kitty_terminal_without_requiring_rex() {
    let home = tempfile::tempdir().unwrap();
    let output = leaf(home.path())
        .args(["sim", "open", "TEST-UDID"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Kitty graphics"),
        "unexpected stderr: {stderr}"
    );
    assert!(
        !stderr.contains("open the simulator from a Rex pane"),
        "terminal mode should not require Rex: {stderr}"
    );
}

#[test]
fn terminal_surface_helper_starts_and_closes_on_ctrl_q_and_ctrl_c_without_rex() {
    let home = tempfile::tempdir().unwrap();
    let check = leaf(home.path()).args(["sim", "--check"]).output().unwrap();
    let check_stderr = String::from_utf8_lossy(&check.stderr);
    if !check.status.success() && check_stderr.contains("built without the simulator pane") {
        return;
    }
    assert!(
        check.status.success(),
        "leaf sim --check failed: {check_stderr}"
    );
    let helper = PathBuf::from(String::from_utf8_lossy(&check.stdout).trim());
    assert!(helper.is_file(), "missing helper at {}", helper.display());

    // Overlay mode (no LEAF_SIM_SURFACE=terminal) still requires REX_SESSION and REX_BLOCK.
    let overlay = Command::new(&helper)
        .env_clear()
        .env("HOME", home.path())
        .env("LEAF_SIM_UDID", "android-test")
        .env("LEAF_SIM_ADB", "/usr/bin/false")
        .env("LEAF_SIM_ANDROID_SERIAL", "test")
        .env("LEAF_SIM_LEAF_EXE", "/usr/bin/false")
        .env("LEAF_SIM_FLAT", "1")
        .output()
        .unwrap();
    assert_eq!(overlay.status.code(), Some(1));
    let overlay_stderr = String::from_utf8_lossy(&overlay.stderr);
    assert!(
        overlay_stderr.contains("needs REX_SESSION and REX_BLOCK"),
        "unexpected overlay stderr: {overlay_stderr}"
    );

    // Terminal mode runs without any Rex environment and closes on ctrl+q and ctrl+c.
    for close_key in ["q", "c"] {
        let socket = home.path().join(format!("sim-{close_key}.sock"));
        let mut child = Command::new(&helper)
            .env_clear()
            .env("HOME", home.path())
            .env("LEAF_SIM_SURFACE", "terminal")
            .env("LEAF_SIM_UDID", "android-test")
            .env("LEAF_SIM_NAME", "Test Phone")
            .env("LEAF_SIM_SOCKET", &socket)
            .env("LEAF_SIM_ADB", "/usr/bin/false")
            .env("LEAF_SIM_ANDROID_SERIAL", "test")
            .env("LEAF_SIM_LEAF_EXE", "/usr/bin/false")
            .env("LEAF_SIM_FLAT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();

        let (kind, body) = read_frame(&mut stdout).expect("expected initial helper message");
        assert_eq!(kind, b'J');
        let message: serde_json::Value = serde_json::from_slice(&body).unwrap();
        if message
            .get("failed")
            .and_then(|failed| failed.get("message"))
            .and_then(|msg| msg.as_str())
            .is_some_and(|msg| msg.contains("Metal"))
        {
            let _ = child.wait();
            return;
        }
        assert!(
            message.get("agent").is_some(),
            "expected initial agent query, got: {message}"
        );

        let quit = serde_json::json!({
            "op": "key",
            "key": "",
            "text": close_key,
            "mods": ["ctrl"],
        });
        writeln!(stdin, "{quit}").unwrap();
        stdin.flush().unwrap();

        let mut closed = false;
        while let Some((kind, body)) = read_frame(&mut stdout) {
            if kind == b'J'
                && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body)
                && value.get("closed").is_some()
            {
                closed = true;
                break;
            }
        }
        assert!(closed, "helper did not close on ctrl+{close_key}");
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "helper exited with {:?}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn identify_socket(path: &Path) -> Option<String> {
    let mut stream = UnixStream::connect(path).ok()?;
    let timeout = Some(Duration::from_millis(500));
    stream.set_read_timeout(timeout).ok()?;
    stream.set_write_timeout(timeout).ok()?;
    stream.write_all(b"{\"identify\":true}\n").ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    value.get("ok")?.as_str().map(str::to_owned)
}

#[test]
fn two_panes_can_share_a_device_and_hand_over_the_control_socket() {
    let home = tempfile::tempdir().unwrap();
    let check = leaf(home.path()).args(["sim", "--check"]).output().unwrap();
    let check_stderr = String::from_utf8_lossy(&check.stderr);
    if !check.status.success() && check_stderr.contains("built without the simulator pane") {
        return;
    }
    assert!(
        check.status.success(),
        "leaf sim --check failed: {check_stderr}"
    );
    let helper = PathBuf::from(String::from_utf8_lossy(&check.stdout).trim());
    let socket = home.path().join("shared.sock");

    let spawn = |udid: &str| {
        Command::new(&helper)
            .env_clear()
            .env("HOME", home.path())
            .env("LEAF_SIM_SURFACE", "terminal")
            .env("LEAF_SIM_UDID", udid)
            .env("LEAF_SIM_NAME", "Test Phone")
            .env("LEAF_SIM_SOCKET", &socket)
            .env("LEAF_SIM_ADB", "/usr/bin/false")
            .env("LEAF_SIM_ANDROID_SERIAL", "test")
            .env("LEAF_SIM_LEAF_EXE", "/usr/bin/false")
            .env("LEAF_SIM_FLAT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };

    let mut first = spawn("android-first");
    let mut first_in = first.stdin.take().unwrap();
    let mut first_out = first.stdout.take().unwrap();
    let (kind, body) = read_frame(&mut first_out).expect("expected initial message from pane 1");
    assert_eq!(kind, b'J');
    let message: serde_json::Value = serde_json::from_slice(&body).unwrap();
    if message
        .get("failed")
        .and_then(|failed| failed.get("message"))
        .and_then(|msg| msg.as_str())
        .is_some_and(|msg| msg.contains("Metal"))
    {
        let _ = first.wait();
        return;
    }
    assert!(message.get("agent").is_some());

    let deadline = Instant::now() + Duration::from_secs(5);
    while identify_socket(&socket).as_deref() != Some("android-first") {
        assert!(
            Instant::now() < deadline,
            "pane 1 never bound the control socket"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Second pane opens on the same socket path with a distinct id so we can
    // confirm failover after pane 1 closes.
    let mut second = spawn("android-second");
    let mut second_in = second.stdin.take().unwrap();
    let mut second_out = second.stdout.take().unwrap();
    let (kind, body) = read_frame(&mut second_out).expect("expected initial message from pane 2");
    assert_eq!(kind, b'J');
    let message: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(message.get("agent").is_some());
    assert_eq!(identify_socket(&socket).as_deref(), Some("android-first"));

    let quit = "{\"op\":\"key\",\"key\":\"\",\"text\":\"q\",\"mods\":[\"ctrl\"]}\n";
    first_in.write_all(quit.as_bytes()).unwrap();
    first_in.flush().unwrap();
    while let Some((kind, body)) = read_frame(&mut first_out) {
        if kind == b'J'
            && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body)
            && value.get("closed").is_some()
        {
            break;
        }
    }
    assert!(first.wait_with_output().unwrap().status.success());

    let failover = Instant::now() + Duration::from_secs(5);
    while identify_socket(&socket).as_deref() != Some("android-second") {
        assert!(
            Instant::now() < failover,
            "pane 2 did not claim the control socket after pane 1 closed"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    second_in.write_all(quit.as_bytes()).unwrap();
    second_in.flush().unwrap();
    while let Some((kind, body)) = read_frame(&mut second_out) {
        if kind == b'J'
            && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body)
            && value.get("closed").is_some()
        {
            break;
        }
    }
    assert!(second.wait_with_output().unwrap().status.success());
}
