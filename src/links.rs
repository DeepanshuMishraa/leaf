//! `leaf rex links on|off`: on macOS, a Markdown path `cmd`-clicked in Rex
//! opens in a Leaf pane beside the pane it was clicked in. Rex hands a
//! clicked file path to the default app for its type and tells its plugins
//! nothing, so `on` makes a small helper app (src/links.swift) the default
//! app for Markdown. When Rex is in front, the helper sends the file to
//! `leaf rex links open`. Anywhere else it sends it to the app that was the
//! default before, so Finder works as it did. `off` puts that app back.

// Only the macOS side and the tests use the helpers below.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::process::ExitCode;

use serde_json::Value;

/// The label of the pane a clicked file opens in. The next click replaces it.
const LABEL: &str = "leaf links";

/// The helper's bundle identifier.
const BUNDLE_ID: &str = "app.dipxsy.leaf.links";

/// Gets Markdown when no other app was its default.
const TEXTEDIT: &str = "com.apple.TextEdit";

/// Runs `leaf rex links ARGS`.
pub fn command(args: &[String]) -> ExitCode {
    let result = match args.first().map(String::as_str) {
        Some("on") => on(),
        Some("off") => off(),
        // The helper's way in: the Rex app in front, by its process ID, and
        // the file a click handed it.
        Some("open") if args.len() == 3 => open(&args[1], &args[2]).map(|()| String::new()),
        _ => {
            eprintln!("leaf: use leaf rex links on, or leaf rex links off to undo it.");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(message) => {
            if !message.is_empty() {
                println!("{message}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}

/// Escapes `text` for an XML string.
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The helper's Info.plist. It sends files to the leaf at `binary` when Rex
/// is in front, and to the app `fallback` names otherwise.
fn info_plist(binary: &str, fallback: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>leaf-links</string>
  <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
  <key>CFBundleName</key><string>Leaf Links</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSBackgroundOnly</key><true/>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>Markdown</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array><string>net.daringfireball.markdown</string></array>
    </dict>
  </array>
  <key>LeafBinary</key><string>{}</string>
  <key>LeafLinksFallback</key><string>{}</string>
</dict>
</plist>
"#,
        xml_escape(binary),
        xml_escape(fallback)
    )
}

/// The app an installed helper hands files to when Rex isn't in front.
fn fallback_in(plist: &str) -> Option<String> {
    let rest = plist.split("<key>LeafLinksFallback</key>").nth(1)?;
    let value = rest.trim_start().strip_prefix("<string>")?;
    let value = &value[..value.find("</string>")?];
    (!value.is_empty()).then(|| xml_unescape(value))
}

/// The app to hand files to when Rex isn't in front: the default for
/// Markdown now, unless that is already the helper, whose own fallback
/// then stays.
fn fallback(current: &str, earlier: Option<String>) -> String {
    let current = current.trim();
    if current.is_empty() || current.eq_ignore_ascii_case(BUNDLE_ID) {
        earlier.unwrap_or_else(|| TEXTEDIT.to_owned())
    } else {
        current.to_owned()
    }
}

/// The pane ID that `pane.copy_id` put on the clipboard.
fn pane_id(clipboard: &str) -> Option<&str> {
    let id = clipboard.trim();
    (id.starts_with("block:") && !id.contains(char::is_whitespace)).then_some(id)
}

/// The pane an earlier click opened, in the same window as `pane`.
fn previous_pane(listed: &Value, pane: &str) -> Option<String> {
    let blocks = listed["blocks"].as_array()?;
    let window = blocks
        .iter()
        .find(|block| block["block_id"].as_str() == Some(pane))?["window_id"]
        .as_str()?;
    blocks.iter().find(|block| {
        block["label"].as_str() == Some(LABEL)
            && block["window_id"].as_str() == Some(window)
            && block["placement"].as_str() == Some("placed")
    })?["block_id"]
        .as_str()
        .map(str::to_owned)
}

/// The ID of the Rex app client whose process is `pid`.
fn app_client(listed: &Value, pid: &str) -> Option<String> {
    let pid: i64 = pid.parse().ok()?;
    listed["clients"].as_array()?.iter().find(|client| {
        client["info"]["kind"].as_str() == Some("app")
            && client["principal"]["pid"].as_i64() == Some(pid)
    })?["client_id"]
        .as_str()
        .map(str::to_owned)
}

#[cfg(target_os = "macos")]
const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-links"));

#[cfg(target_os = "macos")]
const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

/// Where `on` puts the helper app.
#[cfg(target_os = "macos")]
fn bundle() -> Result<std::path::PathBuf, String> {
    let home = std::env::var_os("HOME")
        .ok_or("HOME is unset, so there's nowhere to put the Leaf Links app")?;
    Ok(std::path::PathBuf::from(home).join("Library/Application Support/leaf/Leaf Links.app"))
}

/// Runs `program` with `args` and returns what it printed.
#[cfg(target_os = "macos")]
fn output(program: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let ran = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("couldn't run {}: {e}", program.display()))?;
    if ran.status.success() {
        Ok(String::from_utf8_lossy(&ran.stdout).into_owned())
    } else {
        Err(format!(
            "{} {} failed: {}",
            program.display(),
            args.join(" "),
            String::from_utf8_lossy(&ran.stderr).trim()
        ))
    }
}

#[cfg(target_os = "macos")]
fn on() -> Result<String, String> {
    use std::fs;

    if HELPER.is_empty() {
        return Err("this leaf was built without the Leaf Links helper (Apple's Swift toolchain wasn't available). Install the Xcode Command Line Tools with `xcode-select --install`, then reinstall leaf.".into());
    }
    // Kept as run, not resolved: Homebrew's `bin/leaf` link survives an
    // upgrade, the versioned folder it points into doesn't.
    let binary = std::env::current_exe().map_err(|e| format!("couldn't find this leaf: {e}"))?;
    let app = bundle()?;
    let plist = app.join("Contents/Info.plist");
    let earlier = fs::read_to_string(&plist)
        .ok()
        .and_then(|text| fallback_in(&text));
    let helper = app.join("Contents/MacOS/leaf-links");
    // Written beside, then renamed into place: writing over a signed
    // executable leaves macOS holding its old signature, and it kills the
    // helper the next time it runs.
    let place = |path: &std::path::Path, bytes: &[u8], mode: u32| {
        use std::os::unix::fs::PermissionsExt;
        let partial = path.with_extension("partial");
        fs::create_dir_all(path.parent().unwrap_or(path))
            .and_then(|()| fs::write(&partial, bytes))
            .and_then(|()| fs::set_permissions(&partial, fs::Permissions::from_mode(mode)))
            .and_then(|()| fs::rename(&partial, path))
            .map_err(|e| {
                let _ = fs::remove_file(&partial);
                format!("couldn't write {}: {e}", path.display())
            })
    };
    place(&helper, HELPER, 0o755)?;
    let fallback = fallback(&output(&helper, &["handler"])?, earlier);
    place(
        &plist,
        info_plist(&binary.display().to_string(), &fallback).as_bytes(),
        0o644,
    )?;
    // The ad hoc signature has to cover the new Info.plist; without it the
    // helper still runs, so a failure here isn't fatal.
    let _ = output(
        std::path::Path::new("/usr/bin/codesign"),
        &["--force", "--sign", "-", &app.display().to_string()],
    );
    output(
        std::path::Path::new(LSREGISTER),
        &["-f", &app.display().to_string()],
    )?;
    output(&helper, &["set-handler", BUNDLE_ID])?;
    Ok(format!(
        "Leaf Links is on. A Markdown path you cmd-click in Rex opens in a Leaf pane beside the pane you clicked in. Anywhere else, Markdown opens in {fallback} as before. If macOS asks, choose to use Leaf Links for Markdown files. Run `leaf rex links off` to undo it."
    ))
}

#[cfg(target_os = "macos")]
fn off() -> Result<String, String> {
    let app = bundle()?;
    let plist = std::fs::read_to_string(app.join("Contents/Info.plist"))
        .map_err(|_| "Leaf Links isn't on, so there's nothing to undo.".to_owned())?;
    let fallback = fallback_in(&plist).unwrap_or_else(|| TEXTEDIT.to_owned());
    let helper = app.join("Contents/MacOS/leaf-links");
    // The earlier app may be gone by now; TextEdit is always there.
    let given = [fallback.as_str(), TEXTEDIT]
        .into_iter()
        .find(|id| output(&helper, &["set-handler", id]).is_ok());
    let _ = output(
        std::path::Path::new(LSREGISTER),
        &["-u", &app.display().to_string()],
    );
    std::fs::remove_dir_all(&app).map_err(|e| format!("couldn't remove {}: {e}", app.display()))?;
    const PICK: &str = "To choose another app, select a Markdown file in Finder, choose File > Get Info, pick the app under Open with, then click Change All.";
    match given {
        Some(id) if id == fallback => Ok(format!(
            "Leaf Links is off. Markdown opens in {fallback} again. If macOS asks, confirm it."
        )),
        Some(_) => Ok(format!(
            "Leaf Links is off. {fallback} isn't installed anymore, so Markdown opens in TextEdit. {PICK}"
        )),
        None => Err(format!(
            "Leaf Links is removed, but macOS didn't take a new default app for Markdown. {PICK}"
        )),
    }
}

/// Opens `path` in a Leaf pane beside the pane focused in the Rex app whose
/// process is `rex_pid`, in place of the one an earlier click opened there.
#[cfg(target_os = "macos")]
fn open(rex_pid: &str, path: &str) -> Result<(), String> {
    use crate::agent::{rex_output, rex_run};

    let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    let clients = rex_output(&owned(&["client", "ls", "--json"]))?;
    let clients: Value = serde_json::from_str(&clients)
        .map_err(|e| format!("rex client ls printed no JSON: {e}"))?;
    let client = app_client(&clients, rex_pid)
        .ok_or("the Rex app in front isn't connected to this Mac's Rex server")?;
    // Rex has no call that names the app's focused pane, but the app's own
    // Copy Pane ID action puts it on the clipboard. The helper saved the
    // clipboard before calling this and puts it back after. Emptied first,
    // so an ID copied earlier is never taken for the focused pane.
    let emptied = std::process::Command::new("/usr/bin/pbcopy")
        .stdin(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("couldn't empty the clipboard: {e}"))?;
    if !emptied.success() {
        return Err("couldn't empty the clipboard".into());
    }
    rex_run(
        &owned(&["-C", &client, "do", "--timeout", "4s", "pane.copy_id"]),
        None,
    )?;
    let copied = std::process::Command::new("/usr/bin/pbpaste")
        .output()
        .map_err(|e| format!("couldn't read the clipboard: {e}"))?;
    let copied = String::from_utf8_lossy(&copied.stdout);
    let pane = pane_id(&copied)
        .ok_or("Rex didn't say which pane is focused")?
        .to_owned();
    let listed = rex_output(&owned(&["block", "ls", "-s", &pane, "--json"]))?;
    let listed: Value =
        serde_json::from_str(&listed).map_err(|e| format!("rex block ls printed no JSON: {e}"))?;
    let previous = previous_pane(&listed, &pane);
    let leaf = std::env::current_exe().map_err(|e| format!("couldn't find this leaf: {e}"))?;
    let dir = std::path::Path::new(path)
        .parent()
        .map(|dir| dir.display().to_string())
        .unwrap_or_default();
    let leaf = leaf.display().to_string();
    let mut split = owned(&["split", "-b", &pane, "--split=right", "--label", LABEL]);
    if !dir.is_empty() {
        split.extend(owned(&["-c", &dir]));
    }
    split.extend(owned(&["--", &leaf, "open", path]));
    rex_run(&split, None)?;
    if let Some(previous) = previous {
        // The new pane is already up, so a pane that won't close only
        // leaves one more to close by hand.
        let _ = rex_run(&owned(&["block", "close", &previous]), None);
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn on() -> Result<String, String> {
    Err("leaf rex links needs macOS, where Rex opens a clicked file in its default app.".into())
}

#[cfg(not(target_os = "macos"))]
fn off() -> Result<String, String> {
    on()
}

#[cfg(not(target_os = "macos"))]
fn open(_rex_pid: &str, _path: &str) -> Result<(), String> {
    on().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_plist_names_the_leaf_and_the_fallback_and_escapes_them() {
        let plist = info_plist("/Users/a&b/<leaf>", "dev.zed.Zed");
        assert!(
            plist.contains("<key>LeafBinary</key><string>/Users/a&amp;b/&lt;leaf&gt;</string>")
        );
        assert!(plist.contains("<key>LSBackgroundOnly</key><true/>"));
        assert!(plist.contains("<string>net.daringfireball.markdown</string>"));
        assert!(plist.contains(&format!("<string>{BUNDLE_ID}</string>")));
        assert_eq!(fallback_in(&plist).as_deref(), Some("dev.zed.Zed"));
    }

    #[test]
    fn a_fallback_with_markup_reads_back_as_written() {
        let plist = info_plist("/leaf", "com.example.a&b");
        assert_eq!(fallback_in(&plist).as_deref(), Some("com.example.a&b"));
        assert_eq!(fallback_in("<plist></plist>"), None);
        assert_eq!(
            fallback_in("<key>LeafLinksFallback</key><string></string>"),
            None
        );
    }

    #[test]
    fn turning_it_on_twice_keeps_the_first_fallback() {
        assert_eq!(fallback("dev.zed.Zed\n", None), "dev.zed.Zed");
        assert_eq!(
            fallback("app.dipxsy.leaf.links", Some("dev.zed.Zed".into())),
            "dev.zed.Zed"
        );
        assert_eq!(
            fallback("APP.DIPXSY.LEAF.LINKS", Some("dev.zed.Zed".into())),
            "dev.zed.Zed"
        );
        assert_eq!(fallback("", None), TEXTEDIT);
        assert_eq!(fallback("app.dipxsy.leaf.links", None), TEXTEDIT);
    }

    #[test]
    fn the_rex_app_in_front_is_found_by_its_process() {
        let listed = json!({ "clients": [
            { "client_id": "client:cli", "info": { "kind": "cli" }, "principal": { "pid": 7 } },
            { "client_id": "client:mac", "info": { "kind": "app" }, "principal": { "pid": 7 } },
            { "client_id": "client:other", "info": { "kind": "app" }, "principal": { "pid": 9 } },
            { "client_id": "client:bare", "principal": { "pid": 11 } },
        ]});
        assert_eq!(app_client(&listed, "7").as_deref(), Some("client:mac"));
        assert_eq!(app_client(&listed, "9").as_deref(), Some("client:other"));
        assert_eq!(app_client(&listed, "11"), None);
        assert_eq!(app_client(&listed, "12"), None);
        assert_eq!(app_client(&listed, "not a pid"), None);
    }

    #[test]
    fn only_a_pane_id_is_taken_from_the_clipboard() {
        assert_eq!(pane_id("block:01a2\n"), Some("block:01a2"));
        assert_eq!(pane_id("hello"), None);
        assert_eq!(pane_id("block:1 and more"), None);
        assert_eq!(pane_id(""), None);
    }

    #[test]
    fn the_earlier_pane_is_found_only_in_the_clicked_window() {
        let listed = json!({ "blocks": [
            { "block_id": "block:agent", "window_id": "window:1", "label": "shell", "placement": "placed" },
            { "block_id": "block:old", "window_id": "window:1", "label": LABEL, "placement": "placed" },
            { "block_id": "block:other", "window_id": "window:2", "label": LABEL, "placement": "placed" },
            { "block_id": "block:lone", "window_id": "window:3", "label": "shell", "placement": "placed" },
        ]});
        assert_eq!(
            previous_pane(&listed, "block:agent").as_deref(),
            Some("block:old")
        );
        assert_eq!(previous_pane(&listed, "block:lone"), None);
        assert_eq!(previous_pane(&listed, "block:gone"), None);
        assert_eq!(previous_pane(&json!({}), "block:agent"), None);
    }
}
