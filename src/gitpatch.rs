//! A write is bound to the live Git patch that was on screen. Reviews,
//! history and PRs can be drawn as diffs, but cannot create a staging action.

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use crate::diff::{Diff, Kind};
use crate::git::{Basis, Change, Checkout, Failed, Fingerprint, Result, Side, fail};
use crate::gitreview::Version;

const OPTIONS: &[&str] = &[
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--full-index",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--no-relative",
    "--unified=3",
    "--output-indicator-new=+",
    "--output-indicator-old=-",
    "--output-indicator-context= ",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    pub basis: Basis,
    pub change: Change,
    pub id: Fingerprint,
}

#[derive(Debug, Clone)]
pub enum Unit {
    File,
    Hunk(usize),
    Hunks(BTreeSet<usize>),
    /// Split rows may pair two non-contiguous patch lines. Never expand
    /// them to the interval between the first and last selected row.
    Lines(BTreeSet<usize>),
}

impl Checkout {
    pub fn diff(&self, args: &[&str], paths: &[&std::path::Path]) -> Result<Vec<u8>> {
        let mut full = vec!["diff"];
        full.extend_from_slice(OPTIONS);
        full.extend_from_slice(args);
        self.paths(&full, paths)
    }

    fn patch(&self, change: &Change) -> Result<Vec<u8>> {
        match change.side {
            Side::New | Side::Conflict => {
                let version = Version::read(self, &change.path)?;
                Ok(version
                    .compare(&Version::Missing, &change.path)
                    .into_bytes())
            }
            Side::Work => self.diff(&[], &change.paths()),
            Side::Index => self.diff(&["--cached", "--find-renames"], &change.paths()),
        }
    }
}

impl Live {
    pub fn load(repo: &Checkout, basis: &Basis, change: &Change) -> Result<(Self, Diff)> {
        let bytes = repo.patch(change)?;
        let id = Sha256::digest(&bytes).into();
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        };
        let live = Self {
            basis: basis.clone(),
            change: change.clone(),
            id,
        };
        Ok((live, Diff::parse(text)))
    }

    pub fn verify(&self, repo: &Checkout) -> Result<Vec<u8>> {
        let fresh = repo.check(&self.basis)?;
        if !fresh.changes.contains(&self.change) {
            return Err(Failed::Stale("The selected file"));
        }
        let bytes = repo.patch(&self.change)?;
        let id: Fingerprint = Sha256::digest(&bytes).into();
        if id != self.id {
            return Err(Failed::Stale("The selected patch"));
        }
        Ok(bytes)
    }

    pub fn stage(&self, repo: &Checkout, unit: Unit) -> Result<()> {
        let raw = self.verify(repo)?;
        let reverse = self.change.side == Side::Index;
        if self.change.side == Side::Conflict {
            return fail("Inspect the result and mark the conflict resolved first.");
        }
        if matches!(unit, Unit::File) {
            let paths = self.change.paths();
            if reverse {
                return repo.write(&["reset", "-q"], &paths);
            }
            if !self.change.submodule
                && repo
                    .root
                    .join(&self.change.path)
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir())
            {
                return fail(
                    "This path is a directory. Open the nested repository to stage its files.",
                );
            }
            return repo.write(&["add", "--all"], &paths);
        }
        if self.change.code != 'M' || self.change.submodule || self.change.from.is_some() {
            return fail(
                "Only modified text files support partial staging. Select the file to act on the entire change.",
            );
        }
        let text = String::from_utf8(raw).map_err(|_| {
            Failed::Message(
                "This patch isn't UTF-8. Select the file for a whole-file action.".into(),
            )
        })?;
        let patch = partial(&text, &unit, reverse)?;
        repo.apply(patch, reverse)
    }

    /// Throws away working edits: a whole file, a hunk or selected lines.
    /// Staged content stays. An untracked file is deleted.
    pub fn discard(&self, repo: &Checkout, unit: Unit) -> Result<()> {
        let raw = self.verify(repo)?;
        match (self.change.side, &unit) {
            (Side::New, Unit::File) => {
                let path = repo.root.join(&self.change.path);
                if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    return fail("This path is a directory. Remove it in a shell if you mean to.");
                }
                std::fs::remove_file(&path).map_err(|e| {
                    Failed::Message(format!(
                        "Couldn't delete {} ({e}). The file is unchanged.",
                        self.change.label()
                    ))
                })
            }
            (Side::Work, Unit::File) => {
                repo.write(&["restore", "--worktree"], &self.change.paths())
            }
            (Side::Work, _) => {
                if self.change.code != 'M' || self.change.submodule || self.change.from.is_some() {
                    return fail(
                        "Only modified text files can discard part of a change. Discard the whole file from the list.",
                    );
                }
                let text = String::from_utf8(raw).map_err(|_| {
                    Failed::Message("This patch isn't UTF-8. Discard the whole file.".into())
                })?;
                repo.apply_to(partial(&text, &unit, true)?, true, false)
            }
            (Side::Index, _) => {
                fail("Staged changes aren't discarded. Unstage them first with space.")
            }
            _ => fail("Resolve the conflict first. Leaf doesn't discard a conflict result."),
        }
    }

    /// Keep a proposal valid across unrelated edits and line-number shifts.
    /// Include context, file identity and the actual +/- lines. Duplicate
    /// matches within a file are ambiguous and cannot be proposed.
    pub fn candidates(change: &Change, diff: &Diff) -> Vec<(usize, String)> {
        let [file] = diff.files() else { return vec![] };
        if change.side != Side::Work
            || change.code != 'M'
            || change.submodule
            || change.from.is_some()
            || file.binary
            || file.note.is_some()
            || file.identity.contains(" 120000")
        {
            return vec![];
        }
        let mut ids = Vec::new();
        let mut seen = BTreeSet::new();
        let mut ambiguous = BTreeSet::new();
        for (index, hunk) in file.hunks.iter().enumerate() {
            let mut hash = Sha256::new();
            hash.update(change.path.as_os_str().as_encoded_bytes());
            hash.update([0]);
            for row in hunk.first..hunk.end {
                hash.update(diff.raw_row(row).as_bytes());
                hash.update([0]);
            }
            let id = crate::git::token(&hash.finalize());
            if !seen.insert(id.clone()) {
                ambiguous.insert(id.clone());
            }
            ids.push((index, id));
        }
        ids.retain(|(_, id)| !ambiguous.contains(id));
        ids
    }
}

