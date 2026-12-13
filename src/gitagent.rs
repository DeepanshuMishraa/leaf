//! Optional, local exchanges with an agent. Store handoff metadata and
//! proposed hunk IDs only. No stored value is a command or grants a write.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::diff::Diff;
use crate::git::{Basis, Change, Checkout, Failed, Result, Side, Status, fail, label, token};
use crate::gitpatch::{Live, Unit, partial};

const MAX_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub task: String,
    pub pane: Option<String>,
    pub checks: Option<String>,
    pub head: Option<String>,
    /// A suggested commit message. Leaf fills the commit box with it.
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub message: String,
    pub hunks: Vec<String>,
}

impl Group {
    pub fn size(&self) -> String {
        match self.hunks.len() {
            1 => "1 proposed hunk".into(),
            n => format!("{n} proposed hunks"),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    groups: Vec<Group>,
}

fn location(basis: &Basis, kind: &str) -> PathBuf {
    let mut hash = Sha256::new();
    hash.update(basis.root.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(basis.branch.as_deref().unwrap_or("HEAD").as_bytes());
    crate::progress::default_path()
        .with_file_name("git")
        .join(token(&hash.finalize()))
        .join(kind)
}

fn save(basis: &Basis, kind: &str, value: &impl Serialize) -> Result<()> {
    let path = location(basis, kind);
    let body = serde_json::to_string(value).map_err(|e| Failed::Message(e.to_string()))?;
    let dir = path.parent().ok_or(Failed::Format("Leaf data path"))?;
    std::fs::create_dir_all(dir)
        .and_then(|()| crate::config::atomic_write(&path, &body))
        .map_err(|e| {
            Failed::Message(format!(
                "Couldn't save {kind} ({e}). Check permissions in {}.",
                dir.display()
            ))
        })
}

fn read<T: serde::de::DeserializeOwned>(basis: &Basis, kind: &str) -> Result<Option<T>> {
    let path = location(basis, kind);
    match std::fs::File::open(&path) {
        Ok(file) => parse(file).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => fail(format!(
            "Couldn't read {} ({e}). Check the file permissions.",
            path.display()
        )),
    }
}

fn parse<T: serde::de::DeserializeOwned>(source: impl Read) -> Result<T> {
    let mut bytes = Vec::new();
    source
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Failed::Message(format!("Couldn't read the handoff or proposal ({e}).")))?;
    if bytes.len() as u64 > MAX_BYTES {
        return fail("The handoff or proposal exceeds 256 KiB. Send a smaller one.");
    }
    serde_json::from_slice(&bytes).map_err(|e| {
        Failed::Message(format!(
            "Invalid handoff or proposal ({e}). Check leaf git --help."
        ))
    })
}

pub fn valid_pane(pane: &str) -> bool {
    !pane.is_empty()
        && pane.len() <= 256
        && !pane.starts_with('-')
        && pane
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"%:._-".contains(&c))
}

impl Handoff {
    pub fn load(basis: &Basis) -> Result<Option<Self>> {
        read(basis, "handoff.json")
    }

