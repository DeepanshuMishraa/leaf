//! One terminal for Git and review. The input loop owns selection and
//! drafts. Background results must still match the requested generation.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use base64::Engine;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::{
    execute,
    terminal::{EnterAlternateScreen, enable_raw_mode},
};
use ratatui::layout::Rect;

use crate::diff::Diff;
use crate::diffview::PatchView;
use crate::git::{
    Change, Checkout, Failed, Fingerprint, Result, Side, Status, fail, label, path_label,
};
use crate::gitagent::{self, Handoff};
use crate::gitcommit::{Committed, Kind, Preview};
use crate::gitkeys::GitAction as A;
use crate::gitlist::{self, Blamed, Conflict, Detail, Item, Page, Request, Source, Tab};
use crate::gitops::{self, Keep, Plan};
use crate::gitpatch::{Live, Unit};
use crate::gitreview::Round;
use crate::keymap::{Action, Keymap};
use crate::kitty::{self, Kitty};
use crate::review::{CodeNote, CodeTarget};
use crate::textbox::{Edit, TextBox};
use crate::windowtitle::window_title;
use crate::{agent, config, diffedit, gitgraph, popover};

#[path = "gitdraw.rs"]
mod draw;

const REFRESH: Duration = Duration::from_millis(1600);
const HISTORY_BATCH: usize = 250;

enum Load {
    Page,
    Selection,
}
enum Update {
    Page(Box<Page>),
    Detail(Result<Box<Detail>>),
    /// An automatic refresh found the same status and the same patch.
    Unchanged,
}

type Receiver<T> = mpsc::Receiver<Result<T>>;
/// The first items of each section, for the sidebar's counts.
type Glance = Vec<(Tab, Vec<Item>)>;

/// Copies text to the clipboard through the terminal (OSC 52).
fn clipboard(text: &str) -> Result<()> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    write!(io::stdout(), "\x1b]52;c;{encoded}\x07")
        .and_then(|_| io::stdout().flush())
        .map_err(|e| Failed::Message(format!("Couldn't copy to the terminal clipboard ({e}).")))
}

fn delivery_error(target: &agent::Agent, error: agent::AgentFailed) -> Failed {
    match error {
        agent::AgentFailed::Unavailable(reason) => Failed::Message(reason),
        _ => Failed::Message(format!(
            "Couldn't confirm delivery to {}. Your review drafts are saved in this session. Check the pane or copy the review.",
            target.describe()
        )),
    }
}

/// Whether a review target's path is this change's file. A removed line
/// in a rename names the old path.
fn names(change: &Change, path: &str) -> bool {
    let is = |p: &std::path::Path| p.to_str() == Some(path);
    is(&change.path) || change.from.as_deref().is_some_and(is)
}

fn worker<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Receiver<T> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    rx
}

fn poll<T>(rx: &Receiver<T>) -> Option<Result<T>> {
    match rx.try_recv() {
        Ok(value) => Some(value),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(mpsc::TryRecvError::Disconnected) => Some(fail(
            "The Git worker stopped. Refresh and inspect the worktree before retrying.",
        )),
    }
}

#[derive(Clone)]
struct Draft {
    note: CodeNote,
    live: Live,
}

#[derive(Default)]
struct Session {
    round: Option<Arc<Round>>,
    notes: Vec<Draft>,
    viewed: HashSet<(Change, Fingerprint)>,
    commit: String,
    amend: Option<(Option<String>, String)>,
    destination: Option<String>,
    /// The last commit message an agent suggested, so an emptied draft
    /// isn't filled again with the same text.
    suggestion: Option<String>,
}

impl Session {
    fn save(&mut self, composer: &Composer) {
        match composer.preview.kind {
            Kind::Commit => self.commit = composer.input.text(),
            Kind::Amend => {
                self.amend = Some((
                    composer.preview.status.basis.head.clone(),
                    composer.input.text(),
                ))
            }
        }
    }
}

#[derive(Default)]
struct Body {
    title: String,
    info: String,
    source: Option<Source>,
    stats: Option<(u32, u32)>,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    List,
    Patch,
}

enum Task {
    Staged(Option<String>),
    Recipient(Box<Message>, agent::Agent),
    Reviewed(Arc<Round>, Option<String>),
    Sent(String),
    Resolved,
    /// A Git operation finished. The text says what it did.
    Done(String),
    Committed(Committed, Kind),
    /// Git wanted a password or passphrase. Run it again in the terminal.
    Terminal(Box<Plan>),
    /// `git branch -d` refused an unmerged branch. Offer the force delete.
    Unmerged(Box<Plan>, String),
    Blame(Box<Blame>),
    /// What a custom command printed.
    Output(String, String),
}

struct Message {
    text: String,
    round: Option<Arc<Round>>,
    source: Option<Live>,
}

enum Input {
    Git(A),
    Comment(Live, CodeTarget),
    Ask(Live, CodeTarget),
    To(Message),
}

enum Confirm {
    Git(Plan),
    /// Force delete a branch Git refused to delete. Only the force delete
    /// key confirms it.
    Force(Plan),
    Discard(Live, Unit),
    /// Discard a folder's working edits, or delete its untracked files.
    Folder(Side, PathBuf),
    Resolve(Live),
    Group,
    Send(Box<Message>, agent::Agent),
    Clear,
    Quit,
}

struct Composer {
    preview: Preview,
    input: TextBox,
    editing: bool,
    offset: usize,
}

#[derive(Default)]
struct Search {
    query: TextBox,
    selected: usize,
}

enum Dialog {
    Menu(Search),
    Find(Search),
    Prompt(Input, TextBox),
    Confirm(Confirm, String, usize),
    Commit(Box<Composer>),
    Report(String, String, usize),
    Actual(String),
    Blame(Box<Blame>),
}

struct Blame {
    path: PathBuf,
    lines: Vec<Blamed>,
    selected: usize,
}

enum Foreground {
    Run(Command),
    Operation(Plan),
    Commit(Box<Composer>),
}

#[derive(Default)]
struct Hit {
    scroll_end: usize,
    items: Vec<(u16, usize)>,
    tabs: Vec<(Rect, Tab)>,
    /// Toolbar buttons and the commit button, with the action each runs.
    buttons: Vec<(Rect, A)>,
    list: Rect,
    patch: Rect,
}

struct Jump {
    change: Change,
    location: Option<(u32, String)>,
}

struct Workspace {
    repo: Checkout,
    keys: Keymap<A>,
    pane: PatchView,
    auto_refresh: bool,
    status: Option<Arc<Status>>,
    tab: Tab,
    focus: Focus,
    conflict: Conflict,
    items: Vec<Item>,
    index: usize,
    offset: usize,
    limit: usize,
    body: Body,
    displayed: Option<Item>,
    jump: Option<Jump>,
    revisions: std::result::Result<usize, String>,
    handoff: Result<Option<Handoff>>,
    session: Session,
    parked: HashMap<PathBuf, Session>,
    dialog: Option<Dialog>,
    hit: Hit,
    notice: Option<(String, Instant)>,
    generation: u64,
    reading: Option<(u64, Receiver<Update>)>,
    requested: Option<Load>,
    last_read: Instant,
    task: Option<(String, Receiver<Task>)>,
    started: Instant,
    foreground: Option<Foreground>,
    quit: bool,
    /// Lanes for the History list, laid out when its page arrives.
    graph: Option<gitgraph::Graph>,
    graph_version: u64,
    /// `None` when the terminal can't show Kitty graphics, or runs in tmux.
    kitty: Option<Kitty>,
    /// Pixels in one cell, for drawing the graph at the screen's resolution.
    cell: (u16, u16),
    /// The graph image on the terminal, and the rows and size it was drawn for.
    graph_image: Option<(GraphKey, kitty::Image)>,
    /// Images to show after this frame's cells are drawn.
    placements: Vec<(kitty::Image, Rect)>,
    /// History of one file instead of the branch.
    path: Option<PathBuf>,
    /// Changes as a folder tree.
    tree: bool,
    /// Whether wide windows show the sidebar of sections.
    sidebar: bool,
    /// A commit to select when the next page arrives.
    want: Option<String>,
    /// The other end of a range of commits selected with `v`.
    anchor: Option<usize>,
    /// Commits copied with `C`, oldest first, with their subjects.
    copied: Vec<(String, String)>,
    /// A commit, branch or tag marked with `=`: its name and commit.
    compare: Option<(String, String)>,
    /// History of a branch other than HEAD.
    rev: Option<String>,
    commands: Vec<config::GitCommand>,
    /// What the panels that aren't open show.
    glance: Vec<(Tab, Vec<Item>)>,
    glancing: Option<(PathBuf, Receiver<Glance>)>,
}