/// Build the patch from the exact original lines, including CRLF and Git's
/// no-final-newline markers. Unselected removals become context when staging.
/// Unselected additions become context when unstaging.
pub(crate) fn partial(text: &str, unit: &Unit, reverse: bool) -> Result<Vec<u8>> {
    let diff = Diff::parse(text.to_owned());
    let [file] = diff.files() else {
        return fail("Select a single text file to stage a hunk.");
    };
    if file.binary
        || file.note.is_some()
        || file.hunks.is_empty()
        || file.identity.contains(" 120000")
    {
        return fail(
            "This change needs a whole-file action. Select the file and check its contents first.",
        );
    }
    let rows = diff.rows();
    let hunk_header = |at: usize| rows[file.hunks[at].first - 1].start as usize;
    let header = text
        .get(..hunk_header(0))
        .ok_or(Failed::Format("patch header"))?;
    let mut output = String::new();
    // A partial patch does not represent the complete post-image object ID.
    for line in header.split_inclusive('\n') {
        if !line.starts_with("index ") {
            output.push_str(line);
        }
    }
    let paired = matches!(unit, Unit::Lines(_)).then(|| crate::diffview::paired_rows(&diff));
    let mut selected = false;
    for (i, hunk) in file.hunks.iter().enumerate() {
        let end = if i + 1 < file.hunks.len() {
            hunk_header(i + 1)
        } else {
            text.len()
        };
        match unit {
            Unit::Hunks(numbers) if numbers.contains(&i) => {
                output.push_str(&text[hunk_header(i)..end]);
                selected = true;
            }
            Unit::Hunk(number) if i == *number => {
                output.push_str(&text[hunk_header(i)..end]);
                selected = true;
            }
            Unit::Lines(lines) if lines.range(hunk.first..hunk.end).next().is_some() => {
                let mut body = String::new();
                let mut old = 0;
                let mut new = 0;
                let mut keep_marker = false;
                let mut changed = false;
                let order = paired.as_ref().ok_or(Failed::Format("selection"))?;
                for &index in order.iter().skip(hunk.first) {
                    let row = &rows[index];
                    let start = row.start as usize;
                    if start >= end {
                        break;
                    }
                    let raw = diff.raw_row(index);
                    if row.kind == Kind::NoNewline {
                        if keep_marker {
                            body.push_str(raw);
                        }
                        continue;
                    }
                    keep_marker = true;
                    if row.kind == Kind::Context || lines.contains(&index) {
                        body.push_str(raw);
                        old += usize::from(row.kind != Kind::Added);
                        new += usize::from(row.kind != Kind::Removed);
                        changed |= matches!(row.kind, Kind::Added | Kind::Removed);
                    } else if (row.kind == Kind::Added) == reverse {
                        body.push(' ');
                        body.push_str(&raw[1..]);
                        old += 1;
                        new += 1;
                    } else {
                        keep_marker = false;
                    }
                }
                if changed {
                    let line = diff.row_text(hunk.first - 1);
                    let mut parts = line.split_whitespace().skip(1);
                    let mut start = || {
                        parts
                            .next()
                            .and_then(|part| part.split(',').next())
                            .ok_or(Failed::Format("hunk range"))
                    };
                    output.push_str(&format!("@@ {},{old} {},{new} @@\n", start()?, start()?));
                    output.push_str(&body);
                    selected = true;
                }
            }
            _ => {}
        }
    }
    if !selected {
        return fail("Select a changed line or a hunk. Nothing was staged.");
    }
    Ok(output.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::Fixture;

    fn load(f: &Fixture, side: Side) -> (Live, Diff) {
        let status = f.repo.status().unwrap();
        let change = status
            .changes
            .iter()
            .find(|item| item.side == side)
            .unwrap();
        Live::load(&f.repo, &status.basis, change).unwrap()
    }

    #[test]
    fn staging_one_hunk_preserves_prior_staging_and_the_working_file() {
        let f = Fixture::new();
        let version = |a, b| format!("{a}\na\nb\nc\nd\ne\nf\ng\nh\n{b}\n");
        f.base(&version(1, 1));
        f.file("file", &version(2, 1));
        f.git(&["add", "file"]);
        f.file("file", &version(3, 2));
        let (live, diff) = load(&f, Side::Work);
        assert_eq!(diff.files()[0].hunks.len(), 2);
        live.stage(&f.repo, Unit::Hunk(1)).unwrap();
        assert_eq!(f.git(&["show", ":file"]), version(2, 2).trim_end());
        let (staged, _) = load(&f, Side::Index);
        staged.stage(&f.repo, Unit::Hunk(1)).unwrap();
        assert_eq!(f.git(&["show", ":file"]), version(2, 1).trim_end());
        assert_eq!(
            std::fs::read_to_string(f.repo.root.join("file")).unwrap(),
            version(3, 2)
        );
    }

    #[test]
    fn visual_lines_keep_crlf_and_no_final_newline_in_both_directions() {
        let f = Fixture::new();
        f.base("a\r\nb\r\nend");
        f.file("file", "A\r\nB\r\nend");
        let (live, diff) = load(&f, Side::Work);
        let selected = diff
            .rows()
            .iter()
            .enumerate()
            .filter(|(i, _)| matches!(diff.row_text(*i), "-a" | "+A"))
            .map(|(i, _)| i)
            .collect();
        live.stage(&f.repo, Unit::Lines(selected)).unwrap();
        assert_eq!(f.repo.read(&["show", ":file"]).unwrap(), b"A\r\nb\r\nend");
        f.git(&["add", "file"]);
        let (staged, diff) = load(&f, Side::Index);
        let selected = diff
            .rows()
            .iter()
            .enumerate()
            .filter(|(i, _)| matches!(diff.row_text(*i), "-b" | "+B"))
            .map(|(i, _)| i)
            .collect();
        staged.stage(&f.repo, Unit::Lines(selected)).unwrap();
        assert_eq!(f.repo.read(&["show", ":file"]).unwrap(), b"A\r\nb\r\nend");
    }

    #[test]
    fn a_patch_that_still_applies_after_an_external_edit_is_rejected() {
        let f = Fixture::new();
        f.base("before\n");
        f.file("file", "reviewed\n");
        let (live, _) = load(&f, Side::Work);
        f.file("file", "another edit\n");
        assert!(matches!(
            live.stage(&f.repo, Unit::Hunk(0)),
            Err(Failed::Stale(_))
        ));
        assert_eq!(f.git(&["show", ":file"]), "before");
        f.file("file", "reviewed\n");
        f.file("other", "unrelated");
        f.git(&["add", "other"]);
        assert!(matches!(
            live.stage(&f.repo, Unit::File),
            Err(Failed::Stale(_))
        ));
        assert_eq!(f.git(&["diff", "--cached", "--name-only"]), "other");
    }

    #[test]
    fn literal_untracked_path_can_be_staged_and_unstaged_before_first_commit() {
        let f = Fixture::new();
        f.file("a[1]", "literal");
        f.file("a1", "other");
        let status = f.repo.status().unwrap();
        let change = status
            .changes
            .iter()
            .find(|item| item.path == std::path::Path::new("a[1]"))
            .unwrap();
        let (live, _) = Live::load(&f.repo, &status.basis, change).unwrap();
        live.stage(&f.repo, Unit::File).unwrap();
        assert_eq!(f.git(&["ls-files"]), "a[1]");
        let (staged, _) = load(&f, Side::Index);
        staged.stage(&f.repo, Unit::File).unwrap();
        assert_eq!(f.git(&["ls-files"]), "");
        assert!(f.repo.root.join("a[1]").exists());
    }
}