    pub fn register(basis: &Basis, args: &[String]) -> Result<()> {
        let mut fields = args.iter();
        let mut task = None;
        let mut pane = None;
        let mut checks = None;
        let mut message = None;
        while let Some(word) = fields.next() {
            match word.as_str() {
                "--reply-to" if pane.is_none() => {
                    let value = fields.next().filter(|s| valid_pane(s)).ok_or_else(|| {
                        Failed::Message("Supply a pane ID after --reply-to.".into())
                    })?;
                    pane = Some(value.clone());
                }
                "--checks" if checks.is_none() => {
                    let value = fields
                        .next()
                        .filter(|s| {
                            !s.trim().is_empty()
                                && s.len() <= 1000
                                && !s.chars().any(char::is_control)
                        })
                        .ok_or_else(|| {
                            Failed::Message(
                                "Give --checks a one-line summary of at most 1,000 bytes.".into(),
                            )
                        })?;
                    checks = Some(value.clone());
                }
                "--message" if message.is_none() => {
                    let value = fields
                        .next()
                        .filter(|s| {
                            !s.trim().is_empty()
                                && s.len() <= 4000
                                && !s.chars().any(|c| c.is_control() && c != '\n')
                        })
                        .ok_or_else(|| {
                            Failed::Message(
                                "Give --message a commit message of at most 4,000 bytes.".into(),
                            )
                        })?;
                    message = Some(value.trim().to_owned());
                }
                _ if task.is_none()
                    && !word.starts_with('-')
                    && !word.trim().is_empty()
                    && word.len() <= 256
                    && !word.chars().any(char::is_control) =>
                {
                    task = Some(word.clone())
                }
                _ => {
                    return fail(
                        "Use leaf git handoff \"task\" [--reply-to pane] [--checks \"report\"] [--message \"commit message\"].",
                    );
                }
            }
        }
        let task =
            task.ok_or_else(|| Failed::Message("Give the handoff a short task title.".into()))?;
        save(
            basis,
            "handoff.json",
            &Self {
                task,
                pane,
                checks,
                head: basis.head.clone(),
                message,
            },
        )
    }

    pub fn describe(&self, basis: &Basis) -> String {
        let mut text = format!("Task  {}", label(&self.task));
        if let Some(checks) = &self.checks {
            text.push_str(&format!("   ·   Reported  {}", label(checks)));
        }
        if self.head != basis.head {
            text.push_str("   ·   HEAD has moved");
        }
        text
    }
}

#[derive(Serialize)]
struct Candidate {
    id: String,
    header: String,
    added: u32,
    removed: u32,
}

#[derive(Default)]
pub struct Catalog {
    files: BTreeMap<PathBuf, Vec<(usize, Candidate)>>,
    totals: BTreeMap<PathBuf, usize>,
}

impl Catalog {
    fn scan(repo: &Checkout, status: &Status) -> Result<Self> {
        let mut catalog = Self::default();
        let mut total = 0;
        let eligible: BTreeMap<_, _> = status
            .changes
            .iter()
            .filter(|c| c.side == Side::Work && c.code == 'M' && !c.submodule)
            .take(256)
            .map(|c| (c.path.as_path(), c))
            .collect();
        let paths: Vec<_> = eligible.keys().copied().collect();
        for batch in paths.chunks(32) {
            let bytes = repo.diff(&["--no-renames"], batch)?;
            // Git prefixes every content line, so an unprefixed diff header
            // always begins a file. Decode each separately so one non-UTF-8
            // change doesn't hide its neighbours.
            let mut start = 0;
            for end in bytes
                .iter()
                .enumerate()
                .filter_map(|(i, b)| {
                    (*b == b'\n' && bytes[i + 1..].starts_with(b"diff --git ")).then_some(i + 1)
                })
                .chain([bytes.len()])
            {
                let raw = &bytes[start..end];
                start = end;
                total += raw.len();
                if total > 32 * 1024 * 1024 {
                    return Ok(catalog);
                }
                let Ok(text) = std::str::from_utf8(raw) else {
                    continue;
                };
                let diff = Diff::parse(text.to_owned());
                let [file] = diff.files() else {
                    continue;
                };
                let Some(change) = eligible.get(Path::new(file.path())) else {
                    continue;
                };
                catalog.totals.insert(change.path.clone(), file.hunks.len());
                let mut options = Vec::new();
                for (index, id) in Live::candidates(change, &diff) {
                    let hunk = &diff.files()[0].hunks[index];
                    let mut candidate = Candidate {
                        id,
                        header: diff.row_text(hunk.first - 1).to_owned(),
                        added: 0,
                        removed: 0,
                    };
                    for row in &diff.rows()[hunk.first..hunk.end] {
                        match row.kind {
                            crate::diff::Kind::Added => candidate.added += 1,
                            crate::diff::Kind::Removed => candidate.removed += 1,
                            _ => {}
                        }
                    }
                    options.push((index, candidate));
                }
                catalog.files.insert(change.path.clone(), options);
            }
        }
        Ok(catalog)
    }