/// A row in the action list: a built-in action or a `[[git.commands]]` one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Action(A),
    Custom(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GraphKey {
    first: usize,
    count: usize,
    cols: u16,
    generation: u64,
}

impl Workspace {
    fn new(repo: Checkout, options: config::Config) -> Self {
        Self {
            repo,
            keys: options.keys.git,
            pane: PatchView::new(options.diff),
            auto_refresh: options.diff.auto_refresh,
            status: None,
            tab: Tab::Changes,
            focus: Focus::List,
            conflict: Conflict::Result,
            items: Vec::new(),
            index: 0,
            offset: 0,
            limit: HISTORY_BATCH,
            body: Body::default(),
            displayed: None,
            jump: None,
            revisions: Ok(0),
            handoff: Ok(None),
            session: Session::default(),
            parked: HashMap::new(),
            dialog: None,
            hit: Hit::default(),
            notice: None,
            generation: 0,
            reading: None,
            requested: Some(Load::Page),
            last_read: Instant::now(),
            task: None,
            started: Instant::now(),
            foreground: None,
            quit: false,
            graph: None,
            graph_version: 0,
            kitty: None,
            cell: (8, 16),
            graph_image: None,
            placements: Vec::new(),
            path: None,
            tree: false,
            sidebar: true,
            want: None,
            anchor: None,
            copied: Vec::new(),
            compare: None,
            rev: None,
            commands: options.git.commands.clone(),
            glance: Vec::new(),
            glancing: None,
        }
    }

    fn status(&self) -> Result<&Status> {
        self.status.as_deref().ok_or_else(|| {
            Failed::Message("Waiting for Git status. Refresh if the worktree has moved.".into())
        })
    }

    fn current(&self) -> Option<&Item> {
        self.items.get(self.index)
    }

    fn live(&self) -> Result<&Live> {
        if let Some(Source::Live(live)) = &self.body.source
            && matches!(self.current(),Some(Item::File(c)) if *c==live.change)
        {
            Ok(live)
        } else {
            fail(
                "Select a live file in Changes first. Historical and comparison patches are read-only.",
            )
        }
    }

    fn request(&self) -> Request {
        Request {
            tab: self.tab,
            item: self.current().cloned().or_else(|| {
                self.jump
                    .as_ref()
                    .map(|jump| Item::File(jump.change.clone()))
            }),
            index: self.index,
            round: self.session.round.clone(),
            side: self.conflict,
            limit: self.limit,
            path: self.path.clone().filter(|_| self.tab == Tab::History),
            tree: self.tree,
            want: self.want.clone(),
            rev: self.rev.clone().filter(|_| self.tab == Tab::History),
            compare: self.compare.as_ref().map(|(_, oid)| oid.clone()),
        }
    }

    fn refresh(&mut self, clear: bool) {
        self.generation = self.generation.wrapping_add(1);
        self.requested = Some(Load::Page);
        if clear {
            self.body = Body::default();
            self.displayed = None;
        }
    }

    fn show(&mut self, page: Page) {
        let moved = self.status.as_deref() != Some(&page.status);
        if (moved || self.glance.is_empty()) && self.glancing.is_none() {
            let repo = self.repo.clone();
            let basis = page.status.basis.clone();
            self.glancing = Some((
                self.repo.root.clone(),
                worker(move || gitlist::glance(&repo, &basis)),
            ));
        }
        self.status = Some(Arc::new(page.status));
        self.revisions = page.revisions.map_err(|e| e.to_string());
        self.items = page.items;
        self.index = page.index;
        self.want = None;
        // A file's history skips commits, so its lanes would mislead.
        let graph = (self.tab == Tab::History && self.path.is_none()).then(|| {
            gitgraph::Graph::layout(self.items.iter().filter_map(|item| match item {
                Item::Commit { oid, parents, .. } => Some((oid.as_str(), parents.as_slice())),
                _ => None,
            }))
        });
        if graph != self.graph {
            self.graph = graph;
            self.graph_version += 1;
        }
        self.handoff = page.handoff;
        if let Ok(Some(handoff)) = &self.handoff
            && let Some(message) = &handoff.message
            && self.session.suggestion.as_ref() != Some(message)
        {
            self.session.suggestion = Some(message.clone());
            if self.session.commit.trim().is_empty() {
                self.session.commit = message.clone();
            }
        }
        self.show_detail(page.detail);
    }

    fn show_detail(&mut self, detail: Result<Option<Detail>>) {
        let jump = self.jump.take();
        let retain = self.displayed.is_some() && self.displayed.as_ref() == self.current();
        self.displayed = self.current().cloned();
        self.body = Body::default();
        match detail {
            Ok(Some(detail)) => {
                if let Source::Live(live) = &detail.source {
                    self.session
                        .viewed
                        .retain(|(change, id)| change != &live.change || *id == live.id);
                }
                self.body.title = detail.title;
                self.body.info = detail.info;
                if !detail.diff.files().is_empty() {
                    self.body.stats = Some(stats(&detail.diff));
                }
                self.body.source = Some(detail.source);
                self.pane.show(detail.diff, &self.repo.root, retain);
                if let Some(jump) = jump {
                    if !matches!(self.current(),Some(Item::File(change)) if *change==jump.change) {
                        self.focus = Focus::List;
                        self.report("Change moved","The live file changed during navigation. Select it again before staging.");
                    } else if !jump
                        .location
                        .is_some_and(|(number, text)| self.pane.jump(number, &text))
                    {
                        self.focus = Focus::List;
                        self.report("Review the live file","The compared line has no exact match. Select the live hunk you want to stage.");
                    }
                }
            }
            Ok(None) => {
                self.body.title = self.tab.empty().into();
                self.focus = Focus::List;
            }
            Err(error) => {
                self.body.error = Some(error.to_string());
                self.body.title = self.current().map(Item::name).unwrap_or_default();
            }
        }
    }

    fn update(&mut self) -> bool {
        let mut redraw = false;
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, start)| start.elapsed() > Duration::from_secs(4))
        {
            self.notice = None;
            redraw = true;
        }
        if self.task.is_some() {
            // The spinner moves while the task runs.
            redraw = true;
        }
        if let Some((_, rx)) = &self.task
            && let Some(done) = poll(rx)
        {
            self.task = None;
            self.refresh(false);
            match done {
                Err(error) => self.error(error),
                Ok(Task::Staged(message)) => {
                    if let Some(message) = message
                        && self.session.commit.trim().is_empty()
                    {
                        self.session.commit = message;
                    }
                    if self.tab == Tab::Groups {
                        self.switch(Tab::Changes);
                    }
                }
                Ok(Task::Reviewed(round, to)) => {
                    self.session.round = Some(round);
                    if let Some(who) = to {
                        self.session.notes.clear();
                        self.toast(format!("sent review to {who} · checkpoint saved"));
                    } else {
                        self.toast("checkpoint saved for this session");
                    }
                }
                Ok(Task::Sent(who)) => self.toast(format!("sent to {who}")),
                Ok(Task::Recipient(message, recipient)) => {
                    let text = format!("Send to {}?\n\n{}", recipient.describe(), message.text);
                    self.confirm(Confirm::Send(message, recipient), text);
                }
                Ok(Task::Resolved) => {
                    self.toast("result staged · check the remaining conflicts before continuing")
                }
                Ok(Task::Done(text)) => self.toast(text),
                Ok(Task::Terminal(plan)) => self.foreground = Some(Foreground::Operation(*plan)),
                Ok(Task::Unmerged(plan, text)) => self.confirm(Confirm::Force(*plan), text),
                Ok(Task::Blame(blame)) => self.dialog = Some(Dialog::Blame(blame)),
                Ok(Task::Output(title, text)) => {
                    if text.trim().is_empty() {
                        self.toast(format!("{} · done", label(&title)));
                    } else {
                        self.report(&title, &text);
                    }
                }
                Ok(Task::Committed(done, kind)) => {
                    match kind {
                        Kind::Commit => self.session.commit.clear(),
                        Kind::Amend => self.session.amend = None,
                    }
                    match done {
                        Committed::Verified(text) => self.toast(text),
                        Committed::Different { message, patch } => {
                            self.pane.show(Diff::parse(patch), &self.repo.root, false);
                            self.dialog = Some(Dialog::Actual(message));
                        }
                    }
                }
            }
            redraw = true;
        }
        if let Some((root, rx)) = &self.glancing
            && let Some(done) = poll(rx)
        {
            if *root == self.repo.root {
                // A panel that can't be read stays as it was.
                if let Ok(glance) = done {
                    self.glance = glance;
                }
                redraw = true;
            }
            self.glancing = None;
        }
        if self.task.is_some() || self.dialog.is_some() || self.foreground.is_some() {
            return redraw;
        }
        // An automatic read already in flight must not replace a visual
        // selection with a fresh hunk just before the user presses stage.
        if self.body.stats.is_some() && self.pane.selecting() && self.requested.is_none() {
            return redraw;
        }
        if let Some((generation, rx)) = &self.reading
            && let Some(done) = poll(rx)
        {
            if *generation == self.generation {
                match done {
                    Ok(Update::Page(page)) => self.show(*page),
                    Ok(Update::Detail(detail)) => self.show_detail(detail.map(|d| Some(*d))),
                    Ok(Update::Unchanged) => {}
                    Err(error) => {
                        self.body = Body {
                            error: Some(error.to_string()),
                            ..Body::default()
                        };
                        self.status = None;
                        self.displayed = None;
                    }
                }
                redraw = true;
            }
            self.reading = None;
            self.last_read = Instant::now();
        }
        let automatic = self.requested.is_none();
        if self.reading.is_none()
            && (!automatic
                || (self.auto_refresh
                    && self.last_read.elapsed() >= REFRESH
                    && !self.pane.selecting()))
        {
            let repo = self.repo.clone();
            let request = self.request();
            let job = if let Some(Load::Selection) = self.requested.take()
                && let (Some(status), Some(item)) = (self.status.clone(), request.item.clone())
            {
                worker(move || {
                    Ok(Update::Detail(
                        Detail::load(
                            &repo,
                            &status,
                            &item,
                            request.round.as_deref(),
                            request.side,
                            request.compare.as_deref(),
                        )
                        .map(Box::new),
                    ))
                })
            } else if automatic
                && let Some(known) = self.status.clone()
                && !matches!(self.tab, Tab::Groups | Tab::Since)
            {
                // Most refreshes find nothing new. Ask Git for the status and
                // the shown patch only, and load the page when either moved.
                let live = match &self.body.source {
                    Some(Source::Live(live)) => Some(live.clone()),
                    _ => None,
                };
                worker(move || {
                    let status = repo.status()?;
                    let same_patch = || {
                        live.as_ref().is_none_or(|live| {
                            Live::load(&repo, &status.basis, &live.change)
                                .is_ok_and(|(fresh, _)| fresh.id == live.id)
                        })
                    };
                    if status == *known && same_patch() {
                        Ok(Update::Unchanged)
                    } else {
                        request.load(&repo).map(Box::new).map(Update::Page)
                    }
                })
            } else {
                worker(move || request.load(&repo).map(Box::new).map(Update::Page))
            };
            self.reading = Some((self.generation, job));
        }
        redraw
    }

    fn begin(
        &mut self,
        name: impl Into<String>,
        work: impl FnOnce(Checkout) -> Result<Task> + Send + 'static,
    ) {
        let repo = self.repo.clone();
        self.started = Instant::now();
        self.task = Some((name.into(), worker(move || work(repo))));
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }
    fn error(&mut self, error: Failed) {
        let title = match error {
            Failed::Refused { .. } => "Git failed",
            _ => "Check the worktree",
        };
        self.report(title, &error.to_string());
    }
    fn report(&mut self, title: &str, text: &str) {
        self.dialog = Some(Dialog::Report(title.to_owned(), text.to_owned(), 0));
    }
    fn confirm(&mut self, action: Confirm, text: String) {
        self.dialog = Some(Dialog::Confirm(action, text, 0));
    }

    fn switch(&mut self, tab: Tab) {
        if tab != Tab::History {
            self.path = None;
            self.rev = None;
        }
        self.anchor = None;
        self.tab = tab;
        self.index = 0;
        self.offset = 0;
        self.items.clear();
        self.focus = Focus::List;
        self.conflict = Conflict::Result;
        self.jump = None;
        self.refresh(true);
    }

    fn select(&mut self, index: usize) {
        let next = index.min(self.items.len().saturating_sub(1));
        if next != self.index {
            self.index = next;
            self.conflict = Conflict::Result;
            self.jump = None;
            let need_page = matches!(self.requested, Some(Load::Page));
            self.refresh(false);
            if !need_page {
                self.requested = Some(Load::Selection);
            }
        } else if self.tab == Tab::History
            && index >= self.items.len()
            && self.items.len() == self.limit
        {
            self.limit += HISTORY_BATCH;
            self.refresh(false);
        }
    }

    fn inspect(&mut self) -> Result<()> {
        match self.current().cloned() {
            Some(item @ (Item::Tree(_) | Item::Submodule { .. })) => {
                let other = match item {
                    Item::Tree(tree) => tree.open(&self.repo)?,
                    Item::Submodule {
                        path, state: '-', ..
                    } => {
                        return fail(format!(
                            "{} isn't checked out yet. Press u to check it out.",
                            path_label(&path)
                        ));
                    }
                    Item::Submodule { path, .. } => Checkout::open(&self.repo.root.join(path))?,
                    _ => unreachable!(),
                };
                if other.root != self.repo.root {
                    let session = self.parked.remove(&other.root).unwrap_or_default();
                    self.parked.insert(
                        self.repo.root.clone(),
                        std::mem::replace(&mut self.session, session),
                    );
                    self.repo = other;
                    self.status = None;
                    self.handoff = Ok(None);
                    self.revisions = Ok(0);
                }
                self.switch(Tab::Changes);
            }
            Some(Item::Revision(path))
            | Some(Item::Left(gitagent::Leftover {
                change: Change { path, .. },
                ..
            })) => {
                let index = self
                    .status()?
                    .changes
                    .iter()
                    .position(|c| c.path == path)
                    .ok_or_else(|| {
                        Failed::Message(
                            "The edit was reverted. There is no live change to stage.".into(),
                        )
                    })?;
                if self.displayed.as_ref() != self.current() || self.body.error.is_some() {
                    return fail(
                        "Wait for the comparison to load, or refresh and select the live file.",
                    );
                }
                let jump = Jump {
                    change: self.status()?.changes[index].clone(),
                    location: self.pane.location(),
                };
                self.switch(Tab::Changes);
                self.index = index;
                self.jump = Some(jump);
                self.focus = Focus::Patch;
            }
            Some(_) => self.focus = Focus::Patch,
            None if self.tab == Tab::Changes => self.switch(Tab::History),
            None => {}
        }
        Ok(())
    }

    /// The part of the live file an action covers: the whole file from the
    /// list, otherwise the selected lines or the hunk under the cursor.
    fn unit(&self) -> Result<Unit> {
        if self.focus == Focus::List {
            Ok(Unit::File)
        } else if self.pane.selecting() {
            Ok(Unit::Lines(self.pane.selected_rows()))
        } else if let Some((index, _)) = self.pane.hunk() {
            Ok(Unit::Hunk(index))
        } else {
            fail(
                "Move onto a hunk or select changed lines. Switch to the list for a whole-file action.",
            )
        }
    }

    fn discard(&mut self) -> Result<()> {
        if let Some(Item::Dir { side, path }) = self.current().cloned() {
            let text = match side {
                Side::Index => return fail("These changes are staged. Unstage the folder first."),
                Side::New => format!("Delete the untracked files in {}/?", path_label(&path)),
                _ => format!("Discard every working edit in {}/?", path_label(&path)),
            };
            self.confirm(
                Confirm::Folder(side, path),
                format!("{text}\n\nGit can't bring them back. Staged changes stay."),
            );
            return Ok(());
        }
        let live = self.live()?.clone();
        let unit = self.unit()?;
        let what = match (&unit, live.change.side) {
            (Unit::File, Side::New) => {
                format!("Delete the untracked file {}?", live.change.label())
            }
            (Unit::File, _) => format!("Discard every working edit to {}?", live.change.label()),
            (Unit::Lines(_), _) => {
                format!("Discard the selected lines in {}?", live.change.label())
            }
            _ => format!("Discard this hunk in {}?", live.change.label()),
        };
        self.confirm(
            Confirm::Discard(live, unit),
            format!("{what}\n\nGit can't bring them back. Staged changes stay."),
        );
        Ok(())
    }

    fn stage_all(&mut self) -> Result<()> {
        let status = self.status()?;
        if status.conflicts() {
            return fail("Resolve the conflicts first, one file at a time.");
        }
        if status.changes.is_empty() {
            return fail("The working tree is clean. There is nothing to stage.");
        }
        let unstage = status.changes.iter().all(|c| c.side == Side::Index);
        let basis = status.basis.clone();
        self.begin(if unstage { "unstaging" } else { "staging" }, move |repo| {
            let _lock = repo.write_lock()?;
            repo.check(&basis)?;
            if unstage {
                repo.write(&["reset", "-q"], &[])?;
            } else {
                repo.write(&["add", "--all"], &[])?;
            }
            Ok(Task::Staged(None))
        });
        Ok(())
    }

    fn stage(&mut self) -> Result<()> {
        if let Some(Source::Group(group)) = &self.body.source
            && self.displayed.as_ref() == self.current()
        {
            let count = self.status()?.staged().count();
            let mut text = format!(
                "Stage {} for “{}”?",
                group.group.size(),
                label(&group.group.message)
            );
            if count > 0 {
                text.push_str(&format!("\n\nAlready staged  ·  {count}\nThese changes stay in the next commit. Review the full index before committing."));
            }
            self.confirm(Confirm::Group, text);
            return Ok(());
        }
        if let Some(Item::Dir { side, path }) = self.current().cloned() {
            if side == Side::Conflict {
                return fail("Resolve each conflicted file on its own.");
            }
            let unstage = side == Side::Index;
            self.begin(if unstage { "unstaging" } else { "staging" }, move |repo| {
                let _lock = repo.write_lock()?;
                if unstage {
                    repo.write(&["reset", "-q"], &[&path])?;
                } else {
                    repo.write(&["add", "--all"], &[&path])?;
                }
                Ok(Task::Staged(None))
            });
            return Ok(());
        }
        let live = self.live()?.clone();
        let unit = self.unit()?;
        self.begin("staging", move |repo| {
            let _lock = repo.write_lock()?;
            live.stage(&repo, unit)?;
            Ok(Task::Staged(None))
        });
        Ok(())
    }

    fn preview(&mut self, kind: Kind) -> Result<()> {
        let (preview, diff) = Preview::load(&self.repo, &self.status()?.basis, kind)?;
        let initial = match kind {
            Kind::Commit => &self.session.commit,
            Kind::Amend => self
                .session
                .amend
                .as_ref()
                .filter(|(head, _)| *head == preview.status.basis.head)
                .map(|(_, text)| text)
                .unwrap_or(&preview.initial),
        };
        let input = TextBox::with(initial);
        self.pane.show(diff, &self.repo.root, false);
        self.dialog = Some(Dialog::Commit(Box::new(Composer {
            preview,
            input,
            editing: true,
            offset: 0,
        })));
        Ok(())
    }

    fn draft(&mut self, ask: bool) -> Result<()> {
        let live = self.live()?.clone();
        let path = live.change.path.to_str().ok_or_else(|| {
            Failed::Message("This file's name isn't UTF-8. Review it directly in Git.".into())
        })?;
        let target = if self.focus == Focus::List {
            CodeTarget::File { path: path.into() }
        } else {
            self.pane.target().ok_or_else(|| {
                Failed::Message(
                    "Select some lines first, or comment from the list for a file note.".into(),
                )
            })?
        };
        if !names(&live.change, target.path()) {
            return fail("The review location is ambiguous. Select the file in the list.");
        }
        let previous = self
            .session
            .notes
            .iter()
            .find(|draft| draft.note.target == target && draft.live.change == live.change);
        let text = if ask {
            String::new()
        } else {
            previous
                .map(|draft| draft.note.body.clone())
                .unwrap_or_default()
        };
        let purpose = if ask {
            Input::Ask(live, target)
        } else {
            Input::Comment(live, target)
        };
        self.dialog = Some(Dialog::Prompt(purpose, TextBox::with(&text)));
        Ok(())
    }

    fn recipient(&mut self, message: Message) {
        let target = self
            .session
            .destination
            .as_deref()
            .or_else(|| {
                self.handoff
                    .as_ref()
                    .ok()
                    .and_then(|h| h.as_ref())?
                    .pane
                    .as_deref()
            })
            .unwrap_or_default();
        self.dialog = Some(Dialog::Prompt(Input::To(message), TextBox::with(target)));
    }

    fn review(&self) -> Result<Round> {
        if self.session.notes.is_empty() {
            return fail("There are no draft notes. Comment on a file or some lines first.");
        }
        let notes = self.session.notes.iter().map(|d| d.note.clone()).collect();
        let round = Round::capture(&self.repo, self.status()?, notes)?;
        for draft in &self.session.notes {
            draft.live.verify(&self.repo)?;
        }
        Ok(round)
    }

    fn submit(&mut self, purpose: Input, text: String) -> Result<()> {
        let value = text.trim();
        match purpose {
            Input::Git(action) => self.plan(action, value)?,
            Input::Comment(live, target) => {
                live.verify(&self.repo)?;
                self.session
                    .notes
                    .retain(|d| d.note.target != target || d.live.change != live.change);
                if !value.is_empty() {
                    let note = CodeNote {
                        target,
                        body: value.to_owned(),
                    };
                    self.session.notes.push(Draft { note, live });
                    self.toast("Comment saved locally");
                } else {
                    self.toast("Comment removed");
                }
            }
            Input::Ask(live, target) => {
                if value.is_empty() {
                    return fail("Enter a question to send to the agent.");
                }
                live.verify(&self.repo)?;
                let context = match &target {
                    CodeTarget::File { path } => label(path),
                    CodeTarget::Lines { anchor, hunk } => format!("{}\n{hunk}", anchor.label()),
                };
                let text = format!(
                    "Worktree  {}\n{}  ·  {context}\n\n{value}\n\nAnswer only. Leave the files, staging area and history unchanged.",
                    path_label(&self.repo.root),
                    live.change.side.title()
                );
                self.recipient(Message {
                    text,
                    round: None,
                    source: Some(live),
                });
            }
            Input::To(message) => {
                if !value.is_empty() && !gitagent::valid_pane(value) {
                    return fail(
                        "Enter a valid agent pane ID, or leave it empty for Leaf's default agent.",
                    );
                }
                let target = (!value.is_empty()).then(|| value.to_owned());
                self.begin("finding the agent", move |_| {
                    let agent =
                        agent::Agent::review_target(target.as_deref()).map_err(Failed::Message)?;
                    Ok(Task::Recipient(Box::new(message), agent))
                });
            }
        }
        Ok(())
    }

    fn plan(&mut self, action: A, input: &str) -> Result<()> {
        let plan = Plan::prepare(&self.repo, self.status()?, action, self.current(), input)?;
        if plan.needs_confirmation() {
            let description = plan.description();
            self.confirm(Confirm::Git(plan), description);
        } else {
            self.run(plan);
        }
        Ok(())
    }

    /// Runs an operation in the background, or hands the terminal to Git
    /// when it may open an editor.
    fn run(&mut self, plan: Plan) {
        if plan.needs_terminal() {
            self.foreground = Some(Foreground::Operation(plan));
            return;
        }
        let name = match plan.action() {
            A::Fetch => "fetching",
            A::Pull | A::PullRebase => "pulling",
            A::Push => "pushing",
            A::Merge => "merging",
            A::Rebase => "rebasing",
            A::Stash => "stashing",
            A::Switch | A::NewBranch => "switching",
            A::NewTree => "creating worktree",
            A::ForcePush => "pushing",
            A::Undo => "undoing",
            A::Redo => "redoing",
            _ => "working",
        };
        let retry = plan.clone();
        self.begin(name, move |repo| match plan.execute(&repo, true) {
            Err(Failed::Prompt) => Ok(Task::Terminal(Box::new(retry))),
            Err(Failed::Unmerged(name)) => {
                let text = format!(
                    "{name} has commits that are not in its upstream or in HEAD. Delete it anyway?"
                );
                Ok(Task::Unmerged(Box::new(retry.forced(&repo)?), text))
            }
            done => Ok(Task::Done(done?)),
        });
    }

    fn confirmed(&mut self, action: Confirm) -> Result<()> {
        match action {
            Confirm::Quit => self.quit = true,
            Confirm::Clear => self.session.notes.clear(),
            Confirm::Git(plan) | Confirm::Force(plan) => self.run(plan),
            Confirm::Discard(live, unit) => self.begin("discarding", move |repo| {
                let _lock = repo.write_lock()?;
                live.discard(&repo, unit)?;
                Ok(Task::Done("discarded".into()))
            }),
            Confirm::Folder(side, path) => self.begin("discarding", move |repo| {
                let _lock = repo.write_lock()?;
                if side == Side::New {
                    repo.write(&["clean", "-fdq"], &[&path])?;
                } else {
                    repo.write(&["restore", "--worktree"], &[&path])?;
                }
                Ok(Task::Done("discarded".into()))
            }),
            Confirm::Resolve(live) => self.begin("checking the result", move |repo| {
                gitops::resolve(&repo, &live)?;
                Ok(Task::Resolved)
            }),
            Confirm::Group => {
                let Some(Source::Group(selection)) = self.body.source.take() else {
                    return Err(Failed::Stale("The proposal"));
                };
                self.begin("staging the proposal", move |repo| {
                    let _lock = repo.write_lock()?;
                    selection.stage(&repo)?;
                    Ok(Task::Staged(Some(selection.group.message)))
                });
            }
            Confirm::Send(message, target) => {
                self.session.destination = Some(target.pane.clone());
                self.begin("sending", move |repo| {
                    if let Some(live) = message.source {
                        live.verify(&repo)?;
                    }
                    if let Some(round) = &message.round {
                        let status = repo.check(&round.basis)?;
                        if !round.changed(&repo, &status)?.is_empty() {
                            return Err(Failed::Stale("The reviewed files"));
                        }
                    }
                    let fresh =
                        agent::Agent::review_target(Some(&target.pane)).map_err(Failed::Message)?;
                    if target.command != fresh.command || target.pane != fresh.pane {
                        return fail(
                            "The agent pane changed. Check the destination and send again.",
                        );
                    }
                    agent::deliver_to_pane(&target.pane, &message.text)
                        .map_err(|error| delivery_error(&target, error))?;
                    let who = target.describe();
                    Ok(if let Some(round) = message.round {
                        Task::Reviewed(round, Some(who))
                    } else {
                        Task::Sent(who)
                    })
                });
            }
        }
        Ok(())
    }

    fn navigate(&mut self, action: A) {
        use A::*;
        let down = matches!(action, Down | HalfDown | PageDown | Last);
        let half = matches!(action, HalfDown | HalfUp);
        if self.focus == Focus::Patch {
            if self.body.stats.is_none() {
                return;
            }
            match action {
                Down | Up => self.pane.move_line(down),
                First | Last => self.pane.edge(down),
                _ => self.pane.page(down, half),
            }
        } else {
            let step = match action {
                Down | Up => 1,
                First | Last => self.items.len(),
                _ => (self.hit.list.height as usize / if half { 2 } else { 1 }).max(1),
            };
            self.select(if down {
                self.index.saturating_add(step)
            } else {
                self.index.saturating_sub(step)
            });
        }
    }

    fn action(&mut self, action: A) -> Result<()> {
        use A::*;
        self.notice = None;
        match action {
            QuitNow => self.quit = true,
            Quit => {
                if self
                    .parked
                    .values()
                    .chain([&self.session])
                    .any(|s| !s.notes.is_empty() || !s.commit.is_empty() || s.amend.is_some())
                {
                    self.confirm(Confirm::Quit,"Discard unsent comments and commit drafts from this session and quit? Git changes stay in place.".into());
                } else {
                    self.quit = true;
                }
            }
            Escape => {
                if self.focus == Focus::Patch && self.pane.selecting() {
                    self.pane.select();
                } else if self.anchor.is_some() {
                    self.anchor = None;
                } else if self.compare.is_some() {
                    self.compare = None;
                    self.refresh(false);
                } else if self.focus == Focus::Patch {
                    self.focus = Focus::List;
                } else if !self.copied.is_empty() {
                    self.copied.clear();
                    self.toast("forgot the copied commits");
                } else if (self.path.is_some() || self.rev.is_some()) && self.tab == Tab::History {
                    self.path = None;
                    self.rev = None;
                    self.switch(Tab::History);
                } else if self.tab != Tab::Changes {
                    self.switch(Tab::Changes);
                }
            }
            Help | Actions => self.dialog = Some(Dialog::Menu(Default::default())),
            Search => self.dialog = Some(Dialog::Find(Default::default())),
            Refresh => self.refresh(false),
            Changes => self.switch(Tab::Changes),
            History => self.switch(Tab::History),
            Branches => self.switch(Tab::Branches),
            Trees => self.switch(Tab::Trees),
            Stashes => self.switch(Tab::Stashes),
            Groups => self.switch(Tab::Groups),
            Reflog => self.switch(Tab::Reflog),
            Since => {
                if self.session.round.is_none() {
                    return fail("Save a checkpoint or send a review first.");
                }
                if let Err(reason) = &self.revisions {
                    return fail(reason);
                }
                self.switch(Tab::Since);
            }
            Checkpoint => {
                let status = self.status()?.clone();
                self.begin("saving checkpoint", move |repo| {
                    Ok(Task::Reviewed(
                        Arc::new(Round::capture(&repo, &status, vec![])?),
                        None,
                    ))
                });
            }
            Open => self.inspect()?,
            ToggleFocus => {
                if self.focus == Focus::Patch {
                    self.focus = Focus::List;
                } else if !self.items.is_empty() {
                    self.focus = Focus::Patch;
                }
            }
            Down | Up | First | Last | PageDown | PageUp | HalfDown | HalfUp => {
                self.navigate(action)
            }
            Next => self.select(self.index.saturating_add(1)),
            Previous => self.select(self.index.saturating_sub(1)),
            NextHunk | PreviousHunk if self.body.stats.is_some() => {
                self.focus = Focus::Patch;
                self.pane.jump_hunk(action == NextHunk);
            }
            NextHunk | PreviousHunk => {}
            PanLeft | PanRight => self.pane.pan(action == PanRight),
            Layout => self.pane.layout(),
            Wrap => self.pane.wrap(),
            Select
                if self.focus == Focus::List
                    && matches!(self.current(), Some(Item::Commit { .. }))
                    && self.tab == Tab::History =>
            {
                self.anchor = match self.anchor {
                    Some(_) => None,
                    None => Some(self.index),
                };
            }
            Select if self.body.stats.is_some() => {
                self.focus = Focus::Patch;
                self.pane.select();
            }
            Select => {}
            Stage => self.stage()?,
            StageAll => self.stage_all()?,
            Discard => self.discard()?,
            Viewed => {
                let live = self.live()?;
                let key = (live.change.clone(), live.id);
                if !self.session.viewed.remove(&key) {
                    self.session.viewed.insert(key);
                    self.select(self.index.saturating_add(1));
                }
            }
            Edit => {
                let live = self.live()?;
                live.verify(&self.repo)?;
                if live.change.path.to_str().is_none() || live.change.submodule {
                    return fail("Open this path directly in your editor.");
                }
                if self.focus == Focus::List {
                    self.pane.edge(false);
                }
                match self
                    .pane
                    .edit()
                    .and_then(|target| target.launch())
                    .map_err(|e| Failed::Message(e.to_string()))?
                {
                    diffedit::Launch::Pane => self.toast("Opened in editor"),
                    diffedit::Launch::Terminal(command) => {
                        self.foreground = Some(Foreground::Run(command))
                    }
                }
            }
            Comment | Ask => self.draft(action == Ask)?,
            Comments => {
                let mut notes = self
                    .session
                    .notes
                    .iter()
                    .map(|d| format!("{}\n{}", target_name(&d.note.target), d.note.body))
                    .collect::<Vec<_>>();
                if let Some(round) = &self.session.round {
                    notes.extend(round.notes.iter().map(|note| {
                        format!(
                            "Previous review  ·  {}\n{}",
                            target_name(&note.target),
                            note.body
                        )
                    }));
                }
                if notes.is_empty() {
                    self.toast("No review notes in this worktree");
                } else {
                    self.report("Review notes", &notes.join("\n\n"));
                }
            }
            ClearComments => self.confirm(
                Confirm::Clear,
                "Discard unsent comments for this worktree?".into(),
            ),
            Copy => {
                clipboard(&self.review()?.feedback())?;
                self.toast("Review sent to terminal clipboard");
            }
            Send => {
                let round = Arc::new(self.review()?);
                self.recipient(Message {
                    text: round.feedback(),
                    round: Some(round),
                    source: None,
                });
            }
            Suggest => {
                let text = format!(
                    "In {}, propose focused commits for the unstaged changes. Use leaf git status --json to get eligible hunk IDs and inspect git diff. Send JSON to leaf git propose on stdin, for example {{\"groups\":[{{\"message\":\"Fix retry count\",\"hunks\":[\"id\"]}}]}}. Leave unrelated hunks out. Do not edit files, stage, commit or push.",
                    path_label(&self.repo.root)
                );
                self.recipient(Message {
                    text,
                    round: None,
                    source: None,
                });
            }
            Commit => self.preview(Kind::Commit)?,
            Amend => self.preview(Kind::Amend)?,
            Fixup => {
                let Some(Item::Commit { oid, .. }) = self.current() else {
                    return fail("Select the commit to fix in History first.");
                };
                let subject = self.repo.text(&["show", "-s", "--format=%s", oid])?;
                if subject.is_empty() {
                    return fail("This commit has no subject. Enter a fixup message manually.");
                }
                self.preview(Kind::Commit)?;
                if let Some(Dialog::Commit(composer)) = self.dialog.as_mut() {
                    let draft = composer.input.text();
                    let message = if draft.is_empty() {
                        format!("fixup! {subject}")
                    } else {
                        format!("fixup! {subject}\n\n{draft}")
                    };
                    composer.input = TextBox::with(&message);
                }
            }
            NewBranch | NewTree | Stash | BranchFrom | Tag | AddRemote => {
                self.dialog = Some(Dialog::Prompt(Input::Git(action), TextBox::default()))
            }
            Reword => {
                let (oid, _) = self.selected_commit()?;
                let message = self.repo.text(&["show", "-s", "--format=%B", &oid])?;
                self.dialog = Some(Dialog::Prompt(
                    Input::Git(action),
                    TextBox::with(message.trim_end()),
                ));
            }
            RenameBranch => {
                let Some(Item::Branch {
                    name,
                    remote: false,
                    ..
                }) = self.current()
                else {
                    return fail("Select a local branch to rename.");
                };
                let input = TextBox::with(name);
                self.dialog = Some(Dialog::Prompt(Input::Git(action), input));
            }
            CopySha => {
                let oid = self
                    .current()
                    .and_then(Item::oid)
                    .ok_or_else(|| Failed::Message("Select a commit, branch or tag first.".into()))?
                    .to_owned();
                clipboard(&oid)?;
                self.toast(format!("copied {}", &oid[..oid.len().min(10)]));
            }
            Ours | Theirs | Both => self.keep(match action {
                Ours => Keep::Ours,
                Theirs => Keep::Theirs,
                _ => Keep::Both,
            })?,
            Tree => {
                self.tree = !self.tree;
                self.refresh(false);
            }
            Sidebar => self.sidebar = !self.sidebar,
            Ignore => self.ignore()?,
            FileLog => {
                let path = self.current().and_then(Item::path).ok_or_else(|| {
                    Failed::Message("Select a file in Changes to see its history.".into())
                })?;
                self.path = Some(path.to_owned());
                self.limit = HISTORY_BATCH;
                self.switch(Tab::History);
            }
            Blame => {
                let path = match self.current() {
                    Some(Item::File(change)) if change.side != Side::New => change.path.clone(),
                    _ => return fail("Select a tracked file in Changes to blame it."),
                };
                self.begin("blaming", move |repo| {
                    let lines = gitlist::blame(&repo, &path)?;
                    Ok(Task::Blame(Box::new(self::Blame {
                        path,
                        lines,
                        selected: 0,
                    })))
                });
            }
            PullRequests => {
                let mut cmd =
                    Command::new(crate::executable().map_err(|e| Failed::Message(e.to_string()))?);
                cmd.current_dir(&self.repo.root).arg("pr");
                self.foreground = Some(Foreground::Run(cmd));
            }
            ConflictSide => {
                if !matches!(self.current(),Some(Item::File(change)) if change.side==Side::Conflict)
                {
                    return fail("Select an unresolved conflict first.");
                }
                self.conflict = self.conflict.next();
                self.refresh(true);
            }
            Resolve => {
                let live = self.live()?.clone();
                if live.change.side != Side::Conflict {
                    return fail("Select the working result of a conflict first.");
                }
                let text = format!(
                    "Stage the displayed working result for {} and mark it resolved? Review the file before continuing the operation.",
                    live.change.label()
                );
                self.confirm(Confirm::Resolve(live), text);
            }
            Squash | FixupCommit | DropCommit if self.range().len() > 1 => {
                let oids = self.range().join(" ");
                self.anchor = None;
                self.plan(action, &oids)?
            }
            Pick if self.range().len() > 1 => {
                let mut oids = self.range();
                oids.reverse();
                self.anchor = None;
                self.plan(action, &oids.join(" "))?
            }
            CopyCommits => {
                let mut copied: Vec<(String, String)> = self
                    .range_items()
                    .into_iter()
                    .filter_map(|item| match item {
                        Item::Commit { oid, subject, .. } => Some((oid.clone(), subject.clone())),
                        _ => None,
                    })
                    .collect();
                if copied.is_empty() {
                    return fail("Select a commit in History first.");
                }
                copied.reverse();
                let n = copied.len();
                self.copied = copied;
                self.anchor = None;
                self.toast(format!(
                    "copied {n} {} · switch branch, then {} pastes",
                    if n == 1 { "commit" } else { "commits" },
                    self.keys.first(PasteCommits)
                ));
            }
            PasteCommits => {
                let oids: Vec<&str> = self.copied.iter().map(|(oid, _)| oid.as_str()).collect();
                let input = oids.join(" ");
                self.plan(action, &input)?;
                self.copied.clear();
            }
            Compare => {
                let item = self.current().ok_or_else(|| {
                    Failed::Message("Select a commit, branch or tag first.".into())
                })?;
                let (Some(oid), false) = (item.oid(), matches!(item, Item::Stash { .. })) else {
                    return fail("Select a commit, branch or tag to compare.");
                };
                if self.compare.as_ref().is_some_and(|(_, o)| o == oid) {
                    self.compare = None;
                } else {
                    let name = match item {
                        Item::Commit { oid, .. } => crate::git::short(oid).to_owned(),
                        other => other.name(),
                    };
                    self.compare = Some((name, oid.to_owned()));
                    self.toast("select another commit, branch or tag to compare");
                }
                self.refresh(false);
            }
            BranchLog => {
                let Some(Item::Branch { name, remote, .. }) = self.current() else {
                    return fail("Select a branch first.");
                };
                let kind = if *remote { "remotes" } else { "heads" };
                self.rev = Some(format!("refs/{kind}/{name}"));
                self.path = None;
                self.limit = HISTORY_BATCH;
                self.switch(Tab::History);
            }
            Uncommit => self.uncommit()?,
            Undo | Redo | UndoCommit | Switch | Apply | Pop | Drop | Fetch | Pull | PullRebase
            | Push | ForcePush | Merge | Pick | Revert | Rebase | Interactive | Continue
            | Abort | Checkout | Squash | FixupCommit | DropCommit | MoveUp | MoveDown
            | EditCommit | ResetTo | ResetSoft | ResetHard | DeleteBranch | ForceDelete
            | Upstream | DeleteTag | PushTag | RemoveRemote | StashStaged | StashFile
            | AmendInto | BisectBad | BisectGood | BisectSkip | BisectReset | RemoveTree
            | UpdateSubmodule => self.plan(action, "")?,
        }
        Ok(())
    }

    /// Whether an action applies to the selection. Several actions share a
    /// key, and the key runs the first one in the table that fits.
    fn fits(&self, action: A) -> bool {
        self.context(action).unwrap_or(true)
    }

    /// `Some` for an action tied to one kind of selection, saying whether
    /// it fits the current one; `None` for an action that works anywhere.
    fn context(&self, action: A) -> Option<bool> {
        use A::*;
        let item = self.current();
        let commit = matches!(item, Some(Item::Commit { .. }));
        // Rewriting needs the commit on the current branch, as History shows it.
        let own = commit && self.tab == Tab::History && self.path.is_none() && self.rev.is_none();
        Some(match action {
            CopySha => {
                (commit && matches!(self.tab, Tab::History | Tab::Reflog))
                    || matches!(item, Some(Item::Tag { .. } | Item::Branch { .. }))
            }
            Checkout | BranchFrom | Tag | ResetTo | ResetSoft | ResetHard => {
                (commit && matches!(self.tab, Tab::History | Tab::Reflog))
                    || matches!(item, Some(Item::Tag { .. }))
            }
            Reword | Squash | FixupCommit | DropCommit | MoveUp | MoveDown | EditCommit
            | AmendInto | BisectBad | BisectGood | BisectSkip => own,
            Uncommit => own && self.focus == Focus::Patch,
            CopyCommits => commit && matches!(self.tab, Tab::History | Tab::Reflog),
            PasteCommits => !self.copied.is_empty() && self.tab == Tab::History,
            Compare => item.is_some_and(|i| i.oid().is_some() && !matches!(i, Item::Stash { .. })),
            Switch | DeleteBranch | ForceDelete | RenameBranch | Upstream | BranchLog => {
                matches!(item, Some(Item::Branch { .. }))
            }
            DeleteTag | PushTag => matches!(item, Some(Item::Tag { .. })),
            RemoveRemote => matches!(item, Some(Item::Remote { .. })),
            RemoveTree => matches!(item, Some(Item::Tree(_))),
            UpdateSubmodule => matches!(item, Some(Item::Submodule { .. })),
            Apply | Pop | Drop => matches!(item, Some(Item::Stash { .. })),
            Ours | Theirs | Both => {
                matches!(item, Some(Item::File(change)) if change.side == Side::Conflict)
            }
            BisectReset => self.repo.dir.join("BISECT_LOG").exists(),
            Continue | Abort => self
                .status
                .as_ref()
                .is_some_and(|s| s.basis.operation.is_some()),
            _ => return None,
        })
    }

    /// The commits in the `v` range, or the selected one, newest first.
    fn range_items(&self) -> Vec<&Item> {
        let Some(anchor) = self.anchor else {
            return self.current().into_iter().collect();
        };
        let (low, high) = (anchor.min(self.index), anchor.max(self.index));
        self.items
            .get(low..=high.min(self.items.len().saturating_sub(1)))
            .unwrap_or_default()
            .iter()
            .collect()
    }

    fn range(&self) -> Vec<String> {
        self.range_items()
            .into_iter()
            .filter_map(|item| match item {
                Item::Commit { oid, .. } => Some(oid.clone()),
                _ => None,
            })
            .collect()
    }

    /// Takes the hunk or lines under the cursor out of the selected commit
    /// and stages them, so they can go into another commit with `A`.
    fn uncommit(&mut self) -> Result<()> {
        let (oid, _) = self.selected_commit()?;
        if self.focus != Focus::Patch {
            return fail(
                "Open the commit's patch with enter, then move onto a hunk or select lines with v.",
            );
        }
        let diff = self.pane.diff();
        let file = self
            .pane
            .file()
            .ok_or_else(|| Failed::Message("Move onto a change in the patch.".into()))?;
        let text = diff
            .file_patch(file)
            .ok_or(Failed::Format("commit patch"))?
            .to_owned();
        let unit = if self.pane.selecting() {
            // Rows count from the top of the whole patch; the file's own
            // patch starts at its header.
            let single = Diff::parse(text.clone());
            let shift =
                diff.files()[file].header_row - single.files().first().map_or(0, |f| f.header_row);
            Unit::Lines(
                self.pane
                    .selected_rows()
                    .into_iter()
                    .filter(|&row| diff.file_index(row) == Some(file))
                    .map(|row| row - shift)
                    .collect(),
            )
        } else if let Some((hunk, _)) = self.pane.hunk() {
            Unit::Hunk(hunk)
        } else {
            return fail("Move onto a hunk, or select lines with v.");
        };
        let patch = crate::gitpatch::partial(&text, &unit, true)?;
        let basis = self.status()?.basis.clone();
        if self.pane.selecting() {
            self.pane.select();
        }
        self.focus = Focus::List;
        self.begin("moving lines", move |repo| {
            Ok(Task::Done(gitops::uncommit(&repo, &basis, &oid, &patch)?))
        });
        Ok(())
    }

    /// Runs a `[[git.commands]]` entry with the selection filled in.
    fn custom(&mut self, index: usize) -> Result<()> {
        let Some(command) = self.commands.get(index).cloned() else {
            return Ok(());
        };
        let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
        let item = self.current();
        let oid = item.and_then(Item::oid).unwrap_or_default().to_owned();
        let path = item
            .and_then(Item::path)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let branch = match item {
            Some(Item::Branch { name, .. }) => name.clone(),
            _ => self
                .status
                .as_ref()
                .and_then(|s| s.basis.branch.clone())
                .unwrap_or_default(),
        };
        let script = command
            .run
            .replace("{oid}", &quote(&oid))
            .replace("{path}", &quote(&path))
            .replace("{branch}", &quote(&branch))
            .replace("{root}", &quote(&self.repo.root.to_string_lossy()));
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(&script).current_dir(&self.repo.root);
        if command.terminal {
            self.foreground = Some(Foreground::Run(cmd));
            return Ok(());
        }
        let name = command.name.clone();
        self.begin(format!("running {}", label(&name)), move |_| {
            let out = cmd
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| {
                    Failed::Message(format!(
                        "Couldn't run {name} ({e}). Check `run` under [[git.commands]]."
                    ))
                })?;
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            if !out.status.success() {
                text = format!("{name} stopped ({}).\n\n{text}", out.status);
            }
            Ok(Task::Output(name, text))
        });
        Ok(())
    }

    fn selected_commit(&self) -> Result<(String, String)> {
        match self.current() {
            Some(Item::Commit { oid, subject, .. } | Item::Tag { oid, subject, .. }) => {
                Ok((oid.clone(), subject.clone()))
            }
            _ => fail("Select a commit in History first."),
        }
    }

    /// Keeps one side of a conflict: the block under the cursor in the
    /// patch, or every block from the list. A file left with no markers is
    /// staged, which marks it resolved.
    fn keep(&mut self, side: Keep) -> Result<()> {
        let Some(Item::File(change)) = self.current() else {
            return fail("Select a conflicted file first.");
        };
        if change.side != Side::Conflict {
            return fail("Select a conflicted file first.");
        }
        let line = if self.focus == Focus::Patch {
            let (line, _) = self
                .pane
                .location()
                .ok_or_else(|| Failed::Message("Move onto a conflict in the patch.".into()))?;
            Some(line as usize)
        } else {
            None
        };
        let path = change.path.clone();
        self.begin("resolving", move |repo| {
            let _lock = repo.write_lock()?;
            let file = repo.root.join(&path);
            let text = std::fs::read_to_string(&file).map_err(|e| {
                Failed::Message(format!("Couldn't read {} ({e}).", path_label(&path)))
            })?;
            let Some(kept) = gitops::keep(&text, side, line) else {
                return fail("There is no conflict at the cursor. Move onto one, or press the key from the list for the whole file.");
            };
            std::fs::write(&file, &kept).map_err(|e| {
                Failed::Message(format!(
                    "Couldn't write {} ({e}). The file is unchanged.",
                    path_label(&path)
                ))
            })?;
            if gitops::has_markers(&kept) {
                return Ok(Task::Done("kept · more conflicts left in this file".into()));
            }
            repo.write(&["add"], &[&path])?;
            Ok(Task::Done(format!("resolved {}", path_label(&path))))
        });
        Ok(())
    }

    /// Adds the selected untracked path to the top .gitignore.
    fn ignore(&mut self) -> Result<()> {
        let path = match self.current() {
            Some(Item::File(change)) if change.side == Side::New => change.path.clone(),
            Some(Item::Dir {
                side: Side::New,
                path,
            }) => path.clone(),
            _ => {
                return fail(
                    "Select an untracked file or folder. Git keeps tracking files it already knows; untrack one with `git rm --cached` first.",
                );
            }
        };
        let Some(name) = path.to_str().map(|p| p.replace('\\', "/")) else {
            return fail("This path isn't UTF-8. Add it to .gitignore by hand.");
        };
        let dir = matches!(self.current(), Some(Item::Dir { .. }));
        self.begin("ignoring", move |repo| {
            let _lock = repo.write_lock()?;
            let file = repo.root.join(".gitignore");
            let mut text = std::fs::read_to_string(&file).unwrap_or_default();
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!("/{name}{}\n", if dir { "/" } else { "" }));
            std::fs::write(&file, text).map_err(|e| {
                Failed::Message(format!("Couldn't write .gitignore ({e}). Nothing changed."))
            })?;
            Ok(Task::Done(format!("ignored {}", label(&name))))
        });
        Ok(())
    }

    /// The action list: what fits the selection first, then your own
    /// commands, then the rest. Actions for another kind of selection show
    /// only when searched for. Each row says whether it fits.
    fn menu(&self, search: &Search) -> Vec<(Entry, bool)> {
        let query = search.query.text().to_lowercase();
        let wanted = |text: String| {
            let text = text.to_lowercase();
            query.split_whitespace().all(|word| text.contains(word))
        };
        let mut specific = Vec::new();
        let mut general = Vec::new();
        let mut elsewhere = Vec::new();
        for (name, action, _) in A::TABLE {
            // The list itself is what these open.
            if matches!(action, A::Help | A::Actions) {
                continue;
            }
            if !wanted(format!(
                "{name} {} {}",
                action.description(),
                self.keys.label(*action)
            )) {
                continue;
            }
            match self.context(*action) {
                Some(true) => specific.push((Entry::Action(*action), true)),
                None => general.push((Entry::Action(*action), true)),
                Some(false) if !query.is_empty() => elsewhere.push((Entry::Action(*action), false)),
                Some(false) => {}
            }
        }
        let custom = self
            .commands
            .iter()
            .enumerate()
            .filter(|(_, c)| wanted(format!("{} {}", c.name, c.key.as_deref().unwrap_or(""))))
            .map(|(i, _)| (Entry::Custom(i), true));
        general.sort_by_key(|(entry, _)| match entry {
            Entry::Action(action) => action.group(),
            Entry::Custom(_) => (0, 0),
        });
        specific
            .into_iter()
            .chain(custom)
            .chain(general)
            .chain(elsewhere)
            .collect()
    }

    fn run_entry(&mut self, entry: Entry) -> Result<()> {
        match entry {
            Entry::Action(action) => self.action(action),
            Entry::Custom(index) => self.custom(index),
        }
    }

    fn find(&self, search: &Search) -> Vec<usize> {
        let query = search.query.text().to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.matches(&query))
            .map(|(i, _)| i)
            .collect()
    }

    fn search(&mut self, key: KeyEvent, mut search: Search, menu: bool) -> Result<()> {
        let count = if menu {
            self.menu(&search).len()
        } else {
            self.find(&search).len()
        };
        match popover::edit(
            key.code,
            key.modifiers,
            &mut search.query,
            &mut search.selected,
            count,
        ) {
            popover::Edit::Quit => return Ok(()),
            popover::Edit::Choose | popover::Edit::Complete => {
                if menu {
                    match self.menu(&search).get(search.selected) {
                        Some(&(entry, true)) => return self.run_entry(entry),
                        // Listed so a search finds it, but it needs another selection.
                        Some((_, false)) => {
                            self.toast("that action needs a different selection");
                        }
                        None => {}
                    }
                } else if let Some(&index) = self.find(&search).get(search.selected) {
                    self.select(index);
                    self.focus = Focus::List;
                    return Ok(());
                }
            }
            _ => {}
        }
        self.dialog = Some(if menu {
            Dialog::Menu(search)
        } else {
            Dialog::Find(search)
        });
        Ok(())
    }

    fn compose(&mut self, key: KeyEvent, mut composer: Box<Composer>) {
        let actions = self.keys.actions(&key);
        if key.code == KeyCode::Esc {
            self.session.save(&composer);
            self.refresh(false);
            self.toast("draft kept");
            return;
        }
        // Enter commits. A bound chord with ctrl does too, but a printable
        // key never does: `c` must still type a c.
        let commit = key.kind == KeyEventKind::Press
            && ((key.code == KeyCode::Enter && key.modifiers.is_empty())
                || (key.modifiers.contains(KeyModifiers::CONTROL)
                    && self.keys.actions_while_typing(&key).contains(&A::Commit)));
        if commit {
            if composer.input.text().trim().is_empty() {
                self.toast("write a commit message first");
            } else {
                self.session.save(&composer);
                self.commit(composer);
                return;
            }
        } else if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
            composer.editing = !composer.editing;
        } else if matches!(key.code, KeyCode::PageDown | KeyCode::PageUp) {
            self.pane.page(key.code == KeyCode::PageDown, false);
        } else if composer.editing {
            composer.input.key(&key);
        } else if let Some(action) = actions.first() {
            match action {
                A::Up | A::Down => self.pane.move_line(*action == A::Down),
                A::HalfUp | A::HalfDown => self.pane.page(*action == A::HalfDown, true),
                A::First | A::Last => self.pane.edge(*action == A::Last),
                A::NextHunk | A::PreviousHunk => self.pane.jump_hunk(*action == A::NextHunk),
                A::Wrap => self.pane.wrap(),
                A::Layout => self.pane.layout(),
                A::Previous => composer.offset = composer.offset.saturating_sub(1),
                A::Next => {
                    composer.offset = composer
                        .offset
                        .saturating_add(1)
                        .min(composer.preview.status.changes.len().saturating_sub(1))
                }
                _ => {}
            }
        }
        self.dialog = Some(Dialog::Commit(composer));
    }

    fn commit(&mut self, composer: Box<Composer>) {
        if Preview::needs_terminal(&self.repo) {
            self.foreground = Some(Foreground::Commit(composer));
            return;
        }
        let kind = composer.preview.kind;
        self.begin("committing", move |repo| {
            let _lock = repo.write_lock()?;
            let done = composer
                .preview
                .commit_with(&repo, &composer.input.text(), true)?;
            Ok(Task::Committed(done, kind))
        });
    }

    fn key(&mut self, key: KeyEvent) -> Result<()> {
        if self.task.is_some() || key.kind == KeyEventKind::Release {
            return Ok(());
        }
        let pressed = key.kind == KeyEventKind::Press;
        match self.dialog.take() {
            Some(Dialog::Menu(search)) => self.search(key, search, true)?,
            Some(Dialog::Find(search)) => self.search(key, search, false)?,
            Some(Dialog::Prompt(kind, mut input)) => match input.key(&key) {
                Edit::Save => self.submit(kind, input.text())?,
                Edit::Cancel => {}
                Edit::Typed => self.dialog = Some(Dialog::Prompt(kind, input)),
            },
            Some(Dialog::Commit(composer)) => self.compose(key, composer),
            Some(Dialog::Confirm(Confirm::Force(plan), text, mut scroll)) => {
                if pressed && self.keys.actions(&key).contains(&A::ForceDelete) {
                    self.run(plan);
                } else if !matches!(key.code, KeyCode::Esc | KeyCode::Char('n' | 'q')) {
                    scroll_by(&mut scroll, key, self.hit.scroll_end);
                    self.dialog = Some(Dialog::Confirm(Confirm::Force(plan), text, scroll));
                }
            }
            Some(Dialog::Confirm(action, text, mut scroll)) => match key.code {
                KeyCode::Char('y') | KeyCode::Enter if pressed && key.modifiers.is_empty() => {
                    self.confirmed(action)?
                }
                KeyCode::Esc | KeyCode::Char('n' | 'q') => {}
                _ => {
                    scroll_by(&mut scroll, key, self.hit.scroll_end);
                    self.dialog = Some(Dialog::Confirm(action, text, scroll));
                }
            },
            Some(Dialog::Report(title, text, mut scroll)) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {}
                _ => {
                    scroll_by(&mut scroll, key, self.hit.scroll_end);
                    self.dialog = Some(Dialog::Report(title, text, scroll));
                }
            },
            Some(Dialog::Blame(mut blame)) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Enter => {
                    let Some(line) = blame.lines.get(blame.selected) else {
                        return Ok(());
                    };
                    if line.oid.bytes().all(|b| b == b'0') {
                        return fail("This line isn't committed yet.");
                    }
                    self.want = Some(line.oid.clone());
                    self.path = Some(blame.path);
                    self.limit = HISTORY_BATCH;
                    self.switch(Tab::History);
                }
                _ => {
                    let page = self.hit.list.height.max(2) as usize;
                    let last = blame.lines.len().saturating_sub(1);
                    blame.selected = match self.keys.actions(&key).first() {
                        Some(A::Down) => blame.selected + 1,
                        Some(A::Up) => blame.selected.saturating_sub(1),
                        Some(A::PageDown | A::HalfDown) => blame.selected + page,
                        Some(A::PageUp | A::HalfUp) => blame.selected.saturating_sub(page),
                        Some(A::First) => 0,
                        Some(A::Last) => last,
                        _ => blame.selected,
                    }
                    .min(last);
                    self.dialog = Some(Dialog::Blame(blame));
                }
            },
            Some(Dialog::Actual(text)) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.refresh(false),
                _ => {
                    if let Some(action) = self.keys.actions(&key).first() {
                        match action {
                            A::Down | A::Up => self.pane.move_line(*action == A::Down),
                            A::PageUp | A::PageDown => {
                                self.pane.page(*action == A::PageDown, false)
                            }
                            _ => {}
                        }
                    }
                    self.dialog = Some(Dialog::Actual(text));
                }
            },
            None => {
                if pressed
                    && let Some(index) = self
                        .commands
                        .iter()
                        .position(|c| c.chord().is_some_and(|chord| chord.matches(&key)))
                {
                    return self.custom(index);
                }
                if let Some(action) = self
                    .keys
                    .actions(&key)
                    .iter()
                    .copied()
                    .find(|action| self.fits(*action))
                    && (pressed
                        || matches!(
                            action,
                            A::Down
                                | A::Up
                                | A::Next
                                | A::Previous
                                | A::PanLeft
                                | A::PanRight
                                | A::PageDown
                                | A::PageUp
                        ))
                {
                    self.action(action)?;
                }
            }
        }
        Ok(())
    }

    fn paste(&mut self, text: String) {
        let clean: String = text
            .chars()
            .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
            .take(65536)
            .collect();
        match self.dialog.as_mut() {
            Some(Dialog::Commit(c)) if c.editing => c.input.insert(&clean),
            Some(Dialog::Prompt(_, editor)) => editor.insert(&clean),
            Some(Dialog::Find(search) | Dialog::Menu(search)) => {
                search.query.insert(clean.trim());
                search.selected = 0;
            }
            _ => {}
        }
    }

    fn mouse(&mut self, mouse: MouseEvent) {
        if self.dialog.is_some() || self.task.is_some() {
            return;
        }
        let point = (mouse.column, mouse.row).into();
        let list = self.hit.list.contains(point);
        let patch = self.hit.patch.contains(point);
        match mouse.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if list || patch => {
                let down = mouse.kind == MouseEventKind::ScrollDown;
                if list {
                    self.select(if down {
                        self.index + 1
                    } else {
                        self.index.saturating_sub(1)
                    });
                } else if self.body.stats.is_some() {
                    for _ in 0..3 {
                        self.pane.move_line(down);
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, tab)) = self.hit.tabs.iter().find(|(r, _)| r.contains(point)) {
                    self.switch(*tab);
                } else if let Some(&(_, action)) =
                    self.hit.buttons.iter().find(|(r, _)| r.contains(point))
                {
                    if let Err(error) = self.action(action) {
                        self.error(error);
                    }
                } else if list {
                    if let Some(&(_, index)) = self.hit.items.iter().find(|(y, _)| *y == mouse.row)
                    {
                        self.focus = Focus::List;
                        self.select(index);
                    }
                } else if patch && self.body.stats.is_some() {
                    self.focus = Focus::Patch;
                    self.pane.click(mouse.row);
                }
            }
            _ => {}
        }
    }

    /// Asks the terminal whether it shows Kitty graphics and how big a cell is.
    fn detect_images(&mut self) {
        use ratatui_image::picker::{Picker, ProtocolType};
        let Ok(picker) = Picker::from_query_stdio() else {
            return;
        };
        if picker.protocol_type() == ProtocolType::Kitty && !picker.tmux_detected() {
            let font = picker.font_size();
            self.cell = (font.width.max(1), font.height.max(1));
            self.kitty = Some(Kitty::default());
        }
    }

    /// Takes the graph off the screen, as before handing the terminal over.
    fn clear_images(&mut self) -> io::Result<()> {
        self.placements.clear();
        match &mut self.kitty {
            Some(kitty) => kitty.flush(&mut io::stdout(), &[]),
            None => Ok(()),
        }
    }

    /// The screen was cleared: upload and place the graph again.
    fn forget_images(&mut self) {
        if let Some(kitty) = &mut self.kitty {
            kitty.reset();
        }
        self.graph_image = None;
    }

    fn foreground(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        operation: Foreground,
    ) -> io::Result<()> {
        self.clear_images()?;
        execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste)?;
        terminal.show_cursor()?;
        ratatui::try_restore()?;
        let result = match operation {
            Foreground::Run(mut command) => run_command(&mut command).map(|()| None),
            Foreground::Operation(plan) => plan
                .execute(&self.repo, false)
                .map(|message| Some(Committed::Verified(message))),
            Foreground::Commit(composer) => {
                let outcome = self
                    .repo
                    .write_lock()
                    .and_then(|_lock| composer.preview.commit(&self.repo, &composer.input.text()));
                if outcome.is_ok() {
                    match composer.preview.kind {
                        Kind::Commit => self.session.commit.clear(),
                        Kind::Amend => self.session.amend = None,
                    }
                }
                outcome.map(Some)
            }
        };
        if let Err(error) = &result
            && !matches!(error, Failed::Stale(_))
        {
            eprintln!("\n{error}\nPress Enter to return to Leaf.");
            let _ = io::stdin().read_line(&mut String::new());
        }
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        setup()?;
        terminal.clear()?;
        self.forget_images();
        self.refresh(false);
        match result {
            Err(error @ Failed::Stale(_)) => self.error(error),
            Err(_) => self.toast("Command stopped. Check the refreshed worktree."),
            Ok(Some(Committed::Verified(text))) => self.toast(text),
            Ok(Some(Committed::Different { message, patch })) => {
                self.pane.show(Diff::parse(patch), &self.repo.root, false);
                self.dialog = Some(Dialog::Actual(message));
            }
            Ok(None) => {}
        }
        Ok(())
    }

    fn event_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
        let mut redraw = true;
        while !self.quit {
            if let Some(operation) = self.foreground.take() {
                self.foreground(terminal, operation)?;
                redraw = true;
            }
            redraw |= self.update();
            if redraw {
                terminal.draw(|frame| self.draw(frame))?;
                if let Some(kitty) = &mut self.kitty {
                    kitty.flush(&mut io::stdout(), &self.placements)?;
                }
                redraw = false;
            }
            let delay = if self.reading.is_some() || self.task.is_some() {
                24
            } else {
                180
            };
            if !event::poll(Duration::from_millis(delay))? {
                continue;
            }
            match event::read()? {
                Event::Key(key) => {
                    if let Err(error) = self.key(key) {
                        self.error(error);
                    }
                }
                Event::Mouse(mouse) => self.mouse(mouse),
                Event::Paste(text) => self.paste(text),
                Event::FocusGained => self.refresh(false),
                Event::Resize(..) => {
                    terminal.clear()?;
                    self.forget_images();
                }
                _ => {}
            }
            redraw = true;
        }
        Ok(())
    }
}

