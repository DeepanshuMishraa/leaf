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
#[cfg(target_os = "macos")]
use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

/// The label of the pane a clicked file opens in. The next click replaces it.
const LABEL: &str = "leaf links";

/// `[links] placement`: where a clicked file opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Placement {
    /// In a pane to the right of the focused pane, which keeps the focus.
    #[default]
    Beside,
    /// In a floating pane over the window. It takes the focus, so `q` closes
    /// it, and Rex's own keys dock it into the layout or move it to a tab.
    Floating,
}

/// Where a floating preview sits, as [x, y, w, h] fractions of the window.
const FLOATING_BOUNDS: [f64; 4] = [0.1, 0.06, 0.8, 0.88];

/// The `session.new_layer` request for a floating preview that runs
/// `command`. `rex split` can't float a pane, so this goes through `rex api call`.
/// `window` is the clicked window: left out, Rex would use whichever window is
/// active by the time the call lands.
fn floating_layer(session: &str, window: &str, dir: &str, command: &[&str]) -> Value {
    let mut options = json!({ "command": command });
    if !dir.is_empty() {
        options["cwd"] = json!(dir);
    }
    json!({
        "session_id": session,
        "window_id": window,
        "bounds": FLOATING_BOUNDS,
        "focus": true,
        "layout": { "block": {
            "flavor": "com.superlogical.terminal.shell",
            "label": LABEL,
            "options": options,
        }},
    })
}

/// The helper's bundle identifier.
const BUNDLE_ID: &str = "app.dipxsy.leaf.links";

/// Gets Markdown when no other app was its default.
const TEXTEDIT: &str = "com.apple.TextEdit";

/// Runs `leaf rex links ARGS`.
pub fn command(args: &[String]) -> ExitCode {
    let result = match args.first().map(String::as_str) {
        Some("on") => crate::Feature::Reader.require().and_then(|_| on()),
        Some("off") => off(),
        // The helper passes the session Rex is showing and the opened file.
        Some("open") if args.len() == 3 => crate::Feature::Reader
            .require()
            .and_then(|_| open(&args[1], &args[2])),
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
  <key>LeafVersion</key><string>{version}</string>
  <key>LeafBinary</key><string>{}</string>
  <key>LeafLinksFallback</key><string>{}</string>
</dict>
</plist>
"#,
        xml_escape(binary),
        xml_escape(fallback),
        version = env!("CARGO_PKG_VERSION"),
    )
}

/// The app an installed helper hands files to when Rex isn't in front.
fn fallback_in(plist: &str) -> Option<String> {
    plist_string(plist, "LeafLinksFallback")
}

fn plist_string(plist: &str, key: &str) -> Option<String> {
    let (_, rest) = plist.split_once(&format!("<key>{key}</key>"))?;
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

fn rex_session_id(session: &str) -> Option<&str> {
    // The Mac app can qualify a local session ID with the Rex server's ID.
    let id = session.rsplit('/').next()?;
    (!id.strip_prefix("session:")?.is_empty()).then_some(id)
}

fn previous_previews<'a>(listed: &'a Value, pane: &str) -> Vec<&'a str> {
    let Some(blocks) = listed["blocks"].as_array() else {
        return Vec::new();
    };
    let Some(window) = blocks
        .iter()
        .find(|block| block["block_id"].as_str() == Some(pane))
        .and_then(|block| block["window_id"].as_str())
    else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|block| {
            block["label"].as_str() == Some(LABEL)
                && block["window_id"].as_str() == Some(window)
                && block["placement"].as_str() == Some("placed")
        })
        .filter_map(|block| block["block_id"].as_str())
        .collect()
}

