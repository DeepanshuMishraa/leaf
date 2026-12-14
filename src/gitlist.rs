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
    Reflog,
}

impl Tab {
    pub fn empty(self) -> &'static str {
        match self {
            Self::Changes => "Working tree clean",
            Self::History => "No commits yet",
            Self::Branches => "No branches yet",
            Self::Trees => "No linked worktrees",
            Self::Stashes => "No stashes",
            Self::Groups => "No proposals or unstaged changes",
            Self::Since => "No edits since review",
            Self::Reflog => "No reflog yet",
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
        parents: Vec<String>,
        subject: String,
        by: String,
        /// Branch and tag names that point here, as `git log` decorates them.
        refs: Vec<String>,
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
    Tag {
        name: String,
        oid: String,
        subject: String,
    },
    Remote {
        name: String,
        url: String,
    },
    /// A folder of changes in the tree view, on one side.
    Dir {
        side: Side,
        path: PathBuf,
    },
    /// A submodule, with the commit it is at and Git's state mark: `-` not
    /// checked out, `+` at another commit than recorded, `U` conflicted.
    Submodule {
        path: PathBuf,
        oid: String,
        state: char,
    },
}

impl Item {
    pub fn name(&self) -> String {
        match self {
            Self::File(c) => c.label(),
            Self::Left(rest) => rest.change.label(),
            Self::Revision(p) => path_label(p),
            Self::Commit { subject, .. } => subject.clone(),
            Self::Branch { name, .. } => name.clone(),
            Self::Tree(tree) => tree
                .branch
                .clone()
                .unwrap_or_else(|| format!("detached {}", short(&tree.head))),
            Self::Stash { key, subject, .. } => format!("{key}  {subject}"),
            Self::Group(group) => label(group.message.lines().next().unwrap_or_default()),
            Self::Tag { name, .. } | Self::Remote { name, .. } => name.clone(),
            Self::Dir { path, .. } => format!("{}/", path_label(path)),
            Self::Submodule { path, .. } => path_label(path),
        }
    }

    /// The commit a history, reflog, branch or tag row points at.
    pub fn oid(&self) -> Option<&str> {
        match self {
            Self::Commit { oid, .. }
            | Self::Branch { oid, .. }
            | Self::Tag { oid, .. }
            | Self::Stash { oid, .. } => Some(oid),
            _ => None,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::File(change) => Some(&change.path),
            Self::Left(rest) => Some(&rest.change.path),
            Self::Revision(path) | Self::Dir { path, .. } | Self::Submodule { path, .. } => {
                Some(path)
            }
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
                Self::Remote { url, .. } => url.to_lowercase().contains(query),
                _ => false,
            }
    }
}

fn history(
    repo: &Checkout,
    basis: &Basis,
    limit: usize,
    path: Option<&Path>,
    rev: Option<&str>,
) -> Result<Vec<Item>> {
    if basis.head.is_none() {
        return Ok(Vec::new());
    }
    let paths: Vec<&Path> = path.into_iter().collect();
    let bytes = repo.paths(
        &[
            "log",
            &format!("--max-count={limit}"),
            "--no-color",
            "--topo-order",
            "--decorate=full",
            "--no-show-signature",
            "--format=%H%x00%P%x00%an%x00%ar%x00%s%x00%D",
            "--end-of-options",
            rev.unwrap_or("HEAD"),
        ],
        &paths,
    )?;
    let mut items = Vec::new();
    for line in String::from_utf8_lossy(&bytes).lines() {
        let fields: Vec<_> = line.split('\0').collect();
        let [oid, parents, author, date, subject, refs] = fields.as_slice() else {
            return Err(Failed::Format("history record"));
        };
        items.push(Item::Commit {
            oid: (*oid).to_owned(),
            parents: parents.split_whitespace().map(str::to_owned).collect(),
            subject: label(subject),
            by: label(&format!("{author}  ·  {date}")),
            refs: refs
                .split(", ")
                .filter(|r| !r.is_empty() && *r != "HEAD" && !r.ends_with("/HEAD"))
                .map(|r| label(r.strip_prefix("HEAD -> ").unwrap_or(r)))
                .collect(),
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

fn tags(repo: &Checkout) -> Result<Vec<Item>> {
    let raw = repo.read(&[
        "for-each-ref",
        "--sort=-creatordate",
        "--format=%(refname:short)%00%(objectname)%00%(*objectname)%00%(subject)",
        "refs/tags",
    ])?;
    String::from_utf8_lossy(&raw)
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split('\0').collect();
            let [name, oid, peeled, subject] = fields.as_slice() else {
                return Err(Failed::Format("tag record"));
            };
            // An annotated tag names its tag object; the commit is under it.
            let oid = if peeled.is_empty() { oid } else { peeled };
            Ok(Item::Tag {
                name: label(name),
                oid: (*oid).into(),
                subject: label(subject),
            })
        })
        .collect()
}

fn remotes(repo: &Checkout) -> Result<Vec<Item>> {
    let raw = repo.text(&["remote", "-v"])?;
    let mut items: Vec<Item> = Vec::new();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(url)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !items
            .iter()
            .any(|i| matches!(i, Item::Remote { name: n, .. } if n == name))
        {
            items.push(Item::Remote {
                name: label(name),
                url: label(url),
            });
        }
    }
    Ok(items)
}

fn reflog(repo: &Checkout, basis: &Basis, limit: usize) -> Result<Vec<Item>> {
    if basis.head.is_none() {
        return Ok(Vec::new());
    }
    let raw = repo.read(&[
        "reflog",
        &format!("--max-count={limit}"),
        "--no-color",
        "--format=%H%x00%gd%x00%gs%x00%cr",
        "HEAD",
        "--",
    ])?;
    String::from_utf8_lossy(&raw)
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split('\0').collect();
            let [oid, selector, subject, date] = fields.as_slice() else {
                return Err(Failed::Format("reflog record"));
            };
            Ok(Item::Commit {
                oid: (*oid).into(),
                parents: Vec::new(),
                subject: label(subject),
                by: label(date),
                refs: vec![label(selector)],
            })
        })
        .collect()
}

