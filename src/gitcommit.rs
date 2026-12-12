//! A commit preview covers the entire index, even files staged outside Leaf.
//! Git retains responsibility for hooks, signing and updating the branch.

use crate::diff::Diff;
use crate::git::{Basis, Checkout, Failed, Result, Status, fail, short};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Commit,
    Amend,
}

pub struct Preview {
    pub status: Status,
    pub kind: Kind,
    pub tree: String,
    parents: String,
    pub initial: String,
}

/// A hook or another Git client can still change the result after preflight.
/// Never turn that into a reported failure that invites a duplicate commit.
#[derive(Debug)]
pub enum Committed {
    Verified(String),
    Different { message: String, patch: String },
}

impl Preview {
    pub fn load(repo: &Checkout, basis: &Basis, kind: Kind) -> Result<(Self, Diff)> {
        let status = repo.check(basis)?;
        if status.conflicts() || status.basis.operation.is_some() {
            return fail(
                "Finish the current Git operation first. Resolve conflicts and choose Continue from the actions menu.",
            );
        }
        let (parents, initial) = match kind {
            Kind::Commit => {
                if status.staged().next().is_none() {
                    return fail("No files staged. Stage a file or hunk before committing.");
                }
                (basis.head.clone().unwrap_or_default(), String::new())
            }
            Kind::Amend => {
                if basis.head.is_none() {
                    return fail("No commit to amend. Make the first commit instead.");
                }
                (
                    repo.text(&["show", "-s", "--format=%P", "HEAD"])?,
                    repo.text(&["show", "-s", "--format=%B", "HEAD"])?,
                )
            }
        };
        let tree = repo.text(&["write-tree"])?;
        let bytes = match (kind, parents.split_whitespace().next()) {
            (Kind::Amend, Some(parent)) => repo.diff(&["--cached", parent], &[])?,
            (Kind::Amend, None) => {
                let empty = repo.text(&["hash-object", "-t", "tree", "--stdin"])?;
                repo.diff(&["--cached", &empty], &[])?
            }
            _ => repo.diff(&["--cached"], &[])?,
        };
        repo.check(basis)?;
        let diff = Diff::parse(String::from_utf8_lossy(&bytes).into_owned());
        Ok((
            Self {
                status,
                kind,
                tree,
                parents,
                initial,
            },
            diff,
        ))
    }

    pub fn commit(&self, repo: &Checkout, message: &str) -> Result<Committed> {
        let message = message.trim();
        if message.is_empty() || message.contains('\0') {
            return fail("Enter a commit message before committing.");
        }
        repo.check(&self.status.basis)?;
        if repo.text(&["write-tree"])? != self.tree {
            return Err(Failed::Stale("The staging area"));
        }
        let mut command = repo.command();
        command.args(["commit", "--quiet"]);
        if self.kind == Kind::Amend {
            command.arg("--amend");
        }
        let result = command
            .arg("-m")
            .arg(message)
            .status()
            .map_err(|source| Failed::Start {
                action: "git commit".into(),
                source,
            })?;
        if !result.success() {
            return fail(format!(
                "Git commit stopped ({result}). Check the hook or signing output and inspect the refreshed index before retrying."
            ));
        }
        match self.verify(repo) {
            Ok(report) => Ok(report),
            Err(e) => Ok(Committed::Different {
                message: format!(
                    "Git committed, but Leaf couldn't verify the result ({e}). Check history before pushing."
                ),
                patch: String::new(),
            }),
        }
    }

    fn verify(&self, repo: &Checkout) -> Result<Committed> {
        let current = repo.status()?;
        let Some(head) = current.basis.head.as_deref() else {
            return fail("HEAD no longer names a commit.");
        };
        let parents = repo.text(&["show", "-s", "--format=%P", head])?;
        let actual = repo.text(&["rev-parse", &format!("{head}^{{tree}}")])?;
        if actual == self.tree
            && parents == self.parents
            && current.basis.branch == self.status.basis.branch
        {
            Ok(Committed::Verified(format!(
                "Committed {} locally",
                short(head)
            )))
        } else {
            let bytes = repo.diff(&[&self.tree, &actual], &[])?;
            Ok(Committed::Different {
                message: format!(
                    "Git committed, but {} differs from the preview or the branch moved. Inspect history before pushing.",
                    short(head)
                ),
                patch: String::from_utf8_lossy(&bytes).into_owned(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::Fixture;

    fn staged(f: &Fixture) -> Preview {
        f.file("first", "staged\n");
        f.git(&["add", "first"]);
        Preview::load(&f.repo, &f.repo.status().unwrap().basis, Kind::Commit)
            .unwrap()
            .0
    }

    #[test]
    fn outside_staging_requires_a_new_commit_preview() {
        let f = Fixture::new();
        f.base("initial");
        let preview = staged(&f);
        f.file("second", "external\n");
        f.git(&["add", "second"]);
        assert!(matches!(
            preview.commit(&f.repo, "test"),
            Err(Failed::Stale(_))
        ));
        assert_eq!(f.git(&["log", "-1", "--format=%s"]), "Base");
        assert_eq!(f.git(&["diff", "--cached", "--name-only"]), "first\nsecond");
    }

    #[test]
    fn first_commit_leaves_a_new_unstaged_edit_alone() {
        let f = Fixture::new();
        let preview = staged(&f);
        f.file("first", "new edit");
        assert!(matches!(
            preview.commit(&f.repo, "First"),
            Ok(Committed::Verified(_))
        ));
        assert_eq!(f.git(&["show", "HEAD:first"]), "staged");
        assert_eq!(f.git(&["diff", "--name-only"]), "first");
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_that_changed_the_tree_returns_the_actual_difference() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        let preview = staged(&f);
        let hooks = f.repo.dir.join("test-hooks");
        fs::create_dir(&hooks).unwrap();
        let hook = hooks.join("pre-commit");
        fs::write(
            &hook,
            "#!/bin/sh\nprintf generated > generated\ngit add generated\n",
        )
        .unwrap();
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
        let Committed::Different { patch, .. } = preview.commit(&f.repo, "With hook").unwrap()
        else {
            panic!("missed a changed tree");
        };
        assert!(patch.contains("generated"));
        assert_eq!(f.git(&["rev-list", "--count", "HEAD"]), "1");
    }
}
