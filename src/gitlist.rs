//! Sources for the Git workspace. The outline is cheap to browse. Only the
//! selected item loads its diff, and only a live change grants stage access.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::diff::Diff;
use crate::git::{
    Basis, Change, Checkout, Failed, Result, Side, Status, fail, label, path_from_bytes,
    path_label, short,
};
use crate::gitagent::{Group, Handoff, Leftover, Proposal, Selection};
use crate::gitpatch::Live;
use crate::gitreview::{Round, Version};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Changes,
    History,
    Branches,
    Trees,
    Stashes,
    Groups,
    Since,
}

impl Tab {
    pub fn name(self) -> &'static str {
        match self {
            Self::Changes => "Changes",
            Self::History => "History",
            Self::Branches => "Branches",
            Self::Trees => "Worktrees",
            Self::Stashes => "Stashes",
            Self::Groups => "Commits",
            Self::Since => "Since review",
        }
    }

    pub fn empty(self) -> &'static str {
        match self {
            Self::Changes => "Working tree clean",
            Self::History => "No commits yet",
            Self::Branches => "No branches yet",
            Self::Trees => "No linked worktrees",
            Self::Stashes => "No stashes",
            Self::Groups => "No proposals or unstaged changes",
            Self::Since => "No edits since review",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Conflict {
    #[default]
    Result,
    Base,
    Ours,
    Theirs,
}

impl Conflict {
    pub fn next(self) -> Self {
        match self {
            Self::Result => Self::Base,
            Self::Base => Self::Ours,
            Self::Ours => Self::Theirs,
            Self::Theirs => Self::Result,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Result => "Working result",
            Self::Base => "Base · stage 1",
            Self::Ours => "Ours · stage 2",
            Self::Theirs => "Theirs · stage 3",
        }
    }

    fn version(self, repo: &Checkout, path: &Path) -> Result<Diff> {
        let stage = match self {
            Self::Base => "1",
            Self::Ours => "2",
            Self::Theirs => "3",
            Self::Result => return Err(Failed::Format("conflict side")),
        };
        let raw = repo.paths(&["ls-files", "--unmerged", "-z"], &[path])?;
        for record in raw.split(|c| *c == 0).filter(|r| !r.is_empty()) {
            let header = record
                .split(|c| *c == b'\t')
                .next()
                .ok_or(Failed::Format("conflict entry"))?;
            let text = std::str::from_utf8(header).map_err(|_| Failed::Format("conflict stage"))?;
            let mut fields = text.split(' ');
            let (Some(_), Some(id), Some(which)) = (fields.next(), fields.next(), fields.next())
            else {
                return Err(Failed::Format("conflict stage"));
            };
            if which != stage {
                continue;
            }
            let bytes = repo.read(&["cat-file", "blob", id])?;
            if bytes.contains(&0) {
                return fail("Binary conflict. Inspect this side in an external editor.");
            }
            let text = String::from_utf8(bytes).map_err(|_| {
                Failed::Message("This side isn't UTF-8. Inspect it in an external editor.".into())
            })?;
            return Ok(Diff::parse(
                Version::Text {
                    mode: "100644",
                    text,
                }
                .compare(&Version::Missing, path),
            ));
        }
        fail("This side has no file at the selected path.")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree {
    pub root: PathBuf,
    pub branch: Option<String>,
    head: String,
    state: String,
}

impl Tree {
    pub fn open(&self, repo: &Checkout) -> Result<Checkout> {
        let other = Checkout::open(&self.root)?;
        if other.common != repo.common
            || self.root.canonicalize().ok().as_ref() != Some(&other.root)
        {
            return fail("This path no longer belongs to this repository. Refresh worktrees.");
        }
        Ok(other)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    File(Change),
    Revision(PathBuf),
    Commit {
        oid: String,
        graph: String,
        subject: String,
        by: String,
    },
    Branch {
        name: String,
        oid: String,
        remote: bool,
        subject: String,
        upstream: String,
    },
    Tree(Tree),
    Stash {
        key: String,
        oid: String,
        subject: String,
    },
    Group(Group),
    Left(Leftover),
}

impl Item {
    pub fn name(&self) -> String {
        match self {
            Self::File(c) => c.label(),
            Self::Left(rest) => rest.change.label(),
            Self::Revision(p) => path_label(p),
            Self::Commit { graph, subject, .. } => format!("{graph} {subject}"),
            Self::Branch { name, .. } => name.clone(),
            Self::Tree(tree) => tree
                .branch
                .clone()
                .unwrap_or_else(|| format!("detached {}", short(&tree.head))),
            Self::Stash { key, subject, .. } => format!("{key}  {subject}"),
            Self::Group(group) => label(group.message.lines().next().unwrap_or_default()),
        }
    }

    pub fn section(&self) -> &'static str {
        match self {
            Self::File(c) => c.side.title(),
            Self::Revision(_) => "Since review",
            Self::Commit { .. } => "History",
            Self::Branch { remote: true, .. } => "Remote",
            Self::Branch { .. } => "Local",
            Self::Tree(_) => "Worktrees",
            Self::Stash { .. } => "Stashes",
            Self::Group(_) => "Proposed commits",
            Self::Left(_) => "Unassigned changes",
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::File(change) => Some(&change.path),
            Self::Left(rest) => Some(&rest.change.path),
            Self::Revision(path) => Some(path),
            _ => None,
        }
    }

    pub fn matches(&self, query: &str) -> bool {
        self.name().to_lowercase().contains(query)
            || match self {
                Self::Commit { oid, by, .. } => {
                    oid.starts_with(query) || by.to_lowercase().contains(query)
                }
                Self::Tree(tree) => path_label(&tree.root).to_lowercase().contains(query),
                _ => false,
            }
    }
}

fn history(repo: &Checkout, basis: &Basis, limit: usize) -> Result<Vec<Item>> {
    if basis.head.is_none() {
        return Ok(Vec::new());
    }
    let bytes = repo.read(&[
        "log",
        &format!("--max-count={limit}"),
        "--no-color",
        "--graph",
        "--no-show-signature",
        "--format=%x00%H%x00%an%x00%ar%x00%s%x00%d",
        "HEAD",
        "--",
    ])?;
    let mut items = Vec::new();
    for line in String::from_utf8_lossy(&bytes).lines() {
        let fields: Vec<_> = line.split('\0').collect();
        if fields.len() == 1 {
            continue;
        }
        let [graph, oid, author, date, subject, refs] = fields.as_slice() else {
            return Err(Failed::Format("history record"));
        };
        items.push(Item::Commit {
            graph: label(graph.trim_end()),
            oid: (*oid).to_owned(),
            subject: label(subject),
            by: label(&format!("{author}  ·  {date}{refs}")),
        });
    }
    Ok(items)
}

fn branches(repo: &Checkout) -> Result<Vec<Item>> {
    let bytes = repo.read(&[
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(upstream:short)%00%(subject)%00%(symref)",
        "refs/heads",
        "refs/remotes",
    ])?;
    let mut items = Vec::new();
    for line in bytes.split(|c| *c == b'\n').filter(|line| !line.is_empty()) {
        let fields: Vec<_> = line.split(|c| *c == 0).collect();
        let [reference, oid, upstream, subject, symbolic] = fields.as_slice() else {
            return Err(Failed::Format("branch record"));
        };
        if !symbolic.is_empty() {
            continue;
        }
        let raw = std::str::from_utf8(reference).map_err(|_| Failed::Format("branch name"))?;
        let (name, remote) = if let Some(name) = raw.strip_prefix("refs/heads/") {
            (name, false)
        } else if let Some(name) = raw.strip_prefix("refs/remotes/") {
            (name, true)
        } else {
            continue;
        };
        let oid = std::str::from_utf8(oid)
            .map_err(|_| Failed::Format("branch object"))?
            .to_owned();
        items.push(Item::Branch {
            name: name.into(),
            oid,
            remote,
            subject: label(&String::from_utf8_lossy(subject)),
            upstream: label(&String::from_utf8_lossy(upstream)),
        });
    }
    Ok(items)
}

fn worktrees(repo: &Checkout) -> Result<Vec<Item>> {
    let bytes = repo.read(&["worktree", "list", "--porcelain", "-z"])?;
    let mut entries = bytes.split(|c| *c == 0);
    let mut items = Vec::new();
    while let Some(field) = entries.next() {
        if field.is_empty() {
            continue;
        }
        let root = path_from_bytes(
            field
                .strip_prefix(b"worktree ")
                .ok_or(Failed::Format("worktree path"))?,
        )?;
        let mut tree = Tree {
            root,
            branch: None,
            head: String::new(),
            state: String::new(),
        };
        for item in entries.by_ref().take_while(|field| !field.is_empty()) {
            let item = String::from_utf8_lossy(item);
            if let Some(branch) = item.strip_prefix("branch refs/heads/") {
                tree.branch = Some(label(branch));
            } else if let Some(head) = item.strip_prefix("HEAD ") {
                tree.head = head.into();
            } else if item.starts_with("locked") || item.starts_with("prunable") || item == "bare" {
                tree.state = label(&item);
            }
        }
        items.push(Item::Tree(tree));
    }
    items.sort_by_key(|i| !matches!(i, Item::Tree(t) if t.root == repo.root));
    Ok(items)
}

fn stashes(repo: &Checkout) -> Result<Vec<Item>> {
    let raw = repo.read(&["stash", "list", "--format=%gd%x00%H%x00%gs"])?;
    String::from_utf8_lossy(&raw)
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split('\0').collect();
            let [key, oid, subject] = fields.as_slice() else {
                return Err(Failed::Format("stash record"));
            };
            Ok(Item::Stash {
                key: (*key).into(),
                oid: (*oid).into(),
                subject: label(subject),
            })
        })
        .collect()
}

pub enum Source {
    Live(Live),
    Group(Selection),
    ReadOnly,
}

pub struct Detail {
    pub source: Source,
    pub title: String,
    pub info: String,
    pub diff: Diff,
}

impl Detail {
    pub fn read(title: String, info: String, diff: Diff) -> Self {
        Self {
            title,
            info,
            diff,
            source: Source::ReadOnly,
        }
    }

    pub fn load(
        repo: &Checkout,
        status: &Status,
        item: &Item,
        round: Option<&Round>,
        side: Conflict,
    ) -> Result<Self> {
        let title = item.name();
        let parsed = |raw: Vec<u8>| Diff::parse(String::from_utf8_lossy(&raw).into_owned());
        match item {
            Item::Left(rest) => Ok(Self::read(
                title,
                "Outside proposed commits".into(),
                rest.diff(repo, &status.basis)?,
            )),
            Item::File(change) => {
                if change.side == Side::Conflict && side != Conflict::Result {
                    return Ok(Self::read(
                        title,
                        side.title().into(),
                        side.version(repo, &change.path)?,
                    ));
                }
                let (live, diff) = Live::load(repo, &status.basis, change)?;
                let info = match change.side {
                    Side::Work => "Index → working file",
                    Side::New => "Untracked file",
                    Side::Index => "HEAD → index",
                    Side::Conflict => {
                        "Working result · compare base, ours and theirs before resolving"
                    }
                };
                Ok(Self {
                    source: Source::Live(live),
                    title,
                    info: info.into(),
                    diff,
                })
            }
            Item::Revision(path) => {
                let round = round.ok_or(Failed::Stale("The review"))?;
                let notes = round
                    .notes
                    .iter()
                    .filter(|note| note.target.path() == path.to_string_lossy())
                    .map(|note| label(&note.body))
                    .collect::<Vec<_>>();
                let info = if notes.is_empty() {
                    "Reviewed version → working file".into()
                } else {
                    format!("Previous review  ·  {}", notes.join("   ·   "))
                };
                Ok(Self::read(title, info, round.diff(repo, path)?))
            }
            Item::Commit {
                oid, by, subject, ..
            } => {
                let raw = repo.read(&[
                    "show",
                    "--format=",
                    "--first-parent",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--no-show-signature",
                    "--patch",
                    oid,
                    "--",
                ])?;
                Ok(Self::read(
                    format!("{}  {subject}", short(oid)),
                    by.clone(),
                    parsed(raw),
                ))
            }
            Item::Branch {
                oid,
                subject,
                upstream,
                ..
            } => {
                let info = format!("{}  {subject}   {upstream}", short(oid));
                let base = status.basis.head.as_deref().unwrap_or(oid);
                let raw = repo.diff(&[base, oid], &[])?;
                Ok(Self::read(title, info, parsed(raw)))
            }
            Item::Tree(tree) => {
                let other = tree.open(repo)?;
                let data = other.status()?;
                let task = match Handoff::load(&data.basis) {
                    Ok(Some(h)) => format!("{}\n", h.describe(&data.basis)),
                    Ok(None) => String::new(),
                    Err(error) => format!("{}\n", label(&error.to_string())),
                };
                let info = format!(
                    "{task}{} unstaged  ·  {} staged  {}\n{}",
                    data.changes.len() - data.staged().count(),
                    data.staged().count(),
                    tree.state,
                    path_label(&tree.root)
                );
                let diff = if let Some(c) = data.changes.first() {
                    Live::load(&other, &data.basis, c)?.1
                } else {
                    Diff::parse(String::new())
                };
                Ok(Self::read(
                    format!("{title}   ·   Enter to inspect"),
                    info,
                    diff,
                ))
            }
            Item::Stash { oid, .. } => {
                let raw = repo.read(&[
                    "stash",
                    "show",
                    "--include-untracked",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--patch",
                    oid,
                ])?;
                Ok(Self::read(title, short(oid).into(), parsed(raw)))
            }
            Item::Group(group) => {
                let (selection, diff) = Selection::load(repo, status, group)?;
                Ok(Self {
                    title,
                    info: format!(
                        "{}  ·  {} already staged",
                        group.size(),
                        status.staged().count()
                    ),
                    source: Source::Group(selection),
                    diff,
                })
            }
        }
    }
}

#[derive(Clone)]
pub struct Request {
    pub tab: Tab,
    pub item: Option<Item>,
    pub index: usize,
    pub round: Option<Arc<Round>>,
    pub side: Conflict,
    pub limit: usize,
}

pub struct Page {
    pub status: Status,
    pub items: Vec<Item>,
    pub index: usize,
    pub revisions: Result<usize>,
    pub handoff: Result<Option<Handoff>>,
    pub detail: Result<Option<Detail>>,
}

impl Request {
    pub fn load(self, repo: &Checkout) -> Result<Page> {
        let status = repo.status()?;
        let round = self.round.as_deref();
        let changed = round.map(|r| r.changed(repo, &status)).transpose();
        let revisions = changed
            .as_ref()
            .map(|paths| paths.as_ref().map_or(0, Vec::len))
            .map_err(|e| Failed::Message(e.to_string()));
        let items = match self.tab {
            Tab::Changes => status.changes.iter().cloned().map(Item::File).collect(),
            Tab::Since => changed?
                .ok_or_else(|| Failed::Message("Save a checkpoint or send a review first.".into()))?
                .into_iter()
                .map(Item::Revision)
                .collect(),
            Tab::History => history(repo, &status.basis, self.limit)?,
            Tab::Branches => branches(repo)?,
            Tab::Trees => worktrees(repo)?,
            Tab::Stashes => stashes(repo)?,
            Tab::Groups => {
                let (groups, rest) = Proposal::list(repo, &status)?;
                groups
                    .into_iter()
                    .map(Item::Group)
                    .chain(rest.into_iter().map(Item::Left))
                    .collect()
            }
        };
        let index = self
            .item
            .as_ref()
            .and_then(|item| items.iter().position(|other| other == item))
            .unwrap_or_else(|| self.index.min(items.len().saturating_sub(1)));
        let detail = match items.get(index) {
            Some(item) => Detail::load(repo, &status, item, round, self.side).map(Some),
            None if self.tab == Tab::Changes && status.basis.head.is_some() => {
                let summaries = history(repo, &status.basis, 8)?
                    .into_iter()
                    .map(|item| item.name())
                    .collect::<Vec<_>>();
                Ok(Some(Detail::read(
                    "Working tree clean".into(),
                    summaries.join("\n"),
                    Diff::parse(String::new()),
                )))
            }
            None => Ok(None),
        };
        let handoff = Handoff::load(&status.basis);
        Ok(Page {
            status,
            items,
            index,
            revisions,
            handoff,
            detail,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::Fixture;

    fn load(f: &Fixture, tab: Tab) -> Page {
        Request {
            tab,
            item: None,
            index: 0,
            round: None,
            side: Conflict::Result,
            limit: 50,
        }
        .load(&f.repo)
        .unwrap()
    }

    #[test]
    fn browse_history_branches_and_stashes_without_staging() {
        let f = Fixture::new();
        f.base("before\n");
        f.file("file", "after\n");
        f.file("new", "new file\n");
        f.git(&["stash", "push", "--include-untracked", "-m", "WIP"]);
        for tab in [Tab::History, Tab::Branches, Tab::Stashes] {
            let page = load(&f, tab);
            assert_eq!(page.items.len(), 1);
            let detail = page.detail.unwrap().unwrap();
            assert!(matches!(detail.source, Source::ReadOnly));
            if tab == Tab::Stashes {
                assert_eq!(detail.diff.files().len(), 2);
            }
            if tab == Tab::History {
                assert_eq!(detail.diff.files()[0].path(), "file");
            }
        }
        assert!(f.repo.status().unwrap().changes.is_empty());
    }

    #[test]
    fn inspecting_a_linked_worktree_never_switches_the_first() {
        let f = Fixture::new();
        f.base("one\n");
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("space tree");
        f.git(&["worktree", "add", "-b", "topic", path.to_str().unwrap()]);
        std::fs::write(path.join("file"), "changed in topic\n").unwrap();
        let page = load(&f, Tab::Trees);
        assert_eq!(page.items.len(), 2);
        let Item::Tree(tree) = &page.items[1] else {
            panic!("not a worktree")
        };
        let linked = tree.open(&f.repo).unwrap();
        let status = linked.status().unwrap();
        assert_eq!(status.basis.name(), "topic");
        assert_eq!(status.changes.len(), 1);
        assert_eq!(linked.common, f.repo.common);
        assert_ne!(linked.dir, f.repo.dir);
        assert!(f.repo.status().unwrap().changes.is_empty());
        assert_eq!(f.git(&["branch", "--show-current"]), "main");
    }

    #[test]
    fn conflicts_expose_each_named_version_and_the_working_result() {
        let f = Fixture::new();
        f.base("before\n");
        f.git(&["switch", "-c", "other"]);
        f.file("file", "theirs\n");
        f.git(&["commit", "-qam", "other"]);
        f.git(&["switch", "main"]);
        f.file("file", "ours\n");
        f.git(&["commit", "-qam", "main"]);
        assert!(f.repo.write(&["merge", "other"], &[]).is_err());
        let page = load(&f, Tab::Changes);
        assert!(page.status.conflicts());
        let shown = page.detail.unwrap().unwrap();
        let Source::Live(live) = shown.source else {
            panic!("missing conflict result")
        };
        assert!(crate::gitops::resolve(&f.repo, &live).is_err());
        for (kind, value) in [
            (Conflict::Base, "before"),
            (Conflict::Ours, "ours"),
            (Conflict::Theirs, "theirs"),
        ] {
            let diff = kind.version(&f.repo, Path::new("file")).unwrap();
            assert!((0..diff.rows().len()).any(|row| diff.content(row) == value));
        }
        f.file("file", "merged\n");
        assert!(crate::gitops::resolve(&f.repo, &live).is_err());
        let Source::Live(fresh) = load(&f, Tab::Changes).detail.unwrap().unwrap().source else {
            panic!("missing updated result")
        };
        crate::gitops::resolve(&f.repo, &fresh).unwrap();
        assert!(!f.repo.status().unwrap().conflicts());
        assert_eq!(f.git(&["show", ":file"]), "merged");
    }
}