    pub fn status_json(repo: &Checkout, status: &Status) -> Result<serde_json::Value> {
        let catalog = Self::scan(repo, status)?;
        let changes = status.changes.iter().map(|c| {
            let hunks: Vec<_> = catalog.files.get(&c.path).filter(|_| c.side == Side::Work)
                .into_iter().flatten().map(|(_,h)| h).collect();
            serde_json::json!({
                "path":c.path.to_string_lossy(), "path_base64url":token(c.path.as_os_str().as_encoded_bytes()),
                "from":c.from.as_deref().map(std::path::Path::to_string_lossy),
                "side": c.side.title(), "code": c.code, "hunks":hunks,
            })
        }).collect::<Vec<_>>();
        Ok(serde_json::json!({
            "root":repo.root.to_string_lossy(), "branch":status.basis.branch, "head":status.basis.head,
            "operation":status.basis.operation.map(|op| op.name()), "upstream":status.upstream,
            "ahead":status.ahead, "behind":status.behind, "changes":changes
        }))
    }

    fn select(&self, group: &Group, status: &Status) -> Result<Vec<(Change, BTreeSet<usize>)>> {
        let mut ids: BTreeSet<_> = group.hunks.iter().collect();
        let mut targets = Vec::new();
        for change in status.changes.iter().filter(|c| c.side == Side::Work) {
            let Some(hunks) = self.files.get(&change.path) else {
                continue;
            };
            let selected: BTreeSet<_> = hunks
                .iter()
                .filter_map(|(index, h)| ids.remove(&h.id).then_some(*index))
                .collect();
            if !selected.is_empty() {
                targets.push((change.clone(), selected));
            }
        }
        if !ids.is_empty() || targets.is_empty() {
            return fail(
                "A proposed hunk has changed or was already staged. Review the remaining changes or request a fresh proposal.",
            );
        }
        Ok(targets)
    }
}

impl Proposal {
    fn validate(&self) -> Result<()> {
        if self.groups.is_empty() || self.groups.len() > 64 {
            return fail("Propose between 1 and 64 commits.");
        }
        let mut used = BTreeSet::new();
        for group in &self.groups {
            if group.message.trim().is_empty()
                || group.message.len() > 4096
                || group.message.chars().any(|c| c.is_control() && c != '\n')
                || group.hunks.is_empty()
            {
                return fail("Each commit needs a message and at least one hunk ID.");
            }
            for id in &group.hunks {
                if !used.insert(id) {
                    return fail("Two selections overlap. Assign each hunk to only one commit.");
                }
            }
        }
        Ok(())
    }

    pub fn submit(repo: &Checkout, status: &Status, source: impl Read) -> Result<()> {
        let plan: Self = parse(source)?;
        plan.validate()?;
        let catalog = Catalog::scan(repo, status)?;
        for group in &plan.groups {
            catalog.select(group, status)?;
        }
        repo.check(&status.basis)?;
        save(&status.basis, "proposal.json", &plan)
    }

    pub fn list(repo: &Checkout, status: &Status) -> Result<(Vec<Group>, Vec<Leftover>)> {
        let plan: Option<Self> = read(&status.basis, "proposal.json")?;
        Self::split(repo, status, plan)
    }