/// Submodules from `git submodule status`, when the repository has any.
fn submodules(repo: &Checkout) -> Result<Vec<Item>> {
    if !repo.root.join(".gitmodules").exists() {
        return Ok(Vec::new());
    }
    let text = repo.text(&["submodule", "status"])?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut chars = line.chars();
            let state = chars.next()?;
            let mut words = chars.as_str().split_whitespace();
            let oid = words.next()?.to_owned();
            let path = PathBuf::from(words.next()?);
            Some(Item::Submodule { path, oid, state })
        })
        .collect())
}

/// One line of `git blame`: the commit that last changed it and who wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blamed {
    pub oid: String,
    pub who: String,
    pub text: String,
}

/// Who last changed each line of a committed file.
pub fn blame(repo: &Checkout, path: &Path) -> Result<Vec<Blamed>> {
    let raw = repo.paths(&["blame", "--porcelain"], &[path])?;
    Ok(parse_blame(&String::from_utf8_lossy(&raw)))
}

/// Porcelain blame names each commit's author once, at its first line.
fn parse_blame(text: &str) -> Vec<Blamed> {
    let mut authors = std::collections::HashMap::<&str, String>::new();
    let mut lines = Vec::new();
    let mut oid = "";
    for line in text.lines() {
        if let Some(content) = line.strip_prefix('\t') {
            lines.push(Blamed {
                oid: oid.to_owned(),
                who: authors.get(oid).cloned().unwrap_or_default(),
                text: content.replace('\t', "    "),
            });
        } else if let Some(name) = line.strip_prefix("author ") {
            authors.insert(oid, label(name));
        } else if let Some(first) = line.split(' ').next()
            && first.len() >= 40
            && first.bytes().all(|b| b.is_ascii_hexdigit())
        {
            oid = first;
        }
    }
    lines
}

