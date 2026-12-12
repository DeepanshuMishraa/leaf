//! Opening a line from a local diff in the working tree's copy of the file.

use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::agent;
use crate::diff::{Loaded, Origin};
use crate::host::Host;

#[derive(Debug, thiserror::Error)]
pub enum EditFailed {
    #[error("Editing needs a local diff. Run `leaf diff` in the checkout.")]
    NotLocal,
    #[error("Move to a line of code to edit it.")]
    NoLine,
    #[error("This file was deleted. Choose a file still in the working tree.")]
    Deleted,
    #[error("This line was removed. Choose a line on the new side.")]
    Removed,
    #[error("Can't edit this path. Choose a regular file inside the working tree.")]
    NotFile,
    #[error("Can't open the working copy. Check the file on disk ({0}).")]
    Unavailable(std::io::Error),
    #[error("Check the editor command and its quotes. Try EDITOR=nvim.")]
    BadCommand,
    #[error("Can't run {0}. Install it or set $EDITOR to an executable.")]
    MissingEditor(String),
    #[cfg(not(windows))]
    #[error("No editor found. Install vi or nvim, or set $EDITOR.")]
    NoEditor,
    #[error("Can't open an editor pane ({0}). Check your multiplexer.")]
    Pane(String),
    #[error("Can't pass this path to an editor pane. Open the file in a terminal instead.")]
    PanePath,
}

pub enum Launch {
    Pane,
    Terminal(Command),
}

#[derive(Debug)]
pub struct Target {
    path: PathBuf,
    line: u32,
}

impl Target {
    pub fn at(loaded: &Loaded, at: Option<usize>) -> Result<Self, EditFailed> {
        // Even a downloaded patch can have a repo when opened from a checkout.
        if matches!(
            loaded.request.origin,
            Origin::Patch { .. } | Origin::Github { .. }
        ) {
            return Err(EditFailed::NotLocal);
        }
        let repo = loaded.request.repo.as_ref().ok_or(EditFailed::NotLocal)?;
        let rows = loaded.diff.rows();
        let at = at.ok_or(EditFailed::NoLine)?;
        let row = rows
            .get(at)
            .filter(|row| row.kind.is_content())
            .ok_or(EditFailed::NoLine)?;
        let file = loaded
            .diff
            .file(row.file as usize)
            .ok_or(EditFailed::NoLine)?;
        let name = file.new_path.as_deref().ok_or(EditFailed::Deleted)?;
        if Path::new(name)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(EditFailed::NotFile);
        }
        let path = repo.root.join(name);
        // A symlink's diff describes the link text, not the file it points at.
        let metadata = path.symlink_metadata().map_err(EditFailed::Unavailable)?;
        if !metadata.is_file() {
            return Err(EditFailed::NotFile);
        }
        let path = path.canonicalize().map_err(EditFailed::Unavailable)?;
        if !path.starts_with(&repo.root) {
            return Err(EditFailed::NotFile);
        }
        let line = if metadata.len() == 0 {
            1
        } else if row.new > 0 {
            row.new
        } else {
            // A deletion sits just before the next surviving line, or at EOF.
            let hunk = file
                .hunks
                .get(row.hunk as usize)
                .ok_or(EditFailed::Removed)?;
            rows[at + 1..hunk.end]
                .iter()
                .chain(rows[hunk.first..at].iter().rev())
                .find(|r| r.new > 0)
                .ok_or(EditFailed::Removed)?
                .new
        };
        Ok(Self { path, line })
    }

    pub fn launch(&self) -> Result<Launch, EditFailed> {
        let dirs: Vec<_> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        let editor = ["EDITOR", "VISUAL"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find(|value| !value.as_encoded_bytes().trim_ascii().is_empty());
        let command = self.command(editor.as_deref(), &dirs)?;
        launch_editor(command, Host::detect(), |host, dir, argv| {
            host.split_beside(None, dir, "editor", argv)
        })
    }

    fn command(
        &self,
        editor: Option<&std::ffi::OsStr>,
        dirs: &[PathBuf],
    ) -> Result<Command, EditFailed> {
        // A new pane can start with a different PATH. Resolve in Leaf first.
        let Some(editor) = editor else {
            #[cfg(not(windows))]
            let program = ["vi", "nvim"]
                .into_iter()
                .find_map(|name| agent::find_executable(dirs, name))
                .ok_or(EditFailed::NoEditor)?;
            #[cfg(windows)]
            let program = agent::find_executable(dirs, "notepad")
                .ok_or_else(|| EditFailed::MissingEditor("notepad".into()))?;
            return Ok(self.command_for(&program, &[]));
        };
        let words = editor_words(editor.to_str().ok_or(EditFailed::BadCommand)?)?;
        let (program, args) = words
            .split_first()
            .filter(|(p, _)| !p.is_empty())
            .ok_or(EditFailed::BadCommand)?;
        let program = agent::find_executable(dirs, program)
            .ok_or_else(|| EditFailed::MissingEditor(program.clone()))?;
        Ok(self.command_for(&program, args))
    }

    pub fn command_for(&self, program: &Path, args: &[String]) -> Command {
        let mut command = Command::new(program);
        command.args(args);
        let name = program
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let location = || {
            let mut location = self.path.clone().into_os_string();
            location.push(format!(":{}", self.line));
            location
        };
        match name.to_ascii_lowercase().as_str() {
            "code" | "code-insiders" | "codium" | "cursor" => {
                command.arg("--goto").arg(location());
            }
            "hx" | "helix" | "zed" | "subl" => {
                command.arg(location());
            }
            "notepad" => {
                command.arg(&self.path);
            }
            _ => {
                command.arg(format!("+{}", self.line)).arg(&self.path);
            }
        }
        command
    }
}