    fn split(
        repo: &Checkout,
        status: &Status,
        plan: Option<Self>,
    ) -> Result<(Vec<Group>, Vec<Leftover>)> {
        let mut groups = Vec::new();
        let mut catalog = Catalog::default();
        let mut assigned = BTreeSet::new();
        if let Some(plan) = plan {
            plan.validate()?;
            catalog = Catalog::scan(repo, status)?;
            for group in plan.groups {
                if catalog.select(&group, status).is_ok() {
                    for id in &group.hunks {
                        assigned.insert(id.clone());
                    }
                }
                groups.push(group);
            }
        }
        let mut rest = Vec::new();
        for change in status.changes.iter().filter(|c| c.side != Side::Index) {
            let skip: BTreeSet<_> = catalog
                .files
                .get(&change.path)
                .into_iter()
                .flatten()
                .filter(|(_, h)| assigned.contains(&h.id))
                .map(|(_, h)| h.id.clone())
                .collect();
            if !skip.is_empty() && catalog.totals.get(&change.path) == Some(&skip.len()) {
                continue;
            }
            rest.push(Leftover {
                change: change.clone(),
                skip,
            });
        }
        Ok((groups, rest))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leftover {
    pub change: Change,
    skip: BTreeSet<String>,
}

impl Leftover {
    pub fn diff(&self, repo: &Checkout, basis: &Basis) -> Result<Diff> {
        let (live, diff) = Live::load(repo, basis, &self.change)?;
        if self.skip.is_empty() {
            return Ok(diff);
        }
        let skip: BTreeSet<_> = Live::candidates(&self.change, &diff)
            .into_iter()
            .filter_map(|(index, id)| self.skip.contains(&id).then_some(index))
            .collect();
        if skip.len() != self.skip.len() {
            return Err(Failed::Stale("The unassigned hunks"));
        }
        let include = (0..diff.files()[0].hunks.len())
            .filter(|i| !skip.contains(i))
            .collect();
        let bytes = live.verify(repo)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| Failed::Stale("The proposed file"))?;
        let raw = partial(text, &Unit::Hunks(include), false)?;
        Ok(Diff::parse(
            String::from_utf8(raw).map_err(|_| Failed::Format("proposal patch"))?,
        ))
    }
}

pub struct Selection {
    pub group: Group,
    files: Vec<(Live, BTreeSet<usize>)>,
}

impl Selection {
    pub fn load(repo: &Checkout, status: &Status, group: &Group) -> Result<(Self, Diff)> {
        let catalog = Catalog::scan(repo, status)?;
        let mut patch = String::new();
        let mut files = Vec::new();
        for (change, indices) in catalog.select(group, status)? {
            let (live, _) = Live::load(repo, &status.basis, &change)?;
            let bytes = live.verify(repo)?;
            let text = String::from_utf8(bytes).map_err(|_| Failed::Stale("The proposed text"))?;
            let now = Live::candidates(&change, &Diff::parse(text.clone()));
            if now
                .iter()
                .filter(|(_, id)| group.hunks.contains(id))
                .map(|(i, _)| *i)
                .collect::<BTreeSet<_>>()
                != indices
            {
                return Err(Failed::Stale("The proposed hunks"));
            }
            let bytes = partial(&text, &Unit::Hunks(indices.clone()), false)?;
            patch
                .push_str(&String::from_utf8(bytes).map_err(|_| Failed::Format("proposal patch"))?);
            files.push((live, indices));
        }
        Ok((
            Self {
                group: group.clone(),
                files,
            },
            Diff::parse(patch),
        ))
    }

