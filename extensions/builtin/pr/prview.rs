//! `leaf pr`: the open pull requests and issues that concern you, and a pull
//! request read in full.
//!
//! The list has two tabs, Pull requests and Issues, each one list newest
//! first, its rows colored by whose they are and where. It shows the last
//! run's answers at once and refreshes behind them;
//! the row under the cursor is read ahead, so opening it is instant. A pull
//! request has a Summary (status, branch, reviewers, checks that need you,
//! the description with its images and videos) and a Timeline (commits,
//! comments, reviews); Comments holds the comments and reviews alone, to pick
//! and reply to; Code hands the diff, fetched once per head commit, to the
//! reviewer; Checks lists every check by workflow, shows a failed job's log,
//! and runs failed jobs again. Visible lists and pages refresh every ten seconds.
//! An issue has the same Summary, Timeline and Comments tabs. Text drags to
//! select and is copied when let go. It can be merged, closed, reopened,
//! marked ready, approved and commented on.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Write as _};
use std::sync::LazyLock;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use base64::Engine;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use dither_ratatui::dither_core::Field;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::art;
use crate::config::KeysConfig;
use crate::diff;
use crate::diffview::Leave;
use crate::github::Forge;
use crate::gitlab::joblog;
use crate::gitlab::pipeline::{self, Head, Jobs, PipelineJobs};
use crate::keymap::Keymap;
use crate::look::Look;
use crate::mermaid;
use crate::news::News;
use crate::popover::{self, Edit};
use crate::pr::{
    self, Action, CheckStatus, Checkout, CloseReason, Detail, Ended, Ending, Entry, EventKind,
    Kind, Mergeability, PrRef, Relation, SearchResults, Source, State, Status, Verdict,
};
use crate::prkeys::{PrAction, PrListAction};
use crate::prmedia::{self, Gallery, Shown};
use crate::prstatus;
use crate::render::{self, DIM, Figure, MarkdownColors};
use crate::textbox::TextBox;
use crate::usage;
use crate::video::PlayFailed;
use crate::windowtitle::window_title;

const GREEN: Color = Color::Indexed(2);
const RED: Color = Color::Indexed(1);
const YELLOW: Color = Color::Indexed(3);
const PURPLE: Color = Color::Indexed(5);
const BLUE: Color = Color::Indexed(4);
/// Width of the label column in the summary.
const LABEL: usize = 11;
/// The widest the page gets; past this, lines are too long to read comfortably.
const PAGE_WIDTH: u16 = 96;
/// Rows a timeline comment shows before it's cut short, until `e` expands them.
const EXCERPT: usize = 12;
/// How many rows one wheel notch moves.
const WHEEL_ROWS: usize = 3;
/// A pull request read this recently isn't asked for again on opening.
const FRESH: Duration = Duration::from_secs(30);
/// How long the list's selection rests before that pull request is fetched.
const SETTLE: Duration = Duration::from_millis(150);
/// Beside a picked comment's time, when there's room.
const REPLY_HINT: &str = "enter replies";
/// The list's note while an `R` is still being answered.
const RELOADING: &str = "Already reloading";
/// How often the visible list or detail is read again.
const POLL: Duration = Duration::from_secs(10);
/// How often a running job's steps are read again while they're shown.
const JOB_POLL: Duration = Duration::from_secs(5);
/// How long a forge is left alone when it asks for longer than the clock can
/// count.
const ENDLESS_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// What a footer offers: the keys, as `[keys.pr]` binds them, and what they do.
type Offer = (String, &'static str);

/// The footers' keys, each in the order they're dropped to fit.
struct Footers<'a>(&'a Keymap<PrAction>);

impl Footers<'_> {
    fn of(&self, action: PrAction) -> String {
        self.0.first(action)
    }

    fn tabs(&self) -> String {
        format!(
            "{}{}",
            self.0.arrow(PrAction::LeftTab),
            self.0.arrow(PrAction::RightTab)
        )
    }

    fn pick(&self) -> String {
        format!(
            "{}{}",
            self.0.arrow(PrAction::Up),
            self.0.arrow(PrAction::Down)
        )
    }

    fn read_only(&self) -> Vec<Offer> {
        vec![
            (self.tabs(), "tabs"),
            (self.of(PrAction::Open), "browser"),
            (self.of(PrAction::Help), "keys"),
            (self.of(PrAction::Quit), "back"),
        ]
    }

    /// `log` is whether the picked job has a log to read, and `page` whether
    /// it has a page to open.
    fn pipeline(&self, log: bool, page: bool) -> Vec<Offer> {
        let mut offers = vec![(self.tabs(), "tabs"), (self.pick(), "pick")];
        if log {
            offers.push((self.of(PrAction::OpenLog), "log"));
        }
        if page {
            offers.push((self.of(PrAction::OpenCheck), "open"));
        }
        offers.push((self.of(PrAction::Help), "keys"));
        offers.push((self.of(PrAction::Quit), "back"));
        offers
    }

    fn fold(&self, open: bool) -> Vec<Offer> {
        vec![
            (self.tabs(), "tabs"),
            (self.pick(), "pick"),
            (
                self.of(PrAction::OpenLog),
                if open { "close" } else { "open" },
            ),
            (self.of(PrAction::Expand), "all"),
            (self.of(PrAction::Help), "keys"),
            (self.of(PrAction::Quit), "back"),
        ]
    }

    fn issue(&self) -> Vec<Offer> {
        vec![
            (self.tabs(), "tabs"),
            (self.of(PrAction::Comment), "comment"),
            (self.of(PrAction::NextComment), "reply"),
            (self.of(PrAction::Close), "close"),
            (self.of(PrAction::Open), "browser"),
            (self.of(PrAction::Help), "keys"),
            (self.of(PrAction::Quit), "back"),
        ]
    }

    fn pull(&self) -> Vec<Offer> {
        vec![
            (self.tabs(), "tabs"),
            (self.of(PrAction::Merge), "merge"),
            (self.of(PrAction::Comment), "comment"),
            (self.of(PrAction::Approve), "approve"),
            (self.of(PrAction::Close), "close"),
            (self.of(PrAction::Open), "browser"),
            (self.of(PrAction::Help), "keys"),
            (self.of(PrAction::Quit), "back"),
        ]
    }

    fn checks(&self) -> Vec<Offer> {
        vec![
            (self.tabs(), "tabs"),
            (self.pick(), "pick"),
            (self.of(PrAction::OpenLog), "steps and log"),
            (self.of(PrAction::Rerun), "re-run"),
            (self.of(PrAction::OpenCheck), "open"),
            (self.of(PrAction::Help), "keys"),
            (self.of(PrAction::Quit), "back"),
        ]
    }

    fn groups(&self, expanded: bool) -> Offer {
        (
            self.of(PrAction::Expand),
            if expanded {
                "close all groups"
            } else {
                "open all groups"
            },
        )
    }

    fn gitlab_log(&self, expanded: bool) -> Vec<Offer> {
        vec![
            (self.pick(), "pick"),
            (self.of(PrAction::Toggle), "open"),
            self.groups(expanded),
            (self.of(PrAction::OpenCheck), "on GitLab"),
            (self.of(PrAction::Escape), "back"),
        ]
    }

    fn log(&self, expanded: bool) -> Vec<Offer> {
        vec![
            (self.pick(), "pick"),
            self.groups(expanded),
            (self.of(PrAction::Rerun), "re-run"),
            (self.of(PrAction::OpenCheck), "on GitHub"),
            (self.of(PrAction::Escape), "back"),
        ]
    }

    fn comments(&self) -> Vec<Offer> {
        vec![
            (self.0.pair(PrAction::Down, PrAction::Up), "pick"),
            (self.of(PrAction::Reply), "reply"),
            (self.of(PrAction::Comment), "comment"),
            (self.tabs(), "tabs"),
            (self.of(PrAction::Quit), "back"),
        ]
    }

    fn focused(&self) -> Vec<Offer> {
        vec![
            (self.of(PrAction::Reply), "reply"),
            (
                format!(
                    "{} {}",
                    self.of(PrAction::PreviousComment),
                    self.of(PrAction::NextComment)
                ),
                "pick",
            ),
            (self.of(PrAction::Escape), "done"),
        ]
    }
}

/// The spinner's frame now.
fn spinner() -> char {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    SPINNER[(START.elapsed().as_millis() / 80) as usize % SPINNER.len()]
}

/// Where `leaf pr` starts.
pub enum Start {
    List,
    Item(PrRef, Kind),
}

enum Load<T, E = String> {
    Loading,
    Ready(T),
    Failed(E),
}

enum Msg {
    Searched(usize, Result<SearchResults, String>),
    /// Your GitHub login, which colors the list's rows.
    Me(String),
    Viewed(PrRef, Box<Result<Detail, String>>),
    Acted(PrRef, Kind, Result<String, String>),
    BrowserFailed(PrRef, Kind, String),
    /// The patch fetched for a head commit.
    Patched(PrRef, String, Result<String, String>),
    /// An Actions job's steps and log.
    Logged(JobKey, Result<pr::JobLog, Unread>),
    /// The jobs of a merge request's pipeline, by the pipeline's id.
    Jobs(PrRef, u64, Box<Result<PipelineJobs, String>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Summary,
    Timeline,
    /// Only the comments and reviews, each in full, to pick and reply to.
    Comments,
    /// Every check on the pull request, and a job's steps and log.
    Checks,
}

impl Tab {
    /// The page's own tabs in order; a pull request's Code tab sits between
    /// Comments and Checks.
    const ALL: [Tab; 4] = [Tab::Summary, Tab::Timeline, Tab::Comments, Tab::Checks];

    /// Whether the tab draws pictures and videos: the description's, or comments'.
    fn shows_media(self) -> bool {
        matches!(self, Tab::Summary | Tab::Timeline | Tab::Comments)
    }
}

/// Where moving one tab on or back from the shown one lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Tab(Tab),
    /// A pull request's diff, which opens in the reviewer.
    Code,
    /// Past the first or last tab, with no wrapping asked for.
    Stay,
}

/// What a click in the tab row asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabHit {
    Summary,
    Timeline,
    Comments,
    Code,
    Checks,
}

enum Mode {
    Normal,
    /// Picking how to merge.
    Merge,
    /// Picking why an issue is closed.
    Close,
    /// Picking which jobs to run again: each choice's key and action.
    Rerun(Vec<(char, Action)>),
    Confirm(Action),
    Compose {
        text: Vec<char>,
        cursor: usize,
        /// Whose comment this replies to, quoted at the top of `text`.
        reply: Option<String>,
        /// Why enter didn't send it, shown until the next key.
        refused: Option<&'static str>,
    },
    Help,
}

enum Fetch {
    /// Not asked yet this run: the done searches wait until they're shown.
    Idle,
    Loading,
    Done,
    Failed(String),
}

/// One search behind the list: what it found last, and whether it's asking again.
struct Slot {
    source: Source,
    status: Status,
    results: Option<SearchResults>,
    fetch: Fetch,
    background: bool,
}

/// Whose rows the list shows: everything that concerns you, or only those
/// assigned to you.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    All,
    Assigned,
}

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Scope::All => "All",
            Scope::Assigned => "Assigned",
        }
    }

    fn other(self) -> Scope {
        match self {
            Scope::All => Scope::Assigned,
            Scope::Assigned => Scope::All,
        }
    }

    fn holds(self, source: &Source) -> bool {
        match self {
            Scope::All => true,
            Scope::Assigned => matches!(
                source,
                Source::Assigned(_)
                    | Source::GitLab {
                        search: crate::gitlab::Search::Assigned,
                        ..
                    }
            ),
        }
    }
}

/// What a click in the list's tab row asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListHit {
    Kind(Kind),
    Status(Status),
    Scope(Scope),
}

struct List {
    /// The tab shown.
    kind: Kind,
    /// Open rows, or merged and closed ones.
    status: Status,
    /// Everything, or only what's assigned to you.
    scope: Scope,
    slots: Vec<Slot>,
    /// Your login, once known; until then rows aren't colored.
    me: Option<String>,
    /// Where each tab's and switch's label was drawn, for clicks.
    tab_hits: Vec<(Rect, ListHit)>,
    typed: TextBox,
    selected: usize,
    /// The selected pull request and when it was picked, to fetch it once it rests there.
    resting: Option<(PrRef, Instant)>,
    /// Where each row was drawn, for clicks: its screen rows and its index.
    hits: Vec<(u16, u16, usize)>,
    /// The pull request a press on the picked row landed on, which opens on
    /// release unless the mouse was dragged or the list changed under it.
    pressed: Option<PrRef>,
    /// What ctrl+y or a drag copied, shown in the footer until the next key.
    note: Option<String>,
    /// The rows' lines as drawn last, and where, so a drag can select their text.
    shown: Vec<Line<'static>>,
    shown_area: Rect,
    /// Text dragged over in `shown`.
    selection: Option<Selection>,
    dragging: bool,
    polled: Instant,
    pending: Vec<(usize, SearchResults)>,
}

impl List {
    /// The searches behind a tab, for the shown status and scope.
    fn slots_of(&self, kind: Kind) -> impl Iterator<Item = &Slot> {
        let (status, scope) = (self.status, self.scope);
        self.slots.iter().filter(move |s| {
            s.source.kind() == kind && s.status == status && scope.holds(&s.source)
        })
    }

    /// Everything a tab found for the shown status, each once, newest first.
    fn all(&self, kind: Kind) -> Vec<Entry> {
        pr::merge(
            self.slots_of(kind)
                .filter_map(|s| Some(s.results.as_ref()?.entries.clone())),
        )
    }

    /// The shown tab's rows that match the filter.
    fn entries(&self) -> Vec<Entry> {
        let filter = self.typed.text().to_lowercase();
        self.all(self.kind)
            .into_iter()
            .filter(|e| {
                filter.is_empty()
                    || e.title.to_lowercase().contains(&filter)
                    || e.pr.label().to_lowercase().contains(&filter)
                    || e.author.to_lowercase().contains(&filter)
            })
            .collect()
    }

    fn picked(&self) -> Option<PrRef> {
        self.entries().into_iter().nth(self.selected).map(|e| e.pr)
    }

    fn count(&self) -> usize {
        self.entries().len()
    }

    fn relation(&self, entry: &Entry) -> Relation {
        self.me
            .as_deref()
            .map_or(Relation::Other, |me| Relation::of(entry, me))
    }

    fn show(&mut self, kind: Kind) {
        if self.kind != kind {
            self.kind = kind;
            self.reset_pick();
        }
    }

    /// Switches between open rows and done ones, keeping the tab.
    fn show_status(&mut self, status: Status) {
        if self.status != status {
            self.status = status;
            self.reset_pick();
        }
    }

    /// The tabs with a search behind them. GitLab's list has no issues.
    fn kinds(&self) -> Vec<Kind> {
        [Kind::Pull, Kind::Issue]
            .into_iter()
            .filter(|kind| self.slots.iter().any(|slot| slot.source.kind() == *kind))
            .collect()
    }

    fn title(&self, kind: Kind) -> &'static str {
        match (kind, self.slots.first()) {
            (Kind::Pull, Some(slot)) => slot.source.forge().pulls_title(),
            _ => kind.title(),
        }
    }

    fn has_scope_switch(&self) -> bool {
        !self
            .slots
            .iter()
            .any(|slot| matches!(slot.source, Source::ForgejoRepo { .. }))
    }

    /// Switches between everything and what's assigned to you.
    fn show_scope(&mut self, scope: Scope) {
        if self.has_scope_switch() && self.scope != scope {
            self.scope = scope;
            self.reset_pick();
        }
    }

    fn reset_pick(&mut self) {
        self.selected = 0;
        self.resting = None;
        self.pressed = None;
        self.selection = None;
    }

    fn loading(&self) -> bool {
        self.slots_of(self.kind)
            .any(|s| matches!(s.fetch, Fetch::Loading))
    }

    fn reload(&mut self, shown_only: bool) -> Vec<(usize, Source, Status)> {
        self.polled = Instant::now();
        self.slots
            .iter_mut()
            .enumerate()
            .filter(|(_, slot)| {
                if shown_only {
                    slot.status == self.status && slot.source.kind() == self.kind
                } else {
                    slot.status == self.status || !matches!(slot.fetch, Fetch::Idle)
                }
            })
            .map(|(index, slot)| {
                slot.fetch = Fetch::Loading;
                slot.background = shown_only;
                (index, slot.source.clone(), slot.status)
            })
            .collect()
    }

    fn poll(&mut self) -> Vec<(usize, Source, Status)> {
        if self.dragging || self.selection.is_some() || !self.typed.is_empty() {
            return Vec::new();
        }
        for (index, results) in std::mem::take(&mut self.pending) {
            self.replace_results(index, results);
        }
        // Every search `reload(true)` starts, whatever the scope shows, so a
        // slow one outside it isn't started again while it's still out.
        let (kind, status) = (self.kind, self.status);
        let in_flight = self.slots.iter().any(|s| {
            s.source.kind() == kind && s.status == status && matches!(s.fetch, Fetch::Loading)
        });
        if self.polled.elapsed() < POLL || in_flight {
            return Vec::new();
        }
        self.reload(true)
    }

    fn searched(&mut self, index: usize, result: Result<SearchResults, String>) {
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };
        match result {
            Ok(results) => {
                slot.fetch = Fetch::Done;
                self.pending.retain(|(at, _)| *at != index);
                if self.dragging
                    || self.selection.is_some()
                    || (slot.background && !self.typed.is_empty())
                {
                    self.pending.push((index, results));
                } else {
                    self.replace_results(index, results);
                }
            }
            Err(error) => slot.fetch = Fetch::Failed(error),
        }
        if !self
            .slots
            .iter()
            .any(|slot| matches!(slot.fetch, Fetch::Loading))
            && self.note.as_deref() == Some(RELOADING)
        {
            self.note = None;
        }
    }

    fn replace_results(&mut self, index: usize, results: SearchResults) {
        let picked = self.picked();
        if let Some(slot) = self.slots.get_mut(index) {
            slot.results = Some(results);
        }
        let entries = self.entries();
        self.selected = picked
            .and_then(|pr| entries.iter().position(|entry| entry.pr == pr))
            .unwrap_or(self.selected)
            .min(entries.len().saturating_sub(1));
    }

    fn truncated(&self) -> bool {
        self.slots_of(self.kind)
            .any(|s| s.results.as_ref().is_some_and(|results| results.truncated))
    }

    fn failure(&self) -> Option<String> {
        self.slots_of(self.kind).find_map(|s| match &s.fetch {
            Fetch::Failed(e) => Some(e.clone()),
            _ => None,
        })
    }
}

/// A point in the body: its line, and the column in it.
type Point = (usize, u16);

/// Text dragged over in the body, from where the drag started to where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Selection {
    anchor: Point,
    head: Point,
}

impl Selection {
    fn ordered(self) -> (Point, Point) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// The columns selected on `line`, end exclusive.
    fn columns(self, line: usize) -> Option<(u16, u16)> {
        let (start, end) = self.ordered();
        if line < start.0 || line > end.0 {
            return None;
        }
        let from = if line == start.0 { start.1 } else { 0 };
        let to = if line == end.0 {
            end.1.saturating_add(1)
        } else {
            u16::MAX
        };
        Some((from, to))
    }

    /// The text of `lines` it covers, as drawn.
    fn text(self, lines: &[Line<'static>]) -> String {
        let out: Vec<String> = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                let (from, to) = self.columns(index)?;
                Some(columns(&plain(line), from, to).trim_end().to_owned())
            })
            .collect();
        out.join("\n").trim().to_owned()
    }
}

/// The point under a screen cell in lines drawn in `area` from `scroll` on,
/// clamped into the area.
fn point_in(area: Rect, scroll: usize, column: u16, row: u16) -> Point {
    let y = row.clamp(area.y, (area.y + area.height).saturating_sub(1)) - area.y;
    (
        scroll + y as usize,
        column.saturating_sub(area.x).min(area.width),
    )
}

/// What a body was laid out for: width, tab, expanded, media generation, a
/// stamp for the Checks tab, and the Markdown colors.
type BodyKey = (u16, Tab, bool, u64, u64, MarkdownColors);

/// A tab's lines, and the figures drawn over them.
struct Body {
    lines: Vec<Line<'static>>,
    figures: Vec<Figure>,
}

struct Page {
    pr: PrRef,
    kind: Kind,
    detail: Load<Detail>,
    pending: Option<Detail>,
    tab: Tab,
    /// The timeline event picked to reply to, by its index.
    focus: Option<usize>,
    /// The timeline's first line of each event, as laid out last.
    starts: Vec<usize>,
    /// Scroll the picked event into view on the next draw.
    reveal: bool,
    scroll: usize,
    mode: Mode,
    /// What the footer says until the next key.
    toast: Option<String>,
    /// An action on its way to GitHub.
    busy: Option<String>,
    /// Waiting for the diff, to open the reviewer when it lands.
    code: bool,
    expanded: bool,
    selection: Option<Selection>,
    dragging: bool,
    cache: Option<(BodyKey, Body)>,
    /// Where the body was drawn last, for the mouse.
    body_area: Rect,
    /// The pinned header's lines and where they were drawn: selectable
    /// too, as the lines before the body's.
    header: Vec<Line<'static>>,
    header_area: Rect,
    tab_hits: Vec<(Rect, TabHit)>,
    /// Where the header shows the pull request's number; a click copies it.
    number_hit: Option<Rect>,
    /// The row picked on the Checks tab, in the order it lists them.
    check: usize,
    /// The stages whose fold is open on the Checks tab.
    opened: HashSet<String>,
    /// Scroll the picked check, or the log's last error, into view on the next draw.
    follow: bool,
    /// The body line the Checks tab drew each row on, and the row's index.
    check_rows: Vec<(usize, usize)>,
    /// The row that was picked when `check_rows` was drawn.
    drawn_check: usize,
    /// The Actions job whose steps and log the Checks tab shows instead of the list.
    log: Option<u64>,
    /// The check whose log is open, once the list no longer has its run.
    left: Option<pr::Check>,
    /// What was picked before the list emptied, which a new GitLab pipeline's
    /// does until its jobs are read.
    sought: Option<Picked>,
    /// The step or group picked in the job, and those opened.
    pick: Fold,
    open_steps: HashSet<usize>,
    open_groups: HashSet<(usize, usize)>,
    /// Whether the job's failed or running step was opened once it arrived.
    log_init: bool,
    /// Scroll to the opened step's last error on the next draw.
    jump: bool,
    /// The body line each step's and shown group's header is on, and the
    /// line of each step's last error.
    fold_rows: Vec<(usize, Fold)>,
    step_errors: HashMap<usize, usize>,
    /// The body line each line of the log starts on, with its step and number.
    numbered: Vec<(usize, usize, usize)>,
    /// The step and number of a line to scroll to on the next draw, and how
    /// far below the top it goes.
    place: Option<(usize, usize, usize)>,
    /// How far the tab scrolled when it was drawn last. There or past it is
    /// the end.
    end: usize,
    /// When the shown job was last read.
    log_polled: Instant,
    /// When the page last asked again, including failed attempts.
    polled: Instant,
}

impl Page {
    fn new(pr: PrRef, kind: Kind, detail: Load<Detail>) -> Self {
        Page {
            pr,
            kind,
            detail,
            pending: None,
            tab: Tab::Summary,
            focus: None,
            starts: Vec::new(),
            reveal: false,
            scroll: 0,
            mode: Mode::Normal,
            toast: None,
            busy: None,
            code: false,
            expanded: false,
            selection: None,
            dragging: false,
            cache: None,
            body_area: Rect::default(),
            header: Vec::new(),
            header_area: Rect::default(),
            tab_hits: Vec::new(),
            number_hit: None,
            check: 0,
            opened: HashSet::new(),
            follow: false,
            check_rows: Vec::new(),
            drawn_check: 0,
            log: None,
            left: None,
            sought: None,
            pick: Fold::Step(0),
            open_steps: HashSet::new(),
            open_groups: HashSet::new(),
            log_init: false,
            jump: false,
            fold_rows: Vec::new(),
            step_errors: HashMap::new(),
            numbered: Vec::new(),
            place: None,
            end: usize::MAX,
            log_polled: Instant::now(),
            polled: Instant::now(),
        }
    }

    fn show(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.scroll = 0;
            // Not known until it's drawn.
            self.end = usize::MAX;
            self.selection = None;
            self.cache = None;
            self.follow = true;
        }
        // Comments opens on a comment picked, so enter replies at once.
        // With none to pick, the tab says so itself, so no toast.
        if tab == Tab::Comments && self.focus.is_none() {
            let toast = self.toast.take();
            self.pick(1);
            self.toast = toast;
        }
    }

    /// The tab `step` places on (1) or back (-1) from the shown one. A pull
    /// request's Code tab comes between Comments and Checks; `wrap` goes round
    /// past the ends, as tab and shift-tab do.
    fn step(&self, step: isize, wrap: bool) -> Step {
        let mut places: Vec<Step> = Tab::ALL.iter().map(|tab| Step::Tab(*tab)).collect();
        match self.kind {
            // Code sits between Comments and Checks.
            Kind::Pull => places.insert(3, Step::Code),
            // An issue has no Code or Checks tab.
            Kind::Issue => places.truncate(3),
        }
        let at = places
            .iter()
            .position(|place| *place == Step::Tab(self.tab))
            .unwrap_or(0) as isize;
        let count = places.len() as isize;
        let next = at + step;
        let next = if wrap {
            next.rem_euclid(count)
        } else if (0..count).contains(&next) {
            next
        } else {
            return Step::Stay;
        };
        places[next as usize]
    }

    /// The link to this pull request or issue.
    fn url(&self) -> String {
        match self.kind {
            Kind::Pull => self.pr.url(),
            Kind::Issue => self.pr.issue_url(),
        }
    }

    /// Picks the next (`step` 1) or previous (-1) comment on the timeline to reply to.
    fn pick(&mut self, step: isize) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let replyable: Vec<usize> = detail
            .timeline
            .iter()
            .enumerate()
            .filter(|(_, e)| quoted(e).is_some())
            .map(|(i, _)| i)
            .collect();
        let next = match (self.focus, step > 0) {
            (None, true) => replyable.first(),
            (None, false) => replyable.last(),
            (Some(at), true) => replyable.iter().find(|i| **i > at).or(replyable.last()),
            (Some(at), false) => replyable
                .iter()
                .rev()
                .find(|i| **i < at)
                .or(replyable.first()),
        };
        if let Some(&next) = next {
            if self.tab != Tab::Comments {
                self.show(Tab::Timeline);
            }
            self.focus = Some(next);
            self.reveal = true;
            self.cache = None;
        } else if detail.inline_comments == pr::InlineComments::Complete {
            let note = if self.pr.read_only() {
                "No comments yet"
            } else {
                "No comments to reply to yet"
            };
            self.toast = Some(note.to_owned());
        }
    }

    /// The composer, holding the picked comment quoted.
    fn reply(&mut self) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        let Some(event) = self.focus.and_then(|i| detail.timeline.get(i)) else {
            self.toast = Some("Press ] or [ to pick a comment first".to_owned());
            return;
        };
        let Some(quote) = quoted(event) else { return };
        let text: Vec<char> = quote.chars().collect();
        self.mode = Mode::Compose {
            cursor: text.len(),
            text,
            reply: Some(event.actor.clone()),
            refused: None,
        };
    }

    fn refreshable(&self) -> bool {
        matches!(self.mode, Mode::Normal)
            && self.selection.is_none()
            && !self.dragging
            && self.busy.is_none()
    }

    /// Shows the pull request read again, and returns the job to read when
    /// the open log's check now runs as another job.
    fn refreshed(&mut self, detail: Detail) -> Option<u64> {
        if matches!(self.detail, Load::Ready(_)) && !self.refreshable() {
            self.pending = Some(detail);
            return None;
        }
        self.pending = None;
        let focus = match &self.detail {
            Load::Ready(old) => self.focus.and_then(|at| {
                let event = old.timeline.get(at)?;
                (old.timeline
                    .iter()
                    .filter(|other| event.same_identity(other))
                    .count()
                    == 1)
                    .then_some(event)
            }),
            _ => None,
        };
        let focus = focus.and_then(|event| {
            let mut matches = detail
                .timeline
                .iter()
                .enumerate()
                .filter(|(_, next)| event.same_identity(next));
            let (at, _) = matches.next()?;
            matches.next().is_none().then_some(at)
        });
        if focus != self.focus {
            self.reveal = focus.is_some();
        }
        self.focus = focus;
        let open = self.log.and_then(|_| self.log_check().cloned());
        let same = open
            .as_ref()
            .and_then(|open| next_job(&detail.checks, open));
        // A refresh can reorder the checks; the picked one stays picked.
        let listed = self.picked();
        let returns = open.is_some() || listed.is_none();
        let picked = match open.clone() {
            Some(open) => Some(Picked::Check(Box::new(open))),
            None => listed.or_else(|| self.sought.take()),
        };
        // A fold that has the open log's check opens, or the one with its name
        // in a new run, so leaving the log is back at it. So does the fold of a
        // check that was picked before the list emptied.
        if returns
            && let Some(Picked::Check(check)) = &picked
            && let Some(index) = find_check(&detail.checks, check)
            && !list_rows(&detail.checks, &self.opened).contains(&Row::Check(index))
        {
            self.opened.insert(detail.checks[index].workflow.clone());
        }
        let found = picked
            .as_ref()
            .and_then(|picked| find_row(&detail.checks, &self.opened, picked));
        self.sought = picked.filter(|_| detail.checks.is_empty());
        if let Some(at) = found {
            // Moved out of view, it comes back, unless you had scrolled away.
            // An empty list had nothing in view.
            let emptied = self.log.is_none() && returns;
            self.follow |= emptied || at != self.check && self.pick_in_view();
            self.check = at;
        }
        let job = same.and_then(|index| detail.checks[index].job_id);
        self.detail = Load::Ready(detail);
        self.cache = None;
        let shown = self.log?;
        // The status and the log describe the same run of the job. When a push
        // starts another, the log stays as it is until the reader leaves it.
        if job.is_none() {
            self.left = open;
            return None;
        }
        self.left = None;
        if job == Some(shown) {
            return None;
        }
        self.log = job;
        self.log_init = false;
        self.open_steps.clear();
        self.open_groups.clear();
        self.pick = Fold::Step(0);
        self.scroll = 0;
        self.follow = true;
        job
    }

    /// Whether the row picked when the Checks list was last drawn is in view.
    fn pick_in_view(&self) -> bool {
        let shown = self.scroll..self.scroll.saturating_add(self.body_area.height as usize);
        self.tab == Tab::Checks
            && self.log.is_none()
            && self
                .check_rows
                .iter()
                .any(|(line, row)| *row == self.drawn_check && shown.contains(line))
    }

    /// Keeps the reader's place in a log that grew. At its end, that's the new
    /// end, and what runs or failed since opens: its step, and the group in it.
    fn follow_log(&mut self, before: &pr::JobLog, log: &pr::JobLog) {
        if before.done || !self.log_init {
            return;
        }
        if self.scroll < self.end {
            // Its oldest lines can go, which moves the rest up.
            self.place = self
                .numbered
                .iter()
                .find(|(row, ..)| *row >= self.scroll)
                .map(|&(row, step, number)| (step, number, row - self.scroll));
            return;
        }
        let (steps_before, groups_before, _) = job_opening(before);
        let (steps, groups, _) = job_opening(log);
        self.open_steps.extend(steps.difference(&steps_before));
        // With `e` on, every group is open already; one in the set would close.
        if !self.expanded {
            self.open_groups.extend(groups.difference(&groups_before));
        }
        self.scroll = usize::MAX;
    }

    /// Opens a step or group, or closes it.
    fn toggle(&mut self, fold: Fold) {
        match fold {
            Fold::Step(step) => {
                if !self.open_steps.remove(&step) {
                    self.open_steps.insert(step);
                }
            }
            Fold::Group(step, group) => {
                if !self.open_groups.remove(&(step, group)) {
                    self.open_groups.insert((step, group));
                }
            }
        }
    }

    /// The job whose log is shown, as `Logs` keeps it.
    fn log_key(&self) -> Option<JobKey> {
        Some((self.pr.host.clone(), self.log?))
    }

    /// The rows the Checks tab lists.
    fn rows(&self) -> Vec<Row> {
        match &self.detail {
            Load::Ready(detail) => list_rows(&detail.checks, &self.opened),
            _ => Vec::new(),
        }
    }

    fn picked_row(&self) -> Option<Row> {
        self.rows().into_iter().nth(self.check)
    }

    /// The check whose log is open, or that `enter` would open.
    fn log_check(&self) -> Option<&pr::Check> {
        self.left.as_ref().or_else(|| self.picked_check())
    }

    /// The check picked on the Checks tab, or `None` on a fold.
    fn picked_check(&self) -> Option<&pr::Check> {
        let (Load::Ready(detail), Some(Row::Check(index))) = (&self.detail, self.picked_row())
        else {
            return None;
        };
        detail.checks.get(index)
    }

    fn picked(&self) -> Option<Picked> {
        Some(match self.picked_row()? {
            Row::Check(_) => Picked::Check(Box::new(self.picked_check()?.clone())),
            Row::Rest(stage) => Picked::Rest(stage),
        })
    }

    /// Opens a stage's fold, or closes it.
    fn toggle_rest(&mut self, stage: String) {
        // The lines under a selection move.
        self.selection = None;
        if !self.opened.remove(&stage) {
            self.opened.insert(stage);
        }
    }

    /// Opens every fold, or closes them all when all are open. False when the
    /// list has none.
    fn toggle_every_rest(&mut self) -> bool {
        let picked = self.picked();
        let Load::Ready(detail) = &self.detail else {
            return false;
        };
        let folds: Vec<String> = stages(&detail.checks, &self.opened)
            .into_iter()
            .filter(|stage| !stage.rest().is_empty())
            .map(|stage| stage.name)
            .collect();
        if folds.is_empty() {
            return false;
        }
        self.selection = None;
        if folds.iter().all(|stage| self.opened.contains(stage)) {
            self.opened.clear();
        } else {
            self.opened.extend(folds);
        }
        if let Some(at) = picked.and_then(|p| find_row(&detail.checks, &self.opened, &p)) {
            self.check = at;
        }
        true
    }

    fn head(&self) -> String {
        match &self.detail {
            Load::Ready(detail) => detail.head_sha.clone(),
            _ => String::new(),
        }
    }

    /// The point under a screen cell in the page's lines: the header's,
    /// then the body's, which start after them. Clamped into the body below it.
    fn point(&self, column: u16, row: u16) -> Point {
        let header = self.header_area;
        if row < self.body_area.y && row >= header.y && !header.is_empty() {
            return point_in(header, 0, column, row);
        }
        let (line, col) = point_in(self.body_area, self.scroll, column, row);
        (self.header.len() + line, col)
    }

    /// The body line a page point is on, or `None` in the header.
    fn body_line(&self, point: Point) -> Option<usize> {
        point.0.checked_sub(self.header.len())
    }

    fn selected_text(&self) -> String {
        let Some(selection) = self.selection else {
            return String::new();
        };
        let body = self
            .cache
            .as_ref()
            .map_or(&[][..], |(_, body)| &body.lines[..]);
        let lines: Vec<Line<'static>> = self.header.iter().chain(body).cloned().collect();
        selection.text(&lines)
    }
}

/// A row of a job that opens and closes: a step, or a group in one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Fold {
    Step(usize),
    Group(usize, usize),
}

impl Fold {
    fn step(self) -> usize {
        match self {
            Fold::Step(step) | Fold::Group(step, _) => step,
        }
    }
}

/// A job, and where it runs: two hosts can give a job the same number.
type JobKey = (pr::Host, u64);

/// Why a job's log couldn't be read.
struct Unread {
    why: String,
    /// Whether asking again would say the same.
    last: bool,
    /// Whether to ask again without being told to, when no log is here yet.
    again: bool,
    /// Until when the forge asks to be left alone first.
    wait: Option<Instant>,
    /// How the job ended and when, if that was read.
    ended: Option<(CheckStatus, String)>,
}

/// Jobs' steps and logs.
#[derive(Default)]
struct Logs {
    jobs: HashMap<JobKey, Load<pr::JobLog, Unread>>,
    inflight: HashSet<JobKey>,
    /// Until when each host asks to be left alone.
    held: HashMap<pr::Host, Instant>,
    /// Bumped whenever a job arrives, so the Checks tab is laid out again.
    generation: u64,
}

/// Reads of GitLab pipelines' jobs, by merge request and pipeline.
#[derive(Default)]
struct JobReads {
    inflight: HashSet<(PrRef, u64)>,
    /// When the last read of each ended.
    ended: HashMap<(PrRef, u64), Instant>,
}

/// Whether to read the pipeline's jobs, when the last read ended this long
/// ago: at once the first time, and later only if they can have changed.
fn jobs_due(detail: &Detail, ended: Option<Duration>) -> bool {
    let Head::Found(pipeline) = &detail.pipeline else {
        return false;
    };
    ended.is_none_or(|ago| ago >= POLL && (pipeline.stale() || pr::any_going(&detail.checks)))
}

/// When a `wait` that a forge asks for now is over.
fn wait_ends(wait: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(wait).unwrap_or(now + ENDLESS_WAIT)
}

struct App {
    tx: Sender<Msg>,
    /// The theme and the UI setting, followed while the view is open.
    look: Look,
    /// This version's notes, up once after an update until OK.
    news: Option<News>,
    /// Time spent here, for the home screen's heat map.
    clock: usage::Clock,
    rx: Receiver<Msg>,
    here: Option<Checkout>,
    branch: Option<String>,
    /// `None` when leaf was started on one pull request; leaving it quits.
    list: Option<List>,
    page: Option<Page>,
    /// Pull requests read this run, and when.
    details: HashMap<PrRef, (Detail, Instant)>,
    /// Pull requests being read now.
    inflight: HashSet<PrRef>,
    /// Pull requests the list fetched ahead; each is tried once.
    prefetched: HashSet<PrRef>,
    /// Each pull request's patch, and the head commit it's of.
    patches: HashMap<PrRef, (String, String)>,
    patching: HashSet<PrRef>,
    logs: Logs,
    jobs: JobReads,
    gallery: Gallery,
    now: i64,
    /// The keys it answers to, as `[keys.pr_list]` and `[keys.pr]` set them.
    keys: KeysConfig,
    /// The program status record last sent to Rex, so it's sent only when it
    /// changes. `None` while there's none, or outside Rex.
    status: Option<String>,
}

/// Runs the pull request viewer until it's closed.
pub fn run(
    start: Start,
    here: Option<Checkout>,
    branch: Option<String>,
    keys: KeysConfig,
) -> io::Result<()> {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture);
        previous(info);
    }));
    let mut terminal = ratatui::init();
    let setup = execute!(io::stdout(), EnableMouseCapture, window_title("leaf pr"))
        .and_then(|()| crate::keyboard::enhance());
    // Asked once the terminal is raw, as the reader does.
    let gallery = Gallery::detect();
    let (tx, rx) = mpsc::channel();
    let mut look = Look::detect();
    let mut app = App {
        news: News::unseen(look.store().as_deref()),
        clock: usage::Clock::recording(look.store()),
        look,
        tx,
        rx,
        here,
        branch,
        list: None,
        page: None,
        details: HashMap::new(),
        inflight: HashSet::new(),
        prefetched: HashSet::new(),
        patches: HashMap::new(),
        patching: HashSet::new(),
        logs: Logs::default(),
        jobs: JobReads::default(),
        gallery,
        now: pr::now(),
        keys,
        status: None,
    };
    match start {
        Start::List => app.open_list(),
        Start::Item(pr, kind) => app.open_page(pr, kind),
    }
    let result = setup.and_then(|_| app.event_loop(&mut terminal));
    // Nothing watches the pull request once leaf quits.
    if app.status.is_some() {
        send_status(&prstatus::clearing());
    }
    let _ = app.gallery.clear();
    crate::keyboard::restore();
    let _ = execute!(io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

impl App {
    /// Shows the list from the last run's answers and asks the open searches
    /// again, all at once.
    fn open_list(&mut self) {
        let (sources, me) = match &self.here {
            Some(Checkout::Forgejo(instance, repo)) => (
                [Kind::Pull, Kind::Issue]
                    .into_iter()
                    .map(|kind| Source::ForgejoRepo {
                        instance: instance.clone(),
                        repo: repo.clone(),
                        kind,
                    })
                    .collect(),
                None,
            ),
            Some(Checkout::GitLab { host, project }) => {
                let (tx, asked) = (self.tx.clone(), host.clone());
                std::thread::spawn(move || {
                    if let Ok(Some(me)) = crate::gitlab::viewer(&asked) {
                        let _ = tx.send(Msg::Me(me));
                    }
                });
                (
                    crate::gitlab::searches(project, self.branch.as_deref())
                        .into_iter()
                        .map(|search| Source::GitLab {
                            host: host.clone(),
                            search,
                        })
                        .collect(),
                    None,
                )
            }
            here => {
                let repo = match here {
                    Some(Checkout::GitHub(repo)) => Some(repo.as_str()),
                    _ => None,
                };
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    if let Ok(me) = pr::viewer() {
                        let _ = tx.send(Msg::Me(me));
                    }
                });
                (
                    pr::sources(repo, self.branch.as_deref()),
                    pr::cached_viewer(),
                )
            }
        };
        // Every search twice over: open rows asked now, done ones shown from
        // last time and asked only once they're looked at.
        let slots: Vec<Slot> = [Status::Open, Status::Done]
            .into_iter()
            .flat_map(|status| {
                sources.iter().map(move |source| Slot {
                    results: pr::cached_search(source, status).map(SearchResults::complete),
                    source: source.clone(),
                    status,
                    fetch: Fetch::Idle,
                    background: false,
                })
            })
            .collect();
        self.list = Some(List {
            kind: Kind::Pull,
            status: Status::Open,
            scope: Scope::All,
            slots,
            me,
            tab_hits: Vec::new(),
            typed: TextBox::default(),
            selected: 0,
            resting: None,
            hits: Vec::new(),
            pressed: None,
            note: None,
            shown: Vec::new(),
            shown_area: Rect::default(),
            selection: None,
            dragging: false,
            polled: Instant::now(),
            pending: Vec::new(),
        });
        self.ask_shown();
    }

    /// Asks the searches behind the shown status that haven't been asked
    /// this run, for both tabs, so flipping tabs finds them ready.
    fn ask_shown(&mut self) {
        let Some(list) = &mut self.list else {
            return;
        };
        let status = list.status;
        let asks: Vec<(usize, Source)> = list
            .slots
            .iter_mut()
            .enumerate()
            .filter(|(_, s)| s.status == status && matches!(s.fetch, Fetch::Idle))
            .map(|(index, slot)| {
                slot.fetch = Fetch::Loading;
                (index, slot.source.clone())
            })
            .collect();
        for (index, source) in asks {
            self.search(index, &source, status);
        }
    }

    /// `tab` on the list: open rows or done ones.
    fn flip_status(&mut self) {
        if let Some(list) = &mut self.list {
            list.show_status(list.status.other());
        }
        self.ask_shown();
    }

    /// Asks search `index` again; the answer arrives as `Msg::Searched`.
    fn search(&self, index: usize, source: &Source, status: Status) {
        let (tx, asked) = (self.tx.clone(), source.clone());
        std::thread::spawn(move || {
            let result = pr::search(&asked, status).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Searched(index, result));
        });
    }

    /// `R` on the list: asks again now every search asked this run and those
    /// behind what's shown, keeping the rows shown until the answers arrive,
    /// and lets rows be read ahead afresh.
    fn reload_list(&mut self) {
        let Some(list) = &mut self.list else {
            return;
        };
        if list.slots.iter().any(|s| matches!(s.fetch, Fetch::Loading)) {
            list.note = Some(RELOADING.to_owned());
            return;
        }
        let asks = list.reload(false);
        // The tab row's spinner shows it's asking.
        self.prefetched.clear();
        for (index, source, status) in asks {
            self.search(index, &source, status);
        }
    }

    /// Opens a pull request on what's known of it, and reads it again unless that's fresh.
    fn open_page(&mut self, pr: PrRef, kind: Kind) {
        let known = self
            .details
            .get(&pr)
            .map(|(detail, at)| {
                let mut detail = detail.clone();
                // Signed upload links expire within minutes; the fresh read brings new ones.
                if at.elapsed() >= prmedia::SIGNED_LINKS_LAST {
                    detail.media.clear();
                }
                detail
            })
            .or_else(|| pr::cached_view(&pr, kind));
        let detail = match known {
            Some(detail) => {
                if kind == Kind::Pull {
                    let head = detail.head_sha.clone();
                    self.want_patch(&pr, &head);
                }
                Load::Ready(detail)
            }
            None => Load::Loading,
        };
        self.page = Some(Page::new(pr.clone(), kind, detail));
        self.fetch(pr, kind, false);
    }

    fn fetch(&mut self, pr: PrRef, kind: Kind, force: bool) {
        let fresh = self
            .details
            .get(&pr)
            .is_some_and(|(_, at)| at.elapsed() < FRESH);
        if self.inflight.contains(&pr) || (fresh && !force) {
            return;
        }
        self.inflight.insert(pr.clone());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = pr::view(&pr, kind).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Viewed(pr, Box::new(result)));
        });
    }

    /// Makes the patch at `head` ready: kept from before, read from the
    /// cache, or fetched in the background.
    fn want_patch(&mut self, pr: &PrRef, head: &str) {
        if self
            .patches
            .get(pr)
            .is_some_and(|(at, _)| head.is_empty() || at == head)
        {
            return;
        }
        if let Some(patch) = pr::cached_patch(pr, head) {
            self.patches.insert(pr.clone(), (head.to_owned(), patch));
            return;
        }
        if !self.patching.insert(pr.clone()) {
            return;
        }
        let (tx, pr, head) = (self.tx.clone(), pr.clone(), head.to_owned());
        std::thread::spawn(move || {
            let result = pr::fetch_patch(&pr, &head);
            let _ = tx.send(Msg::Patched(pr, head, result));
        });
    }

    /// Reads the selected pull request ahead once the selection rests on it.
    fn prefetch(&mut self) {
        if self.page.is_some() {
            return;
        }
        let Some(list) = &mut self.list else { return };
        let kind = list.kind;
        let Some(picked) = list.picked() else { return };
        match &list.resting {
            Some((pr, at)) if *pr == picked => {
                if at.elapsed() >= SETTLE
                    && !self.details.contains_key(&picked)
                    && self.prefetched.insert(picked.clone())
                {
                    self.fetch(picked, kind, false);
                }
            }
            _ => list.resting = Some((picked, Instant::now())),
        }
    }

    fn act(&mut self, action: Action) {
        let Some(page) = &mut self.page else { return };
        page.mode = Mode::Normal;
        page.busy = Some(match &action {
            Action::Merge(method) => format!("{}…", method.label()),
            Action::Close => "Closing…".to_owned(),
            Action::CloseAs(reason) => format!("Closing as {}…", reason.label()),
            Action::Reopen => "Reopening…".to_owned(),
            Action::Ready => "Marking ready…".to_owned(),
            Action::Draft => "Converting to draft…".to_owned(),
            Action::Approve => "Approving…".to_owned(),
            Action::Comment(_) => "Posting comment…".to_owned(),
            Action::Rerun { scope, .. } => format!("{}…", scope.label()),
        });
        // The job shown is replaced by a new attempt; the list shows it running.
        if matches!(action, Action::Rerun { .. }) {
            page.log = None;
            page.left = None;
            page.follow = true;
        }
        let (tx, pr, kind) = (self.tx.clone(), page.pr.clone(), page.kind);
        std::thread::spawn(move || {
            let result = pr::perform(&pr, kind, &action).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Acted(pr, kind, result));
        });
    }

    /// Shows the picked check's steps and log, reading them unless they're here.
    /// On a fold, opens or closes it instead.
    fn open_log(&mut self) {
        let Some(page) = &mut self.page else { return };
        if let Some(Row::Rest(stage)) = page.picked_row() {
            page.toggle_rest(stage);
            page.follow = true;
            return;
        }
        let Some(check) = page.picked_check() else {
            return;
        };
        if check.project.is_some()
            && let Some(why) = no_log(check)
        {
            page.toast = Some(format!("{} {why}", check.label()));
            return;
        }
        let Some(job) = check.job_id else {
            page.toast = Some(format!(
                "{} isn't a GitHub Actions job, so its log is on its own site. o opens it",
                check.label()
            ));
            return;
        };
        page.log = Some(job);
        page.place = None;
        page.pick = Fold::Step(0);
        page.open_steps.clear();
        page.open_groups.clear();
        page.log_init = false;
        page.scroll = 0;
        page.selection = None;
        let key = (page.pr.host.clone(), job);
        let settled = matches!(self.logs.jobs.get(&key), Some(Load::Ready(log)) if log.settled());
        if !settled {
            self.ask_for_log(job);
        }
    }

    /// Reads a job's log because it was asked for, which clears an error.
    fn ask_for_log(&mut self, job: u64) {
        if let Some(page) = &mut self.page {
            let key = (page.pr.host.clone(), job);
            if let Some(Load::Failed(e)) = self.logs.jobs.get_mut(&key) {
                // How the job ended isn't part of the error, so it stays.
                if let Some((left, ended)) = page.left.as_mut().zip(e.ended.take())
                    && left.status.going()
                {
                    *left = ended_as(left, &ended);
                }
                self.logs.jobs.remove(&key);
                self.logs.generation += 1;
            }
        }
        self.read_job(job);
    }

    /// Reads a job's steps and log, keeping what's shown of it meanwhile.
    fn read_job(&mut self, job: u64) {
        let Some(page) = &mut self.page else { return };
        page.log_polled = Instant::now();
        let repo = page.pr.repo.clone();
        let source = match &page.pr.host {
            pr::Host::GitLab(host) => {
                let Some(check) = page.log_check() else {
                    return;
                };
                // A job of a fork's pipeline is in the fork.
                let project = check.project.clone().unwrap_or_else(|| repo.clone());
                let gone = page.left.is_some() && check.status.going();
                Some((host.clone(), project, check.status, gone))
            }
            _ => None,
        };
        let key = (page.pr.host.clone(), job);
        if !self.logs.inflight.insert(key.clone()) {
            return;
        }
        // An error stays while the log is asked for again.
        self.logs.jobs.entry(key.clone()).or_insert(Load::Loading);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = match source {
                Some((host, project, _, true)) => {
                    joblog::follow(&host, &project, job).map_err(|e| Unread {
                        why: e.why.to_string(),
                        last: e.last,
                        again: !e.last && e.why.may_mend(),
                        wait: e.why.wait().map(wait_ends),
                        ended: e.ended,
                    })
                }
                Some((host, project, status, false)) => joblog::read(&host, &project, job, status)
                    .map_err(|e| Unread {
                        why: e.to_string(),
                        last: e.lasts() && !status.going(),
                        again: (!e.lasts() || status.going()) && e.may_mend(),
                        wait: e.wait().map(wait_ends),
                        ended: None,
                    }),
                None => pr::job_log(&repo, job).map_err(|e| Unread {
                    why: e.to_string(),
                    last: false,
                    again: e.may_mend(),
                    wait: None,
                    ended: None,
                }),
            };
            let _ = tx.send(Msg::Logged(key, result));
        });
    }

    fn poll(&mut self) {
        let Some(page) = &mut self.page else {
            if let Some(list) = &mut self.list {
                let asks = list.poll();
                for (index, source, status) in asks {
                    self.search(index, &source, status);
                }
            }
            return;
        };
        if !page.refreshable() || !matches!(page.detail, Load::Ready(_)) {
            return;
        }
        let rejob = page
            .pending
            .take()
            .and_then(|detail| page.refreshed(detail));
        let read = self
            .details
            .get(&page.pr)
            .is_none_or(|(_, at)| at.elapsed() >= POLL);
        let job = rejob.or_else(|| {
            let key = page.log_key()?;
            page.log.filter(|_| {
                page.tab == Tab::Checks
                    && match self.logs.jobs.get(&key) {
                        // Still running, or its log failed to download: GitHub's
                        // log endpoint often answers 5xx for a moment after a job ends.
                        Some(Load::Ready(log)) => log.again(),
                        Some(Load::Failed(e)) => e.again,
                        _ => false,
                    }
                    && page.log_polled.elapsed() >= JOB_POLL
            })
        });
        let held = self.logs.held.get(&page.pr.host);
        if held.is_some_and(|until| Instant::now() < *until) {
            // The forge asked to be left alone. A job that was run again is
            // still read, because nothing else would ask for it. So are jobs
            // that weren't read yet, or that `R` asked for.
            if let Some(job) = rejob {
                self.read_job(job);
            }
            self.want_jobs(true);
            return;
        }
        if read && page.polled.elapsed() >= POLL {
            page.polled = Instant::now();
            let (pr, kind) = (page.pr.clone(), page.kind);
            self.fetch(pr, kind, true);
        }
        if let Some(job) = job {
            self.read_job(job);
        }
        self.want_jobs(false);
    }

    /// Reads the shown merge request's jobs when it's time to. While its forge
    /// is `held`, only a first read is due.
    fn want_jobs(&mut self, held: bool) {
        let Some(Load::Ready(detail)) = self.page.as_ref().map(|page| &page.detail) else {
            return;
        };
        let (Head::Found(found), pr::Host::GitLab(host)) = (&detail.pipeline, &detail.pr.host)
        else {
            return;
        };
        let key = (detail.pr.clone(), found.id);
        let ended = self.jobs.ended.get(&key).map(Instant::elapsed);
        if (held && ended.is_some())
            || !jobs_due(detail, ended)
            || !self.jobs.inflight.insert(key.clone())
        {
            return;
        }
        let (tx, host, found) = (self.tx.clone(), host.clone(), found.clone());
        std::thread::spawn(move || {
            let read = pipeline::jobs(&host, &found).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Jobs(key.0, key.1, Box::new(read)));
        });
    }

    fn logged(&mut self, job: JobKey, result: Result<pr::JobLog, Unread>) {
        self.logs.inflight.remove(&job);
        self.logs.generation += 1;
        match &result {
            Ok(_) => {
                self.logs.held.remove(&job.0);
            }
            Err(e) => {
                if let Some(until) = e.wait {
                    let held = self.logs.held.entry(job.0.clone()).or_insert(until);
                    *held = until.max(*held);
                }
            }
        }
        let page = self
            .page
            .as_mut()
            .filter(|page| page.log_key().as_ref() == Some(&job));
        match result {
            Ok(log) => {
                // GitHub has a job's log only once it's done, so there's no
                // growing one to follow.
                if let Some(page) = page
                    .filter(|page| page.pr.host.forge() == Forge::GitLab && page.tab == Tab::Checks)
                    && let Some(Load::Ready(before)) = self.logs.jobs.get(&job)
                {
                    // Its rows can move, and the selection would then be on
                    // other text. It's read again once that's let go.
                    if page.selection.is_some() && !before.settled() {
                        return;
                    }
                    page.follow_log(before, &log);
                }
                self.logs.jobs.insert(job, Load::Ready(log));
            }
            // A failed refresh keeps what was shown.
            Err(e) => match self.logs.jobs.get_mut(&job) {
                Some(Load::Ready(log)) => {
                    log.done |= e.last;
                    log.ended = e.ended.or(log.ended.take());
                    if let Some(missing) = &mut log.missing {
                        *missing = pr::Missing::new(&e.why, e.again);
                    }
                    if let Some(page) = page {
                        page.toast = Some(e.why);
                    }
                }
                before => {
                    // How the job ended stays known.
                    let known = match before {
                        Some(Load::Failed(before)) => before.ended.take(),
                        _ => None,
                    };
                    let ended = e.ended.or(known);
                    self.logs
                        .jobs
                        .insert(job, Load::Failed(Unread { ended, ..e }));
                }
            },
        }
    }

    fn jobs_arrived(&mut self, pr: PrRef, id: u64, read: Result<PipelineJobs, String>) {
        let key = (pr.clone(), id);
        self.jobs.inflight.remove(&key);
        self.jobs.ended.insert(key, Instant::now());
        let Some((detail, _)) = self.details.get_mut(&pr) else {
            return;
        };
        let stale = detail.take_jobs(id, read);
        let detail = detail.clone();
        if let Some(page) = self.page.as_mut().filter(|page| page.pr == pr) {
            let job = page.refreshed(detail);
            if stale.is_some() {
                page.toast = stale;
            }
            if let Some(job) = job {
                self.read_job(job);
            }
        }
    }

    /// The Code tab: the reviewer at once when the patch is here, else when it lands.
    fn open_code(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let Some(page) = &mut self.page else {
            return Ok(());
        };
        // An issue has no diff, so there is nothing to open.
        if page.kind == Kind::Issue {
            return Ok(());
        }
        let (pr, head) = (page.pr.clone(), page.head());
        self.want_patch(&pr, &head);
        match self.patches.get(&pr) {
            Some((_, patch)) => {
                let patch = patch.clone();
                self.review(&pr, patch, terminal)
            }
            None => {
                if let Some(page) = &mut self.page {
                    page.code = true;
                }
                Ok(())
            }
        }
    }

    fn receive(&mut self, msg: Msg, terminal: &mut DefaultTerminal) -> io::Result<()> {
        match msg {
            Msg::Searched(index, result) => {
                if let Some(list) = &mut self.list {
                    list.searched(index, result);
                }
            }
            Msg::Me(me) => {
                if let Some(list) = &mut self.list {
                    list.me = Some(me);
                }
            }
            Msg::BrowserFailed(pr, kind, error) => {
                if let Some(page) = self
                    .page
                    .as_mut()
                    .filter(|page| page.pr == pr && page.kind == kind)
                {
                    page.toast = Some(error);
                }
            }
            Msg::Viewed(pr, result) => {
                self.inflight.remove(&pr);
                let shown = self.page.as_ref().is_some_and(|p| p.pr == pr);
                match *result {
                    Ok(mut detail) => {
                        if let Some((old, _)) = self.details.get(&pr) {
                            detail.keep_jobs(old);
                        }
                        if shown && detail.kind == Kind::Pull {
                            // The diff is fetched while the page is read, so Code opens at once.
                            let head = detail.head_sha.clone();
                            self.want_patch(&pr, &head);
                        }
                        let rejob = self
                            .page
                            .as_mut()
                            .filter(|p| p.pr == pr)
                            .and_then(|page| page.refreshed(detail.clone()));
                        self.details.insert(pr, (detail, Instant::now()));
                        if let Some(job) = rejob {
                            self.read_job(job);
                        }
                    }
                    Err(e) => {
                        if let Some(page) = self.page.as_mut().filter(|p| p.pr == pr) {
                            // A failed refresh keeps what was shown.
                            if matches!(page.detail, Load::Ready(_)) {
                                page.toast = Some(e);
                            } else {
                                page.detail = Load::Failed(e);
                            }
                        }
                    }
                }
            }
            Msg::Jobs(pr, id, read) => self.jobs_arrived(pr, id, *read),
            Msg::Acted(pr, kind, result) => {
                if let Some(page) = self.page.as_mut().filter(|p| p.pr == pr) {
                    page.busy = None;
                    page.toast = Some(match result {
                        Ok(done) => done,
                        Err(e) => e,
                    });
                }
                self.fetch(pr, kind, true);
            }
            Msg::Logged(job, result) => self.logged(job, result),
            Msg::Patched(pr, head, result) => {
                self.patching.remove(&pr);
                let waiting = self.page.as_ref().is_some_and(|p| p.pr == pr && p.code);
                match result {
                    Ok(patch) => {
                        self.patches.insert(pr.clone(), (head, patch.clone()));
                        if waiting {
                            if let Some(page) = &mut self.page {
                                page.code = false;
                            }
                            self.review(&pr, patch, terminal)?;
                        }
                    }
                    Err(e) => {
                        if let Some(page) = self.page.as_mut().filter(|_| waiting) {
                            page.code = false;
                            page.toast = Some(e);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Hands the terminal to the diff reviewer, then takes it back on the tab it asked for.
    fn review(
        &mut self,
        pr: &PrRef,
        patch: String,
        terminal: &mut DefaultTerminal,
    ) -> io::Result<()> {
        let request = diff::Request {
            origin: diff::Origin::Github { url: pr.url() },
            repo: None,
            paths: Vec::new(),
        };
        let loaded = request.github(patch, pr.resource());
        let failure = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut options = match crate::diff_options(&loaded.key, failure.clone()) {
            Ok(options) => options,
            Err(error) => {
                // The Code tab stays closed; the pull request is as it was.
                if let Some(page) = &mut self.page {
                    page.code = false;
                    page.toast = Some(error.to_string());
                }
                return Ok(());
            }
        };
        options.tabs = true;
        self.gallery.stop();
        self.gallery.clear()?;
        crate::keyboard::restore();
        let _ = execute!(io::stdout(), DisableMouseCapture);
        ratatui::restore();
        // Nothing reads the pull request again while the diff is open, so a
        // record left here would go stale. The loop sends it again on return.
        if self.status.take().is_some() {
            send_status(&prstatus::clearing());
        }
        let result = crate::diffview::run(loaded, options);
        *terminal = ratatui::init();
        terminal.clear()?;
        self.gallery.reset();
        execute!(io::stdout(), EnableMouseCapture, window_title("leaf pr"))?;
        crate::keyboard::enhance()?;
        if let Some(page) = &mut self.page {
            match &result {
                Ok(Leave::Summary) => page.show(Tab::Summary),
                Ok(Leave::Timeline) => page.show(Tab::Timeline),
                Ok(Leave::Comments) => page.show(Tab::Comments),
                Ok(Leave::Checks) => page.show(Tab::Checks),
                Ok(Leave::Quit) | Err(_) => {}
            }
            page.toast = match (result, failure.borrow().as_ref()) {
                (Err(e), _) => Some(format!("The diff reviewer failed ({e})")),
                (Ok(_), Some(message)) => Some(message.clone()),
                (Ok(_), None) => None,
            };
        }
        Ok(())
    }

    /// Whether anything on screen is waiting, so the spinner needs frames.
    fn animating(&self) -> bool {
        match &self.page {
            Some(page) => {
                matches!(page.detail, Load::Loading)
                    || page.busy.is_some()
                    || page.code
                    || self.inflight.contains(&page.pr)
                    || (page.tab.shows_media() && self.gallery.loading())
                    || page
                        .log_key()
                        .is_some_and(|job| self.logs.inflight.contains(&job))
            }
            None => self
                .list
                .as_ref()
                .is_some_and(|l| l.loading() || l.resting.is_some()),
        }
    }

    /// Tells Rex about the open pull request shown: its checks and whether it
    /// can be merged. The record goes when the list or anything else is shown.
    fn report_status(&mut self) {
        if !crate::agent::inside_rex() {
            return;
        }
        let shown = match self.page.as_ref().map(|p| &p.detail) {
            Some(Load::Ready(detail)) => prstatus::Report::of(detail).map(|report| {
                report.sequence(&format!("{} {}", detail.pr.number_label(), detail.title))
            }),
            _ => None,
        };
        if shown == self.status {
            return;
        }
        send_status(shown.as_deref().unwrap_or(&prstatus::clearing()));
        self.status = shown;
    }

    fn event_loop(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        loop {
            while let Ok(msg) = self.rx.try_recv() {
                self.receive(msg, terminal)?;
            }
            self.gallery.receive();
            // A video plays only while a tab that can show it is on screen.
            if self.page.as_ref().is_none_or(|p| !p.tab.shows_media()) {
                self.gallery.stop();
            }
            if let Some(failed) = self.gallery.tick()
                && let Some(page) = &mut self.page
            {
                page.toast = Some(failed);
            }
            self.prefetch();
            self.poll();
            self.report_status();
            self.now = pr::now();
            // Following the theme reads a reply from stdin, so only with no key waiting.
            let idle = !event::poll(Duration::ZERO)?;
            self.look.refresh(idle);
            self.gallery.begin();
            terminal.draw(|f| self.draw(f))?;
            self.gallery.flush()?;
            // Drawn again when the next thing on screen changes: a video or
            // GIF frame, the loading ring, a spinner, or the half-second clock.
            let idle = if self.animating() {
                Duration::from_millis(80)
            } else {
                Duration::from_millis(500)
            };
            let wait = self
                .gallery
                .next_redraw()
                .map_or(idle, |next| next.clamp(Duration::from_millis(5), idle));
            // Wakes in time to follow the theme and the UI setting.
            let wait = wait.min(self.look.due());
            if !event::poll(wait)? {
                continue;
            }
            self.clock.touch();
            match event::read()? {
                Event::Key(key) if News::key(&mut self.news, key) => {}
                Event::Mouse(mouse) if News::mouse(&mut self.news, mouse) => {}
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if !self.key(key, terminal)? {
                        return Ok(());
                    }
                }
                Event::Mouse(mouse) => self.mouse(mouse, terminal)?,
                // The redraw after a resize clears the screen, and the images with it.
                Event::Resize(..) => self.gallery.reset(),
                _ => {}
            }
        }
    }

    fn mouse(&mut self, mouse: MouseEvent, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let Some(page) = &mut self.page else {
            self.list_mouse(mouse);
            return Ok(());
        };
        let inside = |rect: Rect| {
            mouse.column >= rect.x
                && mouse.column < rect.x + rect.width
                && mouse.row >= rect.y
                && mouse.row < rect.y + rect.height
        };
        match mouse.kind {
            MouseEventKind::ScrollDown => page.scroll += WHEEL_ROWS,
            MouseEventKind::ScrollUp => page.scroll = page.scroll.saturating_sub(WHEEL_ROWS),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, hit)) = page.tab_hits.iter().find(|(rect, _)| inside(*rect)) {
                    match hit {
                        TabHit::Summary => page.show(Tab::Summary),
                        TabHit::Timeline => page.show(Tab::Timeline),
                        TabHit::Comments => page.show(Tab::Comments),
                        TabHit::Code => return self.open_code(terminal),
                        TabHit::Checks => page.show(Tab::Checks),
                    }
                    return Ok(());
                }
                if page.number_hit.is_some_and(inside) {
                    let label = page.pr.label();
                    copy(&label);
                    page.toast = Some(format!("Copied {label}"));
                    return Ok(());
                }
                if !inside(page.body_area) && !inside(page.header_area) {
                    page.selection = None;
                    return Ok(());
                }
                let point = page.point(mouse.column, mouse.row);
                let line = page.body_line(point);
                // A click on a check picks it, and one on a fold opens or closes it.
                if page.tab == Tab::Checks
                    && page.log.is_none()
                    && let Some(&(_, index)) =
                        line.and_then(|line| page.check_rows.iter().find(|(row, _)| *row == line))
                {
                    page.check = index;
                    if let Some(Row::Rest(stage)) = page.picked_row() {
                        page.toggle_rest(stage);
                        return Ok(());
                    }
                }
                // A click on a step opens or closes it.
                if page.tab == Tab::Checks
                    && page.log.is_some()
                    && let Some(&(_, fold)) =
                        line.and_then(|line| page.fold_rows.iter().find(|(row, _)| *row == line))
                {
                    page.pick = fold;
                    page.toggle(fold);
                    return Ok(());
                }
                // A click on a video (or its label below) plays it here, or
                // stops it; a click on an image shows it full size in the browser.
                let figure = page.cache.as_ref().zip(line).and_then(|((_, body), line)| {
                    body.figures
                        .iter()
                        .find(|f| line >= f.top && line <= f.top + f.rows as usize)
                        .map(|f| (f.href.clone(), f.cols))
                });
                if let Some((href, cols)) = figure {
                    page.selection = None;
                    let gallery = &mut self.gallery;
                    page.toast = if gallery.is_playing(&href) {
                        gallery.stop();
                        None
                    } else if gallery.is_video(&href) {
                        let width = u32::from(cols) * u32::from(gallery.cell().0);
                        match gallery.play(&href, width) {
                            Ok(()) => None,
                            // Without ffmpeg the browser plays it instead.
                            Err(e @ PlayFailed::NoFfmpeg) => Some(match prmedia::open_web(&href) {
                                Ok(()) => format!("{e}, so it opened in the browser"),
                                Err(open) => format!("{e}, and the browser didn't open ({open})"),
                            }),
                            Err(e) => Some(e.to_string()),
                        }
                    } else if href.starts_with(DIAGRAM) {
                        // A diagram has no page of its own to open.
                        None
                    } else {
                        Some(match prmedia::open_web(&href) {
                            Ok(()) => "Opened it in the browser".to_owned(),
                            Err(e) => format!("Couldn't open {href} ({e})"),
                        })
                    };
                    return Ok(());
                }
                page.selection = Some(Selection {
                    anchor: point,
                    head: point,
                });
                page.dragging = true;
            }
            MouseEventKind::Drag(MouseButton::Left) if page.dragging => {
                // Dragging past the body's edge scrolls it; once it's at the top,
                // a drag upward goes on into the header.
                let area = page.body_area;
                let from_body = page
                    .selection
                    .is_some_and(|s| page.body_line(s.anchor).is_some());
                let scrolling_up = mouse.row < area.y && from_body && page.scroll > 0;
                if scrolling_up {
                    page.scroll = page.scroll.saturating_sub(1);
                } else if mouse.row >= area.y + area.height {
                    page.scroll += 1;
                }
                // While the body still scrolls, the drag holds at its top row.
                let row = if scrolling_up { area.y } else { mouse.row };
                let point = page.point(mouse.column, row);
                if let Some(selection) = &mut page.selection {
                    selection.head = point;
                }
            }
            MouseEventKind::Up(MouseButton::Left) if page.dragging => {
                page.dragging = false;
                match page.selection {
                    Some(s) if s.anchor != s.head => {
                        let text = page.selected_text();
                        if !text.is_empty() {
                            copy(&text);
                            page.toast =
                                Some(format!("Copied {} characters", text.chars().count()));
                        }
                    }
                    _ => page.selection = None,
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Opens a row's pull request or issue.
    fn choose(&mut self, pr: PrRef) {
        let Some(list) = &self.list else { return };
        let kind = list.kind;
        self.open_page(pr, kind);
    }

    fn list_mouse(&mut self, mouse: MouseEvent) {
        let Some(list) = &mut self.list else { return };
        let last = list.count().saturating_sub(1);
        let point = point_in(list.shown_area, 0, mouse.column, mouse.row);
        if let MouseEventKind::Down(MouseButton::Left) = mouse.kind
            && let Some(&(_, hit)) = list.tab_hits.iter().find(|(rect, _)| {
                mouse.row == rect.y && (rect.x..rect.x + rect.width).contains(&mouse.column)
            })
        {
            list.selection = None;
            match hit {
                ListHit::Kind(kind) => list.show(kind),
                ListHit::Scope(scope) => list.show_scope(scope),
                ListHit::Status(status) => {
                    list.show_status(status);
                    self.ask_shown();
                }
            }
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                list.selection = None;
                list.selected = (list.selected + 1).min(last);
            }
            MouseEventKind::ScrollUp => {
                list.selection = None;
                list.selected = list.selected.saturating_sub(1);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // A drag from here selects the text it passes over.
                list.selection = Some(Selection {
                    anchor: point,
                    head: point,
                });
                list.dragging = true;
                let Some(&(_, _, index)) = list
                    .hits
                    .iter()
                    .find(|(top, bottom, _)| (*top..=*bottom).contains(&mouse.row))
                else {
                    return;
                };
                // A click picks a row; a click on the picked row opens it once
                // let go, so a drag (to select its number) never opens it.
                list.pressed = if index == list.selected {
                    list.picked()
                } else {
                    None
                };
                list.selected = index;
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                list.pressed = None;
                if list.dragging
                    && let Some(selection) = &mut list.selection
                {
                    selection.head = point;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if std::mem::take(&mut list.dragging) {
                    match list.selection {
                        Some(s) if s.anchor != s.head => {
                            let text = s.text(&list.shown);
                            if !text.is_empty() {
                                copy(&text);
                                list.note =
                                    Some(format!("Copied {} characters", text.chars().count()));
                            }
                        }
                        _ => list.selection = None,
                    }
                }
                // Still the same pull request: a search can reorder rows mid-click.
                if let Some(pr) = list.pressed.take()
                    && list.picked().as_ref() == Some(&pr)
                {
                    self.choose(pr);
                }
            }
            _ => {}
        }
    }

    /// Handles a key; `false` closes the viewer.
    fn key(&mut self, key: KeyEvent, terminal: &mut DefaultTerminal) -> io::Result<bool> {
        if self.page.is_some() {
            return self.page_key(key, terminal);
        }
        let Some(list) = &mut self.list else {
            return Ok(false);
        };
        let rows = list.count();
        let picked = list.picked();
        list.note = None;
        list.selection = None;
        // A plain letter or digit bound here acts only while nothing is
        // typed, so a filter can still hold it; the list's own keys are
        // arrows, tab, `@`, `R` and ctrl.
        let typing = !list.typed.is_empty()
            && matches!(key.code, KeyCode::Char(c) if c.is_alphanumeric())
            && !key.modifiers.contains(KeyModifiers::CONTROL);
        let action = self
            .keys
            .pr_list
            .actions_while_typing(&key)
            .first()
            .copied();
        match action.filter(|_| !typing) {
            // Two tabs, so either arrow flips between them.
            Some(PrListAction::SwitchKind) => {
                if list.kinds().len() > 1 {
                    list.show(match list.kind {
                        Kind::Pull => Kind::Issue,
                        Kind::Issue => Kind::Pull,
                    });
                }
                return Ok(true);
            }
            // Tab flips open rows and done ones: merged or closed.
            Some(PrListAction::SwitchStatus) => {
                self.flip_status();
                return Ok(true);
            }
            // `@` for "@me": everything, or only what's assigned to you.
            Some(PrListAction::Scope) => {
                list.show_scope(list.scope.other());
                return Ok(true);
            }
            // Asks every search again now rather than waiting. `R` only while
            // nothing's typed, so a filter can still hold an R (it ignores
            // case, so `r` starts one); ctrl+r works either way.
            Some(PrListAction::Reload)
                if list.typed.is_empty() || key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.reload_list();
                return Ok(true);
            }
            // Letters filter the list, so copying the number takes ctrl.
            Some(PrListAction::CopyNumber) => {
                if let Some(pr) = &picked {
                    let number = pr.number_label();
                    copy(&number);
                    list.note = Some(format!("Copied {number}"));
                }
                return Ok(true);
            }
            Some(PrListAction::PageDown) => {
                list.selected = (list.selected + 8).min(rows.saturating_sub(1));
                return Ok(true);
            }
            Some(PrListAction::PageUp) => {
                list.selected = list.selected.saturating_sub(8);
                return Ok(true);
            }
            Some(PrListAction::Reload) | None => {}
        }
        match popover::edit(
            key.code,
            key.modifiers,
            &mut list.typed,
            &mut list.selected,
            rows,
        ) {
            Edit::Quit if !list.typed.is_empty() && key.code == KeyCode::Esc => {
                list.typed.clear();
                list.selected = 0;
            }
            Edit::Quit => return Ok(false),
            Edit::Choose => {
                if let Some(pr) = picked {
                    self.choose(pr);
                }
            }
            Edit::Complete | Edit::Typed | Edit::Moved | Edit::Nothing => {}
        }
        Ok(true)
    }

    fn page_key(&mut self, key: KeyEvent, terminal: &mut DefaultTerminal) -> io::Result<bool> {
        let Some(page) = &mut self.page else {
            return Ok(true);
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let actions = if matches!(&page.mode, Mode::Compose { .. }) {
            self.keys.pr.actions_while_typing(&key)
        } else {
            self.keys.pr.actions(&key)
        };
        if actions.first() == Some(&PrAction::QuitNow) {
            return Ok(false);
        }
        page.toast = None;
        let detail = match &page.detail {
            Load::Ready(detail) => Some(detail),
            _ => None,
        };

        match &mut page.mode {
            Mode::Help => {
                page.mode = Mode::Normal;
                return Ok(true);
            }
            Mode::Merge => {
                let methods = detail.map(|d| d.methods.clone()).unwrap_or_default();
                page.mode = match key.code {
                    KeyCode::Char(c) => match methods.iter().find(|m| m.key() == c) {
                        Some(method) => Mode::Confirm(Action::Merge(*method)),
                        None => Mode::Merge,
                    },
                    KeyCode::Enter => match methods.first() {
                        Some(method) => Mode::Confirm(Action::Merge(*method)),
                        None => Mode::Normal,
                    },
                    _ => Mode::Normal,
                };
                return Ok(true);
            }
            Mode::Close => {
                let picked = match key.code {
                    KeyCode::Char(c) => CloseReason::ALL.into_iter().find(|r| r.key() == c),
                    KeyCode::Enter => Some(CloseReason::Completed),
                    _ => None,
                };
                match picked {
                    Some(reason) => self.act(Action::CloseAs(reason)),
                    None => page.mode = Mode::Normal,
                }
                return Ok(true);
            }
            Mode::Rerun(choices) => {
                page.mode = match key.code {
                    KeyCode::Char(c) => match choices.iter().find(|(key, _)| *key == c) {
                        Some((_, action)) => Mode::Confirm(action.clone()),
                        None => Mode::Normal,
                    },
                    _ => Mode::Normal,
                };
                return Ok(true);
            }
            Mode::Confirm(action) => {
                if matches!(key.code, KeyCode::Enter | KeyCode::Char('y')) {
                    let action = action.clone();
                    self.act(action);
                } else {
                    page.mode = Mode::Normal;
                }
                return Ok(true);
            }
            Mode::Compose {
                text,
                cursor,
                reply,
                refused,
            } => {
                let alt = key.modifiers.contains(KeyModifiers::ALT);
                *refused = None;
                if let Some(to) = crate::textbox::jump(text, *cursor, &key) {
                    *cursor = to;
                    return Ok(true);
                }
                match key.code {
                    KeyCode::Esc => page.mode = Mode::Normal,
                    KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                        text.insert(*cursor, '\n');
                        *cursor += 1;
                    }
                    KeyCode::Enter => {
                        let body: String = text.iter().collect::<String>().trim().to_owned();
                        match empty_comment(&body, reply.is_some()) {
                            Some(why) => *refused = Some(why),
                            None => self.act(Action::Comment(body)),
                        }
                    }
                    KeyCode::Backspace if *cursor > 0 => {
                        *cursor -= 1;
                        text.remove(*cursor);
                    }
                    KeyCode::Left => *cursor = cursor.saturating_sub(1),
                    KeyCode::Right => *cursor = (*cursor + 1).min(text.len()),
                    KeyCode::Up => *cursor = crate::textbox::above(text, *cursor),
                    KeyCode::Down => *cursor = crate::textbox::below(text, *cursor),
                    KeyCode::Home => *cursor = crate::textbox::line_start(text, *cursor),
                    KeyCode::End => *cursor = crate::textbox::line_end(text, *cursor),
                    KeyCode::Char('u') if ctrl => {
                        text.drain(..*cursor);
                        *cursor = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        text.insert(*cursor, c);
                        *cursor += 1;
                    }
                    _ => {}
                }
                return Ok(true);
            }
            Mode::Normal => {}
        }

        let half = terminal.size().map(|s| s.height as usize / 2).unwrap_or(10);
        let read_only = page.pr.read_only();
        let mut refused = false;
        for action in actions {
            use PrAction as A;
            if read_only
                && matches!(
                    action,
                    A::Comment | A::Reply | A::Merge | A::Close | A::Ready | A::Approve | A::Rerun
                )
            {
                refused = true;
                continue;
            }
            if let Some(stay) = self.page_action(action, half, terminal)? {
                return Ok(stay);
            }
        }
        if refused && let Some(page) = &mut self.page {
            page.toast = Some(
                match page.pr.host.forge() {
                    Forge::GitLab => crate::gitlab::READ_ONLY,
                    _ => crate::forgejo::READ_ONLY,
                }
                .to_owned(),
            );
        }
        Ok(true)
    }

    /// Does what `action` asks on the page: `Some` with whether leaf stays
    /// open when it did, `None` when it can't act now, so the next action
    /// bound to the same key can.
    fn page_action(
        &mut self,
        action: PrAction,
        half: usize,
        terminal: &mut DefaultTerminal,
    ) -> io::Result<Option<bool>> {
        let Some(page) = &mut self.page else {
            return Ok(Some(true));
        };
        let detail = match &page.detail {
            Load::Ready(detail) => Some(detail),
            _ => None,
        };
        let checks = page.tab == Tab::Checks;
        let log = page.log.is_some();
        let count = page.rows().len();
        let at = page.fold_rows.iter().position(|(_, f)| *f == page.pick);
        let fold = |index: usize| page.fold_rows.get(index).map(|(_, f)| *f);
        // Leaves a job's log for the list of checks.
        let close_log = |page: &mut Page| {
            page.selection = None;
            page.log = None;
            page.left = None;
            page.scroll = 0;
            page.follow = true;
        };
        use PrAction as A;
        match action {
            A::QuitNow => return Ok(Some(false)),
            // Escape lets go of a selection before it closes the log, and
            // before it leaves.
            A::Escape if checks && log && page.selection.is_none() => close_log(page),
            A::Escape if self.gallery.any_playing() => self.gallery.stop(),
            A::Escape if page.selection.is_some() => page.selection = None,
            A::Escape if page.focus.is_some() => {
                page.focus = None;
                page.cache = None;
            }
            A::Back | A::Quit if checks && log => close_log(page),
            A::Back => return Ok(None),
            A::Quit | A::Escape => {
                self.page = None;
                if self.list.is_none() {
                    return Ok(Some(false));
                }
            }
            A::Down | A::Up if checks && log => {
                let next = match action {
                    A::Down => at.map_or(0, |at| at + 1),
                    _ => at.map_or(0, |at| at.saturating_sub(1)),
                };
                page.pick = fold(next).unwrap_or(page.pick);
                page.follow = true;
            }
            A::Down if checks => {
                page.check = (page.check + 1).min(count.saturating_sub(1));
                page.follow = true;
            }
            A::Up if checks => {
                page.check = page.check.saturating_sub(1);
                page.follow = true;
            }
            // On Comments, moving goes between comments rather than lines.
            A::Down if page.tab == Tab::Comments => page.pick(1),
            A::Up if page.tab == Tab::Comments => page.pick(-1),
            A::Down => page.scroll += 1,
            A::Up => page.scroll = page.scroll.saturating_sub(1),
            A::Toggle if checks && log => {
                page.toggle(page.pick);
                page.follow = true;
            }
            A::Toggle => return Ok(None),
            A::OpenLog if checks && !log => self.open_log(),
            A::OpenLog => return Ok(None),
            A::Reply if page.busy.is_none() && page.focus.is_some() => page.reply(),
            A::Reply => return Ok(None),
            A::HalfScreenDown => page.scroll += half,
            A::HalfScreenUp => page.scroll = page.scroll.saturating_sub(half),
            A::ScreenDown => page.scroll += half * 2,
            A::ScreenUp => page.scroll = page.scroll.saturating_sub(half * 2),
            A::Top => page.scroll = 0,
            A::Bottom => page.scroll = usize::MAX,
            A::NextComment => page.pick(1),
            A::PreviousComment => page.pick(-1),
            // Tab cycles Summary → Timeline → Comments → Code → Checks and
            // round; shift-tab goes the other way. The arrows stop at the ends.
            A::NextTab | A::PreviousTab | A::RightTab | A::LeftTab => {
                let forward = matches!(action, A::NextTab | A::RightTab);
                let wrap = matches!(action, A::NextTab | A::PreviousTab);
                match page.step(if forward { 1 } else { -1 }, wrap) {
                    Step::Tab(tab) => page.show(tab),
                    Step::Code => self.open_code(terminal)?,
                    Step::Stay => {}
                }
            }
            A::Summary => page.show(Tab::Summary),
            A::Timeline => page.show(Tab::Timeline),
            A::Comments => page.show(Tab::Comments),
            A::Code if page.kind == Kind::Pull => self.open_code(terminal)?,
            A::Checks if page.kind == Kind::Pull => page.show(Tab::Checks),
            A::Code | A::Checks => return Ok(None),
            A::Expand => {
                if checks && !log && page.toggle_every_rest() {
                    page.follow = true;
                } else {
                    page.expanded = !page.expanded;
                    page.cache = None;
                }
            }
            A::Help => page.mode = Mode::Help,
            A::ReloadLog if checks && log => {
                if let Some(job) = page.log {
                    self.ask_for_log(job);
                }
            }
            A::ReloadLog => return Ok(None),
            A::Reload => {
                let (pr, kind) = (page.pr.clone(), page.kind);
                // The next poll then reads the jobs again, whatever their state.
                self.jobs.ended.retain(|(of, _), _| *of != pr);
                self.fetch(pr, kind, true);
            }
            // `o` also opens the merge request, which isn't what was asked for.
            A::OpenCheck if checks && !log && matches!(page.picked_row(), Some(Row::Rest(_))) => {
                page.toast = Some("Pick a job to open it".to_owned());
            }
            A::OpenCheck
                if checks
                    && page
                        .log_check()
                        .is_some_and(|c| c.project.is_some() && c.url.is_none()) =>
            {
                page.toast = page
                    .log_check()
                    .map(|c| format!("{} has no page to open", c.label()));
            }
            A::OpenCheck => {
                let Some(url) = page
                    .log_check()
                    .and_then(|c| c.url.clone())
                    .filter(|_| checks)
                else {
                    return Ok(None);
                };
                page.toast = Some(match prmedia::open_web(&url) {
                    Ok(()) => "Opened it in the browser".to_owned(),
                    Err(e) => format!("Couldn't open {url} ({e})"),
                });
            }
            A::Open if page.pr.read_only() => {
                let (tx, pr, kind, url) = (self.tx.clone(), page.pr.clone(), page.kind, page.url());
                page.toast = Some(
                    "Asked your browser to open this page. If it doesn't open, copy the link."
                        .to_owned(),
                );
                std::thread::spawn(move || {
                    if let Err(error) = pr::open_url(&url) {
                        let _ = tx.send(Msg::BrowserFailed(pr, kind, error.to_string()));
                    }
                });
            }
            A::Open => {
                let opened = match page.kind {
                    Kind::Pull => pr::open_in_browser(&page.pr),
                    Kind::Issue => pr::open_issue(&page.pr),
                };
                page.toast = Some(match opened {
                    Ok(()) => format!("Opened {} in the browser", page.pr.label()),
                    Err(e) => e.to_string(),
                });
            }
            A::Copy if page.kind == Kind::Pull && !page.pr.read_only() => {
                copy(&page.pr.checkout());
                page.toast = Some(format!("Copied {}", page.pr.checkout()));
            }
            A::Copy | A::CopyLink => {
                let url = page.url();
                copy(&url);
                page.toast = Some(format!("Copied {url}"));
            }
            A::CopyNumber => {
                let number = page.pr.number_label();
                copy(&number);
                page.toast = Some(format!("Copied {number}"));
            }
            A::Comment if page.busy.is_none() => {
                page.mode = Mode::Compose {
                    text: Vec::new(),
                    cursor: 0,
                    reply: None,
                    refused: None,
                };
            }
            A::Comment => return Ok(None),
            // On Checks, re-running takes the place of marking it ready.
            A::Rerun if checks => {
                page.toast = Some(match (page.busy.is_some(), detail) {
                    (true, _) => "Wait for the last action to finish".to_owned(),
                    (false, None) => "Still loading".to_owned(),
                    (false, Some(_)) if page.left.is_some() => {
                        "This job is from an earlier run. Go back to the list to re-run the new one"
                            .to_owned()
                    }
                    (false, Some(detail)) => match reruns(detail, page.picked_check()) {
                        Ok(choices) => {
                            page.mode = Mode::Rerun(choices);
                            return Ok(Some(true));
                        }
                        Err(why) => why,
                    },
                });
            }
            A::Rerun => return Ok(None),
            A::Merge | A::Close | A::Ready | A::Approve => {
                if page.busy.is_some() {
                    page.toast = Some("Wait for the last action to finish".to_owned());
                    return Ok(Some(true));
                }
                let Some(detail) = detail else {
                    page.toast = Some("Still loading".to_owned());
                    return Ok(Some(true));
                };
                // What `available` names each of these by.
                let c = match action {
                    A::Merge => 'm',
                    A::Close => 'x',
                    A::Ready => 'r',
                    _ => 'a',
                };
                match available(detail, c) {
                    Ok(Next::Merge) => page.mode = Mode::Merge,
                    Ok(Next::Close) => page.mode = Mode::Close,
                    Ok(Next::Confirm(action)) => page.mode = Mode::Confirm(action),
                    Ok(Next::Now(action)) => self.act(action),
                    Err(why) => page.toast = Some(why),
                }
            }
        }
        Ok(Some(true))
    }

    fn draw(&mut self, f: &mut Frame) {
        let now = self.now;
        if let Some(page) = &mut self.page {
            let refreshing = self.inflight.contains(&page.pr);
            draw_page(
                f,
                page,
                &mut self.gallery,
                &self.logs,
                now,
                refreshing,
                &self.look,
                &self.keys.pr,
            );
        } else if let Some(list) = &mut self.list {
            draw_list(f, list, now, self.look.ink(), &self.keys.pr_list);
        }
        if let Some(news) = &mut self.news {
            let panel = news.draw(f, self.look.ink());
            // Kitty images sit above the text, so any under the dialog would hide it.
            self.gallery.uncover(panel);
        }
    }
}

/// What a key leads to on a pull request in this state.
enum Next {
    Merge,
    /// Pick why the issue is closed.
    Close,
    Confirm(Action),
    Now(Action),
}

fn available(detail: &Detail, key: char) -> Result<Next, String> {
    let open = detail.state.is_open();
    let state = || {
        format!(
            "#{} is {}",
            detail.pr.number,
            detail.state.label().to_lowercase()
        )
    };
    if detail.kind == Kind::Issue {
        return match key {
            'x' if open => Ok(Next::Close),
            'x' => Ok(Next::Confirm(Action::Reopen)),
            'm' | 'r' | 'a' => {
                Err("Only pull requests can be merged, drafted or approved".to_owned())
            }
            _ => Err(String::new()),
        };
    }
    match key {
        'm' => {
            if !open {
                return Err(state());
            }
            if !detail.can_write {
                return Err(format!("You don't have write access to {}", detail.pr.repo));
            }
            if detail.state == State::Draft {
                return Err("Drafts can't be merged. Press r to mark it ready first".to_owned());
            }
            if detail.mergeability == Mergeability::Conflicts {
                return Err(format!(
                    "This branch conflicts with {}. Resolve the conflicts first",
                    detail.base
                ));
            }
            if detail.methods.is_empty() {
                return Err(format!("{} allows no merge methods", detail.pr.repo));
            }
            Ok(Next::Merge)
        }
        'x' => match detail.state {
            State::Merged => Err(state()),
            State::Closed | State::Completed | State::NotPlanned => {
                Ok(Next::Confirm(Action::Reopen))
            }
            State::Open | State::Draft => Ok(Next::Confirm(Action::Close)),
        },
        'r' => match detail.state {
            State::Draft => Ok(Next::Now(Action::Ready)),
            State::Open => Ok(Next::Confirm(Action::Draft)),
            State::Merged | State::Closed | State::Completed | State::NotPlanned => Err(state()),
        },
        'a' if open => Ok(Next::Confirm(Action::Approve)),
        'a' => Err(state()),
        _ => Err(String::new()),
    }
}

/// Which of `checks` is `was`, read again: the same job, or the same link when
/// it has none, or else what replaced it in its run. Others can share its
/// name, as when a workflow runs for both a push and a pull request.
fn same_check(checks: &[pr::Check], was: &pr::Check) -> Option<usize> {
    let label = was.label();
    let find = |same: &dyn Fn(&pr::Check) -> bool| {
        checks.iter().position(|c| c.label() == label && same(c))
    };
    find(&|c| c.job_id == was.job_id && (c.job_id.is_some() || c.url == was.url))
        .or_else(|| find(&|c| c.run_id.is_some() && c.run_id == was.run_id))
}

/// The check to pick for `was`. A push replaces them all, which leaves the
/// name to go by.
fn find_check(checks: &[pr::Check], was: &pr::Check) -> Option<usize> {
    same_check(checks, was).or_else(|| {
        let label = was.label();
        check_order(checks)
            .into_iter()
            .find(|&i| checks[i].label() == label)
    })
}

/// Which of `checks` is the open log's job. A push starts another run, whose
/// job isn't the one being read.
fn next_job(checks: &[pr::Check], open: &pr::Check) -> Option<usize> {
    same_check(checks, open).filter(|&i| checks[i].job_id.is_some())
}

/// Why a GitLab check has no log to open, after its name.
fn no_log(check: &pr::Check) -> Option<&'static str> {
    Some(match (check.job_id, check.status) {
        (None, _) if check.url.is_some() => "has no log on GitLab. o opens it",
        (None, _) => "has no log on GitLab",
        (_, CheckStatus::Queued) => "hasn't started, so it has no log yet",
        (_, CheckStatus::NeedsStart) => "waits to be started, so it has no log yet",
        (_, CheckStatus::Manual) => "wasn't started, so it has no log",
        (_, CheckStatus::Skipped) => "was skipped, so it has no log",
        _ => return None,
    })
}

/// What GitHub lets you re-run for the picked check, with the keys that
/// pick each, or why there's nothing.
fn reruns(detail: &Detail, check: Option<&pr::Check>) -> Result<Vec<(char, Action)>, String> {
    let Some(check) = check else {
        return Err("No check is picked".to_owned());
    };
    let Some(run) = check.run_id else {
        return Err(format!(
            "{} isn't a GitHub Actions job, so it can't be re-run from here",
            check.label()
        ));
    };
    if !detail.can_write {
        return Err(format!("You don't have write access to {}", detail.pr.repo));
    }
    let in_run = |c: &&pr::Check| c.run_id == Some(run);
    if detail
        .checks
        .iter()
        .filter(in_run)
        .any(|c| c.status == CheckStatus::Running)
    {
        return Err(format!(
            "{} is still running; GitHub re-runs a run once it's done",
            check.workflow
        ));
    }
    let workflow = if check.workflow.is_empty() {
        check.name.clone()
    } else {
        check.workflow.clone()
    };
    let mut choices = Vec::new();
    if detail
        .checks
        .iter()
        .filter(in_run)
        .any(|c| c.status == CheckStatus::Failed)
    {
        choices.push((
            'f',
            Action::Rerun {
                run,
                scope: pr::Rerun::Failed,
                name: workflow.clone(),
            },
        ));
    }
    if let Some(job) = check.job_id {
        choices.push((
            'j',
            Action::Rerun {
                run,
                scope: pr::Rerun::Job(job),
                name: check.name.clone(),
            },
        ));
    }
    choices.push((
        'a',
        Action::Rerun {
            run,
            scope: pr::Rerun::All,
            name: workflow,
        },
    ));
    Ok(choices)
}

fn copy(text: &str) {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = io::stdout();
    let _ = write!(out, "\x1b]52;c;{encoded}\x07").and_then(|_| out.flush());
}

/// Writes a program status sequence. A failed write only leaves Rex's
/// indicator stale; the view carries on.
fn send_status(sequence: &str) {
    let mut out = io::stdout();
    let _ = out.write_all(sequence.as_bytes()).and_then(|_| out.flush());
}

fn state_color(state: State) -> Color {
    match state {
        State::Open => GREEN,
        State::Draft => DIM,
        State::Merged | State::Completed => PURPLE,
        State::Closed => RED,
        State::NotPlanned => DIM,
    }
}

fn check_glyph(status: CheckStatus) -> (&'static str, Color) {
    match status {
        CheckStatus::Passed => ("✓", GREEN),
        CheckStatus::Failed => ("✗", RED),
        CheckStatus::Running | CheckStatus::NeedsStart => ("●", YELLOW),
        CheckStatus::AllowedFailure => ("!", YELLOW),
        CheckStatus::Queued => ("○", DIM),
        CheckStatus::Skipped | CheckStatus::Canceled | CheckStatus::Manual => ("–", DIM),
    }
}

fn verdict_glyph(verdict: Verdict) -> (&'static str, Color) {
    match verdict {
        Verdict::Approved => ("✓", GREEN),
        Verdict::ChangesRequested => ("✗", RED),
        Verdict::Requested => ("●", YELLOW),
        Verdict::Commented => ("○", DIM),
        Verdict::Dismissed => ("–", DIM),
        Verdict::Withdrawn => ("–", DIM),
    }
}

fn relation_color(relation: Relation) -> Color {
    match relation {
        Relation::Yours => GREEN,
        Relation::Outgoing => BLUE,
        Relation::Incoming => YELLOW,
        Relation::Other => DIM,
    }
}

/// The list: the tabs and a legend, a filter, then the shown tab's rows
/// newest first on two lines, title above and who and when below, in one
/// centered column.
fn draw_list(
    f: &mut Frame,
    list: &mut List,
    now: i64,
    ink: Option<art::Ink>,
    keys: &Keymap<PrListAction>,
) {
    let area = f.area();
    let (x, width) = column(area);
    let w = width as usize;
    let dim = Style::default().fg(DIM);
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let entries = list.entries();
    let total = entries.len();
    list.selected = list.selected.min(total.saturating_sub(1));

    // The tabs, each with how many it has, and a spinner while asking again.
    let row = area.y + 1;
    let mut tabs = Vec::new();
    list.tab_hits.clear();
    let mut at = x;
    for kind in list.kinds() {
        let on = kind == list.kind;
        let label = list.title(kind);
        let count = list.all(kind).len();
        let width = label.width() as u16;
        list.tab_hits
            .push((Rect::new(at, row, width, 1), ListHit::Kind(kind)));
        tabs.push(Span::styled(label, if on { bold } else { dim }));
        let count = if count > 0 {
            format!(" {count}")
        } else {
            String::new()
        };
        at += width + count.width() as u16 + 4;
        tabs.push(Span::styled(count, dim));
        tabs.push(Span::raw("    "));
    }
    if list.loading() {
        tabs.push(Span::styled(spinner().to_string(), dim));
    }
    // Two switches at the right, each the shown side bright and underlined,
    // the other quiet: whose rows (`@`), then open or done ones (tab). A click
    // flips either.
    let mut switch = Vec::new();
    let mut labels = Vec::new();
    for scope in [Scope::All, Scope::Assigned]
        .into_iter()
        .filter(|_| list.has_scope_switch())
    {
        if !switch.is_empty() {
            switch.push(Span::styled("  ·  ", dim));
        }
        let style = if scope == list.scope {
            bold.add_modifier(Modifier::UNDERLINED)
        } else {
            dim
        };
        labels.push((
            switch.iter().map(|s| s.content.width()).sum::<usize>(),
            scope.label(),
            ListHit::Scope(scope),
        ));
        switch.push(Span::styled(scope.label(), style));
    }
    if !switch.is_empty() {
        switch.push(Span::raw("     "));
    }
    for status in [Status::Open, Status::Done] {
        let label = status.label(list.kind);
        let on = status == list.status;
        let style = if on {
            bold.add_modifier(Modifier::UNDERLINED).fg(match status {
                Status::Open => GREEN,
                Status::Done => PURPLE,
            })
        } else {
            dim
        };
        if status == Status::Done {
            switch.push(Span::styled("  ·  ", dim));
        }
        labels.push((
            switch.iter().map(|s| s.content.width()).sum::<usize>(),
            label,
            ListHit::Status(status),
        ));
        switch.push(Span::styled(label, style));
    }
    let switch_width: usize = switch.iter().map(|s| s.content.width()).sum();
    let switch_x = x + width.saturating_sub(switch_width as u16);
    for (offset, label, hit) in labels {
        list.tab_hits.push((
            Rect::new(switch_x + offset as u16, row, label.width() as u16, 1),
            hit,
        ));
    }
    f.render_widget(
        Paragraph::new(spread(tabs, switch, w)),
        Rect::new(x, row, width, 1),
    );

    // Beside the filter: what the colors mean for open rows; for done ones,
    // a sparkline of the last twelve weeks.
    let truncated = list.truncated();
    let mut aside = Vec::new();
    if truncated {
        aside.push(Span::styled("Partial list", dim));
    }
    match list.status {
        Status::Open if list.me.is_some() => {
            for relation in Relation::ALL {
                if entries.iter().any(|e| list.relation(e) == relation) {
                    if !aside.is_empty() {
                        aside.push(Span::raw("   "));
                    }
                    aside.push(Span::styled(
                        "● ",
                        Style::default().fg(relation_color(relation)),
                    ));
                    aside.push(Span::styled(relation.label(), dim));
                }
            }
        }
        Status::Open => {}
        Status::Done if truncated => {}
        Status::Done => {
            let weeks = weekly(&list.all(list.kind), now, SPARK_WEEKS);
            let most = weeks.iter().copied().max().unwrap_or(0);
            if most > 0 {
                for count in &weeks {
                    let (bar, style) = match count {
                        0 => ("▁", dim),
                        n => (
                            SPARK[(n * (SPARK.len() - 1)).div_ceil(most)],
                            Style::default().fg(PURPLE),
                        ),
                    };
                    aside.push(Span::styled(bar, style));
                }
                let sum: usize = weeks.iter().sum();
                let verb = match list.kind {
                    Kind::Pull => "merged",
                    Kind::Issue => "closed",
                };
                aside.push(Span::styled(
                    format!("  {sum} {verb} in {SPARK_WEEKS} weeks"),
                    dim,
                ));
            }
        }
    }
    let field = if list.typed.is_empty() {
        vec![
            Span::styled("/  ", dim),
            Span::styled("▏", bold),
            Span::styled("Filter by title, repository, number or author", dim),
        ]
    } else {
        let (before, after) = list.typed.shown(w.saturating_sub(5));
        vec![
            Span::styled("/  ", dim),
            Span::raw(before),
            Span::styled("▏", bold),
            Span::raw(after),
        ]
    };
    let used: usize = field.iter().chain(&aside).map(|s| s.content.width()).sum();
    if used + 2 >= w && !truncated {
        aside.clear();
    }
    f.render_widget(
        Paragraph::new(spread(field, aside, w)),
        Rect::new(x, area.y + 3, width, 1),
    );

    let top = area.y + 5;
    let bottom = (area.y + area.height).saturating_sub(2);
    let room = bottom.saturating_sub(top) as usize;

    if total == 0 {
        list.shown.clear();
        list.selection = None;
        let what = list.title(list.kind).to_lowercase();
        let state = list.status.label(list.kind).to_lowercase();
        let text = if list.loading() {
            let your = if list.has_scope_switch() { "your " } else { "" };
            format!("{}  Loading {your}{state} {what}", spinner())
        } else if let Some(e) = list.failure().filter(|_| list.typed.is_empty()) {
            e
        } else if truncated {
            format!("No {state} {what} match in the pages leaf read. The repository may have more.")
        } else if list.typed.is_empty() && list.scope == Scope::Assigned {
            format!("No {state} {what} are assigned to you.")
        } else if list.typed.is_empty() {
            if list.has_scope_switch() {
                format!("No {state} {what} concern you.")
            } else {
                format!("No {state} {what} in this repository.")
            }
        } else {
            format!("Nothing matches “{}”.", list.typed.text())
        };
        if let (true, Some(ink)) = (list.loading(), ink) {
            let field = Rect::new(area.x, top + 2, area.width, room.saturating_sub(2) as u16);
            art::field(f.buffer_mut(), field, ink, Field::Ripple, art::clock());
        }
        let lines: Vec<Line> = wrap(&text, w).into_iter().map(Line::from).collect();
        f.render_widget(
            Paragraph::new(lines).style(dim),
            Rect::new(x, top + 1, width, room.saturating_sub(1) as u16),
        );
    } else {
        // Every line of the list, and the row index each belongs to.
        let mut lines: Vec<(Line<'static>, Option<usize>)> = Vec::new();
        let mut group = None;
        for (index, entry) in entries.iter().enumerate() {
            // Done rows fall under when they ended: Today, Yesterday, …
            if let Some(ended) = entry.ended.as_ref().filter(|_| list.status == Status::Done) {
                let here = age_group(&ended.at, now);
                if group != Some(here) {
                    if group.is_some() {
                        lines.push((Line::default(), None));
                    }
                    group = Some(here);
                    let count = entries
                        .iter()
                        .filter(|e| e.ended.as_ref().map(|e| age_group(&e.at, now)) == Some(here))
                        .count();
                    lines.push((group_heading(here, count, w), None));
                }
            }
            let picked = index == list.selected;
            let bar = if picked { "▌ " } else { "  " };
            let (glyph, color) = match (&entry.ended, list.status) {
                (Some(ended), Status::Done) => ending_glyph(ended.how),
                _ => (
                    if entry.draft { "○" } else { "●" },
                    relation_color(list.relation(entry)),
                ),
            };
            let name = entry.pr.repo.rsplit('/').next().unwrap_or(&entry.pr.repo);
            lines.push((
                spread(
                    vec![
                        Span::styled(bar, bold),
                        Span::styled(format!("{glyph}  "), Style::default().fg(color)),
                        Span::styled(
                            entry.title.clone(),
                            if picked { bold } else { Style::default() },
                        ),
                    ],
                    vec![Span::styled(
                        format!("{name} {}", entry.pr.number_label()),
                        dim,
                    )],
                    w,
                ),
                Some(index),
            ));
            let about = match (&entry.ended, list.status) {
                // The author in their relation's color, so whose it was
                // still reads without the open list's dot.
                (Some(Ended { how, at }), Status::Done) => vec![
                    Span::raw("     "),
                    Span::styled(
                        entry.author.clone(),
                        Style::default().fg(relation_color(list.relation(entry))),
                    ),
                    Span::styled(format!(" · {} {}", how.verb(), pr::ago(at, now)), dim),
                ],
                _ => {
                    let mut about = format!("{} · {}", entry.author, pr::ago(&entry.updated, now));
                    if entry.draft {
                        about.push_str(" · draft");
                    }
                    vec![Span::raw("     "), Span::styled(about, dim)]
                }
            };
            lines.push((Line::from(about), Some(index)));
        }
        // Scroll so the picked row stays in view.
        let first_of = |wanted: usize| lines.iter().position(|(_, i)| *i == Some(wanted));
        let at = first_of(list.selected).unwrap_or(0);
        // A group's heading stays in view above its first row.
        let from = match at.checked_sub(1).map(|above| &lines[above]) {
            Some((_, None)) => at - 1,
            _ => at,
        };
        let skip = (at + 2).saturating_sub(room).min(from);
        list.hits.clear();
        let mut shown = Vec::new();
        for (y, (line, owner)) in lines.into_iter().skip(skip).take(room).enumerate() {
            if let Some(owner) = owner {
                let row = top + y as u16;
                match list.hits.last_mut() {
                    Some(hit) if hit.2 == owner => hit.1 = row,
                    _ => list.hits.push((row, row, owner)),
                }
            }
            shown.push(line);
        }
        let drawn: Vec<Line> = shown
            .iter()
            .enumerate()
            .map(
                |(index, line)| match list.selection.and_then(|s| s.columns(index)) {
                    Some((from, to)) => highlight(line, from, to),
                    None => line.clone(),
                },
            )
            .collect();
        list.shown = shown;
        list.shown_area = Rect::new(x, top, width, room as u16);
        f.render_widget(Paragraph::new(drawn), list.shown_area);
    }

    let flip = list.status.other().label(list.kind).to_lowercase();
    let scope = list.scope.other().label().to_lowercase();
    let copy_number = format!(
        "copy {}",
        list.slots
            .first()
            .map_or(Forge::GitHub, |slot| slot.source.forge())
            .sign()
    );
    let footer = match (list.failure(), &list.note) {
        (_, Some(note)) => Line::from(Span::styled(clip(note, w), dim)),
        (Some(e), None) if total > 0 => Line::from(Span::styled(clip(&e, w), dim)),
        _ => {
            let mut offers: Vec<(String, &str)> = vec![
                ("↑↓".to_owned(), "move"),
                ("enter".to_owned(), "open"),
                (keys.first(PrListAction::SwitchStatus), &flip),
            ];
            if list.has_scope_switch() {
                offers.push((keys.first(PrListAction::Scope), &scope));
            }
            if list.kinds().len() > 1 {
                offers.push((
                    keys.label(PrListAction::SwitchKind).replace('/', ""),
                    "pulls · issues",
                ));
            }
            offers.extend([
                ("type".to_owned(), "filter"),
                (keys.first(PrListAction::CopyNumber), &copy_number),
                (keys.first(PrListAction::Reload), "reload"),
                ("esc".to_owned(), "quit"),
            ]);
            keys_line(&offers, w)
        }
    };
    if let Some(ink) = ink {
        art::chrome(f.buffer_mut(), area, x, width, 4, ink);
    }
    f.render_widget(
        Paragraph::new(footer),
        Rect::new(x, (area.y + area.height).saturating_sub(1), width, 1),
    );
}

/// How many weeks the done list's sparkline covers, and its bars.
const SPARK_WEEKS: usize = 12;
const SPARK: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

/// How many rows ended in each of the last `weeks` weeks, oldest first;
/// the last is the seven days up to `now`.
fn weekly(entries: &[Entry], now: i64, weeks: usize) -> Vec<usize> {
    const WEEK: i64 = 7 * 86_400;
    let mut counts = vec![0; weeks];
    for at in entries
        .iter()
        .filter_map(|e| e.ended.as_ref().and_then(|e| pr::seconds(&e.at)))
    {
        let ago = (now - at).max(0) / WEEK;
        if let Some(slot) = usize::try_from(ago)
            .ok()
            .and_then(|ago| weeks.checked_sub(ago + 1))
        {
            counts[slot] += 1;
        }
    }
    counts
}

/// The done list's groups, by how long ago a row ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgeGroup {
    Today,
    Yesterday,
    ThisWeek,
    ThisMonth,
    ThisYear,
    Older,
}

impl AgeGroup {
    fn label(self) -> &'static str {
        match self {
            AgeGroup::Today => "Today",
            AgeGroup::Yesterday => "Yesterday",
            AgeGroup::ThisWeek => "This week",
            AgeGroup::ThisMonth => "This month",
            AgeGroup::ThisYear => "This year",
            AgeGroup::Older => "Older",
        }
    }
}

/// Which group a time falls in, counting whole days (UTC) back from `now`.
fn age_group(iso: &str, now: i64) -> AgeGroup {
    let Some(then) = pr::seconds(iso) else {
        return AgeGroup::Older;
    };
    match now.div_euclid(86_400) - then.div_euclid(86_400) {
        ..=0 => AgeGroup::Today,
        1 => AgeGroup::Yesterday,
        2..=6 => AgeGroup::ThisWeek,
        7..=30 => AgeGroup::ThisMonth,
        31..=364 => AgeGroup::ThisYear,
        _ => AgeGroup::Older,
    }
}

/// A group's heading: its name, a quiet rule, and how many rows it holds.
fn group_heading(group: AgeGroup, count: usize, width: usize) -> Line<'static> {
    let label = group.label();
    let count = count.to_string();
    let rule = width.saturating_sub(label.width() + count.width() + 4);
    Line::from(vec![
        Span::styled(
            format!("  {label} "),
            Style::default().fg(DIM).add_modifier(Modifier::BOLD),
        ),
        Span::styled("─".repeat(rule), Style::default().fg(DIM)),
        Span::styled(format!(" {count}"), Style::default().fg(DIM)),
    ])
}

/// How a done row ended, as its glyph and color: merged and completed in
/// purple, as GitHub shows them; not planned quiet.
fn ending_glyph(how: Ending) -> (&'static str, Color) {
    match how {
        Ending::Merged => ("◆", PURPLE),
        Ending::Completed => ("✓", PURPLE),
        Ending::NotPlanned => ("⊘", DIM),
    }
}

/// Key hints, as many as fit: the key, then what it does, quieter.
fn keys_line(keys: &[(String, &str)], width: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let mut used = 0;
    for (key, what) in keys {
        let gap = if spans.is_empty() { 0 } else { 3 };
        let needed = gap + key.width() + 1 + what.width();
        if used + needed > width {
            break;
        }
        if gap > 0 {
            spans.push(Span::raw("   "));
        }
        spans.push(Span::raw(key.clone()));
        spans.push(Span::styled(format!(" {what}"), Style::default().fg(DIM)));
        used += needed;
    }
    Line::from(spans)
}

/// `left` and `right` on one line `width` wide, `left` cut short to make room.
/// A cut leaves two columns before `right`: many fonts draw the ellipsis wider
/// than its column, over the one after it.
fn spread(left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let right_width: usize = right.iter().map(|s| s.content.width()).sum();
    let left_width: usize = left.iter().map(|s| s.content.width()).sum();
    let whole = left_width < width.saturating_sub(right_width);
    let room = width.saturating_sub(right_width + if whole { 1 } else { 2 });
    let mut spans = Vec::new();
    let mut used = 0;
    for span in left {
        let w = span.content.width();
        // A cut line keeps a column for its ellipsis.
        if whole || used + w < room {
            used += w;
            spans.push(span);
        } else {
            let cut = clip(&format!("{}…", span.content), room.saturating_sub(used));
            used += cut.width();
            spans.push(Span::styled(cut, span.style));
            break;
        }
    }
    spans.push(Span::raw(
        " ".repeat(width.saturating_sub(used + right_width)),
    ));
    spans.extend(right);
    Line::from(spans)
}

/// The start of `text` that fits `room` columns, with an ellipsis when cut.
fn clip(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 1;
    for c in text.chars() {
        used += c.width().unwrap_or(0);
        if used > room {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// A line's text, as drawn.
fn plain(line: &Line) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// The part of `text` drawn in columns `from..to`.
fn columns(text: &str, from: u16, to: u16) -> String {
    let mut col = 0u16;
    let mut out = String::new();
    for c in text.chars() {
        let w = c.width().unwrap_or(0) as u16;
        if col >= from && col < to {
            out.push(c);
        }
        col = col.saturating_add(w);
    }
    out
}

/// `line` with columns `from..to` reversed, to show them selected.
fn highlight(line: &Line<'static>, from: u16, to: u16) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut col = 0u16;
    for span in &line.spans {
        let mut run = String::new();
        let mut run_selected = None;
        for c in span.content.chars() {
            let selected = col >= from && col < to;
            if run_selected.is_some_and(|s| s != selected) {
                let style = if run_selected == Some(true) {
                    span.style.add_modifier(Modifier::REVERSED)
                } else {
                    span.style
                };
                spans.push(Span::styled(std::mem::take(&mut run), style));
            }
            run_selected = Some(selected);
            run.push(c);
            col = col.saturating_add(c.width().unwrap_or(0) as u16);
        }
        if !run.is_empty() {
            let style = if run_selected == Some(true) {
                span.style.add_modifier(Modifier::REVERSED)
            } else {
                span.style
            };
            spans.push(Span::styled(run, style));
        }
    }
    // A selection past the line's end takes in the line break, as the reader shows it.
    if to == u16::MAX && from <= col {
        spans.push(Span::styled(
            " ",
            Style::default().add_modifier(Modifier::REVERSED),
        ));
    }
    Line::from(spans)
}

/// The page's column: at most `PAGE_WIDTH` wide, centered, with a margin.
fn column(area: Rect) -> (u16, u16) {
    let width = area.width.saturating_sub(6).min(PAGE_WIDTH);
    (area.x + (area.width - width) / 2, width)
}

#[allow(clippy::too_many_arguments)]
fn draw_page(
    f: &mut Frame,
    page: &mut Page,
    gallery: &mut Gallery,
    logs: &Logs,
    now: i64,
    refreshing: bool,
    look: &Look,
    keys: &Keymap<PrAction>,
) {
    let ink = look.ink();
    let area = f.area();
    let (x, width) = column(area);
    let w = width as usize;
    let dim = Style::default().fg(DIM);
    let bold = Style::default().add_modifier(Modifier::BOLD);

    let detail = match &page.detail {
        Load::Ready(detail) => detail,
        Load::Loading | Load::Failed(_) => {
            page.header.clear();
            page.header_area = Rect::default();
            let lines: Vec<Line> = match &page.detail {
                Load::Failed(e) => wrap(e, w).into_iter().map(Line::from).collect(),
                _ => vec![Line::from(vec![
                    Span::raw(format!("{}  ", spinner())),
                    Span::styled(format!("Loading {}", page.pr.label()), dim),
                ])],
            };
            let height = lines.len() as u16;
            let top = area.y + area.height.saturating_sub(height) / 2;
            let indent = if matches!(page.detail, Load::Loading) {
                let text_width = page.pr.label().width() as u16 + 11;
                let indent = x + width.saturating_sub(text_width) / 2;
                // A moving field while it loads, the words on a plate over it.
                if let Some(ink) = ink {
                    let field =
                        Rect::new(area.x, area.y, area.width, area.height.saturating_sub(2));
                    art::field(f.buffer_mut(), field, ink, Field::Ripple, art::clock());
                    let plate = Rect::new(
                        indent.saturating_sub(3),
                        top.saturating_sub(1),
                        text_width + 6,
                        3,
                    )
                    .intersection(area);
                    f.render_widget(Clear, plate);
                    art::surface(f.buffer_mut(), plate, ink);
                    art::shadow(f.buffer_mut(), plate, ink);
                }
                indent
            } else {
                x
            };
            f.render_widget(
                Paragraph::new(lines),
                Rect::new(indent, top, width, height.min(area.height)),
            );
            footer(f, page, area, x, width, keys);
            return;
        }
    };

    // The header: the title, one quiet line about it, then the tabs.
    let mut header = vec![Line::default()];
    for line in wrap(&detail.title, w).into_iter().take(2) {
        header.push(Line::from(Span::styled(line, bold)));
    }
    let mut meta = vec![
        Span::styled(
            format!("● {}", detail.state.label()),
            Style::default().fg(state_color(detail.state)),
        ),
        Span::styled(
            format!(
                "   {} · {} · {}",
                detail.pr.label(),
                detail.author,
                pr::ago(&detail.updated, now)
            ),
            dim,
        ),
    ];
    if refreshing {
        meta.push(Span::styled(format!("   {}", spinner()), dim));
    }
    let label_x = x + format!("● {}   ", detail.state.label()).width() as u16;
    let label_width = (detail.pr.label().width() as u16).min((x + width).saturating_sub(label_x));
    page.number_hit = Some(Rect::new(
        label_x,
        area.y + header.len() as u16,
        label_width,
        1,
    ));
    let size = match detail.kind {
        Kind::Pull => vec![
            Span::styled(format!("+{}", detail.additions), Style::default().fg(GREEN)),
            Span::raw(" "),
            Span::styled(format!("−{}", detail.deletions), Style::default().fg(RED)),
        ],
        Kind::Issue => {
            let comments = detail
                .timeline
                .iter()
                .filter(|e| matches!(e.kind, EventKind::Comment { .. }))
                .count();
            match comments {
                0 => Vec::new(),
                1 => vec![Span::styled("1 comment", dim)],
                n => vec![Span::styled(format!("{n} comments"), dim)],
            }
        }
    };
    header.push(spread(meta, size, w));
    header.push(Line::default());
    let tabs_row = area.y + header.len() as u16;
    let mut tabs = Vec::new();
    page.tab_hits.clear();
    let mut at = x;
    let comment_count = detail
        .timeline
        .iter()
        .filter(|e| quoted(e).is_some())
        .count();
    let comments_label = match comment_count {
        0 => "Comments".to_owned(),
        n => format!("Comments {n}"),
    };
    let tab_labels = [
        ("Summary", TabHit::Summary, page.tab == Tab::Summary),
        ("Timeline", TabHit::Timeline, page.tab == Tab::Timeline),
        (
            comments_label.as_str(),
            TabHit::Comments,
            page.tab == Tab::Comments,
        ),
        ("Code", TabHit::Code, false),
        ("Checks", TabHit::Checks, page.tab == Tab::Checks),
    ];
    let shown_tabs = match page.kind {
        Kind::Pull => &tab_labels[..],
        Kind::Issue => &tab_labels[..3],
    };
    for &(label, hit, on) in shown_tabs {
        let text = if hit == TabHit::Code && page.code {
            format!("{} Code", spinner())
        } else {
            label.to_owned()
        };
        let width = text.width() as u16;
        page.tab_hits.push((Rect::new(at, tabs_row, width, 1), hit));
        at += width + 4;
        tabs.push(Span::styled(text, if on { bold } else { dim }));
        tabs.push(Span::raw("    "));
    }
    let checks = match detail.checks_line() {
        Some((status, words)) => {
            let (glyph, color) = check_glyph(status);
            vec![
                Span::styled(format!("{glyph} "), Style::default().fg(color)),
                Span::styled(words, dim),
            ]
        }
        None => Vec::new(),
    };
    header.push(spread(tabs, checks, w));
    let inline_notice = match detail.inline_comments {
        pr::InlineComments::Complete => None,
        pr::InlineComments::Stale => Some("Line comments not refreshed. Showing saved results."),
        pr::InlineComments::Unavailable => Some("Line comments unavailable"),
        pr::InlineComments::Partial => {
            Some("Showing part of the activity. Open it in your browser for the rest.")
        }
    };
    header.push(inline_notice.map_or_else(Line::default, |notice| {
        Line::from(Span::styled(notice, Style::default().fg(YELLOW)))
    }));

    let header_height = header.len() as u16;
    page.header_area = Rect::new(x, area.y, width, header_height.min(area.height));
    let shown: Vec<Line> = header
        .iter()
        .enumerate()
        .map(
            |(index, line)| match page.selection.and_then(|s| s.columns(index)) {
                Some((from, to)) => highlight(line, from, to),
                None => line.clone(),
            },
        )
        .collect();
    f.render_widget(Paragraph::new(shown), page.header_area);
    page.header = header;

    // The body scrolls between the header and the footer.
    let footer_height = footer_height(page, width);
    let body_top = area.y + header_height;
    let body_height = (area.y + area.height)
        .saturating_sub(body_top + footer_height + 1)
        .max(1);
    page.body_area = Rect::new(x, body_top, width, body_height);
    let job = page.log_key().and_then(|job| logs.jobs.get(&job));
    if let (false, Some(Load::Ready(log))) = (page.log_init, job) {
        let (steps, groups, pick) = job_opening(log);
        page.open_steps = steps;
        // With `e` on, every group is open already; one in the set would close.
        page.open_groups = if page.expanded {
            HashSet::new()
        } else {
            groups
        };
        page.pick = pick;
        page.log_init = true;
        page.jump = true;
    }
    let stamp = match page.tab {
        Tab::Checks => {
            let mut hasher = DefaultHasher::new();
            (page.check, page.log, page.pick, logs.generation).hash(&mut hasher);
            let mut open: Vec<_> = page.open_steps.iter().collect();
            open.sort();
            open.hash(&mut hasher);
            let mut groups: Vec<_> = page.open_groups.iter().collect();
            groups.sort();
            groups.hash(&mut hasher);
            let mut opened: Vec<_> = page.opened.iter().collect();
            opened.sort();
            opened.hash(&mut hasher);
            // Running checks count their seconds.
            if pr::any_running(&detail.checks) || page.left.is_some() {
                now.hash(&mut hasher);
            }
            hasher.finish()
        }
        _ => 0,
    };
    // Pictures fetched while this page is laid out may be kept only as it allows.
    let uploads = match &page.detail {
        Load::Ready(detail) => detail.uploads.as_ref(),
        _ => None,
    };
    gallery.draw_for(page.pr.host.forge(), uploads);
    let colors = MarkdownColors::uniform(look.colors());
    let key = (
        width,
        page.tab,
        page.expanded,
        gallery.generation,
        stamp,
        colors,
    );
    if page.cache.as_ref().is_none_or(|(k, _)| *k != key) {
        // A picture or diagram that arrived moves the rows under a selection,
        // so what was selected no longer says what the reader picked.
        if page
            .cache
            .as_ref()
            .is_some_and(|(k, _)| k.3 != gallery.generation)
        {
            page.selection = None;
            page.dragging = false;
        }
        let count = list_rows(&detail.checks, &page.opened).len();
        page.check = page.check.min(count.saturating_sub(1));
        let body = match page.tab {
            Tab::Summary => summary(detail, w, gallery, colors),
            Tab::Timeline => {
                let listed = timeline(detail, w, now, page.expanded, page.focus, gallery, colors);
                page.starts = listed.starts;
                Body {
                    lines: listed.lines,
                    figures: listed.figures,
                }
            }
            Tab::Comments => {
                let listed = comments(detail, w, now, page.focus, page.expanded, gallery, colors);
                page.starts = listed.starts;
                Body {
                    lines: listed.lines,
                    figures: listed.figures,
                }
            }
            Tab::Checks => match page.log {
                Some(_) => {
                    let view = job_view(page.log_check(), job, page, w, now);
                    page.fold_rows = view.rows;
                    page.step_errors = view.errors;
                    page.numbered = view.numbered;
                    Body {
                        lines: view.lines,
                        figures: Vec::new(),
                    }
                }
                None => {
                    let (lines, rows) = checks_tab(detail, page.check, &page.opened, w, now);
                    page.check_rows = rows;
                    page.drawn_check = page.check;
                    Body {
                        lines,
                        figures: Vec::new(),
                    }
                }
            },
        };
        page.cache = Some((key, body));
    }
    if page.tab == Tab::Checks && page.log.is_some() {
        if let Some((step, number, below)) = page.place.take()
            && let Some((row, ..)) = page
                .numbered
                .iter()
                .find(|(_, of, at)| *of == step && *at >= number)
        {
            page.scroll = row.saturating_sub(below);
        }
        let rows = body_height as usize;
        let header = page
            .fold_rows
            .iter()
            .find(|(_, fold)| *fold == page.pick)
            .map(|(row, _)| *row);
        // A job opens on its failed step, scrolled to its last error with the output before it.
        if let Some(header) = header.filter(|_| page.jump) {
            page.jump = false;
            page.follow = false;
            page.scroll = header.saturating_sub(1);
            if let Some(&error) = page.step_errors.get(&page.pick.step())
                && error + 3 > page.scroll + rows
            {
                page.scroll = (error + 3).saturating_sub(rows);
            }
        }
        if let Some(header) = header.filter(|_| std::mem::take(&mut page.follow)) {
            page.scroll = page.scroll.min(header.saturating_sub(1));
            if header >= page.scroll + rows {
                page.scroll = header + 1 - rows;
            }
        }
    }
    // Keep the picked check, and its workflow's heading above it, in view.
    if std::mem::take(&mut page.follow)
        && page.tab == Tab::Checks
        && page.log.is_none()
        && let Some(&(row, _)) = page.check_rows.iter().find(|(_, i)| *i == page.check)
    {
        let rows = body_height as usize;
        page.scroll = page.scroll.min(row.saturating_sub(2));
        if row >= page.scroll + rows {
            page.scroll = row + 1 - rows;
        }
    }
    let Some((_, body)) = page.cache.as_ref() else {
        return;
    };
    // The picked comment comes into view a line below the top.
    if std::mem::take(&mut page.reveal)
        && let Some(start) = page.focus.and_then(|i| page.starts.get(i))
    {
        page.scroll = start.saturating_sub(1);
    }
    let last = body.lines.len().saturating_sub(body_height as usize);
    page.scroll = page.scroll.min(last);
    page.end = last;
    let visible: Vec<Line> = body
        .lines
        .iter()
        .enumerate()
        .skip(page.scroll)
        .take(body_height as usize)
        .map(|(index, line)| {
            match page
                .selection
                .and_then(|s| s.columns(page.header.len() + index))
            {
                Some((from, to)) => highlight(line, from, to),
                None => line.clone(),
            }
        })
        .collect();
    f.render_widget(Paragraph::new(visible), page.body_area);

    // Pictures go over the rows held for them; until they arrive, a quiet note does.
    for figure in &body.figures {
        let row = figure.top;
        let on_screen =
            row + (figure.rows as usize) > page.scroll && row < page.scroll + body_height as usize;
        if !on_screen {
            continue;
        }
        match gallery.shown(&figure.href) {
            Shown::Image | Shown::Video => gallery.place(figure, page.body_area, page.scroll),
            state => {
                let note = if state == Shown::Loading {
                    format!("{}  loading", spinner())
                } else {
                    "▣  couldn't show this · click to open it".to_owned()
                };
                let y = row.max(page.scroll) - page.scroll;
                let note_x = x + figure.x + figure.cols.saturating_sub(note.width() as u16) / 2;
                f.render_widget(
                    Paragraph::new(Span::styled(note.clone(), dim)),
                    Rect::new(
                        note_x,
                        body_top + y as u16,
                        (note.width() as u16).min(width),
                        1,
                    ),
                );
            }
        }
    }

    if let Some(ink) = ink {
        art::chrome(
            f.buffer_mut(),
            area,
            x,
            width,
            header_height.saturating_sub(1),
            ink,
        );
    }
    footer(f, page, area, x, width, keys);
    if let Mode::Help = page.mode {
        draw_help(f, area, page.kind, page.pr.host.forge(), ink, keys);
    }
}

fn footer_height(page: &Page, width: u16) -> u16 {
    match &page.mode {
        Mode::Compose { text, .. } => {
            let body: String = text.iter().collect();
            (wrap(&body, width as usize).len().max(1) as u16 + 2).min(10)
        }
        _ => 1,
    }
}

fn footer(f: &mut Frame, page: &Page, area: Rect, x: u16, width: u16, keys: &Keymap<PrAction>) {
    let offers = Footers(keys);
    let dim = Style::default().fg(DIM);
    let accent = Style::default().add_modifier(Modifier::BOLD);
    let y = area.y + area.height.saturating_sub(1);
    let methods = match &page.detail {
        Load::Ready(detail) => detail.methods.clone(),
        _ => Vec::new(),
    };
    let base = match &page.detail {
        Load::Ready(detail) => detail.base.clone(),
        _ => String::new(),
    };
    let line = match &page.mode {
        Mode::Compose {
            text,
            cursor,
            reply,
            refused,
        } => {
            let height = footer_height(page, width);
            let top = y + 1 - height;
            let title = match reply {
                Some(who) => format!("Reply to {who} on #{}", page.pr.number),
                None => format!("Comment on #{}", page.pr.number),
            };
            // Why enter didn't send, until the next key; else the keys.
            let hint = match refused {
                Some(why) => Span::styled(format!("   {why}"), Style::default().fg(RED)),
                None => Span::styled(
                    format!(
                        "   enter send · {} new line · esc cancel",
                        crate::keyboard::newline()
                    ),
                    dim,
                ),
            };
            let mut lines = vec![
                Line::default(),
                Line::from(vec![Span::styled(title, accent), hint]),
            ];
            let mut body: String = text[..*cursor].iter().collect();
            body.push('▏');
            body.extend(&text[*cursor..]);
            let (wrapped, caret) = wrap_at(&body, width as usize, *cursor);
            let caret = lines.len() + caret;
            for line in wrapped {
                lines.push(Line::from(line));
            }
            // The last rows show, unless the cursor is above them.
            let skip = lines.len().saturating_sub(height as usize).min(caret);
            let rect = Rect::new(x, top.saturating_sub(1), width, height + 1);
            f.render_widget(Clear, rect);
            f.render_widget(
                Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()),
                rect,
            );
            return;
        }
        Mode::Rerun(choices) => {
            let mut spans = Vec::new();
            for (key, action) in choices {
                if let Action::Rerun { scope, .. } = action {
                    spans.push(Span::styled(format!("{key} "), accent));
                    spans.push(Span::styled(format!("{}   ", scope.label()), dim));
                }
            }
            spans.push(Span::styled("esc cancel", dim));
            Line::from(spans)
        }
        Mode::Merge => {
            let mut spans = vec![Span::styled(format!("Merge into {base}   "), accent)];
            for method in &methods {
                spans.push(Span::styled(format!("{} ", method.key()), accent));
                spans.push(Span::styled(format!("{}   ", method.label()), dim));
            }
            spans.push(Span::styled("esc cancel", dim));
            Line::from(spans)
        }
        Mode::Close => {
            let mut spans = vec![Span::styled(
                format!("Close #{} as   ", page.pr.number),
                accent,
            )];
            for reason in CloseReason::ALL {
                spans.push(Span::styled(format!("{} ", reason.key()), accent));
                spans.push(Span::styled(format!("{}   ", reason.label()), dim));
            }
            spans.push(Span::styled("esc cancel", dim));
            Line::from(spans)
        }
        Mode::Confirm(action) => {
            let question = match action {
                Action::Merge(method) => {
                    format!("{} #{} into {base}?", method.label(), page.pr.number)
                }
                Action::Close => format!("Close #{}?", page.pr.number),
                Action::CloseAs(reason) => {
                    format!("Close #{} as {}?", page.pr.number, reason.label())
                }
                Action::Reopen => format!("Reopen #{}?", page.pr.number),
                Action::Draft => format!("Convert #{} to a draft?", page.pr.number),
                Action::Approve => format!("Approve #{}?", page.pr.number),
                Action::Ready => format!("Mark #{} ready for review?", page.pr.number),
                Action::Comment(_) => "Post the comment?".to_owned(),
                Action::Rerun { scope, name, .. } => match scope {
                    pr::Rerun::Failed => format!("Re-run failed jobs in {name}?"),
                    pr::Rerun::Job(_) => format!("Re-run {name}?"),
                    pr::Rerun::All => format!("Re-run all jobs in {name}?"),
                },
            };
            Line::from(vec![
                Span::styled(question, accent),
                Span::styled("   enter confirm · esc cancel", dim),
            ])
        }
        Mode::Normal | Mode::Help => match (&page.busy, &page.toast) {
            (Some(busy), _) => Line::from(vec![
                Span::raw(format!("{} ", spinner())),
                Span::styled(busy.clone(), accent),
            ]),
            (None, Some(toast)) if !toast.is_empty() => Line::from(toast.clone()),
            _ if page.code => Line::from(Span::styled(
                format!("{} Loading the diff…", spinner()),
                dim,
            )),
            _ if page.tab == Tab::Checks
                && page.log.is_none()
                && let Some(Row::Rest(stage)) = page.picked_row() =>
            {
                let open = page.opened.contains(&stage);
                keys_line(&offers.fold(open), width as usize)
            }
            _ if page.tab == Tab::Checks
                && let Some(check) = page.log_check().filter(|c| c.project.is_some()) =>
            {
                let offered = if page.log.is_some() {
                    offers.gitlab_log(page.expanded)
                } else {
                    offers.pipeline(no_log(check).is_none(), check.url.is_some())
                };
                keys_line(&offered, width as usize)
            }
            _ if page.pr.read_only() => keys_line(&offers.read_only(), width as usize),
            _ if page.tab == Tab::Comments => keys_line(&offers.comments(), width as usize),
            _ if page.tab == Tab::Checks && page.log.is_some() => {
                keys_line(&offers.log(page.expanded), width as usize)
            }
            _ if page.tab == Tab::Checks => keys_line(&offers.checks(), width as usize),
            _ if page.focus.is_some() => keys_line(&offers.focused(), width as usize),
            _ => match page.kind {
                Kind::Pull => keys_line(&offers.pull(), width as usize),
                Kind::Issue => keys_line(&offers.issue(), width as usize),
            },
        },
    };
    f.render_widget(Paragraph::new(line), Rect::new(x, y, width, 1));
}

/// The keys as `[keys.pr]` binds them, so a rebound key shows here too.
fn help_rows(kind: Kind, forge: Forge, keys: &Keymap<PrAction>) -> Vec<(String, &'static str)> {
    use PrAction as A;
    let read_only = forge.read_only();
    let first = |action| keys.first(action);
    let join = |actions: &[PrAction]| {
        actions
            .iter()
            .map(|action| keys.first(*action))
            .filter(|key| !key.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let tabs = format!(
        "{}{}, {}",
        keys.arrow(A::LeftTab),
        keys.arrow(A::RightTab),
        first(A::NextTab)
    );
    let scroll = format!(
        "{}, {}",
        keys.pair(A::Down, A::Up),
        keys.pair(A::HalfScreenDown, A::HalfScreenUp)
    );
    let screens = format!(
        "{}, {}",
        keys.pair(A::ScreenDown, A::ScreenUp),
        keys.pair(A::Top, A::Bottom)
    );
    let pick = format!(
        "{} {}, {}",
        first(A::NextComment),
        first(A::PreviousComment),
        first(A::Reply)
    );
    let on_comments = format!("{} on Comments", keys.pair(A::Down, A::Up));
    let quit = join(&[A::Quit, A::Escape]);
    let mut rows = match (kind, read_only) {
        (kind, true) => vec![
            (
                tabs,
                if kind == Kind::Pull {
                    "Summary, Timeline, Comments, Code, Checks"
                } else {
                    "Summary, Timeline, Comments"
                },
            ),
            (scroll, "scroll a line, half a screen"),
            (screens, "a screen, top and bottom"),
            ("drag".to_owned(), "select text; it's copied"),
            (
                first(A::Expand),
                if forge == Forge::GitLab && kind == Kind::Pull {
                    "long comments, or every stage"
                } else {
                    "expand long comments and quotes"
                },
            ),
            (on_comments, "pick the next or previous comment"),
            (
                first(A::Open),
                if forge == Forge::GitLab {
                    "open on GitLab"
                } else {
                    "open on Forgejo"
                },
            ),
            (join(&[A::Copy, A::CopyNumber]), "copy the link, number"),
            (first(A::Reload), "reload"),
            (quit, "back to the list, or quit"),
        ],
        (Kind::Pull, false) => vec![
            (tabs, "Summary, Timeline, Comments, Code, Checks"),
            (
                join(&[A::Summary, A::Timeline, A::Comments, A::Code, A::Checks]),
                "the same tabs",
            ),
            (
                format!(
                    "{}{}, {}",
                    keys.arrow(A::Up),
                    keys.arrow(A::Down),
                    first(A::OpenLog)
                ),
                "Checks: a job's steps and log",
            ),
            (scroll, "scroll a line, half a screen"),
            (screens, "a screen, top and bottom"),
            ("drag".to_owned(), "select text; it's copied"),
            ("click".to_owned(), "a picture opens it, a video plays"),
            (
                first(A::Expand),
                "long comments and quotes, or a job's groups",
            ),
            (first(A::Merge), "merge: squash, merge commit or rebase"),
            (first(A::Close), "close, or reopen a closed one"),
            (
                join(&[A::Ready, A::Rerun]),
                "ready or draft; on Checks, re-run",
            ),
            (first(A::Approve), "approve"),
            (first(A::Comment), "comment"),
            (pick, "pick a comment, reply quoting it"),
            (on_comments, "pick the next or previous comment"),
            (
                join(&[A::Open, A::OpenCheck]),
                "open on GitHub, or the picked check",
            ),
            (
                join(&[A::Copy, A::CopyLink, A::CopyNumber]),
                "copy the checkout command, link, number",
            ),
            ("click #".to_owned(), "the number in the header copies it"),
            (first(A::Reload), "reload"),
            (quit, "back to the list, or quit"),
        ],
        (Kind::Issue, false) => vec![
            (tabs, "Summary, Timeline, Comments"),
            (
                join(&[A::Summary, A::Timeline, A::Comments]),
                "the same tabs",
            ),
            (scroll, "scroll a line, half a screen"),
            (screens, "a screen, top and bottom"),
            ("drag".to_owned(), "select text; it's copied"),
            ("click".to_owned(), "a picture opens it, a video plays"),
            (
                first(A::Expand),
                "expand or cut short long comments and quotes",
            ),
            (first(A::Close), "close as done or not planned, reopen"),
            (first(A::Comment), "comment"),
            (pick, "pick a comment, reply quoting it"),
            (on_comments, "pick the next or previous comment"),
            (first(A::Open), "open on GitHub"),
            (join(&[A::Copy, A::CopyNumber]), "copy the link, number"),
            ("click #".to_owned(), "the number in the header copies it"),
            (first(A::Reload), "reload"),
            (quit, "back to the list, or quit"),
        ],
    };
    if forge == Forge::GitLab && kind == Kind::Pull {
        let job = format!(
            "{}{}, {}",
            keys.arrow(A::Up),
            keys.arrow(A::Down),
            first(A::OpenCheck)
        );
        rows.insert(1, (job, "Checks: pick a job, open it"));
        rows.insert(2, (first(A::OpenLog), "Checks: a job's log, or a stage"));
    }
    // An action left with no key has nothing to show.
    rows.into_iter()
        .filter(|(keys, _)| !keys.trim_matches([',', ' ']).is_empty())
        .collect()
}

fn draw_help(
    f: &mut Frame,
    area: Rect,
    kind: Kind,
    forge: Forge,
    ink: Option<art::Ink>,
    keymap: &Keymap<PrAction>,
) {
    let keys = help_rows(kind, forge, keymap);
    let column = keys
        .iter()
        .map(|(key, _)| key.width())
        .max()
        .unwrap_or(0)
        .max(15);
    let width = (column as u16 + 39).min(area.width.saturating_sub(4));
    let height = (keys.len() as u16 + 2).min(area.height);
    let rect = Rect::new(
        area.x + (area.width.saturating_sub(width)) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    );
    let lines: Vec<Line> = keys
        .iter()
        .map(|(key, what)| {
            Line::from(vec![
                Span::styled(
                    format!(" {}", crate::keymap::pad_end(key, column)),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled((*what).to_owned(), Style::default().fg(DIM)),
            ])
        })
        .collect();
    f.render_widget(Clear, rect);
    if let Some(ink) = ink {
        art::surface(f.buffer_mut(), rect, ink);
        art::shadow(f.buffer_mut(), rect, ink);
    }
    f.render_widget(
        Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(" Keys ")),
        rect,
    );
}

/// Word-wraps `text` to `width` columns, keeping its own line breaks.
fn wrap(text: &str, width: usize) -> Vec<String> {
    wrap_at(text, width, usize::MAX).0
}

/// `wrap`, and the row that holds character `mark` of `text`.
fn wrap_at(text: &str, width: usize, mark: usize) -> (Vec<String>, usize) {
    let width = width.max(1);
    let mut out = Vec::new();
    let (mut at, mut marked) = (0, 0);
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut used = 0;
        for (n, word) in paragraph.split(' ').enumerate() {
            if n > 0 {
                // The space before this word.
                at += 1;
            }
            let w = word.width();
            if used > 0 && used + 1 + w > width {
                out.push(std::mem::take(&mut line));
                used = 0;
            }
            if used > 0 {
                line.push(' ');
                used += 1;
            }
            // A word wider than the line breaks wherever it must.
            for c in word.chars() {
                let cw = c.width().unwrap_or(0);
                if used + cw > width && used > 0 {
                    out.push(std::mem::take(&mut line));
                    used = 0;
                }
                if at == mark {
                    marked = out.len();
                }
                line.push(c);
                used += cw;
                at += 1;
            }
        }
        out.push(line);
        // The `\n` after the paragraph.
        at += 1;
    }
    (out, marked)
}

/// A label in the summary's left column, then its value.
fn field(label: &str, value: Vec<Span<'static>>) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("{label:<LABEL$}"),
        Style::default().fg(DIM),
    )];
    spans.extend(value);
    Line::from(spans)
}

/// Status, then only what has something to say: reviewers, labels, checks
/// that need you, then the description with its pictures.
fn summary(detail: &Detail, width: usize, gallery: &mut Gallery, colors: MarkdownColors) -> Body {
    let dim = Style::default().fg(DIM);
    let mut lines = Vec::new();

    if detail.kind == Kind::Issue {
        let (status, color) = match detail.state {
            State::Completed => ("Closed as completed", PURPLE),
            State::NotPlanned => ("Closed as not planned", DIM),
            _ => ("Open", GREEN),
        };
        lines.push(field(
            "Status",
            vec![Span::styled(status, Style::default().fg(color))],
        ));
        lines.push(field(
            "Assignees",
            vec![if detail.assignees.is_empty() {
                Span::styled("No one", dim)
            } else {
                Span::raw(detail.assignees.join("  "))
            }],
        ));
        if !detail.labels.is_empty() {
            lines.push(field(
                "Labels",
                vec![Span::styled(detail.labels.join("  "), dim)],
            ));
        }
        return with_description(lines, detail, width, gallery, colors);
    }

    let gitlab = detail.pr.host.forge() == Forge::GitLab;
    let (status, color) = match (detail.state, detail.mergeability) {
        (State::Merged, _) => ("Merged".to_owned(), PURPLE),
        (State::Closed | State::Completed | State::NotPlanned, _) => {
            ("Closed without merging".to_owned(), RED)
        }
        (State::Draft, _) => ("Draft".to_owned(), DIM),
        (_, Mergeability::Ready) if gitlab => (crate::gitlab::CAN_MERGE.to_owned(), GREEN),
        (_, Mergeability::Blocked) if gitlab => (crate::gitlab::BLOCKED.to_owned(), YELLOW),
        (_, Mergeability::Ready) if detail.pr.read_only() => {
            ("No merge conflicts reported".to_owned(), GREEN)
        }
        (_, Mergeability::Ready) => ("Ready to merge".to_owned(), GREEN),
        (_, Mergeability::Conflicts) => (format!("Conflicts with {}", detail.base), RED),
        (_, Mergeability::Blocked) => ("Blocked by required reviews or checks".to_owned(), YELLOW),
        (_, Mergeability::Behind) => (format!("Behind {}", detail.base), YELLOW),
        (_, Mergeability::Unstable) => ("Mergeable, some checks fail".to_owned(), YELLOW),
        (_, Mergeability::Unknown) if detail.pr.read_only() => {
            ("Mergeability not reported".to_owned(), DIM)
        }
        (_, Mergeability::Unknown) => ("Checking mergeability…".to_owned(), DIM),
    };
    lines.push(field(
        "Status",
        vec![Span::styled(status, Style::default().fg(color))],
    ));
    lines.push(field(
        "Branch",
        vec![
            Span::raw(detail.head.clone()),
            Span::styled(format!(" → {}", detail.base), dim),
        ],
    ));
    if !detail.reviewers.is_empty() {
        let reviewers = detail
            .reviewers
            .iter()
            .flat_map(|r| {
                let (glyph, color) = verdict_glyph(r.verdict);
                [
                    Span::styled(format!("{glyph} "), Style::default().fg(color)),
                    Span::raw(format!("{}   ", r.login)),
                ]
            })
            .collect();
        lines.push(field("Reviewers", reviewers));
    }
    if !detail.labels.is_empty() {
        lines.push(field(
            "Labels",
            vec![Span::styled(detail.labels.join("  "), dim)],
        ));
    }

    // Passing checks are summed up beside the tabs; only those that need you show here.
    // GitHub's keep the order they came in.
    let order: Vec<usize> = if gitlab {
        check_order(&detail.checks)
    } else {
        (0..detail.checks.len()).collect()
    };
    let mut checks: Vec<_> = order
        .into_iter()
        .map(|i| &detail.checks[i])
        .filter(|c| {
            matches!(
                c.status,
                CheckStatus::Failed | CheckStatus::Running | CheckStatus::NeedsStart
            )
        })
        .collect();
    if !checks.is_empty() {
        checks.sort_by_key(|c| rank(c.status));
        lines.push(Line::default());
        // A pipeline can have hundreds of jobs, which would push the description away.
        let limit = if gitlab { 10 } else { usize::MAX };
        let more = checks.len().saturating_sub(limit);
        for check in checks.into_iter().take(limit) {
            let (glyph, color) = check_glyph(check.status);
            lines.push(field(
                "",
                vec![
                    Span::styled(format!("{glyph} "), Style::default().fg(color)),
                    Span::raw(clip(&check.label(), width.saturating_sub(LABEL + 2))),
                ],
            ));
        }
        if more > 0 {
            lines.push(field(
                "",
                vec![Span::styled(format!("and {more} more"), dim)],
            ));
        }
    }

    with_description(lines, detail, width, gallery, colors)
}

/// The summary's fields, then two blank lines and the description.
fn with_description(
    mut lines: Vec<Line<'static>>,
    detail: &Detail,
    width: usize,
    gallery: &mut Gallery,
    colors: MarkdownColors,
) -> Body {
    lines.push(Line::default());
    lines.push(Line::default());
    let offset = lines.len();
    gallery.sign(&detail.media);
    let description = description(&detail.body, width as u16, gallery, colors);
    lines.extend(description.lines);
    Body {
        lines,
        figures: description
            .figures
            .into_iter()
            .map(|mut figure| {
                figure.top += offset;
                figure
            })
            .collect(),
    }
}

/// How bad a check is, to list the worst first.
fn rank(status: CheckStatus) -> u8 {
    match status {
        CheckStatus::Failed => 0,
        CheckStatus::Running => 1,
        CheckStatus::NeedsStart => 2,
        CheckStatus::AllowedFailure => 3,
        CheckStatus::Queued => 4,
        CheckStatus::Canceled => 5,
        CheckStatus::Passed => 6,
        CheckStatus::Skipped => 7,
        CheckStatus::Manual => 8,
    }
}

/// The checks grouped by workflow, each group's worst first, and the worst
/// groups first, with status contexts last: as indices into `checks`.
fn check_groups(checks: &[pr::Check]) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, check) in checks.iter().enumerate() {
        match groups.iter_mut().find(|(name, _)| *name == check.workflow) {
            Some((_, members)) => members.push(index),
            None => groups.push((check.workflow.clone(), vec![index])),
        }
    }
    for (_, members) in &mut groups {
        members.sort_by_key(|&i| (rank(checks[i].status), checks[i].name.to_lowercase()));
    }
    groups.sort_by_key(|(name, members)| {
        // A pipeline's stages have an order of their own, which ties keep.
        let staged = members.iter().any(|&i| checks[i].project.is_some());
        (
            name.is_empty(),
            members.first().map_or(u8::MAX, |&i| rank(checks[i].status)),
            if staged {
                String::new()
            } else {
                name.to_lowercase()
            },
        )
    });
    groups
}

/// Every check in the order the Checks tab lists them.
fn check_order(checks: &[pr::Check]) -> Vec<usize> {
    check_groups(checks)
        .into_iter()
        .flat_map(|(_, members)| members)
        .collect()
}

/// A GitLab pipeline with more jobs than this folds those that need no one.
const FOLD_OVER: usize = 30;

/// A row of the Checks list that can be picked.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    /// A check, by its index in `Detail::checks`.
    Check(usize),
    /// The named stage's jobs that need no one, behind one row.
    Rest(String),
}

/// A workflow or stage as the Checks list shows it.
struct Stage {
    name: String,
    /// Its checks, worst first.
    members: Vec<usize>,
    /// How many of them always show. The rest are behind a fold.
    shown: usize,
    open: bool,
}

impl Stage {
    fn rest(&self) -> &[usize] {
        &self.members[self.shown..]
    }

    fn rows(&self) -> Vec<Row> {
        let checks = |members: &[usize]| members.iter().map(|&i| Row::Check(i)).collect::<Vec<_>>();
        let mut rows = checks(&self.members[..self.shown]);
        if !self.rest().is_empty() {
            rows.push(Row::Rest(self.name.clone()));
            if self.open {
                rows.extend(checks(self.rest()));
            }
        }
        rows
    }
}

/// The checks by workflow or stage, folded when it's a long GitLab list.
/// `opened` names the stages whose fold is open.
fn stages(checks: &[pr::Check], opened: &HashSet<String>) -> Vec<Stage> {
    let folds = checks.len() > FOLD_OVER && checks.iter().all(|c| c.project.is_some());
    check_groups(checks)
        .into_iter()
        .map(|(name, members)| {
            // `rank` puts the jobs that need someone first.
            let needed = members.partition_point(|&i| {
                matches!(
                    checks[i].status,
                    CheckStatus::Failed | CheckStatus::Running | CheckStatus::NeedsStart
                )
            });
            // A fold of one job would take the row the job can have.
            let shown = if folds && members.len() - needed > 1 {
                needed
            } else {
                members.len()
            };
            Stage {
                open: opened.contains(&name),
                name,
                members,
                shown,
            }
        })
        .collect()
}

/// Every row that can be picked, in the order the Checks tab lists them.
fn list_rows(checks: &[pr::Check], opened: &HashSet<String>) -> Vec<Row> {
    stages(checks, opened)
        .iter()
        .flat_map(Stage::rows)
        .collect()
}

/// What a fold holds: `79 passed · ! 1 allowed failure`.
fn rest_words(checks: &[pr::Check], rest: &[usize]) -> Vec<Span<'static>> {
    let dim = Style::default().fg(DIM);
    let mut words = Vec::new();
    for (status, what) in [
        (CheckStatus::Passed, "passed"),
        (CheckStatus::Queued, "waiting"),
        (CheckStatus::AllowedFailure, "allowed failure"),
        (CheckStatus::Canceled, "canceled"),
        (CheckStatus::Manual, "manual"),
        (CheckStatus::Skipped, "skipped"),
    ] {
        let count = rest.iter().filter(|&&i| checks[i].status == status).count();
        if count == 0 {
            continue;
        }
        if !words.is_empty() {
            words.push(Span::styled(" · ", dim));
        }
        words.push(if status == CheckStatus::AllowedFailure {
            let s = if count == 1 { "" } else { "s" };
            Span::styled(format!("! {count} {what}{s}"), Style::default().fg(YELLOW))
        } else {
            Span::styled(format!("{count} {what}"), dim)
        });
    }
    words
}

/// What's picked on the Checks tab, to find again after a refresh.
enum Picked {
    Check(Box<pr::Check>),
    /// The stage whose fold it is.
    Rest(String),
}

/// The row that shows `picked`: a hidden check's is its fold, and a fold
/// that's gone leaves its stage's first row.
fn find_row(checks: &[pr::Check], opened: &HashSet<String>, picked: &Picked) -> Option<usize> {
    let rows = list_rows(checks, opened);
    let at = |wanted: Row| rows.iter().position(|row| *row == wanted);
    match picked {
        Picked::Check(check) => {
            let index = find_check(checks, check)?;
            at(Row::Check(index)).or_else(|| at(Row::Rest(checks[index].workflow.clone())))
        }
        Picked::Rest(stage) => at(Row::Rest(stage.clone())).or_else(|| {
            rows.iter()
                .position(|row| matches!(row, Row::Check(i) if checks[*i].workflow == *stage))
        }),
    }
}

/// The Checks tab: each workflow's checks under its name, with how long each
/// took, and the body line each row that can be picked is on.
fn checks_tab(
    detail: &Detail,
    picked: usize,
    opened: &HashSet<String>,
    width: usize,
    now: i64,
) -> (Vec<Line<'static>>, Vec<(usize, usize)>) {
    let dim = Style::default().fg(DIM);
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Head::Found(pipeline) = &detail.pipeline {
        lines.push(Line::from(Span::styled(
            clip(&pipeline.heading(), width),
            dim,
        )));
        if pipeline.jobs == Jobs::Partial {
            lines.push(Line::from(Span::styled(
                clip("Showing part of its jobs. GitLab has the rest.", width),
                Style::default().fg(YELLOW),
            )));
        }
    }
    if detail.checks.is_empty() {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let note = match (&detail.pipeline, detail.pr.host.forge()) {
            (Head::Missing(why), _) => why.clone(),
            (Head::Found(pipeline), _) => match &pipeline.jobs {
                Jobs::Loading => "Loading the pipeline's jobs".to_owned(),
                Jobs::Failed(why) => format!("{why} R tries again."),
                Jobs::Read | Jobs::Partial if pipeline.why.is_empty() => {
                    "This pipeline has no jobs.".to_owned()
                }
                Jobs::Read | Jobs::Partial => {
                    format!("This pipeline has no jobs. GitLab says: {}", pipeline.why)
                }
            },
            (Head::NotGitLab, Forge::Forgejo) => {
                "Leaf doesn't load Forgejo checks yet. Open this PR in your browser to see them."
                    .to_owned()
            }
            (Head::NotGitLab, Forge::GitHub) => "No checks ran on this pull request.".to_owned(),
            (Head::NotGitLab, Forge::GitLab) => pipeline::NO_PIPELINE.to_owned(),
        };
        lines.extend(
            wrap(&note, width)
                .into_iter()
                .map(|line| Line::from(Span::styled(line, dim))),
        );
        return (lines, Vec::new());
    }
    let mut rows = Vec::new();
    for stage in stages(&detail.checks, opened) {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let title = if stage.name.is_empty() {
            "Other checks".to_owned()
        } else {
            stage.name.clone()
        };
        lines.push(Line::from(vec![
            Span::styled(
                clip(&title.to_uppercase(), width),
                dim.add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {}", stage.members.len()), dim),
        ]));
        lines.push(Line::default());
        for row in stage.rows() {
            let on = rows.len() == picked;
            let bar = Span::styled(if on { "▌ " } else { "  " }, bold);
            rows.push((lines.len(), rows.len()));
            let Row::Check(member) = row else {
                let mut left = vec![bar, Span::raw(if stage.open { "▾  " } else { "▸  " })];
                left.extend(rest_words(&detail.checks, stage.rest()));
                lines.push(spread(left, Vec::new(), width));
                continue;
            };
            let check = &detail.checks[member];
            let (glyph, color) = check_glyph(check.status);
            let took = check.elapsed(now).map(pr::duration).unwrap_or_default();
            let aside = if took.is_empty() {
                check.note.clone()
            } else {
                took
            };
            lines.push(spread(
                vec![
                    bar,
                    Span::styled(format!("{glyph}  "), Style::default().fg(color)),
                    Span::styled(check.name.clone(), if on { bold } else { Style::default() }),
                ],
                vec![Span::styled(aside, dim)],
                width,
            ));
        }
    }
    (lines, rows)
}

/// What a job opens with as it arrives: its failed steps, or the running one
/// while it runs; the groups opened; and the step picked.
fn job_opening(log: &pr::JobLog) -> (HashSet<usize>, HashSet<(usize, usize)>, Fold) {
    let mut steps: HashSet<usize> = (0..log.steps.len())
        .filter(|&i| log.steps[i].status == CheckStatus::Failed)
        .collect();
    if steps.is_empty()
        && let Some(running) = log
            .steps
            .iter()
            .position(|s| s.status == CheckStatus::Running && !s.queued)
    {
        steps.insert(running);
    }
    // A failed step's last error is what it opens on, so a group holding it opens too.
    let mut groups = HashSet::new();
    for &index in &steps {
        let last =
            log.steps[index]
                .items
                .iter()
                .enumerate()
                .rev()
                .find_map(|(at, item)| match item {
                    pr::LogItem::Line(line) => (line.kind == pr::LineKind::Error).then_some(None),
                    pr::LogItem::Group { lines, .. } => lines
                        .iter()
                        .any(|l| l.kind == pr::LineKind::Error)
                        .then_some(Some(at)),
                });
        if let Some(Some(at)) = last {
            groups.insert((index, log.steps[index].gone + at));
        }
        // So does the group a running step writes to.
        let step = &log.steps[index];
        if step.status == CheckStatus::Running
            && let Some(pr::LogItem::Group { .. }) = step.items.last()
        {
            groups.insert((index, step.gone + step.items.len() - 1));
        }
    }
    let pick = Fold::Step(steps.iter().copied().min().unwrap_or(0));
    (steps, groups, pick)
}

/// A job's steps and log as the Checks tab lays them out.
struct JobView {
    lines: Vec<Line<'static>>,
    /// The line each step's and shown group's header is on.
    rows: Vec<(usize, Fold)>,
    /// Each step's last error line.
    errors: HashMap<usize, usize>,
    /// The line each line of the log starts on, with its step and number.
    numbered: Vec<(usize, usize, usize)>,
}

/// `check` once its job has ended.
fn ended_as(check: &pr::Check, (status, completed): &(CheckStatus, String)) -> pr::Check {
    pr::Check {
        status: match status {
            CheckStatus::Failed if check.may_fail => CheckStatus::AllowedFailure,
            status => *status,
        },
        completed: completed.clone(),
        ..check.clone()
    }
}

/// A job like its forge shows it: its steps, each opened to its log
/// with line numbers, groups folded until `e`, and the log's own colors.
fn job_view(
    check: Option<&pr::Check>,
    job: Option<&Load<pr::JobLog, Unread>>,
    page: &Page,
    width: usize,
    now: i64,
) -> JobView {
    let dim = Style::default().fg(DIM);
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let mut view = JobView {
        lines: Vec::new(),
        rows: Vec::new(),
        errors: HashMap::new(),
        numbered: Vec::new(),
    };
    let gitlab = page.pr.host.forge() == Forge::GitLab;
    let lines = &mut view.lines;
    // A job that left the list says how it ended itself.
    let ended = match job {
        Some(Load::Ready(log)) => log.ended.as_ref(),
        Some(Load::Failed(e)) => e.ended.as_ref(),
        _ => None,
    };
    let left = page.left.as_ref().filter(|left| left.status.going());
    let ended = left.zip(ended).map(|(left, ended)| ended_as(left, ended));
    let check = ended.as_ref().or(check);
    if let Some(check) = check {
        let (glyph, color) = check_glyph(check.status);
        lines.push(Line::from(vec![
            Span::styled(format!("{glyph}  "), Style::default().fg(color)),
            Span::styled(clip(&check.name, width.saturating_sub(3)), bold),
        ]));
        let took = check.elapsed(now).map(pr::duration);
        let state = match (check.status, took) {
            (CheckStatus::Failed, Some(t)) => format!("failed after {t}"),
            (CheckStatus::Passed, Some(t)) => format!("succeeded in {t}"),
            (CheckStatus::Running, Some(t)) => format!("running for {t}"),
            (CheckStatus::Failed, None) => "failed".to_owned(),
            (CheckStatus::Passed, None) => "succeeded".to_owned(),
            (CheckStatus::Running, None) => "waiting".to_owned(),
            (CheckStatus::Skipped, _) => "skipped".to_owned(),
            (CheckStatus::Queued, _) => "waiting".to_owned(),
            (CheckStatus::NeedsStart, _) => "waiting to be started".to_owned(),
            (CheckStatus::AllowedFailure, Some(t)) => format!("failed after {t}, which is allowed"),
            (CheckStatus::AllowedFailure, None) => "failed, which is allowed".to_owned(),
            (CheckStatus::Canceled, _) => "canceled".to_owned(),
            (CheckStatus::Manual, _) => "not started".to_owned(),
        };
        let about = if check.workflow.is_empty() {
            state
        } else {
            format!("{} · {state}", check.workflow)
        };
        let from = match (&page.left, gitlab) {
            (None, _) => "",
            (_, false) => "From an earlier run · ",
            _ => "From an earlier pipeline · ",
        };
        let about = format!("{from}{about}");
        lines.push(Line::from(Span::styled(
            format!("   {}", clip(&about, width.saturating_sub(3))),
            dim,
        )));
        lines.push(Line::default());
    }
    let log = match job {
        None | Some(Load::Loading) => {
            lines.push(Line::from(vec![
                Span::raw(format!("{}  ", spinner())),
                Span::styled(
                    if gitlab {
                        "Loading the job's log"
                    } else {
                        "Loading the job's steps"
                    },
                    dim,
                ),
            ]));
            return view;
        }
        Some(Load::Failed(e)) => {
            lines.extend(wrap(&e.why, width).into_iter().map(Line::from));
            lines.push(Line::default());
            let next = match (e.again, e.wait) {
                (true, None) => "Trying again every few seconds.",
                (true, Some(_)) => "Trying again after that.",
                (false, _) => "R tries again,",
            };
            let site = page.pr.host.forge().title();
            for line in wrap(&format!("{next} o opens it on {site}"), width) {
                lines.push(Line::from(Span::styled(line, dim)));
            }
            return view;
        }
        Some(Load::Ready(log)) => log,
    };
    if log.steps.is_empty() {
        let note = match check.map(|c| c.status) {
            _ if gitlab && log.done => "This job has no log.",
            _ if gitlab => "The log is empty so far.",
            Some(CheckStatus::Skipped) => "This job was skipped, so it has no steps.",
            _ if !log.done => "Waiting for a runner.",
            _ => "This job has no steps.",
        };
        lines.push(Line::from(Span::styled(note, dim)));
        return view;
    }
    if log.cut {
        let note = "Showing the end of a long log. o opens all of it.";
        for line in wrap(note, width) {
            lines.push(Line::from(Span::styled(line, dim)));
        }
        lines.push(Line::default());
    }
    for (index, step) in log.steps.iter().enumerate() {
        let picked = page.pick == Fold::Step(index);
        let open = page.open_steps.contains(&index);
        let (glyph, color) = if step.queued {
            ("○", DIM)
        } else {
            check_glyph(step.status)
        };
        let took = match step.status {
            CheckStatus::Skipped => String::new(),
            _ => step.elapsed(now).map(pr::duration).unwrap_or_default(),
        };
        if open && index > 0 {
            lines.push(Line::default());
        }
        view.rows.push((lines.len(), Fold::Step(index)));
        lines.push(spread(
            vec![
                Span::styled(if picked { "▌ " } else { "  " }, bold),
                Span::styled(if open { "▾ " } else { "▸ " }, dim),
                Span::styled(format!("{glyph}  "), Style::default().fg(color)),
                Span::styled(
                    step.name.clone(),
                    if picked {
                        bold
                    } else if step.status == CheckStatus::Skipped || step.queued {
                        dim
                    } else {
                        Style::default()
                    },
                ),
            ],
            vec![Span::styled(took, dim)],
            width,
        ));
        if !open {
            continue;
        }
        if step.items.is_empty() {
            let note = if !log.done && !gitlab {
                "The log appears here once the job finishes. o follows it live on GitHub."
            } else if let Some(missing) = &log.missing {
                missing.why.as_str()
            } else {
                "No output."
            };
            for line in wrap(note, width.saturating_sub(6)) {
                lines.push(Line::from(Span::styled(format!("      {line}"), dim)));
            }
            lines.push(Line::default());
            continue;
        }
        let digits = (step.earlier + step.lines()).max(1).to_string().len();
        let mut number = step.earlier;
        if step.earlier > 0 {
            lines.push(Line::from(Span::styled(
                format!(
                    "      … {} earlier lines · o opens the full log",
                    step.earlier
                ),
                dim,
            )));
        }
        let push = |lines: &mut Vec<Line<'static>>,
                    number: usize,
                    indent: usize,
                    picked: bool,
                    spans: Vec<Span<'static>>| {
            let gutter = 4 + digits + 2 + indent;
            let rows = wrap_spans(
                spans,
                width.saturating_sub(gutter).max(1),
                width.saturating_sub(gutter + 2).max(1),
            );
            for (row, part) in rows.into_iter().enumerate() {
                let gutter = if row == 0 && picked {
                    let gutter = format!("  {number:>digits$}  {}", " ".repeat(indent));
                    lines.push(Line::from(
                        [Span::styled("▌ ", bold), Span::styled(gutter, dim)]
                            .into_iter()
                            .chain(part)
                            .collect::<Vec<_>>(),
                    ));
                    continue;
                } else if row == 0 {
                    format!("    {number:>digits$}  {}", " ".repeat(indent))
                } else {
                    // Wrapped rows hang under the text, past the number.
                    " ".repeat(4 + digits + 2 + indent + 2)
                };
                let mut spans = vec![Span::styled(gutter, dim)];
                spans.extend(part);
                lines.push(Line::from(spans));
            }
        };
        for (at, item) in step.items.iter().enumerate() {
            match item {
                pr::LogItem::Line(line) => {
                    number += 1;
                    if line.kind == pr::LineKind::Error {
                        view.errors.insert(index, lines.len());
                    }
                    view.numbered.push((lines.len(), index, number));
                    push(lines, number, 0, false, log_spans(line));
                }
                pr::LogItem::Group {
                    title,
                    lines: group,
                } => {
                    number += 1;
                    let at = step.gone + at;
                    let fold = Fold::Group(index, at);
                    // `e` turns every group the other way.
                    let shown = page.expanded != page.open_groups.contains(&(index, at));
                    let picked = page.pick == fold;
                    let mut spans = ansi_spans(title, if picked { bold } else { Style::default() });
                    if shown {
                        spans.insert(0, Span::styled("▾ ", dim));
                    } else {
                        spans.insert(0, Span::styled("▸ ", dim));
                        if !group.is_empty() {
                            spans.push(Span::styled(format!(" · {} lines", group.len()), dim));
                        }
                    }
                    view.rows.push((lines.len(), fold));
                    view.numbered.push((lines.len(), index, number));
                    push(lines, number, 0, picked, spans);
                    for line in group {
                        number += 1;
                        if shown {
                            if line.kind == pr::LineKind::Error {
                                view.errors.insert(index, lines.len());
                            }
                            view.numbered.push((lines.len(), index, number));
                            push(lines, number, 2, false, log_spans(line));
                        }
                    }
                }
            }
        }
        lines.push(Line::default());
    }
    // GitLab's list can say that a job ended before its log is read again.
    let ended = gitlab && check.is_some_and(|check| !check.status.going());
    if !log.done && !ended {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            if gitlab {
                "Still running: the log updates every few seconds."
            } else {
                "Still running: the steps update every few seconds."
            },
            dim,
        )));
    }
    view
}

/// A log line in its kind's look, with its own colors.
fn log_spans(line: &pr::LogLine) -> Vec<Span<'static>> {
    let (label, style) = match line.kind {
        pr::LineKind::Error => (Some("Error: "), Style::default().fg(RED)),
        pr::LineKind::Warning => (Some("Warning: "), Style::default().fg(YELLOW)),
        pr::LineKind::Notice => (Some("Notice: "), Style::default()),
        pr::LineKind::Debug => (None, Style::default().fg(DIM)),
        pr::LineKind::Command => (None, Style::default().fg(BLUE)),
        pr::LineKind::Plain => (None, Style::default()),
    };
    let mut spans = Vec::new();
    if let Some(label) = label {
        spans.push(Span::styled(label, style.add_modifier(Modifier::BOLD)));
    }
    spans.extend(ansi_spans(&line.text, style));
    spans
}

/// `text` as spans styled by its color escapes, over `base`; other escapes go.
fn ansi_spans(text: &str, base: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut style = base;
    let mut run = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next_if_eq(&'[').is_some() {
                let mut params = String::new();
                let mut end = None;
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        end = Some(c);
                        break;
                    }
                    params.push(c);
                }
                if end == Some('m') {
                    if !run.is_empty() {
                        spans.push(Span::styled(std::mem::take(&mut run), style));
                    }
                    style = sgr(&params, style, base);
                }
            }
            continue;
        }
        match c {
            '\t' => run.push_str("    "),
            c if c.is_control() => {}
            c => run.push(c),
        }
    }
    if !run.is_empty() {
        spans.push(Span::styled(run, style));
    }
    spans
}

/// `style` after one color escape's parameters; backgrounds are left out,
/// since they fight the page's.
fn sgr(params: &str, mut style: Style, base: Style) -> Style {
    let codes: Vec<u16> = params.split(';').map(|p| p.parse().unwrap_or(0)).collect();
    let mut i = 0;
    while i < codes.len() {
        match codes[i] {
            0 => style = base,
            1 => style = style.add_modifier(Modifier::BOLD),
            2 => style = style.add_modifier(Modifier::DIM),
            3 => style = style.add_modifier(Modifier::ITALIC),
            4 => style = style.add_modifier(Modifier::UNDERLINED),
            22 => style = style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style = style.remove_modifier(Modifier::ITALIC),
            24 => style = style.remove_modifier(Modifier::UNDERLINED),
            code @ 30..=37 => style.fg = Some(Color::Indexed((code - 30) as u8)),
            code @ 90..=97 => style.fg = Some(Color::Indexed((code - 90 + 8) as u8)),
            39 => style.fg = base.fg,
            code @ (38 | 48) => {
                let color = match codes.get(i + 1) {
                    Some(5) => {
                        let color = codes.get(i + 2).map(|&n| Color::Indexed(n as u8));
                        i += 2;
                        color
                    }
                    Some(2) => {
                        let channel = |at: usize| codes.get(at).map(|&n| n as u8);
                        let color = channel(i + 2)
                            .zip(channel(i + 3))
                            .zip(channel(i + 4))
                            .map(|((r, g), b)| Color::Rgb(r, g, b));
                        i += 4;
                        color
                    }
                    _ => None,
                };
                if code == 38 && color.is_some() {
                    style.fg = color;
                }
            }
            _ => {}
        }
        i += 1;
    }
    style
}

/// Spans wrapped to `first` columns, then `rest` for the rows after, at
/// spaces where a row has one, else anywhere.
fn wrap_spans(spans: Vec<Span<'static>>, first: usize, rest: usize) -> Vec<Vec<Span<'static>>> {
    let mut width = first.max(1);
    let chars: Vec<char> = spans.iter().flat_map(|s| s.content.chars()).collect();
    let cell = |c: char| c.width().unwrap_or(0);
    let mut breaks = HashSet::new();
    let (mut start, mut used, mut space) = (0, 0, None);
    let mut i = 0;
    while i < chars.len() {
        let w = cell(chars[i]);
        if used + w > width && i > start {
            let at = space.filter(|&s| s > start).map_or(i, |s| s + 1);
            breaks.insert(at);
            width = rest.max(1);
            start = at;
            space = None;
            used = chars[start..i].iter().map(|&c| cell(c)).sum();
            continue;
        }
        if chars[i] == ' ' {
            space = Some(i);
        }
        used += w;
        i += 1;
    }
    let (mut rows, mut row) = (Vec::new(), Vec::new());
    let mut index = 0;
    for span in spans {
        let mut run = String::new();
        for c in span.content.chars() {
            if breaks.contains(&index) {
                if !run.is_empty() {
                    row.push(Span::styled(std::mem::take(&mut run), span.style));
                }
                rows.push(std::mem::take(&mut row));
            }
            run.push(c);
            index += 1;
        }
        if !run.is_empty() {
            row.push(Span::styled(run, span.style));
        }
    }
    rows.push(row);
    rows
}

/// The description laid out by the reader's markdown, with room held for its
/// pictures when the terminal can draw them, and placeholders when it can't.
fn description(body: &str, width: u16, gallery: &mut Gallery, colors: MarkdownColors) -> Body {
    let body = pr::visible(body);
    if body.is_empty() {
        return Body {
            lines: vec![Line::from(Span::styled(
                "No description.",
                Style::default().fg(DIM),
            ))],
            figures: Vec::new(),
        };
    }
    if !gallery.shows_media() {
        return Body {
            lines: markdown(&body, width, 0, colors),
            figures: Vec::new(),
        };
    }
    with_media(&body, width, 0, gallery, colors)
}

/// Markdown laid out by the reader, as lines `indent` columns in, with room
/// held for its pictures, videos and diagrams and a label under each video.
/// Only for a terminal that can draw them.
fn with_media(
    body: &str,
    width: u16,
    indent: u16,
    gallery: &mut Gallery,
    colors: MarkdownColors,
) -> Body {
    let prepared = prmedia::prepare(body);
    gallery.learn(&prepared);
    let cell = gallery.cell();
    let (markdown, drawings) = diagrams(&prepared.markdown, gallery);
    let (ink, paper) = mermaid::ink_paper(colors.base(), (None, None));
    let mut laid = {
        let gallery = &*gallery;
        render::layout(
            &markdown,
            width.max(10),
            cell,
            &|href| match drawings.iter().find(|drawn| drawn.href == href) {
                Some(drawn) => Some(drawn.diagram.as_drawn(width.max(10), cell)),
                None => gallery.size(href).map(render::ImageSize::from),
            },
            colors,
        )
    };
    for figure in &mut laid.figures {
        match drawings.iter().find(|drawn| drawn.href == figure.href) {
            Some(drawn) => {
                let width = u32::from(figure.cols) * u32::from(cell.0);
                if let Some(pixels) = drawn.diagram.rasterize(width, ink, paper) {
                    gallery.hold(&figure.href, pixels);
                }
            }
            None => gallery.want(&figure.href),
        }
        figure.x += indent;
    }
    let mut lines = rows(&laid.rows, indent);
    // Trailing blank rows go, but not the rows a picture at the end is drawn over.
    let held = laid
        .figures
        .iter()
        .map(|f| f.top + f.rows as usize + 1)
        .max()
        .unwrap_or(0);
    while lines.len() > held
        && lines
            .last()
            .is_some_and(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
    {
        lines.pop();
    }
    for figure in &laid.figures {
        if !gallery.is_video(&figure.href) {
            continue;
        }
        let label = if gallery.is_buffering(&figure.href) {
            "◌  loading video · click or esc to stop"
        } else if gallery.is_playing(&figure.href) {
            "■  playing · click or esc to stop"
        } else {
            "▶  video · click to play"
        };
        let pad = figure.x + figure.cols.saturating_sub(label.width() as u16) / 2;
        let line = Line::from(vec![
            Span::raw(" ".repeat(pad as usize)),
            Span::styled(label, Style::default().fg(DIM)),
        ]);
        let at = figure.top + figure.rows as usize;
        if at < lines.len() {
            lines[at] = line;
        } else {
            lines.push(line);
        }
    }
    Body {
        lines,
        figures: laid.figures,
    }
}

/// What a diagram's figure is called in a body, before its source's hash.
const DIAGRAM: &str = "leaf-diagram-";

/// A diagram drawn in a body in place of its ```mermaid fence.
struct Drawn {
    /// The figure drawn over the rows held for the diagram.
    href: String,
    diagram: mermaid::Diagram,
}

/// Each ```mermaid block in `markdown` that's been drawn becomes a figure of
/// its drawing, in a paragraph of its own. The rest stay as source, and are
/// asked for. Returns the markdown and the drawings, by figure name.
fn diagrams<'a>(markdown: &'a str, gallery: &mut Gallery) -> (Cow<'a, str>, Vec<Drawn>) {
    let blocks = mermaid::blocks(markdown);
    if blocks.is_empty() {
        return (Cow::Borrowed(markdown), Vec::new());
    }
    gallery.ask_diagrams(
        &blocks
            .iter()
            .map(|(_, source)| source.clone())
            .collect::<Vec<_>>(),
    );
    // Under a name no image in the text has, so a diagram's figure is its own.
    let mut prefix = String::from(DIAGRAM);
    while markdown.contains(&prefix) {
        prefix.push('-');
    }
    let mut drawn = Vec::new();
    let mut edits = Vec::new();
    for (range, source) in blocks {
        let Some(diagram) = gallery.diagram(&source) else {
            continue;
        };
        // The same source is the same drawing, so bodies showing it share one.
        let href = format!("{prefix}{:016x}", source_id(&source));
        // The figure keeps the fence's place in a list or a quote: its lines
        // carry what comes before the fence on its line, with a list marker
        // turned into spaces.
        let line_start = markdown[..range.start].rfind('\n').map_or(0, |at| at + 1);
        let inside: String = markdown[line_start..range.start]
            .chars()
            .map(|c| if c == '>' { '>' } else { ' ' })
            .collect();
        edits.push((range, format!("\n{inside}![]({href})\n{inside}\n")));
        drawn.push(Drawn {
            href,
            diagram: diagram.clone(),
        });
    }
    if drawn.is_empty() {
        return (Cow::Borrowed(markdown), Vec::new());
    }
    (crate::markdown::splice(markdown, edits), drawn)
}

/// A diagram's source as the name its figure is held under.
fn source_id(source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

/// The reader's laid-out rows as lines, `indent` columns in.
fn rows(rows: &[render::Row], indent: u16) -> Vec<Line<'static>> {
    rows.iter()
        .map(|row| {
            let mut spans = vec![Span::raw(" ".repeat(indent as usize))];
            let mut col = 0u16;
            for seg in &row.segs {
                if seg.x > col {
                    spans.push(Span::raw(" ".repeat((seg.x - col) as usize)));
                    col = seg.x;
                }
                col += seg.text.width() as u16;
                spans.push(Span::styled(seg.text.clone(), seg.style));
            }
            Line::from(spans)
        })
        .collect()
}

/// A comment quoted to start a reply, or `None` for an event with nothing to quote.
/// Why `body` can't be posted: nothing written, or a reply that's only the
/// comment it quotes.
fn empty_comment(body: &str, reply: bool) -> Option<&'static str> {
    let own = body
        .lines()
        .any(|line| !line.trim().is_empty() && !line.trim_start().starts_with('>'));
    if body.trim().is_empty() {
        Some("Can't post an empty comment; write something, or esc to cancel")
    } else if reply && !own {
        Some("Write your reply below the quote, or esc to cancel")
    } else {
        None
    }
}

fn quoted(event: &pr::Event) -> Option<String> {
    let body = match &event.kind {
        EventKind::Comment { body }
        | EventKind::Review { body, .. }
        | EventKind::Inline { body, .. } => pr::visible(body),
        _ => return None,
    };
    if body.is_empty() {
        return None;
    }
    // Only what the comment says itself: quoting its quotes too would nest
    // the whole thread one level deeper with every reply.
    let own: Vec<&str> = quote_lines(&body)
        .into_iter()
        .filter(|(quote, _)| !quote)
        .map(|(_, line)| line)
        .collect();
    let own = own.join("\n");
    let own = own.trim_matches('\n');
    let text = if own.trim().is_empty() {
        body.as_str()
    } else {
        own
    };
    let mut quote: String = text.lines().map(|line| format!("> {line}\n")).collect();
    quote.push('\n');
    Some(quote)
}

/// Each of `body`'s lines, and whether it quotes something: a `>` line
/// outside a code block.
fn quote_lines(body: &str) -> Vec<(bool, &str)> {
    let mut fenced = false;
    body.lines()
        .map(|line| {
            let start = line.trim_start();
            if start.starts_with("```") || start.starts_with("~~~") {
                fenced = !fenced;
            }
            (!fenced && start.starts_with('>'), line)
        })
        .collect()
}

/// `body` with each quote in it cut down to one line saying how long it was.
fn without_quotes(body: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut run = 0usize;
    let end_run = |out: &mut Vec<String>, run: &mut usize| {
        if *run > 0 {
            let lines = if *run == 1 {
                "1 line".to_owned()
            } else {
                format!("{run} lines")
            };
            out.extend([
                String::new(),
                format!("_▸ quote · {lines} · e shows it_"),
                String::new(),
            ]);
            *run = 0;
        }
    };
    for (quote, line) in quote_lines(body) {
        if quote {
            run += 1;
        } else {
            end_run(&mut out, &mut run);
            out.push(line.to_owned());
        }
    }
    end_run(&mut out, &mut run);
    out.join("\n")
}

/// A list of events laid out: its lines, the first line of each event (by
/// timeline index), and the pictures drawn over the lines.
struct Listed {
    lines: Vec<Line<'static>>,
    starts: Vec<usize>,
    figures: Vec<Figure>,
}

/// Which events a list of them holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Events {
    All {
        expanded: bool,
    },
    /// Only those with a comment to quote, each in full.
    Comments {
        quotes: bool,
    },
}

/// The timeline's lines, and the first line of each event. The `focus`
/// event, picked to reply to, has its rail drawn bright instead of dim.
fn timeline(
    detail: &Detail,
    width: usize,
    now: i64,
    expanded: bool,
    focus: Option<usize>,
    gallery: &mut Gallery,
    colors: MarkdownColors,
) -> Listed {
    events(
        detail,
        width,
        now,
        focus,
        Events::All { expanded },
        gallery,
        colors,
    )
}

/// The Comments tab: every comment and review with something to say, in
/// full. `starts` is still by timeline index, as `focus` is.
fn comments(
    detail: &Detail,
    width: usize,
    now: i64,
    focus: Option<usize>,
    quotes: bool,
    gallery: &mut Gallery,
    colors: MarkdownColors,
) -> Listed {
    let listed = events(
        detail,
        width,
        now,
        focus,
        Events::Comments { quotes },
        gallery,
        colors,
    );
    if !listed.lines.is_empty() || detail.inline_comments != pr::InlineComments::Complete {
        return listed;
    }
    let subject = match detail.kind {
        Kind::Pull => detail.pr.host.forge().pull_noun(),
        Kind::Issue => "issue",
    };
    let empty = vec![Line::from(Span::styled(
        if detail.pr.read_only() {
            format!("No comments on this {subject} yet.")
        } else {
            format!("No comments on this {subject} yet. c writes the first one.")
        },
        Style::default().fg(DIM),
    ))];
    Listed {
        lines: empty,
        starts: listed.starts,
        figures: Vec::new(),
    }
}

fn events(
    detail: &Detail,
    width: usize,
    now: i64,
    focus: Option<usize>,
    which: Events,
    gallery: &mut Gallery,
    colors: MarkdownColors,
) -> Listed {
    // The Comments tab shows each comment whole; `e` shows quotes too.
    let (quotes, expanded) = match which {
        Events::All { expanded } => (expanded, expanded),
        Events::Comments { quotes } => (quotes, true),
    };
    let dim = Style::default().fg(DIM);
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let mut lines = Vec::new();
    let mut starts = Vec::new();
    let mut figures = Vec::new();
    let indent = 4u16;
    let subject = match detail.kind {
        Kind::Pull => detail.pr.host.forge().pull_noun(),
        Kind::Issue => "issue",
    };
    let closed = match detail.state {
        State::Completed => "Closed as completed",
        State::NotPlanned => "Closed as not planned",
        _ => "Closed",
    };
    let closed_color = state_color(detail.state);
    for (index, event) in detail.timeline.iter().enumerate() {
        starts.push(lines.len());
        if matches!(which, Events::Comments { .. }) && quoted(event).is_none() {
            continue;
        }
        let picked = focus == Some(index);
        let accent = Style::default().fg(BLUE).add_modifier(Modifier::BOLD);
        let rail = if picked { accent } else { dim };
        let when = Span::styled(pr::ago(&event.at, now), dim);
        let actor = Span::styled(event.actor.clone(), bold);
        let (glyph, color, mut what, body): (&str, Color, Vec<Span<'static>>, Option<String>) =
            match &event.kind {
                EventKind::Opened => (
                    "●",
                    GREEN,
                    vec![actor, Span::styled(format!(" opened this {subject}"), dim)],
                    None,
                ),
                EventKind::Commit { sha, headline } => (
                    "○",
                    DIM,
                    vec![
                        Span::styled(format!("{sha} "), Style::default().fg(YELLOW)),
                        Span::raw(headline.clone()),
                        Span::styled(format!(" · {}", event.actor), dim),
                    ],
                    None,
                ),
                EventKind::Comment { body } => (
                    "◆",
                    DIM,
                    vec![actor, Span::styled(" commented", dim)],
                    Some(body.clone()),
                ),
                EventKind::Review { verdict, body } => {
                    let (glyph, color) = verdict_glyph(*verdict);
                    (
                        glyph,
                        color,
                        vec![actor, Span::styled(format!(" {}", verdict.label()), dim)],
                        Some(body.clone()),
                    )
                }
                EventKind::Inline { path, body } => (
                    "◆",
                    DIM,
                    vec![
                        actor,
                        Span::styled(" commented on ", dim),
                        Span::raw(path.clone()),
                    ],
                    Some(body.clone()),
                ),
                EventKind::Merged => (
                    "●",
                    PURPLE,
                    vec![Span::styled(
                        "Merged",
                        Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
                    )],
                    None,
                ),
                EventKind::Closed => (
                    "●",
                    closed_color,
                    vec![Span::styled(
                        closed,
                        Style::default()
                            .fg(closed_color)
                            .add_modifier(Modifier::BOLD),
                    )],
                    None,
                ),
            };
        if event.resolved {
            what.push(Span::styled(" · resolved", dim));
        }
        // The picked comment stands out: a pointer for its glyph, a thick
        // blue rail down its body, and a reminder of what enter does, but
        // only when that fits without cutting the header's own words.
        let (left, right) = if picked {
            let mut left = vec![Span::styled("▶  ", accent)];
            left.extend(what);
            let hint = [Span::styled(REPLY_HINT, accent), Span::styled(" · ", dim)];
            let needed: usize = left
                .iter()
                .chain(&hint)
                .chain(std::iter::once(&when))
                .map(|s| s.content.width())
                .sum();
            let right = if !detail.pr.read_only() && needed < width {
                hint.into_iter().chain(std::iter::once(when)).collect()
            } else {
                vec![when]
            };
            (left, right)
        } else {
            let mut left = vec![Span::styled(
                format!("{glyph}  "),
                Style::default().fg(color),
            )];
            left.extend(what);
            (left, vec![when])
        };
        lines.push(spread(left, right, width));
        if let Some(body) = body.map(|b| pr::visible(&b)).filter(|b| !b.is_empty()) {
            let body = if quotes { body } else { without_quotes(&body) };
            let room = (width as u16).saturating_sub(indent);
            // A cut-short excerpt would cut a picture in two, so pictures
            // show only where comments are shown whole.
            let rendered = if expanded && gallery.shows_media() {
                let laid = with_media(&body, room, indent, gallery, colors);
                let top = lines.len();
                figures.extend(laid.figures.into_iter().map(|mut figure| {
                    figure.top += top;
                    figure
                }));
                laid.lines
            } else {
                markdown(&body, room, indent, colors)
            };
            let total = rendered.len();
            let shown = if expanded { total } else { total.min(EXCERPT) };
            lines.extend(rendered.into_iter().take(shown).map(|mut line| {
                line.spans
                    .insert(0, Span::styled(if picked { "┃" } else { "│" }, rail));
                line.spans[1] = Span::styled(
                    line.spans[1].content.chars().skip(1).collect::<String>(),
                    line.spans[1].style,
                );
                line
            }));
            if shown < total {
                lines.push(Line::from(vec![
                    Span::styled(if picked { "┃" } else { "│" }, rail),
                    Span::styled(
                        format!("   … {} more lines · e expands", total - shown),
                        dim,
                    ),
                ]));
            }
        }
        // The picked comment's rail runs on to the next event.
        lines.push(Line::from(Span::styled(
            if picked { "┃" } else { "│" },
            rail,
        )));
    }
    lines.pop();
    Listed {
        lines,
        starts,
        figures,
    }
}

/// Swaps markdown and HTML images for `▣ alt` so they don't leave blank space.
fn without_images(text: &str) -> String {
    use std::sync::LazyLock;

    use regex::Regex;

    static MARKDOWN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!\[([^\]]*)\]\([^)]*\)").expect("pattern is valid"));
    static HTML: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<img\b[^>]*>").expect("pattern is valid"));
    static ALT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\balt="([^"]*)""#).expect("pattern is valid"));
    let text = MARKDOWN.replace_all(text, |c: &regex::Captures| {
        let alt = c.get(1).map_or("", |m| m.as_str());
        format!("▣ {}", if alt.is_empty() { "image" } else { alt })
    });
    HTML.replace_all(&text, |c: &regex::Captures| {
        let alt = ALT
            .captures(c.get(0).map_or("", |m| m.as_str()))
            .and_then(|a| a.get(1))
            .map_or("image", |m| m.as_str());
        format!("▣ {}", if alt.is_empty() { "image" } else { alt })
    })
    .into_owned()
}

/// Markdown laid out by the reader, as lines `indent` columns in. Images
/// become a short placeholder: used where pictures can't be drawn.
fn markdown(text: &str, width: u16, indent: u16, colors: MarkdownColors) -> Vec<Line<'static>> {
    let text = without_images(text);
    let laid = render::layout(&text, width.max(10), (8, 16), &|_| None, colors);
    let mut lines = rows(&laid.rows, indent);
    while lines
        .last()
        .is_some_and(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
    {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_assigned_scope_holds_a_gitlab_assigned_search_only() {
        let on = |search| Source::GitLab {
            host: "gitlab.example.com".into(),
            search,
        };
        assert!(Scope::Assigned.holds(&on(crate::gitlab::Search::Assigned)));
        for search in [
            crate::gitlab::Search::Authored,
            crate::gitlab::Search::Reviewing,
            crate::gitlab::Search::Project("a/b".into()),
        ] {
            assert!(!Scope::Assigned.holds(&on(search.clone())));
            assert!(Scope::All.holds(&on(search)));
        }
    }

    #[test]
    fn a_refresh_keeps_the_log_when_its_check_is_gone() {
        let mut page = Page::new(
            PrRef {
                repo: "o/r".into(),
                number: 1,
                host: pr::Host::GitHub,
            },
            Kind::Pull,
            Load::Ready(detail(State::Open)),
        );
        assert_eq!(
            page.picked_check().map(|c| c.label()),
            Some("CI / test".into())
        );
        page.log = Some(34);
        let mut next = detail(State::Open);
        next.checks.retain(|c| c.name != "test");
        next.checks.push(pr::Check {
            name: "lint".into(),
            workflow: "CI".into(),
            status: CheckStatus::Failed,
            url: None,
            started: String::new(),
            completed: String::new(),
            run_id: Some(12),
            job_id: Some(99),
            project: None,
            note: String::new(),
            may_fail: false,
        });
        assert_eq!(page.refreshed(next), None);
        assert_eq!(
            page.log,
            Some(34),
            "the log doesn't move to another check's job"
        );
        assert_eq!(
            page.log_check().map(|c| c.label()),
            Some("CI / test".into())
        );
    }

    #[test]
    fn a_failed_step_opens_the_group_its_last_error_is_in() {
        let line = |text: &str, kind| pr::LogLine {
            text: text.into(),
            kind,
        };
        let log = pr::JobLog {
            steps: vec![pr::Step {
                name: "Run tests".into(),
                status: CheckStatus::Failed,
                queued: false,
                started: String::new(),
                completed: String::new(),
                items: vec![
                    pr::LogItem::Line(line("starting", pr::LineKind::Plain)),
                    pr::LogItem::Group {
                        title: "Run cargo test".into(),
                        lines: vec![
                            line("running 3 tests", pr::LineKind::Plain),
                            line("test failed", pr::LineKind::Error),
                        ],
                    },
                    pr::LogItem::Line(line("done", pr::LineKind::Plain)),
                ],
                earlier: 0,
                gone: 0,
            }],
            done: true,
            missing: None,
            cut: false,
            ended: None,
        };
        let (steps, groups, pick) = job_opening(&log);
        assert_eq!(steps, HashSet::from([0]));
        assert_eq!(groups, HashSet::from([(0, 1)]));
        assert_eq!(pick, Fold::Step(0));
    }

    #[test]
    fn a_job_log_fits_a_narrow_pane() {
        let steps = vec![pr::Step {
            name: "Run tests".into(),
            status: CheckStatus::Failed,
            queued: false,
            started: String::new(),
            completed: String::new(),
            items: (0..120)
                .map(|n| {
                    pr::LogItem::Line(pr::LogLine {
                        text: format!("line {n} with words that need wrapping"),
                        kind: pr::LineKind::Plain,
                    })
                })
                .collect(),
            earlier: 0,
            gone: 0,
        }];
        let mut quiet = steps.clone();
        quiet[0].items.clear();
        let job = Load::Ready(pr::JobLog {
            steps,
            done: true,
            missing: None,
            cut: false,
            ended: None,
        });
        let missing = Load::Ready(pr::JobLog {
            steps: quiet,
            done: true,
            missing: Some(pr::Missing {
                why: "Couldn't read this job's log yet; trying again every few seconds. o opens it on GitHub. (HTTP 503)"
                    .into(),
                again: true,
            }),
            cut: false,
            ended: None,
        });
        let mut page = Page::new(
            PrRef {
                repo: "o/r".into(),
                number: 1,
                host: pr::Host::GitHub,
            },
            Kind::Pull,
            Load::Loading,
        );
        page.open_steps.insert(0);
        let failed = |again| {
            Load::Failed(Unread {
                why: "The network is down.".into(),
                last: false,
                again,
                wait: None,
                ended: None,
            })
        };
        for job in [&job, &missing, &failed(true), &failed(false)] {
            for width in [12, 16, 24, 40] {
                let view = job_view(None, Some(job), &page, width, 0);
                for line in &view.lines {
                    assert!(
                        line.width() <= width,
                        "{width} columns: {:?} is {} wide",
                        plain(line),
                        line.width()
                    );
                }
            }
        }
        // Wrapped, not cut: the whole note is still there.
        let view = job_view(None, Some(&missing), &page, 24, 0);
        let text: String = view.lines.iter().map(|l| plain(l)).collect();
        assert!(text.contains("GitHub."), "{text}");
    }

    #[test]
    fn an_open_log_follows_its_own_run_only() {
        let check = |run, job| pr::Check {
            name: "test".into(),
            workflow: "CI".into(),
            status: CheckStatus::Running,
            url: None,
            started: String::new(),
            completed: String::new(),
            run_id: Some(run),
            job_id: job,
            project: None,
            note: String::new(),
            may_fail: false,
        };
        let open = check(1, Some(10));
        let next = |checks: &[Check]| next_job(checks, &open);
        assert_eq!(next(&[check(1, Some(10))]), Some(0));
        // Run again, it's another job of the same run.
        assert_eq!(next(&[check(1, Some(11))]), Some(0));
        // A push starts another run, and two runs can share a name.
        assert_eq!(next(&[check(2, Some(20))]), None);
        assert_eq!(next(&[check(2, Some(20)), check(1, Some(10))]), Some(1));
        assert_eq!(next(&[check(1, Some(11)), check(1, Some(10))]), Some(1));
        assert_eq!(next(&[check(1, None)]), None);
        assert_eq!(next(&[]), None);
    }

    use super::*;
    use crate::pr::{Check, MergeMethod, Reviewer};

    fn test_colors() -> MarkdownColors {
        MarkdownColors::uniform(crate::scheme::Colors::DARK)
    }

    fn detail(state: State) -> Detail {
        Detail {
            pr: PrRef {
                repo: "o/r".into(),
                number: 7,
                host: pr::Host::GitHub,
            },
            kind: Kind::Pull,
            assignees: Vec::new(),
            title: "fix: Find curly quotes and Unicode hyphens from typed ones".into(),
            body: "Searching `don't` skips **every** `don’t`.\n\n![Before](https://x/a.png)".into(),
            state,
            author: "marcos".into(),
            updated: "2026-11-12T04:00:00Z".into(),
            base: "main".into(),
            head: "fix/find".into(),
            head_sha: "abc".into(),
            additions: 57,
            deletions: 4,
            labels: vec!["size:M".into()],
            reviewers: vec![Reviewer {
                login: "ann".into(),
                verdict: Verdict::Approved,
            }],
            checks: vec![
                Check {
                    name: "CodeRabbit".into(),
                    workflow: String::new(),
                    status: CheckStatus::Passed,
                    url: None,
                    started: String::new(),
                    completed: String::new(),
                    run_id: None,
                    job_id: None,
                    project: None,
                    note: String::new(),
                    may_fail: false,
                },
                Check {
                    name: "test".into(),
                    workflow: "CI".into(),
                    status: CheckStatus::Failed,
                    url: None,
                    started: String::new(),
                    completed: String::new(),
                    run_id: Some(12),
                    job_id: Some(34),
                    project: None,
                    note: String::new(),
                    may_fail: false,
                },
            ],
            mergeability: Mergeability::Ready,
            methods: vec![MergeMethod::Squash, MergeMethod::Merge],
            can_write: true,
            media: Default::default(),
            uploads: None,
            pipeline: Default::default(),
            inline_comments: pr::InlineComments::Complete,
            timeline: vec![
                pr::Event {
                    id: None,
                    at: "2026-11-12T03:00:00Z".into(),
                    actor: "marcos".into(),
                    kind: EventKind::Opened,
                    resolved: false,
                },
                pr::Event {
                    id: None,
                    at: "2026-11-12T03:30:00Z".into(),
                    actor: "bot".into(),
                    kind: EventKind::Comment {
                        body: (1..=30).map(|n| format!("line {n}\n\n")).collect(),
                    },
                    resolved: false,
                },
            ],
        }
    }

    fn app_with_page(mut detail: Detail) -> App {
        detail.media.clear();
        let (tx, rx) = mpsc::channel();
        let page = Page::new(detail.pr.clone(), detail.kind, Load::Ready(detail.clone()));
        App {
            tx,
            rx,
            look: Look::detect(),
            news: None,
            clock: usage::Clock::start(),
            here: None,
            branch: None,
            list: None,
            page: Some(page),
            details: HashMap::from([(detail.pr.clone(), (detail, Instant::now()))]),
            inflight: HashSet::new(),
            prefetched: HashSet::new(),
            patches: HashMap::new(),
            patching: HashSet::new(),
            logs: Logs::default(),
            jobs: JobReads::default(),
            gallery: Gallery::plain(),
            now: 0,
            keys: KeysConfig::default(),
            status: None,
        }
    }

    /// `page` as it is after a push: `unit` runs again as job 2 of pipeline 902.
    fn pushed() -> Detail {
        let mut d = piped(902, "RUNNING");
        let mut again = job_row("unit", "test", CheckStatus::Running);
        (again.run_id, again.job_id) = (Some(902), Some(2));
        let mut checks = many("ok", "test", CheckStatus::Passed, 40);
        checks.push(again);
        d.take_jobs(902, Ok(jobs_read("RUNNING", checks)));
        d
    }

    #[test]
    fn a_push_leaves_the_open_log_where_it_is() {
        let mut app = reading_app();
        logged(&mut app, long_log(100, false));
        screen(90, 30, |f| app.draw(f));
        app.page.as_mut().unwrap().scroll = 20;
        let top = |app: &mut App| {
            let drawn = screen(90, 30, |f| app.draw(f));
            let row = app.page.as_ref().unwrap().body_area.y as usize;
            drawn.chars().skip(row * 90).take(90).collect::<String>()
        };
        let before = top(&mut app);
        assert!(before.contains("line "), "{before}");
        // The new pipeline's jobs come after the pipeline does.
        for next in [piped(902, "RUNNING"), pushed()] {
            let page = app.page.as_mut().unwrap();
            assert_eq!(page.refreshed(next), None);
            assert_eq!((page.log, page.scroll), (Some(1), 20));
            assert_eq!(top(&mut app), before);
            let drawn = screen(90, 30, |f| app.draw(f));
            assert!(
                drawn.contains("line 20") && drawn.contains("on GitLab"),
                "{drawn}"
            );
        }
        // That job is still followed.
        let before = Instant::now().checked_sub(JOB_POLL).unwrap();
        let page = app.page.as_mut().unwrap();
        page.log_polled = before;
        let key = page.log_key().unwrap();
        app.logs.inflight.insert(key);
        app.jobs.inflight.insert((gitlab_ref(7), 902));
        app.poll();
        let page = app.page.as_mut().unwrap();
        assert!(page.log_polled != before);
        page.scroll = 0;
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(
            drawn.contains("From an earlier pipeline · test · waiting"),
            "{drawn}"
        );
        // It ends, but its log can't be read any more.
        let key = app.page.as_ref().unwrap().log_key().unwrap();
        app.logged(
            key,
            Err(Unread {
                why: "This log is gone.".into(),
                last: true,
                again: false,
                wait: None,
                ended: Some((CheckStatus::Canceled, String::new())),
            }),
        );
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(
            drawn.contains("From an earlier pipeline · test · canceled"),
            "{drawn}"
        );
        assert!(!drawn.contains("Still running"), "{drawn}");
        // Leaving it picks the same job in the new pipeline.
        press(&mut app, KeyCode::Esc);
        let page = app.page.as_ref().unwrap();
        assert!(page.log.is_none() && page.left.is_none());
        assert_eq!(page.picked_check().and_then(|c| c.job_id), Some(2));
    }

    #[test]
    fn a_github_log_from_an_earlier_run_is_followed_to_its_end() {
        let mut d = detail(State::Open);
        for check in &mut d.checks {
            if check.job_id == Some(34) {
                check.status = CheckStatus::Running;
                check.completed = String::new();
            }
        }
        let mut app = app_with_page(d.clone());
        let page = app.page.as_mut().unwrap();
        page.show(Tab::Checks);
        page.log = Some(34);
        for check in &mut d.checks {
            check.run_id = check.run_id.map(|run| run + 1);
            check.job_id = check.job_id.map(|job| job + 100);
        }
        assert_eq!(page.refreshed(d), None);
        let mut log = long_log(3, false);
        logged(&mut app, log.clone());
        let before = Instant::now().checked_sub(JOB_POLL).unwrap();
        app.page.as_mut().unwrap().log_polled = before;
        app.logs.inflight.insert((pr::Host::GitHub, 34));
        app.poll();
        assert!(app.page.as_ref().unwrap().log_polled != before);
        log.done = true;
        log.ended = Some((CheckStatus::Failed, String::new()));
        logged(&mut app, log);
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(
            drawn.contains("From an earlier run · CI · failed"),
            "{drawn}"
        );
    }

    #[test]
    fn a_github_job_from_an_earlier_run_ends_as_github_says() {
        // Canceled while it waited for a runner, a job has no steps.
        for steps in [Vec::new(), long_log(3, true).steps] {
            let mut d = detail(State::Open);
            d.checks = vec![build_in(1, 10, CheckStatus::Running)];
            d.checks[0].started = pr::iso(600);
            let mut app = app_with_page(d.clone());
            let page = app.page.as_mut().unwrap();
            page.show(Tab::Checks);
            page.log = Some(10);
            d.checks = vec![build_in(2, 20, CheckStatus::Running)];
            page.refreshed(d);
            let mut log = long_log(0, true);
            log.steps = steps;
            log.ended = Some((CheckStatus::Failed, pr::iso(660)));
            logged(&mut app, log);
            for now in [700, 7_000] {
                app.now = now;
                let drawn = screen(90, 30, |f| app.draw(f));
                let words = "From an earlier run · CI · failed after 1m 0s";
                assert!(drawn.contains(words), "{drawn}");
            }
        }
    }

    #[test]
    fn a_job_from_an_earlier_run_is_not_run_again() {
        let mut d = detail(State::Open);
        d.can_write = true;
        d.checks = vec![build_in(1, 10, CheckStatus::Failed)];
        let mut app = app_with_page(d.clone());
        let page = app.page.as_mut().unwrap();
        page.show(Tab::Checks);
        page.log = Some(10);
        d.checks = vec![build_in(2, 20, CheckStatus::Failed)];
        page.refreshed(d);
        press(&mut app, KeyCode::Char('r'));
        let page = app.page.as_ref().unwrap();
        assert!(matches!(page.mode, Mode::Normal));
        let words = "This job is from an earlier run. Go back to the list to re-run the new one";
        assert_eq!(page.toast.as_deref(), Some(words));
        // Back on the list, the new one can be.
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('r'));
        assert!(matches!(app.page.as_ref().unwrap().mode, Mode::Rerun(_)));
    }

    #[test]
    fn a_gitlab_job_that_ended_before_a_push_has_its_log_finished() {
        let mut app = reading_app();
        logged(&mut app, long_log(3, false));
        let mut checks = many("ok", "test", CheckStatus::Passed, 40);
        checks.push(job_row("unit", "test", CheckStatus::Passed));
        let page = app.page.as_mut().unwrap();
        page.refreshed(with_jobs("SUCCESS", checks));
        page.refreshed(pushed());
        let before = Instant::now().checked_sub(JOB_POLL).unwrap();
        page.log_polled = before;
        app.logs.inflight.insert(page.log_key().unwrap());
        app.jobs.inflight.insert((gitlab_ref(7), 902));
        app.poll();
        assert!(app.page.as_ref().unwrap().log_polled != before);
    }

    #[test]
    fn a_job_its_trigger_allows_to_fail_says_so_after_a_push() {
        for (may_fail, words) in [
            (
                true,
                "From an earlier pipeline · test · failed, which is allowed",
            ),
            (false, "From an earlier pipeline · test · failed "),
        ] {
            let mut app = reading_app();
            let page = app.page.as_mut().unwrap();
            let Load::Ready(detail) = &mut page.detail else {
                unreachable!()
            };
            detail.checks.last_mut().unwrap().may_fail = may_fail;
            page.refreshed(pushed());
            // Asked about alone, the job has only its own setting.
            let mut log = long_log(3, true);
            log.ended = Some((CheckStatus::Failed, String::new()));
            logged(&mut app, log);
            let drawn = screen(90, 30, |f| app.draw(f));
            assert!(drawn.contains(words), "{drawn}");
        }
    }

    #[test]
    fn a_pick_is_kept_while_a_new_pipelines_jobs_load() {
        // From its log, left before they come, or from the list.
        for log in [Some(1), None] {
            let mut app = reading_app();
            let page = app.page.as_mut().unwrap();
            page.log = log;
            assert_eq!(page.picked_check().unwrap().name, "unit");
            page.refreshed(piped(902, "RUNNING"));
            screen(90, 30, |f| app.draw(f));
            if log.is_some() {
                press(&mut app, KeyCode::Esc);
                screen(90, 30, |f| app.draw(f));
            }
            // Another job is listed ahead of it by then.
            let mut next = pushed();
            next.checks.push(Check {
                job_id: Some(3),
                ..job_row("lint", "test", CheckStatus::Failed)
            });
            // So are more than fit on the screen.
            next.checks
                .extend(many("bad", "test", CheckStatus::Failed, 40));
            let page = app.page.as_mut().unwrap();
            page.refreshed(next);
            assert_eq!(page.picked_check().unwrap().name, "unit", "{log:?}");
            screen(90, 30, |f| app.draw(f));
            assert!(app.page.as_ref().unwrap().pick_in_view(), "{log:?}");
        }
    }

    #[test]
    fn leaving_an_earlier_log_picks_its_job_in_a_fold_too() {
        // The new pipeline's job waits, so it's behind the stage's fold.
        let mut next = pushed();
        next.checks.last_mut().unwrap().status = CheckStatus::Queued;
        // Left after its jobs are read, or before.
        for early in [false, true] {
            let mut app = reading_app();
            logged(&mut app, long_log(3, false));
            if early {
                app.page.as_mut().unwrap().refreshed(piped(902, "RUNNING"));
                press(&mut app, KeyCode::Esc);
                screen(90, 30, |f| app.draw(f));
            }
            app.page.as_mut().unwrap().refreshed(next.clone());
            if !early {
                press(&mut app, KeyCode::Esc);
            }
            let page = app.page.as_ref().unwrap();
            let picked = page.picked_check().and_then(|c| c.job_id);
            assert_eq!(picked, Some(2), "early: {early}");
        }
    }

    /// `CI / build` in `run`, as GitHub lists it once for each event.
    fn build_in(run: u64, job: u64, status: CheckStatus) -> Check {
        Check {
            name: "build".into(),
            workflow: "CI".into(),
            status,
            url: Some(format!(
                "https://github.com/o/r/actions/runs/{run}/job/{job}"
            )),
            started: String::new(),
            completed: String::new(),
            run_id: Some(run),
            job_id: Some(job),
            project: None,
            note: String::new(),
            may_fail: false,
        }
    }

    #[test]
    fn a_picked_check_stays_picked_beside_one_with_its_name() {
        use CheckStatus::*;
        let with = |checks: Vec<Check>| {
            let mut d = detail(State::Open);
            d.checks = checks;
            d
        };
        let mut app = app_with_page(with(vec![
            build_in(1, 10, Passed),
            build_in(2, 20, Running),
        ]));
        let page = app.page.as_mut().unwrap();
        page.show(Tab::Checks);
        let picked = |page: &Page| page.picked_check().unwrap().job_id;
        assert_eq!(picked(page), Some(20));
        // It passes, so the one before it is listed first.
        page.refreshed(with(vec![build_in(1, 10, Passed), build_in(2, 20, Passed)]));
        assert_eq!(picked(page), Some(20));
        // Run again, it's another job of its run.
        page.refreshed(with(vec![
            build_in(1, 10, Failed),
            build_in(2, 21, Running),
        ]));
        assert_eq!(picked(page), Some(21));
        // A push replaces both, and only the name is left to go by.
        page.refreshed(with(vec![
            build_in(3, 30, Running),
            build_in(4, 40, Running),
        ]));
        assert_eq!(picked(page), Some(30));
    }

    #[test]
    fn a_picked_status_stays_picked_beside_one_with_its_name() {
        // External statuses have no job, so their links tell them apart.
        let status = |link: &str, status| {
            let mut check = build_in(1, 1, status);
            check.url = Some(link.into());
            (check.run_id, check.job_id) = (None, None);
            check
        };
        let mut d = detail(State::Open);
        d.checks = vec![
            status("https://ci/a", CheckStatus::Passed),
            status("https://ci/b", CheckStatus::Running),
        ];
        let mut app = app_with_page(d.clone());
        let page = app.page.as_mut().unwrap();
        page.show(Tab::Checks);
        d.checks[1].status = CheckStatus::Passed;
        page.refreshed(d);
        let link = page.picked_check().unwrap().url.clone();
        assert_eq!(link.as_deref(), Some("https://ci/b"));
    }

    #[test]
    fn a_page_tells_the_gallery_what_its_pictures_may_use() {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 30))
            .expect("test terminal");
        for (host, cache) in [
            (
                pr::Host::GitLab("gitlab.example.com".into()),
                prmedia::Cache::Memory,
            ),
            (pr::Host::GitHub, prmedia::Cache::Disk),
        ] {
            let mut detail = detail(State::Open);
            detail.pr.host = host;
            let uploads = (cache == prmedia::Cache::Memory).then(|| crate::gitlab::Uploads {
                host: "gitlab.example.com".into(),
                project: "42".into(),
            });
            detail.uploads = uploads.clone();
            let mut app = app_with_page(detail);
            terminal.draw(|f| app.draw(f)).expect("draws");
            assert_eq!(app.gallery.cache(), cache);
            assert_eq!(app.gallery.project(), uploads.as_ref());
        }
    }

    #[test]
    fn a_click_on_a_picture_that_is_not_a_web_link_opens_nothing() {
        let mut detail = detail(State::Open);
        detail.body = "<img src=\"/nonexistent-leaf-test.png\" width=\"80\" height=\"80\">".into();
        let mut app = app_with_page(detail);
        app.gallery = Gallery::drawing();
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 30))
            .unwrap()
            .draw(|f| app.draw(f))
            .unwrap();
        let page = app.page.as_ref().unwrap();
        let top = page.cache.as_ref().unwrap().1.figures[0].top;
        let area = page.body_area;
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 2,
            row: area.y + u16::try_from(top - page.scroll).unwrap(),
            modifiers: KeyModifiers::NONE,
        };
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        app.mouse(click, &mut terminal).unwrap();
        let toast = app.page.unwrap().toast.unwrap();
        assert!(toast.starts_with("Couldn't open "), "{toast}");
    }

    #[test]
    fn a_disabled_forgejo_action_does_not_consume_an_available_binding() {
        let mut detail = detail(State::Open);
        detail.pr = crate::forgejo::parse_link("https://codeberg.org/o/r/pulls/7")
            .unwrap()
            .0;
        let mut app = app_with_page(detail);
        app.keys = toml::from_str::<crate::config::Config>("[keys.pr]\nreply = \"ctrl+?\"")
            .unwrap()
            .keys;
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        let key = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::CONTROL);
        assert_eq!(app.keys.pr.actions(&key), [PrAction::Reply, PrAction::Help]);
        assert!(app.page_key(key, &mut terminal).unwrap());
        let page = app.page.as_ref().unwrap();
        assert!(matches!(page.mode, Mode::Help));
        assert!(page.toast.is_none());

        app.page.as_mut().unwrap().mode = Mode::Normal;
        assert!(
            app.page_key(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
                &mut terminal
            )
            .unwrap()
        );
        let page = app.page.as_ref().unwrap();
        assert!(matches!(page.mode, Mode::Normal));
        assert_eq!(page.toast.as_deref(), Some(crate::forgejo::READ_ONLY));
    }

    #[test]
    fn the_comment_box_moves_by_line_with_the_arrows_home_and_end() {
        let mut app = app_with_page(detail(State::Open));
        app.page.as_mut().unwrap().mode = Mode::Compose {
            text: "abcd\nef".chars().collect(),
            cursor: 7,
            reply: None,
            refused: None,
        };
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        let mut press = |code| {
            app.page_key(KeyEvent::from(code), &mut terminal).unwrap();
        };
        press(KeyCode::Up);
        press(KeyCode::Char('X'));
        press(KeyCode::Home);
        press(KeyCode::Char('Y'));
        press(KeyCode::End);
        press(KeyCode::Down);
        press(KeyCode::Char('Z'));
        let Mode::Compose { text, .. } = &app.page.as_ref().unwrap().mode else {
            panic!("expected the composer");
        };
        assert_eq!(text.iter().collect::<String>(), "YabXcd\nefZ");
    }

    #[test]
    fn composing_or_filtering_keeps_printable_layout_keys() {
        let mut app = app_with_page(detail(State::Open));
        app.keys = toml::from_str::<crate::config::Config>(
            "[keys.layout]\n\"Ж?\" = \"j@\"\n[keys.pr]\nquit_now = \"j\"",
        )
        .unwrap()
        .keys;
        app.page.as_mut().unwrap().mode = Mode::Compose {
            text: Vec::new(),
            cursor: 0,
            reply: None,
            refused: None,
        };
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        let key = KeyEvent::new(KeyCode::Char('Ж'), KeyModifiers::SHIFT);
        assert!(app.page_key(key, &mut terminal).unwrap());
        assert!(matches!(
            &app.page.as_ref().unwrap().mode,
            Mode::Compose { text, .. } if text == &['Ж']
        ));
        assert!(
            !app.page_key(KeyEvent::from(KeyCode::Char('j')), &mut terminal)
                .unwrap()
        );

        app.page = None;
        app.list = Some(list_of(Vec::new()));
        assert!(
            app.key(KeyEvent::from(KeyCode::Char('?')), &mut terminal)
                .unwrap()
        );
        let list = app.list.unwrap();
        assert_eq!(list.typed.text(), "?");
        assert_eq!(list.scope, Scope::All);
    }

    #[test]
    fn forgejo_help_offers_the_browser_instead_of_write_actions() {
        let keys = KeysConfig::default();
        for kind in [Kind::Pull, Kind::Issue] {
            let help = help_rows(kind, Forge::Forgejo, &keys.pr);
            assert!(help.iter().any(|(_, text)| *text == "open on Forgejo"));
            assert!(!help.iter().any(|(_, text)| text.contains("reply")
                || text.contains("approve")
                || text.contains("merge")));
        }
    }

    #[test]
    fn headings_follow_the_theme_in_all_pr_markdown_tabs() {
        let mut detail = detail(State::Open);
        detail.body = "## Heading".into();
        detail.timeline[1].kind = EventKind::Comment {
            body: "## Heading".into(),
        };
        let mut app = app_with_page(detail);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 30))
            .expect("test terminal");

        for tab in [Tab::Summary, Tab::Timeline, Tab::Comments] {
            app.page.as_mut().expect("open PR").show(tab);
            for (colors, expected) in crate::scheme::HEADING_COLOR_CASES {
                app.look.set_test_colors(colors);
                terminal.draw(|f| app.draw(f)).expect("draws");
                let (_, body) = app
                    .page
                    .as_ref()
                    .and_then(|page| page.cache.as_ref())
                    .expect("drawn PR body");
                let heading = body
                    .lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .find(|span| span.content == "Heading")
                    .expect("Markdown heading");
                assert_eq!(heading.style.fg, Some(expected), "{tab:?}");
            }
        }
    }

    /// Draws a small square for every source but `broken`, as the real worker does.
    fn squares(sources: &[String]) -> Vec<Option<mermaid::Diagram>> {
        sources
            .iter()
            .map(|source| {
                (source.trim() != "broken").then(|| {
                    mermaid::Diagram::new(
                        r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"></svg>"#,
                    )
                    .expect("has a size")
                })
            })
            .collect()
    }

    /// Waits for every drawing on its way to land, as the screen's ticks do.
    fn landing(gallery: &mut Gallery) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while gallery.drawing_diagrams() {
            assert!(Instant::now() < deadline, "the drawings arrive");
            gallery.receive();
            std::thread::sleep(Duration::from_millis(5));
        }
        gallery.receive();
    }

    /// A gallery that draws diagrams with `squares` rather than a JavaScript runtime.
    fn sketching() -> Gallery {
        let mut gallery = Gallery::drawing();
        gallery.sketch(squares);
        gallery
    }

    #[test]
    fn a_mermaid_block_in_the_description_is_drawn_as_a_diagram() {
        let mut d = detail(State::Open);
        d.body = "Before\n\n```mermaid\ngraph LR\n  A-->B\n```\n\nAfter".into();
        let mut gallery = sketching();
        // Nothing is drawn yet, so the block shows as its source.
        let body = summary(&d, 80, &mut gallery, test_colors());
        assert!(body.figures.is_empty());
        assert!(texts(&body.lines).join("\n").contains("graph LR"));
        landing(&mut gallery);
        let body = summary(&d, 80, &mut gallery, test_colors());
        let figure = body.figures.first().expect("a diagram figure");
        assert!(figure.href.starts_with(DIAGRAM), "{}", figure.href);
        assert_eq!(gallery.shown(&figure.href), Shown::Image);
        assert!(gallery.size(&figure.href).is_some(), "it holds pixels");
        let text = texts(&body.lines).join("\n");
        assert!(!text.contains("graph LR"), "{text}");
        // The text around the fence stays.
        assert!(text.contains("Before"), "{text}");
        assert!(text.contains("After"), "{text}");
    }

    #[test]
    fn a_mermaid_block_that_cannot_be_drawn_stays_as_source() {
        let mut d = detail(State::Open);
        d.body = "```mermaid\nbroken\n```".into();
        let mut gallery = sketching();
        let _ = summary(&d, 80, &mut gallery, test_colors());
        landing(&mut gallery);
        let body = summary(&d, 80, &mut gallery, test_colors());
        assert!(body.figures.is_empty());
        assert!(texts(&body.lines).join("\n").contains("broken"));
    }

    #[test]
    fn each_diagram_in_a_pull_request_gets_a_figure_of_its_own() {
        let now = pr::seconds("2026-11-12T04:30:00Z").unwrap();
        let mut d = detail(State::Open);
        d.body = "```mermaid\ngraph LR\n  A-->B\n```".into();
        d.timeline.push(pr::Event {
            id: None,
            at: "2026-11-12T04:00:00Z".into(),
            actor: "ana".into(),
            kind: EventKind::Comment {
                body: "```mermaid\ngraph TD\n  C-->D\n```\n\n```mermaid\ngraph LR\n  A-->B\n```"
                    .into(),
            },
            resolved: false,
        });
        let mut gallery = sketching();
        let _ = summary(&d, 80, &mut gallery, test_colors());
        let _ = comments(&d, 80, now, None, true, &mut gallery, test_colors());
        landing(&mut gallery);
        let described = summary(&d, 80, &mut gallery, test_colors());
        let listed = comments(&d, 80, now, None, true, &mut gallery, test_colors());
        let described: Vec<String> = described.figures.iter().map(|f| f.href.clone()).collect();
        let listed: Vec<String> = listed.figures.iter().map(|f| f.href.clone()).collect();
        assert_eq!(described.len(), 1);
        assert_eq!(listed.len(), 2);
        // The comment's second diagram is the description's, so they share a drawing.
        assert_eq!(listed[1], described[0]);
        assert_ne!(listed[0], listed[1]);
        for href in &listed {
            assert_eq!(gallery.shown(href), Shown::Image);
        }
        let text = texts(&listed_lines(&d, now, &mut gallery)).join("\n");
        assert!(!text.contains("graph TD"), "{text}");
    }

    fn listed_lines(d: &Detail, now: i64, gallery: &mut Gallery) -> Vec<Line<'static>> {
        comments(d, 80, now, None, true, gallery, test_colors()).lines
    }

    #[test]
    fn a_pull_request_draws_its_diagrams_once_they_are_drawn() {
        let mut d = detail(State::Open);
        d.body = "```mermaid\ngraph LR\n  A-->B\n```".into();
        let mut app = app_with_page(d);
        app.gallery = sketching();
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 40))
            .expect("test terminal");
        terminal.draw(|f| app.draw(f)).expect("draws");
        landing(&mut app.gallery);
        terminal.draw(|f| app.draw(f)).expect("draws");
        let (_, body) = app
            .page
            .as_ref()
            .and_then(|page| page.cache.as_ref())
            .expect("drawn PR body");
        let figure = body
            .figures
            .iter()
            .find(|figure| figure.href.starts_with(DIAGRAM))
            .expect("a diagram figure");
        assert_eq!(app.gallery.shown(&figure.href), Shown::Image);
        let text = texts(&body.lines).join("\n");
        assert!(!text.contains("graph LR"), "{text}");
    }

    #[test]
    fn a_selection_goes_when_a_diagram_arrives() {
        let mut d = detail(State::Open);
        d.body = "```mermaid\ngraph LR\n  A-->B\n```".into();
        let mut app = app_with_page(d);
        app.gallery = sketching();
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 40))
            .expect("test terminal");
        terminal.draw(|f| app.draw(f)).expect("draws");
        let page = app.page.as_mut().expect("open PR");
        page.selection = Some(Selection {
            anchor: (0, 0),
            head: (0, 3),
        });
        landing(&mut app.gallery);
        terminal.draw(|f| app.draw(f)).expect("draws");
        let page = app.page.as_ref().expect("open PR");
        assert_eq!(page.selection, None, "the rows it was over moved");
    }

    #[test]
    fn headings_follow_the_theme_when_pr_markdown_has_media() {
        for (colors, expected) in crate::scheme::HEADING_COLOR_CASES {
            let body = with_media(
                "## Heading\n\n![Figure](https://example.com/figure.png)",
                80,
                0,
                &mut Gallery::plain(),
                MarkdownColors::uniform(colors),
            );
            assert_eq!(body.figures.len(), 1);
            let heading = body
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == "Heading")
                .expect("Markdown heading");
            assert_eq!(heading.style.fg, Some(expected));
        }
    }

    #[test]
    fn live_refresh_polls_ready_prs_and_issues_every_ten_seconds() {
        for kind in [Kind::Pull, Kind::Issue] {
            let mut next = detail(State::Open);
            next.kind = kind;
            next.checks.clear();
            let mut app = app_with_page(next);
            let before = Instant::now() - Duration::from_secs(11);
            let page = app.page.as_mut().unwrap();
            page.polled = before;
            let pr = page.pr.clone();
            app.details.get_mut(&pr).unwrap().1 = before;
            app.inflight.insert(pr);
            app.poll();
            let asked = app.page.as_ref().unwrap().polled;
            assert!(
                asked > before,
                "ready {kind:?} wasn't polled after ten seconds"
            );
            app.poll();
            assert_eq!(app.page.as_ref().unwrap().polled, asked);
        }
    }

    #[test]
    fn live_refresh_waits_for_page_interaction_to_finish() {
        for blocked in 0..5 {
            let mut next = detail(State::Open);
            next.checks[0].status = CheckStatus::Running;
            let mut app = app_with_page(next);
            let before = Instant::now() - Duration::from_secs(21);
            let page = app.page.as_mut().unwrap();
            page.polled = before;
            match blocked {
                0 => {
                    page.mode = Mode::Compose {
                        text: "draft".chars().collect(),
                        cursor: 5,
                        reply: None,
                        refused: None,
                    }
                }
                1 => page.mode = Mode::Help,
                2 => {
                    page.selection = Some(Selection {
                        anchor: (0, 0),
                        head: (0, 2),
                    })
                }
                3 => page.dragging = true,
                _ => page.busy = Some("Posting comment…".into()),
            }
            let pr = page.pr.clone();
            app.details.get_mut(&pr).unwrap().1 = before;
            app.inflight.insert(pr);
            app.poll();
            assert_eq!(
                app.page.as_ref().unwrap().polled,
                before,
                "interaction {blocked}"
            );
        }
    }

    #[test]
    fn live_refresh_defers_arrivals_and_preserves_the_reply_target() {
        for composing in [true, false] {
            let mut app = app_with_page(detail(State::Open));
            let page = app.page.as_mut().unwrap();
            page.show(Tab::Comments);
            if composing {
                page.reply();
            } else {
                page.selection = Some(Selection {
                    anchor: (0, 0),
                    head: (0, 2),
                });
            }
            let mut next = detail(State::Open);
            next.title = "updated".into();
            next.timeline.insert(1, next.timeline[0].clone());
            page.refreshed(next);
            let Load::Ready(shown) = &page.detail else {
                panic!("expected detail")
            };
            assert_ne!(shown.title, "updated");
            assert_eq!(page.focus, Some(1));
            if composing {
                assert!(
                    matches!(&page.mode, Mode::Compose { reply: Some(actor), .. } if actor == "bot")
                );
            }
            page.mode = Mode::Normal;
            page.selection = None;
            app.poll();
            let page = app.page.as_ref().unwrap();
            assert!(page.pending.is_none());
            assert_eq!(page.focus, Some(2));
            let Load::Ready(shown) = &page.detail else {
                panic!("expected detail")
            };
            assert_eq!(shown.title, "updated");
            assert_eq!(shown.timeline[page.focus.unwrap()].actor, "bot");
        }
    }

    #[test]
    fn live_refresh_keeps_edited_reply_targets_when_timeline_reorders() {
        for (before, after) in [
            (
                EventKind::Comment {
                    body: "before".into(),
                },
                EventKind::Comment {
                    body: "after".into(),
                },
            ),
            (
                EventKind::Review {
                    verdict: Verdict::Commented,
                    body: "before".into(),
                },
                EventKind::Review {
                    verdict: Verdict::Dismissed,
                    body: "after".into(),
                },
            ),
            (
                EventKind::Inline {
                    path: "src/pr.rs".into(),
                    body: "before".into(),
                },
                EventKind::Inline {
                    path: "src/pr.rs".into(),
                    body: "after".into(),
                },
            ),
        ] {
            for id in [None, Some("reply-id")] {
                let mut old = detail(State::Open);
                old.timeline[1].id = id.map(str::to_owned);
                old.timeline[1].kind = before.clone();
                let mut next = old.clone();
                next.timeline[1].kind = after.clone();
                next.timeline.swap(0, 1);
                let mut page = Page::new(old.pr.clone(), old.kind, Load::Ready(old));
                page.show(Tab::Comments);
                page.refreshed(next);
                assert_eq!(
                    page.focus,
                    Some(0),
                    "an edit must not clear the reply target"
                );
                page.reply();
                let Mode::Compose { text, reply, .. } = &page.mode else {
                    panic!("expected the composer");
                };
                assert_eq!(text.iter().collect::<String>(), "> after\n\n");
                assert_eq!(reply.as_deref(), Some("bot"));
            }
        }
    }

    #[test]
    fn live_refresh_uses_ids_for_colliding_comments_and_drops_deleted_targets() {
        for kind in [Kind::Pull, Kind::Issue] {
            let mut old = detail(State::Open);
            old.kind = kind;
            old.timeline[1].id = Some("IC_picked".into());
            let mut other = old.timeline[1].clone();
            other.id = Some("IC_other".into());
            old.timeline.push(other);
            let mut next = old.clone();
            next.timeline.swap(1, 2);
            next.timeline[2].kind = EventKind::Comment {
                body: "edited".into(),
            };
            let mut page = Page::new(old.pr.clone(), kind, Load::Ready(old));
            page.show(Tab::Comments);
            page.refreshed(next.clone());
            assert_eq!(page.focus, Some(2));
            next.timeline.remove(2);
            page.refreshed(next);
            assert_eq!(
                page.focus, None,
                "must not switch to the other comment's ID"
            );
        }
    }

    #[test]
    fn live_refresh_drops_ambiguous_reply_targets() {
        for duplicate_before in [true, false] {
            let mut old = detail(State::Open);
            if duplicate_before {
                old.timeline.push(old.timeline[1].clone());
            }
            let mut next = old.clone();
            if duplicate_before {
                next.timeline.remove(1);
            } else {
                next.timeline.push(next.timeline[1].clone());
            }
            let mut page = Page::new(old.pr.clone(), old.kind, Load::Ready(old));
            page.show(Tab::Comments);
            page.refreshed(next);
            assert_eq!(page.focus, None, "ambiguous before: {duplicate_before}");
        }
    }

    #[test]
    fn live_refresh_keeps_the_five_second_poll_for_shown_running_logs() {
        let mut app = app_with_page(detail(State::Open));
        let before = Instant::now() - Duration::from_secs(6);
        let page = app.page.as_mut().unwrap();
        page.tab = Tab::Checks;
        page.log = Some(34);
        page.log_polled = before;
        app.logs.jobs.insert(
            (pr::Host::GitHub, 34),
            Load::Ready(pr::JobLog {
                steps: Vec::new(),
                done: false,
                missing: None,
                cut: false,
                ended: None,
            }),
        );
        app.logs.inflight.insert((pr::Host::GitHub, 34));
        app.poll();
        let asked = app.page.as_ref().unwrap().log_polled;
        assert!(asked > before);
        app.poll();
        assert_eq!(app.page.as_ref().unwrap().log_polled, asked);
        let page = app.page.as_mut().unwrap();
        page.tab = Tab::Summary;
        page.log_polled = before;
        app.poll();
        assert_eq!(app.page.as_ref().unwrap().log_polled, before);
    }

    #[test]
    fn the_composer_shows_only_its_own_refusal() {
        let draw = |page: &Page| {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 10))
                .expect("test terminal");
            terminal
                .draw(|f| footer(f, page, f.area(), 0, 100, &Keymap::default()))
                .expect("draws");
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect::<String>()
        };
        let mut page = Page::new(
            PrRef {
                repo: "o/r".into(),
                number: 1,
                host: pr::Host::GitHub,
            },
            Kind::Pull,
            Load::Loading,
        );
        page.mode = Mode::Compose {
            text: Vec::new(),
            cursor: 0,
            reply: None,
            refused: None,
        };
        page.toast = Some("A background refresh failed".into());
        let text = draw(&page);
        assert!(text.contains("enter send"), "{text}");
        assert!(!text.contains("background refresh"), "{text}");
        if let Mode::Compose { refused, .. } = &mut page.mode {
            *refused = empty_comment("", false);
        }
        assert!(draw(&page).contains("Can't post an empty comment"));
    }

    #[test]
    fn a_long_comment_keeps_the_cursor_row_on_screen() {
        let draw = |page: &Page| {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 24))
                .expect("test terminal");
            terminal
                .draw(|f| footer(f, page, f.area(), 0, 40, &Keymap::default()))
                .expect("draws");
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect::<String>()
        };
        let text: Vec<char> = (1..=12)
            .map(|n| format!("line{n}"))
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .collect();
        let mut page = Page::new(
            PrRef {
                repo: "o/r".into(),
                number: 1,
                host: pr::Host::GitHub,
            },
            Kind::Pull,
            Load::Loading,
        );
        page.mode = Mode::Compose {
            cursor: text.len(),
            text,
            reply: None,
            refused: None,
        };
        assert!(draw(&page).contains("line12▏"), "at the end");
        if let Mode::Compose { cursor, .. } = &mut page.mode {
            *cursor = 0;
        }
        assert!(draw(&page).contains("▏line1"), "at the start");
    }

    #[test]
    fn wrapping_names_the_row_that_holds_a_character() {
        assert_eq!(wrap_at("one two three", 8, 0).1, 0);
        assert_eq!(wrap_at("one two three", 8, 8).1, 1);
        assert_eq!(wrap_at("ab\ncd", 20, 3).1, 1);
    }

    #[test]
    fn empty_comments_and_quote_only_replies_are_not_posted() {
        assert!(empty_comment("", false).is_some());
        assert!(empty_comment("", true).is_some());
        assert!(empty_comment("> what bot said", true).is_some());
        assert!(empty_comment(">\n> two lines", true).is_some());
        assert_eq!(empty_comment("> what bot said\n\nthanks", true), None);
        assert_eq!(empty_comment("thanks", false), None);
        // A comment of your own may be a quote alone.
        assert_eq!(empty_comment("> from the docs", false), None);
    }

    #[test]
    fn a_finished_job_whose_log_failed_is_asked_again_while_shown() {
        // A log GitHub refused is asked for again only when it's told to.
        for again in [true, false] {
            let mut app = app_with_page(detail(State::Open));
            let before = Instant::now() - Duration::from_secs(6);
            let page = app.page.as_mut().unwrap();
            page.tab = Tab::Checks;
            page.log = Some(34);
            page.log_polled = before;
            app.logs.jobs.insert(
                (pr::Host::GitHub, 34),
                Load::Ready(pr::JobLog {
                    steps: Vec::new(),
                    done: true,
                    missing: Some(pr::Missing {
                        why: "HTTP 503".into(),
                        again,
                    }),
                    cut: false,
                    ended: None,
                }),
            );
            app.logs.inflight.insert((pr::Host::GitHub, 34));
            app.poll();
            assert_eq!(app.page.as_ref().unwrap().log_polled > before, again);
            app.page.as_mut().unwrap().log_polled = before;
            app.ask_for_log(34);
            assert!(app.page.as_ref().unwrap().log_polled > before);
        }
    }

    #[test]
    fn a_refusal_stops_the_wait_for_a_finished_jobs_log() {
        for again in [true, false] {
            let mut d = detail(State::Open);
            d.checks = vec![build_in(1, 1, CheckStatus::Passed)];
            let mut app = app_with_page(d);
            let page = app.page.as_mut().unwrap();
            page.show(Tab::Checks);
            page.log = Some(1);
            page.log_init = true;
            page.open_steps.insert(0);
            let key = page.log_key().unwrap();
            let mut log = long_log(1, true);
            log.steps[0].items.clear();
            log.missing = Some(pr::Missing {
                why: "Trying again every few seconds. (HTTP 503)".into(),
                again: true,
            });
            app.logs.jobs.insert(key.clone(), Load::Ready(log));
            app.logged(
                key.clone(),
                Err(Unread {
                    why: "HTTP 403".into(),
                    last: false,
                    again,
                    wait: None,
                    ended: None,
                }),
            );
            let before = Instant::now().checked_sub(JOB_POLL).unwrap();
            let page = app.page.as_mut().unwrap();
            page.toast = None;
            page.log_polled = before;
            // A read that looks under way keeps the test off the network.
            app.logs.inflight.insert(key);
            app.poll();
            let asked = app.page.as_ref().unwrap().log_polled != before;
            assert_eq!(asked, again);
            let drawn = screen(160, 30, |f| app.draw(f));
            assert!(drawn.contains("HTTP 403"), "{drawn}");
            assert_eq!(drawn.contains("rying again every"), again, "{drawn}");
        }
    }

    fn texts(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| plain(l).trim_end().to_owned())
            .collect()
    }

    #[test]
    fn the_comments_tab_holds_only_comments_in_full() {
        let now = pr::seconds("2026-11-12T04:30:00Z").unwrap();
        let mut d = detail(State::Open);
        d.timeline.push(pr::Event {
            id: None,
            at: "2026-11-12T04:00:00Z".into(),
            actor: "ana".into(),
            kind: EventKind::Commit {
                sha: "abc1234".into(),
                headline: "fix it".into(),
            },
            resolved: false,
        });
        let Listed { lines, starts, .. } = comments(
            &d,
            60,
            now,
            None,
            true,
            &mut Gallery::plain(),
            test_colors(),
        );
        let shown = texts(&lines);
        assert!(shown[0].starts_with("◆  bot commented"), "{shown:?}");
        // Picked, it's pointed at, its rail is thick, and enter is named.
        let picked = comments(
            &d,
            60,
            now,
            Some(1),
            true,
            &mut Gallery::plain(),
            test_colors(),
        )
        .lines;
        let picked = texts(&picked);
        assert!(picked[0].starts_with("▶  bot commented"), "{picked:?}");
        assert!(picked[0].contains("enter replies"), "{picked:?}");
        assert!(picked[1].starts_with('┃'), "{picked:?}");
        // Too narrow for the hint, the header keeps its own words whole.
        let narrow = comments(
            &d,
            24,
            now,
            Some(1),
            true,
            &mut Gallery::plain(),
            test_colors(),
        )
        .lines;
        let narrow = texts(&narrow);
        assert!(narrow[0].starts_with("▶  bot commented"), "{narrow:?}");
        assert!(!narrow[0].contains("enter"), "{narrow:?}");
        assert!(shown.iter().any(|l| l.contains("line 30")));
        assert!(
            !shown
                .iter()
                .any(|l| l.contains("opened") || l.contains("abc1234"))
        );
        assert_eq!(starts.len(), d.timeline.len());
        assert_eq!(starts[1], 0);

        d.timeline.truncate(1);
        let lines = comments(
            &d,
            60,
            now,
            None,
            true,
            &mut Gallery::plain(),
            test_colors(),
        )
        .lines;
        assert!(texts(&lines)[0].starts_with("No comments on this pull request yet"));
    }

    #[test]
    fn line_comment_failures_stay_visible_in_comments_and_timeline() {
        let mut d = detail(State::Open);
        d.timeline.truncate(1);
        let mut app = app_with_page(d);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 20))
            .expect("test terminal");

        for (status, notice) in [
            (pr::InlineComments::Unavailable, "Line comments unavailable"),
            (pr::InlineComments::Stale, "Line comments not refreshed"),
            (
                pr::InlineComments::Partial,
                "Showing part of the activity. Open it in your browser for the rest.",
            ),
        ] {
            let page = app.page.as_mut().unwrap();
            let Load::Ready(detail) = &page.detail else {
                unreachable!()
            };
            let mut next = detail.clone();
            next.inline_comments = status;
            page.refreshed(next);
            for tab in [Tab::Comments, Tab::Timeline] {
                app.page.as_mut().unwrap().show(tab);
                terminal.draw(|f| app.draw(f)).expect("draws");
                let buffer = terminal.backend().buffer();
                let screen = (0..buffer.area.height)
                    .map(|y| {
                        (0..buffer.area.width)
                            .map(|x| buffer[(x, y)].symbol())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(screen.contains(notice), "{screen}");
                assert!(!screen.contains("No comments"), "{screen}");
            }
        }
    }

    #[test]
    fn tabs_step_from_comments_to_code_to_checks_for_a_pull_request_only() {
        let pr = PrRef {
            repo: "o/r".into(),
            number: 1,
            host: pr::Host::GitHub,
        };
        let mut page = Page::new(pr.clone(), Kind::Pull, Load::Ready(detail(State::Open)));
        assert_eq!(page.step(1, false), Step::Tab(Tab::Timeline));
        assert_eq!(page.step(-1, false), Step::Stay);
        assert_eq!(page.step(-1, true), Step::Tab(Tab::Checks));
        page.show(Tab::Comments);
        // Opening Comments picks the first comment, ready to reply to.
        assert_eq!(page.focus, Some(1));
        assert_eq!(page.step(1, false), Step::Code);
        page.show(Tab::Checks);
        assert_eq!(page.step(-1, false), Step::Code);
        assert_eq!(page.step(1, false), Step::Stay);

        let mut issue = Page::new(pr, Kind::Issue, Load::Ready(detail(State::Open)));
        issue.show(Tab::Comments);
        assert_eq!(issue.step(1, false), Step::Stay);
        assert_eq!(issue.step(1, true), Step::Tab(Tab::Summary));
        issue.pick(1);
        assert_eq!(issue.tab, Tab::Comments, "picking stays on Comments");
    }

    #[test]
    fn replying_quotes_only_the_picked_comment() {
        let mut d = detail(State::Open);
        d.timeline.push(pr::Event {
            id: None,
            at: "2026-11-12T04:00:00Z".into(),
            actor: "ana".into(),
            kind: EventKind::Comment {
                body: "Second thought".into(),
            },
            resolved: false,
        });
        let pr = PrRef {
            repo: "o/r".into(),
            number: 1,
            host: pr::Host::GitHub,
        };
        let mut page = Page::new(pr, Kind::Pull, Load::Ready(d));
        page.show(Tab::Comments);
        page.pick(1);
        assert_eq!(page.focus, Some(2));
        page.reply();
        let Mode::Compose { text, reply, .. } = &page.mode else {
            panic!("expected the composer");
        };
        assert_eq!(text.iter().collect::<String>(), "> Second thought\n\n");
        assert_eq!(reply.as_deref(), Some("ana"));
    }

    #[test]
    fn the_summary_shows_only_what_has_something_to_say() {
        let body = summary(
            &detail(State::Open),
            80,
            &mut Gallery::plain(),
            test_colors(),
        );
        let text = texts(&body.lines).join("\n");
        assert!(text.contains("Status     Ready to merge"), "{text}");
        assert!(text.contains("Branch     fix/find → main"), "{text}");
        assert!(text.contains("Reviewers  ✓ ann"), "{text}");
        assert!(text.contains("Labels     size:M"), "{text}");
        assert!(text.contains("✗ CI / test"), "{text}");
        assert!(
            !text.contains("CodeRabbit"),
            "passing checks stay out: {text}"
        );
        assert!(
            text.contains("Searching don't skips every don’t."),
            "{text}"
        );
        assert!(text.contains("▣ Before"), "without Kitty graphics: {text}");
        assert!(body.figures.is_empty());

        let mut bare = detail(State::Open);
        bare.reviewers.clear();
        bare.labels.clear();
        let text =
            texts(&summary(&bare, 80, &mut Gallery::plain(), test_colors()).lines).join("\n");
        assert!(
            !text.contains("Reviewers") && !text.contains("Labels"),
            "{text}"
        );
    }

    #[test]
    fn long_timeline_comments_are_cut_short_until_expanded() {
        let now = pr::seconds("2026-11-12T04:30:00Z").unwrap();
        let short = texts(
            &timeline(
                &detail(State::Open),
                60,
                now,
                false,
                None,
                &mut Gallery::plain(),
                test_colors(),
            )
            .lines,
        );
        assert!(short[0].starts_with("●  marcos opened this pull request"));
        assert!(short.iter().any(|l| l.contains("more lines · e expands")));
        let long = texts(
            &timeline(
                &detail(State::Open),
                60,
                now,
                true,
                None,
                &mut Gallery::plain(),
                test_colors(),
            )
            .lines,
        );
        assert!(long.iter().any(|l| l.contains("line 30")));
        assert!(!long.iter().any(|l| l.contains("more lines")));
    }

    #[test]
    fn actions_follow_the_state() {
        assert!(matches!(
            available(&detail(State::Open), 'm'),
            Ok(Next::Merge)
        ));
        assert!(available(&detail(State::Draft), 'm').is_err());
        assert!(available(&detail(State::Merged), 'm').is_err());
        assert!(matches!(
            available(&detail(State::Closed), 'x'),
            Ok(Next::Confirm(Action::Reopen))
        ));
        assert!(matches!(
            available(&detail(State::Draft), 'r'),
            Ok(Next::Now(Action::Ready))
        ));
        let mut conflicted = detail(State::Open);
        conflicted.mergeability = Mergeability::Conflicts;
        assert!(available(&conflicted, 'm').is_err());
        let mut reader = detail(State::Open);
        reader.can_write = false;
        assert!(available(&reader, 'm').is_err());
    }

    #[test]
    fn the_list_shows_each_row_once_per_tab_and_filters() {
        let entry = |number, title: &str| Entry {
            pr: PrRef {
                repo: "o/r".into(),
                number,
                host: pr::Host::GitHub,
            },
            title: title.into(),
            author: "me".into(),
            updated: format!("2026-11-12T04:0{number}:00Z"),
            draft: false,
            ended: None,
        };
        let mut list = list_of(vec![
            Slot {
                source: Source::Authored(Kind::Pull),
                status: Status::Open,
                results: Some(SearchResults::complete(vec![
                    entry(1, "fix quotes"),
                    entry(2, "add pr"),
                ])),
                fetch: Fetch::Done,
                background: false,
            },
            Slot {
                source: Source::Reviewing,
                status: Status::Open,
                results: Some(SearchResults::complete(vec![entry(2, "add pr")])),
                fetch: Fetch::Loading,
                background: false,
            },
            Slot {
                source: Source::Authored(Kind::Issue),
                status: Status::Open,
                results: Some(SearchResults::complete(vec![entry(3, "crash on open")])),
                fetch: Fetch::Done,
                background: false,
            },
            Slot {
                source: Source::Authored(Kind::Issue),
                status: Status::Done,
                results: Some(SearchResults::complete(vec![
                    entry(4, "old crash"),
                    entry(5, "older crash"),
                ])),
                fetch: Fetch::Idle,
                background: false,
            },
        ]);
        assert_eq!(list.count(), 2);
        // Newest first, across searches.
        assert_eq!(list.picked().map(|pr| pr.number), Some(2));
        assert!(list.loading());
        list.typed = "quotes".into();
        assert_eq!(list.picked().map(|pr| pr.number), Some(1));
        list.typed.clear();
        list.show(Kind::Issue);
        assert_eq!(list.count(), 1);
        assert!(!list.loading());
        assert_eq!(list.picked().map(|pr| pr.number), Some(3));
        // The done switch shows the other searches, and the tab stays.
        list.selected = 0;
        list.show_status(Status::Done);
        assert_eq!(list.kind, Kind::Issue);
        assert_eq!(list.count(), 2);
        assert_eq!(list.picked().map(|pr| pr.number), Some(5));
    }

    fn list_of(slots: Vec<Slot>) -> List {
        List {
            kind: Kind::Pull,
            status: Status::Open,
            scope: Scope::All,
            slots,
            me: Some("me".into()),
            tab_hits: Vec::new(),
            typed: TextBox::default(),
            selected: 0,
            resting: None,
            hits: Vec::new(),
            pressed: None,
            note: None,
            shown: Vec::new(),
            shown_area: Rect::default(),
            selection: None,
            dragging: false,
            polled: Instant::now(),
            pending: Vec::new(),
        }
    }

    fn live_rows() -> Vec<Slot> {
        [Status::Open, Status::Done]
            .into_iter()
            .flat_map(|status| {
                [
                    Source::Authored(Kind::Pull),
                    Source::Reviewing,
                    Source::Authored(Kind::Issue),
                ]
                .into_iter()
                .map(move |source| Slot {
                    source,
                    status,
                    results: Some(SearchResults::complete(vec![live_row(1), live_row(2)])),
                    fetch: Fetch::Done,
                    background: false,
                })
            })
            .collect()
    }

    fn live_row(number: u64) -> Entry {
        Entry {
            pr: PrRef {
                repo: "o/r".into(),
                number,
                host: pr::Host::GitHub,
            },
            title: format!("row {number}"),
            author: "me".into(),
            updated: format!("2026-11-12T04:0{number}:00Z"),
            draft: false,
            ended: None,
        }
    }

    #[test]
    fn a_partial_merged_list_does_not_claim_the_repository_has_no_merges() {
        let pr::Host::Forgejo(instance) =
            crate::forgejo::parse_link("https://codeberg.org/o/r/pulls/7")
                .unwrap()
                .0
                .host
        else {
            unreachable!("a Codeberg link is on Forgejo")
        };
        let mut list = list_of(vec![Slot {
            source: Source::ForgejoRepo {
                instance,
                repo: "o/r".into(),
                kind: Kind::Pull,
            },
            status: Status::Done,
            results: None,
            fetch: Fetch::Loading,
            background: false,
        }]);
        list.status = Status::Done;
        list.searched(
            0,
            Ok(SearchResults {
                entries: Vec::new(),
                truncated: true,
            }),
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|f| draw_list(f, &mut list, 0, None, &Keymap::default()))
            .unwrap();
        let drawn: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(drawn.contains("Partial list"), "{drawn}");
        assert!(drawn.contains("The repository may have more."), "{drawn}");
    }

    #[test]
    fn partial_list_warning_follows_the_displayed_rows_through_refreshes() {
        let pr::Host::Forgejo(instance) =
            crate::forgejo::parse_link("https://codeberg.org/o/r/pulls/7")
                .unwrap()
                .0
                .host
        else {
            unreachable!("a Codeberg link is on Forgejo")
        };
        let mut list = list_of(vec![Slot {
            source: Source::ForgejoRepo {
                instance,
                repo: "o/r".into(),
                kind: Kind::Pull,
            },
            status: Status::Open,
            results: None,
            fetch: Fetch::Loading,
            background: false,
        }]);
        list.searched(
            0,
            Ok(SearchResults {
                entries: vec![live_row(1)],
                truncated: true,
            }),
        );
        assert!(list.truncated());
        assert_eq!(list.reload(true).len(), 1);
        assert!(list.loading());
        assert!(list.truncated());
        list.searched(0, Err("offline".into()));
        assert_eq!(list.failure().as_deref(), Some("offline"));
        assert!(list.truncated());

        list.reload(true);
        list.dragging = true;
        list.searched(0, Ok(SearchResults::complete(vec![live_row(2)])));
        assert_eq!(list.picked().map(|pr| pr.number), Some(1));
        assert!(list.truncated());
        list.dragging = false;
        list.poll();
        assert_eq!(list.picked().map(|pr| pr.number), Some(2));
        assert!(!list.truncated());
    }

    #[test]
    fn live_refresh_polls_only_shown_list_searches_and_throttles_failures() {
        for kind in [Kind::Pull, Kind::Issue] {
            for status in [Status::Open, Status::Done] {
                let mut list = list_of(live_rows());
                list.kind = kind;
                list.status = status;
                let picked = list.picked();
                let before = Instant::now() - Duration::from_secs(11);
                list.polled = before;
                let asks = list.poll();
                assert_eq!(asks.len(), if kind == Kind::Pull { 2 } else { 1 });
                assert!(list.polled > before);
                assert_eq!(list.picked(), picked);
                for slot in &list.slots {
                    assert_eq!(
                        matches!(slot.fetch, Fetch::Loading),
                        slot.source.kind() == kind && slot.status == status
                    );
                }
                for (index, source, asked_status) in asks {
                    assert_eq!(source.kind(), kind);
                    assert_eq!(asked_status, status);
                    list.searched(index, Err("offline".into()));
                }
                assert_eq!(list.picked(), picked);
                assert_eq!(list.count(), 2);
                assert!(list.poll().is_empty());
                list.polled = Instant::now() - Duration::from_secs(9);
                assert!(list.poll().is_empty());
                list.polled = before;
                assert!(!list.poll().is_empty());
            }
        }
    }

    #[test]
    fn assigned_does_not_restart_a_search_still_out_of_scope() {
        let mut list = list_of(live_rows());
        list.scope = Scope::Assigned;
        list.polled = Instant::now() - Duration::from_secs(11);
        let asks = list.poll();
        assert!(!asks.is_empty());
        list.polled = Instant::now() - Duration::from_secs(11);
        assert!(
            list.poll().is_empty(),
            "the searches outside Assigned are still out"
        );
    }

    #[test]
    fn live_refresh_skips_filtered_or_selected_lists_and_hidden_lists() {
        for blocked in 0..3 {
            let mut list = list_of(live_rows());
            let before = Instant::now() - Duration::from_secs(11);
            list.polled = before;
            match blocked {
                0 => list.typed = "row".into(),
                1 => list.dragging = true,
                _ => {
                    list.selection = Some(Selection {
                        anchor: (0, 0),
                        head: (0, 2),
                    })
                }
            }
            assert!(list.poll().is_empty());
            assert_eq!(list.polled, before);
        }
        let mut app = app_with_page(detail(State::Open));
        let mut list = list_of(live_rows());
        let before = Instant::now() - Duration::from_secs(11);
        list.polled = before;
        app.list = Some(list);
        app.poll();
        let list = app.list.as_ref().unwrap();
        assert_eq!(list.polled, before);
        assert!(!list.loading());
    }

    #[test]
    fn live_refresh_keeps_rows_while_filtering() {
        let mut list = list_of(vec![live_rows().remove(0)]);
        list.polled -= POLL;
        assert_eq!(list.poll().len(), 1);
        list.typed = "row".into();
        list.searched(
            0,
            Ok(SearchResults::complete(vec![
                live_row(1),
                live_row(2),
                live_row(3),
            ])),
        );
        assert_eq!(list.count(), 2);
        assert!(list.poll().is_empty());
        assert_eq!(list.count(), 2);
        list.typed.clear();
        assert!(list.poll().is_empty());
        assert_eq!(list.count(), 3);
        list.typed = "row".into();
        list.reload(false);
        list.searched(
            0,
            Ok(SearchResults::complete(vec![live_row(1), live_row(2)])),
        );
        assert_eq!(
            list.count(),
            2,
            "manual reload still updates filtered results"
        );
    }

    #[test]
    fn live_refresh_keeps_picked_identity_when_rows_reorder_after_a_drag() {
        let mut list = list_of(vec![live_rows().remove(0)]);
        let picked = list.picked();
        list.dragging = true;
        list.selection = Some(Selection {
            anchor: (0, 0),
            head: (0, 2),
        });
        list.slots[0].fetch = Fetch::Loading;
        list.searched(
            0,
            Ok(SearchResults::complete(vec![
                live_row(1),
                live_row(2),
                live_row(3),
            ])),
        );
        assert!(
            !list.loading(),
            "arrival clears inflight state even while deferred"
        );
        assert_eq!(list.count(), 2);
        assert_eq!(list.picked(), picked);
        list.dragging = false;
        assert!(list.poll().is_empty());
        assert_eq!(list.count(), 2);
        list.selection = None;
        assert!(list.poll().is_empty());
        assert_eq!(list.count(), 3);
        assert_eq!(list.picked(), picked);
        assert_eq!(list.selected, 1);
        assert!(list.pending.is_empty());
        list.searched(
            0,
            Ok(SearchResults::complete(vec![live_row(1), live_row(2)])),
        );
        assert_eq!(list.selected, 0);
        assert_eq!(list.picked(), picked);
    }

    #[test]
    fn live_refresh_preserves_manual_reload_scope() {
        let mut list = list_of(live_rows());
        list.slots[3].fetch = Fetch::Idle;
        list.slots[4].fetch = Fetch::Failed("offline".into());
        list.slots[5].fetch = Fetch::Idle;
        let asks = list.reload(false);
        assert_eq!(
            asks.iter().map(|(index, _, _)| *index).collect::<Vec<_>>(),
            [0, 1, 2, 4]
        );
        assert!(matches!(list.slots[3].fetch, Fetch::Idle));
        assert!(matches!(list.slots[5].fetch, Fetch::Idle));
        assert_eq!(list.count(), 2);
    }

    #[test]
    fn done_rows_are_grouped_by_when_they_ended_with_a_sparkline() {
        let now = pr::seconds("2026-11-14T12:00:00Z").unwrap();
        let done = |number, title: &str, how, at: &str| Entry {
            pr: PrRef {
                repo: "o/leaf".into(),
                number,
                host: pr::Host::GitHub,
            },
            title: title.into(),
            author: "me".into(),
            updated: at.into(),
            draft: false,
            ended: Some(Ended { how, at: at.into() }),
        };
        let mut list = list_of(vec![Slot {
            source: Source::Authored(Kind::Pull),
            status: Status::Done,
            results: Some(SearchResults::complete(vec![
                done(1, "ship it", Ending::Merged, "2026-11-14T09:00:00Z"),
                done(2, "fix quotes", Ending::Merged, "2026-11-13T09:00:00Z"),
                done(3, "old work", Ending::Merged, "2026-08-01T09:00:00Z"),
            ])),
            fetch: Fetch::Done,
            background: false,
        }]);
        list.status = Status::Done;
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24))
            .expect("test terminal");
        terminal
            .draw(|f| draw_list(f, &mut list, now, None, &Keymap::default()))
            .expect("draws");
        let buffer = terminal.backend().buffer();
        let screen: Vec<String> = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let text = screen.join("\n");
        assert!(text.contains("Open  ·  Merged"), "{text}");
        assert!(text.contains("2 merged in 12 weeks"), "{text}");
        let at = |needle: &str| screen.iter().position(|l| l.contains(needle));
        assert!(at("Today") < at("ship it"), "{text}");
        assert!(at("ship it") < at("Yesterday"), "{text}");
        assert!(at("Yesterday") < at("fix quotes"), "{text}");
        assert!(at("This year") < at("old work"), "{text}");
        assert!(text.contains("◆  ship it"), "{text}");
        assert!(text.contains("me · merged"), "{text}");
        assert!(text.contains("tab open"), "{text}");
        // The switch can be clicked.
        assert!(
            list.tab_hits
                .iter()
                .any(|(_, hit)| *hit == ListHit::Status(Status::Open))
        );
    }

    #[test]
    fn assigned_shows_only_what_is_assigned_to_you() {
        let entry = |number: u64, title: &str| Entry {
            pr: PrRef {
                repo: "o/r".into(),
                number,
                host: pr::Host::GitHub,
            },
            title: title.into(),
            author: "someone".into(),
            updated: format!("2026-11-12T04:0{number}:00Z"),
            draft: false,
            ended: None,
        };
        let slot = |source: Source, entries: Vec<Entry>| Slot {
            source,
            status: Status::Open,
            results: Some(SearchResults::complete(entries)),
            fetch: Fetch::Done,
            background: false,
        };
        let mut list = list_of(vec![
            slot(Source::Authored(Kind::Pull), vec![entry(1, "mine")]),
            slot(Source::Assigned(Kind::Pull), vec![entry(2, "handed to me")]),
            slot(Source::Assigned(Kind::Issue), Vec::new()),
        ]);
        let titles =
            |list: &List| -> Vec<String> { list.entries().into_iter().map(|e| e.title).collect() };
        assert_eq!(titles(&list), ["handed to me", "mine"]);
        list.show_scope(Scope::Assigned);
        assert_eq!(titles(&list), ["handed to me"]);
        assert_eq!(list.all(Kind::Issue).len(), 0);

        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24))
            .expect("test terminal");
        list.kind = Kind::Issue;
        terminal
            .draw(|f| draw_list(f, &mut list, 0, None, &Keymap::default()))
            .expect("draws");
        let buffer = terminal.backend().buffer();
        let text: String = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(
            text.contains("All  ·  Assigned     Open  ·  Closed"),
            "{text}"
        );
        assert!(
            text.contains("No open issues are assigned to you."),
            "{text}"
        );
        assert!(text.contains("@ all"), "{text}");
        assert!(
            list.tab_hits
                .iter()
                .any(|(_, hit)| *hit == ListHit::Scope(Scope::All))
        );
    }

    #[test]
    fn rows_fall_into_age_groups_and_weeks() {
        let now = pr::seconds("2026-11-14T12:00:00Z").unwrap();
        assert_eq!(age_group("2026-11-14T00:01:00Z", now), AgeGroup::Today);
        assert_eq!(age_group("2026-11-13T23:59:00Z", now), AgeGroup::Yesterday);
        assert_eq!(age_group("2026-11-09T12:00:00Z", now), AgeGroup::ThisWeek);
        assert_eq!(age_group("2026-10-20T12:00:00Z", now), AgeGroup::ThisMonth);
        assert_eq!(age_group("2026-01-20T12:00:00Z", now), AgeGroup::ThisYear);
        assert_eq!(age_group("2024-01-20T12:00:00Z", now), AgeGroup::Older);
        let ended = |at: &str| Entry {
            pr: PrRef {
                repo: "o/r".into(),
                number: 1,
                host: pr::Host::GitHub,
            },
            title: String::new(),
            author: String::new(),
            updated: at.into(),
            draft: false,
            ended: Some(Ended {
                how: Ending::Completed,
                at: at.into(),
            }),
        };
        let weeks = weekly(
            &[
                ended("2026-11-14T00:00:00Z"),
                ended("2026-11-10T00:00:00Z"),
                ended("2026-11-01T00:00:00Z"),
                ended("2025-01-01T00:00:00Z"),
            ],
            now,
            3,
        );
        assert_eq!(weeks, [0, 1, 2]);
    }

    #[test]
    fn a_drag_selects_across_lines_and_copies_what_was_drawn() {
        let mut page = Page::new(
            PrRef {
                repo: "o/r".into(),
                number: 1,
                host: pr::Host::GitHub,
            },
            Kind::Pull,
            Load::Loading,
        );
        page.cache = Some((
            (80, Tab::Summary, false, 0, 0, test_colors()),
            Body {
                lines: vec![
                    Line::from(vec![Span::raw("hello "), Span::raw("world")]),
                    Line::from("second line"),
                    Line::from("third"),
                ],
                figures: Vec::new(),
            },
        ));
        // Dragged from "world" back up and to the start of "second": either way round reads the same.
        page.selection = Some(Selection {
            anchor: (1, 5),
            head: (0, 6),
        });
        assert_eq!(page.selected_text(), "world\nsecond");
        let lit = highlight(&Line::from("hello world"), 6, 11);
        assert_eq!(plain(&lit), "hello world");
        assert!(
            lit.spans
                .iter()
                .any(|s| s.content == "world" && s.style.add_modifier.contains(Modifier::REVERSED))
        );
    }

    #[test]
    fn the_header_is_selectable_and_a_drag_runs_on_into_the_body() {
        let mut page = Page::new(
            PrRef {
                repo: "o/r".into(),
                number: 1,
                host: pr::Host::GitHub,
            },
            Kind::Pull,
            Load::Loading,
        );
        page.header = vec![
            Line::default(),
            Line::from("fix: Find curly quotes"),
            Line::from("● Open   o/r#1 · marcos"),
        ];
        page.header_area = Rect::new(4, 0, 60, 3);
        page.body_area = Rect::new(4, 4, 60, 10);
        page.cache = Some((
            (60, Tab::Summary, false, 0, 0, test_colors()),
            Body {
                lines: vec![
                    Line::from("Status  Ready to merge"),
                    Line::from("Branch  fix/find"),
                ],
                figures: Vec::new(),
            },
        ));
        // A cell on the title row is a header point; one in the body comes after the header's lines.
        assert_eq!(page.point(9, 1), (1, 5));
        assert_eq!(page.point(12, 5), (4, 8));
        assert_eq!(page.body_line((4, 8)), Some(1));
        assert_eq!(page.body_line((1, 5)), None);
        page.selection = Some(Selection {
            anchor: page.point(9, 1),
            head: page.point(9, 4),
        });
        assert_eq!(
            page.selected_text(),
            "Find curly quotes\n● Open   o/r#1 · marcos\nStatus"
        );
    }

    #[test]
    fn a_drag_on_the_list_selects_a_rows_title_and_number() {
        let shown = vec![
            Line::default(),
            spread(
                vec![Span::raw("▌ "), Span::raw("●  "), Span::raw("Fix gifs")],
                vec![Span::raw("leaf #16")],
                30,
            ),
        ];
        let area = Rect::new(10, 5, 30, 10);
        // The title, then the number at the row's right end.
        let title = Selection {
            anchor: point_in(area, 0, 15, 6),
            head: point_in(area, 0, 22, 6),
        };
        assert_eq!(title.text(&shown), "Fix gifs");
        let number = Selection {
            anchor: point_in(area, 0, 37, 6),
            head: point_in(area, 0, 39, 6),
        };
        assert_eq!(number.text(&shown), "#16");
    }

    #[test]
    fn the_footer_shows_rebound_keys() {
        let config: crate::config::Config = toml::from_str("[keys.pr]\nmerge = \"M\"").unwrap();
        let pull = Footers(&config.keys.pr).pull();
        assert_eq!(plain(&keys_line(&pull, 20)), "←→ tabs   M merge");
    }

    #[test]
    fn footer_keys_drop_from_the_end_to_fit() {
        let keys = Keymap::default();
        let pull = Footers(&keys).pull();
        assert_eq!(
            plain(&keys_line(&pull, 200)).matches("   ").count(),
            pull.len() - 1
        );
        assert_eq!(plain(&keys_line(&pull, 20)), "←→ tabs   m merge");
    }

    #[test]
    fn the_page_column_is_centered_and_capped() {
        assert_eq!(column(Rect::new(0, 0, 80, 24)), (3, 74));
        assert_eq!(column(Rect::new(0, 0, 200, 50)), (52, 96));
    }

    #[test]
    fn wrapping_keeps_words_whole_and_breaks_long_ones() {
        assert_eq!(wrap("a bb ccc", 4), ["a bb", "ccc"]);
        assert_eq!(wrap("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap("a\nb", 10), ["a", "b"]);
    }

    #[test]
    fn spread_puts_the_right_side_flush_right() {
        let line = spread(vec![Span::raw("left")], vec![Span::raw("right")], 12);
        assert_eq!(plain(&line), "left   right");
    }

    #[test]
    fn spread_keeps_two_columns_after_a_cut() {
        let row = |left: &[&str], width| {
            let left = left.iter().map(|s| Span::raw(s.to_string())).collect();
            plain(&spread(left, vec![Span::raw("9m 4s")], width))
        };
        assert_eq!(row(&["accessions"], 16), "accessions 9m 4s");
        assert_eq!(row(&["accessions"], 15), "accessi…  9m 4s");
        // The cut can fall where one part ends and the next begins.
        assert_eq!(row(&["access", "ions"], 14), "access…  9m 4s");
        assert_eq!(row(&["access", "ions"], 13), "acces…  9m 4s");
    }

    fn screen(width: u16, height: u16, draw: impl FnOnce(&mut Frame)) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(draw).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    fn forgejo_ref(number: u64) -> PrRef {
        crate::forgejo::parse_link(&format!("https://codeberg.org/o/r/pulls/{number}"))
            .unwrap()
            .0
    }

    #[test]
    fn a_github_list_keeps_its_tabs_legend_and_footer() {
        let mut list = list_of(live_rows());
        let drawn = screen(120, 20, |f| {
            draw_list(f, &mut list, 0, None, &Keymap::default())
        });
        assert!(drawn.contains("Pull requests"), "{drawn}");
        assert!(drawn.contains("Issues"), "{drawn}");
        assert!(drawn.contains("pulls · issues"), "{drawn}");
        assert!(drawn.contains("copy #"), "{drawn}");
        assert!(drawn.contains(Relation::Outgoing.label()), "{drawn}");
        list.show(Kind::Issue);
        let drawn = screen(120, 20, |f| {
            draw_list(f, &mut list, 0, None, &Keymap::default())
        });
        assert!(drawn.contains("Issues"), "{drawn}");
    }

    #[test]
    fn a_loading_github_list_says_pull_requests() {
        let mut list = list_of(vec![Slot {
            source: Source::Authored(Kind::Pull),
            status: Status::Open,
            results: None,
            fetch: Fetch::Loading,
            background: false,
        }]);
        let drawn = screen(120, 20, |f| {
            draw_list(f, &mut list, 0, None, &Keymap::default())
        });
        assert!(drawn.contains("Loading your open pull requests"), "{drawn}");
    }

    #[test]
    fn a_github_page_keeps_its_words() {
        let words = |mergeability| {
            let mut d = detail(State::Open);
            d.mergeability = mergeability;
            texts(&summary(&d, 80, &mut Gallery::plain(), test_colors()).lines).join("\n")
        };
        assert!(words(Mergeability::Ready).contains("Ready to merge"));
        assert!(words(Mergeability::Blocked).contains("Blocked by required reviews or checks"));
        assert!(words(Mergeability::Unknown).contains("Checking mergeability…"));

        let mut d = detail(State::Open);
        d.checks.clear();
        let (lines, _) = checks_tab(&d, 0, &HashSet::new(), 80, 0);
        assert_eq!(texts(&lines), ["No checks ran on this pull request."]);

        d.timeline.truncate(1);
        let empty = comments(&d, 80, 0, None, true, &mut Gallery::plain(), test_colors());
        assert_eq!(
            texts(&empty.lines),
            ["No comments on this pull request yet. c writes the first one."]
        );

        let keys = KeysConfig::default();
        let help = help_rows(Kind::Pull, Forge::GitHub, &keys.pr);
        assert!(
            help.iter()
                .any(|(_, t)| *t == "open on GitHub, or the picked check")
        );
        let help = help_rows(Kind::Issue, Forge::GitHub, &keys.pr);
        assert!(help.iter().any(|(_, t)| *t == "open on GitHub"));
    }

    #[test]
    fn a_forgejo_page_keeps_its_words() {
        let mut d = detail(State::Open);
        d.pr = forgejo_ref(7);
        d.checks.clear();
        let status = |d: &Detail| {
            texts(&summary(d, 80, &mut Gallery::plain(), test_colors()).lines).join("\n")
        };
        assert!(status(&d).contains("No merge conflicts reported"));
        d.mergeability = Mergeability::Unknown;
        assert!(status(&d).contains("Mergeability not reported"));
        let (lines, _) = checks_tab(&d, 0, &HashSet::new(), 100, 0);
        assert_eq!(
            texts(&lines),
            ["Leaf doesn't load Forgejo checks yet. Open this PR in your browser to see them."]
        );
        d.timeline.truncate(1);
        let empty = comments(&d, 80, 0, None, true, &mut Gallery::plain(), test_colors());
        assert_eq!(
            texts(&empty.lines),
            ["No comments on this pull request yet."]
        );
    }

    #[test]
    fn a_forgejo_list_keeps_its_tabs_and_footer() {
        let pr::Host::Forgejo(instance) = forgejo_ref(1).host else {
            unreachable!("a Codeberg link is on Forgejo")
        };
        let mut list = list_of(
            [Kind::Pull, Kind::Issue]
                .map(|kind| Slot {
                    source: Source::ForgejoRepo {
                        instance: instance.clone(),
                        repo: "o/r".into(),
                        kind,
                    },
                    status: Status::Open,
                    results: None,
                    fetch: Fetch::Loading,
                    background: false,
                })
                .into(),
        );
        list.searched(
            0,
            Ok(SearchResults {
                entries: vec![live_row(1)],
                truncated: false,
            }),
        );
        let drawn = screen(120, 20, |f| {
            draw_list(f, &mut list, 0, None, &Keymap::default())
        });
        assert!(drawn.contains("Pull requests"), "{drawn}");
        assert!(drawn.contains("pulls · issues"), "{drawn}");
        assert!(drawn.contains("copy #"), "{drawn}");
    }

    fn gitlab_ref(number: u64) -> PrRef {
        PrRef {
            repo: "group/app".into(),
            number,
            host: pr::Host::GitLab("gitlab.example.com".into()),
        }
    }

    fn gitlab_detail(state: State) -> Detail {
        let mut detail = detail(state);
        detail.pr = gitlab_ref(7);
        detail.checks.clear();
        detail.can_write = false;
        detail
    }

    use crate::gitlab::pipeline::{Head, Jobs, Pipeline, PipelineJobs};

    fn job_row(name: &str, stage: &str, status: CheckStatus) -> Check {
        Check {
            name: name.into(),
            workflow: stage.into(),
            status,
            url: Some("https://gitlab.example.com/group/app/-/jobs/1".into()),
            started: String::new(),
            completed: String::new(),
            run_id: Some(901),
            job_id: Some(1),
            project: Some("group/app".into()),
            note: String::new(),
            may_fail: false,
        }
    }

    /// A merge request whose pipeline's jobs haven't been read.
    fn piped(id: u64, status: &str) -> Detail {
        let mut d = gitlab_detail(State::Open);
        d.pipeline = Head::Found(Pipeline {
            project: "group/app".into(),
            id,
            status: status.into(),
            updated: "2026-12-02T08:00:00Z".into(),
            event: "MERGED_RESULT".into(),
            why: String::new(),
            jobs: Jobs::Loading,
            read_at: None,
        });
        d
    }

    fn jobs_read(status: &str, checks: Vec<Check>) -> PipelineJobs {
        PipelineJobs {
            status: status.into(),
            updated: "2026-12-02T08:00:00Z".into(),
            why: String::new(),
            checks,
            partial: false,
            lost: None,
        }
    }

    fn jobs_of(d: &Detail) -> &Jobs {
        match &d.pipeline {
            Head::Found(p) => &p.jobs,
            other => panic!("no pipeline: {other:?}"),
        }
    }

    #[test]
    fn a_refreshed_page_keeps_its_jobs_until_the_pipeline_is_another() {
        let mut old = piped(901, "RUNNING");
        let unit = job_row("unit", "test", CheckStatus::Running);
        assert_eq!(
            old.take_jobs(901, Ok(jobs_read("RUNNING", vec![unit]))),
            None
        );

        let mut same = piped(901, "SUCCESS");
        same.keep_jobs(&old);
        assert_eq!(same.checks.len(), 1);
        assert_eq!(jobs_of(&same), &Jobs::Read);
        let Head::Found(p) = &same.pipeline else {
            unreachable!()
        };
        assert!(p.stale(), "a new status asks for the jobs again");

        let mut pushed = piped(902, "RUNNING");
        pushed.keep_jobs(&old);
        assert!(pushed.checks.is_empty());
        assert_eq!(jobs_of(&pushed), &Jobs::Loading);
    }

    #[test]
    fn jobs_of_a_pipeline_that_was_replaced_are_dropped() {
        let mut d = piped(902, "RUNNING");
        let late = jobs_read("FAILED", vec![job_row("unit", "test", CheckStatus::Failed)]);
        assert_eq!(d.take_jobs(901, Ok(late)), None);
        assert!(d.checks.is_empty());
        assert_eq!(jobs_of(&d), &Jobs::Loading);
    }

    #[test]
    fn a_failed_read_shows_only_when_there_are_no_jobs_to_keep() {
        let mut d = piped(901, "RUNNING");
        assert_eq!(d.take_jobs(901, Err("no luck".into())), None);
        assert_eq!(jobs_of(&d), &Jobs::Failed("no luck".into()));
        let unit = job_row("unit", "test", CheckStatus::Running);
        d.take_jobs(901, Ok(jobs_read("RUNNING", vec![unit])));
        assert_eq!(
            d.take_jobs(901, Err("no luck".into())),
            Some("no luck".into())
        );
        assert_eq!(d.checks.len(), 1);
    }

    #[test]
    fn jobs_are_read_at_once_then_only_while_something_can_change() {
        let (now, later) = (Some(Duration::ZERO), Some(POLL));
        let mut d = piped(901, "SUCCESS");
        assert!(jobs_due(&d, None));
        assert!(!jobs_due(&d, now), "a failed read waits before the next");
        assert!(jobs_due(&d, later));
        d.take_jobs(
            901,
            Ok(jobs_read(
                "SUCCESS",
                vec![job_row("a", "t", CheckStatus::Passed)],
            )),
        );
        assert!(!jobs_due(&d, later), "finished and unchanged");
        // `R` forgets the last read.
        assert!(jobs_due(&d, None));
        for status in [CheckStatus::Running, CheckStatus::Queued] {
            d.checks[0].status = status;
            assert!(!jobs_due(&d, now) && jobs_due(&d, later));
        }
        d.checks[0].status = CheckStatus::NeedsStart;
        assert!(!jobs_due(&d, later));
        assert!(!jobs_due(&gitlab_detail(State::Open), None));
    }

    #[test]
    fn a_read_that_just_ended_or_is_under_way_starts_no_other() {
        let mut app = app_with_page(piped(901, "RUNNING"));
        let key = (gitlab_ref(7), 901);
        app.jobs.inflight.insert(key.clone());
        app.want_jobs(false);
        assert!(app.jobs.ended.is_empty() && app.jobs.inflight.len() == 1);
        let unit = job_row("unit", "test", CheckStatus::Running);
        app.jobs_arrived(key.0, key.1, Ok(jobs_read("RUNNING", vec![unit])));
        app.want_jobs(false);
        assert!(app.jobs.inflight.is_empty(), "it waits before the next");
    }

    #[test]
    fn gitlab_help_says_how_to_pick_and_open_a_job() {
        let keys = KeysConfig::default().pr;
        let rows = [
            ("↑↓, o", "Checks: pick a job, open it"),
            ("enter", "Checks: a job's log, or a stage"),
            ("e", "long comments, or every stage"),
        ]
        .map(|(key, what)| (key.to_owned(), what));
        for row in &rows {
            assert!(help_rows(Kind::Pull, Forge::GitLab, &keys).contains(row));
            // Forgejo's checks aren't loaded, so there's nothing to pick.
            assert!(!help_rows(Kind::Pull, Forge::Forgejo, &keys).contains(row));
        }
        let mut app = app_with_page(gitlab_detail(State::Open));
        app.page.as_mut().unwrap().mode = Mode::Help;
        let drawn = screen(100, 40, |f| app.draw(f));
        for (_, what) in rows {
            assert!(drawn.contains(what), "{drawn}");
        }
    }

    #[test]
    fn arriving_jobs_fill_the_page() {
        let mut app = app_with_page(piped(901, "RUNNING"));
        let pr = gitlab_ref(7);
        app.jobs.inflight.insert((pr.clone(), 901));
        let unit = job_row("unit", "test", CheckStatus::Running);
        app.jobs_arrived(pr.clone(), 901, Ok(jobs_read("RUNNING", vec![unit])));
        let Load::Ready(shown) = &app.page.as_ref().unwrap().detail else {
            panic!("the page went")
        };
        assert_eq!(shown.checks.len(), 1);
        assert_eq!(app.details[&pr].0.checks.len(), 1);
        assert!(app.jobs.inflight.is_empty());
        assert!(app.jobs.ended.contains_key(&(pr, 901)));
    }

    fn gitlab_list(truncated: bool) -> List {
        let mut row = live_row(1);
        row.pr = gitlab_ref(1);
        let mut list = list_of(vec![Slot {
            source: Source::GitLab {
                host: "gitlab.example.com".into(),
                search: crate::gitlab::Search::Project("group/app".into()),
            },
            status: Status::Open,
            results: None,
            fetch: Fetch::Loading,
            background: false,
        }]);
        list.searched(
            0,
            Ok(SearchResults {
                entries: vec![row],
                truncated,
            }),
        );
        list
    }

    #[test]
    fn a_gitlab_list_shows_merge_requests_and_no_issues_tab() {
        let mut list = gitlab_list(false);
        let drawn = screen(100, 20, |f| {
            draw_list(f, &mut list, 0, None, &Keymap::default())
        });
        assert!(drawn.contains("Merge requests"), "{drawn}");
        assert!(drawn.contains("app !1"), "{drawn}");
        for wrong in ["Issues", "Pull requests", "issues", "pulls", "copy #"] {
            assert!(!drawn.contains(wrong), "{wrong}: {drawn}");
        }
        assert!(drawn.contains("copy !"), "{drawn}");
        assert_eq!(list.kinds(), [Kind::Pull]);
    }

    #[test]
    fn a_loading_gitlab_list_says_merge_requests() {
        let mut list = list_of(vec![Slot {
            source: Source::GitLab {
                host: "gitlab.example.com".into(),
                search: crate::gitlab::Search::Project("group/app".into()),
            },
            status: Status::Open,
            results: None,
            fetch: Fetch::Loading,
            background: false,
        }]);
        let drawn = screen(120, 20, |f| {
            draw_list(f, &mut list, 0, None, &Keymap::default())
        });
        assert!(
            drawn.contains("Loading your open merge requests"),
            "{drawn}"
        );
        assert!(!drawn.contains("pull request"), "{drawn}");
    }

    #[test]
    fn the_kind_key_does_nothing_on_a_gitlab_list_and_switches_a_github_one() {
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        let mut app = app_with_page(detail(State::Open));
        app.page = None;

        app.list = Some(list_of(live_rows()));
        let right = KeyEvent::from(KeyCode::Right);
        assert_eq!(app.keys.pr_list.actions(&right), [PrListAction::SwitchKind]);
        assert!(app.key(right, &mut terminal).unwrap());
        assert_eq!(app.list.as_ref().unwrap().kind, Kind::Issue);

        app.list = Some(gitlab_list(false));
        assert!(app.key(right, &mut terminal).unwrap());
        let mut list = app.list.take().unwrap();
        assert_eq!(list.kind, Kind::Pull);
        let drawn = screen(100, 20, |f| {
            draw_list(f, &mut list, 0, None, &Keymap::default())
        });
        assert!(drawn.contains("app !1"), "{drawn}");
    }

    #[test]
    fn a_partial_gitlab_list_keeps_its_color_legend() {
        let mut list = gitlab_list(true);
        let drawn = screen(120, 20, |f| {
            draw_list(f, &mut list, 0, None, &Keymap::default())
        });
        assert!(drawn.contains("Partial list"), "{drawn}");
        assert!(drawn.contains(Relation::Outgoing.label()), "{drawn}");
    }

    #[test]
    fn a_gitlab_page_never_names_another_forge() {
        let mut d = gitlab_detail(State::Open);
        d.timeline[0].resolved = true;
        for mergeability in [
            Mergeability::Ready,
            Mergeability::Blocked,
            Mergeability::Behind,
            Mergeability::Conflicts,
            Mergeability::Unknown,
        ] {
            d.mergeability = mergeability;
            let mut app = app_with_page(d.clone());
            for tab in Tab::ALL {
                app.page.as_mut().unwrap().show(tab);
                let drawn = screen(100, 40, |f| app.draw(f));
                for wrong in ["GitHub", "Forgejo", "pull request"] {
                    assert!(!drawn.contains(wrong), "{wrong} on {tab:?}: {drawn}");
                }
            }
        }
        let help = help_rows(Kind::Pull, Forge::GitLab, &KeysConfig::default().pr);
        assert!(help.iter().any(|(_, text)| *text == "open on GitLab"));
        let mut app = app_with_page(d);
        app.page.as_mut().unwrap().mode = Mode::Help;
        let drawn = screen(100, 40, |f| app.draw(f));
        assert!(drawn.contains("open on GitLab"), "{drawn}");
        for wrong in ["GitHub", "Forgejo", "pull request"] {
            assert!(!drawn.contains(wrong), "{wrong} in help: {drawn}");
        }
    }

    #[test]
    fn a_gitlab_page_says_what_gitlab_said_about_merging() {
        let words = |mergeability| {
            let mut d = gitlab_detail(State::Open);
            d.mergeability = mergeability;
            texts(&summary(&d, 100, &mut Gallery::plain(), test_colors()).lines).join("\n")
        };
        assert!(words(Mergeability::Ready).contains(crate::gitlab::CAN_MERGE));
        assert!(words(Mergeability::Blocked).contains(crate::gitlab::BLOCKED));
        let mut d = gitlab_detail(State::Open);
        d.timeline.truncate(1);
        let empty = comments(&d, 80, 0, None, true, &mut Gallery::plain(), test_colors());
        assert_eq!(
            texts(&empty.lines),
            ["No comments on this merge request yet."]
        );
    }

    fn tab_text(d: &Detail) -> Vec<String> {
        texts(&checks_tab(d, 0, &HashSet::new(), 90, 0).0)
    }

    fn with_jobs(status: &str, checks: Vec<Check>) -> Detail {
        let mut d = piped(901, status);
        d.take_jobs(901, Ok(jobs_read(status, checks)));
        d
    }

    #[test]
    fn the_checks_tab_names_the_pipeline_and_lists_its_stages_in_order() {
        use CheckStatus::*;
        let mut start = job_row("deploy", "release", NeedsStart);
        start.note = "waiting to be started".into();
        let d = with_jobs(
            "FAILED",
            vec![
                job_row("zip", "zeta", Passed),
                job_row("compile", "build", Passed),
                job_row("unit", "e2e › test", Failed),
                start,
            ],
        );
        let lines = tab_text(&d);
        assert_eq!(lines[0], "Pipeline 901 · merged results · failed");
        let at = |text: &str| lines.iter().position(|l| l.contains(text)).expect(text);
        assert!(at("E2E › TEST") < at("RELEASE"), "worst first: {lines:?}");
        assert!(at("RELEASE") < at("ZETA"), "{lines:?}");
        assert!(
            at("ZETA") < at("BUILD"),
            "ties keep the pipeline's order: {lines:?}"
        );
        assert!(lines[at("deploy")].ends_with("waiting to be started"));
    }

    /// `count` jobs with one status, named in order.
    fn many(prefix: &str, stage: &str, status: CheckStatus, count: usize) -> Vec<Check> {
        (0..count)
            .map(|n| Check {
                job_id: Some(1_000 + n as u64),
                ..job_row(&format!("{prefix}.{n:02}"), stage, status)
            })
            .collect()
    }

    fn opened_text(checks: Vec<Check>, opened: &[&str]) -> Vec<String> {
        let opened = opened.iter().map(|s| s.to_string()).collect();
        texts(&checks_tab(&with_jobs("FAILED", checks), 0, &opened, 90, 0).0)
    }

    #[test]
    fn a_long_pipeline_folds_the_jobs_that_need_no_one() {
        use CheckStatus::*;
        let mut checks = many("ok", "test", Passed, 28);
        checks.push(job_row("lint", "test", Failed));
        checks.push(job_row("slow", "test", Running));
        checks.push(job_row("ask", "test", NeedsStart));
        checks.push(job_row("drift", "test", AllowedFailure));
        checks.extend(many("later", "test", Queued, 2));
        checks.push(job_row("gone", "test", Canceled));
        checks.push(job_row("hand", "test", Manual));
        checks.push(job_row("not", "test", Skipped));
        let lines = opened_text(checks.clone(), &[]);
        let shown: Vec<_> = lines.iter().skip(4).map(|l| l.trim_end()).collect();
        assert!(
            shown[0].contains("lint") && shown[1].contains("slow"),
            "{shown:?}"
        );
        assert!(shown[2].contains("ask"), "{shown:?}");
        assert_eq!(
            shown[3],
            "  ▸  28 passed · 2 waiting · ! 1 allowed failure · 1 canceled · 1 manual · 1 skipped"
        );
        assert_eq!(shown.len(), 4);

        let lines = opened_text(checks, &["test"]);
        assert!(lines[7].starts_with("  ▾  28 passed"), "{lines:?}");
        assert!(lines[8].contains("drift"), "worst first: {lines:?}");
        assert_eq!(lines.len(), 8 + 34);
    }

    #[test]
    fn a_short_list_and_a_fold_of_one_show_every_job() {
        use CheckStatus::Passed;
        let folds = |lines: &[String]| lines.iter().filter(|l| l.contains('▸')).count();
        assert_eq!(folds(&opened_text(many("a", "test", Passed, 30), &[])), 0);
        let mut checks = many("a", "test", Passed, 30);
        checks.push(job_row("alone", "deploy", Passed));
        let lines = opened_text(checks, &[]);
        assert_eq!(folds(&lines), 1);
        assert!(lines.iter().any(|l| l.contains("✓  alone")), "{lines:?}");
    }

    #[test]
    fn a_github_list_never_folds() {
        let mut d = detail(State::Open);
        d.checks = many("a", "CI", CheckStatus::Passed, 200);
        for check in &mut d.checks {
            check.project = None;
        }
        let (lines, rows) = checks_tab(&d, 0, &HashSet::new(), 90, 0);
        assert_eq!(rows.len(), 200);
        assert!(!texts(&lines).iter().any(|l| l.contains('▸')));
    }

    /// A page on Checks with `unit` failed and `passed` more jobs in its stage.
    fn folded_app(passed: usize) -> App {
        let mut checks = many("ok", "test", CheckStatus::Passed, passed);
        checks.push(job_row("unit", "test", CheckStatus::Failed));
        let mut app = app_with_page(with_jobs("RUNNING", checks));
        app.page.as_mut().unwrap().show(Tab::Checks);
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        app.page_key(KeyEvent::from(code), &mut terminal).unwrap();
    }

    fn rest() -> Option<Row> {
        Some(Row::Rest("test".into()))
    }

    #[test]
    fn enter_opens_and_closes_a_fold_and_e_does_them_all() {
        let mut app = folded_app(40);
        press(&mut app, KeyCode::Down);
        for rows in [42, 2] {
            press(&mut app, KeyCode::Enter);
            let page = app.page.as_ref().unwrap();
            assert_eq!((page.rows().len(), page.picked_row()), (rows, rest()));
        }
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Down);
        let page = app.page.as_ref().unwrap();
        assert_eq!(page.picked_check().unwrap().name, "ok.00");
        assert!(!page.expanded, "e leaves long comments alone here");
        // Closing them all with a hidden job picked picks its fold.
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.page.as_ref().unwrap().picked_row(), rest());
    }

    #[test]
    fn e_on_a_list_that_does_not_fold_does_what_it_did() {
        let mut github = detail(State::Open);
        github.checks = many("a", "CI", CheckStatus::Passed, 200);
        for check in &mut github.checks {
            check.project = None;
        }
        let mut github = app_with_page(github);
        github.page.as_mut().unwrap().show(Tab::Checks);
        for mut app in [folded_app(3), github] {
            press(&mut app, KeyCode::Char('e'));
            let page = app.page.as_ref().unwrap();
            assert!(page.expanded && page.opened.is_empty());
        }
    }

    #[test]
    fn o_on_a_fold_opens_nothing() {
        let mut app = folded_app(40);
        press(&mut app, KeyCode::Down);
        // `open_check` alone, so a failing test can't start a browser.
        app.keys = toml::from_str::<crate::config::Config>("[keys.pr]\nopen = \"ctrl+x\"")
            .unwrap()
            .keys;
        press(&mut app, KeyCode::Char('o'));
        let page = app.page.as_ref().unwrap();
        assert_eq!(page.toast.as_deref(), Some("Pick a job to open it"));
    }

    #[test]
    fn the_pick_follows_a_job_into_a_fold_and_out_of_one() {
        let jobs = |passed: usize, unit| {
            let mut checks = many("ok", "test", CheckStatus::Passed, passed);
            checks.push(job_row("unit", "test", unit));
            with_jobs("RUNNING", checks)
        };
        // Another stage's failures arrive above, so row numbers move.
        let above = |count, mut d: Detail| {
            d.checks
                .extend(many("cc", "build", CheckStatus::Failed, count));
            d
        };
        let mut app = folded_app(40);
        let page = app.page.as_mut().unwrap();
        page.refreshed(above(1, jobs(40, CheckStatus::Passed)));
        assert_eq!(page.picked_row(), rest(), "unit passed into the fold");

        // The fold goes when the list is short again; the pick stays in its stage.
        page.refreshed(above(3, jobs(2, CheckStatus::Passed)));
        assert_eq!(page.picked_check().unwrap().workflow, "test");
    }

    #[test]
    fn the_pick_stays_when_a_growing_list_starts_to_fold() {
        let mut app = folded_app(29);
        let page = app.page.as_mut().unwrap();
        page.check = 5;
        let mut checks = many("ok", "test", CheckStatus::Passed, 30);
        checks.push(job_row("unit", "test", CheckStatus::Failed));
        page.refreshed(with_jobs("RUNNING", checks));
        assert_eq!(page.picked_row(), rest());
        page.toggle_rest("test".into());
        page.refreshed(with_jobs(
            "RUNNING",
            many("ok", "test", CheckStatus::Passed, 35),
        ));
        assert_eq!(page.rows().len(), 36, "it's still open");
    }

    #[test]
    fn a_pick_in_view_stays_in_view_when_a_refresh_moves_it() {
        let jobs = |unit| {
            let mut checks = many("slow", "test", CheckStatus::Running, 40);
            checks.push(job_row("unit", "build", unit));
            with_jobs("RUNNING", checks)
        };
        for scroll in [0, usize::MAX] {
            let mut app = app_with_page(jobs(CheckStatus::Failed));
            app.page.as_mut().unwrap().show(Tab::Checks);
            assert!(screen(90, 30, |f| app.draw(f)).contains("▌ ✗  unit"));
            app.page.as_mut().unwrap().scroll = scroll;
            screen(90, 30, |f| app.draw(f));
            // Its stage has no failure now, so it goes below the running one.
            let page = app.page.as_mut().unwrap();
            page.refreshed(jobs(CheckStatus::Passed));
            let before = page.scroll;
            let drawn = screen(90, 30, |f| app.draw(f));
            if scroll == 0 {
                assert!(drawn.contains("▌ ✓  unit"), "{drawn}");
            } else {
                let page = app.page.as_ref().unwrap();
                assert_eq!(page.scroll, before, "scrolled away from the pick");
            }
            // A refresh can come between a jump to the end and the next draw.
            let page = app.page.as_mut().unwrap();
            page.scroll = usize::MAX;
            page.refreshed(jobs(CheckStatus::Failed));
        }
    }

    #[test]
    fn a_pick_in_view_stays_there_when_the_second_refresh_moves_it() {
        let jobs = |unit| {
            let mut checks = many("slow", "test", CheckStatus::Running, 40);
            checks.push(job_row("unit", "build", unit));
            with_jobs("RUNNING", checks)
        };
        let mut app = app_with_page(jobs(CheckStatus::Failed));
        app.page.as_mut().unwrap().show(Tab::Checks);
        screen(90, 30, |f| app.draw(f));
        let page = app.page.as_mut().unwrap();
        page.refreshed(jobs(CheckStatus::Failed));
        page.refreshed(jobs(CheckStatus::Passed));
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(drawn.contains("▌ ✓  unit"), "{drawn}");
    }

    #[test]
    fn two_refreshes_before_a_draw_leave_you_where_you_scrolled() {
        // `unit` is after the jobs of the first stage.
        let jobs = |before| {
            let mut checks = many("bad", "build", CheckStatus::Failed, before);
            checks.push(job_row("unit", "test", CheckStatus::Failed));
            checks.extend(many("worse", "test", CheckStatus::Failed, 28 - before));
            with_jobs("FAILED", checks)
        };
        let mut app = app_with_page(jobs(2));
        let page = app.page.as_mut().unwrap();
        page.show(Tab::Checks);
        page.check = 2;
        screen(90, 20, |f| app.draw(f));
        app.page.as_mut().unwrap().scroll = usize::MAX;
        screen(90, 20, |f| app.draw(f));
        let page = app.page.as_mut().unwrap();
        let scroll = page.scroll;
        // The first gives the pick the number of a row that was in view.
        page.refreshed(jobs(26));
        page.refreshed(jobs(3));
        screen(90, 20, |f| app.draw(f));
        assert_eq!(app.page.as_ref().unwrap().scroll, scroll);
    }

    #[test]
    fn jobs_read_before_a_retry_do_not_bring_back_the_old_status() {
        let mut d = piped(901, "RUNNING");
        let Head::Found(pipeline) = &mut d.pipeline else {
            unreachable!()
        };
        pipeline.updated = "2026-12-24T10:05:00Z".into();
        let mut read = jobs_read("SUCCESS", vec![job_row("a", "t", CheckStatus::Passed)]);
        read.updated = "2026-12-24T10:00:00Z".into();
        d.take_jobs(901, Ok(read));
        let Head::Found(pipeline) = &d.pipeline else {
            unreachable!()
        };
        assert_eq!(pipeline.status, "RUNNING");
        assert!(pipeline.stale(), "its jobs are read again");
        assert_ne!(d.checks_line().unwrap().0, CheckStatus::Passed);
    }

    #[test]
    fn a_click_on_a_fold_opens_it() {
        let mut app = folded_app(40);
        let mut screen =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 30)).unwrap();
        screen.draw(|f| app.draw(f)).unwrap();
        let page = app.page.as_ref().unwrap();
        let area = page.body_area;
        let line = page.check_rows[1].0 - page.scroll;
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 2,
            row: area.y + u16::try_from(line).unwrap(),
            modifiers: KeyModifiers::NONE,
        };
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        app.mouse(click, &mut terminal).unwrap();
        let page = app.page.as_ref().unwrap();
        assert_eq!((page.rows().len(), page.picked_row()), (42, rest()));
    }

    #[test]
    fn the_summary_lists_gitlab_jobs_in_the_order_checks_does() {
        let checks = ["c", "a", "b"].map(|name| job_row(name, "test", CheckStatus::Failed));
        let d = with_jobs("FAILED", checks.into());
        let lines = texts(&summary(&d, 90, &mut Gallery::plain(), test_colors()).lines);
        let names: Vec<_> = lines
            .iter()
            .filter_map(|l| l.split_once("✗ test / ").map(|(_, name)| name))
            .collect();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[test]
    fn a_toggled_fold_is_drawn_with_its_keys_and_the_pick_in_view() {
        let mut app = folded_app(60);
        press(&mut app, KeyCode::Down);
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(drawn.contains("▌ ▸  60 passed"), "{drawn}");
        assert!(drawn.contains("enter open   e all"), "{drawn}");
        press(&mut app, KeyCode::Enter);
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(drawn.contains("▌ ▾  60 passed"), "{drawn}");
        assert!(
            drawn.contains("ok.00") && drawn.contains("enter close"),
            "{drawn}"
        );

        // From the bottom of a long list, closing them all comes back up, and
        // opening them again shows the picked row.
        let page = app.page.as_mut().unwrap();
        page.check = 61;
        page.follow = true;
        assert!(screen(90, 30, |f| app.draw(f)).contains("▌ ✓  ok.59"));
        press(&mut app, KeyCode::Char('e'));
        assert!(screen(90, 30, |f| app.draw(f)).contains("▌ ▸  60 passed"));
        let mut checks = many("bad", "build", CheckStatus::Failed, 40);
        checks.extend(many("ok", "build", CheckStatus::Passed, 40));
        checks.extend(many("ok", "test", CheckStatus::Passed, 40));
        let mut app = app_with_page(with_jobs("FAILED", checks));
        let page = app.page.as_mut().unwrap();
        page.show(Tab::Checks);
        page.check = 41;
        assert!(screen(90, 30, |f| app.draw(f)).contains("▌ ▸  40 passed"));
        press(&mut app, KeyCode::Char('e'));
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(drawn.contains("▌ ▾  40 passed"), "{drawn}");
    }

    #[test]
    fn toggling_a_fold_drops_the_selection() {
        for key in [KeyCode::Enter, KeyCode::Char('e')] {
            let mut app = folded_app(40);
            press(&mut app, KeyCode::Down);
            app.page.as_mut().unwrap().selection = Some(Selection {
                anchor: (4, 0),
                head: (5, 3),
            });
            press(&mut app, key);
            assert!(app.page.as_ref().unwrap().selection.is_none(), "{key:?}");
        }
    }

    #[test]
    fn a_checks_tab_without_jobs_says_why() {
        let mut d = piped(901, "RUNNING");
        assert!(tab_text(&d).contains(&"Loading the pipeline's jobs".to_owned()));
        d.take_jobs(901, Err("GitLab is down.".into()));
        assert!(
            tab_text(&d)
                .join(" ")
                .contains("GitLab is down. R tries again.")
        );

        let mut read = jobs_read("FAILED", Vec::new());
        read.why = "jobs config is empty".into();
        let mut d = piped(901, "FAILED");
        d.take_jobs(901, Ok(read));
        assert!(
            tab_text(&d)
                .join(" ")
                .contains("This pipeline has no jobs. GitLab says: jobs config is empty")
        );
        assert_eq!(
            d.checks_line(),
            Some((CheckStatus::Failed, "Pipeline failed".into()))
        );

        let mut d = gitlab_detail(State::Open);
        d.pipeline = Head::Missing("GitLab shows no pipeline.".into());
        assert_eq!(tab_text(&d), ["GitLab shows no pipeline."]);
        assert_eq!(d.checks_line(), None);
    }

    #[test]
    fn a_partial_list_never_says_everything_passed() {
        let partial = |status: &str| {
            let mut read = jobs_read(status, vec![job_row("a", "t", CheckStatus::Passed)]);
            read.partial = true;
            let mut d = piped(901, status);
            d.take_jobs(901, Ok(read));
            d
        };
        let passed = partial("SUCCESS");
        assert_eq!(
            passed.checks_line(),
            Some((CheckStatus::Queued, "Not every job was read".into()))
        );
        assert!(tab_text(&passed)[1].starts_with("Showing part of"));
        assert_eq!(
            partial("FAILED").checks_line(),
            Some((CheckStatus::Failed, "Pipeline failed".into()))
        );
    }

    #[test]
    fn the_summary_lists_ten_jobs_that_need_you_and_counts_the_rest() {
        let mut jobs: Vec<Check> = (0..12)
            .map(|n| job_row(&format!("job{n}"), "test", CheckStatus::Failed))
            .collect();
        jobs.push(job_row("drift", "plan", CheckStatus::AllowedFailure));
        let d = with_jobs("FAILED", jobs);
        let shown = texts(&summary(&d, 90, &mut Gallery::plain(), test_colors()).lines).join("\n");
        assert_eq!(shown.matches("✗").count(), 10, "{shown}");
        assert!(shown.contains("and 2 more"), "{shown}");
        assert!(!shown.contains("drift"), "{shown}");
        let github = {
            let mut d = detail(State::Open);
            d.checks = vec![d.checks[1].clone(); 12];
            texts(&summary(&d, 90, &mut Gallery::plain(), test_colors()).lines).join("\n")
        };
        assert_eq!(
            github.matches("✗").count(),
            12,
            "GitHub's list has no limit"
        );
    }

    #[test]
    fn a_pipeline_that_starts_again_no_longer_says_it_passed() {
        let old = with_jobs("SUCCESS", vec![job_row("a", "t", CheckStatus::Passed)]);
        assert_eq!(
            old.checks_line(),
            Some((CheckStatus::Passed, "All checks passed".into()))
        );
        for (status, state, words) in [
            ("RUNNING", CheckStatus::Running, "Pipeline running"),
            ("CREATED", CheckStatus::Queued, "Pipeline waiting"),
            ("CANCELED", CheckStatus::Canceled, "Pipeline canceled"),
            (
                "MANUAL",
                CheckStatus::NeedsStart,
                "Pipeline waiting to be started",
            ),
        ] {
            let mut again = piped(901, status);
            again.keep_jobs(&old);
            assert_eq!(again.checks_line(), Some((state, words.into())));
            again.take_jobs(901, Err("no luck".into()));
            assert_eq!(again.checks_line(), Some((state, words.into())));
        }
    }

    #[test]
    fn a_refresh_that_loses_a_page_keeps_the_fuller_list_and_the_pick() {
        let job = |name: &str| job_row(name, "t", CheckStatus::Failed);
        let d = with_jobs("RUNNING", vec![job("a"), job("b"), job("c")]);
        let mut app = app_with_page(d);
        app.page.as_mut().unwrap().check = 2;
        let mut cut = jobs_read("RUNNING", vec![job("a")]);
        cut.partial = true;
        cut.lost = Some("GitLab is down.".into());
        app.jobs_arrived(gitlab_ref(7), 901, Ok(cut));
        let page = app.page.as_ref().unwrap();
        assert_eq!(page.toast.as_deref(), Some("GitLab is down."));
        assert_eq!(page.picked_check().map(|c| c.name.as_str()), Some("c"));
        // A list cut because there are too many jobs is as full as it gets.
        let mut limited = jobs_read("RUNNING", vec![job("a")]);
        limited.partial = true;
        app.jobs_arrived(gitlab_ref(7), 901, Ok(limited));
        assert_eq!(app.details[&gitlab_ref(7)].0.checks.len(), 1);
    }

    #[test]
    fn a_first_read_that_loses_a_page_is_shown_and_tried_again() {
        let mut d = piped(901, "SUCCESS");
        let mut cut = jobs_read("SUCCESS", vec![job_row("a", "t", CheckStatus::Passed)]);
        cut.partial = true;
        cut.lost = Some("GitLab is down.".into());
        assert_eq!(d.take_jobs(901, Ok(cut)), None);
        assert_eq!((d.checks.len(), jobs_of(&d)), (1, &Jobs::Partial));
        assert!(jobs_due(&d, Some(POLL)));
    }

    #[test]
    fn o_on_a_job_without_a_page_does_not_open_the_merge_request() {
        let mut row = job_row("deploy", "release", CheckStatus::Queued);
        row.url = None;
        row.job_id = None;
        let mut app = app_with_page(with_jobs("RUNNING", vec![row]));
        app.page.as_mut().unwrap().show(Tab::Checks);
        assert!(!screen(100, 40, |f| app.draw(f)).contains("o open"));
        app.open_log();
        let toast = |app: &App| app.page.as_ref().unwrap().toast.clone();
        assert_eq!(
            toast(&app).as_deref(),
            Some("release / deploy has no log on GitLab")
        );
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        // `open_check` alone, so a failing test can't start a browser.
        app.keys = toml::from_str::<crate::config::Config>("[keys.pr]\nopen = \"ctrl+x\"")
            .unwrap()
            .keys;
        let key = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE);
        assert_eq!(app.keys.pr.actions(&key), [PrAction::OpenCheck]);
        app.page_key(key, &mut terminal).unwrap();
        assert_eq!(
            toast(&app).as_deref(),
            Some("release / deploy has no page to open")
        );
    }

    #[test]
    fn enter_on_a_gitlab_job_opens_its_log_if_it_has_one() {
        let mut trigger = job_row("child", "test", CheckStatus::Failed);
        trigger.job_id = None;
        for (job, opens) in [
            (job_row("unit", "test", CheckStatus::Failed), true),
            (trigger, false),
        ] {
            let mut app = app_with_page(with_jobs("FAILED", vec![job]));
            // A read that looks under way keeps the test off the network.
            app.logs.inflight.insert((gitlab_ref(7).host, 1));
            app.open_log();
            let page = app.page.as_ref().unwrap();
            assert_eq!(page.log, opens.then_some(1));
            let words = "test / child has no log on GitLab. o opens it";
            assert_eq!(page.toast.as_deref(), (!opens).then_some(words));
        }
    }

    /// `count` lines of output in one step.
    fn long_log(count: usize, done: bool) -> pr::JobLog {
        let text: String = (0..count).map(|n| format!("line {n}\n")).collect();
        let status = if done {
            CheckStatus::Passed
        } else {
            CheckStatus::Running
        };
        pr::JobLog {
            steps: crate::gitlab::joblog::steps(&text, false, status),
            done,
            missing: None,
            cut: false,
            ended: None,
        }
    }

    /// `folded_app(40)` with `unit` running, and its log open.
    fn reading_app() -> App {
        let mut checks = many("ok", "test", CheckStatus::Passed, 40);
        checks.push(job_row("unit", "test", CheckStatus::Running));
        let mut app = app_with_page(with_jobs("RUNNING", checks));
        let page = app.page.as_mut().unwrap();
        page.show(Tab::Checks);
        page.log = Some(1);
        app
    }

    fn logged(app: &mut App, log: pr::JobLog) {
        let key = app.page.as_ref().unwrap().log_key().unwrap();
        app.logged(key, Ok(log));
    }

    #[test]
    fn a_log_stays_open_when_its_job_passes_into_a_fold() {
        let mut app = reading_app();
        let mut checks = many("ok", "test", CheckStatus::Passed, 40);
        checks.push(job_row("unit", "test", CheckStatus::Passed));
        let page = app.page.as_mut().unwrap();
        page.refreshed(with_jobs("SUCCESS", checks));
        assert_eq!(page.log, Some(1));
        assert_eq!(page.picked_check().unwrap().name, "unit");
    }

    #[test]
    fn a_running_log_follows_its_end_only_from_there() {
        let mut app = reading_app();
        logged(&mut app, long_log(100, false));
        screen(90, 30, |f| app.draw(f));
        app.page.as_mut().unwrap().scroll = usize::MAX;
        assert!(screen(90, 30, |f| app.draw(f)).contains("line 99"));
        logged(&mut app, long_log(200, false));
        assert!(screen(90, 30, |f| app.draw(f)).contains("line 199"));
        app.page.as_mut().unwrap().scroll = 20;
        screen(90, 30, |f| app.draw(f));
        logged(&mut app, long_log(300, false));
        screen(90, 30, |f| app.draw(f));
        assert_eq!(app.page.as_ref().unwrap().scroll, 20);
    }

    #[test]
    fn a_log_that_grows_before_the_next_draw_leaves_you_where_you_scrolled() {
        let mut app = reading_app();
        logged(&mut app, long_log(100, false));
        screen(90, 30, |f| app.draw(f));
        app.page.as_mut().unwrap().scroll = usize::MAX;
        screen(90, 30, |f| app.draw(f));
        // Home, and the log arrives before that's drawn.
        app.page.as_mut().unwrap().scroll = 0;
        logged(&mut app, long_log(200, false));
        screen(90, 30, |f| app.draw(f));
        assert_eq!(app.page.as_ref().unwrap().scroll, 0);
        // End, the same way.
        app.page.as_mut().unwrap().scroll = usize::MAX;
        logged(&mut app, long_log(300, false));
        assert!(screen(90, 30, |f| app.draw(f)).contains("line 299"));
    }

    #[test]
    fn a_log_that_grows_as_you_change_tabs_leaves_the_new_tab_at_its_top() {
        // The log fits, so its top is its end.
        let mut app = reading_app();
        logged(&mut app, long_log(3, false));
        screen(90, 30, |f| app.draw(f));
        app.page.as_mut().unwrap().show(Tab::Summary);
        logged(&mut app, long_log(200, false));
        assert_eq!(app.page.as_ref().unwrap().scroll, 0);
        // So does the summary, once it's drawn and on the way back.
        screen(90, 60, |f| app.draw(f));
        logged(&mut app, long_log(250, false));
        assert_eq!(app.page.as_ref().unwrap().scroll, 0);
        app.page.as_mut().unwrap().show(Tab::Checks);
        logged(&mut app, long_log(300, false));
        assert_eq!(app.page.as_ref().unwrap().scroll, 0);
    }

    #[test]
    fn a_log_that_grows_behind_another_tab_opens_at_its_top() {
        let mut app = reading_app();
        logged(&mut app, long_log(100, false));
        screen(90, 30, |f| app.draw(f));
        let page = app.page.as_mut().unwrap();
        page.show(Tab::Summary);
        page.scroll = 20;
        logged(&mut app, long_log(200, false));
        app.page.as_mut().unwrap().show(Tab::Checks);
        screen(90, 30, |f| app.draw(f));
        assert_eq!(app.page.as_ref().unwrap().scroll, 0);
    }

    #[test]
    fn a_log_that_drops_its_oldest_lines_keeps_the_text_you_select() {
        let mut app = reading_app();
        logged(&mut app, long_log(5_100, false));
        screen(90, 30, |f| app.draw(f));
        let page = app.page.as_mut().unwrap();
        page.scroll = usize::MAX;
        screen(90, 30, |f| app.draw(f));
        let page = app.page.as_mut().unwrap();
        let line = page.header.len() + page.scroll;
        page.selection = Some(Selection {
            anchor: (line, 0),
            head: (line, 60),
        });
        let before = page.selected_text();
        assert!(before.contains("line 50"), "{before}");
        // This read was under way when the selection started.
        logged(&mut app, long_log(5_200, false));
        screen(90, 30, |f| app.draw(f));
        assert_eq!(app.page.as_ref().unwrap().selected_text(), before);
        // Let go, the next read shows what it missed.
        app.page.as_mut().unwrap().selection = None;
        logged(&mut app, long_log(5_200, false));
        assert!(screen(90, 30, |f| app.draw(f)).contains("line 5199"));
    }

    #[test]
    fn a_log_read_while_the_job_ran_is_read_once_more() {
        for (done, reads) in [(false, true), (true, false)] {
            let mut app = reading_app();
            logged(&mut app, long_log(3, done));
            // The job has passed since. Reads that look under way keep the
            // test off the network.
            let mut checks = many("ok", "test", CheckStatus::Passed, 40);
            checks.push(job_row("unit", "test", CheckStatus::Passed));
            let page = app.page.as_mut().unwrap();
            page.refreshed(with_jobs("SUCCESS", checks));
            let before = Instant::now().checked_sub(JOB_POLL).unwrap();
            page.log_polled = before;
            app.logs.inflight.insert(page.log_key().unwrap());
            app.jobs.inflight.insert((gitlab_ref(7), 901));
            app.poll();
            let asked = app.page.as_ref().unwrap().log_polled != before;
            assert_eq!(asked, reads, "done: {done}");
        }
    }

    #[test]
    fn a_job_that_did_not_start_says_so_and_asks_for_nothing() {
        for (status, words) in [
            (CheckStatus::Queued, "hasn't started, so it has no log yet"),
            (
                CheckStatus::NeedsStart,
                "waits to be started, so it has no log yet",
            ),
            (CheckStatus::Manual, "wasn't started, so it has no log"),
            (CheckStatus::Skipped, "was skipped, so it has no log"),
        ] {
            let mut app = app_with_page(with_jobs("RUNNING", vec![job_row("a", "t", status)]));
            app.page.as_mut().unwrap().show(Tab::Checks);
            app.open_log();
            let page = app.page.as_ref().unwrap();
            assert_eq!(page.toast, Some(format!("t / a {words}")));
            assert!(page.log.is_none() && app.logs.inflight.is_empty());
        }
    }

    #[test]
    fn a_followed_log_opens_the_step_that_runs_now() {
        let log = |sections: &[&str]| {
            let text: String = sections
                .iter()
                .map(|name| format!("section_start:1:{name}\r\x1b[0K{name}\nin {name}\nsection_end:2:{name}\r\x1b[0K\n"))
                .collect();
            let text = text.rsplit_once("section_end").unwrap().0.to_owned();
            pr::JobLog {
                steps: crate::gitlab::joblog::steps(&text, false, CheckStatus::Running),
                done: false,
                missing: None,
                cut: false,
                ended: None,
            }
        };
        let mut app = reading_app();
        logged(&mut app, log(&["prepare"]));
        assert!(screen(90, 30, |f| app.draw(f)).contains("in prepare"));
        logged(&mut app, log(&["prepare", "script"]));
        assert!(screen(90, 30, |f| app.draw(f)).contains("in script"));
        // A step that was closed by hand stays closed.
        app.page.as_mut().unwrap().toggle(Fold::Step(1));
        logged(&mut app, log(&["prepare", "script"]));
        assert!(!screen(90, 30, |f| app.draw(f)).contains("in script"));
    }

    #[test]
    fn a_gitlab_log_is_worded_for_gitlab() {
        use CheckStatus::*;
        let log = |text: &str, status: CheckStatus, cut| {
            Ok(pr::JobLog {
                steps: crate::gitlab::joblog::steps(text, false, status),
                done: !status.going(),
                missing: None,
                cut,
                ended: None,
            })
        };
        let empty_step = "section_start:1:prepare\r\x1b[0KPreparing\nsection_end:2:prepare\r\x1b[0K\nERROR: Job failed\n\
                          section_start:3:step_script\r\x1b[0KScript\n";
        let cases = [
            (None, Running, "Loading the job's log"),
            (
                Some(Err(Unread {
                    why: "It broke.".to_owned(),
                    last: false,
                    again: true,
                    wait: None,
                    ended: None,
                })),
                Failed,
                "Trying again every few seconds. o opens it on GitLab",
            ),
            (Some(log("", Passed, false)), Passed, "This job has no log."),
            (
                Some(log("", Running, false)),
                Running,
                "The log is empty so far.",
            ),
            (Some(log(empty_step, Failed, false)), Failed, "No output."),
            (
                Some(log("a\n", Passed, true)),
                Passed,
                "Showing the end of a long log. o opens all of it.",
            ),
            (
                Some(log("a\n", Running, false)),
                Running,
                "Still running: the log updates every few seconds.",
            ),
        ];
        for (read, status, words) in cases {
            let mut app =
                app_with_page(with_jobs("RUNNING", vec![job_row("unit", "test", status)]));
            let page = app.page.as_mut().unwrap();
            page.show(Tab::Checks);
            page.log = Some(1);
            if let Some(read) = read {
                let key = page.log_key().unwrap();
                app.logged(key, read);
            }
            let drawn = screen(100, 30, |f| app.draw(f));
            assert!(drawn.contains(words), "{words}: {drawn}");
            for wrong in ["GitHub", "re-run", "steps", "pull request"] {
                assert!(!drawn.contains(wrong), "{wrong}: {drawn}");
            }
            assert!(
                drawn.contains("on GitLab") && drawn.contains("open all groups"),
                "{drawn}"
            );
        }
        let help = help_rows(Kind::Pull, Forge::GitLab, &KeysConfig::default().pr);
        assert!(help.contains(&("enter".to_owned(), "Checks: a job's log, or a stage")));
    }

    /// A running job's log with a group of ten lines in every fifty.
    fn grouped_log(count: usize) -> pr::JobLog {
        let mut text = "section_start:1:step_script\r\x1b[0KScript\n".to_owned();
        for n in 0..count {
            if n % 50 == 0 {
                text.push_str(&format!("section_start:1:g{n}\r\x1b[0Kgroup {n}\n"));
            }
            text.push_str(&format!("line {n}\n"));
            if n % 50 == 9 {
                text.push_str(&format!("section_end:1:g{}\r\x1b[0K\n", n - 9));
            }
        }
        pr::JobLog {
            steps: crate::gitlab::joblog::steps(&text, false, CheckStatus::Running),
            done: false,
            missing: None,
            cut: false,
            ended: None,
        }
    }

    #[test]
    fn a_log_that_drops_its_oldest_lines_keeps_your_place() {
        let mut app = reading_app();
        logged(&mut app, grouped_log(5_200));
        screen(90, 30, |f| app.draw(f));
        let page = app.page.as_mut().unwrap();
        let at = page
            .fold_rows
            .iter()
            .rposition(|(_, fold)| matches!(fold, Fold::Group(..)))
            .unwrap();
        let fold = page.fold_rows[at - 10].1;
        page.pick = fold;
        page.toggle(fold);
        page.follow = true;
        let before = screen(90, 30, |f| app.draw(f));
        assert!(
            before.contains("▌") && before.contains("group 4650"),
            "{before}"
        );
        logged(&mut app, grouped_log(5_300));
        assert_eq!(screen(90, 30, |f| app.draw(f)), before);
    }

    #[test]
    fn the_group_a_running_job_writes_to_is_open() {
        let log = |groups: usize| {
            let mut text = "section_start:1:step_script\r\x1b[0KScript\n".to_owned();
            for n in 0..groups {
                text.push_str(&format!(
                    "section_start:1:g{n}\r\x1b[0Kgroup {n}\nin {n}.\n"
                ));
                if n + 1 < groups {
                    text.push_str(&format!("section_end:1:g{n}\r\x1b[0K\n"));
                }
            }
            pr::JobLog {
                steps: crate::gitlab::joblog::steps(&text, false, CheckStatus::Running),
                done: false,
                missing: None,
                cut: false,
                ended: None,
            }
        };
        let mut app = reading_app();
        logged(&mut app, log(2));
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(
            drawn.contains("in 1.") && !drawn.contains("in 0."),
            "{drawn}"
        );
        logged(&mut app, log(3));
        assert!(screen(90, 30, |f| app.draw(f)).contains("in 2."));
        // One closed by hand stays closed.
        app.page.as_mut().unwrap().toggle(Fold::Group(0, 2));
        logged(&mut app, log(3));
        assert!(!screen(90, 30, |f| app.draw(f)).contains("in 2."));
        // With every group open, the next one is too.
        app.page.as_mut().unwrap().expanded = true;
        app.page.as_mut().unwrap().open_groups.clear();
        screen(90, 30, |f| app.draw(f));
        logged(&mut app, log(4));
        assert!(screen(90, 30, |f| app.draw(f)).contains("in 3."));
    }

    #[test]
    fn a_step_that_starts_while_text_is_selected_opens_after() {
        let log = |names: &[&str]| {
            let text: String = names
                .iter()
                .map(|n| format!("section_start:1:{n}\r\x1b[0K{n}\nin {n}\n"))
                .collect::<Vec<_>>()
                .join("section_end:2:prepare\r\x1b[0K\n");
            pr::JobLog {
                steps: crate::gitlab::joblog::steps(&text, false, CheckStatus::Running),
                done: false,
                missing: None,
                cut: false,
                ended: None,
            }
        };
        let mut app = reading_app();
        logged(&mut app, log(&["prepare"]));
        screen(90, 30, |f| app.draw(f));
        app.page.as_mut().unwrap().selection = Some(Selection {
            anchor: (0, 0),
            head: (0, 1),
        });
        logged(&mut app, log(&["prepare", "script"]));
        assert!(!screen(90, 30, |f| app.draw(f)).contains("in script"));
        app.page.as_mut().unwrap().selection = None;
        logged(&mut app, log(&["prepare", "script"]));
        assert!(screen(90, 30, |f| app.draw(f)).contains("in script"));
    }

    #[test]
    fn a_log_whose_first_read_failed_is_read_again() {
        for (forge, again) in [
            (Forge::GitLab, true),
            (Forge::GitLab, false),
            (Forge::GitHub, true),
            (Forge::GitHub, false),
        ] {
            let mut app = match forge {
                Forge::GitLab => reading_app(),
                _ => {
                    let mut d = detail(State::Open);
                    d.checks = vec![build_in(1, 1, CheckStatus::Running)];
                    let mut app = app_with_page(d);
                    let page = app.page.as_mut().unwrap();
                    page.show(Tab::Checks);
                    page.log = Some(1);
                    app
                }
            };
            let page = app.page.as_ref().unwrap();
            let (key, pr) = (page.log_key().unwrap(), page.pr.clone());
            let failed = Unread {
                why: "The network is down.".into(),
                last: false,
                again,
                wait: None,
                ended: None,
            };
            app.logged(key.clone(), Err(failed));
            let before = Instant::now().checked_sub(JOB_POLL).unwrap();
            app.page.as_mut().unwrap().log_polled = before;
            // Reads that look under way keep the test off the network.
            app.logs.inflight.insert(key.clone());
            app.jobs.inflight.insert((pr, 901));
            app.poll();
            let asked = app.page.as_ref().unwrap().log_polled != before;
            assert_eq!(asked, again, "{forge:?}");
            // What went wrong stays on screen meanwhile, but not after `R`.
            let words = match again {
                true => "Trying again every few seconds. o opens it on Git",
                false => "R tries again, o opens it on Git",
            };
            let drawn = screen(100, 30, |f| app.draw(f));
            assert!(
                drawn.contains("The network is down.") && drawn.contains(words),
                "{drawn}"
            );
            app.ask_for_log(1);
            assert!(!screen(100, 30, |f| app.draw(f)).contains("The network is down."));
        }
    }

    #[test]
    fn a_gitlab_asked_too_often_is_left_alone_as_long_as_it_asks() {
        // With the job's log on screen, and without.
        for shown in [true, false] {
            let mut app = reading_app();
            if shown {
                logged(&mut app, long_log(3, false));
            }
            let (key, pr) = {
                let page = app.page.as_ref().unwrap();
                (page.log_key().unwrap(), page.pr.clone())
            };
            // Reads that look under way keep the test off the network.
            let due = |app: &mut App| {
                let before = Instant::now().checked_sub(POLL).unwrap();
                let page = app.page.as_mut().unwrap();
                (page.log_polled, page.polled) = (before, before);
                app.details.get_mut(&pr).unwrap().1 = before;
                app.logs.inflight.insert(key.clone());
                app.inflight.insert(pr.clone());
                app.jobs.inflight.clear();
                // The jobs are due to be read again, not for the first time.
                app.jobs.ended.insert((pr.clone(), 901), before);
                before
            };
            let throttled = |wait| Unread {
                why: "Too many requests.".into(),
                last: false,
                again: true,
                wait: Some(wait_ends(wait)),
                ended: None,
            };
            app.logged(key.clone(), Err(throttled(Duration::from_secs(60))));
            let before = due(&mut app);
            app.poll();
            let page = app.page.as_ref().unwrap();
            assert_eq!(page.log_polled, before, "shown: {shown}");
            assert_eq!(page.polled, before, "shown: {shown}");
            assert!(app.jobs.inflight.is_empty());
            let drawn = screen(100, 30, |f| app.draw(f));
            assert_eq!(drawn.contains("line 2"), shown, "{drawn}");
            let words = "Trying again after that. o opens it on GitLab";
            assert_eq!(drawn.contains(words), !shown, "{drawn}");
            // `R` doesn't wait.
            app.ask_for_log(1);
            assert!(app.page.as_ref().unwrap().log_polled != before);
            // Neither does leaf, once the time is up or GitLab answers.
            for answered in [false, true] {
                let wait = Duration::from_secs(if answered { 60 } else { 0 });
                app.logs.held.clear();
                app.logged(key.clone(), Err(throttled(wait)));
                if answered {
                    app.logged(key.clone(), Ok(long_log(3, false)));
                }
                let before = due(&mut app);
                app.jobs.inflight.insert((pr.clone(), 901));
                app.poll();
                let page = app.page.as_ref().unwrap();
                assert!(page.log_polled != before && page.polled != before);
            }
        }
    }

    #[test]
    fn a_job_run_again_is_read_though_gitlab_asked_to_wait() {
        let mut app = reading_app();
        let mut again = job_row("unit", "test", CheckStatus::Running);
        again.job_id = Some(2);
        let page = app.page.as_mut().unwrap();
        page.pending = Some(with_jobs("RUNNING", vec![again]));
        let before = Instant::now().checked_sub(JOB_POLL).unwrap();
        page.log_polled = before;
        let host = page.pr.host.clone();
        let until = Instant::now() + Duration::from_secs(60);
        app.logs.held.insert(host.clone(), until);
        app.logs.inflight.insert((host, 2));
        app.poll();
        let page = app.page.as_ref().unwrap();
        assert_eq!(page.log, Some(2));
        assert!(page.log_polled != before);
    }

    #[test]
    fn jobs_not_read_yet_are_read_though_gitlab_asked_to_wait() {
        // Nothing listens there, so the read fails at once.
        let host = pr::Host::GitLab("127.0.0.1:1".into());
        let mut detail = piped(901, "RUNNING");
        detail.pr.host = host.clone();
        let key = (detail.pr.clone(), 901);
        let mut app = app_with_page(detail);
        let until = Instant::now() + Duration::from_secs(60);
        app.logs.held.insert(host, until);
        let before = Instant::now().checked_sub(POLL).unwrap();
        app.jobs.ended.insert(key.clone(), before);
        app.poll();
        assert!(app.jobs.inflight.is_empty(), "leaf's own refresh waits");
        // A page just opened has no last read, and `R` forgets it.
        app.jobs.ended.clear();
        app.poll();
        assert!(app.jobs.inflight.contains(&key));
    }

    #[test]
    fn a_wait_starts_when_gitlab_answers() {
        // The answer waited a minute for the review to be closed.
        let mut app = reading_app();
        let key = app.page.as_ref().unwrap().log_key().unwrap();
        let answered = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        let failed = Unread {
            why: "Too many requests.".into(),
            last: false,
            again: true,
            wait: Some(answered + Duration::from_secs(30)),
            ended: None,
        };
        app.logged(key.clone(), Err(failed));
        assert!(app.logs.held[&key.0] <= Instant::now());
    }

    #[test]
    fn the_longest_wait_gitlab_asked_for_counts() {
        let mut app = reading_app();
        let key = app.page.as_ref().unwrap().log_key().unwrap();
        let throttled = |wait| Unread {
            why: "Too many requests.".into(),
            last: false,
            again: true,
            wait: Some(wait_ends(wait)),
            ended: None,
        };
        let hour = Duration::from_secs(3600);
        for wait in [hour, Duration::from_secs(1)] {
            app.logged(key.clone(), Err(throttled(wait)));
        }
        let left = |app: &App| app.logs.held[&key.0] - Instant::now();
        assert!(left(&app) > hour / 2, "{:?}", left(&app));
        // One too long to count is still a wait.
        app.logged(key.clone(), Err(throttled(Duration::MAX)));
        assert!(left(&app) > hour, "{:?}", left(&app));
        app.logged(key.clone(), Err(throttled(hour * 48)));
        assert!(left(&app) > hour * 47, "{:?}", left(&app));
    }

    #[test]
    fn how_an_earlier_job_ended_shows_without_its_log() {
        let mut app = reading_app();
        let page = app.page.as_mut().unwrap();
        page.refreshed(pushed());
        let key = page.log_key().unwrap();
        let failed = |last, ended| Unread {
            why: "This log is gone.".into(),
            last,
            again: !last,
            wait: None,
            ended,
        };
        let ended = (CheckStatus::Passed, String::new());
        app.logged(key.clone(), Err(failed(true, Some(ended))));
        // A later read that doesn't get as far doesn't take that back.
        app.logged(key.clone(), Err(failed(false, None)));
        let words = "From an earlier pipeline · test · succeeded";
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(
            drawn.contains(words) && drawn.contains("This log is gone."),
            "{drawn}"
        );
        // Neither does `R`, while it reads or when it fails.
        app.logs.inflight.insert(key.clone());
        app.ask_for_log(1);
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(
            drawn.contains(words) && !drawn.contains("This log is gone."),
            "{drawn}"
        );
        app.logged(key, Err(failed(false, None)));
        let drawn = screen(90, 30, |f| app.draw(f));
        assert!(
            drawn.contains(words) && drawn.contains("This log is gone."),
            "{drawn}"
        );
    }

    #[test]
    fn a_job_that_ended_is_not_asked_forever_for_a_log_it_cannot_give() {
        for (last, asks) in [(true, false), (false, true)] {
            let mut app = reading_app();
            logged(&mut app, long_log(3, false));
            let mut checks = many("ok", "test", CheckStatus::Passed, 40);
            checks.push(job_row("unit", "test", CheckStatus::Passed));
            let page = app.page.as_mut().unwrap();
            page.refreshed(with_jobs("SUCCESS", checks));
            let key = page.log_key().unwrap();
            let why = "This log is gone.".to_owned();
            app.logged(
                key.clone(),
                Err(Unread {
                    why,
                    last,
                    again: !last,
                    wait: None,
                    ended: None,
                }),
            );
            let said = app.page.as_ref().unwrap().toast.clone();
            assert_eq!(said.as_deref(), Some("This log is gone."));
            let drawn = screen(90, 30, |f| app.draw(f));
            assert!(drawn.contains("line 2"), "{drawn}");
            assert!(!drawn.contains("Still running"), "{drawn}");
            let before = Instant::now().checked_sub(JOB_POLL).unwrap();
            app.page.as_mut().unwrap().log_polled = before;
            app.logs.inflight.insert(key);
            app.jobs.inflight.insert((gitlab_ref(7), 901));
            app.poll();
            let asked = app.page.as_ref().unwrap().log_polled != before;
            assert_eq!(asked, asks, "last: {last}");
        }
    }

    #[test]
    fn a_job_run_again_has_its_new_log_read() {
        let mut app = reading_app();
        let pr = app.page.as_ref().unwrap().pr.clone();
        let mut again = job_row("unit", "test", CheckStatus::Running);
        again.job_id = Some(2);
        let before = Instant::now().checked_sub(JOB_POLL).unwrap();
        app.page.as_mut().unwrap().log_polled = before;
        app.logs.inflight.insert((pr.host.clone(), 2));
        app.jobs_arrived(pr, 901, Ok(jobs_read("RUNNING", vec![again])));
        let page = app.page.as_ref().unwrap();
        assert_eq!(page.log, Some(2));
        assert!(page.log_polled != before);
    }

    #[test]
    fn a_gitlab_page_with_jobs_never_names_another_forge() {
        let mut app = app_with_page(with_jobs(
            "FAILED",
            vec![job_row("unit", "test", CheckStatus::Failed)],
        ));
        app.page.as_mut().unwrap().show(Tab::Checks);
        let drawn = screen(100, 40, |f| app.draw(f));
        assert!(drawn.contains("1 of 1 failing"), "{drawn}");
        for wrong in ["GitHub", "Forgejo", "pull request", "re-run"] {
            assert!(!drawn.contains(wrong), "{wrong}: {drawn}");
        }
    }

    #[test]
    fn a_gitlab_write_key_names_gitlab_in_the_refusal() {
        let mut app = app_with_page(gitlab_detail(State::Open));
        let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 90, 30)),
        };
        let mut terminal = ratatui::Terminal::with_options(backend, options).unwrap();
        assert!(
            app.page_key(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
                &mut terminal
            )
            .unwrap()
        );
        let page = app.page.as_ref().unwrap();
        assert_eq!(page.toast.as_deref(), Some(crate::gitlab::READ_ONLY));
    }

    #[test]
    fn a_resolved_thread_is_marked_and_an_open_one_is_not() {
        let mut d = gitlab_detail(State::Open);
        let comment = |id: &str, resolved| pr::Event {
            id: Some(id.into()),
            at: "2026-11-12T03:10:00Z".into(),
            actor: "bo".into(),
            kind: EventKind::Inline {
                path: format!("src/{id}.rs:3"),
                body: "Why?".into(),
            },
            resolved,
        };
        d.timeline = vec![comment("done", true), comment("todo", false)];
        let lines = comments(&d, 80, 0, None, true, &mut Gallery::plain(), test_colors()).lines;
        let text = texts(&lines);
        let line = |id: &str| text.iter().find(|l| l.contains(id)).unwrap();
        assert!(line("src/done.rs:3").contains("· resolved"));
        assert!(!line("src/todo.rs:3").contains("resolved"));
    }
}