// Parse editor options before adding the repository-controlled filename.
fn editor_words(editor: &str) -> Result<Vec<String>, EditFailed> {
    if Path::new(editor).is_absolute() && Path::new(editor).is_file() {
        return Ok(vec![editor.to_owned()]);
    }
    #[cfg(windows)]
    return Ok(winsplit::split(editor));
    #[cfg(not(windows))]
    shlex::split(editor).ok_or(EditFailed::BadCommand)
}

fn launch_editor(
    command: Command,
    host: Option<Host>,
    split: impl FnOnce(Host, &Path, &[String]) -> Result<String, String>,
) -> Result<Launch, EditFailed> {
    let Some(host) = host else {
        return Ok(Launch::Terminal(command));
    };
    let dir = std::env::current_dir().map_err(|e| EditFailed::Pane(e.to_string()))?;
    split(host, &dir, &pane_args(&command)?).map_err(EditFailed::Pane)?;
    Ok(Launch::Pane)
}

fn pane_args(command: &Command) -> Result<Vec<String>, EditFailed> {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|arg| {
            // Herdr enters the command into an interactive shell.
            arg.to_str()
                .filter(|s| !s.contains(char::is_control))
                .map(str::to_owned)
                .ok_or(EditFailed::PanePath)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_terminal_keeps_the_editor_command_for_the_current_screen() {
        let mut editor = Command::new("vi");
        editor.args(["+3", "a b.rs"]);
        let launch = launch_editor(editor, None, |_, _, _| panic!("no pane to split")).unwrap();
        let Launch::Terminal(command) = launch else {
            panic!("expected the editor in this terminal");
        };
        assert_eq!(command.get_program(), "vi");
        assert!(command.get_args().eq(["+3", "a b.rs"]));
    }

    #[test]
    fn each_multiplexer_opens_the_editor_beside_the_diff() {
        for host in [Host::Rex, Host::Herdr, Host::Tmux] {
            let mut editor = Command::new("nvim");
            editor.args(["+8", "src/a b.rs"]);
            let launch = launch_editor(editor, Some(host.clone()), |actual, dir, args| {
                assert_eq!(actual, host);
                assert_eq!(dir, std::env::current_dir().unwrap());
                assert_eq!(args, ["nvim", "+8", "src/a b.rs"]);
                Ok("editor-pane".into())
            });
            assert!(matches!(launch, Ok(Launch::Pane)));
        }
    }

    #[test]
    fn a_failed_split_reports_the_error_and_leaves_the_diff_in_place() {
        let launch = launch_editor(Command::new("vi"), Some(Host::Tmux), |_, _, _| {
            Err("pane too small".into())
        });
        assert!(matches!(launch, Err(EditFailed::Pane(reason)) if reason == "pane too small"));
    }

    #[test]
    fn editor_arguments_keep_the_location_in_one_word() {
        let target = Target {
            path: PathBuf::from("src/a b.rs"),
            line: 17,
        };
        let code = target.command_for(Path::new("code"), &["--wait".into()]);
        assert!(code.get_args().eq(["--wait", "--goto", "src/a b.rs:17"]));
        let helix = target.command_for(Path::new("hx"), &[]);
        assert!(helix.get_args().eq(["src/a b.rs:17"]));
        #[cfg(not(windows))]
        assert!(matches!(
            editor_words("nvim -u '"),
            Err(EditFailed::BadCommand)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn the_editor_must_be_executable_before_opening_a_pane() {
        let target = Target {
            path: PathBuf::from("src/it's a file.rs"),
            line: 8,
        };
        let dir = tempfile::tempdir().unwrap();
        let dirs = [dir.path().to_owned()];
        let vi = dir.path().join("vi");
        let nvim = dir.path().join("nvim");
        std::fs::write(&vi, "").unwrap();
        assert!(matches!(
            target.command(None, &dirs),
            Err(EditFailed::NoEditor)
        ));
        std::os::unix::fs::symlink("/bin/sh", &nvim).unwrap();
        assert_eq!(target.command(None, &dirs).unwrap().get_program(), nvim);
        assert!(matches!(
            target.command(Some("vi".as_ref()), &dirs),
            Err(EditFailed::MissingEditor(name)) if name == "vi"
        ));
        let editor = target
            .command(Some(r#"nvim -u "test config""#.as_ref()), &dirs)
            .unwrap();
        let args = pane_args(&editor).unwrap();
        assert_eq!(Path::new(&args[0]), nvim);
        assert_eq!(args[1..], ["-u", "test config", "+8", "src/it's a file.rs"]);
    }

    #[test]
    fn a_control_character_in_a_filename_cannot_send_keys_to_a_pane() {
        let mut command = Command::new("vi");
        command.arg("file\nname");
        assert!(matches!(pane_args(&command), Err(EditFailed::PanePath)));
    }

    #[cfg(windows)]
    #[test]
    fn windows_editor_options_preserve_backslashes_and_quoted_paths() {
        let target = Target {
            path: PathBuf::from(r"C:\src\a b.rs"),
            line: 17,
        };
        let words = editor_words(r"C:\Windows\System32\notepad.exe /A").unwrap();
        let notepad = target.command_for(Path::new(&words[0]), &words[1..]);
        assert_eq!(notepad.get_program(), r"C:\Windows\System32\notepad.exe");
        assert!(notepad.get_args().eq(["/A", r"C:\src\a b.rs"]));
        let words = editor_words(r#""C:\Program Files\nvim.exe" -u "D:\my config""#).unwrap();
        let nvim = target.command_for(Path::new(&words[0]), &words[1..]);
        assert_eq!(nvim.get_program(), r"C:\Program Files\nvim.exe");
        assert!(
            nvim.get_args()
                .eq(["-u", r"D:\my config", "+17", r"C:\src\a b.rs"])
        );
    }
}
