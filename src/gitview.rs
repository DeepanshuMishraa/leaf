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
    Event, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::{
    execute,
    terminal::{EnterAlternateScreen, SetTitle, enable_raw_mode},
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
use crate::gitlist::{Conflict, Detail, Item, Page, Request, Source, Tab};
use crate::gitops::{self, Plan};
use crate::gitpatch::{Live, Unit};
use crate::gitreview::Round;
use crate::keymap::{Action, Keymap};
use crate::review::{CodeNote, CodeTarget};
use crate::textbox::{Edit, TextBox};
use crate::{agent, config, diffedit, popover};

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
}

type Receiver<T> = mpsc::Receiver<Result<T>>;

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
    query: String,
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
    task: Option<(&'static str, Receiver<Task>)>,
    foreground: Option<Foreground>,
    quit: bool,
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
            foreground: None,
            quit: false,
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
        self.status = Some(Arc::new(page.status));
        self.revisions = page.revisions.map_err(|e| e.to_string());
        self.items = page.items;
        self.index = page.index;
        self.handoff = page.handoff;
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
        if let Some((_, rx)) = &self.task
            && let Some(done) = poll(rx)
        {
            self.task = None;
            self.refresh(true);
            match done {
                Err(error) => self.error(error),
                Ok(Task::Staged(message)) => {
                    if let Some(message) = message
                        && self.session.commit.trim().is_empty()
                    {
                        self.session.commit = message;
                    }
                    self.toast("Staging area updated");
                    if self.tab == Tab::Groups {
                        self.switch(Tab::Changes);
                    }
                }
                Ok(Task::Reviewed(round, to)) => {
                    self.session.round = Some(round);
                    if let Some(who) = to {
                        self.session.notes.clear();
                        self.toast(format!("Sent review to {who}   ·   Checkpoint saved"));
                    } else {
                        self.toast("Checkpoint saved for this session");
                    }
                }
                Ok(Task::Sent(who)) => self.toast(format!("Sent to {who}")),
                Ok(Task::Recipient(message, recipient)) => {
                    let text = format!("Send to {}?\n\n{}", recipient.describe(), message.text);
                    self.confirm(Confirm::Send(message, recipient), text);
                }
                Ok(Task::Resolved) => {
                    self.toast("Result staged. Check remaining conflicts before continuing.")
                }
            }
            redraw = true;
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
        if self.reading.is_none()
            && (self.requested.is_some()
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
                        )
                        .map(Box::new),
                    ))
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
        name: &'static str,
        work: impl FnOnce(Checkout) -> Result<Task> + Send + 'static,
    ) {
        let repo = self.repo.clone();
        self.task = Some((name, worker(move || work(repo))));
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }
    fn error(&mut self, error: Failed) {
        self.report("Check the worktree", &error.to_string());
    }
    fn report(&mut self, title: &str, text: &str) {
        self.dialog = Some(Dialog::Report(title.to_owned(), text.to_owned(), 0));
    }
    fn confirm(&mut self, action: Confirm, text: String) {
        self.dialog = Some(Dialog::Confirm(action, text, 0));
    }

    fn switch(&mut self, tab: Tab) {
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
            self.refresh(true);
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
            Some(Item::Tree(tree)) => {
                let other = tree.open(&self.repo)?;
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

    fn stage(&mut self) -> Result<()> {
        if let Some(Source::Group(group)) = &self.body.source {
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
        let live = self.live()?.clone();
        let unit = if self.focus == Focus::List {
            Unit::File
        } else if self.pane.selecting() {
            Unit::Lines(self.pane.selected_rows())
        } else if let Some((index, _)) = self.pane.hunk() {
            Unit::Hunk(index)
        } else {
            return fail(
                "Move onto a hunk or select changed lines. Switch to the list for a whole-file action.",
            );
        };
        self.begin("Updating index", move |repo| {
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
        if target.path() != path {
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
                self.begin("Looking for the agent", move |_| {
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
        let description = plan.description();
        self.confirm(Confirm::Git(plan), description);
        Ok(())
    }

    fn confirmed(&mut self, action: Confirm) -> Result<()> {
        match action {
            Confirm::Quit => self.quit = true,
            Confirm::Clear => self.session.notes.clear(),
            Confirm::Git(plan) => self.foreground = Some(Foreground::Operation(plan)),
            Confirm::Resolve(live) => self.begin("Checking conflict result", move |repo| {
                gitops::resolve(&repo, &live)?;
                Ok(Task::Resolved)
            }),
            Confirm::Group => {
                let Some(Source::Group(selection)) = self.body.source.take() else {
                    return Err(Failed::Stale("The proposal"));
                };
                self.begin("Staging proposal", move |repo| {
                    let _lock = repo.write_lock()?;
                    selection.stage(&repo)?;
                    Ok(Task::Staged(Some(selection.group.message)))
                });
            }
            Confirm::Send(message, target) => {
                self.session.destination = Some(target.pane.clone());
                self.begin("Sending to agent", move |repo| {
                    if let Some(live) = message.source { live.verify(&repo)?; }
                    if let Some(round) = &message.round {
                        let status = repo.check(&round.basis)?;
                        if !round.changed(&repo, &status)?.is_empty() {
                            return Err(Failed::Stale("The reviewed files"));
                        }
                    }
                    let fresh = agent::Agent::review_target(Some(&target.pane)).map_err(Failed::Message)?;
                    if target.command != fresh.command || target.pane != fresh.pane {
                        return fail("The agent pane changed. Check the destination and send again.");
                    }
                    agent::deliver_to_pane(&target.pane, &message.text)
                        .map_err(|_|Failed::Message(format!("Couldn't confirm delivery to {}. Your review drafts are saved in this session. Check the pane or copy the review.", target.describe())))?;
                    let who = target.describe();
                    Ok(if let Some(round) = message.round { Task::Reviewed(round,Some(who)) } else {Task::Sent(who)})
                });
            }
        }
        Ok(())
    }

    fn navigate(&mut self, action: A) {
        use A::*;
        let down = matches!(action, Down | HalfDown | PageDown | Last | Space);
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
                } else if self.focus == Focus::Patch {
                    self.focus = Focus::List;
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
                self.begin("Saving checkpoint", move |repo| {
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
            Space if self.focus == Focus::List => self.stage()?,
            Down | Up | First | Last | PageDown | PageUp | HalfDown | HalfUp | Space => {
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
            Select if self.body.stats.is_some() => {
                self.focus = Focus::Patch;
                self.pane.select();
            }
            Select => {}
            Stage => self.stage()?,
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
                let text = self.review()?.feedback();
                let encoded = base64::engine::general_purpose::STANDARD.encode(text);
                write!(io::stdout(), "\x1b]52;c;{encoded}\x07")
                    .and_then(|_| io::stdout().flush())
                    .map_err(|e| {
                        Failed::Message(format!("Couldn't copy to the terminal clipboard ({e})."))
                    })?;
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
            NewBranch | NewTree | Stash => {
                self.dialog = Some(Dialog::Prompt(Input::Git(action), TextBox::default()))
            }
            PullRequests => {
                let mut cmd = Command::new(
                    std::env::current_exe().map_err(|e| Failed::Message(e.to_string()))?,
                );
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
            Undo | Switch | Apply | Pop | Drop | Fetch | Pull | PullRebase | Push | Merge
            | Pick | Revert | Rebase | Interactive | Continue | Abort => self.plan(action, "")?,
        }
        Ok(())
    }

    fn menu(&self, search: &Search) -> Vec<A> {
        let query = search.query.to_lowercase();
        A::TABLE
            .iter()
            .filter(|(name, action, _)| {
                let row = format!(
                    "{name} {} {}",
                    action.description(),
                    self.keys.label(*action)
                )
                .to_lowercase();
                query.split_whitespace().all(|word| row.contains(word))
            })
            .map(|(_, action, _)| *action)
            .collect()
    }

    fn find(&self, search: &Search) -> Vec<usize> {
        let query = search.query.to_lowercase();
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
                    if let Some(&action) = self.menu(&search).get(search.selected) {
                        return self.action(action);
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
            self.refresh(true);
            self.toast("Commit preview closed. Draft retained.");
            return;
        }
        if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
            composer.editing = !composer.editing;
        } else if key.kind == KeyEventKind::Press
            && self.keys.actions_while_typing(&key).contains(&A::Commit)
        {
            if composer.input.text().trim().is_empty() {
                self.toast("Enter a commit message first");
            } else {
                self.session.save(&composer);
                self.foreground = Some(Foreground::Commit(composer));
                return;
            }
        } else if matches!(key.code, KeyCode::PageDown | KeyCode::PageUp) {
            self.pane.page(key.code == KeyCode::PageDown, false);
        } else if composer.editing {
            if composer.input.key(&key) == Edit::Save {
                composer.input.insert("\n");
            }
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
            Some(Dialog::Confirm(action, text, mut scroll)) => match key.code {
                KeyCode::Char('y') if pressed && key.modifiers.is_empty() => {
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
            Some(Dialog::Actual(text)) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.refresh(true),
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
                if let Some(&action) = self.keys.actions(&key).first()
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
                search.query.push_str(clean.trim());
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

    fn foreground(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        operation: Foreground,
    ) -> io::Result<()> {
        execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste)?;
        terminal.show_cursor()?;
        ratatui::try_restore()?;
        let result = match operation {
            Foreground::Run(mut command) => run_command(&mut command).map(|()| None),
            Foreground::Operation(plan) => plan
                .execute(&self.repo)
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
        self.refresh(true);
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
        SetTitle("leaf git")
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
    let result = setup().and_then(|()| app.event_loop(&mut terminal));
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
            standard.contains("Unstaged")
                && standard.contains("edited")
                && standard.contains("q quit"),
            "{standard}"
        );
        assert!(
            wide.contains("Unstaged") && wide.contains("Next commit") && wide.contains("edited"),
            "{wide}"
        );
        let narrow = screen(&mut app, 48, 17);
        assert!(
            narrow.contains("Next commit") && !narrow.contains("edited"),
            "{narrow}"
        );
        press(&mut app, KeyCode::Tab);
        let narrow = screen(&mut app, 48, 17);
        assert!(
            narrow.contains("edited") && narrow.contains("stage hunk"),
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
        let commit = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
        app.key(commit).unwrap();
        app.paste("Keep retry bounded".into());
        let rendered = screen(&mut app, 105, 22);
        assert!(
            rendered.contains("1 staged")
                && rendered.contains("1 left out")
                && rendered.contains("Keep retry bounded"),
            "{rendered}"
        );
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.session.commit, "Keep retry bounded");
        app.key(commit).unwrap();
        app.key(commit).unwrap();
        let Some(Foreground::Commit(composer)) = app.foreground.take() else {
            panic!("no commit request")
        };
        f.file("config", "later");
        f.git(&["add", "config"]);
        assert!(matches!(
            composer.preview.commit(&app.repo, &composer.input.text()),
            Err(Failed::Stale(_))
        ));
        assert_eq!(app.session.commit, "Keep retry bounded");
        assert_eq!(f.git(&["log", "-1", "--format=%s"]), "Base");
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
