#![cfg(unix)]
//! An extension installed before leaf reserved its name.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// Installs `clock` and `tea-time`, then renames `tea-time` to `id` on disk,
/// as an older leaf that didn't reserve that name would have left it.
fn with_later_reserved(id: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let clock = Path::new(env!("CARGO_MANIFEST_DIR")).join("extensions/community/clock");
    let tea = home.path().join("tea-time");
    fs::create_dir(&tea).unwrap();
    for entry in fs::read_dir(&clock).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), tea.join(entry.file_name())).unwrap();
    }
    let manifest = fs::read_to_string(tea.join("extension.toml")).unwrap();
    let renamed = manifest.replacen("id = \"clock\"", "id = \"tea-time\"", 1);
    assert_ne!(manifest, renamed);
    fs::write(tea.join("extension.toml"), renamed).unwrap();
    for folder in [&clock, &tea] {
        let folder = folder.to_str().unwrap();
        succeeds(leaf(
            home.path(),
            &["extension", "install", folder, "--yes"],
        ));
    }
    let store = home.path().join("data/leaf/extensions");
    let record = fs::read_to_string(store.join("state.json")).unwrap();
    fs::write(store.join("state.json"), record.replace("tea-time", id)).unwrap();
    fs::rename(
        store.join("community/tea-time"),
        store.join("community").join(id),
    )
    .unwrap();
    home
}

fn leaf(home: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_leaf"));
    command.current_dir(home).env_clear().args(args);
    for (name, folder) in [
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_RUNTIME_DIR", "runtime"),
        ("PATH", "bin"),
    ] {
        command.env(name, home.join(folder));
    }
    command.output().unwrap()
}

fn succeeds(output: Output) -> (String, String) {
    let text = |bytes| String::from_utf8(bytes).unwrap();
    let (out, err) = (text(output.stdout), text(output.stderr));
    assert!(output.status.success(), "{out}{err}");
    (out, err)
}

fn fails(output: Output) -> String {
    assert!(!output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn a_name_reserved_later_leaves_leaf_working_until_the_old_extension_is_removed() {
    for id in ["board", "whiteboard"] {
        let home = with_later_reserved(id);
        let leaf = |args: &[&str]| leaf(home.path(), args);
        let fix = format!("leaf extension remove {id}");

        let (list, _) = succeeds(leaf(&["extension", "list", "--installed"]));
        let community = |name: &str, status: &str| {
            list.lines().any(|line| {
                let mut words = line.split_whitespace();
                words.next() == Some(name) && words.next() == Some(status)
            })
        };
        assert!(community("clock", "enabled"), "{list}");
        assert!(community(id, "blocked"), "{list}");
        assert!(community("board", "enabled"), "{list}");

        let config = home.path().join("config/leaf");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            format!("[extensions.{id}]\nunknown = true\n"),
        )
        .unwrap();
        let (_, err) = succeeds(leaf(&["config", "check"]));
        assert!(err.contains(&fix), "{err}");
        assert!(!err.contains("isn't installed"), "{err}");
        fs::remove_file(config.join("config.toml")).unwrap();
        let (_, err) = succeeds(leaf(&["config", "check"]));
        assert!(err.contains(&fix), "{err}");

        let (info, _) = succeeds(leaf(&["extension", "info", id, "--offline"]));
        assert!(info.contains(&fix), "{info}");
        if id == "whiteboard" {
            for op in ["enable", "run", "update"] {
                let err = fails(leaf(&["extension", op, id]));
                assert!(err.contains(&fix), "{op}: {err}");
            }
        }

        let (out, _) = succeeds(leaf(&["extension", "remove", id]));
        assert!(out.contains("built-in"), "{out}");
        assert_eq!(out.contains("[extensions.board]"), id == "board", "{out}");
        let (_, err) = succeeds(leaf(&["config", "check"]));
        assert!(!err.contains(&fix), "{err}");
        let (list, _) = succeeds(leaf(&["extension", "list", "--installed"]));
        assert!(!list.contains("blocked"), "{list}");
        assert!(list.contains("clock"), "{list}");
    }
}