/// Changes as a folder tree: each side's files under rows for their
/// folders, so a folder can be staged or discarded at once.
fn tree(changes: &[Change]) -> Vec<Item> {
    let mut items = Vec::new();
    let mut open: Vec<PathBuf> = Vec::new();
    let mut side = None;
    for change in changes {
        if side != Some(change.side) {
            side = Some(change.side);
            open.clear();
        }
        let parent = change.path.parent().unwrap_or(Path::new(""));
        open.retain(|dir| parent.starts_with(dir));
        for dir in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
            if dir.as_os_str().is_empty() || open.iter().any(|o| o == dir) {
                continue;
            }
            open.push(dir.to_owned());
            items.push(Item::Dir {
                side: change.side,
                path: dir.to_owned(),
            });
        }
        items.push(Item::File(change.clone()));
    }
    items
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
        compare: Option<&str>,
    ) -> Result<Self> {
        let title = item.name();
        let parsed = |raw: Vec<u8>| Diff::parse(String::from_utf8_lossy(&raw).into_owned());
        if let (Some(base), Some(oid)) = (compare, item.oid())
            && !matches!(item, Item::Stash { .. })
        {
            let raw = repo.diff(&["--find-renames", base, oid], &[])?;
            return Ok(Self::read(
                title,
                format!("changes from {} to {}", short(base), short(oid)),
                parsed(raw),
            ));
        }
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
                // The list section already says which side this is.
                let info = match change.side {
                    Side::Conflict => "working result · x compares base, ours and theirs",
                    _ => "",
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
                    .notes_for(path)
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
                Ok(Self::read(title, info, diff))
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
            Item::Tag { oid, subject, .. } => {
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
                    title,
                    format!("{}  {subject}", short(oid)),
                    parsed(raw),
                ))
            }
            Item::Remote { name, url } => {
                let branches = repo.text(&[
                    "for-each-ref",
                    "--format=%(refname:lstrip=3)",
                    &format!("refs/remotes/{name}"),
                ])?;
                Ok(Self::read(
                    title,
                    format!("{url}\n\n{}", label(&branches)),
                    Diff::parse(String::new()),
                ))
            }
            Item::Dir { side, path } => {
                let raw = match side {
                    Side::Index => repo.diff(&["--cached"], &[path])?,
                    Side::New => {
                        // Untracked files have no diff in Git; list them.
                        let names = status
                            .changes
                            .iter()
                            .filter(|c| c.side == Side::New && c.path.starts_with(path))
                            .map(|c| c.label())
                            .collect::<Vec<_>>();
                        return Ok(Self::read(
                            title,
                            names.join("\n"),
                            Diff::parse(String::new()),
                        ));
                    }
                    _ => repo.diff(&[], &[path])?,
                };
                Ok(Self::read(title, String::new(), parsed(raw)))
            }
            Item::Submodule { path, oid, state } => {
                let info = match state {
                    '-' => "not checked out · u checks it out".to_owned(),
                    '+' => format!("at {}, not the recorded commit · u updates it", short(oid)),
                    'U' => "conflicted".to_owned(),
                    _ => format!("at {} · enter opens it", short(oid)),
                };
                let raw = repo.diff(&["--submodule=log"], &[path])?;
                Ok(Self::read(title, info, parsed(raw)))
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

/// How many commits the sidebar reads ahead of opening History.
const GLANCE: usize = 24;

/// The sections that aren't open, so the sidebar can count them: every
/// local branch, worktree and stash, and the first commits. Changes come
/// from the status the workspace already has.
pub fn glance(repo: &Checkout, basis: &Basis) -> Result<Vec<(Tab, Vec<Item>)>> {
    let mut local = branches(repo)?;
    local.retain(|item| matches!(item, Item::Branch { remote: false, .. }));
    // The branch you are on reads first.
    local.sort_by_key(
        |item| !matches!(item, Item::Branch { name, .. } if basis.branch.as_ref() == Some(name)),
    );
    let stashes = stashes(repo)?;
    let trees = worktrees(repo)?;
    Ok(vec![
        (Tab::History, history(repo, basis, GLANCE, None, None)?),
        (Tab::Branches, local),
        (Tab::Trees, trees),
        (Tab::Stashes, stashes),
    ])
}

#[derive(Clone)]
pub struct Request {
    pub tab: Tab,
    pub item: Option<Item>,
    pub index: usize,
    pub round: Option<Arc<Round>>,
    pub side: Conflict,
    pub limit: usize,
    /// History of one file instead of the branch.
    pub path: Option<PathBuf>,
    /// Show changes as a folder tree.
    pub tree: bool,
    /// A commit to select once the list arrives.
    pub want: Option<String>,
    /// History of this branch instead of HEAD.
    pub rev: Option<String>,
    /// A commit to compare the selected commit, branch or tag against.
    pub compare: Option<String>,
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
            Tab::Changes if self.tree => tree(&status.changes),
            Tab::Changes => status.changes.iter().cloned().map(Item::File).collect(),
            Tab::Since => changed?
                .ok_or_else(|| Failed::Message("Save a checkpoint or send a review first.".into()))?
                .into_iter()
                .map(Item::Revision)
                .collect(),
            Tab::History => history(
                repo,
                &status.basis,
                self.limit,
                self.path.as_deref(),
                self.rev.as_deref(),
            )?,
            Tab::Reflog => reflog(repo, &status.basis, self.limit)?,
            Tab::Branches => {
                let mut items = branches(repo)?;
                items.extend(tags(repo)?);
                items.extend(remotes(repo)?);
                items
            }
            Tab::Trees => {
                let mut items = worktrees(repo)?;
                items.extend(submodules(repo)?);
                items
            }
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
        let wanted = self
            .want
            .as_deref()
            .and_then(|want| items.iter().position(|item| item.oid() == Some(want)));
        let index = wanted
            .or_else(|| {
                self.item
                    .as_ref()
                    .and_then(|item| items.iter().position(|other| other == item))
            })
            .unwrap_or_else(|| self.index.min(items.len().saturating_sub(1)));
        let detail = match items.get(index) {
            Some(item) => Detail::load(
                repo,
                &status,
                item,
                round,
                self.side,
                self.compare.as_deref(),
            )
            .map(Some),
            None if self.tab == Tab::Changes && status.basis.head.is_some() => {
                let summaries = history(repo, &status.basis, 8, None, None)?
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
            path: None,
            tree: false,
            want: None,
            rev: None,
            compare: None,
        }
        .load(&f.repo)
        .unwrap()
    }

    #[test]
    fn blame_names_the_author_on_every_line_of_a_commit() {
        let a = "a".repeat(40);
        let text =
            format!("{a} 1 1 2\nauthor Ada\nsummary one\nfilename f\n\tfirst\n{a} 2 2\n\tsecond\n");
        let lines = parse_blame(&text);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.who == "Ada" && l.oid == a));
        assert_eq!(lines[1].text, "second");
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
    fn a_glance_lists_the_current_branch_first_and_leaves_out_remotes() {
        let f = Fixture::new();
        f.base("one\n");
        f.git(&["branch", "aaa"]);
        f.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        f.file("file", "two\n");
        f.git(&["stash", "push", "-m", "WIP"]);
        let status = f.repo.status().unwrap();
        let glance = glance(&f.repo, &status.basis).unwrap();
        let of = |tab| &glance.iter().find(|(t, _)| *t == tab).unwrap().1;
        let branches = of(Tab::Branches);
        assert_eq!(branches.len(), 2);
        assert!(
            matches!(&branches[0], Item::Branch { name, .. } if status.basis.branch.as_ref() == Some(name))
        );
        assert_eq!(of(Tab::History).len(), 1);
        assert_eq!(of(Tab::Stashes).len(), 1);
        assert_eq!(of(Tab::Trees).len(), 1);
    }

    #[test]
    fn a_glance_counts_every_branch_and_stash_but_reads_only_the_first_commits() {
        let f = Fixture::new();
        f.base("0\n");
        for n in 1..=30 {
            f.file("file", &format!("{n}\n"));
            f.git(&["commit", "-qam", &n.to_string()]);
            f.git(&["branch", &format!("b{n}")]);
        }
        for n in 0..26 {
            f.file("file", &format!("stash {n}\n"));
            f.git(&["stash", "push", "-q"]);
        }
        let status = f.repo.status().unwrap();
        let glance = glance(&f.repo, &status.basis).unwrap();
        let of = |tab| glance.iter().find(|(t, _)| *t == tab).unwrap().1.len();
        assert_eq!(of(Tab::Branches), 31);
        assert_eq!(of(Tab::Stashes), 26);
        assert_eq!(of(Tab::History), GLANCE);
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
