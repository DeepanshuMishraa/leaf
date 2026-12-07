//! `leaf rex links on|off`: on macOS, a Markdown path `cmd`-clicked in Rex
//! opens in a Leaf pane beside the focused pane. Rex hands a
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
        // The helper passes the session Rex is showing and the opened file.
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
  <key>NSAppleEventsUsageDescription</key>
  <string>Leaf Links asks Rex which session is open so it can show Markdown next to the focused pane.</string>
  <key>UTImportedTypeDeclarations</key>
  <array>
    <dict>
      <key>UTTypeIdentifier</key><string>net.daringfireball.markdown</string>
      <key>UTTypeConformsTo</key><array><string>public.plain-text</string></array>
      <key>UTTypeTagSpecification</key>
      <dict>
        <key>public.filename-extension</key><array><string>md</string><string>markdown</string></array>
      </dict>
    </dict>
  </array>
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

fn fallback(current: &str, earlier: Option<String>) -> String {
    earlier
        .or_else(|| {
            let current = current.trim();
            (!current.is_empty() && !current.eq_ignore_ascii_case(BUNDLE_ID))
                .then(|| current.to_owned())
        })
        .unwrap_or_else(|| TEXTEDIT.to_owned())
}

fn focused_pane(view: &Value) -> Option<&str> {
    let active = view["active_window_id"].as_str()?;
    let window = view["windows"]
        .as_array()?
        .iter()
        .find(|window| window["window_id"].as_str() == Some(active))?;
    window["focused_block_id"].as_str()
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
        "Leaf Links is on. A Markdown path you cmd-click in Rex opens in a Leaf pane beside the focused pane. Allow Leaf Links to ask Rex for its active session if macOS prompts. Run `leaf rex links off` to undo it."
    ))
}

#[cfg(target_os = "macos")]
fn off() -> Result<String, String> {
    let app = bundle()?;
    let plist = std::fs::read_to_string(app.join("Contents/Info.plist"))
        .map_err(|_| "Leaf Links isn't on, so there's nothing to undo.".to_owned())?;
    let fallback = fallback("", fallback_in(&plist));
    if HELPER.is_empty() {
        return Err("this leaf was built without the Leaf Links helper. Reinstall leaf and retry `leaf rex links off`.".into());
    }
    // Use this build's helper even when the installed app is an older build.
    use std::os::unix::fs::PermissionsExt;
    let temporary = tempfile::tempdir().map_err(|e| format!("couldn't stage the helper: {e}"))?;
    let helper = temporary.path().join("leaf-links");
    std::fs::write(&helper, HELPER)
        .and_then(|()| std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| format!("couldn't stage the helper: {e}"))?;
    let restored = output(&helper, &["restore-handler", BUNDLE_ID, &fallback]).map_err(|e| {
        format!("Leaf Links is still installed. Retry `leaf rex links off` after resolving this error: {e}")
    })?;
    let _ = output(
        std::path::Path::new(LSREGISTER),
        &["-u", &app.display().to_string()],
    );
    std::fs::remove_dir_all(&app).map_err(|e| format!("couldn't remove {}: {e}", app.display()))?;
    match restored.trim() {
        "" => Ok("Leaf Links is off. Your current Markdown app is still the default.".into()),
        id if id == fallback => Ok(format!(
            "Leaf Links is off. Markdown opens in {fallback} again."
        )),
        _ => Ok(format!(
            "Leaf Links is off. {fallback} isn't installed anymore, so Markdown opens in TextEdit."
        )),
    }
}

#[cfg(target_os = "macos")]
fn open(session: &str, path: &str) -> Result<(), String> {
    use std::time::{Duration, Instant};

    use crate::agent::{rex_output, rex_run};

    let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    let view = rex_output(&owned(&["session", "inspect", "--json", "--", session]))?;
    let view: Value = serde_json::from_str(&view)
        .map_err(|e| format!("rex session inspect printed no JSON: {e}"))?;
    let pane = focused_pane(&view).ok_or("the Rex session has no focused pane")?;
    let listed = rex_output(&owned(&["block", "ls", "-s", pane, "--json"]))?;
    let listed: Value =
        serde_json::from_str(&listed).map_err(|e| format!("rex block ls printed no JSON: {e}"))?;
    let previous = previous_pane(&listed, pane);
    let leaf = std::env::current_exe().map_err(|e| format!("couldn't find this leaf: {e}"))?;
    let signal = tempfile::tempdir().map_err(|e| format!("couldn't prepare the preview: {e}"))?;
    let dir = std::path::Path::new(path)
        .parent()
        .map(|dir| dir.display().to_string())
        .unwrap_or_default();
    let leaf = leaf.display().to_string();
    let mut split = owned(&[
        "split",
        "-b",
        pane,
        "--split=right",
        "--focus=false",
        "--label",
        LABEL,
        "--json",
    ]);
    if !dir.is_empty() {
        split.extend(owned(&["-c", &dir]));
    }
    split.extend(owned(&[
        "--",
        &leaf,
        "--rex-link-preview",
        path,
        &signal.path().to_string_lossy(),
    ]));
    let created = rex_output(&split)?;
    let created: Value =
        serde_json::from_str(&created).map_err(|e| format!("rex split printed no JSON: {e}"))?;
    let preview = created["block_ids"][0]
        .as_str()
        .ok_or("Rex didn't report the new preview pane")?;

    let ready = signal.path().join("ready");
    let finished = signal.path().join("finished");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.is_dir() && !finished.is_dir() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !ready.is_dir() {
        let _ = rex_run(&owned(&["block", "close", preview]), None);
        return Err("Leaf couldn't start the Markdown preview".into());
    }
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
fn open(_session: &str, _path: &str) -> Result<(), String> {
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
        assert_eq!(
            fallback("com.example.new-default", Some("dev.zed.Zed".into())),
            "dev.zed.Zed"
        );
        assert_eq!(fallback("", None), TEXTEDIT);
        assert_eq!(fallback("app.dipxsy.leaf.links", None), TEXTEDIT);
    }

    #[test]
    fn reads_only_the_focused_pane_of_the_active_window() {
        let mut view = json!({
            "active_window_id": "window:2",
            "windows": [
                { "window_id": "window:1", "focused_block_id": "block:earlier" },
                { "window_id": "window:2", "focused_block_id": "block:active" },
            ],
        });
        assert_eq!(focused_pane(&view), Some("block:active"));
        view["windows"][1]["focused_block_id"] = Value::Null;
        assert_eq!(focused_pane(&view), None);
        view["active_window_id"] = json!("window:gone");
        assert_eq!(focused_pane(&view), None);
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