fn scroll_by(offset: &mut usize, key: KeyEvent, count: usize) {
    *offset = match key.code {
        KeyCode::Down | KeyCode::Char('j') => offset.saturating_add(1).min(count),
        KeyCode::Up | KeyCode::Char('k') => offset.saturating_sub(1),
        KeyCode::PageDown => offset.saturating_add(10).min(count),
        KeyCode::PageUp => offset.saturating_sub(10),
        _ => *offset,
    };
}

fn target_name(target: &CodeTarget) -> String {
    match target {
        CodeTarget::File { path } => label(path),
        CodeTarget::Lines { anchor, .. } => label(&anchor.label()),
    }
}

fn stats(diff: &Diff) -> (u32, u32) {
    diff.files()
        .iter()
        .fold((0, 0), |(a, d), f| (a + f.added, d + f.removed))
}

fn run_command(cmd: &mut Command) -> Result<()> {
    let action = cmd.get_program().to_string_lossy().into_owned();
    let exit = cmd.status().map_err(|source| Failed::Start {
        action: action.clone(),
        source,
    })?;
    if !exit.success() {
        return fail(format!(
            "{action} stopped ({exit}). Check the output above."
        ));
    }
    Ok(())
}

fn setup() -> io::Result<()> {
    execute!(
        io::stdout(),
        EnableMouseCapture,
        EnableBracketedPaste,
        window_title("leaf git")
    )
}

