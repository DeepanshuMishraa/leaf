//! An in-memory review checkpoint. Comparing working copies, independent of
//! the index, means simply staging a reviewed file never asks for a second look.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use similar::TextDiff;

use crate::diff::{self, Diff};
use crate::git::{Basis, Checkout, Failed, Result, Status, fail, path_label};
use crate::review::{CodeNote, CodeTarget, Notes, Review, Verdict};

const MAX_ROUND: usize = 32 * 1024 * 1024;
const MAX_PATHS: usize = 2048;

#[derive(Debug, PartialEq, Eq)]
pub enum Version {
    Missing,
    Text {
        mode: &'static str,
        text: String,
    },
    Opaque {
        mode: &'static str,
        identity: String,
    },
}

fn regular_mode(metadata: &fs::Metadata) -> &'static str {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 != 0 {
            return "100755";
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;
    "100644"
}

impl Version {
    pub fn read(repo: &Checkout, path: &Path) -> Result<Self> {
        let full = repo.root.join(path);
        let failed = |e: io::Error| {
            Failed::Message(format!(
                "Can't review {} ({e}). Refresh the worktree.",
                path_label(path)
            ))
        };
        let metadata = match full.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::Missing),
            Err(e) => return Err(failed(e)),
        };
        if !full.parent().is_some_and(|p| {
            p.canonicalize()
                .is_ok_and(|dir| dir.starts_with(&repo.root))
        }) {
            return fail(format!(
                "{} leaves the worktree. Inspect the path before reviewing it.",
                path_label(path)
            ));
        }
        let (mode, bytes) = if metadata.is_symlink() {
            (
                "120000",
                fs::read_link(&full)
                    .map_err(failed)?
                    .as_os_str()
                    .as_encoded_bytes()
                    .to_vec(),
            )
        } else if metadata.is_file() {
            let mode = regular_mode(&metadata);
            if metadata.len() > diff::MAX_UNTRACKED_BYTES {
                return Ok(Self::Opaque {
                    mode,
                    identity: format!(
                        "{} bytes, modified {:?}",
                        metadata.len(),
                        metadata.modified().map_err(failed)?
                    ),
                });
            }
            let mut bytes = Vec::new();
            fs::File::open(&full)
                .map_err(failed)?
                .take(diff::MAX_UNTRACKED_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(failed)?;
            if bytes.len() as u64 > diff::MAX_UNTRACKED_BYTES {
                return Err(Failed::Stale("The file size"));
            }
            (mode, bytes)
        } else {
            return fail(format!(
                "{} isn't a regular file. Inspect it separately.",
                path_label(path)
            ));
        };
        if !bytes.contains(&0)
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            return Ok(Self::Text {
                mode,
                text: text.to_owned(),
            });
        }
        Ok(Self::Opaque {
            mode,
            identity: crate::git::token(&Sha256::digest(&bytes)),
        })
    }

    fn mode(&self) -> Option<&str> {
        match self {
            Self::Missing => None,
            Self::Text { mode, .. } | Self::Opaque { mode, .. } => Some(mode),
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Missing => Some(""),
            Self::Text { text, .. } => Some(text),
            Self::Opaque { .. } => None,
        }
    }

    pub fn compare(&self, before: &Self, path: &Path) -> String {
        let path = path.to_string_lossy();
        let a = diff::quote_path(&format!("a/{path}"));
        let b = diff::quote_path(&format!("b/{path}"));
        let mut patch = format!("diff --git {a} {b}\n");
        match (before.mode(), self.mode()) {
            (None, Some(mode)) => patch.push_str(&format!("new file mode {mode}\n")),
            (Some(mode), None) => patch.push_str(&format!("deleted file mode {mode}\n")),
            (Some(old), Some(new)) if old != new => {
                patch.push_str(&format!("old mode {old}\nnew mode {new}\n"))
            }
            _ => {}
        }
        if let (Some(old), Some(new)) = (before.text(), self.text()) {
            let changes = TextDiff::configure()
                .timeout(Duration::from_millis(250))
                .diff_lines(old, new);
            patch.push_str(
                &changes
                    .unified_diff()
                    .header(
                        if before.mode().is_none() {
                            "/dev/null"
                        } else {
                            &a
                        },
                        if self.mode().is_none() {
                            "/dev/null"
                        } else {
                            &b
                        },
                    )
                    .to_string(),
            );
        } else {
            for version in [before, self] {
                if let Self::Opaque { identity, .. } = version {
                    patch.push_str(&format!("index {identity}\n"));
                }
            }
            patch.push_str(
                "leaf: Binary, non-UTF-8 or large file. Review the original before staging.\n",
            );
        }
        patch
    }
}

pub struct Round {
    pub basis: Basis,
    pub notes: Vec<CodeNote>,
    files: BTreeMap<PathBuf, Version>,
    /// Renames at review time, old path to new, so a note on a removed line
    /// stays with the file it moved to.
    moved: BTreeMap<PathBuf, PathBuf>,
}

fn paths(status: &Status) -> BTreeSet<PathBuf> {
    status
        .changes
        .iter()
        .flat_map(|item| item.paths())
        .map(Path::to_owned)
        .collect()
}

impl Round {
    pub fn capture(repo: &Checkout, status: &Status, notes: Vec<CodeNote>) -> Result<Self> {
        let paths = paths(status);
        if paths.len() > MAX_PATHS {
            return fail(
                "More than 2,048 paths changed. Review a smaller set before saving a checkpoint.",
            );
        }
        let mut files = BTreeMap::new();
        let mut size = 0;
        for path in paths {
            let version = Version::read(repo, &path)?;
            size += version.text().map_or(0, str::len);
            if size > MAX_ROUND {
                return fail(
                    "The review exceeds 32 MiB. Review a smaller set before saving a checkpoint.",
                );
            }
            files.insert(path, version);
        }
        repo.check(&status.basis)?;
        let moved = status
            .changes
            .iter()
            .filter_map(|c| Some((c.from.clone()?, c.path.clone())))
            .collect();
        Ok(Self {
            basis: status.basis.clone(),
            notes,
            files,
            moved,
        })
    }

