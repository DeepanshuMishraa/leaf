#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let root = std::env::temp_dir().join(format!(
            "leaf-config-{}-{}-{}",
            std::process::id(),
            stamp.as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("config/leaf")).unwrap();
        Self(root)
    }

    fn leaf(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_leaf"));
        command.current_dir(&self.0).env_clear();
        for (name, folder) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_RUNTIME_DIR", "runtime"),
            ("PATH", "bin"),
        ] {
            command.env(name, self.0.join(folder));
        }
        command
    }

    fn command(&self, target: &str) -> Command {
        let mut command = self.leaf();
        command.args(["open", target]);
        command
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn invalid_config_is_reported_before_document_loading() {
    let fixture = Fixture::new();
    let path = fixture.0.join("config/leaf/config.toml");
    for config in [
        "[reader]\nmax_width = 0",
        "[reader]\nmax_image_rows = 0",
        "[readre]",
        "[reader]\nmax_wdth = 90",
        "[reader",
    ] {
        fs::write(&path, config).unwrap();
        let output = fixture.command("missing.md").output().unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success(), "accepted {config:?}");
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("Could not load settings"), "{error}");
        assert!(!error.contains("Could not read missing.md"), "{error}");
    }
}

#[test]
fn config_check_accepts_hex_board_colors_and_points_to_bad_ones() {
    let fixture = Fixture::new();
    let path = fixture.0.join("config/leaf/config.toml");
    let check = |settings: &str| {
        fs::write(&path, format!("[board]\n{settings}\n")).unwrap();
        fixture.leaf().args(["config", "check"]).output().unwrap()
    };
    for valid in [
        "",
        "background = '#fff'",
        "foreground = '#1E1e1e'",
        "background = '#fff8e7'\nforeground = '#26345b'",
    ] {
        assert!(check(valid).status.success(), "{valid}");
    }
    for invalid in [
        "background = '#fffzz0'",
        "background = '#+1aabb'",
        "foreground = '123456'",
        "foreground = '#abcd'",
        "foreground = '#12345678'",
        "foreground = 42",
        "backgrond = '#fff'",
    ] {
        let output = check(invalid);
        assert!(!output.status.success(), "accepted {invalid}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(invalid), "{error}");
    }
}

#[test]
fn home_config_is_used_when_xdg_is_unset_or_empty() {
    let fixture = Fixture::new();
    let path = fixture.0.join("home/.config/leaf/config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "[reader]\nmax_width = 0").unwrap();
    for empty in [false, true] {
        let mut command = fixture.command("missing.md");
        command.env_remove("XDG_CONFIG_HOME");
        if empty {
            command.env("XDG_CONFIG_HOME", "");
        }
        let output = command.output().unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success());
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("reader.max_width"), "{error}");
    }
}

#[test]
fn postgres_urls_with_model_extensions_still_go_to_postgres() {
    let fixture = Fixture::new();
    for scheme in ["postgres", "postgresql"] {
        let output = fixture
            .command(&format!("{scheme}://localhost:invalid/assets.glb"))
            .output()
            .unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success());
        assert!(error.contains("PostgreSQL URL"), "{error}");
    }

    let output = fixture.command("assets.glb").output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(error.contains("3D model"), "{error}");
}

#[test]
fn a_sqlite_signature_takes_precedence_over_a_model_extension() {
    let fixture = Fixture::new();
    // A damaged database makes SQLite report an error before starting the TUI.
    let mut damaged = [0; 512];
    damaged[..16].copy_from_slice(b"SQLite format 3\0");
    fs::write(fixture.0.join("catalog.obj"), damaged).unwrap();
    let output = fixture.command("catalog.obj").output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(error.contains("SQLite"), "{error}");

    fs::write(
        fixture.0.join("triangle.obj"),
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
    )
    .unwrap();
    let output = fixture.command("triangle.obj").output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(error.contains("3D model"), "{error}");
}

#[test]
fn configured_agent_executables_are_listed_and_their_selection_stays_current() {
    let fixture = Fixture::new();
    let roo = fixture.0.join("bin/Roo");
    let fx = fixture.0.join("Agent Tools/fx");
    for program in [&roo, &fx] {
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(program, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        fixture.0.join("config/leaf/config.toml"),
        format!("[[agents]]\nname = \"Roo\"\n[[agents]]\nname = \"fx\"\nstart = [{fx:?}, \"{{prompt}}\"]\n"),
    )
    .unwrap();

    for (selection, id, path) in [("Roo", "roo", roo), ("fx", "fx", fx)] {
        let selected = fixture
            .leaf()
            .args(["agents", "--set", selection])
            .output()
            .unwrap();
        assert!(
            selected.status.success(),
            "{}",
            String::from_utf8_lossy(&selected.stderr)
        );
        let listed = fixture.leaf().args(["agents", "--list"]).output().unwrap();
        assert!(
            listed.status.success(),
            "{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&listed.stdout).unwrap();
        let row = rows.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row["detail"], "current");
        assert_eq!(row["subtitle"].as_str(), path.parent().unwrap().to_str());
    }
}