pub fn run(repo: Checkout, options: config::Config) -> io::Result<()> {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        previous(info);
    }));
    let mut terminal = ratatui::init();
    let mut app = Workspace::new(repo, options);
    app.detect_images();
    let result = setup().and_then(|()| app.event_loop(&mut terminal));
    let _ = app.clear_images();
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::Fixture;
    use crossterm::event::KeyModifiers;
    use ratatui::{Terminal, backend::TestBackend};

    fn load(app: &mut Workspace) {
        let page = app.request().load(&app.repo).unwrap();
        app.show(page);
        app.requested = None;
    }

    fn workspace(f: &Fixture) -> Workspace {
        let mut app = Workspace::new(f.repo.clone(), config::Config::default());
        load(&mut app);
        app
    }

    fn screen(app: &mut Workspace, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(app: &mut Workspace, key: KeyCode) {
        app.key(KeyEvent::new(key, KeyModifiers::NONE)).unwrap();
    }

    #[test]
    fn unavailable_agents_and_failed_pastes_give_different_recovery_steps() {
        let target = agent::Agent {
            pane: "%1".into(),
            command: "codex".into(),
        };
        let reason = "agents isn't installed. Run `leaf extension install agents`.";
        let unavailable = agent::AgentFailed::Unavailable(reason.into());
        assert_eq!(delivery_error(&target, unavailable).to_string(), reason);

        let failed = agent::AgentFailed::Tmux {
            pane: target.pane.clone(),
            cause: "pane closed".into(),
        };
        let message = delivery_error(&target, failed).to_string();
        assert!(message.contains("Couldn't confirm delivery to codex in %1"));
        assert!(message.contains("copy the review"));
        assert!(!message.contains("copied"));
    }

    #[test]
    fn a_comment_on_a_rename_may_name_the_old_path_but_not_another_file() {
        let change = Change {
            side: Side::Index,
            path: "new.rs".into(),
            from: Some("old.rs".into()),
            code: 'R',
            submodule: false,
        };
        assert!(names(&change, "new.rs"));
        assert!(names(&change, "old.rs"));
        assert!(!names(&change, "other.rs"));
    }

    #[test]
    fn an_action_for_another_selection_stays_in_the_list_instead_of_running() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("file", "edited\n");
        let mut app = workspace(&f);
        let search = Search {
            query: TextBox::with("reword"),
            selected: 0,
        };
        assert!(matches!(
            app.menu(&search).first(),
            Some((Entry::Action(A::Reword), false))
        ));
        app.dialog = Some(Dialog::Menu(search));
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(app.dialog, Some(Dialog::Menu(_))),
            "{:?}",
            app.notice
        );
        assert!(app.notice.is_some());
    }

    fn finish(app: &mut Workspace) {
        let start = Instant::now();
        while app.task.is_some() && start.elapsed() < Duration::from_secs(20) {
            app.update();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.task.is_none(), "the task didn't finish");
    }

    #[test]
    fn a_refused_branch_delete_offers_the_force_delete_and_only_its_key_confirms() {
        let f = Fixture::new();
        f.base("old\n");
        f.git(&["switch", "-qc", "a-topic"]);
        f.file("file", "unmerged\n");
        f.git(&["commit", "-qam", "unmerged"]);
        f.git(&["switch", "-q", "main"]);
        let mut app = workspace(&f);
        app.switch(Tab::Branches);
        load(&mut app);
        let at = app
            .items
            .iter()
            .position(|item| item.name() == "a-topic")
            .unwrap();
        app.index = at;
        press(&mut app, KeyCode::Char('d'));
        assert!(matches!(
            &app.dialog,
            Some(Dialog::Confirm(Confirm::Git(_), ..))
        ));
        press(&mut app, KeyCode::Enter);
        finish(&mut app);
        let Some(Dialog::Confirm(Confirm::Force(_), text, _)) = &app.dialog else {
            panic!("expected the force delete offer, got {:?}", app.notice);
        };
        assert!(text.starts_with("a-topic has commits"), "{text}");
        let drawn = screen(&mut app, 100, 30);
        assert!(drawn.contains("branch not merged"), "{drawn}");
        assert!(drawn.contains("force delete"), "{drawn}");
        assert!(!drawn.contains("password"), "{drawn}");

        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            &app.dialog,
            Some(Dialog::Confirm(Confirm::Force(_), ..))
        ));
        app.key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT))
            .unwrap();
        finish(&mut app);
        assert!(app.dialog.is_none(), "{:?}", app.notice);
        assert!(!f.git(&["branch", "--list", "a-topic"]).contains("a-topic"));
    }

    #[test]
    fn enter_commits_from_the_patch_review_too() {
        let f = Fixture::new();
        f.base("before\n");
        f.file("file", "after\n");
        f.git(&["add", "file"]);
        let mut app = workspace(&f);
        press(&mut app, KeyCode::Char('c'));
        app.paste("Change the file".into());
        press(&mut app, KeyCode::Tab);
        assert!(matches!(&app.dialog, Some(Dialog::Commit(c)) if !c.editing));
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none() && app.task.is_some());
    }

    #[test]
    fn narrow_section_tabs_never_overlap_and_keep_the_open_one() {
        let f = Fixture::new();
        f.base("old\n");
        let mut app = workspace(&f);
        app.switch(Tab::Trees);
        load(&mut app);
        screen(&mut app, 48, 20);
        let tabs = &app.hit.tabs;
        assert!(tabs.iter().any(|(_, tab)| *tab == Tab::Trees));
        for (n, (a, _)) in tabs.iter().enumerate() {
            for (b, _) in &tabs[n + 1..] {
                assert!(a.intersection(*b).is_empty(), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn the_sidebar_key_hides_and_shows_the_sections() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("file", "edited\n");
        let mut app = workspace(&f);
        assert!(screen(&mut app, 140, 30).contains("WORKSPACE"));
        press(&mut app, KeyCode::Char('\\'));
        let hidden = screen(&mut app, 140, 30);
        assert!(
            !hidden.contains("WORKSPACE") && hidden.contains("edited"),
            "{hidden}"
        );
        press(&mut app, KeyCode::Char('\\'));
        assert!(screen(&mut app, 140, 30).contains("WORKSPACE"));
    }

    #[test]
    fn a_shared_key_runs_the_action_that_fits_the_selection() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("file", "edited\n");
        let mut app = workspace(&f);
        press(&mut app, KeyCode::Char('d'));
        assert!(matches!(
            app.dialog,
            Some(Dialog::Confirm(Confirm::Discard(..), ..))
        ));
        app.dialog = None;
        app.switch(Tab::History);
        load(&mut app);
        press(&mut app, KeyCode::Char('d'));
        assert!(
            matches!(&app.dialog, Some(Dialog::Confirm(Confirm::Git(plan), ..)) if plan.action() == A::DropCommit)
        );
        app.dialog = None;
        press(&mut app, KeyCode::Char('r'));
        assert!(matches!(
            &app.dialog,
            Some(Dialog::Prompt(Input::Git(A::Reword), input)) if input.text() == "Base"
        ));
    }

    #[test]
    fn a_range_of_commits_drops_together_and_the_menu_offers_commit_actions_first() {
        let f = Fixture::new();
        f.base("a\n");
        for name in ["one", "two"] {
            f.file(name, "x\n");
            f.git(&["add", name]);
            f.git(&["commit", "-qm", name]);
        }
        let mut app = workspace(&f);
        app.switch(Tab::History);
        load(&mut app);
        let menu = app.menu(&Search::default());
        assert!(matches!(
            menu.first(),
            Some((Entry::Action(A::Checkout), true))
        ));
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('j'));
        assert!(screen(&mut app, 110, 30).contains("2 commits selected"));
        press(&mut app, KeyCode::Char('d'));
        let Some(Dialog::Confirm(Confirm::Git(plan), ..)) = &app.dialog else {
            panic!("expected a confirmation");
        };
        assert!(plan.effect.contains("Remove 2 commits"), "{}", plan.effect);
        assert!(app.anchor.is_none());
    }

    #[test]
    fn a_file_history_lists_its_commits_and_escape_returns_to_the_branch() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("other", "x\n");
        f.git(&["add", "other"]);
        f.git(&["commit", "-qm", "Other"]);
        f.file("file", "edited\n");
        let mut app = workspace(&f);
        press(&mut app, KeyCode::Char('L'));
        load(&mut app);
        assert_eq!(app.tab, Tab::History);
        assert_eq!(app.items.len(), 1);
        assert!(app.graph.is_none());
        press(&mut app, KeyCode::Esc);
        load(&mut app);
        assert_eq!(app.items.len(), 2);
    }

    #[test]
    fn a_slow_refresh_cannot_replace_selected_lines_or_a_newer_item() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("file", "one\n");
        f.file("second", "two\n");
        let mut app = workspace(&f);
        app.action(A::Open).unwrap();
        let first = app.live().unwrap().id;
        f.file("file", "revised\n");
        let update = app.request().load(&app.repo).unwrap();
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(Update::Page(Box::new(update)))).unwrap();
        app.reading = Some((app.generation, rx));
        app.action(A::Select).unwrap();
        app.update();
        assert!(app.pane.selecting());
        assert_eq!(app.live().unwrap().id, first);
        assert!(matches!(
            app.live().unwrap().verify(&f.repo),
            Err(Failed::Stale(_))
        ));
        app.action(A::Next).unwrap();
        app.update();
        assert_eq!(app.current().unwrap().name(), "second");
        assert!(app.live().is_err());
        let (_, rx) = app.reading.take().unwrap();
        let Update::Detail(detail) = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap()
        else {
            panic!("navigation reloaded the full list")
        };
        app.show_detail(detail.map(|d| Some(*d)));
        assert_eq!(app.live().unwrap().change.path, PathBuf::from("second"));
        assert!(!app.pane.selecting());
    }

    #[test]
    fn configured_keys_and_action_search_reach_git_commands() {
        crate::keymap::check::<A>();
        let f = Fixture::new();
        let options = toml::from_str("[keys.git]\nhistory = 'J'\n").unwrap();
        let mut app = Workspace::new(f.repo.clone(), options);
        press(&mut app, KeyCode::Char('J'));
        assert_eq!(app.tab, Tab::History);
        press(&mut app, KeyCode::Char(':'));
        app.paste("new branch".into());
        assert!(screen(&mut app, 94, 30).contains("create and switch"));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.dialog,
            Some(Dialog::Prompt(Input::Git(A::NewBranch), _))
        ));
    }

    #[test]
    fn layout_changes_keep_the_patch_and_index_separate() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("file", "staged\n");
        f.git(&["add", "file"]);
        f.file("file", "edited\n");
        let mut app = workspace(&f);
        let wide = screen(&mut app, 112, 25);
        let standard = screen(&mut app, 80, 24);
        assert!(
            standard.contains("UNSTAGED  1")
                && standard.contains("edited")
                && standard.contains("All actions"),
            "{standard}"
        );
        assert!(
            wide.contains("UNSTAGED  1") && wide.contains("STAGED  1") && wide.contains("edited"),
            "{wide}"
        );
        let narrow = screen(&mut app, 48, 17);
        assert!(
            narrow.contains("STAGED  1") && !narrow.contains("edited"),
            "{narrow}"
        );
        press(&mut app, KeyCode::Tab);
        let narrow = screen(&mut app, 48, 17);
        assert!(
            narrow.contains("edited") && narrow.contains("Stage hunk"),
            "{narrow}"
        );
        press(&mut app, KeyCode::Char('V'));
        assert!(app.pane.selecting());
        assert!(!app.pane.selected_rows().is_empty());
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('2'));
        load(&mut app);
        assert!(app.stage().is_err());
        assert_eq!(f.git(&["show", ":file"]), "staged");
        for (w, h) in [(1, 1), (24, 7), (40, 8), (82, 11)] {
            screen(&mut app, w, h);
        }
    }

    #[test]
    fn commit_preview_includes_earlier_staging_and_preserves_the_message() {
        let f = Fixture::new();
        f.base("before\n");
        f.file("file", "included\n");
        f.git(&["add", "file"]);
        f.file("file", "left out\n");
        let mut app = workspace(&f);
        press(&mut app, KeyCode::Char('c'));
        app.paste("Keep retry bounded".into());
        let rendered = screen(&mut app, 105, 22);
        assert!(
            rendered.contains("STAGED  1")
                && rendered.contains("LEFT OUT  1")
                && rendered.contains("Keep retry bounded"),
            "{rendered}"
        );
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.session.commit, "Keep retry bounded");
        press(&mut app, KeyCode::Char('c'));
        // Typing a key bound to commit types it; it doesn't commit.
        press(&mut app, KeyCode::Char('c'));
        assert!(app.task.is_none());
        let Some(Dialog::Commit(mut composer)) = app.dialog.take() else {
            panic!("no commit message box")
        };
        assert_eq!(composer.input.text(), "Keep retry boundedc");
        composer.input = TextBox::with("Keep retry bounded");
        f.file("config", "later");
        f.git(&["add", "config"]);
        assert!(matches!(
            composer
                .preview
                .commit_with(&app.repo, &composer.input.text(), true),
            Err(Failed::Stale(_))
        ));
        assert_eq!(app.session.commit, "Keep retry bounded");
        assert_eq!(f.git(&["log", "-1", "--format=%s"]), "Base");
    }

    #[test]
    fn enter_commits_in_the_background_and_clears_the_draft() {
        let f = Fixture::new();
        f.base("before\n");
        f.file("file", "after\n");
        let mut app = workspace(&f);
        press(&mut app, KeyCode::Char('a'));
        let (_, rx) = app.task.take().unwrap();
        rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        load(&mut app);
        press(&mut app, KeyCode::Char('c'));
        app.paste("Change the file".into());
        press(&mut app, KeyCode::Enter);
        assert!(app.foreground.is_none() && app.dialog.is_none());
        let (_, rx) = app.task.take().unwrap();
        let done = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let (tx, again) = mpsc::sync_channel(1);
        tx.send(done).unwrap();
        app.task = Some(("committing".into(), again));
        app.update();
        assert!(app.session.commit.is_empty());
        assert_eq!(f.git(&["log", "-1", "--format=%s"]), "Change the file");
        assert!(f.git(&["status", "--porcelain"]).is_empty());
    }

    #[test]
    fn discarding_a_hunk_keeps_the_other_hunk_and_the_staged_version() {
        let f = Fixture::new();
        let file =
            |first, last| format!("pad1\npad2\npad3\n{first}\na\nb\nc\nd\ne\nf\ng\nh\n{last}\n");
        f.base(&file("start", "end"));
        f.file("file", &file("staged", "end"));
        f.git(&["add", "file"]);
        f.file("file", &file("mine", "debug"));
        let mut app = workspace(&f);
        app.action(A::Open).unwrap();
        app.action(A::NextHunk).unwrap();
        assert_eq!(app.pane.hunk(), Some((1, 2)));
        press(&mut app, KeyCode::Char('d'));
        assert!(matches!(
            app.dialog,
            Some(Dialog::Confirm(Confirm::Discard(..), ..))
        ));
        press(&mut app, KeyCode::Enter);
        let (_, rx) = app.task.take().unwrap();
        rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(f.repo.root.join("file")).unwrap(),
            file("mine", "end")
        );
        assert_eq!(f.git(&["show", ":file"]), file("staged", "end").trim_end());
    }

    #[test]
    fn an_unchanged_worktree_refreshes_without_reloading_the_page() {
        let f = Fixture::new();
        f.base("old\n");
        f.file("file", "new\n");
        let mut app = workspace(&f);
        app.action(A::Open).unwrap();
        app.last_read = Instant::now() - REFRESH;
        app.update();
        let (_, rx) = app.reading.take().unwrap();
        let update = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert!(matches!(update, Update::Unchanged));
        f.file("file", "newer\n");
        app.last_read = Instant::now() - REFRESH;
        app.update();
        let (_, rx) = app.reading.take().unwrap();
        let update = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert!(matches!(update, Update::Page(_)));
    }

    #[test]
    fn a_revision_cannot_jump_to_an_unrelated_hunk_after_another_edit() {
        let f = Fixture::new();
        let version = |a, b| format!("{a}\n1\n2\n3\n4\n5\n6\n7\n8\n{b}\n");
        f.base(&version("a", "b"));
        f.file("file", &version("debug", "old"));
        let mut app = workspace(&f);
        app.session.round = Some(Arc::new(
            Round::capture(&f.repo, app.status().unwrap(), vec![]).unwrap(),
        ));
        f.file("file", &version("debug", "reviewed"));
        app.action(A::Since).unwrap();
        load(&mut app);
        app.inspect().unwrap();
        f.file("file", &version("debug", "b"));
        load(&mut app);
        assert!(matches!(app.dialog, Some(Dialog::Report(..))));
        press(&mut app, KeyCode::Char('s'));
        assert!(app.task.is_none());
        assert!(f.git(&["diff", "--cached", "--name-only"]).is_empty());
    }

    #[test]
    fn review_to_live_jump_keeps_prior_notes_and_excludes_unrelated_hunks() {
        let f = Fixture::new();
        let file = |first, last| format!("{first}\na\nb\nc\nd\ne\nf\ng\nh\n{last}\n");
        f.base(&file("start", "unlimited"));
        f.file("file", &file("debug", "limit 4"));
        let mut app = workspace(&f);
        app.action(A::Open).unwrap();
        app.action(A::NextHunk).unwrap();
        app.action(A::Comment).unwrap();
        app.paste("Limit this to three".into());
        press(&mut app, KeyCode::Enter);
        let round = app.review().unwrap();
        assert!(round.feedback().contains("Limit this to three"));
        app.session.round = Some(Arc::new(round));
        f.file("file", &file("debug", "limit 3"));
        app.action(A::Since).unwrap();
        load(&mut app);
        assert_eq!(app.revisions, Ok(1));
        let rendered = screen(&mut app, 124, 24);
        assert!(
            rendered.contains("Limit this to three") && !rendered.contains("debug"),
            "{rendered}"
        );
        assert!(app.stage().is_err());
        app.inspect().unwrap();
        load(&mut app);
        assert_eq!(app.pane.hunk(), Some((1, 2)));
        app.stage().unwrap();
        let (_, rx) = app.task.take().unwrap();
        rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(
            f.git(&["show", ":file"]),
            file("start", "limit 3").trim_end()
        );
    }
}
