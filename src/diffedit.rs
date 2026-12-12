//! Opening a line from a local diff in the working tree's copy of the file.

use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::diff::{Loaded, Origin};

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

    pub fn command(&self) -> Result<Command, EditFailed> {
        for value in ["EDITOR", "VISUAL"]
            .into_iter()
            .filter_map(std::env::var_os)
        {
            let editor = value.to_str().ok_or(EditFailed::BadCommand)?;
            if !editor.trim().is_empty() {
                return self.command_for(editor);
            }
        }
        self.command_for(if cfg!(windows) { "notepad" } else { "vi" })
    }

    pub fn command_for(&self, editor: &str) -> Result<Command, EditFailed> {
        // Parse options such as `nvim -u "my config"`, but never run a shell
        // or splice a repository-controlled filename into the command.
        let words = if Path::new(editor).is_absolute() && Path::new(editor).is_file() {
            vec![editor.to_owned()]
        } else {
            #[cfg(windows)]
            let words = winsplit::split(editor);
            #[cfg(not(windows))]
            let words = shlex::split(editor).ok_or(EditFailed::BadCommand)?;
            words
        };
        let (program, args) = words
            .split_first()
            .filter(|(p, _)| !p.is_empty())
            .ok_or(EditFailed::BadCommand)?;
        let mut command = Command::new(program);
        command.args(args);
        let name = Path::new(program)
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
        Ok(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_arguments_keep_the_location_in_one_word() {
        let target = Target {
            path: PathBuf::from("src/a b.rs"),
            line: 17,
        };
        let code = target.command_for("code --wait").unwrap();
        assert!(code.get_args().eq(["--wait", "--goto", "src/a b.rs:17"]));
        let helix = target.command_for("hx").unwrap();
        assert!(helix.get_args().eq(["src/a b.rs:17"]));
        #[cfg(not(windows))]
        assert!(matches!(
            target.command_for("nvim -u '"),
            Err(EditFailed::BadCommand)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_editor_options_preserve_backslashes_and_quoted_paths() {
        let target = Target {
            path: PathBuf::from(r"C:\src\a b.rs"),
            line: 17,
        };
        let notepad = target
            .command_for(r"C:\Windows\System32\notepad.exe /A")
            .unwrap();
        assert_eq!(notepad.get_program(), r"C:\Windows\System32\notepad.exe");
        assert!(notepad.get_args().eq(["/A", r"C:\src\a b.rs"]));
        let nvim = target
            .command_for(r#""C:\Program Files\nvim.exe" -u "D:\my config""#)
            .unwrap();
        assert_eq!(nvim.get_program(), r"C:\Program Files\nvim.exe");
        assert!(
            nvim.get_args()
                .eq(["-u", r"D:\my config", "+17", r"C:\src\a b.rs"])
        );
    }
}