#[cfg(target_os = "macos")]
const HELPER: &[u8] = leaf_assets::LINKS_HOST;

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
fn bundle_lockfile(app: &Path) -> Result<fs::File, String> {
    let parent = app.parent().expect("the helper bundle has a parent");
    fs::create_dir_all(parent)
        .map_err(|e| format!("couldn't create the Leaf Links folder: {e}"))?;
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join(".leaf-links.lock"))
        .map_err(|e| format!("couldn't open the Leaf Links lock: {e}"))
}

#[cfg(target_os = "macos")]
fn bundle_lock(app: &Path) -> Result<fs::File, String> {
    let lock = bundle_lockfile(app)?;
    lock.lock()
        .map_err(|e| format!("couldn't lock Leaf Links: {e}"))?;
    Ok(lock)
}

#[cfg(target_os = "macos")]
fn read_bundle_plist(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(plist) => Ok(plist),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!(
            "couldn't read Leaf Links settings at {}: {e}",
            path.display()
        )),
    }
}

#[cfg(target_os = "macos")]
fn install_bundle(app: &Path, binary: &Path, fallback: &str) -> Result<(), String> {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};

    if HELPER.is_empty() {
        return Err("this leaf was built without the Leaf Links helper. Install Apple's Swift toolchain and reinstall leaf.".into());
    }
    let contents = app.join("Contents");
    let plist = info_plist(&binary.to_string_lossy(), fallback);
    if contents.join("MacOS/leaf-links").is_file()
        && fs::read_to_string(contents.join("Info.plist"))
            .as_deref()
            .ok()
            == Some(plist.as_str())
    {
        return Ok(());
    }

    let stage = || -> std::io::Result<_> {
        let temporary =
            tempfile::tempdir_in(app.parent().expect("the helper bundle has a parent"))?;
        let staged_app = temporary.path().join("Leaf Links.app");
        let work = staged_app.join("Contents");
        let executable = work.join("MacOS/leaf-links");
        fs::create_dir_all(work.join("MacOS"))?;
        crate::helper::write_gzip(&executable, HELPER)?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
        fs::write(work.join("Info.plist"), plist)?;
        Ok((temporary, staged_app))
    };
    let (_temporary, staged_app) =
        stage().map_err(|e| format!("couldn't stage Leaf Links: {e}"))?;
    output(
        Path::new("/usr/bin/codesign"),
        &["--force", "--sign", "-", &staged_app.to_string_lossy()],
    )?;
    if !app.exists() {
        return fs::rename(&staged_app, app)
            .map_err(|e| format!("couldn't install Leaf Links: {e}"));
    }
    let from =
        std::ffi::CString::new(staged_app.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let to = std::ffi::CString::new(app.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // Keep the previous signed app in place until the replacement is ready.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(format!(
            "couldn't replace Leaf Links: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn leaf_binary() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("couldn't find this leaf: {e}"))
}

#[cfg(target_os = "macos")]
pub fn prepare(wait_for_lock: bool) -> Result<(), String> {
    if HELPER.is_empty() {
        return Ok(());
    }
    let app = bundle()?;
    let binary = leaf_binary()?;
    let plist = app.join("Contents/Info.plist");
    let installed = read_bundle_plist(&plist)?;
    let fallback = fallback_in(&installed).unwrap_or_default();
    if installed == info_plist(&binary.to_string_lossy(), &fallback)
        && app.join("Contents/MacOS/leaf-links").is_file()
    {
        return Ok(());
    }
    let _lock = if wait_for_lock {
        bundle_lock(&app)?
    } else {
        let lock = bundle_lockfile(&app)?;
        match lock.try_lock() {
            Ok(()) => lock,
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(e) => return Err(format!("couldn't lock Leaf Links: {e}")),
        }
    };
    let installed = read_bundle_plist(&plist)?;
    let fallback = fallback_in(&installed);
    if let Some(owner) = plist_string(&installed, "LeafBinary").map(PathBuf::from)
        && fallback.is_some()
        && owner != binary
        && owner.is_file()
    {
        if owner.canonicalize().ok() == binary.canonicalize().ok() {
            return install_bundle(&app, &owner, fallback.as_deref().unwrap_or_default());
        }
        // The user enabled Links from another Leaf installation.
        return Ok(());
    }
    install_bundle(&app, &binary, fallback.as_deref().unwrap_or_default())
}

#[cfg(target_os = "macos")]
fn on() -> Result<String, String> {
    let app = bundle()?;
    let _lock = bundle_lock(&app)?;
    let binary = leaf_binary()?;
    let installed = read_bundle_plist(&app.join("Contents/Info.plist"))?;
    let earlier = fallback_in(&installed);
    install_bundle(&app, &binary, earlier.as_deref().unwrap_or_default())?;
    let helper = app.join("Contents/MacOS/leaf-links");
    let fallback = fallback(&output(&helper, &["handler"])?, earlier);
    install_bundle(&app, &binary, &fallback)?;
    output(Path::new(LSREGISTER), &["-f", &app.to_string_lossy()])?;
    output(&helper, &["set-handler", BUNDLE_ID])?;
    Ok("Leaf Links is on. A Markdown path you cmd-click in Rex opens in a Leaf pane beside the focused pane. Allow Leaf Links to ask Rex for its active session if macOS prompts. Run `leaf rex links off` to undo it.".into())
}

#[cfg(target_os = "macos")]
fn off() -> Result<String, String> {
    let app = bundle()?;
    let _lock = bundle_lock(&app)?;
    let plist = read_bundle_plist(&app.join("Contents/Info.plist"))?;
    let Some(fallback) = fallback_in(&plist) else {
        return Ok("Leaf Links is already off.".into());
    };
    if HELPER.is_empty() {
        return Err("this leaf was built without the Leaf Links helper. Reinstall leaf and retry `leaf rex links off`.".into());
    }
    // Use this build's helper even when the installed app is an older build.
    use std::os::unix::fs::PermissionsExt;
    let temporary = tempfile::tempdir().map_err(|e| format!("couldn't stage the helper: {e}"))?;
    let helper = temporary.path().join("leaf-links");
    crate::helper::write_gzip(&helper, HELPER)
        .and_then(|()| std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| format!("couldn't stage the helper: {e}"))?;
    let restored = output(&helper, &["restore-handler", BUNDLE_ID, &fallback]).map_err(|e| {
        format!("Leaf Links is still installed. Retry `leaf rex links off` after resolving this error: {e}")
    })?;
    let _ = output(
        std::path::Path::new(LSREGISTER),
        &["-u", &app.display().to_string()],
    );
    install_bundle(&app, &leaf_binary()?, "")?;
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
fn rex_request(args: &[&str], deadline: std::time::Instant) -> Result<String, String> {
    use std::{
        io::{Read, Seek},
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    let operation = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
    let timed_out = || format!("rex {operation} timed out");
    let deadline = deadline.min(Instant::now() + Duration::from_secs(3));
    if Instant::now() >= deadline {
        return Err(timed_out());
    }

    let program = crate::agent::rex_program()?;
    // File-backed output keeps the deadline independent of pipe readers or descendants.
    let run = || -> std::io::Result<_> {
        let stdout = tempfile::tempfile()?;
        let stderr = tempfile::tempfile()?;
        let child = Command::new(program)
            .arg("--autostart=false")
            .args(args)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?)
            .spawn()?;
        Ok((child, stdout, stderr))
    };
    let (mut child, stdout, stderr) =
        run().map_err(|e| format!("couldn't run rex {operation}: {e}"))?;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| format!("couldn't wait for rex {operation}: {e}"))?
        {
            break status;
        }
        if Instant::now() >= deadline {
            // Rex is the leader of the process group created above.
            unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
            let _ = child.wait();
            return Err(timed_out());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut output = if status.success() { stdout } else { stderr };
    let mut bytes = Vec::new();
    output
        .rewind()
        .and_then(|()| output.read_to_end(&mut bytes))
        .map_err(|e| format!("couldn't read rex {operation} output: {e}"))?;
    let output = String::from_utf8_lossy(&bytes);
    if status.success() {
        Ok(output.into_owned())
    } else {
        Err(format!("rex {operation} failed: {}", output.trim()))
    }
}

#[cfg(target_os = "macos")]
fn open(session: &str, path: &str) -> Result<String, String> {
    use std::time::{Duration, Instant};

    let session = rex_session_id(session).ok_or("Rex didn't report a local session ID")?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let rex = |args: &[&str]| rex_request(args, deadline);
    let view = rex(&["session", "inspect", "--json", "--", session])?;
    let view: Value = serde_json::from_str(&view)
        .map_err(|e| format!("rex session inspect printed no JSON: {e}"))?;
    let pane = focused_pane(&view).ok_or("the Rex session has no focused pane")?;
    // focused_pane found the pane in this window, so it is set.
    let window = view["active_window_id"].as_str().unwrap_or_default();
    let listed = rex(&["block", "ls", "-s", pane, "--json"])?;
    let listed: Value =
        serde_json::from_str(&listed).map_err(|e| format!("rex block ls printed no JSON: {e}"))?;
    let previous = previous_previews(&listed, pane);
    let leaf = std::env::current_exe().map_err(|e| format!("couldn't find this leaf: {e}"))?;
    let signal = tempfile::tempdir().map_err(|e| format!("couldn't prepare the preview: {e}"))?;
    let dir = std::path::Path::new(path)
        .parent()
        .map(|dir| dir.display().to_string())
        .unwrap_or_default();
    let leaf = leaf.display().to_string();
    let signal_path = signal.path().to_string_lossy();
    let command = [leaf.as_str(), "--rex-link-preview", path, &signal_path];
    // A config that doesn't read stops the preview itself with a message, so
    // the placement only needs a fallback here.
    let placement = crate::config::load()
        .map(|config| config.links.placement)
        .unwrap_or_default();
    let native = crate::rexblock::for_view_with(
        &[
            "--rex-link-preview".into(),
            path.into(),
            signal_path.to_string(),
        ],
        LABEL,
        Some(&dir),
        rex,
    );
    let created = match (placement, native) {
        (Placement::Beside, Some(layout)) => {
            let request = json!({"anchor_id":pane,"direction":"horizontal","side":"after","focus":false,"layout":layout});
            rex(&[
                "api",
                "call",
                "-s",
                session,
                "session.new_split",
                &request.to_string(),
            ])?
        }
        (Placement::Beside, None) => {
            let mut split = vec![
                "split",
                "-b",
                pane,
                "--split=right",
                "--focus=false",
                "--label",
                LABEL,
                "--json",
            ];
            if !dir.is_empty() {
                split.extend(["-c", &dir]);
            }
            split.push("--");
            split.extend(command);
            rex(&split)?
        }
        (Placement::Floating, native) => {
            let mut request = floating_layer(session, window, &dir, &command);
            if let Some(layout) = native {
                request["layout"] = layout;
            }
            rex(&["api", "call", "session.new_layer", &request.to_string()])?
        }
    };
    let created: Value = serde_json::from_str(&created)
        .map_err(|e| format!("rex printed no JSON for the new pane: {e}"))?;
    let preview = created["block_ids"][0]
        .as_str()
        .ok_or("Rex didn't report the new preview pane")?;

    let ready = signal.path().join("ready");
    let finished = signal.path().join("finished");
    let ready_by = deadline.min(Instant::now() + Duration::from_secs(5));
    while !ready.is_dir() && !finished.is_dir() && Instant::now() < ready_by {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !ready.is_dir() || finished.is_dir() {
        let _ = rex_request(
            &["block", "close", preview],
            Instant::now() + Duration::from_secs(3),
        );
        return Err("Leaf couldn't start the Markdown preview".into());
    }
    let still_open: Vec<_> = previous
        .into_iter()
        .filter(|previous| rex(&["block", "close", previous]).is_err())
        .collect();
    if still_open.is_empty() {
        return Ok(String::new());
    }
    let listed = rex(&["block", "ls", "-s", preview, "--json"])
        .ok()
        .and_then(|json| serde_json::from_str::<Value>(&json).ok());
    let remaining: Vec<_> = match listed.as_ref().and_then(|view| view["blocks"].as_array()) {
        Some(blocks) => still_open
            .into_iter()
            .filter(|previous| {
                blocks
                    .iter()
                    .any(|block| block["block_id"].as_str() == Some(*previous))
            })
            .collect(),
        None => still_open,
    };
    Ok(if remaining.is_empty() {
        String::new()
    } else {
        format!(
            "The new preview opened. Check these earlier Rex panes, which Leaf could not confirm were closed: {}.",
            remaining.join(", ")
        )
    })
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
fn open(_session: &str, _path: &str) -> Result<String, String> {
    on()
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
        assert_eq!(
            plist_string(&plist, "LeafBinary").as_deref(),
            Some("/Users/a&b/<leaf>")
        );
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
    fn the_cli_gets_the_session_id_without_its_server_prefix() {
        assert_eq!(
            rex_session_id("A4D68E7A-8A6E-4C39-9D9D-CFFEA559A42C/session:01a2"),
            Some("session:01a2")
        );
        assert_eq!(rex_session_id("session:01a2"), Some("session:01a2"));
        assert_eq!(rex_session_id("server/session:"), None);
        assert_eq!(rex_session_id("server/"), None);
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
    fn earlier_previews_are_found_only_in_the_clicked_window() {
        let listed = json!({ "blocks": [
            { "block_id": "block:agent", "window_id": "window:1", "label": "shell", "placement": "placed" },
            { "block_id": "block:old", "window_id": "window:1", "label": LABEL, "placement": "placed" },
            { "block_id": "block:older", "window_id": "window:1", "label": LABEL, "placement": "placed" },
            { "block_id": "block:other", "window_id": "window:2", "label": LABEL, "placement": "placed" },
            { "block_id": "block:lone", "window_id": "window:3", "label": "shell", "placement": "placed" },
        ]});
        assert_eq!(
            previous_previews(&listed, "block:agent"),
            ["block:old", "block:older"]
        );
        assert!(previous_previews(&listed, "block:lone").is_empty());
        assert!(previous_previews(&listed, "block:gone").is_empty());
        assert!(previous_previews(&json!({}), "block:agent").is_empty());
    }

    #[test]
    fn a_floating_preview_opens_in_the_clicked_window_takes_focus_and_starts_in_the_files_folder() {
        let command = ["/bin/leaf", "--rex-link-preview", "/notes/a.md", "/tmp/s"];
        let request = floating_layer("session:01a2", "window:1", "/notes", &command);
        assert_eq!(request["session_id"], "session:01a2");
        assert_eq!(request["window_id"], "window:1");
        assert_eq!(request["focus"], true);
        let block = &request["layout"]["block"];
        assert_eq!(block["label"], LABEL);
        assert_eq!(block["flavor"], "com.superlogical.terminal.shell");
        assert_eq!(block["options"]["command"], json!(command));
        assert_eq!(block["options"]["cwd"], "/notes");
        let request = floating_layer("session:01a2", "window:1", "", &command);
        assert!(request["layout"]["block"]["options"].get("cwd").is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_missing_plist_and_an_unreadable_plist_are_treated_differently() {
        let directory = tempfile::tempdir().unwrap();
        let plist = directory.path().join("Info.plist");
        assert_eq!(read_bundle_plist(&plist).unwrap(), "");
        fs::write(&plist, [0xff]).unwrap();
        assert!(read_bundle_plist(&plist).is_err());
    }
}