    /// The notes about `path`, including notes on removed lines that name
    /// it by its name before a rename. A file note on the old name belongs
    /// to whatever file now has that name, so it stays there.
    pub fn notes_for<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a CodeNote> {
        self.notes.iter().filter(move |note| {
            let anchor = Path::new(note.target.path());
            let removed = matches!(
                &note.target,
                CodeTarget::Lines { anchor, .. } if anchor.side == crate::comment::Side::Old
            );
            anchor == path || (removed && self.moved.get(anchor).is_some_and(|to| to == path))
        })
    }

    pub fn changed(&self, repo: &Checkout, status: &Status) -> Result<Vec<PathBuf>> {
        if self.basis.root != status.basis.root
            || self.basis.branch != status.basis.branch
            || self.basis.head != status.basis.head
        {
            return fail(
                "HEAD or the branch changed. Review the full change and save a new checkpoint.",
            );
        }
        let mut current = paths(status);
        let mut changed = Vec::new();
        for (path, old) in &self.files {
            current.remove(path);
            if &Version::read(repo, path)? != old {
                changed.push(path.clone());
            }
        }
        changed.extend(current);
        Ok(changed)
    }

    pub fn diff(&self, repo: &Checkout, path: &Path) -> Result<Diff> {
        let current = Version::read(repo, path)?;
        let patch = if let Some(old) = self.files.get(path) {
            current.compare(old, path)
        } else {
            let bytes = if self.basis.head.is_some() {
                repo.diff(&["HEAD"], &[path])?
            } else {
                Vec::new()
            };
            if bytes.is_empty() {
                current.compare(&Version::Missing, path)
            } else {
                String::from_utf8_lossy(&bytes).into_owned()
            }
        };
        Ok(Diff::parse(patch))
    }

    pub fn feedback(&self) -> String {
        let review = Review {
            subject: format!("{} in {}", self.basis.name(), path_label(&self.basis.root)),
            round: None,
            global: None,
            notes: Notes::Code(self.notes.clone()),
        };
        let mut message = review.render(Verdict::RequestChanges);
        message.push_str("\nRevise these changes in this worktree. Leave staging, committing and pushing to the reviewer.\n");
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::Fixture;

    #[test]
    fn notes_on_a_renamed_file_follow_it_to_its_new_name() {
        let f = Fixture::new();
        f.base("text\n");
        f.git(&["mv", "file", "renamed"]);
        let note = |path: &str| CodeNote {
            target: CodeTarget::File { path: path.into() },
            body: path.into(),
        };
        let removed = CodeNote {
            target: CodeTarget::Lines {
                anchor: crate::comment::Anchor {
                    file: "file".into(),
                    side: crate::comment::Side::Old,
                    start_line: 1,
                    end_line: 1,
                },
                hunk: String::new(),
            },
            body: "removed".into(),
        };
        // A file note on the old name is about a new file there, not the rename.
        let round = Round::capture(
            &f.repo,
            &f.repo.status().unwrap(),
            vec![removed, note("file"), note("other")],
        )
        .unwrap();
        let bodies = |path: &str| {
            round
                .notes_for(Path::new(path))
                .map(|n| n.body.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(bodies("renamed"), ["removed"]);
        assert_eq!(bodies("file"), ["removed", "file"]);
        assert_eq!(bodies("other"), ["other"]);
        assert!(bodies("elsewhere").is_empty());
    }

    #[test]
    fn stage_does_not_count_as_a_revision_and_a_full_revert_does() {
        let f = Fixture::new();
        f.base("original\n");
        f.file("file", "first review\n");
        f.file("new", "untracked\n");
        let round = Round::capture(&f.repo, &f.repo.status().unwrap(), Vec::new()).unwrap();
        f.git(&["add", "file"]);
        assert!(
            round
                .changed(&f.repo, &f.repo.status().unwrap())
                .unwrap()
                .is_empty()
        );
        f.file("file", "original\n");
        f.git(&["add", "file"]);
        fs::remove_file(f.repo.root.join("new")).unwrap();
        f.file("later", "added later\n");
        let paths = round.changed(&f.repo, &f.repo.status().unwrap()).unwrap();
        assert_eq!(
            paths,
            [Path::new("file"), Path::new("new"), Path::new("later")]
        );
        let diff = round.diff(&f.repo, &paths[0]).unwrap();
        assert_eq!(diff.files()[0].added, 1);
        assert!(
            diff.rows()
                .iter()
                .enumerate()
                .any(|(i, _)| diff.row_text(i) == "-first review")
        );
        let deleted = round.diff(&f.repo, &paths[1]).unwrap();
        assert_eq!(deleted.files()[0].removed, 1);
    }

    #[test]
    fn only_the_revised_line_reappears_after_a_review() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("file", "first\nunchanged\n");
        let round = Round::capture(&f.repo, &f.repo.status().unwrap(), Vec::new()).unwrap();
        f.file("file", "second\nunchanged\n");
        let diff = round.diff(&f.repo, Path::new("file")).unwrap();
        assert_eq!((diff.files()[0].added, diff.files()[0].removed), (1, 1));
        f.git(&["switch", "-c", "different"]);
        assert!(round.changed(&f.repo, &f.repo.status().unwrap()).is_err());
    }
}