    pub fn stage(&self, repo: &Checkout) -> Result<()> {
        let mut patch = Vec::new();
        for (live, indices) in &self.files {
            let bytes = live.verify(repo)?;
            let text = String::from_utf8(bytes).map_err(|_| Failed::Stale("The proposed text"))?;
            patch.extend(partial(&text, &Unit::Hunks(indices.clone()), false)?);
        }
        repo.apply(patch, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::Fixture;

    #[test]
    fn leftovers_show_only_unassigned_hunks_even_with_other_file_types() {
        let f = Fixture::new();
        f.base("one\n1\n2\n3\n4\n5\n6\n7\n8\ntwo\n");
        f.file("spaced name", "first\n");
        f.file("not-text", "first\n");
        f.git(&["add", "spaced name", "not-text"]);
        f.git(&["commit", "-qm", "More files"]);
        f.file("file", "included\n1\n2\n3\n4\n5\n6\n7\n8\nleftover\n");
        f.file("spaced name", "second\n");
        f.file("untracked", "note\n");
        std::fs::write(f.repo.root.join("not-text"), [0xff, 0xab, 0x51]).unwrap();
        let status = f.repo.status().unwrap();
        let catalog = Catalog::scan(&f.repo, &status).unwrap();
        let chosen = catalog.files[Path::new("file")][0].1.id.clone();
        let spaced = catalog.files[Path::new("spaced name")][0].1.id.clone();
        let group = Group {
            message: "Change policy".into(),
            hunks: vec![chosen, spaced],
        };
        let (_, left) = Proposal::split(
            &f.repo,
            &status,
            Some(Proposal {
                groups: vec![group],
            }),
        )
        .unwrap();
        assert_eq!(left.len(), 3);
        let partial = left
            .iter()
            .find(|l| l.change.path == Path::new("file"))
            .unwrap();
        let patch = partial.diff(&f.repo, &status.basis).unwrap();
        assert_eq!(patch.files()[0].hunks.len(), 1);
        assert!((0..patch.rows().len()).any(|i| patch.content(i) == "leftover"));
        assert!(!(0..patch.rows().len()).any(|i| patch.content(i) == "included"));
    }

    #[test]
    fn only_current_non_overlapping_hunks_can_be_proposed() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("file", "new\n");
        let status = f.repo.status().unwrap();
        let catalog = Catalog::scan(&f.repo, &status).unwrap();
        let id = catalog.files[std::path::Path::new("file")][0].1.id.clone();
        let group = Group {
            message: "Update".into(),
            hunks: vec![id],
        };
        assert!(
            Proposal {
                groups: vec![group.clone(), group.clone()]
            }
            .validate()
            .is_err()
        );
        assert!(parse::<Proposal>(br#"{"groups":[],"command":"bad"}"#.as_slice()).is_err());
        f.file("file", "another\n");
        assert!(Selection::load(&f.repo, &status, &group).is_err());
        assert!(f.git(&["diff", "--cached", "--name-only"]).is_empty());
    }

    #[test]
    fn group_is_all_or_nothing_and_preserves_prior_staging() {
        let f = Fixture::new();
        f.base("first\n");
        f.file("second", "two\n");
        f.git(&["add", "second"]);
        f.git(&["commit", "-qm", "second"]);
        f.file("existing", "stay staged");
        f.git(&["add", "existing"]);
        f.file("file", "one\n");
        f.file("second", "two revised\n");
        let status = f.repo.status().unwrap();
        let catalog = Catalog::scan(&f.repo, &status).unwrap();
        let group = Group {
            message: "Both".into(),
            hunks: catalog.files.values().map(|v| v[0].1.id.clone()).collect(),
        };
        assert_eq!(group.hunks.len(), 2);
        let (selection, patch) = Selection::load(&f.repo, &status, &group).unwrap();
        assert_eq!(patch.files().len(), 2);
        f.file("second", "another edit\n");
        assert!(selection.stage(&f.repo).is_err());
        assert_eq!(f.git(&["diff", "--cached", "--name-only"]), "existing");
        f.file("second", "two revised\n");
        selection.stage(&f.repo).unwrap();
        assert_eq!(
            f.git(&["diff", "--cached", "--name-only"]),
            "existing\nfile\nsecond"
        );
        assert!(f.git(&["diff", "--name-only"]).is_empty());
    }

    #[test]
    fn a_later_group_survives_staging_a_nearby_commit() {
        let f = Fixture::new();
        f.base("old\n1\n2\n3\n4\n5\n6\n7\n8\nlast\n");
        f.file("file", "intro\nnew\n1\n2\n3\n4\n5\n6\n7\n8\nend\n");
        let status = f.repo.status().unwrap();
        let ids = Catalog::scan(&f.repo, &status).unwrap();
        let targets = ids.files.values().next().unwrap();
        assert_eq!(targets.len(), 2);
        for (_, hunk) in targets {
            let next = f.repo.status().unwrap();
            let group = Group {
                message: "Test".into(),
                hunks: vec![hunk.id.clone()],
            };
            let (selection, _) = Selection::load(&f.repo, &next, &group).unwrap();
            selection.stage(&f.repo).unwrap();
            f.git(&["commit", "-qm", "one hunk"]);
        }
        assert!(f.repo.status().unwrap().changes.is_empty());
    }
}
