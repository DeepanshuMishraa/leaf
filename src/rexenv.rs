//! Finds this pane's Rex session and the Rex CLI for native pane helpers.

use std::io::Write;
#[cfg(not(windows))]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn rex_var(name: &str) -> Option<String> {
    nonblank(std::env::var(name).ok())
}

pub(super) fn nonblank(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// This pane's Rex block ID, when Rex set one.
pub(crate) fn rex_block() -> Option<String> {
    rex_var("REX_BLOCK")
}

/// This pane's session ID itself, for Rex's API, which (unlike the CLI)
/// doesn't take a block ID: `REX_SESSION`, else what `rex whoami` says.
pub(crate) fn rex_session_api_id() -> Result<String, String> {
    if let Some(session) = rex_var("REX_SESSION") {
        return Ok(session);
    }
    session_in_whoami(&rex_output(&["whoami".into(), "--json".into()])?)
}

fn session_in_whoami(said: &str) -> Result<String, String> {
    let said: serde_json::Value =
        serde_json::from_str(said).map_err(|e| format!("rex whoami printed no JSON: {e}"))?;
    nonblank(said["session_id"].as_str().map(str::to_owned))
        .ok_or_else(|| "rex whoami named no session for this pane".to_owned())
}

/// The rex command line on Windows. The Rex app keeps it beside its own
/// `rex.exe` as `rex.com`, a console program, which a shell finds first for
/// `rex`; REX_BIN_DIR there holds only the server.
#[cfg(windows)]
pub(crate) fn rex_program() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("LEAF_REX").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty()) {
        dirs.push(PathBuf::from(local).join("Superlogical").join("Rex"));
    }
    for dir in dirs.iter().filter(|dir| !dir.as_os_str().is_empty()) {
        for name in ["rex.com", "rex.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(
        "rex isn't on PATH or in %LOCALAPPDATA%\\Superlogical\\Rex. Install Rex, or set LEAF_REX to rex.com."
            .into(),
    )
}

#[cfg(not(windows))]
pub(crate) fn rex_program() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("LEAF_REX").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    if let Some(dir) = std::env::var_os("REX_BIN_DIR").filter(|dir| !dir.is_empty()) {
        let candidate = PathBuf::from(dir).join("rex");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            if dir.is_empty() {
                continue;
            }
            let candidate = Path::new(dir).join("rex");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let bundled = format!(
        "{home}/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex"
    );
    for candidate in [
        bundled.as_str(),
        "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex",
        "/Applications/Rex Beta.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex",
    ] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    Err(
        "rex isn't on PATH. A Rex pane has it; from anywhere else set LEAF_REX to the rex binary."
            .into(),
    )
}

/// Runs `rex` with `args` and returns what it printed.
pub(crate) fn rex_output(args: &[String]) -> Result<String, String> {
    let output = rex_cmd(args, None)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "rex {} failed: {}",
            args.join(" "),
            stderr(&output)
        ))
    }
}

pub(super) fn rex_cmd(
    args: &[String],
    stdin: Option<&[u8]>,
) -> Result<std::process::Output, String> {
    let mut command = Command::new(rex_program()?);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    if let Some(stdin) = stdin
        && let Some(mut input) = child.stdin.take()
    {
        input.write_all(stdin).map_err(|e| e.to_string())?;
    }
    child.wait_with_output().map_err(|e| e.to_string())
}

pub(super) fn stderr(output: &std::process::Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if text.is_empty() {
        format!("rex exited with {}", output.status)
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whoami_names_the_session() {
        assert_eq!(
            session_in_whoami(r#"{"session_id":"session:s","block_id":"block:b"}"#),
            Ok("session:s".into())
        );
        assert!(session_in_whoami(r#"{"block_id":"block:b"}"#).is_err());
        assert!(session_in_whoami("not json").is_err());
    }
}
