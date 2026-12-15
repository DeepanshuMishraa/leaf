//! Install, route and remove extensions in an empty home, without a network or a real Rex.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

struct Home {
    root: tempfile::TempDir,
    leaf: PathBuf,
}

impl Home {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("config/leaf")).unwrap();
        Self {
            root,
            leaf: env!("CARGO_BIN_EXE_leaf").into(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn config(&self, text: &str) {
        fs::write(self.path("config/leaf/config.toml"), text).unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.leaf);
        command
            .current_dir(self.root.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("DATABASE_URL", "postgres://example.invalid/test")
            .env("LEAF_TEST_PRIVATE", "not forwarded");
        command
    }

    fn call(&self, args: &[&str], ok: bool) -> Output {
        let result = self.command().args(args).output().unwrap();
        assert_eq!(result.status.success(), ok, "{args:?}: {result:?}");
        result
    }

    fn ok(&self, args: &[&str]) -> String {
        String::from_utf8(self.call(args, true).stdout).unwrap()
    }

    fn err(&self, args: &[&str]) -> String {
        String::from_utf8(self.call(args, false).stderr).unwrap()
    }

    fn installed(&self) -> Vec<Value> {
        serde_json::from_str(&self.ok(&["extension", "list", "--installed", "--json"])).unwrap()
    }

    fn program(&self, id: &str, version: &str, body: &str) {
        fs::create_dir_all(self.path("tool")).unwrap();
        fs::write(
            self.path("tool/extension.toml"),
            format!(
                r#"id = "{id}"
author = "Test team"
description = "Test command"
version = "{version}"
api = 1
executable = "show"
[settings.format]
type = "string"
default = "24h"
choices = ["12h","24h"]
[settings.seconds]
type = "boolean"
default = true
"#
            ),
        )
        .unwrap();
        executable(&self.path("tool/show"), body);
    }
}

fn executable(path: &Path, text: &str) {
    fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_community_program_runs_only_on_request_with_its_own_settings() {
    let home = Home::new();
    let marker = home.path("called");
    home.program(
        "clock",
        "1.0.0",
        &format!(
            r#"
test -z "$DATABASE_URL$LEAF_TEST_PRIVATE$HOME" || exit 10
test ! -e clock || exit 11
read -r request
printf '%s' "$request" > "{}"
echo '{{"text":"first frame"}}'"#,
            marker.display()
        ),
    );
    home.config("[extensions.clock]\nformat='12h'\n[extensions.elsewhere]\nprivate='unrelated'\n");
    assert!(
        home.call(&["config", "check"], true)
            .stderr
            .starts_with(b"leaf: clock isn't installed")
    );
    assert!(!home.path("data/leaf/extensions").exists());
    assert!(
        home.ok(&["extension", "check", "tool"])
            .contains("valid API 1")
    );
    let warning = home.err(&["extension", "install", "./tool"]);
    assert!(
        warning.contains("not a sandbox")
            && warning.contains("Test team")
            && warning.contains("confirmation")
    );
    assert!(!home.installed().iter().any(|v| v["id"] == "clock"));
    home.ok(&["extension", "install", "./tool", "--yes"]);
    fs::remove_dir_all(home.path("tool")).unwrap();
    assert!(
        home.installed()
            .iter()
            .any(|v| v["id"] == "clock" && v["enabled"] == true)
    );
    assert!(
        home.ok(&["extension", "info", "clock"])
            .contains("[extensions.clock]")
    );
    home.ok(&["config", "check"]);
    home.ok(&["--help"]);
    home.ok(&["open", "--list", "."]);
    home.ok(&["plugin", "state"]);
    home.err(&["open", "missing.pdf"]);
    fs::write(home.path("clock"), "a file, not an extension").unwrap();
    home.ok(&["extension", "disable", "reader"]);
    assert!(
        home.err(&["clock"])
            .contains("leaf extension enable reader")
    );
    assert!(!marker.exists());
    assert_eq!(
        home.ok(&[
            "extension",
            "run",
            "clock",
            "--name",
            "two words",
            ";exit 4"
        ]),
        "first frame\n"
    );
    let request: Value = serde_json::from_slice(&fs::read(marker).unwrap()).unwrap();
    assert_eq!(
        request,
        json!({"api":1,"args":["--name","two words",";exit 4"],"settings":{"format":"12h","seconds":true}})
    );
}

#[test]
fn a_bad_setting_stops_only_its_extension_and_removal_keeps_the_table() {
    let home = Home::new();
    home.program("clock", "1.0.0", "exit 20");
    home.ok(&["extension", "install", "./tool", "--yes"]);
    let config = "[extensions.clock]\nformat='25h'\n";
    home.config(config);
    for args in [&["config", "check"][..], &["extension", "run", "clock"]] {
        let error = home.err(args);
        assert!(
            error.contains("extensions.clock.format")
                && error.contains("24h")
                && error.contains("12h"),
            "{error}"
        );
    }
    assert!(
        home.err(&["missing.md"])
            .contains("Could not read missing.md")
    );
    home.ok(&["extension", "disable", "clock"]);
    assert!(
        home.err(&["extension", "run", "clock"])
            .contains("leaf extension enable clock")
    );
    assert!(
        home.err(&["config", "check"])
            .contains("extensions.clock.format")
    );
    home.ok(&["extension", "remove", "clock"]);
    assert!(!home.installed().iter().any(|v| v["id"] == "clock"));
    home.ok(&["config", "check"]);
    assert_eq!(
        fs::read_to_string(home.path("config/leaf/config.toml")).unwrap(),
        config
    );
    assert!(
        home.err(&["extension", "run", "clock"])
            .contains("leaf extension install clock")
    );
    home.config("[reader]\nunknown_key=true\n[extensions.clock]\nformat='12h'");
    assert!(home.err(&["config", "check"]).contains("unknown_key"));
}

#[test]
fn updating_preserves_disablement_and_rollback_restores_verified_bytes() {
    let home = Home::new();
    let install = ["extension", "install", "./tool", "--yes"];
    home.program("clock", "1.0.0", r#"echo '{"text":"old"}'"#);
    home.ok(&install);
    let state = home.ok(&["rex", "state"]);
    home.ok(&["extension", "disable", "clock"]);
    assert_ne!(home.ok(&["rex", "state"]), state);
    home.program("clock", "2.0.0", r#"echo '{"text":"new"}'"#);
    home.ok(&install);
    assert!(
        home.err(&["extension", "run", "clock"])
            .contains("disabled")
    );
    home.ok(&["extension", "enable", "clock"]);
    assert_eq!(home.ok(&["extension", "run", "clock"]), "new\n");
    let folder = home.path("data/leaf/extensions/community/clock");
    assert_eq!(folder.read_dir().unwrap().count(), 2);
    home.ok(&["extension", "rollback", "clock"]);
    assert_eq!(home.ok(&["extension", "run", "clock"]), "old\n");
    let state: Value =
        serde_json::from_slice(&fs::read(home.path("data/leaf/extensions/state.json")).unwrap())
            .unwrap();
    let old = folder
        .join(state["packages"]["clock"]["sha256"].as_str().unwrap())
        .join("show");
    let new = folder
        .join(state["previous"]["clock"]["sha256"].as_str().unwrap())
        .join("show");
    fs::write(&new, "corrupt").unwrap();
    assert!(
        home.err(&["extension", "rollback", "clock"])
            .contains("changed")
    );
    assert_eq!(home.ok(&["extension", "run", "clock"]), "old\n");
    fs::remove_file(&old).unwrap();
    home.err(&["extension", "run", "clock"]);
    home.ok(&["extension", "remove", "clock"]);
    assert!(!old.exists() && !new.exists());
}

#[test]
fn a_missing_or_unsafe_program_cannot_replace_an_installed_copy() {
    let home = Home::new();
    let install = ["extension", "install", "./tool", "--yes"];
    home.program("clock", "1.0.0", r#"echo '{"text":"ok"}'"#);
    home.ok(&install);
    for name in [
        "board",
        "whiteboard",
        "rex",
        "plugin",
        "open",
        "../clock",
        "voice",
        "simulator",
    ] {
        home.program(name, "1.0.1", "exit 30");
        home.err(&install);
    }
    home.program("clock", "1.1.0", "exit 30");
    let file = home.path("tool/extension.toml");
    let text = fs::read_to_string(&file).unwrap();
    for invalid in [
        text.replace("api = 1", "api = 10"),
        text.replace("show", "../show"),
        text.replace("Test team", "New author"),
    ] {
        fs::write(&file, invalid).unwrap();
        home.err(&install);
    }
    fs::write(&file, text).unwrap();
    fs::remove_file(home.path("tool/show")).unwrap();
    home.err(&install);
    std::os::unix::fs::symlink("/bin/sh", home.path("tool/show")).unwrap();
    home.err(&install);
    assert_eq!(home.ok(&["extension", "run", "clock"]), "ok\n");
}

#[test]
fn disabled_agent_handoffs_are_quiet_but_commands_explain_how_to_restore_them() {
    let home = Home::new();
    for feature in ["agents", "sponsors"] {
        home.ok(&["extension", "disable", feature]);
    }
    for args in [
        &["agent", "setup", "--dry-run"][..],
        &["agents", "--list"],
        &["ask", "--title", "Q"],
        &["--browser-question", "nothing", "pane"],
        &["hook", "bogus"],
    ] {
        assert!(home.err(args).contains("leaf extension enable agents"));
    }
    for word in ["claude", "codex", "agy"] {
        let out = home.call(&["hook", word], true);
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
    }
    for name in ["sponsor", "sponsors"] {
        assert!(home.err(&[name]).contains("leaf extension enable sponsors"));
    }
    let help = home.ok(&["help"]);
    assert!(
        !help.contains("leaf agents") && !help.contains("leaf sponsor") && !help.contains("@ ask")
    );
    assert!(help.contains("leaf board") && help.contains("leaf plan"));
    assert!(home.err(&["extension", "run"]).contains("terminal"));
    assert!(home.err(&["extension", "manage"]).contains("terminal"));
}

#[test]
fn the_config_and_local_list_do_not_need_a_writable_data_directory() {
    let home = Home::new();
    fs::create_dir_all(home.path("data/leaf")).unwrap();
    fs::set_permissions(home.path("data/leaf"), fs::Permissions::from_mode(0o555)).unwrap();
    assert!(home.installed().iter().any(|item| item["id"] == "reader"));
    home.ok(&["config", "check"]);
    assert!(!home.path("data/leaf/extensions").exists());
    fs::set_permissions(home.path("data/leaf"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn built_in_details_show_how_to_open_files_and_what_can_be_removed() {
    let home = Home::new();
    let reader = home.ok(&["extension", "info", "reader"]);
    assert!(reader.contains("leaf open book.pdf"));
    assert!(reader.contains("disable it, but not remove"));
    assert!(!reader.contains("removes the file"));
    let models = home.ok(&["extension", "info", "models"]);
    assert!(models.contains("leaf open --model scene.glb"));
}

#[test]
fn disabling_board_covers_every_launch_route_but_not_explicit_reading() {
    let home = Home::new();
    let board = "sketch.excalidraw";
    let content = r#"{"type":"excalidraw","version":2,"elements":[{"id":"box","type":"rectangle","x":5,"y":8,"width":80,"height":24}],"files":{}}"#;
    fs::write(home.path(board), content).unwrap();
    let config = "[board]\nbackground='#abc'\n[extensions.board]\nforeground='#fff'\n[keys.board]\nquit='q'\n";
    home.config(config);
    home.ok(&["config", "check"]);
    home.ok(&["extension", "disable", "board"]);
    for args in [
        &["board"][..],
        &["whiteboard", board],
        &[board],
        &["board", board, "--export", "out.svg"],
    ] {
        assert!(home.err(args).contains("leaf extension enable board"));
    }
    assert!(!home.path("out.svg").exists());
    let help = home.ok(&["--help"]);
    assert!(!help.contains("leaf board") && !help.contains("Board keys:"));
    assert!(help.contains("leaf diff"));
    home.ok(&["extension", "disable", "reader"]);
    assert!(!home.ok(&["help"]).contains("leaf rex links"));
    assert!(home.err(&["rex", "links", "on"]).contains("enable reader"));
    for args in [
        &["open", board][..],
        &["--type", "txt", board],
        &["open", "board", "--type", "txt"],
    ] {
        assert!(home.err(args).contains("leaf extension enable reader"));
    }
    home.ok(&["extension", "enable", "reader"]);
    home.ok(&["extension", "enable", "board"]);
    assert!(home.ok(&["--help"]).contains("leaf board"));
    home.ok(&["board", board, "--export", "out.svg"]);
    assert!(home.path("out.svg").is_file());
    assert_eq!(fs::read_to_string(home.path(board)).unwrap(), content);
    assert_eq!(
        fs::read_to_string(home.path("config/leaf/config.toml")).unwrap(),
        config
    );
    assert!(
        home.err(&["extension", "remove", "board"])
            .contains("linked")
    );
    home.config("[board]\nbackground='#abc'\n[extensions.board]\nbackground='#fff'\n");
    assert!(
        home.err(&["config", "check"])
            .contains("both board.background and extensions.board.background")
    );
    assert!(
        home.err(&["missing.md"])
            .contains("Could not read missing.md")
    );
}

#[cfg(feature = "packages")]
#[test]
fn the_reader_profile_only_claims_the_reader_until_a_shared_tool_is_installed() {
    let mut home = Home::new();
    home.leaf = home.path("leaf");
    fs::hard_link(env!("CARGO_BIN_EXE_leaf-core"), &home.leaf)
        .or_else(|_| fs::copy(env!("CARGO_BIN_EXE_leaf-core"), &home.leaf).map(|_| ()))
        .unwrap();
    let dir = home.path("extensions");
    fs::create_dir(&dir).unwrap();
    executable(&dir.join("reader"), r#"echo "reader:$*""#);
    home.err(&["extension", "provision", "extensions", "reader"]);
    home.err(&[
        "extension",
        "provision",
        home.root.path().to_str().unwrap(),
        "reader",
    ]);
    let provision = ["extension", "provision", dir.to_str().unwrap(), "reader"];
    home.ok(&provision);
    assert_eq!(home.installed().len(), 1);
    assert!(
        home.ok(&["extension", "info", "reader"])
            .contains("after its last feature is removed")
    );
    assert!(home.err(&["docs", "help"]).contains("install docs"));
    home.ok(&["extension", "install", "docs"]);
    home.ok(&["extension", "remove", "reader"]);
    home.ok(&provision);
    assert_eq!(home.installed().len(), 1);
    assert_eq!(home.ok(&["docs", "help"]), "reader:docs help\n");
    assert!(home.err(&["open", "book.pdf"]).contains("install reader"));
    home.ok(&["extension", "remove", "docs"]);
    assert!(home.installed().is_empty());
    assert!(
        !home
            .path(&format!(
                "data/leaf/extensions/builtin/{}/{}/reader",
                env!("CARGO_PKG_VERSION"),
                env!("LEAF_TARGET")
            ))
            .exists()
    );
    home.leaf = env!("CARGO_BIN_EXE_leaf").into();
    assert!(
        home.err(&["book.pdf"])
            .contains("leaf extension enable reader")
    );
    assert!(
        home.installed()
            .iter()
            .any(|item| { item["id"] == "reader" && item["status"] == "disabled" })
    );
    home.ok(&["extension", "enable", "reader"]);
    assert!(home.err(&["book.pdf"]).contains("Could not read book.pdf"));
}

#[test]
fn presets_and_individual_switches_filter_the_picker_without_claiming_links() {
    let home = Home::new();
    for file in [
        "notes.md",
        "song.mp3",
        "data.xlsx",
        "model.obj",
        "db.sqlite",
        "image.png",
    ] {
        fs::write(home.path(file), []).unwrap();
    }
    home.ok(&["extension", "profile", "reader"]);
    let listing = home.ok(&["open", "--list", "."]);
    assert!(listing.contains("notes.md"));
    for file in [
        "song.mp3",
        "data.xlsx",
        "model.obj",
        "db.sqlite",
        "image.png",
    ] {
        assert!(!listing.contains(file));
    }
    assert!(
        home.err(&["open", "https://example.org/file.obj"])
            .contains("enable web")
    );
    assert!(
        home.err(&["open", "--database-url"])
            .contains("enable postgres")
    );
    assert!(
        home.err(&["open", "--model", "model.obj"])
            .contains("models")
    );
    assert!(home.err(&["voices", "--list"]).contains("enable aloud"));
    home.ok(&["extension", "enable", "sheets"]);
    assert!(home.ok(&["open", "--list", "."]).contains("data.xlsx"));
    home.ok(&["extension", "profile", "custom"]);
    assert!(home.err(&["open"]).contains("leaf extension list"));
    assert_eq!(home.ok(&["extension", "profile"]), "linked\n");
    home.ok(&["extension", "profile", "standard"]);
    assert!(home.ok(&["open", "--list", "."]).contains("song.mp3"));
}

#[cfg(feature = "packages")]
#[test]
fn modular_provision_is_atomic_and_remembers_disabled_and_removed_features() {
    let mut home = Home::new();
    home.leaf = home.path("leaf");
    fs::hard_link(env!("CARGO_BIN_EXE_leaf-core"), &home.leaf)
        .or_else(|_| fs::copy(env!("CARGO_BIN_EXE_leaf-core"), &home.leaf).map(|_| ()))
        .unwrap();
    let dir = home.path("extensions");
    fs::create_dir(&dir).unwrap();
    let provision = ["extension", "provision", dir.to_str().unwrap(), "standard"];
    assert!(home.installed().is_empty());
    assert!(
        home.err(&["board"])
            .contains("leaf extension install board")
    );
    let rows: Vec<Value> =
        serde_json::from_str(&home.ok(&["extension", "list", "--offline", "--json"])).unwrap();
    for row in rows.iter().filter(|row| row["status"] == "available") {
        let id = row["provider"].as_str().unwrap();
        executable(&dir.join(id), r#"echo "provider:$*""#);
    }
    fs::remove_file(dir.join("board")).unwrap();
    home.err(&provision);
    assert!(home.installed().is_empty());
    executable(&dir.join("board"), r#"echo "board:$*""#);
    home.ok(&provision);
    assert_eq!(home.ok(&["extension", "profile"]), "standard\n");
    assert_eq!(
        home.ok(&["board", "one.excalidraw"]),
        "board:board one.excalidraw\n"
    );
    home.ok(&["extension", "disable", "git"]);
    home.ok(&["extension", "remove", "board"]);
    let installed = home.path(&format!(
        "data/leaf/extensions/builtin/{}/{}/board",
        env!("CARGO_PKG_VERSION"),
        env!("LEAF_TARGET")
    ));
    assert!(!installed.exists());
    home.ok(&provision);
    assert!(home.err(&["whiteboard"]).contains("install board"));
    assert!(home.err(&["git", "status"]).contains("enable git"));
    assert_eq!(home.ok(&["docs", "help"]), "provider:docs help\n");
    home.ok(&["extension", "remove", "docs"]);
    assert!(home.err(&["docs", "help"]).contains("install docs"));
    home.ok(&["extension", "install", "docs"]);
    assert_eq!(home.ok(&["docs", "help"]), "provider:docs help\n");
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(home.ok(&["open", "file.md"]), "provider:open file.md\n");
    let path = home.path(&format!(
        "data/leaf/extensions/builtin/{}/{}/reader",
        env!("CARGO_PKG_VERSION"),
        env!("LEAF_TARGET")
    ));
    let hash_dir = path.read_dir().unwrap().next().unwrap().unwrap().path();
    let program = hash_dir.join("leaf");
    assert!(program.is_file(), "Rex expects leaf in the foreground");
    fs::write(program, "not the verified program").unwrap();
    assert!(
        home.err(&["open", "file.md"])
            .contains("leaf extension install reader")
    );
}
