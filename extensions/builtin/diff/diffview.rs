//! The diff reviewer: a virtualized patch view, line selection, comments, and
//! sending them to an agent or a pull request.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use base64::Engine;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, enable_raw_mode,
};
use crossterm::{execute, queue};
use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

use crate::agent;
use crate::art;
use crate::comment::{Anchor, Comment, Side, State};
use crate::config::KeysConfig;
use crate::diff::{self, Diff, File, Kind as RowKind, Loaded, Request};
use crate::diffedit;
use crate::diffkeys::{CommentsAction, ConfirmAction, DiffAction, OverviewAction, VerdictAction};
use crate::diffreview::{self, FileNotes, Margin, Reopen, SaveNotes, Sends};
use crate::difftint::Palette;
use crate::github;
use crate::linediff;
use crate::look::Look;
use crate::news::News;
use crate::outline::{self, Ask, OpenOutline, OutlineAction, OutlineForm};
use crate::progress::{SavedComment, Store, StoreFailed};
use crate::remote;
use crate::render::DIM;
use crate::review::{Outcome, Verdict};
use crate::scheme;
use crate::syntax;
use crate::textbox::{self, TextBox};
use crate::usage;
use crate::windowtitle::window_title;

#[path = "ribbon_layout.rs"]
mod ribbon_layout;
#[path = "ribbon_pixels.rs"]
mod ribbon_pixels;
#[path = "ribbons.rs"]
mod ribbons;

const ACCENT: Color = Color::Indexed(12);
const ADDED_FG: Color = Color::Indexed(2);
const REMOVED_FG: Color = Color::Indexed(1);
/// How many hunks may be lexed in one frame; the rest stay plain until the
/// reader pauses. Keeps a fast scroll from spending the frame in the lexer.
const HIGHLIGHT_BUDGET: u8 = 1;
/// Hunks kept lexed before the whole cache is dropped.
const HIGHLIGHT_CACHE: usize = 64;
/// A hunk longer than this stays plain; lexing it would cost more than it adds.
const HIGHLIGHT_BYTES: usize = 128 * 1024;
/// How many rows one wheel notch moves.
const WHEEL_ROWS: usize = 3;
const OUTLINE_COLUMNS: u16 = 32;
const OUTLINE_MIN_SCREEN: u16 = OUTLINE_COLUMNS + 40;

/// Comments and the store they persist in.
pub struct Options {
    pub comments: Vec<SavedComment>,
    pub store: Option<Store>,
    /// Store failures are reported after the terminal is restored.
    pub failure: Rc<RefCell<Option<String>>>,
    /// Opened as a pull request's Code tab: `1`, `2`, `3` and `5` go to its
    /// other tabs, and the arrow keys switch tabs instead of scrolling sideways.
    pub tabs: bool,
    pub layout: Layout,
    pub wrap: bool,
    pub auto_refresh: bool,
    pub scrolloff: usize,
    /// Join the two sides of each change with ribbons in a split wide
    /// enough, when the terminal can draw them, as `[diff] ribbons` asks.
    pub ribbons: bool,
    /// The keys the diff answers to, as `[keys.diff]` sets them.
    pub keys: KeysConfig,
    /// The outline sidebar's width when it first opens, as `[outline] width` sets it.
    pub outline_width: u16,
    /// File and global notes, and where `S` sends the review.
    pub margin: Margin,
}

/// How changed lines are laid out; `i` switches between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// Old code on the left, new code on the right.
    #[default]
    Split,
    /// One column, removed lines above added ones, as `git diff` shows them.
    Inline,
}

impl Layout {
    pub fn as_str(self) -> &'static str {
        match self {
            Layout::Split => "split",
            Layout::Inline => "inline",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "split" => Some(Layout::Split),
            "inline" => Some(Layout::Inline),
            _ => None,
        }
    }

    fn pane_widths(self, width: u16) -> (u16, u16) {
        match self {
            Layout::Inline => (width, width),
            Layout::Split => {
                let space = width.saturating_sub(1); // split divider
                (space / 2, space - space / 2)
            }
        }
    }

    fn gutter(self, number: usize) -> usize {
        match self {
            Layout::Split => number + 2,
            Layout::Inline => 2 * number + 3,
        }
    }

    fn toggled(self) -> Self {
        match self {
            Layout::Split => Layout::Inline,
            Layout::Inline => Layout::Split,
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Options {
            comments: Vec::new(),
            store: None,
            failure: Rc::new(RefCell::new(None)),
            tabs: false,
            layout: Layout::Split,
            wrap: false,
            auto_refresh: true,
            scrolloff: 0,
            ribbons: false,
            keys: KeysConfig::default(),
            outline_width: outline::SIDEBAR_COLUMNS,
            margin: Margin::default(),
        }
    }
}

/// How the reviewer was left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    Quit,
    /// For a pull request's Code tab: to its Summary, Timeline, Comments or Checks.
    Summary,
    Timeline,
    Comments,
    Checks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    Help,
    Comments,
    Files,
    Find,
    Error,
    Confirm,
    Loading,
    Verdict,
    Outline,
}

struct Confirm {
    body: String,
    anchor: Anchor,
    composer: Composer,
    /// The saved comment being posted again, when it isn't new.
    edit: Option<usize>,
}

enum Dialog {
    None,
    Help,
    Find(TextBox),
    Comments {
        selected: usize,
    },
    Files {
        /// The highlighted row, counted in filtered files.
        selected: usize,
        /// What has been typed into the search bar.
        query: TextBox,
    },
    Error(String),
    Confirm(Confirm),
    Loading(String),
    /// Picking the verdict the review goes out with.
    Verdict,
    /// The tree stays in `outline`; this only holds the keys.
    Outline,
}

impl Dialog {
    fn kind(&self) -> DialogKind {
        match self {
            Dialog::None => unreachable!(),
            Dialog::Help => DialogKind::Help,
            Dialog::Find(_) => DialogKind::Find,
            Dialog::Comments { .. } => DialogKind::Comments,
            Dialog::Files { .. } => DialogKind::Files,
            Dialog::Error(_) => DialogKind::Error,
            Dialog::Confirm(_) => DialogKind::Confirm,
            Dialog::Loading(_) => DialogKind::Loading,
            Dialog::Verdict => DialogKind::Verdict,
            Dialog::Outline => DialogKind::Outline,
        }
    }
}

struct Toast {
    text: String,
    until: Instant,
    error: bool,
}

impl Toast {
    fn message(text: impl Into<String>) -> Self {
        Toast {
            text: text.into(),
            until: Instant::now() + Duration::from_secs(4),
            error: false,
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Toast {
            text: text.into(),
            until: Instant::now() + Duration::from_secs(8),
            error: true,
        }
    }
}

/// What enter does with the text written in the box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    /// Saves it as a review comment (`C`).
    Comment,
    /// Sends it to the agent pane as a question about the lines (`@`).
    Ask,
}

/// The comment being written, and the lines it hangs off.
#[derive(Clone)]
struct Composer {
    text: Vec<char>,
    cursor: usize,
    anchor: Anchor,
    first: usize,
    last: usize,
    purpose: Purpose,
}

enum Job {
    Load {
        rx: mpsc::Receiver<Result<Loaded, diff::DiffFailed>>,
        remember: Option<(String, Side, u32)>,
        background: bool,
    },
    Post {
        rx: mpsc::Receiver<Result<String, github::GithubFailed>>,
        index: usize,
        composer: Composer,
        added: bool,
    },
}

enum Done {
    Load {
        result: Box<Result<Loaded, diff::DiffFailed>>,
        remember: Option<(String, Side, u32)>,
        background: bool,
    },
    Post {
        result: Result<String, github::GithubFailed>,
        index: usize,
        composer: Composer,
        added: bool,
    },
}

/// Sends comment text to an agent, returning the pane it reached.
type Deliver = Box<dyn FnMut(&str) -> Result<agent::Agent, agent::AgentFailed>>;

/// Rows fit in the patch's 32-bit offsets. Store index + 1 so a missing
/// side and row zero (the first file heading) each fit in four bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct RowSlot(Option<NonZeroU32>);

impl RowSlot {
    fn new(index: Option<usize>) -> Self {
        Self(index.and_then(|i| NonZeroU32::new(u32::try_from(i).ok()?.checked_add(1)?)))
    }

    fn get(self) -> Option<usize> {
        self.0.map(|n| n.get() as usize - 1)
    }

    fn is_none(self) -> bool {
        self.0.is_none()
    }

    fn map<T>(self, f: impl FnOnce(usize) -> T) -> Option<T> {
        self.get().map(f)
    }

    fn is_some_and(self, f: impl FnOnce(usize) -> bool) -> bool {
        self.get().is_some_and(f)
    }
}

/// One line on screen. In the split layout changed blocks are paired
/// left-to-right; inline, each line holds one changed row, or a context row on
/// both sides. Headings and notes span the width. A folded file is its
/// heading alone, with `folded` set.
#[derive(Debug, Clone, Copy)]
struct SplitRow {
    left: RowSlot,
    right: RowSlot,
    band: RowSlot,
    folded: bool,
    /// In a block that replaces old lines with new ones. An unpaired line
    /// of the longer side is part of the replacement too.
    replacement: bool,
}

/// What a split line is going through this frame.
#[derive(Clone, Copy)]
struct SideState {
    current: bool,
    highlighted: bool,
}

/// How one pane draws a line: the classic tints, or the ribbons' colors
/// with the line number beside the gap.
struct SideStyle {
    /// Behind the code.
    base: Style,
    /// Behind the line number and the mark before it.
    margin: Style,
    number: Style,
    /// The color of the `▌` that marks a changed or current line, if any.
    marker: Option<Color>,
    /// Behind the words that differ from the paired line.
    word: Color,
    /// The old pane beside ribbons ends with its number, next to the gap.
    number_last: bool,
}

impl SplitRow {
    fn code(left: Option<usize>, right: Option<usize>) -> Self {
        Self {
            left: RowSlot::new(left),
            right: RowSlot::new(right),
            band: RowSlot::default(),
            folded: false,
            replacement: false,
        }
    }

    /// A line of code, on either side.
    fn is_content(self) -> bool {
        self.band.is_none()
    }

    /// A line the cursor can rest on: code, or a folded file's heading.
    fn is_stop(self) -> bool {
        self.is_content() || self.folded
    }

    /// The side the cursor and a new comment prefer: the new side.
    fn focus_row(self) -> Option<usize> {
        self.right.get().or(self.left.get()).or(self.band.get())
    }

    fn rows(self) -> impl Iterator<Item = usize> {
        [self.left, self.right, self.band]
            .into_iter()
            .filter_map(RowSlot::get)
    }
}

/// The displayed line and its counterpart, even when the two are drawn inline.
#[derive(Clone, Copy, Default)]
struct Placement {
    line: u32,
    partner: RowSlot,
}

struct Split {
    lines: Vec<SplitRow>,
    by_row: Vec<Placement>,
}

impl Split {
    fn partner(&self, row: usize) -> Option<usize> {
        self.by_row.get(row)?.partner.get()
    }

    fn push(&mut self, line: SplitRow) {
        for row in line.rows() {
            self.by_row[row].line = self.lines.len() as u32;
        }
        self.lines.push(line);
    }

    /// The lines for `diff`, with the files in `folded` shown as their
    /// heading alone.
    fn new(diff: &Diff, layout: Layout, folded: &HashSet<usize>) -> Self {
        let rows = diff.rows();
        let mut split = Self {
            lines: Vec::new(),
            by_row: vec![Placement::default(); rows.len()],
        };
        let mut at = 0;
        while at < rows.len() {
            match rows[at].kind {
                RowKind::Context => {
                    split.push(SplitRow::code(Some(at), Some(at)));
                    at += 1;
                }
                RowKind::Removed => {
                    let first = at;
                    while at < rows.len() && rows[at].kind == RowKind::Removed {
                        at += 1;
                    }
                    let middle = at;
                    while at < rows.len() && rows[at].kind == RowKind::Added {
                        at += 1;
                    }
                    split.change(diff, layout, first..middle, middle..at);
                }
                RowKind::Added => {
                    split.push(SplitRow::code(None, Some(at)));
                    at += 1;
                }
                RowKind::File | RowKind::Hunk | RowKind::Meta | RowKind::NoNewline => {
                    let closed = rows[at].kind == RowKind::File
                        && folded.contains(&(rows[at].file as usize));
                    split.push(SplitRow {
                        left: RowSlot::default(),
                        right: RowSlot::default(),
                        band: RowSlot::new(Some(at)),
                        folded: closed,
                        replacement: false,
                    });
                    let header = split.by_row[at].line;
                    at += 1;
                    if closed {
                        while at < rows.len() && rows[at].kind != RowKind::File {
                            split.by_row[at].line = header;
                            at += 1;
                        }
                    }
                }
            }
        }
        split
    }

    fn change(
        &mut self,
        diff: &Diff,
        layout: Layout,
        old: std::ops::Range<usize>,
        new: std::ops::Range<usize>,
    ) {
        let shift = if linediff::can_shift(old.len(), new.len()) {
            let text = |range: std::ops::Range<usize>| {
                range.map(|row| diff.content(row)).collect::<Vec<_>>()
            };
            linediff::alignment(&text(old.clone()), &text(new.clone()))
        } else {
            0
        };
        for (left, right) in linediff::pairs(old.len(), new.len(), shift) {
            let left = left.map(|i| old.start + i);
            let right = right.map(|i| new.start + i);
            if let (Some(a), Some(b)) = (left, right) {
                self.by_row[a].partner = RowSlot::new(right);
                self.by_row[b].partner = RowSlot::new(left);
            }
            if layout == Layout::Split {
                self.push(SplitRow {
                    replacement: !old.is_empty() && !new.is_empty(),
                    ..SplitRow::code(left, right)
                });
            }
        }
        if layout == Layout::Inline {
            for row in old {
                self.push(SplitRow::code(Some(row), None));
            }
            for row in new {
                self.push(SplitRow::code(None, Some(row)));
            }
        }
    }

    fn lines(&self) -> &[SplitRow] {
        &self.lines
    }

    fn line_for_row(&self, row: usize) -> Option<usize> {
        self.by_row.get(row).map(|at| at.line as usize)
    }

    /// The display lines for a pair of diff rows, in reading order.
    fn lines_for_rows(&self, first: usize, last: usize) -> Option<(usize, usize)> {
        let first = self.line_for_row(first)?;
        let last = self.line_for_row(last)?;
        Some((first.min(last), first.max(last)))
    }

    /// The diff rows a range of display lines covers.
    fn rows_between(&self, first: usize, last: usize) -> Option<(usize, usize)> {
        let (first, last) = (first.min(last), first.max(last));
        let mut rows = self
            .lines
            .get(first..=last)?
            .iter()
            .flat_map(|line| line.rows());
        let first = rows.next()?;
        Some(rows.fold((first, first), |(low, high), row| {
            (low.min(row), high.max(row))
        }))
    }

    /// The diff rows a comment on display lines `first..=last` covers. When
    /// the rows between the lines' first and last reach a line outside them,
    /// as a paired line's two rows do once a block's pairing shifts, it is
    /// the new side's rows alone, or the old side's when no line shows a new one.
    fn comment_rows(&self, first: usize, last: usize) -> Option<(usize, usize)> {
        let (first, last) = (first.min(last), first.max(last));
        let all = self.rows_between(first, last)?;
        let inside = (all.0..=all.1).all(|row| {
            self.line_for_row(row)
                .is_some_and(|line| (first..=last).contains(&line))
        });
        if inside {
            return Some(all);
        }
        let lines = self.lines.get(first..=last)?;
        let span = |side: fn(&SplitRow) -> RowSlot| {
            let mut rows = lines.iter().filter_map(|line| side(line).get());
            let first = rows.next()?;
            Some((first, rows.next_back().unwrap_or(first)))
        };
        span(|line| line.right).or_else(|| span(|line| line.left))
    }

    fn first_content(&self) -> Option<usize> {
        self.lines.iter().position(|line| line.is_stop())
    }

    fn last_content(&self) -> Option<usize> {
        self.lines.iter().rposition(|line| line.is_stop())
    }

    fn next_content(&self, line: usize, forward: bool) -> Option<usize> {
        if forward {
            (line + 1..self.lines.len()).find(|&i| self.lines[i].is_stop())
        } else {
            (0..line.min(self.lines.len()))
                .rev()
                .find(|&i| self.lines[i].is_stop())
        }
    }

    fn snap(&self, line: usize) -> usize {
        self.snap_toward(line, true)
    }

    fn snap_toward(&self, line: usize, forward: bool) -> usize {
        if self.lines.get(line).is_some_and(|line| line.is_stop()) {
            return line;
        }
        self.next_content(line, forward)
            .or_else(|| self.next_content(line, !forward))
            .unwrap_or(line.min(self.lines.len().saturating_sub(1)))
    }
}

/// Patch order for partial staging. A paired replacement belongs before
/// the next unchanged old line, even though Git prints all removals first.
pub(crate) fn paired_rows(diff: &Diff) -> Vec<usize> {
    let split = Split::new(diff, Layout::Split, &HashSet::new());
    let mut order: Vec<_> = split.lines.iter().flat_map(|line| line.rows()).collect();
    // Unchanged rows appear on both sides.
    order.dedup();
    order
}

/// One entry per matching row, even for a common search in a long line.
struct MatchRow {
    row: usize,
    before: usize,
    count: usize,
}

struct Search {
    text: String,
    pattern: regex::Regex,
    rows: Vec<MatchRow>,
    current: Option<usize>,
    total: usize,
}

impl Search {
    fn index(&mut self, diff: &Diff, split: &Split) {
        self.current = None;
        self.rows.clear();
        // Patch rows include folded files and count shared context just once.
        for (row, data) in diff.rows().iter().enumerate() {
            if data.kind.is_content() {
                let count = self.pattern.find_iter(diff.content(row)).count();
                if count > 0 {
                    self.rows.push(MatchRow {
                        row,
                        before: 0,
                        count,
                    });
                }
            }
        }
        self.order(split);
    }

    /// Keep the same occurrence when a fold or layout switch changes reading order.
    fn order(&mut self, split: &Split) {
        let selected = self.selected();
        self.rows
            .sort_unstable_by_key(|r| (split.by_row[r.row].line, r.row));
        self.total = 0;
        for entry in &mut self.rows {
            entry.before = self.total;
            if let Some((row, offset)) = selected
                && entry.row == row
            {
                self.current = Some(entry.before + offset);
            }
            self.total += entry.count;
        }
    }

    /// The patch row and the zero-based occurrence within it.
    fn selected(&self) -> Option<(usize, usize)> {
        let current = self.current?;
        let at = self.rows.partition_point(|r| r.before + r.count <= current);
        let entry = &self.rows[at];
        Some((entry.row, current - entry.before))
    }

    fn step(&mut self, split: &Split, cursor: usize, forward: bool) {
        if self.total == 0 {
            return;
        }
        let start = if let Some(current) = self.current
            && let Some((row, _)) = self.selected()
            && split.lines()[cursor].rows().any(|r| r == row)
        {
            current + usize::from(forward)
        } else {
            // The cursor moved independently. Start on its line, on either side.
            let at = self.rows.partition_point(|r| {
                let line = split.by_row[r.row].line as usize;
                line < cursor || (!forward && line == cursor)
            });
            self.rows.get(at).map_or(self.total, |r| r.before)
        };
        self.current = Some(if forward {
            start % self.total
        } else {
            (start + self.total - 1) % self.total
        });
    }

    fn highlights<'a>(
        &'a self,
        split: &Split,
        row: usize,
        text: &'a str,
    ) -> Option<Highlights<'a>> {
        let key = |r: usize| (split.by_row[r].line, r);
        let at = self
            .rows
            .binary_search_by_key(&key(row), |entry| key(entry.row))
            .ok()?;
        let entry = &self.rows[at];
        let current = self
            .current
            .and_then(|n| n.checked_sub(entry.before))
            .filter(|&n| n < entry.count);
        Some(Highlights {
            matches: self.pattern.find_iter(text).enumerate().peekable(),
            current,
        })
    }
}

/// Walk the matches once across all visible fragments of a row.
struct Highlights<'a> {
    matches: std::iter::Peekable<std::iter::Enumerate<regex::Matches<'a, 'a>>>,
    current: Option<usize>,
}

impl Highlights<'_> {
    fn paint(&mut self, style: Style, byte: usize, end: usize) -> Style {
        while self.matches.peek().is_some_and(|(_, m)| m.end() <= byte) {
            self.matches.next();
        }
        let mut painted = style;
        while let Some((n, hit)) = self.matches.peek() {
            if hit.start() >= end {
                break;
            }
            if Some(*n) == self.current {
                return style
                    .fg(Color::Black)
                    .bg(Color::LightCyan)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            painted = style.fg(Color::Black).bg(Color::Yellow);
            if hit.end() >= end {
                break;
            }
            self.matches.next();
        }
        painted
    }
}

/// A continuation starts at a grapheme boundary, or inside the expansion
/// of a tab. Keep the original character and column offsets for styling
/// and tab stops.
#[derive(Clone, Copy, Default)]
struct TextOffset {
    byte: usize,
    character: usize,
    column: usize,
    tab_skip: usize,
}

impl TextOffset {
    fn display_column(self) -> usize {
        self.column + self.tab_skip
    }
}

struct WrappedRow {
    line: usize,
    screen: usize,
    left: std::ops::Range<usize>,
    right: std::ops::Range<usize>,
}

impl WrappedRow {
    fn end(&self) -> usize {
        self.screen + 1 + self.left.len().max(self.right.len())
    }
}

/// Only rows with continuations need an entry. The pair's taller side
/// determines the height; the next pair starts together.
#[derive(Default)]
struct WrapLayout {
    width: u16,
    rows: Vec<WrappedRow>,
    breaks: Vec<TextOffset>,
}

impl WrapLayout {
    fn reflow(&mut self, diff: &Diff, split: &Split, layout: Layout, width: u16, number: usize) {
        self.width = width;
        self.rows.clear();
        self.breaks.clear();
        let (left, right) = layout.pane_widths(width);
        let gutter = layout.gutter(number);
        let room = |pane: u16| (pane as usize).saturating_sub(gutter);
        let (left_width, right_width) = (room(left), room(right));
        if left_width == 0 && right_width == 0 {
            return;
        }
        let mut extra = 0;
        for (index, line) in split.lines().iter().enumerate() {
            if !line.is_content() {
                continue;
            }
            let mut breaks = |row: RowSlot, width| {
                row.map(|row| wrap_line(&mut self.breaks, diff.content(row), width))
                    .unwrap_or(0..0)
            };
            let left = if layout == Layout::Split || line.right.is_none() {
                breaks(line.left, left_width)
            } else {
                0..0
            };
            let right = if layout == Layout::Split
                && line.left == line.right
                && left_width == right_width
            {
                left.clone()
            } else {
                breaks(line.right, right_width)
            };
            let height = left.len().max(right.len());
            if height != 0 {
                self.rows.push(WrappedRow {
                    line: index,
                    screen: index + extra,
                    left,
                    right,
                });
                extra += height;
            }
        }
    }

    fn screen_line(&self, line: usize) -> usize {
        let before = self.rows.partition_point(|row| row.line < line);
        self.rows[..before]
            .last()
            .map_or(line, |row| line + (row.end() - row.line - 1))
    }

    fn logical_line(&self, screen: usize) -> usize {
        let before = self.rows.partition_point(|row| row.screen <= screen);
        self.rows[..before].last().map_or(screen, |row| {
            row.line + (screen + 1).saturating_sub(row.end())
        })
    }

    fn break_range(&self, line: usize, side: Side) -> std::ops::Range<usize> {
        self.rows
            .binary_search_by_key(&line, |row| row.line)
            .map_or(0..0, |at| match side {
                Side::Old => self.rows[at].left.clone(),
                Side::New => self.rows[at].right.clone(),
            })
    }

    fn line_breaks(&self, line: usize, side: Side) -> &[TextOffset] {
        &self.breaks[self.break_range(line, side)]
    }

    /// The code column continuation `part` of `line` starts at, and its side.
    /// Part 0, the line's first row, has none.
    fn fragment_column(&self, line: usize, part: usize) -> Option<(Side, usize)> {
        let part = part.checked_sub(1)?;
        [Side::New, Side::Old].into_iter().find_map(|side| {
            self.line_breaks(line, side)
                .get(part)
                .map(|at| (side, at.display_column()))
        })
    }

    /// The row of `line`, counted from its first, that shows `column`.
    fn fragment_for(&self, line: usize, (side, column): (Side, usize)) -> usize {
        self.line_breaks(line, side)
            .partition_point(|at| at.display_column() <= column)
    }
}

/// One color per character, indexed by patch row. A missing-newline marker
/// occupies an empty line so it never colors the code beside it.
struct HunkColors {
    first: usize,
    starts: Vec<u32>,
    kinds: Vec<syntax::Kind>,
}

impl HunkColors {
    fn new(diff: &Diff, file: &File, hunk: &diff::Hunk) -> Option<Self> {
        let hint = Path::new(file.path())
            .extension()
            .and_then(|ext| ext.to_str());
        if hunk.end - hunk.first > HIGHLIGHT_BYTES + 1
            || hint.is_some_and(|lang| !syntax::knows(lang))
        {
            return None;
        }
        let mut code = String::new();
        for row in hunk.first..hunk.end {
            if row > hunk.first {
                code.push('\n');
            }
            if diff.rows()[row].kind.is_content() {
                let text = diff.content(row);
                if code.len() + text.len() > HIGHLIGHT_BYTES {
                    return None;
                }
                code.push_str(text);
            }
        }
        let kinds = syntax::kinds(&code, hint);
        if kinds.is_empty() {
            return None;
        }
        let mut starts = Vec::with_capacity(hunk.end - hunk.first);
        starts.push(0);
        starts.extend(
            code.chars()
                .enumerate()
                .filter_map(|(i, c)| (c == '\n').then_some(i as u32 + 1)),
        );
        Some(Self {
            first: hunk.first,
            starts,
            kinds,
        })
    }

    fn line(&self, row: usize) -> &[syntax::Kind] {
        let i = row - self.first;
        let end = self
            .starts
            .get(i + 1)
            .map_or(self.kinds.len(), |&next| next as usize - 1);
        &self.kinds[self.starts[i] as usize..end]
    }
}

struct App {
    loaded: Loaded,
    palette: Palette,
    /// The ribbon images, when `[diff] ribbons` asked for them and the
    /// terminal draws Kitty graphics.
    ribbons: Option<ribbons::Ribbons>,
    /// Where each pane has its lines, in a frame that draws ribbons.
    stagger: Option<ribbon_layout::RibbonLayout>,
    /// The pane the cursor is in. Staggered panes show a line on different
    /// rows, and the view follows the cursor in this one. The cursor goes
    /// to the other pane on a line only that one has.
    cursor_side: Side,
    /// Time spent here, for the home screen's heat map.
    clock: usage::Clock,
    look: Look,
    /// This version's notes, up once after an update until OK.
    news: Option<News>,
    /// When the last key, click or paste came, so the terminal is asked
    /// about its theme only once the reader has paused.
    last_input: Instant,
    polled: Instant,
    auto_refresh: bool,
    scrolloff: usize,
    stale: bool,
    /// The split line the cursor is on.
    cursor: usize,
    /// First screen row, not necessarily the start of a split line.
    scroll: usize,
    /// True after a wheel, page, click or match scroll positioned the view
    /// directly, so redrawing leaves a partially visible wrapped line alone.
    free_scroll: bool,
    left: usize,
    /// Maximum old/new content widths, measured only on the first pan in a diff.
    content_widths: Option<(usize, usize)>,
    /// The split line where a visual selection started.
    selection: Option<usize>,
    /// The pane a drag selected in. Staggered panes tint only that one,
    /// the one the drag copies. A selection made another way has none.
    selection_side: Option<Side>,
    /// Vim-style visual mode: movement extends the selection, and Escape leaves
    /// visual mode and drops the range.
    visual: bool,
    /// The split lines of the comment just jumped to, highlighted until the
    /// reader moves.
    focus: Option<(usize, usize)>,
    /// Where a mouse drag started: split line index and, in side-by-side mode,
    /// which pane was grabbed so copying stays on that side.
    drag_origin: Option<(usize, Option<Side>)>,
    composer: Option<Composer>,
    /// A command from Rex's command palette, being typed in after F12.
    rex_command: Option<String>,
    dialog: Dialog,
    search: Option<Search>,
    comments: Vec<SavedComment>,
    /// Rows a saved comment marks, and its state, for the gutter.
    marks: HashMap<usize, State>,
    store: Option<Store>,
    failure: Rc<RefCell<Option<String>>>,
    key: String,
    toast: Option<Toast>,
    job: Option<Job>,
    copy: Option<String>,
    pending_edit: Option<diffedit::Target>,
    quit: bool,
    /// Where `quit` goes, for a pull request's Code tab.
    leave: Leave,
    tabs: bool,
    keys: KeysConfig,
    layout: Layout,
    split: Split,
    wrap: bool,
    wrapped: Option<WrapLayout>,
    /// The paths of the files shown as their heading alone.
    folded: HashSet<String>,
    /// The files marked viewed, kept so headings don't fingerprint a file
    /// every frame.
    viewed: HashSet<usize>,
    /// The diff's lines on screen.
    view: Rect,
    /// Rows inside the comment box, for moving the cursor.
    composer_view: u16,
    highlight: HashMap<(u32, u32), Option<Rc<HunkColors>>>,
    new_highlights: u8,
    pending_highlight: bool,
    deliver: Deliver,
    /// File and global notes and viewed marks.
    notes: FileNotes,
    save_notes: SaveNotes,
    reopen_notes: Option<Reopen>,
    sends: Sends,
    /// The overview of every file, with the row picked: 0 is the global
    /// note, then one row per file. `None` while reading a file.
    overview: Option<usize>,
    outline: Option<OpenOutline>,
    /// How wide the outline's sidebar is asked to be; `<` and `>` change it for the session.
    outline_columns: u16,
    note_editor: Option<NoteEditor>,
    /// How the review ended, for `leaf review`.
    outcome: Option<Outcome>,
    /// Set by a first `q` with notes unsent, so a second one quits.
    quit_armed: bool,
}

/// A file or global note being written.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NoteTarget {
    File(String),
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NoteEditor {
    target: NoteTarget,
    text: TextBox,
}

impl App {
    fn new(loaded: Loaded, options: Options) -> Self {
        let split = Split::new(&loaded.diff, options.layout, &HashSet::new());
        let cursor = split.first_content().unwrap_or(0);
        let key = loaded.key.clone();
        let mut look = Look::detect();
        let palette = Palette::of(look.colors());
        let mut app = App {
            loaded,
            palette,
            ribbons: None,
            stagger: None,
            cursor_side: Side::New,
            news: News::unseen(look.store().as_deref()),
            clock: usage::Clock::recording(look.store()),
            look,
            last_input: Instant::now(),
            polled: Instant::now(),
            auto_refresh: options.auto_refresh,
            scrolloff: options.scrolloff,
            stale: false,
            cursor,
            scroll: 0,
            free_scroll: false,
            left: 0,
            content_widths: None,
            selection: None,
            selection_side: None,
            visual: false,
            focus: None,
            drag_origin: None,
            composer: None,
            rex_command: None,
            dialog: Dialog::None,
            search: None,
            comments: options.comments,
            marks: HashMap::new(),
            store: options.store,
            failure: options.failure,
            key,
            toast: None,
            job: None,
            copy: None,
            pending_edit: None,
            quit: false,
            leave: Leave::Quit,
            tabs: options.tabs,
            keys: options.keys,
            layout: options.layout,
            split,
            wrap: options.wrap,
            wrapped: None,
            folded: HashSet::new(),
            viewed: HashSet::new(),
            view: Rect::default(),
            composer_view: 0,
            highlight: HashMap::new(),
            new_highlights: HIGHLIGHT_BUDGET,
            pending_highlight: false,
            deliver: Box::new(agent::deliver),
            notes: options
                .margin
                .draft
                .as_deref()
                .map(FileNotes::from_json)
                .unwrap_or_default(),
            save_notes: options.margin.save,
            reopen_notes: options.margin.reopen,
            sends: options.margin.sends,
            overview: None,
            outline: None,
            outline_columns: options.outline_width,
            note_editor: None,
            outcome: None,
            quit_armed: false,
        };
        if options.margin.overview_first && !app.loaded.diff.files().is_empty() {
            app.overview = Some(1);
        }
        app.rebuild_marks();
        app.follow_renames();
        app.refresh_viewed();
        app.fold_viewed();
        if !app.folded.is_empty() {
            app.rebuild_split();
            app.cursor = app.split.first_content().unwrap_or(0);
        }
        app
    }

    fn event_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
        let mut redraw = true;
        let mut resized = false;
        loop {
            redraw |= self.job.is_some() || self.toast.is_some() || self.pending_highlight;
            self.receive_job();
            self.poll();
            self.expire_toast();
            // The reply is read straight from stdin, so a key typed meanwhile
            // could be taken with it: ask only while the reader is idle (no
            // key waiting, none in the last second, not writing a comment).
            let idle = self.composer.is_none()
                && self.last_input.elapsed() >= scheme::EVERY
                && !event::poll(Duration::ZERO)?;
            if self.look.refresh(idle) {
                self.palette = Palette::of(self.look.colors());
                redraw = true;
            }
            if redraw {
                self.render(terminal, std::mem::take(&mut resized))?;
            }
            if let Some(text) = self.copy.take() {
                let encoded = base64::engine::general_purpose::STANDARD.encode(text);
                let mut out = io::stdout();
                // A terminal that refuses the clipboard write only loses the copy.
                let _ = write!(out, "\x1b]52;c;{encoded}\x07").and_then(|_| out.flush());
            }
            if self.quit {
                return Ok(());
            }
            if let Some(wait) = self.wait_duration()
                && !event::poll(wait)?
            {
                redraw = false;
                continue;
            }
            redraw = true;
            loop {
                let event = event::read()?;
                if matches!(event, Event::Key(_) | Event::Mouse(_) | Event::Paste(_)) {
                    self.last_input = Instant::now();
                    self.clock.touch();
                }
                match event {
                    Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
                    Event::Mouse(mouse) => self.mouse(mouse),
                    Event::Paste(text) => self.paste(&text),
                    Event::Resize(..) => {
                        resized = true;
                        break;
                    }
                    _ => {}
                }
                if let Some(target) = self.pending_edit.take() {
                    self.run_editor(terminal, target)?;
                    break;
                }
                if self.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }

    /// Draws a frame. Ribbons are images beside the text, so the two go out
    /// in one synchronized update and neither shows without the other.
    fn render(&mut self, terminal: &mut ratatui::DefaultTerminal, resized: bool) -> io::Result<()> {
        if self.ribbons.is_none() {
            return terminal.draw(|f| self.draw(f)).map(drop);
        }
        let mut out = io::stdout();
        queue!(out, BeginSynchronizedUpdate)?;
        let drawn = (|| {
            if resized && let Some(ribbons) = &mut self.ribbons {
                ribbons.resize(crossterm::terminal::window_size().ok(), &mut out)?;
            }
            terminal.draw(|f| self.draw(f))?;
            self.present_ribbons(&mut out)
        })();
        // End the update even after an error, or the screen stays frozen.
        let ended = execute!(out, EndSynchronizedUpdate);
        drawn.and(ended)
    }

    fn run_editor(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        target: diffedit::Target,
    ) -> io::Result<()> {
        let mut command = match target.launch() {
            // Keep drawing and polling for changes while the editor runs.
            Ok(diffedit::Launch::Pane) => return Ok(()),
            Ok(diffedit::Launch::Terminal(command)) => command,
            Err(error) => {
                self.fail(error.to_string());
                return Ok(());
            }
        };
        // The editor takes the screen. Leave no image on it.
        if let Some(ribbons) = &mut self.ribbons {
            ribbons.hide(&mut io::stdout())?;
        }
        remote::withdraw(remote::Kind::Diff);
        crate::keyboard::restore();
        execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste)?;
        terminal.show_cursor()?;
        ratatui::try_restore()?;

        // Restore the same terminal even when the editor couldn't start.
        // Calling ratatui::init again would stack a panic hook on every edit.
        let result = command.status();
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        setup_diff(&self.loaded.title)?;
        terminal.clear()?;
        self.last_input = Instant::now();

        match result {
            Ok(status) => {
                if !status.success() {
                    self.fail(format!("Editor failed ({status}). Check $EDITOR."));
                }
                if self.auto_refresh {
                    // Replace any refresh that started before the edit.
                    self.start_load(self.loaded.request.clone(), None);
                }
            }
            Err(error) => self.fail(format!("Can't start editor. Check $EDITOR ({error}).")),
        }
        Ok(())
    }

    fn expire_toast(&mut self) {
        if let Some(toast) = &self.toast
            && Instant::now() >= toast.until
        {
            self.toast = None;
        }
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast::message(text));
    }

    fn fail(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast::error(text));
    }

    fn can_refresh(&self) -> bool {
        self.composer.is_none()
            && self.note_editor.is_none()
            && matches!(self.dialog, Dialog::None)
            && self.selection.is_none()
            && !self.visual
            && self.drag_origin.is_none()
            && self.rex_command.is_none()
    }

    fn poll(&mut self) {
        if self.auto_refresh
            && self.job.is_none()
            && self.can_refresh()
            && self.polled.elapsed() >= self.loaded.request.refresh_interval()
        {
            if !self.stale && self.loaded.patch_unchanged() {
                self.polled = Instant::now();
                return;
            }
            self.start_load(self.loaded.request.clone(), None);
        }
    }

    fn receive_job(&mut self) {
        if matches!(
            self.job,
            Some(Job::Load {
                background: true,
                ..
            })
        ) && !self.can_refresh()
        {
            return;
        }
        let Some(job) = self.job.take() else {
            return;
        };
        let done = match job {
            Job::Load {
                rx,
                remember,
                background,
            } => match rx.try_recv() {
                Ok(result) => Some(Done::Load {
                    result: Box::new(result),
                    remember,
                    background,
                }),
                Err(TryRecvError::Empty) => {
                    self.job = Some(Job::Load {
                        rx,
                        remember,
                        background,
                    });
                    None
                }
                Err(TryRecvError::Disconnected) => Some(Done::Load {
                    result: Box::new(Err(diff::DiffFailed::Git {
                        command: "leaf".to_owned(),
                        cause: "the loader stopped before returning a diff".to_owned(),
                    })),
                    remember,
                    background,
                }),
            },
            Job::Post {
                rx,
                index,
                composer,
                added,
            } => match rx.try_recv() {
                Ok(result) => Some(Done::Post {
                    result,
                    index,
                    composer,
                    added,
                }),
                Err(TryRecvError::Empty) => {
                    self.job = Some(Job::Post {
                        rx,
                        index,
                        composer,
                        added,
                    });
                    None
                }
                Err(TryRecvError::Disconnected) => Some(Done::Post {
                    result: Err(github::GithubFailed::Network {
                        forge: github::Forge::GitHub.title(),
                        cause: "the poster stopped before returning an answer".to_owned(),
                    }),
                    index,
                    composer,
                    added,
                }),
            },
        };
        if let Some(done) = done {
            self.finish(done);
        }
    }

    fn finish(&mut self, done: Done) {
        match done {
            Done::Load {
                result,
                remember,
                background,
            } => match *result {
                Ok(loaded) => {
                    let same_key = loaded.key == self.key;
                    if same_key && loaded.diff.same_content(&self.loaded.diff) {
                        self.loaded = loaded;
                        self.stale = false;
                        if !background {
                            self.dialog = Dialog::None;
                            self.toast("Diff unchanged");
                        }
                        return;
                    }
                    if same_key
                        && !diffreview::keeps_comments(
                            &self.loaded.diff,
                            &loaded.diff,
                            &self.comments,
                        )
                    {
                        if !self.stale || !background {
                            self.toast("Annotated files changed; keeping the reviewed snapshot until their line comments are cleared");
                        }
                        self.stale = true;
                        self.dialog = Dialog::None;
                        return;
                    }
                    self.stale = false;
                    let remember = if background {
                        self.remember()
                    } else {
                        remember
                    };
                    let previous_cursor = self.cursor;
                    let offset = self.screen_cursor().saturating_sub(self.scroll);
                    // The top of the screen can be partway down the cursor's
                    // wrapped line. Keep the code column it shows.
                    let top_column = self.fragment_anchor(self.cursor, self.cursor_side);
                    let picked = self
                        .overview
                        .filter(|at| *at > 0)
                        .and_then(|at| self.loaded.diff.file(at - 1))
                        .map(|file| file.path().to_owned());
                    // A folded file that changed opens again, so the change
                    // isn't hidden under its heading.
                    let changed: Vec<String> = if same_key {
                        self.folded
                            .iter()
                            .filter(|path| {
                                let print = |diff: &Diff| {
                                    diff.files()
                                        .iter()
                                        .position(|file| file.path() == path.as_str())
                                        .map(|file| diffreview::fingerprint(diff, file))
                                };
                                print(&self.loaded.diff) != print(&loaded.diff)
                            })
                            .cloned()
                            .collect()
                    } else {
                        self.folded.iter().cloned().collect()
                    };
                    for path in changed {
                        self.folded.remove(&path);
                    }
                    self.loaded = loaded;
                    self.content_widths = None;
                    self.key = self.loaded.key.clone();
                    if !same_key {
                        self.search = None;
                        self.load_comments();
                        self.load_notes();
                    }
                    self.follow_renames();
                    self.refresh_viewed();
                    if !same_key {
                        self.fold_viewed();
                    }
                    self.split = Split::new(&self.loaded.diff, self.layout, &self.folded_files());
                    if let Some(open) = self.outline.as_mut() {
                        open.retarget(outline::from_diff_files(self.loaded.diff.files()), false);
                    }
                    // The remembered line, when a background reload still has it.
                    let exact = remember
                        .as_ref()
                        .filter(|_| background)
                        .and_then(|(file, side, line)| {
                            self.loaded.diff.exact_row(file, *side, *line)
                        })
                        .and_then(|row| self.split.line_for_row(row));
                    self.cursor = if background {
                        exact.unwrap_or_else(|| self.split.snap(previous_cursor))
                    } else {
                        remember
                            .and_then(|(file, side, line)| {
                                self.loaded.diff.row_for(&file, side, line)
                            })
                            .and_then(|row| self.split.line_for_row(row))
                            .or_else(|| self.split.first_content())
                            .unwrap_or(0)
                    };
                    if let Some(search) = &mut self.search {
                        search.index(&self.loaded.diff, &self.split);
                        search.step(&self.split, self.cursor, true);
                    }
                    self.wrapped = None;
                    self.stagger = None;
                    self.scroll = 0;
                    self.update_wrap();
                    let kept = exact.zip(top_column).and_then(|(line, anchor)| {
                        let wrap = self.wrapped.as_ref()?;
                        Some(self.span(line, anchor.0).start + wrap.fragment_for(line, anchor))
                    });
                    self.scroll = kept.unwrap_or_else(|| {
                        self.screen_line(self.cursor).saturating_sub(if background {
                            offset
                        } else {
                            self.view.height as usize / 2
                        })
                    });
                    if let Some(picked) = picked {
                        self.overview = Some(
                            self.loaded
                                .diff
                                .files()
                                .iter()
                                .position(|file| file.path() == picked)
                                .map_or(1.min(self.loaded.diff.files().len()), |at| at + 1),
                        );
                    }
                    self.rebuild_marks();
                    self.selection = None;
                    self.focus = None;
                    self.composer = None;
                    if !background {
                        self.left = 0;
                        self.free_scroll = false;
                    }
                    self.highlight.clear();
                    self.dialog = Dialog::None;
                    let _ = execute!(io::stdout(), window_title(&self.loaded.title));
                    if !background {
                        self.toast(format!("Loaded {}", self.loaded.label));
                    }
                }
                Err(e) => {
                    if !background {
                        self.dialog = Dialog::Error(e.to_string());
                    }
                }
            },
            Done::Post {
                result,
                index,
                composer,
                added,
            } => match result {
                Ok(pull) => {
                    self.dialog = Dialog::None;
                    self.set_state(index, State::Github);
                    self.toast(format!("Comment posted to {pull}"));
                }
                Err(e) => {
                    if added {
                        self.remove(index);
                    }
                    self.composer = Some(composer);
                    self.dialog = Dialog::Error(e.to_string());
                }
            },
        }
    }

    fn load_comments(&mut self) {
        let loaded = self
            .store
            .as_ref()
            .map(|store| store.load_diff_comments(&self.key));
        self.comments = match loaded {
            Some(Ok(comments)) => comments,
            Some(Err(e)) => {
                self.store_failure(e);
                Vec::new()
            }
            None => Vec::new(),
        };
        self.rebuild_marks();
    }

    /// The file and global notes kept for the current key, which also become
    /// where later changes are saved.
    fn load_notes(&mut self) {
        let Some(reopen) = self.reopen_notes.as_mut() else {
            return;
        };
        let (draft, save) = reopen(&self.key);
        self.notes = draft
            .as_deref()
            .map(FileNotes::from_json)
            .unwrap_or_default();
        self.save_notes = save;
        self.note_editor = None;
    }

    fn store_failure(&mut self, error: StoreFailed) {
        *self.failure.borrow_mut() = Some(error.to_string());
        self.toast = Some(Toast::error(format!(
            "This comment stays in memory only: {error}"
        )));
    }

    fn rebuild_marks(&mut self) {
        self.marks.clear();
        for saved in &self.comments {
            let anchor = &saved.comment.anchor;
            let mut rows = Vec::new();
            if let Some(row) =
                self.loaded
                    .diff
                    .row_for(&anchor.file, anchor.side, anchor.start_line)
            {
                rows.push(row);
            }
            if anchor.end_line != anchor.start_line
                && let Some(row) =
                    self.loaded
                        .diff
                        .row_for(&anchor.file, anchor.side, anchor.end_line)
            {
                rows.push(row);
            }
            for row in rows {
                self.marks.insert(row, saved.comment.state);
            }
        }
    }

    fn add_comment(&mut self, comment: Comment) -> usize {
        let saved = self
            .store
            .as_ref()
            .map(|store| store.insert_diff_comment(&self.key, &comment));
        let id = match saved {
            Some(Ok(id)) => id,
            Some(Err(e)) => {
                self.store_failure(e);
                -1
            }
            None => -1,
        };
        self.comments.push(SavedComment { id, comment });
        let index = self.comments.len() - 1;
        self.rebuild_marks();
        index
    }

    fn set_state(&mut self, index: usize, state: State) {
        let Some(saved) = self.comments.get_mut(index) else {
            return;
        };
        saved.comment.state = state;
        let id = saved.id;
        if id >= 0 {
            let result = self
                .store
                .as_ref()
                .map(|store| store.set_diff_comment_state(id, state));
            if let Some(Err(e)) = result {
                self.store_failure(e);
            }
        }
        self.rebuild_marks();
    }
}

// PART2

/// The Git workspace owns the terminal, navigation and write permissions.
/// Reuse the reviewer's split layout, scrolling and selection without
/// starting another event loop or treating a static patch as a live file.
pub(crate) struct PatchView(Box<App>);

impl PatchView {
    pub fn new(options: crate::config::DiffConfig) -> Self {
        let loaded = Loaded {
            diff: Diff::parse(String::new()),
            title: "leaf git".into(),
            label: String::new(),
            key: String::new(),
            branch: None,
            request: Request {
                origin: diff::Origin::Working,
                repo: None,
                paths: Vec::new(),
            },
            github: None,
        };
        let options = Options {
            layout: options.layout.unwrap_or(Layout::Inline),
            wrap: options.wrap,
            auto_refresh: false,
            scrolloff: options.scrolloff,
            ..Options::default()
        };
        Self(Box::new(App::new(loaded, options)))
    }

    pub fn show(&mut self, diff: Diff, root: &Path, retain: bool) {
        let app = &mut self.0;
        if retain && app.loaded.diff.same_content(&diff) {
            return;
        }
        let cursor = if retain { app.cursor } else { 0 };
        app.loaded.request.repo = Some(diff::Repo {
            root: root.to_owned(),
            kind: diff::RepoKind::Git,
        });
        app.loaded.diff = diff;
        app.selection = None;
        app.visual = false;
        app.focus = None;
        app.highlight.clear();
        app.content_widths = None;
        app.wrapped = None;
        app.split = Split::new(&app.loaded.diff, app.layout, &HashSet::new());
        app.cursor = app.split.snap(cursor);
        if !retain {
            app.scroll = 0;
            app.free_scroll = false;
            app.left = 0;
        }
    }

    pub fn draw(&mut self, f: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        let app = &mut self.0;
        app.new_highlights = HIGHLIGHT_BUDGET;
        app.pending_highlight = false;
        app.prepare_rows(area);
        app.draw_rows(f, area);
    }

    pub fn move_line(&mut self, forward: bool) {
        self.0.move_cursor(forward);
    }
    pub fn page(&mut self, forward: bool, half: bool) {
        self.0.page(forward, half);
    }
    pub fn edge(&mut self, end: bool) {
        self.0.go_edge(end);
    }
    pub fn pan(&mut self, right: bool) {
        self.0.scroll_sideways(right);
    }
    pub fn select(&mut self) {
        self.0.toggle_selection();
    }
    pub fn selecting(&self) -> bool {
        self.0.visual
    }
    /// The theme's selection and cursor tints, so a list beside the patch
    /// highlights its rows in the same colors.
    pub fn tints(&self) -> (Color, Color) {
        (self.0.palette.focus, self.0.palette.cursor)
    }
    pub fn wrap(&mut self) {
        self.0.toggle_wrap();
    }
    pub fn layout(&mut self) {
        self.0.layout = self.0.layout.toggled();
        self.0.rebuild_split();
    }

    pub fn diff(&self) -> &Diff {
        &self.0.loaded.diff
    }

    /// The file under the cursor, as an index into the diff's files.
    pub fn file(&self) -> Option<usize> {
        let diff = &self.0.loaded.diff;
        diff.file_index(self.0.current_row()?)
    }

    pub fn hunk(&self) -> Option<(usize, usize)> {
        let diff = &self.0.loaded.diff;
        let row = diff.rows().get(self.0.current_row()?)?;
        let count = diff.file(row.file as usize)?.hunks.len();
        let index = row.hunk as usize;
        (index < count).then_some((index, count))
    }

    pub fn selected_rows(&self) -> std::collections::BTreeSet<usize> {
        let (start, end) = self.0.range();
        self.0
            .split
            .lines()
            .get(start..=end)
            .unwrap_or_default()
            .iter()
            .flat_map(|line| line.rows())
            .filter(|i| self.0.loaded.diff.rows()[*i].kind.is_content())
            .collect()
    }

    pub fn target(&self) -> Option<crate::review::CodeTarget> {
        let (first, last) = self.0.range();
        let (start, end) = self.0.split.comment_rows(first, last)?;
        let diff = &self.0.loaded.diff;
        let (from, to, anchor) = diff.comment_range(start, end)?;
        Some(crate::review::CodeTarget::Lines {
            anchor,
            hunk: diff.neighborhood(from, to, 8),
        })
    }

    pub fn edit(&self) -> Result<diffedit::Target, diffedit::EditFailed> {
        diffedit::Target::at(&self.0.loaded, self.0.current_row())
    }

    pub fn location(&self) -> Option<(u32, String)> {
        let diff = &self.0.loaded.diff;
        let at = self.0.current_row()?;
        let row = diff.rows().get(at)?;
        let hunk = diff.file(row.file as usize)?.hunks.get(row.hunk as usize)?;
        // A comparison and the live diff have different old sides. Locate
        // the nearest added line on the one side they do have in common.
        let added = (hunk.first..hunk.end)
            .filter(|&i| diff.rows()[i].kind == RowKind::Added)
            .min_by_key(|&i| i.abs_diff(at));
        let i = added.or_else(|| {
            (hunk.first..hunk.end)
                .filter(|&i| diff.rows()[i].new > 0)
                .min_by_key(|&i| i.abs_diff(at))
        })?;
        Some((diff.rows()[i].new, diff.content(i).to_owned()))
    }

    pub fn jump(&mut self, number: u32, content: &str) -> bool {
        let app = &mut self.0;
        let diff = &app.loaded.diff;
        if let Some(row) = diff
            .files()
            .first()
            .and_then(|file| diff.exact_row(file.path(), Side::New, number))
            && diff.content(row) == content
            && let Some(line) = app.split.line_for_row(row)
        {
            app.cursor = app.split.snap(line);
            app.follow_cursor();
            return true;
        }
        false
    }

    pub fn jump_hunk(&mut self, forward: bool) {
        self.0.jump_hunk(forward);
    }

    pub fn click(&mut self, y: u16) {
        let app = &mut self.0;
        let offset = y.saturating_sub(app.view.y) as usize;
        let pinned = usize::from(app.pinned_header().is_some());
        let screen = app.scroll + offset.saturating_sub(pinned);
        app.cursor = app.snap(app.logical_line(screen));
        app.free_scroll = true;
        app.clamp_cursor(false, false);
    }
}

/// Opens the reviewer on a loaded patch, and says how it was left.
pub fn run(loaded: Loaded, options: Options) -> io::Result<Leave> {
    open(loaded, options).map(|app| app.leave)
}

/// Opens the reviewer for a Margin round: on the overview of every file, with
/// `S` closing it and handing the review back.
pub fn review(loaded: Loaded, mut options: Options) -> io::Result<Outcome> {
    options.margin.sends = Sends::Return;
    options.margin.overview_first = true;
    open(loaded, options).map(|app| app.outcome.unwrap_or(Outcome::Closed))
}

fn setup_diff(title: &str) -> io::Result<()> {
    execute!(
        io::stdout(),
        EnableMouseCapture,
        EnableBracketedPaste,
        window_title(title)
    )?;
    crate::keyboard::enhance()?;
    // Lets Rex's command palette find this diff; Rex drops it if leaf dies.
    remote::announce(remote::Kind::Diff, title);
    Ok(())
}

fn open(loaded: Loaded, options: Options) -> io::Result<App> {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        previous(info);
    }));
    let mut terminal = ratatui::init();
    let setup = setup_diff(&loaded.title);
    let ribbons = options.ribbons;
    let mut app = App::new(loaded, options);
    let result = setup.and_then(|_| {
        if ribbons {
            app.ribbons = ribbons::Ribbons::probe();
        }
        app.event_loop(&mut terminal)
    });
    if let Some(mut ribbons) = app.ribbons.take() {
        // While the screen they are on is still up.
        let _ = ribbons.hide(&mut io::stdout());
    }
    crate::keyboard::restore();
    remote::withdraw(remote::Kind::Diff);
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    result.map(|()| app)
}

/// The text sent to an agent or posted as a comment: the file and line range,
/// the hunk around that range, then the comment.
fn payload(diff: &Diff, anchor: &Anchor, first: usize, last: usize, body: &str) -> String {
    let side = match anchor.side {
        Side::New => "new side",
        Side::Old => "old side",
    };
    let mut out = format!(
        "> {} {} ({side}). The diff includes the lines around that range:\n\n```diff\n{}\n```",
        anchor.file,
        anchor.range_label(),
        diff.neighborhood(first, last, 8)
    );
    let body = body.trim();
    if !body.is_empty() {
        out.push_str("\n\n");
        out.push_str(body);
    }
    out.push('\n');
    out
}

enum Edit {
    None,
    Save,
    Cancel,
    Agent,
    Github,
}

impl Composer {
    fn new(anchor: Anchor, first: usize, last: usize, purpose: Purpose) -> Self {
        Composer {
            text: Vec::new(),
            cursor: 0,
            anchor,
            first,
            last,
            purpose,
        }
    }

    fn from_comment(comment: &Comment, first: usize, last: usize) -> Self {
        let text: Vec<char> = comment.body.chars().collect();
        Composer {
            cursor: text.len(),
            text,
            anchor: comment.anchor.clone(),
            first,
            last,
            purpose: Purpose::Comment,
        }
    }

    fn text(&self) -> String {
        self.text.iter().collect()
    }

    fn body(&self) -> String {
        self.text().trim().to_owned()
    }

    fn insert(&mut self, text: &str) {
        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            self.text.insert(self.cursor, ch);
            self.cursor += 1;
        }
    }

    fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.len());
    }

    fn home(&mut self) {
        self.cursor = self
            .text
            .iter()
            .take(self.cursor)
            .rposition(|ch| *ch == '\n')
            .map_or(0, |at| at + 1);
    }

    fn end(&mut self) {
        self.cursor = self
            .text
            .iter()
            .skip(self.cursor)
            .position(|ch| *ch == '\n')
            .map_or(self.text.len(), |at| self.cursor + at);
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.text.remove(self.cursor);
        }
    }

    fn delete(&mut self) {
        if self.cursor < self.text.len() {
            self.text.remove(self.cursor);
        }
    }

    fn delete_word(&mut self) {
        let mut at = self.cursor;
        while at > 0 && self.text[at - 1].is_whitespace() {
            at -= 1;
        }
        while at > 0 && !self.text[at - 1].is_whitespace() {
            at -= 1;
        }
        self.text.drain(at..self.cursor);
        self.cursor = at;
    }

    /// The text split into visual lines of at most `width` columns, and the
    /// visual line holding the cursor.
    fn wrap(&self, width: usize) -> (Vec<(usize, usize)>, usize) {
        let width = width.max(1);
        let mut lines = Vec::new();
        let mut start = 0;
        let mut column = 0;
        for (at, ch) in self.text.iter().enumerate() {
            if *ch == '\n' {
                lines.push((start, at));
                start = at + 1;
                column = 0;
                continue;
            }
            let cells = ch.width().unwrap_or(0);
            if column + cells > width && at > start {
                lines.push((start, at));
                start = at;
                column = 0;
            }
            column += cells;
        }
        lines.push((start, self.text.len()));
        let cursor = lines
            .iter()
            .rposition(|(start, _)| *start <= self.cursor)
            .unwrap_or(0);
        (lines, cursor)
    }

    fn edit(&mut self, key: KeyEvent) -> Edit {
        if let Some(to) = textbox::jump(&self.text, self.cursor, &key) {
            self.cursor = to;
            return Edit::None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Enter => Edit::Agent,
                KeyCode::Char('g') => Edit::Github,
                KeyCode::Char('j') => {
                    self.insert("\n");
                    Edit::None
                }
                KeyCode::Char('w') => {
                    self.delete_word();
                    Edit::None
                }
                KeyCode::Char('u') => {
                    self.text.drain(..self.cursor);
                    self.cursor = 0;
                    Edit::None
                }
                _ => Edit::None,
            };
        }
        match key.code {
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.insert("\n");
                Edit::None
            }
            KeyCode::Enter => Edit::Save,
            KeyCode::Esc => Edit::Cancel,
            KeyCode::Backspace => {
                self.backspace();
                Edit::None
            }
            KeyCode::Delete => {
                self.delete();
                Edit::None
            }
            KeyCode::Left => {
                self.left();
                Edit::None
            }
            KeyCode::Right => {
                self.right();
                Edit::None
            }
            KeyCode::Up => {
                self.cursor = textbox::above(&self.text, self.cursor);
                Edit::None
            }
            KeyCode::Down => {
                self.cursor = textbox::below(&self.text, self.cursor);
                Edit::None
            }
            KeyCode::Home => {
                self.home();
                Edit::None
            }
            KeyCode::End => {
                self.end();
                Edit::None
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::SUPER) => {
                self.insert(&ch.to_string());
                Edit::None
            }
            KeyCode::Tab => {
                self.insert("  ");
                Edit::None
            }
            _ => Edit::None,
        }
    }
}

impl App {
    fn dialog_kind(&self) -> Option<DialogKind> {
        match &self.dialog {
            Dialog::None => None,
            dialog => Some(dialog.kind()),
        }
    }

    fn key(&mut self, key: KeyEvent) {
        // Before dialogs and the comment box, which would take it as typing.
        if key.code == remote::WAKE {
            self.rex_command = Some(String::new());
            return;
        }
        if let Some(mut line) = self.rex_command.take() {
            match key.code {
                KeyCode::Enter => self.obey_rex(remote::Command::parse(&line)),
                KeyCode::Esc => {}
                KeyCode::Char(c) if line.len() < remote::LONGEST => {
                    line.push(c);
                    self.rex_command = Some(line);
                }
                _ => self.rex_command = Some(line),
            }
            return;
        }
        if News::key(&mut self.news, key) {
            return;
        }
        if self.dialog_kind().is_some() {
            self.dialog_key(key);
            return;
        }
        if self.note_editor.is_some() {
            self.editor_key(key);
            return;
        }
        if self.composer.is_some() {
            self.composer_key(key);
            return;
        }
        if self.overview.is_some() {
            self.overview_key(key);
            return;
        }
        if self.outline.is_some() && self.outline_key(key) {
            return;
        }
        let done = self
            .keys
            .diff
            .actions(&key)
            .into_iter()
            .find(|action| self.perform(*action));
        // `q` quits on the second press; any other key between starts over.
        if done != Some(DiffAction::Quit) {
            self.quit_armed = false;
        }
    }

    /// Drops whatever is highlighted before it quits.
    fn escape(&mut self) {
        if self.visual {
            self.visual = false;
            self.selection = None;
        } else if self.selection.is_some() || self.focus.is_some() {
            self.selection = None;
            self.focus = None;
        } else if self.search.is_some() {
            self.search = None;
        } else {
            self.quit = true;
        }
    }

    /// Does what `action` asks, and says whether it did anything. One that
    /// can't act now lets the next action bound to the same key have it.
    fn perform(&mut self, action: DiffAction) -> bool {
        let tab = |leave| (self.tabs).then_some(leave);
        let leave = match action {
            DiffAction::TabSummary => tab(Leave::Summary),
            DiffAction::TabTimeline => tab(Leave::Timeline),
            DiffAction::TabComments => tab(Leave::Comments),
            DiffAction::TabChecks => tab(Leave::Checks),
            _ => None,
        };
        if let Some(leave) = leave {
            self.leave = leave;
            self.quit = true;
            return true;
        }
        match action {
            DiffAction::TabSummary
            | DiffAction::TabTimeline
            | DiffAction::TabComments
            | DiffAction::TabChecks => return false,
            DiffAction::Quit => self.ask_quit(),
            DiffAction::QuitNow => self.quit = true,
            DiffAction::Escape => self.escape(),
            DiffAction::FileNote => self.edit_file_note(None),
            DiffAction::GlobalNote => self.edit_global_note(),
            DiffAction::Viewed => self.toggle_viewed(None),
            DiffAction::SendReview => self.open_verdict(),
            DiffAction::Overview => self.show_overview(),
            DiffAction::Down => self.move_cursor(true),
            DiffAction::Up => self.move_cursor(false),
            DiffAction::HalfPageDown => self.page(true, true),
            DiffAction::HalfPageUp => self.page(false, true),
            DiffAction::PageDown => self.page(true, false),
            DiffAction::PageUp => self.page(false, false),
            DiffAction::First => self.go_edge(false),
            DiffAction::Last => self.go_edge(true),
            DiffAction::Find => self.dialog = Dialog::Find(TextBox::default()),
            DiffAction::NextMatch => return self.next_match(true),
            DiffAction::PreviousMatch => return self.next_match(false),
            DiffAction::NextFile => self.next_file(true),
            DiffAction::PreviousFile => self.next_file(false),
            DiffAction::NextHunk => self.jump_hunk(true),
            DiffAction::PreviousHunk => self.jump_hunk(false),
            DiffAction::Files => self.show_files(),
            DiffAction::Outline => self.toggle_outline(OutlineForm::Sidebar),
            DiffAction::OutlineWindow => self.toggle_outline(OutlineForm::Window),
            DiffAction::Select => self.toggle_selection(),
            DiffAction::Edit => self.edit_line(),
            DiffAction::Comment => self.compose(Purpose::Comment),
            DiffAction::Ask => match crate::Feature::Agents.require() {
                Ok(()) => self.compose(Purpose::Ask),
                Err(why) => self.fail(why),
            },
            DiffAction::Comments => self.show_comments(),
            DiffAction::Copy => self.copy_payload(false),
            DiffAction::CopyAll => self.copy_payload(true),
            DiffAction::OtherSide => self.other_side(),
            DiffAction::Layout => self.toggle_layout(),
            DiffAction::Wrap => self.toggle_wrap(),
            DiffAction::Reload => self.reload(),
            DiffAction::Fold => self.fold_current(true),
            DiffAction::Unfold => self.fold_current(false),
            DiffAction::ScrollLeft => self.scroll_sideways(false),
            DiffAction::ScrollRight => self.scroll_sideways(true),
            DiffAction::ScrollReset => {
                if !self.wrap {
                    self.left = 0;
                }
            }
            DiffAction::Help => self.dialog = Dialog::Help,
        }
        true
    }

    fn composer_key(&mut self, key: KeyEvent) {
        let (action, purpose) = match &mut self.composer {
            Some(composer) => (composer.edit(key), composer.purpose),
            None => (Edit::None, Purpose::Comment),
        };
        match action {
            Edit::None => {}
            Edit::Save if purpose == Purpose::Ask => self.send_to_agent(),
            Edit::Save => self.save_comment(),
            Edit::Cancel => self.cancel_composer(),
            Edit::Agent => self.send_to_agent(),
            Edit::Github => self.ask_github(),
        }
    }

    fn dialog_key(&mut self, key: KeyEvent) {
        match self.dialog_kind() {
            Some(DialogKind::Comments) => self.comments_key(key),
            Some(DialogKind::Files) => self.files_key(key),
            Some(DialogKind::Find) => self.find_key(key),
            Some(DialogKind::Confirm) => self.confirm_key(key),
            // Every key is the window's.
            Some(DialogKind::Outline) => {
                self.outline_key(key);
            }
            Some(DialogKind::Loading) => {}
            Some(DialogKind::Verdict) => self.verdict_key(key),
            Some(DialogKind::Help | DialogKind::Error) | None => {
                let closes = self.keys.diff.actions(&key).into_iter().any(|action| {
                    matches!(
                        action,
                        DiffAction::Quit | DiffAction::Help | DiffAction::Escape
                    )
                });
                if closes || key.code == KeyCode::Enter {
                    self.dialog = Dialog::None;
                }
            }
        }
    }

    fn selected_comment(&self) -> Option<(usize, Comment)> {
        match &self.dialog {
            Dialog::Comments { selected } => self
                .comments
                .get(*selected)
                .map(|saved| (*selected, saved.comment.clone())),
            _ => None,
        }
    }

    fn comments_key(&mut self, key: KeyEvent) {
        let Some(action) = self.keys.diff_comments.actions(&key).first().copied() else {
            return;
        };
        match action {
            CommentsAction::Close => self.dialog = Dialog::None,
            CommentsAction::Down => {
                let last = self.comments.len().saturating_sub(1);
                if let Dialog::Comments { selected } = &mut self.dialog {
                    *selected = (*selected + 1).min(last);
                }
            }
            CommentsAction::Up => {
                if let Dialog::Comments { selected } = &mut self.dialog {
                    *selected = selected.saturating_sub(1);
                }
            }
            CommentsAction::Jump => {
                if let Some((_, comment)) = self.selected_comment() {
                    let anchor = comment.anchor;
                    self.dialog = Dialog::None;
                    self.jump_to(&anchor);
                }
            }
            CommentsAction::Delete => {
                if let Some((index, _)) = self.selected_comment() {
                    self.remove(index);
                    self.toast("Comment deleted");
                    if self.comments.is_empty() {
                        self.dialog = Dialog::None;
                    } else if let Dialog::Comments { selected } = &mut self.dialog {
                        *selected = (*selected).min(self.comments.len() - 1);
                    }
                }
            }
            CommentsAction::Github => {
                if let Some((index, comment)) = self.selected_comment() {
                    self.dialog = Dialog::None;
                    self.comment_to_github(&comment, Some(index));
                }
            }
            CommentsAction::Agent => {
                if let Some((index, comment)) = self.selected_comment() {
                    self.dialog = Dialog::None;
                    self.comment_to_agent(&comment, Some(index));
                }
            }
            CommentsAction::Copy => {
                if let Some((_, comment)) = self.selected_comment() {
                    let text = self.anchor_payload(&comment.anchor, &comment.body);
                    self.copy = Some(text);
                    self.toast("Comment copied");
                }
            }
        }
    }

    fn confirm_key(&mut self, key: KeyEvent) {
        match self.keys.confirm_post.actions(&key).first() {
            Some(ConfirmAction::Yes) => self.start_post(),
            Some(ConfirmAction::No) => {
                if let Dialog::Confirm(confirm) = std::mem::replace(&mut self.dialog, Dialog::None)
                {
                    self.composer = Some(confirm.composer);
                }
            }
            _ => {}
        }
    }

    fn mouse(&mut self, mouse: MouseEvent) {
        if News::mouse(&mut self.news, mouse)
            || self.dialog_kind().is_some()
            || self.composer.is_some()
        {
            if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
                self.drag_origin = None;
            }
            return;
        }
        let beside = match self.form() {
            Some(OutlineForm::Sidebar) => self.view.x,
            _ => 0,
        };
        if let Some(open) = self.outline.as_mut() {
            let (taken, width) = open.edge_mouse(mouse.kind, mouse.column, beside);
            if let Some(width) = width {
                self.outline_columns = width;
            }
            if taken {
                return;
            }
        }
        // A click or a scroll on the sidebar moves the outline.
        if self.form() == Some(OutlineForm::Sidebar)
            && mouse.column < self.view.x
            && mouse.row >= self.view.y
            && mouse.row < self.view.y + self.view.height
        {
            let rows = self.view.height.saturating_sub(2);
            let (taken, node) = self
                .outline
                .as_mut()
                .map(|open| {
                    open.panel_mouse(mouse.kind, mouse.row.saturating_sub(self.view.y), rows)
                })
                .unwrap_or((false, None));
            if let Some(node) = node {
                self.outline_go(node);
                // The next queued event must not step from the stale selection.
                if let Some(open) = self.outline.as_mut() {
                    open.follows(Some(node));
                }
            }
            if taken {
                return;
            }
        }
        match self.form() {
            // A release is let through, so a drag begun in the diff still ends.
            Some(OutlineForm::Sidebar)
                if mouse.column < self.view.x
                    && !matches!(
                        mouse.kind,
                        MouseEventKind::ScrollDown
                            | MouseEventKind::ScrollUp
                            | MouseEventKind::Up(_)
                    ) =>
            {
                return;
            }
            _ => {}
        }
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight
        ) {
            if self.overview.is_none() && self.note_editor.is_none() && self.rex_command.is_none() {
                self.scroll_sideways(mouse.kind == MouseEventKind::ScrollRight);
            }
            return;
        }
        let (top, height, scroll) = (self.view.y, self.view.height, self.scroll);
        let pinned = self.pinned_header();
        let offset = u16::from(pinned.is_some());
        let row_at = |y: u16, side: Option<Side>| -> Option<usize> {
            let inside = y.checked_sub(top)?;
            if inside >= height {
                return None;
            }
            if inside < offset {
                return pinned;
            }
            let screen = scroll + (inside - offset) as usize;
            match &self.stagger {
                // Each pane has its own line on a row, or none.
                Some(layout) => layout.lookup(screen, side?),
                None => Some(self.logical_line(screen)),
            }
        };
        let diff_hidden =
            self.overview.is_some() || self.note_editor.is_some() || self.rex_command.is_some();
        match mouse.kind {
            MouseEventKind::ScrollDown => self.scroll_vertical(true, WHEEL_ROWS),
            MouseEventKind::ScrollUp => self.scroll_vertical(false, WHEEL_ROWS),
            MouseEventKind::Down(MouseButton::Left) if !diff_hidden => {
                let side = self.drag_side(mouse.column);
                if let Some(row) = row_at(mouse.row, side)
                    && row < self.split.lines().len()
                {
                    let row = self.snap(row);
                    self.visual = false;
                    self.focus = None;
                    self.cursor = row;
                    self.cursor_side = side.unwrap_or(self.cursor_side);
                    self.free_scroll = true;
                    self.selection = None;
                    self.drag_origin = Some((row, side));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if !diff_hidden => {
                if let Some((origin, side)) = self.drag_origin {
                    let row = row_at(mouse.row, side).filter(|row| *row < self.split.lines().len());
                    if let Some(row) = row {
                        self.selection = Some(origin);
                        self.selection_side = side;
                        self.cursor = self.snap(row);
                    }
                    // A staggered pane can be blank on the row at the edge
                    // of the view. The drag scrolls on there, to the lines
                    // its pane has past the blank rows.
                    let blank = self.stagger.is_some() && (top..top + height).contains(&mouse.row);
                    if row.is_some() || blank {
                        self.drag_edge(mouse.row);
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let drag = self.drag_origin.take();
                if !diff_hidden
                    && let Some((_, side)) = drag
                    && self.selection.is_some()
                    && let Some((text, count)) = self.selected_lines_text(side)
                {
                    self.copy = Some(text);
                    self.toast(match count {
                        1 => "Copied 1 line".to_owned(),
                        n => format!("Copied {n} lines"),
                    });
                }
            }
            _ => {}
        }
    }

    fn drag_side(&self, column: u16) -> Option<Side> {
        if self.layout == Layout::Inline {
            return None;
        }
        let (left, _) = self.layout.pane_widths(self.text_width());
        if column < self.view.x.saturating_add(left) {
            Some(Side::Old)
        } else {
            Some(Side::New)
        }
    }

    /// Plain text of the dragged lines, ready for the clipboard. In
    /// side-by-side mode, sticks to the pane where the drag started.
    fn selected_lines_text(&self, side: Option<Side>) -> Option<(String, usize)> {
        let (start, end) = self.range();
        let diff = &self.loaded.diff;
        let lines = self.split.lines();
        let end = end.min(lines.len().saturating_sub(1));
        if start > end {
            return None;
        }
        let pick = |line: SplitRow| match side {
            Some(Side::Old) => line.left.get().or(line.band.get()),
            Some(Side::New) => line.right.get().or(line.band.get()),
            None => line.focus_row(),
        };
        let mut content = Vec::new();
        let mut fallback = Vec::new();
        for &split_line in &lines[start..=end] {
            let Some(index) = pick(split_line) else {
                continue;
            };
            let Some(row) = diff.rows().get(index) else {
                continue;
            };
            if row.kind.is_content() {
                content.push(diff.content(index));
            } else if row.kind == RowKind::File {
                if let Some(file) = diff.files().get(row.file as usize) {
                    fallback.push(file.path());
                }
            } else {
                let text = diff.row_text(index);
                if !text.is_empty() {
                    fallback.push(text);
                }
            }
        }
        let chosen = if content.is_empty() {
            fallback
        } else {
            content
        };
        if chosen.is_empty() {
            return None;
        }
        let count = chosen.len();
        Some((chosen.join("\n"), count))
    }

    fn max_left(&mut self) -> usize {
        let diff = &self.loaded.diff;
        let (old, new) = *self.content_widths.get_or_insert_with(|| {
            let (mut old, mut new) = (0, 0);
            for (i, row) in diff
                .rows()
                .iter()
                .enumerate()
                .filter(|(_, row)| row.kind.is_content())
            {
                let width = cells(diff.content(i));
                if row.kind != RowKind::Added {
                    old = old.max(width);
                }
                if row.kind != RowKind::Removed {
                    new = new.max(width);
                }
            }
            (old, new)
        });
        let (left, right) = self.layout.pane_widths(self.text_width());
        let gutter = self.layout.gutter(self.number_width());
        let overflow = |width: usize, pane: u16| match (pane as usize).saturating_sub(gutter) {
            0 => 0,
            room => width.saturating_sub(room),
        };
        overflow(old, left).max(overflow(new, right))
    }

    fn scroll_sideways(&mut self, right: bool) {
        if self.wrap {
            return;
        }
        self.left = if right {
            self.left.saturating_add(4).min(self.max_left())
        } else {
            self.left.saturating_sub(4)
        };
    }

    fn scroll_vertical(&mut self, forward: bool, rows: usize) {
        self.clear_selection_on_move();
        self.free_scroll = true;
        let cursor = self.screen_cursor();
        let before = self.scroll;
        self.scroll = if forward {
            (before + rows).min(self.max_scroll())
        } else {
            before.saturating_sub(rows)
        };
        let room = self.screen_room(self.scroll).max(1);
        let margin = self.scrolloff.min(room.saturating_sub(1) / 2);
        let mut target = cursor.saturating_add(self.scroll).saturating_sub(before);
        if forward && self.scroll > before {
            target = target.max(self.scroll + margin);
        } else if !forward && self.scroll < before {
            target = target.min(self.scroll + room.saturating_sub(1 + margin));
        }
        let (line, side) = self.line_at(target);
        self.cursor_side = side;
        self.cursor = self.split.snap_toward(line, forward);
        let scrolled = self.scroll;
        self.clamp_cursor(false, true);
        self.scroll = if forward {
            self.scroll.max(scrolled)
        } else {
            self.scroll.min(scrolled)
        };
    }

    /// Scrolls when a drag reaches past the top or bottom of the view.
    fn drag_edge(&mut self, y: u16) {
        let bottom = self.view.y + self.view.height.saturating_sub(1);
        if y <= self.view.y {
            self.scroll = self.scroll.saturating_sub(1);
        } else if y >= bottom {
            self.scroll = (self.scroll + 1).min(self.max_scroll());
        }
    }

    fn paste(&mut self, text: &str) {
        if let Dialog::Find(query) = &mut self.dialog {
            query.insert_line(text);
            return;
        }
        if let Dialog::Files { selected, query } = &mut self.dialog {
            query.insert_line(text);
            *selected = 0;
            return;
        }
        if let Some(editor) = &mut self.note_editor {
            editor.text.insert(text);
            return;
        }
        if let Some(composer) = &mut self.composer {
            composer.insert(text);
        }
    }

    /// The screen rows `line` takes in pane `side`. Only staggered panes
    /// have a line on different rows.
    fn span(&self, line: usize, side: Side) -> std::ops::Range<usize> {
        match &self.stagger {
            Some(layout) => layout.span(line, side),
            None => self.screen_line(line)..self.screen_line(line + 1),
        }
    }

    /// The first screen row of `line`, in the cursor's pane when the panes
    /// are staggered.
    fn screen_line(&self, line: usize) -> usize {
        match (&self.stagger, &self.wrapped) {
            (Some(layout), _) => layout.span(line, self.cursor_side).start,
            (None, Some(wrap)) => wrap.screen_line(line),
            (None, None) => line,
        }
    }

    /// The line on a screen row and the pane it is in. Staggered panes can
    /// show two lines there: the cursor's pane goes first.
    fn line_at(&self, screen: usize) -> (usize, Side) {
        match (&self.stagger, &self.wrapped) {
            (Some(layout), _) => layout.at(screen, self.cursor_side),
            (None, Some(wrap)) => (wrap.logical_line(screen), self.cursor_side),
            (None, None) => (screen, self.cursor_side),
        }
    }

    fn logical_line(&self, screen: usize) -> usize {
        self.line_at(screen).0
    }

    /// A cursor on a line taller than the viewport follows its visible part.
    fn screen_cursor(&self) -> usize {
        let rows = self.span(self.cursor, self.cursor_side);
        rows.start.max(self.scroll.min(rows.end.saturating_sub(1)))
    }

    fn screen_len(&self) -> usize {
        self.screen_line(self.split.lines().len())
    }

    fn screen_room(&self, top: usize) -> usize {
        (self.view.height as usize)
            .saturating_sub(usize::from(self.pinned_header_at(top).is_some()))
    }

    /// Scroll far enough to show `end - 1`, including room for a pinned name.
    fn bottom_aligned(&self, end: usize) -> usize {
        let top = end.saturating_sub(self.view.height as usize);
        top + usize::from(self.pinned_header_at(top).is_some())
    }

    fn max_scroll(&self) -> usize {
        self.bottom_aligned(self.screen_len())
    }

    /// The diff row the cursor is anchored to.
    fn current_row(&self) -> Option<usize> {
        let line = self.split.lines().get(self.cursor)?;
        if let Some((row, _)) = self.search.as_ref().and_then(Search::selected)
            && line.rows().any(|r| r == row)
        {
            return Some(row);
        }
        line.focus_row()
    }

    fn current_file(&self) -> Option<usize> {
        self.current_row()
            .and_then(|row| self.loaded.diff.file_index(row))
    }

    fn snap(&self, line: usize) -> usize {
        self.split.snap(line)
    }

    /// A retained selection ends when the reader moves on; in visual mode the
    /// selection stays and the movement extends it.
    fn clear_selection_on_move(&mut self) {
        self.focus = None;
        if !self.visual {
            self.selection = None;
        }
    }

    fn move_cursor(&mut self, forward: bool) {
        self.clear_selection_on_move();
        if let Some(next) = self.split.next_content(self.cursor, forward) {
            self.cursor = next;
        }
        self.follow_cursor();
    }

    fn page(&mut self, forward: bool, half: bool) {
        let step = self.screen_room(self.scroll).max(1);
        let step = if half {
            (step / 2).max(1)
        } else {
            step.saturating_sub(1).max(1)
        };
        // Lines of differing heights, or panes on differing rows: go by rows.
        if self.wrap || self.stagger.is_some() {
            self.scroll_vertical(forward, step);
            return;
        }
        self.clear_selection_on_move();
        let last = self.split.lines().len().saturating_sub(1);
        let target = if forward {
            (self.cursor + step).min(last)
        } else {
            self.cursor.saturating_sub(step)
        };
        self.cursor = self.split.snap_toward(target, forward);
        self.follow_cursor();
    }

    fn go_edge(&mut self, end: bool) {
        self.clear_selection_on_move();
        self.cursor = if end {
            self.split.last_content()
        } else {
            self.split.first_content()
        }
        .unwrap_or(0);
        if self.wrap || self.stagger.is_some() {
            self.scroll = if end { self.max_scroll() } else { 0 };
        }
        if end && let Some(layout) = &self.stagger {
            // The two sides of the last line can end rows apart. The end of
            // the diff is where the lower one does.
            let old = layout.span(self.cursor, Side::Old);
            let new = layout.span(self.cursor, Side::New);
            self.cursor_side = if old.end > new.end {
                Side::Old
            } else {
                Side::New
            };
        }
        self.follow_cursor();
    }

    fn next_file(&mut self, forward: bool) {
        self.clear_selection_on_move();
        let diff = &self.loaded.diff;
        if diff.files().is_empty() {
            return;
        }
        let current = self.current_file().unwrap_or(0);
        // Reviewing, the files come round through the overview.
        let last = diff.files().len() - 1;
        if self.sends == Sends::Return
            && ((forward && current == last) || (!forward && current == 0))
        {
            return self.show_overview();
        }
        let index = if forward {
            (current + 1) % diff.files().len()
        } else {
            (current + diff.files().len() - 1) % diff.files().len()
        };
        let count = diff.files().len();
        self.jump_file(index);
        self.toast(format!("{} of {count}", index + 1));
    }

    fn jump_hunk(&mut self, forward: bool) {
        self.clear_selection_on_move();
        let diff = &self.loaded.diff;
        let files = diff.files();
        if files.is_empty() {
            return;
        }
        let rows = diff.rows();
        let current = self.current_row().map(|r| rows[r]).map(|r| {
            (
                r.file as usize,
                (r.hunk != u32::MAX).then_some(r.hunk as usize),
            )
        });
        let start_file = current.map_or(0, |(fi, _)| fi).min(files.len() - 1);
        let hunk_line = |hunk: &diff::Hunk| -> Option<usize> {
            let line = (hunk.first..hunk.end)
                .filter(|&r| matches!(rows[r].kind, RowKind::Added | RowKind::Removed))
                .filter_map(|r| self.split.line_for_row(r))
                .min()
                .or_else(|| self.split.line_for_row(hunk.first))?;
            Some(self.split.snap(line))
        };
        let target = if forward {
            files[start_file..]
                .iter()
                .enumerate()
                .filter(|(_, file)| !self.folded.contains(file.path()))
                .find_map(|(offset, file)| {
                    let fi = start_file + offset;
                    let from = match current {
                        Some((cfi, Some(chi))) if cfi == fi => chi + 1,
                        _ => 0,
                    };
                    file.hunks
                        .get(from..)?
                        .iter()
                        .filter_map(hunk_line)
                        .find(|&line| line > self.cursor)
                })
        } else {
            files[..=start_file]
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, file)| !self.folded.contains(file.path()))
                .find_map(|(fi, file)| {
                    let end = match current {
                        Some((cfi, Some(chi))) if cfi == fi => chi,
                        _ => file.hunks.len(),
                    };
                    file.hunks
                        .get(..end)?
                        .iter()
                        .rev()
                        .filter_map(hunk_line)
                        .find(|&line| line < self.cursor)
                })
        };
        if let Some(line) = target {
            self.cursor = line;
            self.follow_cursor();
        }
    }

    fn jump_file(&mut self, index: usize) {
        let line = self
            .loaded
            .diff
            .first_content(index)
            .and_then(|row| self.split.line_for_row(row));
        if let Some(line) = line {
            self.visual = false;
            self.selection = None;
            self.focus = None;
            self.cursor = line;
            self.follow_cursor();
        }
    }

    /// Jumps to file `index`, opening it when it's folded.
    fn open_file(&mut self, index: usize) {
        self.set_folded(index, false);
        self.jump_file(index);
    }

    fn find_key(&mut self, key: KeyEvent) {
        let Dialog::Find(query) = &mut self.dialog else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.dialog = Dialog::None,
            KeyCode::Enter => {
                let text = std::mem::take(query).text();
                self.dialog = Dialog::None;
                self.toast = None;
                if text.is_empty() {
                    self.search = None;
                    return;
                }
                let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(&text))
                    .case_insensitive(true)
                    .build()
                else {
                    self.fail("Search text is too long. Try a shorter phrase.");
                    return;
                };
                let mut search = Search {
                    text,
                    pattern,
                    rows: Vec::new(),
                    current: None,
                    total: 0,
                };
                search.index(&self.loaded.diff, &self.split);
                self.search = Some(search);
                self.next_match(true);
            }
            _ => {
                query.line_key(&key);
            }
        }
    }

    fn next_match(&mut self, forward: bool) -> bool {
        let Some(search) = &mut self.search else {
            return false;
        };
        search.step(&self.split, self.cursor, forward);
        let Some((row, _)) = search.selected() else {
            return true;
        };
        if self.split.lines()[self.split.by_row[row].line as usize].folded {
            // Unfolding can reorder the two sides. Keep the match number in display order.
            let target = search.current.take();
            self.set_folded(self.loaded.diff.rows()[row].file as usize, false);
            if let Some(search) = &mut self.search {
                search.current = target;
            }
        }
        self.clear_selection_on_move();
        self.reveal_match();
        true
    }

    fn reveal_match(&mut self) {
        let Some(search) = &self.search else {
            return;
        };
        let Some((row, occurrence)) = search.selected() else {
            return;
        };
        let diff = &self.loaded.diff;
        let text = diff.content(row);
        let Some(hit) = search.pattern.find_iter(text).nth(occurrence) else {
            return;
        };
        let (start, end) = (hit.start(), hit.end());
        let side = if diff.rows()[row].kind == RowKind::Removed {
            Side::Old
        } else {
            Side::New
        };
        self.cursor = self.split.by_row[row].line as usize;
        self.cursor_side = side;
        let mut screen = self.screen_line(self.cursor);
        if let Some(wrap) = &self.wrapped {
            screen += wrap
                .line_breaks(self.cursor, side)
                .partition_point(|at| at.byte <= start);
        } else {
            let (old, new) = self.layout.pane_widths(self.text_width());
            let pane = if side == Side::Old { old } else { new };
            let room = (pane as usize).saturating_sub(self.layout.gutter(self.number_width()));
            let right = cells(&text[..end]);
            if self.left > 0 || right > room {
                let left = cells(&text[..start]);
                if left < self.left || right > self.left + room {
                    self.left = right.saturating_sub(room).min(left);
                }
            }
        }
        self.scroll = screen
            .saturating_sub(self.view.height as usize / 2)
            .min(self.max_scroll());
        self.free_scroll = true;
    }

    fn show_files(&mut self) {
        if self.loaded.diff.files().is_empty() {
            self.toast("This diff has no files");
            return;
        }
        let selected = self.current_file().unwrap_or(0);
        self.dialog = Dialog::Files {
            selected,
            query: TextBox::default(),
        };
    }

    /// The files the picker lists, in diff order, filtered by the search bar.
    fn picker_files(&self) -> Vec<usize> {
        match &self.dialog {
            Dialog::Files { query, .. } => filtered_files(&self.loaded.diff, &query.text()),
            _ => Vec::new(),
        }
    }

    fn files_key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            // A search is the closest thing to dismiss, so Escape empties it first.
            KeyCode::Esc => {
                if self.files_searching() {
                    let keep = self
                        .picker_files()
                        .get(self.pick_selected())
                        .copied()
                        .unwrap_or(0);
                    if let Dialog::Files { selected, query } = &mut self.dialog {
                        query.clear();
                        *selected = keep;
                    }
                } else {
                    self.dialog = Dialog::None;
                }
            }
            KeyCode::Down => self.pick_move(1),
            KeyCode::Up => self.pick_move(-1),
            KeyCode::Char('n') if control => self.pick_move(1),
            KeyCode::Char('p') if control => self.pick_move(-1),
            KeyCode::Home => self.pick_to(0),
            KeyCode::End => self.pick_to(usize::MAX),
            KeyCode::Enter => {
                let files = self.picker_files();
                if let Some(&index) = files.get(self.pick_selected()) {
                    self.dialog = Dialog::None;
                    self.open_file(index);
                }
            }
            // `home` and `end` already go to the first and last file, so the
            // query's cursor moves with `ctrl+a` and `ctrl+e`.
            _ => {
                if let Dialog::Files { selected, query } = &mut self.dialog
                    && query.line_key(&key)
                {
                    *selected = 0;
                }
            }
        }
    }

    fn pick_selected(&self) -> usize {
        match &self.dialog {
            Dialog::Files { selected, .. } => *selected,
            _ => 0,
        }
    }

    /// Whether the file picker has a search worth clearing.
    fn files_searching(&self) -> bool {
        match &self.dialog {
            Dialog::Files { query, .. } => !query.is_empty(),
            _ => false,
        }
    }

    fn pick_move(&mut self, delta: isize) {
        let last = self.picker_files().len().saturating_sub(1);
        let selected = self.pick_selected();
        let next = if delta < 0 {
            selected.saturating_sub(delta.unsigned_abs())
        } else {
            (selected + delta as usize).min(last)
        };
        self.pick_to(next);
    }

    fn pick_to(&mut self, index: usize) {
        let last = self.picker_files().len().saturating_sub(1);
        if let Dialog::Files { selected, .. } = &mut self.dialog {
            *selected = index.min(last);
        }
    }

    fn follow_cursor(&mut self) {
        self.free_scroll = false;
        self.clamp_cursor(true, true);
    }

    fn clamp_cursor(&mut self, whole: bool, with_margin: bool) {
        // On a line only the other pane has, the cursor goes there, and it
        // stays there on the lines after it. Going back for each line both
        // panes have would take the view back and forth through a change
        // whose sides are rows apart.
        if let Some(layout) = &self.stagger {
            self.cursor_side = layout.pane(self.cursor, self.cursor_side);
        }
        if self.view.height == 0 {
            return;
        }
        let rows = self.span(self.cursor, self.cursor_side);
        let first = rows.start;
        let last = rows.end.saturating_sub(1);
        let room = self.screen_room(self.scroll).max(1);
        let span = last.saturating_sub(first) + 1;
        let fits = whole && span <= room;
        let margin = if !with_margin {
            0
        } else {
            self.scrolloff.min((room - if fits { span } else { 1 }) / 2)
        };
        let top = if fits { first } else { last };
        let bottom = if fits { last } else { first };
        if top < self.scroll + margin || (!self.wrap && fits && margin == 0 && first == self.scroll)
        {
            self.scroll = if fits {
                let target = first.saturating_sub(margin);
                let heading = self.screen_line(self.heading_start(self.cursor));
                let heading_room = self.screen_room(heading);
                let heading_margin = self.scrolloff.min(heading_room.saturating_sub(span) / 2);
                if last + heading_margin < heading + heading_room {
                    heading.min(target)
                } else {
                    target
                }
            } else {
                last.saturating_sub(margin)
            };
        } else if bottom + margin >= self.scroll + room {
            self.scroll = self.bottom_aligned(bottom + 1 + margin);
        }
        self.scroll = self.scroll.min(self.max_scroll());
    }

    /// The file header pinned above the lines that are on screen, when the
    /// file it belongs to is scrolled under its own name.
    fn pinned_header(&self) -> Option<usize> {
        self.pinned_header_at(self.scroll)
    }

    fn pinned_header_at(&self, screen: usize) -> Option<usize> {
        if screen == 0 || self.view.height <= 1 {
            return None;
        }
        let lines = self.split.lines();
        let top = self.logical_line(screen).min(lines.len().saturating_sub(1));
        let diff = &self.loaded.diff;
        let row = lines.get(top)?.focus_row()?;
        let file = diff.file(diff.file_index(row)?)?;
        let header = self.split.line_for_row(file.header_row)?;
        (header < top).then_some(header)
    }

    /// The line a scroll can stop at when bringing `line` to the top: the
    /// line itself, plus the file and hunk headings directly above it.
    fn heading_start(&self, line: usize) -> usize {
        let diff = &self.loaded.diff;
        let lines = self.split.lines();
        // A file's own name is as far up as its headings go: above it is another file.
        let is_file = |at: usize| {
            lines.get(at).is_some_and(|line| {
                line.band
                    .is_some_and(|row| diff.rows()[row].kind == RowKind::File)
            })
        };
        let mut top = line;
        while top > 0
            && !is_file(top)
            && self
                .split
                .lines()
                .get(top - 1)
                .is_some_and(|line| !line.is_content() && !line.folded)
        {
            top -= 1;
        }
        top
    }

    /// Keeps a whole highlighted range on screen, not only its cursor.
    fn follow_focus(&mut self, first: usize, last: usize) {
        let rows = match &self.stagger {
            Some(layout) => layout.extent(first, last),
            None => self.screen_line(first)..self.screen_line(last + 1),
        };
        let (first, end) = (rows.start, rows.end);
        let height = self.screen_room(first);
        if height == 0 {
            return;
        }
        if end > first + height || first < self.scroll {
            self.scroll = first;
        } else if end > self.scroll + self.screen_room(self.scroll) {
            self.scroll = self.bottom_aligned(end);
        }
        self.scroll = self.scroll.min(self.max_scroll());
    }

    /// Switches between split and inline, keeping the cursor, selection and
    /// focused comment on the same diff rows.
    fn toggle_layout(&mut self) {
        self.layout = self.layout.toggled();
        // Remembered, so the next diff opens the same way.
        match self
            .store
            .as_ref()
            .map(|store| store.save_diff_layout(self.layout))
        {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                *self.failure.borrow_mut() = Some(e.to_string());
                self.toast = Some(Toast::error(format!(
                    "This layout lasts only until you quit: {e}"
                )));
            }
            None => {
                self.toast = Some(Toast::error(
                    "This layout lasts only until you quit: leaf's settings store couldn't be opened.",
                ));
            }
        }
        self.rebuild_split();
    }

    fn toggle_wrap(&mut self) {
        self.wrap = !self.wrap;
        self.free_scroll = false;
        self.update_wrap();
        let on_match = self
            .search
            .as_ref()
            .and_then(Search::selected)
            .is_some_and(|(row, _)| Some(row) == self.current_row());
        match self.focus {
            Some((first, last)) => self.follow_focus(first, last),
            None if on_match && self.split.lines()[self.cursor].is_content() => self.reveal_match(),
            None => self.follow_cursor(),
        }
        self.toast(if self.wrap {
            "Word wrap on"
        } else {
            "Word wrap off"
        });
    }

    /// The code the top of the screen shows partway down `line` in pane
    /// `side`: the pane and the column that row starts at. `None` on the
    /// line's first row, or when the top of the screen is another line.
    fn fragment_anchor(&self, line: usize, side: Side) -> Option<(Side, usize)> {
        let wrap = self.wrapped.as_ref()?;
        let rows = self.span(line, side);
        let part = rows
            .contains(&self.scroll)
            .then(|| self.scroll - rows.start)?;
        let Some(layout) = &self.stagger else {
            return wrap.fragment_column(line, part);
        };
        // Staggered, the rows are those of one pane.
        let side = layout.pane(line, side);
        let at = wrap.line_breaks(line, side).get(part.checked_sub(1)?)?;
        Some((side, at.display_column()))
    }

    /// Lays the screen rows out again when they are out of date: wrapped
    /// lines for the current width, and staggered panes beside ribbons.
    /// The line at the top of the screen stays there.
    fn update_wrap(&mut self) {
        let width = self.text_width();
        let stagger = self.graphical();
        let rewrap =
            self.wrap && width != 0 && self.wrapped.as_ref().is_none_or(|wrap| wrap.width != width);
        let unwrap = !self.wrap && self.wrapped.is_some();
        if !rewrap && !unwrap && stagger == self.stagger.is_some() {
            return;
        }
        let (line, side) = self.line_at(self.scroll);
        // Anchor the top to the same code on resize, not to a fragment number
        // that now starts at a different column.
        let anchor = self.fragment_anchor(line, side);
        if unwrap {
            self.wrapped = None;
        } else if rewrap {
            let mut wrap = self.wrapped.take().unwrap_or_default();
            wrap.reflow(
                &self.loaded.diff,
                &self.split,
                self.layout,
                width,
                self.number_width(),
            );
            self.wrapped = Some(wrap);
        }
        self.stagger =
            stagger.then(|| ribbon_layout::RibbonLayout::new(&self.split, self.wrapped.as_ref()));
        let (side, part) = match self.wrapped.as_ref().zip(anchor) {
            Some((wrap, anchor)) => (anchor.0, wrap.fragment_for(line, anchor)),
            None => (side, 0),
        };
        self.scroll = self.span(line, side).start + part;
    }

    /// The indices of the folded files in this diff.
    fn folded_files(&self) -> HashSet<usize> {
        if self.folded.is_empty() {
            return HashSet::new();
        }
        self.loaded
            .diff
            .files()
            .iter()
            .enumerate()
            .filter(|(_, file)| self.folded.contains(file.path()))
            .map(|(index, _)| index)
            .collect()
    }

    /// Works out again which files are marked viewed.
    fn refresh_viewed(&mut self) {
        let diff = &self.loaded.diff;
        self.viewed = (0..diff.files().len())
            .filter(|&index| self.notes.is_viewed(diff, index))
            .collect();
    }

    /// Folds every file marked viewed.
    fn fold_viewed(&mut self) {
        let files = self.loaded.diff.files();
        for &index in &self.viewed {
            self.folded.insert(files[index].path().to_owned());
        }
    }

    /// Lays the lines out again after a layout switch or a fold, keeping the
    /// cursor, selection and focused comment on the same diff rows.
    fn rebuild_split(&mut self) {
        let row_of =
            |split: &Split, line: usize| split.lines().get(line).and_then(|l| l.focus_row());
        let cursor = self.current_row();
        let on_match = self
            .search
            .as_ref()
            .and_then(Search::selected)
            .is_some_and(|(row, _)| Some(row) == cursor);
        let selection = self.selection.and_then(|line| row_of(&self.split, line));
        let focus = self
            .focus
            .and_then(|(first, last)| self.split.rows_between(first, last));
        // Rows that aren't lines: keep the line at the top, in its pane.
        let top = (self.wrapped.is_some() || self.stagger.is_some())
            .then(|| self.line_at(self.scroll))
            .and_then(|(line, side)| Some((row_of(&self.split, line)?, side)));
        self.split = Split::new(&self.loaded.diff, self.layout, &self.folded_files());
        if let Some(search) = &mut self.search {
            search.order(&self.split);
        }
        self.cursor = cursor
            .and_then(|row| self.split.line_for_row(row))
            .map(|line| self.split.snap(line))
            .or_else(|| self.split.first_content())
            .unwrap_or(0);
        self.selection = selection.and_then(|row| self.split.line_for_row(row));
        self.focus = focus.and_then(|(first, last)| self.split.lines_for_rows(first, last));
        self.wrapped = None;
        self.stagger = None;
        self.update_wrap();
        if let Some((row, side)) = top {
            let line = self.split.line_for_row(row).unwrap_or(self.cursor);
            self.scroll = self.span(line, side).start;
        }
        match self.focus {
            Some((first, last)) => self.follow_focus(first, last),
            None if on_match && self.split.lines()[self.cursor].is_content() => self.reveal_match(),
            None => self.clamp_cursor(!self.free_scroll, !self.free_scroll),
        }
    }

    /// Folds file `file` to its heading, or opens it, leaving the cursor on
    /// its heading or its first line. Returns whether anything changed.
    fn set_folded(&mut self, file: usize, fold: bool) -> bool {
        let Some(info) = self.loaded.diff.file(file) else {
            return false;
        };
        let path = info.path().to_owned();
        let header = info.header_row;
        let changed = if fold {
            self.folded.insert(path)
        } else {
            self.folded.remove(&path)
        };
        if !changed {
            return false;
        }
        self.visual = false;
        self.selection = None;
        self.focus = None;
        self.rebuild_split();
        if let Some(line) = self.split.line_for_row(header) {
            self.cursor = self.split.snap(line);
            // Keep the heading on screen.
            self.scroll = self.scroll.min(self.screen_line(line));
        }
        self.follow_cursor();
        true
    }

    /// `h` folds the file under the cursor, `l` opens it.
    fn fold_current(&mut self, fold: bool) {
        if let Some(file) = self.current_file() {
            self.set_folded(file, fold);
        }
    }

    fn toggle_selection(&mut self) {
        self.focus = None;
        if self.visual {
            self.visual = false;
            self.selection = None;
        } else {
            self.visual = true;
            self.selection = Some(self.cursor);
            self.selection_side = None;
        }
    }

    fn range(&self) -> (usize, usize) {
        let anchor = self.selection.unwrap_or(self.cursor);
        (anchor.min(self.cursor), anchor.max(self.cursor))
    }

    /// Carries out what Rex's command palette asked for.
    fn obey_rex(&mut self, command: Result<remote::Command, String>) {
        match command {
            Ok(remote::Command::Ask(question)) => {
                if let Err(why) = crate::Feature::Agents.require() {
                    return self.fail(why);
                }
                self.dialog = Dialog::None;
                if self.composer.is_none() {
                    self.compose(Purpose::Ask);
                }
                if !question.trim().is_empty()
                    && let Some(composer) = &mut self.composer
                {
                    composer.purpose = Purpose::Ask;
                    composer.insert(&question);
                    self.send_to_agent();
                }
            }
            Ok(remote::Command::Quit) => self.quit = true,
            Ok(_) => self.toast("Reading aloud and voices work in documents, not diffs."),
            Err(message) => self.toast(message),
        }
    }

    fn compose(&mut self, purpose: Purpose) {
        let (start, end) = self.range();
        let rows = self.split.comment_rows(start, end);
        let range = rows.and_then(|(first, last)| self.loaded.diff.comment_range(first, last));
        match range {
            Some((first, last, anchor)) => {
                let lines = self.split.lines_for_rows(first, last);
                self.visual = false;
                self.focus = None;
                if let Some((first_line, last_line)) = lines {
                    self.cursor = last_line;
                    self.selection = Some(first_line);
                    self.selection_side = None;
                    self.follow_focus(first_line, last_line);
                }
                self.composer = Some(Composer::new(anchor, first, last, purpose));
            }
            None => {
                let key = self.keys.diff.first(DiffAction::Comment);
                self.fail(format!(
                    "That range has no code line to comment on. Move to a line that changed, then press {key}."
                ))
            }
        }
    }

    fn send_to_agent(&mut self) {
        let Some(composer) = self.composer.take() else {
            return;
        };
        let body = composer.body();
        if body.is_empty() {
            self.fail("The comment is empty. Write something, or press Esc to discard it.");
            self.composer = Some(composer);
            return;
        }
        let text = payload(
            &self.loaded.diff,
            &composer.anchor,
            composer.first,
            composer.last,
            &body,
        );
        let comment = Comment {
            anchor: composer.anchor.clone(),
            body,
            state: State::Agent,
        };
        match (self.deliver)(&text) {
            Ok(agent) => {
                self.add_comment(comment);
                self.selection = self.split.line_for_row(composer.first);
                self.selection_side = None;
                self.toast(format!("Sent to {}", agent.describe()));
            }
            Err(e) => {
                self.add_comment(Comment {
                    state: State::Draft,
                    ..comment
                });
                self.copy = Some(text);
                self.fail(e.to_string());
            }
        }
    }

    fn save_comment(&mut self) {
        let Some(composer) = self.composer.take() else {
            return;
        };
        let body = composer.body();
        if body.is_empty() {
            self.composer = Some(composer);
            self.toast("Write something first, or press Esc to cancel");
            return;
        }
        self.add_comment(Comment {
            anchor: composer.anchor,
            body,
            state: State::Draft,
        });
        self.toast("Comment saved: m lists comments");
    }

    fn cancel_composer(&mut self) {
        if self.composer.take().is_some() {
            self.toast("Comment discarded");
        }
    }

    fn ask_github(&mut self) {
        if self.stale {
            self.fail("The reviewed snapshot is out of date; clear its line comments and refresh before posting to GitHub");
            return;
        }
        let Some(composer) = self.composer.take() else {
            return;
        };
        let body = composer.body();
        if body.is_empty() {
            self.fail("The comment is empty, so there is nothing to post.");
            self.composer = Some(composer);
            return;
        }
        self.dialog = Dialog::Confirm(Confirm {
            body,
            anchor: composer.anchor.clone(),
            composer,
            edit: None,
        });
    }

    fn comment_to_github(&mut self, comment: &Comment, index: Option<usize>) {
        if self.stale {
            self.fail("The reviewed snapshot is out of date; clear its line comments and refresh before posting to GitHub");
            return;
        }
        let (Some(first), Some(last)) = (
            self.loaded.diff.row_for(
                &comment.anchor.file,
                comment.anchor.side,
                comment.anchor.start_line,
            ),
            self.loaded.diff.row_for(
                &comment.anchor.file,
                comment.anchor.side,
                comment.anchor.end_line,
            ),
        ) else {
            self.fail("Those lines are no longer in the diff. Reload with r, then try again.");
            return;
        };
        self.dialog = Dialog::Confirm(Confirm {
            body: comment.body.clone(),
            anchor: comment.anchor.clone(),
            composer: Composer::from_comment(comment, first, last),
            edit: index,
        });
    }

    fn comment_to_agent(&mut self, comment: &Comment, index: Option<usize>) {
        let text = self.anchor_payload(&comment.anchor, &comment.body);
        match (self.deliver)(&text) {
            Ok(agent) => {
                if let Some(index) = index {
                    self.set_state(index, State::Agent);
                }
                self.toast(format!("Sent to {}", agent.describe()));
            }
            Err(e) => {
                self.copy = Some(text);
                self.fail(e.to_string());
            }
        }
    }

    /// A saved comment's text, found by its anchor rather than a row selection.
    fn anchor_payload(&self, anchor: &Anchor, body: &str) -> String {
        let first = self
            .loaded
            .diff
            .row_for(&anchor.file, anchor.side, anchor.start_line)
            .unwrap_or(0);
        let last = self
            .loaded
            .diff
            .row_for(&anchor.file, anchor.side, anchor.end_line)
            .unwrap_or(first);
        payload(&self.loaded.diff, anchor, first, last, body)
    }

    fn start_post(&mut self) {
        let Dialog::Confirm(confirm) = std::mem::replace(
            &mut self.dialog,
            Dialog::Loading("Posting to GitHub…".to_owned()),
        ) else {
            return;
        };
        let (index, added) = match confirm.edit {
            Some(index) => (index, false),
            None => {
                let index = self.add_comment(Comment {
                    anchor: confirm.anchor.clone(),
                    body: confirm.body.clone(),
                    state: State::Draft,
                });
                (index, true)
            }
        };
        let (tx, rx) = mpsc::channel();
        let resource = self.loaded.github.clone();
        let repo = self.loaded.request.repo.clone();
        let branch = self.loaded.branch.clone();
        let anchor = confirm.anchor.clone();
        let body = confirm.body.clone();
        std::thread::spawn(move || {
            let result = github::post_review(
                resource.as_ref(),
                repo.as_ref(),
                branch.as_deref(),
                &anchor,
                &body,
            );
            let _ = tx.send(result);
        });
        self.job = Some(Job::Post {
            rx,
            index,
            composer: confirm.composer,
            added,
        });
    }

    fn show_comments(&mut self) {
        if self.comments.is_empty() {
            self.toast("No comments yet: select lines with v, then press C");
            return;
        }
        self.dialog = Dialog::Comments { selected: 0 };
    }

    fn jump_to(&mut self, anchor: &Anchor) {
        let diff = &self.loaded.diff;
        let Some(first) = diff.row_for(&anchor.file, anchor.side, anchor.start_line) else {
            self.fail(format!(
                "{} is not in this diff. Reload with r, then try again.",
                anchor.label()
            ));
            return;
        };
        let last = diff
            .row_for(&anchor.file, anchor.side, anchor.end_line)
            .unwrap_or(first)
            .max(first);
        if let Some(file) = diff.file_index(first) {
            self.set_folded(file, false);
        }
        let lines = self.split.lines_for_rows(first, last);
        let Some((first, last)) = lines else {
            self.fail(format!(
                "{} is not in this diff. Reload with r, then try again.",
                anchor.label()
            ));
            return;
        };
        self.visual = false;
        self.cursor = first;
        self.selection = Some(first);
        self.selection_side = None;
        self.focus = Some((first, last));
        self.follow_focus(first, last);
        self.toast(anchor.label());
    }

    fn copy_payload(&mut self, all: bool) {
        if all {
            if self.comments.is_empty() {
                self.toast("No comments to copy yet");
                return;
            }
            let mut text = String::new();
            for saved in &self.comments {
                let _ = writeln!(
                    text,
                    "> {} {}\n\n```diff\n{}\n```\n\n{}\n",
                    saved.comment.anchor.file,
                    saved.comment.anchor.range_label(),
                    self.loaded.diff.snippet(
                        self.loaded
                            .diff
                            .row_for(
                                &saved.comment.anchor.file,
                                saved.comment.anchor.side,
                                saved.comment.anchor.start_line
                            )
                            .unwrap_or(0),
                        self.loaded
                            .diff
                            .row_for(
                                &saved.comment.anchor.file,
                                saved.comment.anchor.side,
                                saved.comment.anchor.end_line
                            )
                            .unwrap_or(0),
                    ),
                    saved.comment.body
                );
            }
            self.copy = Some(text);
            self.toast(format!("Copied {} comments", self.comments.len()));
            return;
        }
        let (start, end) = self.range();
        let rows = self.split.comment_rows(start, end);
        let range = rows.and_then(|(first, last)| self.loaded.diff.comment_range(first, last));
        if let Some((first, last, anchor)) = range {
            self.copy = Some(payload(&self.loaded.diff, &anchor, first, last, ""));
            self.toast(format!("Copied {} {}", anchor.file, anchor.range_label()));
        } else {
            let key = self.keys.diff.first(DiffAction::Copy);
            self.fail(format!(
                "That range has no code line to copy. Move to a changed line, then press {key}."
            ));
        }
    }

    fn edit_line(&mut self) {
        let diff = &self.loaded.diff;
        let row = self.current_row().map(|at| {
            // A replacement's old line in inline view has the same destination
            // as its partner on the right in split view.
            if diff.rows()[at].kind == RowKind::Removed {
                self.split.partner(at).unwrap_or(at)
            } else {
                at
            }
        });
        match diffedit::Target::at(&self.loaded, row) {
            Ok(target) => self.pending_edit = Some(target),
            Err(error) => self.fail(error.to_string()),
        }
    }

    fn remember(&self) -> Option<(String, Side, u32)> {
        let diff = &self.loaded.diff;
        let row = diff.rows().get(self.current_row()?)?;
        if !row.kind.is_content() {
            return None;
        }
        let side = if row.kind == RowKind::Removed {
            Side::Old
        } else {
            Side::New
        };
        let line = match side {
            Side::Old => row.old,
            Side::New => row.new,
        };
        (line > 0).then(|| (diff.path(row.file as usize, side).to_owned(), side, line))
    }

    fn start_load(&mut self, request: Request, message: Option<&str>) {
        let remember = self.remember();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(request.load());
        });
        self.job = Some(Job::Load {
            rx,
            remember,
            background: message.is_none(),
        });
        self.polled = Instant::now();
        if let Some(message) = message {
            self.dialog = Dialog::Loading(message.to_owned());
        }
    }

    fn reload(&mut self) {
        self.start_load(self.loaded.request.clone(), Some("Reloading the diff…"));
    }

    fn other_side(&mut self) {
        match self.loaded.request.other_side() {
            Some(request) => {
                let message = request.label();
                self.start_load(request, Some(&format!("Loading {message}…")));
            }
            None => self.toast("This view has no second side"),
        }
    }

    fn remove(&mut self, index: usize) {
        if index >= self.comments.len() {
            return;
        }
        let saved = self.comments.remove(index);
        if saved.id >= 0 {
            let result = self
                .store
                .as_ref()
                .map(|store| store.delete_diff_comment(saved.id));
            if let Some(Err(e)) = result {
                self.store_failure(e);
            }
        }
        self.rebuild_marks();
    }
}

// PART3

impl App {
    fn draw(&mut self, f: &mut Frame) {
        self.new_highlights = HIGHLIGHT_BUDGET;
        self.pending_highlight = false;
        let area = f.area();
        if area.width == 0 || area.height == 0 {
            return;
        }
        if self.form() == Some(OutlineForm::Sidebar) && area.width < OUTLINE_MIN_SCREEN {
            self.outline = None;
        }
        let beside = match self.form() {
            Some(OutlineForm::Sidebar) => outline::sidebar(
                self.outline_columns,
                area.width,
                OUTLINE_MIN_SCREEN - OUTLINE_COLUMNS,
            ),
            _ => 0,
        };
        // Tall enough, the footer keeps the status line above the key hints.
        let footer = if area.height >= 6 && self.footer_has_hints() {
            2
        } else {
            1
        };
        let body = Rect::new(
            area.x + beside,
            area.y,
            area.width - beside,
            area.height.saturating_sub(footer),
        );
        self.prepare_rows(body);
        // The cursor also moves without a key: by a reload.
        self.sync_outline();
        if let Some(selected) = self.overview {
            self.draw_overview(f, body, selected);
        } else {
            self.draw_rows(f, body);
        }
        if beside > 0 {
            self.draw_outline_side(f, Rect::new(area.x, area.y, beside, body.height));
        }
        let note = self.draw_note_editor(f, body);
        self.draw_footer(
            f,
            Rect::new(
                area.x,
                area.y + body.height,
                area.width,
                area.height.saturating_sub(body.height),
            ),
        );
        let composer = self.draw_composer(f, body);
        let dialog = self
            .dialog_kind()
            .map(|kind| self.draw_dialog(f, area, kind));
        let ink = self.look.ink();
        let news = self.news.as_mut().map(|news| news.draw(f, ink));
        if let Some(ribbons) = &mut self.ribbons {
            // No ribbon shows through a window drawn over the diff, or
            // through the shadow a cell past its right and bottom edges.
            ribbons.covered = [Some(note), Some(composer), dialog, news]
                .into_iter()
                .flatten()
                .filter(|window| !window.is_empty())
                .map(|window| Rect {
                    width: window.width + 1,
                    height: window.height + 1,
                    ..window
                })
                .collect();
        }
    }

    /// Whether the footer shows the status above the key hints instead of
    /// one message alone.
    fn footer_has_hints(&self) -> bool {
        self.toast.is_none()
            && self.note_editor.is_none()
            && self.overview.is_none()
            && self.composer.is_none()
            && !self.stale
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        if area.height == 0 {
            return;
        }
        if let Some(ink) = self.look.ink() {
            art::surface(f.buffer_mut(), area, ink);
        }
        let hints_area =
            (area.height > 1).then(|| Rect::new(area.x, area.y + area.height - 1, area.width, 1));
        let mut row = if hints_area.is_some() {
            Rect::new(area.x, area.y, area.width, 1)
        } else {
            Rect::new(area.x, area.y + area.height - 1, area.width, 1)
        };
        if let Some(search) = &self.search
            && self.overview.is_none()
            && self.composer.is_none()
            && self.note_editor.is_none()
        {
            let count = format!(" {}/{}", search.current.map_or(0, |n| n + 1), search.total);
            let width = row.width.min(count.len() as u16);
            f.render_widget(
                Span::styled(
                    count,
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                row,
            );
            row.x += width;
            row.width -= width;
        }
        let line = if let Some(toast) = &self.toast {
            let style = if toast.error {
                Style::default().fg(REMOVED_FG)
            } else {
                Style::default().fg(DIM)
            };
            let text = clip(&toast.text, row.width.saturating_sub(2) as usize);
            Line::from(Span::styled(format!(" {text}"), style))
        } else if self.note_editor.is_some() {
            Line::from(Span::styled(
                clip(
                    &format!(
                        " enter save · {} new line · empty clears it · esc discard",
                        crate::keyboard::newline()
                    ),
                    row.width as usize,
                ),
                Style::default().fg(DIM),
            ))
        } else if self.overview.is_some() && !self.stale {
            let unsent = self.unsent();
            let right = match unsent {
                0 => String::new(),
                1 => "1 note ".to_owned(),
                n => format!("{n} notes "),
            };
            let room = (row.width as usize).saturating_sub(cells(&right) + 1);
            let mut spans = hints(
                &[
                    ("enter", "open"),
                    ("c", "note"),
                    ("w", "viewed"),
                    ("S", "send"),
                    ("C", "whole change"),
                    ("?", "keys"),
                ],
                room,
            );
            let used: usize = spans.iter().map(|span| cells(&span.content)).sum();
            spans.push(Span::raw(
                " ".repeat((row.width as usize).saturating_sub(used + cells(&right))),
            ));
            spans.push(Span::styled(right, Style::default().fg(ACCENT)));
            Line::from(spans)
        } else if let Some(composer) = &self.composer {
            let newline = crate::keyboard::newline();
            let keys = match composer.purpose {
                Purpose::Comment => format!(
                    " enter comment · ctrl+enter send · {newline} line · ctrl+g github · esc cancel"
                ),
                Purpose::Ask => format!(
                    " ask the agent about these lines · enter send · {newline} line · esc cancel"
                ),
            };
            Line::from(Span::styled(
                clip(&keys, row.width as usize),
                Style::default().fg(DIM),
            ))
        } else if self.stale {
            Line::from(Span::styled(
                clip(
                    " Diff out of date. Clear line comments on changed files to refresh.",
                    row.width as usize,
                ),
                Style::default().fg(ACCENT),
            ))
        } else {
            self.status_line(row.width)
        };
        f.render_widget(Paragraph::new(line), row);
        if let Some(hints_area) = hints_area {
            f.render_widget(
                Paragraph::new(self.hints_line(hints_area.width as usize)),
                hints_area,
            );
        }
    }

    /// The diff's keys along the bottom, as many as fit, as `[keys.diff]` binds them.
    fn hints_line(&self, room: usize) -> Line<'static> {
        let keys = &self.keys.diff;
        let offers: Vec<(String, &'static str)> = vec![
            (keys.pair(DiffAction::Down, DiffAction::Up), "move"),
            (keys.first(DiffAction::Select), "select"),
            (keys.first(DiffAction::Comment), "comment"),
            (keys.first(DiffAction::Comments), "comments"),
            (keys.first(DiffAction::Find), "find"),
            (keys.first(DiffAction::Help), "keys"),
            (
                keys.first(DiffAction::Quit),
                if self.tabs { "back" } else { "quit" },
            ),
            (keys.first(DiffAction::Reload), "reload"),
            (keys.first(DiffAction::Copy), "copy"),
            (keys.first(DiffAction::OtherSide), "other side"),
        ];
        Line::from(hints(&offers, room))
    }

    fn status_line(&self, width: u16) -> Line<'static> {
        let diff = &self.loaded.diff;
        if let Some(search) = &self.search
            && search.total == 0
        {
            return Line::from(format!(" No match for “{}”", search.text));
        }
        let Some(row) = self.current_row().and_then(|row| diff.rows().get(row)) else {
            return Line::from(Span::raw(" "));
        };
        let mut left = String::new();
        if let Some(file) = diff.file(row.file as usize) {
            left.push_str(file.path());
        }
        if row.kind.is_content() {
            let line = if row.kind == RowKind::Removed {
                row.old
            } else {
                row.new
            };
            left.push(':');
            left.push_str(&line.to_string());
        }
        if let Some(search) = &self.search {
            let _ = write!(left, "  /{}", search.text);
        }
        if self.selection.is_some() {
            let (first, last) = self.range();
            let lines = self
                .split
                .lines()
                .get(first..=last.min(self.split.lines().len().saturating_sub(1)))
                .map(|lines| lines.iter().filter(|line| line.is_content()).count())
                .unwrap_or(0);
            let mode = if self.visual {
                "visual · "
            } else {
                "selected · "
            };
            let unit = if lines == 1 { "line" } else { "lines" };
            let comment = self.keys.diff.first(DiffAction::Comment);
            left.push_str(&format!("  {mode}{lines} {unit} · {comment} comment"));
        }
        let (added, removed) = totals(diff);
        let unsent = self.unsent();
        let keys = &self.keys.diff;
        let send = keys.first(DiffAction::SendReview);
        let review = if unsent > 0 {
            format!("{unsent} unsent · {send} send   ")
        } else if self.sends == Sends::Return {
            format!(
                "{} files · {send} send   ",
                keys.first(DiffAction::Overview)
            )
        } else {
            String::new()
        };
        let stats = if self.tabs {
            format!(
                "{review}{} summary · {} timeline · {} comments · {} checks   +{added} −{removed} ",
                keys.first(DiffAction::TabSummary),
                keys.first(DiffAction::TabTimeline),
                keys.first(DiffAction::TabComments),
                keys.first(DiffAction::TabChecks),
            )
        } else {
            format!("{review}+{added} −{removed} ")
        };
        let left_width = (width as usize).saturating_sub(cells(&stats) + 1);
        let left = clip(&left, left_width);
        let pad = (width as usize).saturating_sub(1 + cells(&left) + cells(&stats));
        Line::from(vec![
            Span::styled(format!(" {left}"), Style::default().fg(DIM)),
            Span::raw(" ".repeat(pad)),
            Span::styled(stats, Style::default().fg(DIM)),
        ])
    }

    fn prepare_rows(&mut self, body: Rect) {
        self.view = body;
        if self.ribbons.is_some() {
            // Beside ribbons the cursor line and the selection take other
            // colors. A resize or a layout switch decides which apply.
            let colors = self.look.colors();
            self.palette = if self.graphical() {
                Palette::with_ribbons(colors)
            } else {
                Palette::of(colors)
            };
        }
        self.update_wrap();
        if !self.wrap && self.left > 0 {
            self.left = self.left.min(self.max_left());
        }
        if self.drag_origin.is_some() {
            return;
        }
        match self.focus {
            // A resize or reflow can push a highlighted range off screen.
            Some((first, last)) => self.follow_focus(first, last),
            None => self.clamp_cursor(!self.free_scroll, !self.free_scroll),
        }
    }

    fn draw_rows(&mut self, f: &mut Frame, area: Rect) {
        if area.height == 0 || area.width == 0 {
            return;
        }
        let diff = &self.loaded.diff;
        if diff.rows().is_empty() || self.split.lines().is_empty() {
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    " This diff is empty: nothing changed on this side.",
                    Style::default().fg(DIM),
                ))),
                area,
            );
            return;
        }
        // The file header stays pinned at the top while its lines scroll under
        // it, so a file's name is always visible no matter how the view moved.
        let pinned = self.pinned_header();
        let offset = usize::from(pinned.is_some());
        let height = (area.height as usize).saturating_sub(offset);
        let end = (self.scroll + height).min(self.screen_len());
        // Staggered panes are drawn one after the other, not line by line.
        let mut staggered = self
            .stagger
            .is_some()
            .then(|| self.draw_columns(self.scroll..end));
        let mut lines = Vec::with_capacity(end.saturating_sub(self.scroll) + offset);
        // File headers, by screen row and the width of their text.
        let mut headers = Vec::new();
        if let Some(index) = pinned
            && let Some(row) = self.split.lines()[index].band.get()
        {
            let mut drawn = self.row_line(row);
            if self.split.lines()[index].folded {
                fold_heading(&mut drawn);
            }
            headers.push((0, drawn.width() as u16));
            lines.push(drawn);
        }
        let mut screen = self.scroll;
        while screen < end {
            let index = self.logical_line(screen);
            let Some(&line) = self.split.lines().get(index) else {
                break;
            };
            let Some(row) = line.band.get() else {
                if let Some(rows) = &mut staggered {
                    lines.push(std::mem::take(&mut rows[screen - self.scroll]));
                    screen += 1;
                    continue;
                }
                let part = screen - self.screen_line(index);
                let after = self.screen_line(index + 1).min(end);
                let start = lines.len();
                lines.resize_with(start + (after - screen), Line::default);
                self.draw_content(&mut lines[start..], index, area.width, part);
                screen = after;
                continue;
            };
            // A heading takes one row.
            screen += 1;
            let mut drawn = self.row_line(row);
            if self.loaded.diff.rows()[row].kind == RowKind::File {
                if line.folded {
                    fold_heading(&mut drawn);
                }
                if index == self.cursor {
                    // The cursor on a folded heading: a full-width bar, drawn
                    // over the ink so it shows.
                    let width = drawn.width();
                    drawn.spans.push(Span::raw(
                        " ".repeat((area.width as usize).saturating_sub(width)),
                    ));
                    drawn = drawn.patch_style(Style::default().bg(self.palette.cursor));
                } else {
                    headers.push((lines.len() as u16, drawn.width() as u16));
                }
            }
            lines.push(drawn);
        }
        let drawn = lines.len() as u16;
        f.render_widget(Paragraph::new(lines), area);
        // Each file opens with a tinted bar whose text trails off in dither.
        let Some(ink) = self.look.ink() else {
            return;
        };
        if drawn < area.height {
            let rest = Rect::new(
                area.x,
                area.y + drawn + 1,
                area.width,
                area.height - drawn - 1,
            );
            art::end(f.buffer_mut(), rest, ink);
        }
        for (y, used) in headers {
            let row = Rect::new(area.x, area.y + y as u16, area.width, 1);
            art::surface(f.buffer_mut(), row, ink);
            let gap = used.saturating_add(2).min(row.width);
            let trail = Rect::new(row.x + gap, row.y, row.width - gap, 1);
            art::trail(f.buffer_mut(), trail, ink);
        }
    }

    fn row_line(&mut self, index: usize) -> Line<'static> {
        let diff = &self.loaded.diff;
        let row = diff.rows()[index];
        match row.kind {
            RowKind::File => {
                let file = diff.file(row.file as usize);
                let (added, removed) = file.map_or((0, 0), |file| (file.added, file.removed));
                let path = file.map(|file| file.display()).unwrap_or_default();
                let note = file.and_then(|file| file.note.clone());
                // A viewed file's heading is muted, folded or not.
                let viewed = self.viewed.contains(&(row.file as usize));
                let (path_style, added_style, removed_style) = if viewed {
                    let muted = Style::default().fg(DIM);
                    (muted, muted, muted)
                } else {
                    (
                        Style::default().add_modifier(Modifier::BOLD),
                        Style::default().fg(ADDED_FG),
                        Style::default().fg(REMOVED_FG),
                    )
                };
                let mut spans = vec![
                    Span::styled(
                        " ▎ ",
                        Style::default().fg(if viewed { DIM } else { ACCENT }),
                    ),
                    Span::styled(path, path_style),
                ];
                if added > 0 {
                    spans.push(Span::styled(format!(" +{added}"), added_style));
                }
                if removed > 0 {
                    spans.push(Span::styled(format!(" −{removed}"), removed_style));
                }
                if viewed {
                    spans.push(Span::styled("  ✓ viewed", Style::default().fg(DIM)));
                }
                if let Some(note) = note {
                    spans.push(Span::styled(format!("  {note}"), Style::default().fg(DIM)));
                }
                Line::from(spans)
            }
            RowKind::Hunk => {
                let gap = diff
                    .file(row.file as usize)
                    .and_then(|file| file.hunks.get(row.hunk as usize))
                    .map_or(0, |hunk| hunk.gap_before);
                let note = hunk_note(diff.row_text(index));
                let label = if gap == 0 {
                    "⋯".to_owned()
                } else {
                    format!("⋯ {gap} unmodified line{}", if gap == 1 { "" } else { "s" })
                };
                let mut spans = vec![
                    Span::styled(" ▏ ", Style::default().fg(DIM)),
                    Span::styled(label, Style::default().fg(DIM)),
                ];
                if let Some(note) = note {
                    spans.push(Span::styled(
                        format!("  ·  {note}"),
                        Style::default().fg(DIM),
                    ));
                }
                Line::from(spans)
            }
            RowKind::Meta | RowKind::NoNewline => Line::from(Span::styled(
                diff.row_text(index).to_owned(),
                Style::default().fg(DIM).add_modifier(Modifier::ITALIC),
            )),
            RowKind::Context | RowKind::Added | RowKind::Removed => Line::default(),
        }
    }

    /// What a line is going through in `pane`, or in both panes of an
    /// aligned split. A drag in one staggered pane leaves the other alone.
    fn line_state(&self, line_index: usize, pane: Option<Side>) -> SideState {
        let elsewhere = self.selection.is_some()
            && self
                .selection_side
                .zip(pane)
                .is_some_and(|(dragged, pane)| dragged != pane);
        let selected = self.selection.is_some_and(|anchor| {
            line_index >= anchor.min(self.cursor) && line_index <= anchor.max(self.cursor)
        });
        let focused = self
            .focus
            .is_some_and(|(first, last)| line_index >= first && line_index <= last);
        SideState {
            current: line_index == self.cursor && !elsewhere,
            highlighted: focused || (selected && !elsewhere),
        }
    }

    fn draw_content(
        &mut self,
        lines: &mut [Line<'static>],
        line_index: usize,
        width: u16,
        part: usize,
    ) {
        if width < 3 {
            return;
        }
        let row = self.split.lines()[line_index];
        let side = self.line_state(line_index, None);
        let current = side.current;
        if self.layout == Layout::Inline {
            // A context row is on both sides: draw it once, with both numbers.
            let drawn = if row.right.is_none() {
                Side::Old
            } else {
                Side::New
            };
            self.draw_side(lines, line_index, part, drawn, width, side);
            return;
        }
        let graphical = self.graphical();
        let text = if graphical { self.text_width() } else { width };
        let (left_width, right_width) = self.layout.pane_widths(text);
        self.draw_side(lines, line_index, part, Side::Old, left_width, side);
        let divider = if graphical {
            // The gap the ribbons are drawn in.
            let gap = width.saturating_sub(left_width + right_width);
            Span::raw(" ".repeat(usize::from(gap)))
        } else if side.highlighted {
            Span::styled("│", Style::default().fg(ACCENT).bg(self.palette.focus))
        } else if current {
            Span::styled("│", Style::default().fg(ACCENT).bg(self.palette.cursor))
        } else {
            Span::styled("│", Style::default().fg(DIM))
        };
        for line in &mut *lines {
            line.spans.push(divider.clone());
        }
        self.draw_side(lines, line_index, part, Side::New, right_width, side);
    }

    /// The colors `side` draws a line in, and where its number goes.
    fn side_style(&self, row: SplitRow, kind: RowKind, side: Side, state: SideState) -> SideStyle {
        let palette = &self.palette;
        let graphical = self.graphical();
        let rgb = |[r, g, b]: [u8; 3]| Color::Rgb(r, g, b);
        let (code, word, margin, marker) = if graphical {
            let colors = palette.ribbons;
            // The cursor shades an edit's own color, so its ribbon still
            // reads as one band from pane to pane.
            let shade = |color| {
                if state.current {
                    rgb(crate::theme::mix(color, colors.ink, 0.12))
                } else {
                    rgb(color)
                }
            };
            match row.edit() {
                Some(change) => {
                    let band = change.color(colors);
                    let code = if change == ribbons::Change::Modified {
                        colors.code
                    } else {
                        band
                    };
                    (shade(code), shade(band), rgb(band), None)
                }
                None => {
                    let bg = if state.current {
                        palette.cursor
                    } else {
                        Color::Reset
                    };
                    (bg, Color::Reset, bg, None)
                }
            }
        } else {
            let (tint, cursor, word, marker) = match (kind, side) {
                (RowKind::Added, Side::New) => (
                    palette.added,
                    palette.added_cursor,
                    palette.added_word,
                    Some(ADDED_FG),
                ),
                (RowKind::Removed, Side::Old) => (
                    palette.removed,
                    palette.removed_cursor,
                    palette.removed_word,
                    Some(REMOVED_FG),
                ),
                _ => (Color::Reset, palette.cursor, Color::Reset, None),
            };
            let bg = if state.current { cursor } else { tint };
            (bg, word, bg, marker)
        };
        let paint = |color| {
            Style::default().bg(if state.highlighted {
                palette.focus
            } else {
                color
            })
        };
        let margin = paint(margin);
        let number = if state.current {
            margin.fg(ACCENT).add_modifier(Modifier::BOLD)
        } else if graphical {
            margin.fg(rgb(palette.ribbons.number))
        } else {
            margin.fg(DIM)
        };
        SideStyle {
            base: paint(code),
            margin,
            number,
            marker: if state.current { Some(ACCENT) } else { marker },
            word,
            number_last: graphical && side == Side::Old,
        }
    }

    /// Draws a pane's visible fragments. Only the first gets a number and
    /// comment marker; keep the gutter width on continuations.
    fn draw_side(
        &mut self,
        lines: &mut [Line<'static>],
        line_index: usize,
        part: usize,
        side: Side,
        width: u16,
        state: SideState,
    ) {
        let width = width as usize;
        if width == 0 {
            return;
        }
        let row = self.split.lines()[line_index];
        let index = match side {
            Side::Old => row.left.get(),
            Side::New => row.right.get(),
        };
        let breaks = self
            .wrapped
            .as_ref()
            .map_or(0..0, |wrap| wrap.break_range(line_index, side));
        let count = index.map_or(0, |_| (breaks.len() + 1).saturating_sub(part));
        let (shown, blank) = lines.split_at_mut(lines.len().min(count));
        if !blank.is_empty() {
            let style = self
                .empty_bg(state)
                .map_or_else(Style::default, |bg| Style::default().bg(bg));
            for line in blank {
                line.spans.push(Span::styled(" ".repeat(width), style));
            }
        }
        let Some(index) = index.filter(|_| !shown.is_empty()) else {
            return;
        };
        let number = self.number_width();
        let gutter = self.layout.gutter(number);
        let diff_row = self.loaded.diff.rows()[index];
        let SideStyle {
            base,
            margin,
            number: number_style,
            marker,
            word,
            number_last,
        } = self.side_style(row, diff_row.kind, side, state);
        // A pane too narrow for any code is all gutter, as without ribbons.
        let number_last = number_last && width > gutter;
        // The mark sits beside the number, except in a pane that ends with it.
        let lead_style = if number_last { base } else { margin };
        let mut last = None;
        if part == 0 {
            let spans = &mut shown[0].spans;
            let (lead, color) = match self.marks.get(&index) {
                Some(State::Draft) => ("●", Some(DIM)),
                Some(State::Agent) => ("●", Some(ACCENT)),
                Some(State::Github) => ("●", Some(ADDED_FG)),
                None if marker.is_some() => ("▌", marker),
                None => (" ", None),
            };
            spans.push(Span::styled(
                lead,
                color.map_or(lead_style, |color| lead_style.fg(color)),
            ));

            let mut label = String::with_capacity(gutter - 1);
            let mut numbered = |n: u32| {
                if n == 0 {
                    let _ = write!(label, "{:number$} ", "");
                } else {
                    let _ = write!(label, "{n:>number$} ");
                }
            };
            if self.layout == Layout::Inline || side == Side::Old {
                numbered(diff_row.old);
            }
            if self.layout == Layout::Inline || side == Side::New {
                numbered(diff_row.new);
            }
            label.truncate(width - 1);
            let label = Span::styled(label, number_style);
            if number_last {
                last = Some(label);
            } else {
                spans.push(label);
            }
        }

        let available = width.saturating_sub(gutter);
        if available == 0 {
            return;
        }
        let kinds = self.kinds_for(index);
        let text = self.loaded.diff.content(index);
        let kinds_line = kinds.as_ref().map(|colors| colors.line(index));
        let emphasis = self.emphasis(index);
        let breaks = self
            .wrapped
            .as_ref()
            .map_or(&[][..], |wrap| &wrap.breaks[breaks]);
        let left = if self.wrap { 0 } else { self.left };
        let overlay = state.highlighted.then_some(self.palette.focus);
        let mut highlights = self
            .search
            .as_ref()
            .and_then(|search| search.highlights(&self.split, index, text));
        for (part, line) in (part..).zip(shown) {
            let spans = &mut line.spans;
            if part != 0 {
                spans.push(if number_last {
                    Span::styled(" ", base)
                } else {
                    Span::styled(" ".repeat(gutter), margin)
                });
            }
            let start = part
                .checked_sub(1)
                .and_then(|at| breaks.get(at).copied())
                .unwrap_or_default();
            let end = breaks.get(part).map_or(text.len(), |at| {
                // A tab can occupy cells on both sides of the break.
                at.byte + usize::from(at.tab_skip > 0)
            });
            let used = text_spans(
                spans,
                &text[start.byte..end],
                start,
                left,
                available,
                base,
                kinds_line,
                &emphasis,
                word,
                overlay,
                highlights.as_mut(),
            );
            if used < available {
                spans.push(Span::styled(" ".repeat(available - used), base));
            }
            if number_last {
                spans.push(
                    last.take()
                        .unwrap_or_else(|| Span::styled(" ".repeat(gutter - 1), margin)),
                );
            }
        }
    }

    fn empty_bg(&self, state: SideState) -> Option<Color> {
        if state.highlighted {
            Some(self.palette.focus)
        } else {
            state.current.then_some(self.palette.cursor)
        }
    }

    fn number_width(&self) -> usize {
        ((self.loaded.diff.max_line().ilog10() + 1) as usize).max(3)
    }

    fn kinds_for(&mut self, row_index: usize) -> Option<Rc<HunkColors>> {
        let diff = &self.loaded.diff;
        let row = diff.rows().get(row_index)?;
        let key = (row.file, row.hunk);
        if let Some(colors) = self.highlight.get(&key) {
            return colors.clone();
        }
        if self.new_highlights == 0 {
            self.pending_highlight = true;
            return None;
        }
        let file = diff.file(row.file as usize)?;
        let hunk = file.hunks.get(row.hunk as usize)?;
        let colors = HunkColors::new(diff, file, hunk).map(Rc::new);
        self.new_highlights -= 1;
        if self.highlight.len() >= HIGHLIGHT_CACHE.max(self.view.height as usize) {
            self.highlight.clear();
        }
        self.highlight.insert(key, colors.clone());
        colors
    }

    /// The changed text of a removed or added line, as character ranges,
    /// against the line it is paired with. Empty when it has no partner.
    fn emphasis(&self, row_index: usize) -> Vec<std::ops::Range<usize>> {
        let diff = &self.loaded.diff;
        let Some(partner) = self.split.partner(row_index) else {
            return Vec::new();
        };
        let (text, other) = (diff.content(row_index), diff.content(partner));
        match diff.rows()[row_index].kind {
            RowKind::Removed => linediff::Changes::between(text, other).old,
            _ => linediff::Changes::between(other, text).new,
        }
    }

    /// The comment box. Like every window drawn over the diff, it returns
    /// the cells it covers, none when it draws nothing, so no ribbon shows
    /// through it.
    fn draw_composer(&mut self, f: &mut Frame, area: Rect) -> Rect {
        let Some(composer) = self.composer.as_ref() else {
            return Rect::default();
        };
        if area.height < 2 || area.width < 4 {
            return Rect::default();
        }
        let width = area.width.saturating_sub(2);
        let text_width = width.saturating_sub(2);
        let (lines, cursor_line) = composer.wrap(text_width as usize);
        let visible = lines.len().clamp(1, 5).min(area.height as usize - 1);
        let height = visible as u16 + 1;
        let rect = Rect::new(area.x + 1, area.y + area.height - height, width, height);
        f.render_widget(Clear, rect);
        if let Some(ink) = self.look.ink() {
            art::surface(f.buffer_mut(), rect, ink);
        }
        let title = format!(
            " {} {} ",
            composer.anchor.file,
            composer.anchor.range_label()
        );
        let block = Block::new()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(DIM))
            .title(Line::from(Span::styled(title, Style::default().fg(DIM))));
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        if inner.height == 0 || text_width == 0 {
            return rect;
        }
        let rows = inner.height as usize;
        let mut view = self.composer_view as usize;
        if cursor_line < view {
            view = cursor_line;
        } else if cursor_line >= view + rows {
            view = cursor_line + 1 - rows;
        }
        view = view.min(lines.len().saturating_sub(rows));
        self.composer_view = view as u16;

        let text_area = Rect {
            x: inner.x + 1,
            y: inner.y,
            width: text_width,
            height: inner.height,
        };
        let mut rendered = Vec::new();
        for &(start, end) in lines.iter().skip(view).take(rows) {
            let mut spans = Vec::new();
            for (at, ch) in composer.text[start..end].iter().enumerate() {
                let cursor = start + at == composer.cursor;
                let style = if cursor {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                spans.push(Span::styled(ch.to_string(), style));
            }
            if composer.cursor == end {
                spans.push(Span::styled(
                    " ",
                    Style::default().add_modifier(Modifier::REVERSED),
                ));
            }
            rendered.push(Line::from(spans));
        }
        f.render_widget(Paragraph::new(rendered), text_area);
        rect
    }

    fn draw_dialog(&mut self, f: &mut Frame, area: Rect, kind: DialogKind) -> Rect {
        match kind {
            DialogKind::Help => draw_help(f, area, self.look.ink(), &self.keys),
            DialogKind::Find => {
                let Dialog::Find(query) = &self.dialog else {
                    return Rect::default();
                };
                let bar = Rect::new(area.x, area.bottom() - 1, area.width, 1);
                let (before, after) = query.shown((bar.width as usize).saturating_sub(4));
                let prompt = Line::from(format!(" /{before}▏{after}"));
                f.render_widget(Clear, bar);
                f.render_widget(Paragraph::new(prompt), bar);
                bar
            }
            DialogKind::Loading => {
                let text = match &self.dialog {
                    Dialog::Loading(text) => text.clone(),
                    _ => String::new(),
                };
                panel(
                    f,
                    area,
                    self.look.ink(),
                    "loading",
                    vec![Line::from(Span::styled(text, Style::default().fg(DIM)))],
                    40,
                )
            }
            DialogKind::Error => {
                let text = match &self.dialog {
                    Dialog::Error(text) => text.clone(),
                    _ => String::new(),
                };
                let width = 74.min(area.width.saturating_sub(8)).max(20);
                let mut lines: Vec<Line> = wrap_text(&text, width.saturating_sub(6) as usize)
                    .into_iter()
                    .map(|line| Line::from(Span::styled(line, Style::default())))
                    .collect();
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    "Esc closes · r reloads",
                    Style::default().fg(DIM),
                )));
                panel(f, area, self.look.ink(), "could not finish", lines, width)
            }
            DialogKind::Outline => self.draw_outline_window(f, area),
            DialogKind::Comments => self.draw_comments(f, area),
            DialogKind::Files => self.draw_files(f, area),
            DialogKind::Confirm => self.draw_confirm(f, area),
            DialogKind::Verdict => self.draw_verdict(f, area),
        }
    }

    /// A minimal list of the changed files. Typing filters it, the cursor picks
    /// one, and enter opens it.
    fn draw_files(&self, f: &mut Frame, area: Rect) -> Rect {
        let Dialog::Files { selected, query } = &self.dialog else {
            return Rect::default();
        };
        let selected = *selected;
        let files = self.loaded.diff.files();
        let showing = filtered_files(&self.loaded.diff, &query.text());
        let width = 66.min(area.width.saturating_sub(8)).max(24);
        let text_width = width.saturating_sub(6) as usize;
        let (before, after) = query.shown(text_width.saturating_sub(4));
        let rows = (area.height as usize).saturating_sub(6).clamp(1, 14);
        let start = selected.saturating_sub(rows.saturating_sub(1));
        let mut lines = Vec::new();
        lines.push(Line::from(vec![
            Span::styled(" / ", Style::default().fg(ACCENT)),
            if query.is_empty() {
                Span::styled("filter changed files", Style::default().fg(DIM))
            } else {
                Span::styled(before, Style::default())
            },
            Span::styled("▏", Style::default().fg(ACCENT)),
            Span::styled(after, Style::default()),
        ]));
        if showing.is_empty() {
            lines.push(Line::from(Span::styled(
                "   no file matches",
                Style::default().fg(DIM),
            )));
        }
        for (offset, &index) in showing.iter().skip(start).take(rows).enumerate() {
            let file = &files[index];
            let chosen = start + offset == selected;
            let (status, status_color) = file_status(file);
            let stats = format!("+{} −{}", file.added, file.removed);
            let path_width = text_width.saturating_sub(cells(&stats) + 4);
            let path = clip(&file.display(), path_width);
            let pad = path_width.saturating_sub(cells(&path));
            let style = if chosen {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            lines.push(Line::from(vec![
                Span::styled(if chosen { "▸ " } else { "  " }, style),
                Span::styled(status.to_string(), Style::default().fg(status_color)),
                Span::styled(format!(" {path}{}", " ".repeat(pad)), style),
                Span::styled(
                    format!("  {stats}"),
                    Style::default().fg(if chosen { ACCENT } else { DIM }),
                ),
            ]));
        }
        lines.push(Line::from(""));
        let shown = if showing.is_empty() {
            format!("no match · {}", files.len())
        } else if query.is_empty() {
            format!("{} of {}", selected + 1, files.len())
        } else {
            format!(
                "{} of {} · {} total",
                selected + 1,
                showing.len(),
                files.len()
            )
        };
        lines.push(Line::from(vec![
            Span::styled("↑↓ move · enter open · esc close", Style::default().fg(DIM)),
            Span::styled(format!("  {shown}"), Style::default().fg(DIM)),
        ]));
        panel(f, area, self.look.ink(), "files", lines, width)
    }

    fn draw_comments(&self, f: &mut Frame, area: Rect) -> Rect {
        let Dialog::Comments { selected } = &self.dialog else {
            return Rect::default();
        };
        let selected = *selected;
        let width = 80.min(area.width.saturating_sub(8)).max(24);
        let mut lines = Vec::new();
        for (index, saved) in self.comments.iter().enumerate() {
            let mark = if index == selected { "▸" } else { " " };
            let style = if index == selected {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let label = saved.comment.label();
            let state = saved.comment.state.label();
            let fixed = 6 + cells(&label) + cells(state);
            let body = clip(
                &saved.comment.body.replace('\n', " "),
                (width as usize).saturating_sub(fixed),
            );
            lines.push(Line::from(vec![
                Span::styled(mark, Style::default().fg(ACCENT)),
                Span::styled(format!(" {label}"), style),
                Span::styled(format!("  {body}"), Style::default().fg(DIM)),
                Span::styled(format!("  {state}"), Style::default().fg(DIM)),
            ]));
        }
        let max_rows = area.height.saturating_sub(5) as usize;
        if lines.len() > max_rows {
            lines.truncate(max_rows);
        }
        lines.push(Line::from(""));
        let keys = &self.keys.diff_comments;
        lines.push(Line::from(Span::styled(
            format!(
                "{} jump · {} agent · {} github · {} delete · {} copy · {} close",
                keys.first(CommentsAction::Jump),
                keys.first(CommentsAction::Agent),
                keys.first(CommentsAction::Github),
                keys.first(CommentsAction::Delete),
                keys.first(CommentsAction::Copy),
                keys.first(CommentsAction::Close),
            ),
            Style::default().fg(DIM),
        )));
        panel(f, area, self.look.ink(), "comments", lines, width)
    }

    fn draw_confirm(&self, f: &mut Frame, area: Rect) -> Rect {
        let Dialog::Confirm(confirm) = &self.dialog else {
            return Rect::default();
        };
        let width = 60.min(area.width.saturating_sub(8)).max(24);
        let target = self
            .loaded
            .github
            .as_ref()
            .map(|resource| resource.label())
            .unwrap_or_else(|| "the pull request for this branch".to_owned());
        let mut lines: Vec<Line> = wrap_text(
            &format!("Post this comment to {target}?"),
            width.saturating_sub(4) as usize,
        )
        .into_iter()
        .map(|line| Line::from(Span::styled(line, Style::default())))
        .collect();
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            confirm.anchor.label(),
            Style::default().fg(DIM),
        )));
        for line in wrap_text(&confirm.body, width.saturating_sub(6) as usize)
            .into_iter()
            .take(6)
        {
            lines.push(Line::from(Span::styled(
                format!("  {line}"),
                Style::default().fg(DIM),
            )));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled(
                self.keys.confirm_post.first(ConfirmAction::Yes),
                Style::default().fg(ADDED_FG),
            ),
            Span::styled(" post    ", Style::default().fg(DIM)),
            Span::styled(
                self.keys.confirm_post.first(ConfirmAction::No),
                Style::default().fg(REMOVED_FG),
            ),
            Span::styled(" back to editing", Style::default().fg(DIM)),
        ]));
        panel(f, area, self.look.ink(), "post to github", lines, width)
    }
}

/// Key hints, `key action` apart, as many as fit `room` columns.
fn hints<K: AsRef<str>>(keys: &[(K, &str)], room: usize) -> Vec<Span<'static>> {
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (key, action) in keys {
        let key = key.as_ref();
        if key.is_empty() {
            continue;
        }
        let width = cells(key) + 1 + cells(action) + 3;
        if used + width > room {
            break;
        }
        used += width;
        spans.push(Span::styled(key.to_owned(), Style::default().fg(ACCENT)));
        spans.push(Span::styled(
            format!(" {action}   "),
            Style::default().fg(DIM),
        ));
    }
    spans
}

fn totals(diff: &Diff) -> (u32, u32) {
    diff.files().iter().fold((0, 0), |(added, removed), file| {
        (added + file.added, removed + file.removed)
    })
}

/// The one-letter change marker the file picker shows.
fn file_status(file: &File) -> (char, Color) {
    match (&file.old_path, &file.new_path) {
        (None, Some(_)) => ('A', ADDED_FG),
        (Some(_), None) => ('D', REMOVED_FG),
        (Some(old), Some(new)) if old != new => ('R', ACCENT),
        _ => ('M', DIM),
    }
}

/// The files the picker lists for a search. An empty search keeps every file.
fn filtered_files(diff: &Diff, query: &str) -> Vec<usize> {
    let needle = query.to_lowercase();
    diff.files()
        .iter()
        .enumerate()
        .filter(|(_, file)| needle.is_empty() || file.display().to_lowercase().contains(&needle))
        .map(|(index, _)| index)
        .collect()
}

/// The function or context Git prints after a hunk header.
fn hunk_note(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("@@")?;
    let at = rest.find("@@")?;
    let note = rest[at + 2..].trim();
    (!note.is_empty()).then_some(note)
}

fn cell_width(symbol: &str, column: usize) -> usize {
    if symbol == "\t" {
        4 - column % 4
    } else if symbol.contains(char::is_control) {
        0
    } else {
        symbol.cell_width() as usize
    }
}

fn cells(text: &str) -> usize {
    text.graphemes(true)
        .fold(0, |col, symbol| col + cell_width(symbol, col))
}

/// Find the continuation starts without copying text or flattening styles.
fn wrap_line(breaks: &mut Vec<TextOffset>, text: &str, width: usize) -> std::ops::Range<usize> {
    let first = breaks.len();
    // Bytes bound display cells except for tab expansion.
    if width == 0 || (text.len() <= width && !text.as_bytes().contains(&b'\t')) {
        return first..first;
    }
    let mut next = TextOffset::default();
    let mut start = next;
    let mut word_end: Option<TextOffset> = None;
    for symbol in text.graphemes(true) {
        let cells = cell_width(symbol, next.column);
        let end = next.column + cells;
        if cells != 0
            && end - start.display_column() > width
            && next.column > start.display_column()
        {
            start = word_end
                .take()
                .filter(|at| {
                    at.display_column() > start.display_column()
                        && end - at.display_column() <= width
                })
                .unwrap_or(next);
            breaks.push(start);
        }
        if symbol == "\t" {
            while end - start.display_column() > width {
                start = TextOffset {
                    tab_skip: start.display_column() + width - next.column,
                    ..next
                };
                breaks.push(start);
            }
        }
        next.byte += symbol.len();
        next.character += symbol.chars().count();
        next.column = end;
        if cells != 0 && symbol.chars().all(char::is_whitespace) {
            word_end = Some(next);
        }
    }
    first..breaks.len()
}

/// Appends the visible part of a fragment to `spans`, skipping `start`
/// columns from its origin and stopping after `avail` columns.
#[allow(clippy::too_many_arguments)]
fn text_spans(
    spans: &mut Vec<Span<'static>>,
    text: &str,
    origin: TextOffset,
    start: usize,
    avail: usize,
    base: Style,
    kinds: Option<&[syntax::Kind]>,
    emphasis: &[std::ops::Range<usize>],
    word: Color,
    selection: Option<Color>,
    mut highlights: Option<&mut Highlights<'_>>,
) -> usize {
    let start = origin.display_column().saturating_add(start);
    let end = start.saturating_add(avail);
    let mut column = origin.column;
    let mut used = 0;
    let mut char_index = origin.character;
    for (byte, symbol) in text.grapheme_indices(true) {
        if column >= end {
            break;
        }
        let at = char_index;
        char_index += symbol.chars().count();
        let width = cell_width(symbol, column);
        let from = column;
        column += width;
        let visible = column.min(end).saturating_sub(from.max(start));
        if visible == 0 {
            continue;
        }
        let mut style = base;
        if let Some(kinds) = kinds
            && let Some(kind) = kinds.get(at)
        {
            style = style.patch(crate::render::code_style(*kind));
        }
        if emphasis.iter().any(|range| range.contains(&at)) {
            style = style.bg(word);
        }
        if let Some(selection) = selection {
            style = style.bg(selection);
        }
        if let Some(highlights) = &mut highlights {
            let byte = origin.byte + byte;
            style = highlights.paint(style, byte, byte + symbol.len());
        }
        if symbol != "\t" && visible < width && avail < width {
            // The pane is narrower than this glyph, so no scroll can reveal it.
            push_text(spans, style, &"…".repeat(visible));
        } else if symbol == "\t" || visible < width {
            // A clipped wide glyph can't be drawn in half. Keep its visible cells in place.
            push_text(spans, style, &" ".repeat(visible));
        } else {
            push_text(spans, style, symbol);
        }
        used += visible;
    }
    used
}

fn push_text(spans: &mut Vec<Span<'static>>, style: Style, text: &str) {
    if let Some(last) = spans.last_mut()
        && last.style == style
        && let std::borrow::Cow::Owned(content) = &mut last.content
    {
        content.push_str(text);
        return;
    }
    spans.push(Span::styled(text.to_owned(), style));
}

/// Marks a file heading as folded: its bar turns into a closed arrow.
fn fold_heading(line: &mut Line<'static>) {
    if let Some(bar) = line.spans.first_mut() {
        bar.content = " ▸ ".into();
    }
}

/// Pads a band row to the full width with its background still drawn.
fn clip(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cells = ch.width().unwrap_or(0);
        if used + cells > width.saturating_sub(1) && width > 0 {
            out.push('…');
            break;
        }
        out.push(ch);
        used += cells;
    }
    out
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() && cells(&line) + 1 + cells(word) > width {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines
}

/// The keys as `[keys.diff]` binds them, so a rebound key shows here too.
fn draw_help(f: &mut Frame, area: Rect, ink: Option<art::Ink>, all: &KeysConfig) -> Rect {
    let keymap = &all.diff;
    use DiffAction as A;
    let keys = |actions: &[DiffAction]| {
        if actions == [A::Ask] && !crate::Feature::Agents.enabled() {
            String::new()
        } else {
            keymap.labels(actions)
        }
    };
    let rows = [
        (keys(&[A::Down, A::Up]), "move between code lines"),
        (
            keys(&[A::HalfPageDown, A::HalfPageUp]),
            "half page down or up",
        ),
        (keys(&[A::PageDown, A::PageUp]), "page down or up"),
        (keys(&[A::First, A::Last]), "first or last line"),
        (
            keys(&[
                A::PreviousFile,
                A::NextFile,
                A::PreviousHunk,
                A::NextHunk,
                A::Files,
            ]),
            "previous or next file or hunk, or pick a file",
        ),
        (
            keys(&[A::Fold, A::Unfold]),
            "fold this file to its heading, or open it",
        ),
        (
            keys(&[A::Find, A::NextMatch, A::PreviousMatch]),
            "find text in code, next or previous match",
        ),
        (
            keys(&[A::Outline, A::OutlineWindow]),
            "outline of every file beside the diff, or over it",
        ),
        (
            all.outline
                .labels(&[OutlineAction::Narrower, OutlineAction::Wider]),
            "outline open: narrow or widen its sidebar (or drag its edge)",
        ),
        (
            keys(&[A::Select]),
            "visual mode; move to select, esc clears",
        ),
        (
            keys(&[A::Edit]),
            "open this line in your editor (local diffs)",
        ),
        (keys(&[A::Comment]), "comment on the line or selection"),
        (
            keys(&[A::Ask]),
            "ask the agent about the line or selection (⇧⌘A in Rex)",
        ),
        (keys(&[A::Comments]), "comments: jump, resend, delete, post"),
        (
            keys(&[A::Overview]),
            "overview of every file, with notes and viewed marks",
        ),
        (
            keys(&[A::FileNote, A::GlobalNote]),
            "note on this file or the whole change",
        ),
        (
            keys(&[A::Viewed]),
            "mark this file viewed and fold it (again: not viewed)",
        ),
        (
            keys(&[A::SendReview]),
            "send drafts and notes as one review, with a verdict",
        ),
        (
            keys(&[A::Copy, A::CopyAll]),
            "copy this range or every comment",
        ),
        (
            keys(&[A::OtherSide, A::Reload]),
            "other side of the diff, or reload",
        ),
        (keys(&[A::Layout]), "split or inline layout"),
        // One row for both, so the help still fits a 24-row terminal.
        (
            keys(&[A::Wrap, A::ScrollLeft, A::ScrollRight]),
            "wrap long lines, or scroll sideways (wheel too)",
        ),
        (keys(&[A::ScrollReset]), "scroll back to the left edge"),
        (
            keys(&[A::Help, A::Quit, A::QuitNow]),
            "this help, quit, quit at once",
        ),
    ];
    let column = rows
        .iter()
        .map(|(key, _)| unicode_width::UnicodeWidthStr::width(key.as_str()) + 1)
        .max()
        .unwrap_or(0)
        .max(16);
    let mut lines: Vec<Line> = rows
        .into_iter()
        // An action left with no key has nothing to show.
        .filter(|(key, _)| !key.is_empty())
        .map(|(key, what)| {
            Line::from(vec![
                Span::styled(
                    format!(" {}", crate::keymap::pad_end(&key, column)),
                    Style::default().fg(ACCENT),
                ),
                Span::styled(what, Style::default()),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        format!(
            " {}, write, Enter saves the comment on that line.",
            keymap.first(A::Comment)
        ),
        Style::default().fg(DIM),
    )));
    lines.push(Line::from(Span::styled(
        if crate::Feature::Agents.enabled() {
            " Ctrl+Enter pastes it into the agent pane · Alt+Enter adds a line."
        } else {
            " Alt+Enter adds a line."
        },
        Style::default().fg(DIM),
    )));
    lines.push(Line::from(Span::styled(
        " Ctrl+G posts to GitHub · Esc cancels. `leaf comments` lists them.",
        Style::default().fg(DIM),
    )));
    panel(f, area, ink, "keys", lines, 78)
}

fn panel(
    f: &mut Frame,
    area: Rect,
    ink: Option<art::Ink>,
    title: &str,
    lines: Vec<Line<'static>>,
    width: u16,
) -> Rect {
    let width = width.saturating_add(6).min(area.width);
    let height = (lines.len() as u16).saturating_add(2).min(area.height);
    let rect = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    f.render_widget(Clear, rect);
    if let Some(ink) = ink {
        art::surface(f.buffer_mut(), rect, ink);
        art::shadow(f.buffer_mut(), rect, ink);
    }
    let block = Block::bordered()
        .border_style(Style::default().fg(DIM))
        .title(Line::from(format!(" {title} ")).style(Style::default().fg(DIM)));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    if inner.height > 0 {
        let body = Rect {
            x: inner.x + 2,
            y: inner.y,
            width: inner.width.saturating_sub(4),
            height: inner.height,
        };
        f.render_widget(Paragraph::new(lines), body);
    }
    rect
}

// The outline: the diff's files as a tree beside the diff or over it, and the
// way between its entries.

impl App {
    fn form(&self) -> Option<OutlineForm> {
        debug_assert!(
            self.outline.is_some() || !matches!(self.dialog, Dialog::Outline),
            "the outline window is open with no tree"
        );
        self.outline
            .as_ref()
            .map(|open| open.form(matches!(self.dialog, Dialog::Outline)))
    }

    fn close_outline(&mut self) {
        self.outline = None;
        if matches!(self.dialog, Dialog::Outline) {
            self.dialog = Dialog::None;
        }
    }

    /// `t`/`T`: toggle the outline beside the diff or over it. The form
    /// already shown closes; the other form switches to it, tree and all.
    fn toggle_outline(&mut self, form: OutlineForm) {
        if self.form() == Some(form) {
            self.close_outline();
            return;
        }
        if form == OutlineForm::Sidebar && self.view.width < OUTLINE_MIN_SCREEN {
            self.toast("The screen is too narrow for the outline");
            return;
        }
        if self.outline.is_none() {
            let nodes = outline::from_diff_files(self.loaded.diff.files());
            if nodes.is_empty() {
                self.toast("This diff has no files");
                return;
            }
            self.outline = Some(
                OpenOutline::new(outline::Outline::new(nodes)).with_keys(self.keys.outline.clone()),
            );
        }
        // Only the outline's own window can be open here: any other dialog
        // would have taken the key.
        self.dialog = match form {
            OutlineForm::Sidebar => Dialog::None,
            OutlineForm::Window => Dialog::Outline,
        };
    }

    /// The cursor also moves without a key: by a reload. The tree itself is brought
    /// in where the reload lands.
    fn sync_outline(&mut self) {
        let here = self.outline_here();
        if let Some(open) = self.outline.as_mut() {
            open.follows(here);
        }
    }

    /// The cursor's file; with no file under it, the first entry that goes somewhere.
    fn outline_here(&self) -> Option<usize> {
        let open = self.outline.as_ref()?;
        self.current_file()
            .and_then(|file| open.tree.at(outline::Locator::Diff(file)))
            .or_else(|| {
                open.tree
                    .nodes
                    .iter()
                    .position(|node| node.locator.is_some())
            })
    }

    fn outline_go(&mut self, node: usize) {
        let locator = self
            .outline
            .as_ref()
            .and_then(|open| open.tree.nodes[node].locator);
        if let Some(outline::Locator::Diff(index)) = locator {
            self.overview = None;
            self.open_file(index);
            // The file starts at the top of the diff, its name and first hunk above the cursor.
            let heading = self.screen_line(self.heading_start(self.cursor));
            self.scroll = heading.min(self.max_scroll());
        }
    }

    fn outline_key(&mut self, key: KeyEvent) -> bool {
        // Before the next draw: a jump earlier in this batch of keys must be seen by the next.
        self.sync_outline();
        let rows = match self.form() {
            Some(OutlineForm::Window) => self.view.height.saturating_sub(7),
            _ => self.view.height.saturating_sub(2),
        };
        let Some((taken, ask)) = self.outline.as_mut().map(|open| open.key(&key, rows)) else {
            return false;
        };
        match ask {
            Some(Ask::Close) => self.close_outline(),
            Some(Ask::Show(form)) => self.toggle_outline(form),
            Some(Ask::Go(Some(node))) => self.outline_go(node),
            Some(Ask::Resize { wider }) => {
                self.outline_columns = outline::resized(self.outline_columns, wider);
            }
            Some(Ask::Go(None)) | None => {}
        }
        taken
    }

    fn draw_outline_side(&self, f: &mut Frame, area: Rect) {
        let here = self.outline_here();
        let Some(open) = self.outline.as_ref() else {
            return;
        };
        let rows = (area.height as usize).saturating_sub(2);
        let lines = self.outline_lines(open, here, rows);
        let body = Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            ..area
        };
        f.render_widget(Paragraph::new(lines), body);
        let edge = Rect {
            x: (area.x + area.width).saturating_sub(1),
            width: 1,
            ..area
        };
        f.render_widget(Paragraph::new(outline::edge(area.height)), edge);
    }

    fn draw_outline_window(&self, f: &mut Frame, area: Rect) -> Rect {
        let here = self.outline_here();
        let Some(open) = self.outline.as_ref() else {
            return Rect::default();
        };
        let rows = (area.height as usize).saturating_sub(8);
        let lines = self.outline_lines(open, here, rows);
        let width = lines
            .iter()
            .map(|line| line.width() as u16)
            .max()
            .unwrap_or(0);
        panel(f, area, self.look.ink(), "Outline", lines, width)
    }

    fn outline_lines(
        &self,
        open: &OpenOutline,
        here: Option<usize>,
        rows: usize,
    ) -> Vec<Line<'static>> {
        open.lines(
            here,
            rows,
            "No files in this diff.",
            |entry, style, picked| match entry.locator {
                Some(outline::Locator::Diff(index)) => {
                    self.file_spans(index, &entry.label, style, picked)
                }
                _ => vec![Span::styled(format!("{}/", entry.label), style)],
            },
        )
    }

    /// The notes come from the file's own index, not from a row on the panel.
    fn file_spans(
        &self,
        index: usize,
        label: &str,
        style: Style,
        picked: bool,
    ) -> Vec<Span<'static>> {
        let diff = &self.loaded.diff;
        let Some(file) = diff.file(index) else {
            return vec![Span::styled(label.to_owned(), style)];
        };
        let viewed = self.notes.is_viewed(diff, index);
        let old = file.old_path.as_deref().filter(|old| *old != file.path());
        let comments =
            self.draft_comments_in(file.path()) + old.map_or(0, |old| self.draft_comments_in(old));
        let notes = comments + usize::from(self.notes.files.contains_key(file.path()));
        let mark = match (viewed, notes > 0) {
            (_, true) => "●",
            (true, false) => "✓",
            (false, false) => " ",
        };
        let (status, color) = file_status(file);
        let tint = |color: Color| {
            if picked { style } else { style.fg(color) }
        };
        let mut spans = vec![
            Span::styled(
                format!("{mark} "),
                tint(if notes > 0 { ACCENT } else { DIM }),
            ),
            Span::styled(format!("{status} "), tint(color)),
            Span::styled(label.to_owned(), if viewed { tint(DIM) } else { style }),
        ];
        if file.added > 0 || file.removed > 0 {
            spans.push(Span::styled(format!(" +{}", file.added), tint(ADDED_FG)));
            spans.push(Span::styled(
                format!(" −{}", file.removed),
                tint(REMOVED_FG),
            ));
        }
        if let Some(note) = &file.note {
            spans.push(Span::styled(format!(" · {note}"), tint(DIM)));
        }
        spans
    }
}

impl App {
    fn wait_duration(&self) -> Option<Duration> {
        let wait = if self.job.is_some() {
            Some(Duration::from_millis(40))
        } else if let Some(toast) = &self.toast {
            Some(toast.until.saturating_duration_since(Instant::now()))
        } else if self.pending_highlight {
            Some(Duration::from_millis(16))
        } else {
            None
        };
        let mut due = self.look.due();
        if self.auto_refresh && self.job.is_none() && self.can_refresh() {
            let refresh = self
                .loaded
                .request
                .refresh_interval()
                .saturating_sub(self.polled.elapsed());
            due = due.min(refresh);
        }
        Some(wait.map_or(due, |wait| wait.min(due)))
    }
}

// Margin: the overview of every file, file and global notes, viewed marks,
// and the one review `S` sends.

impl App {
    /// How many notes the review would send now.
    fn unsent(&self) -> usize {
        self.notes.count()
            + self
                .comments
                .iter()
                .filter(|saved| saved.comment.state == State::Draft)
                .count()
    }

    fn persist_notes(&mut self) {
        let json = self.notes.to_json();
        (self.save_notes)(json.as_deref());
    }

    /// Keeps file notes under the paths the diff shows now.
    fn follow_renames(&mut self) {
        if self.notes.follow_renames(&self.loaded.diff) {
            self.persist_notes();
        }
    }

    /// `q` reviewing with notes unsent asks for a second `q`, so they aren't
    /// left behind by accident. They're kept either way.
    fn ask_quit(&mut self) {
        let unsent = self.unsent();
        if self.sends == Sends::Return && unsent > 0 && !self.quit_armed {
            self.quit_armed = true;
            let notes = if unsent == 1 { "1 note" } else { "notes" };
            // The overview has keys of its own; the hint names the ones in force.
            let (send, quit) = if self.overview.is_some() {
                let keys = &self.keys.diff_overview;
                (
                    keys.first(OverviewAction::SendReview),
                    keys.first(OverviewAction::Quit),
                )
            } else {
                let keys = &self.keys.diff;
                (
                    keys.first(DiffAction::SendReview),
                    keys.first(DiffAction::Quit),
                )
            };
            self.toast(format!(
                "{notes} not sent yet: {send} sends the review, {quit} again quits and keeps them"
            ));
        } else {
            self.quit = true;
        }
    }

    fn show_overview(&mut self) {
        if self.loaded.diff.files().is_empty() {
            self.toast("This diff has no files");
            return;
        }
        let row = self.current_file().map_or(1, |file| file + 1);
        self.overview = Some(row);
    }

    fn overview_rows(&self) -> usize {
        self.loaded.diff.files().len() + 1
    }

    /// The file the overview row picks, or `None` on the global row.
    fn overview_file(&self) -> Option<usize> {
        self.overview.and_then(|row| row.checked_sub(1))
    }

    fn overview_key(&mut self, key: KeyEvent) {
        let Some(selected) = self.overview else {
            return;
        };
        let last = self.overview_rows() - 1;
        let action = self.keys.diff_overview.actions(&key).first().copied();
        if action != Some(OverviewAction::Quit) {
            self.quit_armed = false;
        }
        let Some(action) = action else {
            return;
        };
        match action {
            OverviewAction::QuitNow => self.quit = true,
            OverviewAction::Down => self.overview = Some((selected + 1).min(last)),
            OverviewAction::Up => self.overview = Some(selected.saturating_sub(1)),
            OverviewAction::First => self.overview = Some(0),
            OverviewAction::Last => self.overview = Some(last),
            OverviewAction::Open => match self.overview_file() {
                Some(file) => {
                    self.overview = None;
                    self.open_file(file);
                }
                None => self.edit_global_note(),
            },
            OverviewAction::FileNote => match self.overview_file() {
                Some(file) => self.edit_file_note(Some(file)),
                None => self.edit_global_note(),
            },
            OverviewAction::GlobalNote => self.edit_global_note(),
            OverviewAction::Viewed => {
                if let Some(file) = self.overview_file() {
                    self.toggle_viewed(Some(file));
                }
            }
            OverviewAction::DeleteNote => match self.overview_file() {
                Some(file) => {
                    let path = self.loaded.diff.files()[file].path().to_owned();
                    if self.notes.files.remove(&path).is_some() {
                        self.persist_notes();
                        self.toast("File note deleted");
                    }
                }
                None => {
                    if self.notes.global.take().is_some() {
                        self.persist_notes();
                        self.toast("Global note deleted");
                    }
                }
            },
            OverviewAction::SendReview => self.open_verdict(),
            OverviewAction::Comments => self.show_comments(),
            OverviewAction::Help => self.dialog = Dialog::Help,
            // A review opened from `leaf review` starts on the overview, so
            // escape there asks to quit rather than show the diff.
            OverviewAction::Close => {
                if self.sends == Sends::Return && key.code == KeyCode::Esc {
                    self.ask_quit();
                } else {
                    self.overview = None;
                }
            }
            OverviewAction::Quit => self.ask_quit(),
        }
    }

    /// Writes the note on file `file`, or the file under the cursor.
    fn edit_file_note(&mut self, file: Option<usize>) {
        let Some(file) = file.or_else(|| self.current_file()) else {
            self.toast("Move to a file first");
            return;
        };
        let Some(path) = self.loaded.diff.file(file).map(|f| f.path().to_owned()) else {
            return;
        };
        let text = self.notes.files.get(&path).cloned().unwrap_or_default();
        self.note_editor = Some(NoteEditor {
            target: NoteTarget::File(path),
            text: TextBox::with(&text),
        });
    }

    fn edit_global_note(&mut self) {
        self.note_editor = Some(NoteEditor {
            target: NoteTarget::Global,
            text: TextBox::with(&self.notes.global.clone().unwrap_or_default()),
        });
    }

    fn editor_key(&mut self, key: KeyEvent) {
        let Some(editor) = self.note_editor.as_mut() else {
            return;
        };
        let ctrl_enter =
            key.code == KeyCode::Enter && key.modifiers.contains(KeyModifiers::CONTROL);
        let edit = if ctrl_enter {
            textbox::Edit::Save
        } else {
            editor.text.key(&key)
        };
        match edit {
            textbox::Edit::Typed => {}
            textbox::Edit::Cancel => {
                self.note_editor = None;
                self.toast("Note discarded");
            }
            textbox::Edit::Save => {
                let Some(editor) = self.note_editor.take() else {
                    return;
                };
                let text = editor.text.text();
                let message = match &editor.target {
                    NoteTarget::Global => {
                        self.notes.set_global(&text);
                        if self.notes.global.is_some() {
                            "Global note saved"
                        } else {
                            "Global note cleared"
                        }
                    }
                    NoteTarget::File(path) => {
                        self.notes.set_file(path, &text);
                        if self.notes.files.contains_key(path) {
                            "File note saved"
                        } else {
                            "File note cleared"
                        }
                    }
                };
                self.persist_notes();
                self.toast(message);
            }
        }
    }

    fn toggle_viewed(&mut self, file: Option<usize>) {
        let Some(file) = file.or_else(|| self.current_file()) else {
            return;
        };
        let viewed = self.notes.toggle_viewed(&self.loaded.diff, file);
        self.persist_notes();
        self.refresh_viewed();
        // A viewed file folds out of the way; unmarked, it opens again.
        self.set_folded(file, viewed);
        let count = self.loaded.diff.files().len();
        let seen = self.viewed.len();
        self.toast(if viewed {
            format!("Viewed · {seen} of {count} files")
        } else {
            format!("Not viewed · {seen} of {count} files")
        });
    }

    fn open_verdict(&mut self) {
        self.dialog = Dialog::Verdict;
    }

    fn verdict_key(&mut self, key: KeyEvent) {
        match self.keys.verdict.actions(&key).first() {
            Some(VerdictAction::Approve) => self.send_review(Verdict::Approve),
            Some(VerdictAction::ApproveWithNotes) => self.send_review(Verdict::ApproveWithNotes),
            Some(VerdictAction::RequestChanges) => self.send_review(Verdict::RequestChanges),
            Some(VerdictAction::Cancel) => self.dialog = Dialog::None,
            None => {}
        }
    }

    fn review_subject(&self) -> String {
        self.loaded.label.clone()
    }

    fn send_review(&mut self, asked: Verdict) {
        self.dialog = Dialog::None;
        let review = diffreview::build(
            &self.loaded.diff,
            &self.review_subject(),
            &self.notes,
            &self.comments,
        );
        if asked == Verdict::RequestChanges && !review.has_notes() {
            let keys = &self.keys.diff;
            self.fail(format!(
                "Add a note first ({} on lines, {} on a file, {} for the whole change), so the agent knows what to change.",
                keys.first(DiffAction::Comment),
                keys.first(DiffAction::FileNote),
                keys.first(DiffAction::GlobalNote),
            ));
            return;
        }
        let verdict = review.verdict(asked);
        let text = review.render(asked);
        match self.sends {
            Sends::Return => {
                self.outcome = Some(Outcome::Sent { verdict, text });
                self.mark_sent();
                self.quit = true;
            }
            Sends::Agent => match (self.deliver)(&text) {
                Ok(agent) => {
                    self.mark_sent();
                    self.toast(format!(
                        "Review ({}) sent to {}",
                        verdict.label(),
                        agent.describe()
                    ));
                }
                Err(e) => {
                    self.copy = Some(text);
                    self.fail(e.to_string());
                }
            },
        }
    }

    /// The draft comments and the notes went out with the review.
    fn mark_sent(&mut self) {
        let drafts: Vec<usize> = self
            .comments
            .iter()
            .enumerate()
            .filter(|(_, saved)| saved.comment.state == State::Draft)
            .map(|(index, _)| index)
            .collect();
        for index in drafts {
            self.set_state(index, State::Agent);
        }
        self.notes.sent();
        self.persist_notes();
    }

    fn draft_comments_in(&self, path: &str) -> usize {
        self.comments
            .iter()
            .filter(|saved| {
                saved.comment.state == State::Draft && saved.comment.anchor.file == path
            })
            .count()
    }

    fn draw_overview(&mut self, f: &mut Frame, area: Rect, selected: usize) {
        if area.height == 0 {
            return;
        }
        let diff = &self.loaded.diff;
        let files = diff.files();
        let (added, removed) = totals(diff);
        let width = area.width as usize;
        let mut lines: Vec<Line<'static>> = Vec::new();
        let title = format!(" Review · {}", self.review_subject());
        let stats = format!("{} files  +{added} −{removed} ", files.len());
        let pad = width.saturating_sub(cells(&title) + cells(&stats));
        lines.push(Line::from(vec![
            Span::styled(
                clip(&title, width.saturating_sub(cells(&stats))),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(" ".repeat(pad)),
            Span::styled(stats, Style::default().fg(DIM)),
        ]));
        lines.push(Line::from(""));
        let pick = |row: usize| {
            if row == selected {
                Style::default().bg(self.palette.focus)
            } else {
                Style::default()
            }
        };
        let global = match &self.notes.global {
            Some(note) => format!(
                "   Whole change  {}",
                note.lines().next().unwrap_or_default()
            ),
            None if selected == 0 => format!(
                "   Whole change · {} adds a note on all of it",
                self.keys.diff_overview.first(OverviewAction::FileNote)
            ),
            None => "   Whole change".to_owned(),
        };
        let global_style = if self.notes.global.is_some() {
            pick(0).fg(ACCENT)
        } else {
            pick(0).fg(DIM)
        };
        lines.push(Line::from(Span::styled(
            format!("{:<width$}", clip(&global, width)),
            global_style,
        )));
        lines.push(Line::from(""));
        let path_width = files
            .iter()
            .map(|file| cells(&file.display()) + 1)
            .max()
            .unwrap_or(0)
            .min(width.saturating_sub(34).max(12));
        // Rows for files, scrolled to keep the picked one on screen.
        let room = (area.height as usize).saturating_sub(lines.len());
        let first = selected
            .saturating_sub(1)
            .saturating_sub(room.saturating_sub(1))
            .min(files.len().saturating_sub(room));
        for (index, file) in files.iter().enumerate().skip(first).take(room) {
            let row = index + 1;
            let viewed = self.viewed.contains(&index);
            let old = file.old_path.as_deref().filter(|old| *old != file.path());
            let has_note = self.notes.files.contains_key(file.path());
            let comments = self.draft_comments_in(file.path())
                + old.map_or(0, |old| self.draft_comments_in(old));
            let notes = comments + usize::from(has_note);
            let (status, color) = file_status(file);
            let mark = match (viewed, notes > 0) {
                (_, true) => "●",
                (true, false) => "✓",
                (false, false) => " ",
            };
            let notes_label = match notes {
                0 => String::new(),
                1 => "1 note".to_owned(),
                n => format!("{n} notes"),
            };
            let style = pick(row);
            let mut spans = vec![
                Span::styled(
                    format!(" {mark} "),
                    style.fg(if notes > 0 { ACCENT } else { DIM }),
                ),
                Span::styled(format!("{status} "), style.fg(color)),
                Span::styled(
                    format!("{:<path_width$}", clip(&file.display(), path_width)),
                    if viewed { style.fg(DIM) } else { style },
                ),
                Span::styled(
                    format!("  {:>6}", format!("+{}", file.added)),
                    style.fg(ADDED_FG),
                ),
                Span::styled(
                    format!(" {:>6}", format!("−{}", file.removed)),
                    style.fg(REMOVED_FG),
                ),
                Span::styled(format!("  {notes_label:<9}"), style.fg(ACCENT)),
            ];
            let used: usize = spans.iter().map(|span| cells(&span.content)).sum();
            spans.push(Span::styled(" ".repeat(width.saturating_sub(used)), style));
            lines.push(Line::from(spans));
        }
        f.render_widget(Clear, area);
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_note_editor(&self, f: &mut Frame, area: Rect) -> Rect {
        let Some(editor) = &self.note_editor else {
            return Rect::default();
        };
        let title = match &editor.target {
            NoteTarget::Global => " Global note on the whole change ".to_owned(),
            NoteTarget::File(path) => format!(" Note on {path} "),
        };
        // One cell short of the inside, so a cursor at the end of a full line fits.
        let inner_width = area.width.saturating_sub(3).max(1) as usize;
        let rows = editor.text.wrap(inner_width).0.len();
        let height = (rows as u16 + 2)
            .clamp(3, (area.height / 2 + 1).max(3))
            .min(area.height);
        let rect = Rect {
            x: area.x,
            y: area.bottom().saturating_sub(height),
            width: area.width,
            height,
        };
        f.render_widget(Clear, rect);
        let block = Block::bordered()
            .border_style(Style::default().fg(ACCENT))
            .title(Line::from(title).style(Style::default().fg(ACCENT)));
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        f.render_widget(
            Paragraph::new(editor.text.lines(inner_width, inner.height as usize)),
            inner,
        );
        rect
    }

    fn draw_verdict(&self, f: &mut Frame, area: Rect) -> Rect {
        let unsent = self.unsent();
        let notes = match unsent {
            0 => "no notes".to_owned(),
            1 => "1 note".to_owned(),
            n => format!("{n} notes"),
        };
        let to = match self.sends {
            Sends::Return => "the agent that asked",
            Sends::Agent => "the agent pane",
        };
        let keys = &self.keys.verdict;
        let key = |action| {
            Span::styled(
                format!(" {} ", keys.first(action)),
                Style::default().fg(ACCENT),
            )
        };
        let lines = vec![
            Line::from(Span::styled(
                format!("Send {notes} to {to}"),
                Style::default().add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(vec![
                key(VerdictAction::Approve),
                Span::raw(if unsent > 0 {
                    "approve, with these notes"
                } else {
                    "approve"
                }),
            ]),
            Line::from(vec![
                key(VerdictAction::ApproveWithNotes),
                Span::raw("approve with notes"),
            ]),
            Line::from(vec![
                key(VerdictAction::RequestChanges),
                Span::raw("request changes"),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                format!("{} keeps reviewing", keys.first(VerdictAction::Cancel)),
                Style::default().fg(DIM),
            )),
        ];
        panel(f, area, self.look.ink(), "send review", lines, 40)
    }
}

// PART4

#[cfg(test)]
mod tests {
    use super::*;

    use crate::diff::Origin;
    use crossterm::event::{KeyEventKind, KeyEventState, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;

    const PATCH: &str = "\
diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -10,3 +10,4 @@ fn main() {
 let a = 1;
-let b = 2;
+let b = 3;
+let c = 4;
 }
";

    const TWO_FILES: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,1 +1,1 @@
-old
+new
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ b/b.rs
@@ -1,1 +1,1 @@
-one
+two
";

    pub(super) fn loaded(patch: &str) -> Loaded {
        Loaded {
            diff: Diff::parse(patch.to_owned()),
            title: "leaf diff · test".to_owned(),
            key: "diff:test".to_owned(),
            label: "test".to_owned(),
            request: Request {
                origin: Origin::Patch {
                    path: PathBuf::from("/tmp/test.diff"),
                },
                repo: None,
                paths: Vec::new(),
            },
            github: None,
            branch: Some("main".to_owned()),
        }
    }

    const SHIFTED: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,3 +1,4 @@
 fn main() {
-    let total = sum(items);
+
+    let total = sum(items) + tax;
 }
";

    #[test]
    fn only_visible_hunks_waiting_for_color_schedule_another_frame() {
        let patch = "diff --git a/a.rs b/a.rs\n@@ -1 +1 @@\n-one\n+two\n@@ -10 +10 @@\n-3\n+4\n";
        let mut app = App::new(loaded(patch), Options::default());
        draw(&mut app, 120, 30);
        assert!(app.pending_highlight);
        draw(&mut app, 120, 30);
        assert!(!app.pending_highlight);
        app.highlight.clear();
        app.show_overview();
        draw(&mut app, 120, 30);
        assert!(!app.pending_highlight);
        assert!(app.highlight.is_empty());
    }

    #[test]
    fn display_rows_keep_both_sides_and_the_first_heading_in_sixteen_bytes() {
        assert!(std::mem::size_of::<SplitRow>() <= 16);
        assert!(std::mem::size_of::<Placement>() <= 8);
        assert_eq!(RowSlot::new(None).get(), None);
        for row in [0, 1, 1_000_000, u32::MAX as usize - 1] {
            assert_eq!(RowSlot::new(Some(row)).get(), Some(row));
        }
    }

    #[test]
    fn paired_rows_are_symmetric_in_both_layouts_and_stop_at_hunk_boundaries() {
        let patch = "diff --git a/a.rs b/a.rs\n@@ -1,3 +1,2 @@\n-one\n-two\n-three\n+1\n+2\n@@ -10 +9 @@\n-ten\n+10\n";
        let diff = Diff::parse(patch.to_owned());
        for layout in [Layout::Inline, Layout::Split] {
            let split = Split::new(&diff, layout, &HashSet::new());
            for (old, new) in [(2, 5), (3, 6), (8, 9)] {
                assert_eq!(split.partner(old), Some(new));
                assert_eq!(split.partner(new), Some(old));
            }
            assert_eq!(split.partner(4), None);
            assert_eq!(split.partner(7), None);
            assert_eq!(split.partner(10), None);
        }
    }

    #[test]
    fn a_missing_newline_marker_keeps_the_next_rows_syntax_at_its_own_offset() {
        let diff = Diff::parse("diff --git a/a.rs b/a.rs\n@@ -1 +1 @@\n-// café\n\\ No newline at end of file\n+fn f() {}\n".into());
        let file = &diff.files()[0];
        let colors = HunkColors::new(&diff, file, &file.hunks[0]).unwrap();
        assert_eq!(colors.line(2), [syntax::Kind::Comment; 7]);
        assert!(colors.line(3).is_empty());
        assert_eq!(colors.line(4)[0], syntax::Kind::Keyword);
    }

    #[test]
    fn a_line_inserted_above_an_edit_pairs_the_edit_with_its_old_line() {
        let diff = Diff::parse(SHIFTED.to_owned());
        let split = Split::new(&diff, Layout::Split, &HashSet::new());
        let rows: Vec<(Option<&str>, Option<&str>)> = split
            .lines()
            .iter()
            .filter(|line| line.band.is_none())
            .map(|line| {
                (
                    line.left.map(|row| diff.content(row)),
                    line.right.map(|row| diff.content(row)),
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (Some("fn main() {"), Some("fn main() {")),
                (None, Some("")),
                (
                    Some("    let total = sum(items);"),
                    Some("    let total = sum(items) + tax;")
                ),
                (Some("}"), Some("}")),
            ]
        );
    }

    #[test]
    fn a_comment_on_a_shifted_pair_hangs_off_its_own_lines_only() {
        let mut app = App::new(loaded(SHIFTED), Options::default());
        let diff = &app.loaded.diff;
        let edit = app
            .split
            .lines()
            .iter()
            .position(|line| {
                line.right
                    .is_some_and(|row| diff.content(row).ends_with("+ tax;"))
            })
            .unwrap_or(usize::MAX);
        app.cursor = edit;
        app.compose(Purpose::Comment);
        let anchor = app.composer.as_ref().map(|c| c.anchor.clone());
        assert_eq!(
            anchor.map(|a| (a.side, a.start_line, a.end_line)),
            Some((Side::New, 3, 3))
        );
    }

    #[test]
    fn emphasis_marks_the_changed_words_of_the_paired_line_in_both_layouts() {
        for layout in [Layout::Split, Layout::Inline] {
            let mut app = App::new(
                loaded(SHIFTED),
                Options {
                    layout,
                    ..Options::default()
                },
            );
            let rows = app.loaded.diff.rows().to_vec();
            let row = |kind: RowKind, nth: usize| {
                rows.iter()
                    .enumerate()
                    .filter(|(_, r)| r.kind == kind)
                    .nth(nth)
                    .map(|(i, _)| i)
                    .unwrap_or(usize::MAX)
            };
            assert!(app.emphasis(row(RowKind::Removed, 0)).is_empty());
            assert!(app.emphasis(row(RowKind::Added, 0)).is_empty());
            assert_eq!(app.emphasis(row(RowKind::Added, 1)), vec![26..32]);
            app.toggle_layout();
            assert_eq!(app.emphasis(row(RowKind::Added, 1)), vec![26..32]);
        }
    }

    fn app() -> App {
        let mut app = App::new(loaded(PATCH), Options::default());
        app.view = Rect::new(0, 1, 120, 20);
        app
    }

    pub(super) fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
    }

    fn local_diff(patch: &str, root: &Path) -> App {
        let mut local = loaded(patch);
        local.request.origin = Origin::Working;
        local.request.repo = Some(diff::Repo {
            root: root.canonicalize().unwrap(),
            kind: diff::RepoKind::Git,
        });
        App::new(local, Options::default())
    }

    #[test]
    fn rebinding_edit_releases_e_and_shows_the_new_key_in_help() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "new\n").unwrap();
        let mut app = local_diff(TWO_FILES, dir.path());
        let config: crate::config::Config = toml::from_str("[keys.diff]\nedit = 'x'").unwrap();
        app.keys = config.keys;

        press(&mut app, KeyCode::Char('?'));
        let screen = draw(&mut app, 80, 24);
        assert!(
            screen.lines().any(|line| {
                line.contains("open this line in your editor")
                    && line.split_whitespace().any(|key| key == "x")
            }),
            "{screen}"
        );
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('e'));
        assert!(app.pending_edit.is_none());
        press(&mut app, KeyCode::Char('x'));
        assert!(app.pending_edit.is_some());
    }

    #[test]
    fn editing_a_replacement_opens_the_new_path_and_line_in_both_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("-new name.rs");
        std::fs::write(
            &path,
            "fn main() {\n\n    let total = sum(items) + tax;\n}\n",
        )
        .unwrap();
        let patch = SHIFTED.replace("b/a.rs", "b/-new name.rs");
        let mut app = local_diff(&patch, dir.path());
        let old = app.loaded.diff.exact_row("a.rs", Side::Old, 2).unwrap();
        for layout in [Layout::Split, Layout::Inline] {
            if app.layout != layout {
                app.toggle_layout();
            }
            app.cursor = app.split.line_for_row(old).unwrap();
            press(&mut app, KeyCode::Char('e'));
            let target = app.pending_edit.take().unwrap();
            let command =
                target.command_for(Path::new("nvim"), &["-u".into(), "test config".into()]);
            assert_eq!(command.get_program(), "nvim");
            let mut args = command.get_args();
            assert_eq!(args.next().unwrap(), "-u");
            assert_eq!(args.next().unwrap(), "test config");
            assert_eq!(args.next().unwrap(), "+3");
            assert_eq!(args.next().unwrap(), path.canonicalize().unwrap());
            assert_eq!(args.next(), None);
        }
    }

    #[test]
    fn editing_a_deletion_uses_a_surviving_line_in_the_same_hunk() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "kept\n").unwrap();
        let mut app = local_diff(
            "--- a/a\n+++ b/a\n@@ -1,3 +1 @@\n-before\n kept\n-after\n",
            dir.path(),
        );
        for key in ['g', 'G'] {
            press(&mut app, KeyCode::Char(key));
            press(&mut app, KeyCode::Char('e'));
            let target = app.pending_edit.take().unwrap();
            let command = target.command_for(Path::new("vi"), &[]);
            assert_eq!(command.get_args().next().unwrap(), "+1");
        }
    }

    #[test]
    fn editing_a_file_that_lost_its_last_line_opens_line_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        std::fs::write(&path, "").unwrap();
        let mut app = local_diff(
            "--- a/a\n+++ b/a\n@@ -1,2 +0,0 @@\n-old\n-gone\n",
            dir.path(),
        );
        press(&mut app, KeyCode::Char('e'));
        let target = app.pending_edit.take().unwrap();
        let command = target.command_for(Path::new("vi"), &[]);
        let mut args = command.get_args();
        assert_eq!(args.next().unwrap(), "+1");
        assert_eq!(args.next().unwrap(), path.canonicalize().unwrap());
    }

    #[test]
    fn editing_a_patch_or_pull_request_never_opens_a_local_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "new\n").unwrap();
        // Starting leaf inside a checkout can give even a patch a repository.
        let mut app = local_diff(TWO_FILES, dir.path());
        for origin in [
            Origin::Patch {
                path: dir.path().join("test.patch"),
            },
            Origin::Github {
                url: "https://github.com/owner/repo/pull/1".to_owned(),
            },
        ] {
            app.loaded.request.origin = origin;
            press(&mut app, KeyCode::Char('e'));
            assert!(app.pending_edit.is_none());
            assert!(
                app.toast
                    .take()
                    .is_some_and(|toast| toast.error && toast.text.contains("local"))
            );
        }
    }

    #[test]
    fn editing_refuses_deleted_missing_and_outside_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(dir.path().join("outside"), "outside\n").unwrap();
        std::fs::write(root.join("deleted"), "a different file\n").unwrap();
        for patch in [
            "--- a/deleted\n+++ /dev/null\n@@ -1 +0,0 @@\n-deleted\n",
            "--- a/missing\n+++ b/missing\n@@ -1 +1 @@\n-old\n+new\n",
            "--- a/a\n+++ b/../outside\n@@ -1 +1 @@\n-old\n+outside\n",
        ] {
            let mut app = local_diff(patch, &root);
            press(&mut app, KeyCode::Char('e'));
            assert!(app.pending_edit.is_none());
            assert!(app.toast.is_some_and(|toast| toast.error));
        }
    }

    #[test]
    fn rebound_keys_act_and_the_old_ones_let_go() {
        let config: crate::config::Config =
            toml::from_str("[keys.diff]\nlayout = \"x\"\nescape = \"e\"").unwrap();
        let options = Options {
            keys: config.keys,
            ..Options::default()
        };
        let mut app = App::new(loaded(PATCH), options);
        app.view = Rect::new(0, 1, 120, 20);
        let before = app.layout;
        press(&mut app, KeyCode::Char('i'));
        assert_eq!(app.layout, before, "i no longer switches the layout");
        press(&mut app, KeyCode::Char('x'));
        assert_ne!(app.layout, before);
        press(&mut app, KeyCode::Esc);
        assert!(!app.quit, "esc was given away");
        press(&mut app, KeyCode::Char('e'));
        assert!(app.quit);
    }

    #[test]
    fn a_key_between_two_qs_starts_the_quit_over() {
        let mut app = app();
        app.sends = Sends::Return;
        app.notes.set_global("look again");
        press(&mut app, KeyCode::Char('q'));
        assert!(app.quit_armed && !app.quit);
        press(&mut app, KeyCode::Char('0'));
        assert!(!app.quit_armed);
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.quit, "the first q after another key only asks");
    }

    #[test]
    #[cfg(unix)]
    fn replacing_a_patch_with_the_same_size_and_modification_time_still_refreshes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.patch");
        std::fs::write(&path, PATCH).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let request = Request {
            origin: Origin::Patch { path: path.clone() },
            repo: None,
            paths: Vec::new(),
        };
        let loaded = request.load().unwrap();
        assert!(loaded.patch_unchanged());
        let other = dir.path().join("replacement");
        let changed = PATCH.replace("let b = 3;", "let b = 4;");
        assert_ne!(changed, PATCH);
        std::fs::write(&other, changed).unwrap();
        std::fs::File::open(&other)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::rename(other, path).unwrap();
        assert!(!loaded.patch_unchanged());
    }

    #[test]
    fn an_unstamped_patch_picks_up_in_place_edits_even_with_the_original_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.patch");
        std::fs::write(&path, PATCH).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let mut initial = loaded(PATCH);
        initial.request.origin = Origin::Patch { path: path.clone() };
        let mut app = App::new(initial, Options::default());
        let changed = PATCH.replace("let b = 3;", "let b = 4;");
        assert_ne!(changed, PATCH);
        assert_eq!(changed.len(), PATCH.len());
        std::fs::write(&path, &changed).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        app.polled -= Duration::from_secs(2);
        app.poll();
        let Some(Job::Load { rx, background, .. }) = app.job.take() else {
            panic!("an unstamped patch should be read on the next poll");
        };
        assert!(background);
        let new = rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        assert!(new.diff.same_content(&Diff::parse(changed)));
    }

    #[test]
    fn an_unchanged_patch_skips_automatic_loads_but_not_manual_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.patch");
        std::fs::write(&path, PATCH).unwrap();
        let request = Request {
            origin: Origin::Patch { path },
            repo: None,
            paths: Vec::new(),
        };
        let mut app = App::new(request.load().unwrap(), Options::default());
        app.polled -= Duration::from_secs(2);
        app.poll();
        if cfg!(unix) {
            assert!(app.job.is_none());
        } else {
            let Some(Job::Load { rx, background, .. }) = app.job.take() else {
                panic!("patches need polling without a reliable change time");
            };
            assert!(background);
            assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap().is_ok());
        }
        assert!(app.wait_duration().is_some_and(|wait| !wait.is_zero()));
        app.reload();
        let Some(Job::Load { rx, background, .. }) = app.job.take() else {
            panic!("a manual reload should read even an unchanged patch");
        };
        assert!(!background);
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap().is_ok());
    }

    #[test]
    fn disabling_auto_refresh_still_allows_a_rebound_reload_key() {
        let path =
            std::env::temp_dir().join(format!("leaf-diff-manual-{}.patch", std::process::id()));
        std::fs::write(&path, PATCH).unwrap();
        let request = Request {
            origin: Origin::Patch { path: path.clone() },
            repo: None,
            paths: Vec::new(),
        };
        let config: crate::config::Config =
            toml::from_str("[diff]\nauto_refresh = false\n[keys.diff]\nreload = 'R'").unwrap();
        let mut app = App::new(
            request.load().unwrap(),
            Options {
                auto_refresh: config.diff.auto_refresh,
                keys: config.keys,
                ..Options::default()
            },
        );
        let changed = PATCH.replace("let b = 3;", "let b = 30;");
        std::fs::write(&path, &changed).unwrap();
        app.polled -= Duration::from_secs(2);
        app.poll();
        press(&mut app, KeyCode::Char('r'));
        assert!(app.job.is_none());

        press(&mut app, KeyCode::Char('R'));
        let Some(Job::Load {
            rx,
            remember,
            background,
        }) = app.job.take()
        else {
            panic!("the rebound key should start a reload");
        };
        assert!(!background);
        app.finish(Done::Load {
            result: Box::new(rx.recv_timeout(Duration::from_secs(2)).unwrap()),
            remember,
            background,
        });
        assert!(app.loaded.diff.same_content(&Diff::parse(changed)));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn live_diff_refreshes_wait_for_drafts_and_keep_saved_comments() {
        let path =
            std::env::temp_dir().join(format!("leaf-diff-live-{}.patch", std::process::id()));
        let changed = PATCH.replace("let b = 3;", "let b = 30;");
        std::fs::write(&path, PATCH).unwrap();
        let request = Request {
            origin: diff::Origin::Patch { path: path.clone() },
            repo: None,
            paths: Vec::new(),
        };
        let mut app = App::new(request.load().unwrap(), Options::default());
        app.view = Rect::new(0, 1, 120, 20);
        std::fs::write(&path, &changed).unwrap();
        app.polled -= Duration::from_secs(2);
        press(&mut app, KeyCode::Char('c'));
        app.poll();
        assert!(app.job.is_none(), "typing defers starting the reload");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        app.poll();
        assert!(matches!(
            app.job,
            Some(Job::Load {
                background: true,
                ..
            })
        ));
        assert!(matches!(app.dialog, Dialog::None));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Keep this note");
        app.receive_job();
        assert!(
            app.composer.is_some(),
            "a pending reload leaves the draft alone"
        );
        assert!(app.loaded.diff.same_content(&Diff::parse(PATCH.to_owned())));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        let until = Instant::now() + Duration::from_secs(2);
        while app.job.is_some() && Instant::now() < until {
            app.receive_job();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(app.job.is_none());
        assert!(app.stale);
        assert!(app.loaded.diff.same_content(&Diff::parse(PATCH.to_owned())));
        assert_eq!(app.comments.len(), 1);
        assert_eq!(app.comments[0].comment.body, "Keep this note");
        assert!(!app.marks.is_empty());
        app.toast = None;
        assert!(draw(&mut app, 100, 24).contains("Diff out of date."));
        app.show_overview();
        assert!(draw(&mut app, 100, 24).contains("Diff out of date."));
        app.remove(0);
        app.polled -= Duration::from_secs(2);
        app.poll();
        let until = Instant::now() + Duration::from_secs(2);
        while app.job.is_some() && Instant::now() < until {
            app.receive_job();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!app.stale);
        assert!(app.loaded.diff.same_content(&Diff::parse(changed)));
        let overview = draw(&mut app, 100, 24);
        assert!(!overview.contains("Diff out of date."));
        assert!(overview.contains("enter open"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_window_over_the_diff_holds_off_a_reload_under_it() {
        // A sidebar is the live view: the diff goes on being reloaded beside it.
        let mut side = app();
        side.polled -= Duration::from_secs(2);
        press(&mut side, KeyCode::Char('t'));
        side.poll();
        assert!(
            matches!(
                side.job,
                Some(Job::Load {
                    background: true,
                    ..
                })
            ),
            "the sidebar keeps the diff live"
        );
        // A window is a snapshot, and nothing is reloaded under it.
        let mut window = app();
        window.polled -= Duration::from_secs(2);
        press(&mut window, KeyCode::Char('T'));
        window.poll();
        assert!(
            window.job.is_none(),
            "a window over the diff is a snapshot and stays one"
        );
    }

    #[test]
    fn changed_annotated_files_keep_the_reviewed_snapshot() {
        let mut app = app();
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Review this exact line");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        let changed = PATCH
            .replace("@@ -10,3 +10,4 @@", "@@ -10,3 +10,5 @@")
            .replace(" let a = 1;", "+let inserted = 0;\n let a = 1;");
        app.finish(Done::Load {
            result: Box::new(Ok(loaded(&changed))),
            remember: None,
            background: true,
        });
        assert!(app.loaded.diff.same_content(&Diff::parse(PATCH.to_owned())));
        assert_eq!(app.comments[0].comment.body, "Review this exact line");
        let comment = app.comments[0].comment.clone();
        app.comment_to_github(&comment, Some(0));
        assert!(matches!(app.dialog, Dialog::None));
        assert!(app.job.is_none());
    }

    #[test]
    fn background_reload_results_do_not_replace_toasts() {
        let mut app = app();
        app.toast("Keep this message");
        app.finish(Done::Load {
            result: Box::new(Ok(loaded(&PATCH.replace("let b = 3;", "let b = 30;")))),
            remember: None,
            background: true,
        });
        assert_eq!(app.toast.as_ref().unwrap().text, "Keep this message");
        app.finish(Done::Load {
            result: Box::new(Err(diff::DiffFailed::Git {
                command: "git diff".into(),
                cause: "busy".into(),
            })),
            remember: None,
            background: true,
        });
        assert_eq!(app.toast.as_ref().unwrap().text, "Keep this message");
    }

    #[test]
    fn review_fix_background_reload_keeps_position_when_remembered_line_disappears() {
        let patch = big_patch(30);
        let changed = patch.replace("@@ -1,30 +1,30 @@", "@@ -101,30 +101,30 @@");
        let mut app = App::new(loaded(&patch), Options::default());
        app.view = Rect::new(0, 1, 120, 10);
        app.cursor = 20;
        app.scroll = 15;
        assert_eq!(app.remember(), Some(("src/big.rs".into(), Side::New, 19)));

        app.finish(Done::Load {
            result: Box::new(Ok(loaded(&changed))),
            remember: None,
            background: true,
        });

        assert_eq!((app.cursor, app.scroll), (20, 15));
    }

    #[test]
    fn review_fix_background_reload_snaps_nearby_when_selected_file_disappears() {
        let mut app = App::new(loaded(&format!("{PATCH}{TWO_FILES}")), Options::default());
        app.view = Rect::new(0, 1, 120, 10);
        app.cursor = 4;
        app.scroll = 2;
        assert_eq!(app.remember(), Some(("src/main.rs".into(), Side::New, 12)));

        app.finish(Done::Load {
            result: Box::new(Ok(loaded(TWO_FILES))),
            remember: None,
            background: true,
        });

        assert_eq!((app.cursor, app.scroll), (5, 3));
        assert_eq!(app.current_file(), Some(1));
    }

    #[test]
    fn review_fix_background_reload_clamps_position_when_diff_shrinks() {
        let mut app = App::new(loaded(&big_patch(30)), Options::default());
        app.view = Rect::new(0, 1, 120, 10);
        app.cursor = 27;
        app.scroll = 23;

        app.finish(Done::Load {
            result: Box::new(Ok(loaded(&big_patch(8)))),
            remember: None,
            background: true,
        });

        assert_eq!((app.cursor, app.scroll), (9, 5));
    }

    #[test]
    fn review_fix_manual_reload_keeps_file_start_fallback_and_recenters() {
        let patch = format!("{TWO_FILES}{}", big_patch(30));
        let changed = patch.replace("@@ -1,30 +1,30 @@", "@@ -101,30 +101,30 @@");
        let mut app = App::new(loaded(&patch), Options::default());
        app.view = Rect::new(0, 1, 120, 10);
        app.cursor = 20;
        app.scroll = 17;

        app.finish(Done::Load {
            result: Box::new(Ok(loaded(&changed))),
            remember: app.remember(),
            background: false,
        });

        assert_eq!((app.cursor, app.scroll), (8, 3));
    }

    #[test]
    fn manual_unchanged_reloads_confirm_without_moving() {
        let mut app = app();
        app.scroll = 2;
        app.finish(Done::Load {
            result: Box::new(Ok(loaded(PATCH))),
            remember: app.remember(),
            background: false,
        });
        assert_eq!(app.scroll, 2);
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("unchanged"))
        );
    }

    #[test]
    fn an_unchanged_reload_keeps_the_review_in_place() {
        let mut app = app();
        app.scroll = 2;
        app.left = 4;
        app.selection = Some(app.cursor);
        let cursor = app.cursor;
        let remember = app.remember();
        app.finish(Done::Load {
            result: Box::new(Ok(loaded(PATCH))),
            remember,
            background: true,
        });
        assert_eq!(app.cursor, cursor);
        assert_eq!(app.scroll, 2);
        assert_eq!(app.left, 4);
        assert_eq!(app.selection, Some(cursor));
    }

    #[test]
    fn tab_cycles_from_a_pull_requests_code_tab_to_its_other_tabs() {
        let as_code_tab = || Options {
            tabs: true,
            ..Options::default()
        };
        let mut app = App::new(loaded(PATCH), as_code_tab());
        press(&mut app, KeyCode::Tab);
        assert!(app.quit);
        assert_eq!(app.leave, Leave::Checks, "tab goes on to Checks");

        let mut app = App::new(loaded(PATCH), as_code_tab());
        press(&mut app, KeyCode::BackTab);
        assert!(app.quit);
        assert_eq!(
            app.leave,
            Leave::Comments,
            "shift-tab goes back to Comments"
        );

        let mut app = App::new(loaded(PATCH), as_code_tab());
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.leave, Leave::Timeline);

        // Outside a pull request, tab is not a way out.
        let mut app = App::new(loaded(PATCH), Options::default());
        press(&mut app, KeyCode::Tab);
        assert!(!app.quit);
    }

    fn press_ctrl(app: &mut App, code: KeyCode) {
        app.key(KeyEvent {
            code,
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
    }

    pub(super) fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            press(app, KeyCode::Char(ch));
        }
    }

    pub(super) fn draw(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        let app = &mut *app;
        terminal.draw(|f| app.draw(f)).expect("draws");
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_cursor_line_is_washed_end_to_end_and_marked_at_its_edge() {
        for layout in [Layout::Split, Layout::Inline] {
            let mut app = App::new(
                loaded(PATCH),
                Options {
                    layout,
                    ..Options::default()
                },
            );
            let (cursor, added, removed) = (
                app.palette.cursor,
                app.palette.added_cursor,
                app.palette.removed_cursor,
            );
            let render = |app: &mut App, offset| {
                let mut line = Line::default();
                app.draw_content(std::slice::from_mut(&mut line), app.cursor + offset, 80, 0);
                line
            };
            let line = render(&mut app, 0);
            let width: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            assert_eq!(width, 80, "{layout:?}");
            assert!(
                line.spans.iter().all(|s| s.style.bg == Some(cursor)),
                "{layout:?}: every cell of an unchanged cursor line is washed"
            );
            assert!(
                line.spans
                    .iter()
                    .any(|s| s.content == "▌" && s.style.fg == Some(ACCENT)),
                "{layout:?}"
            );

            press(&mut app, KeyCode::Char('j'));
            let line = render(&mut app, 0);
            assert!(
                line.spans
                    .iter()
                    .any(|s| s.style.bg == Some(added) || s.style.bg == Some(removed)),
                "{layout:?}: a changed cursor line keeps its color, stronger"
            );
            let other = render(&mut app, 1);
            assert!(
                other
                    .spans
                    .iter()
                    .all(|s| s.style.bg != Some(cursor) && s.style.fg != Some(ACCENT)),
                "{layout:?}: other lines are left alone"
            );
        }
    }

    fn big_patch(lines: usize) -> String {
        let mut patch = format!(
            "diff --git a/src/big.rs b/src/big.rs\n--- a/src/big.rs\n+++ b/src/big.rs\n@@ -1,{lines} +1,{lines} @@\n"
        );
        for line in 1..=lines {
            patch.push_str(&format!(" line {line}\n"));
        }
        patch
    }

    #[test]
    fn the_view_is_a_split_diff_with_a_status_and_key_hints() {
        let mut app = app();
        let screen = draw(&mut app, 100, 16);
        let lines: Vec<&str> = screen.lines().collect();
        assert!(!screen.contains("leaf diff"));
        assert!(screen.contains("src/main.rs +2 −1"));
        let paired = lines[3];
        let old = paired.find("let b = 2;").expect("the old line");
        let new = paired.find("let b = 3;").expect("the new line");
        assert!(old < new, "old code stays on the left: {paired}");
        assert!(lines[4].contains("let c = 4;"));
        assert!(lines[14].contains("src/main.rs:10"));
        assert!(lines[14].ends_with("+2 −1"));
        assert!(lines[15].contains("j/k move"), "{screen}");
        assert!(lines[15].contains("c comment"), "{screen}");
        assert!(lines[15].contains("? keys"), "{screen}");
        assert!(lines[15].contains("q quit"), "{screen}");
    }

    #[test]
    fn a_pull_requests_code_tab_shows_the_diff_keys_and_goes_back() {
        let mut app = App::new(
            loaded(PATCH),
            Options {
                tabs: true,
                ..Options::default()
            },
        );
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("1 summary"), "{screen}");
        assert!(screen.contains("2 timeline"), "{screen}");
        assert!(screen.contains("3 comments"), "{screen}");
        assert!(screen.contains("5 checks"), "{screen}");
        assert!(screen.contains("j/k move"), "{screen}");
        assert!(screen.contains("c comment"), "{screen}");
        assert!(screen.contains("? keys"), "{screen}");
        assert!(screen.contains("q back"), "{screen}");
        assert!(!screen.contains("q quit"), "{screen}");
    }

    #[test]
    fn rebound_keys_show_in_the_hints() {
        let config: crate::config::Config =
            toml::from_str("[keys.diff]\ncomment = 'x'\nquit = 'Q'").unwrap();
        let mut app = App::new(
            loaded(PATCH),
            Options {
                keys: config.keys,
                ..Options::default()
            },
        );
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("x comment"), "{screen}");
        assert!(screen.contains("Q quit"), "{screen}");
        assert!(!screen.contains("c comment"), "{screen}");
    }

    #[test]
    fn find_visits_both_sides_and_unfolds_the_next_file_then_escape_restores_file_keys() {
        let mut app = App::new(loaded(TWO_FILES), Options::default());
        app.set_folded(1, true);
        type_text(&mut app, "g/O");
        press(&mut app, KeyCode::Enter);
        fn code(app: &App) -> &str {
            app.loaded.diff.content(app.current_row().unwrap())
        }
        assert_eq!(code(&app), "old");
        assert!(draw(&mut app, 32, 10).contains("1/3"));
        type_text(&mut app, "n");
        assert_eq!(code(&app), "one");
        assert!(draw(&mut app, 32, 10).contains("2/3"));
        type_text(&mut app, "n");
        assert_eq!(code(&app), "two");
        type_text(&mut app, "n");
        assert_eq!(code(&app), "old");
        assert!(draw(&mut app, 32, 10).contains("1/3"));
        type_text(&mut app, "N");
        assert_eq!(code(&app), "two");
        assert!(draw(&mut app, 32, 10).contains("3/3"));
        press(&mut app, KeyCode::Esc);
        assert!(!draw(&mut app, 32, 10).contains("3/3"));
        assert!(!app.quit);
        type_text(&mut app, "N");
        assert_eq!(app.current_file(), Some(0));
        type_text(&mut app, "n");
        assert_eq!(app.current_file(), Some(1));
    }

    #[test]
    fn find_enters_a_folded_file_in_split_display_order() {
        let patch = "\
--- a/a
+++ b/a
@@ -1,4 +1,4 @@
-let hit_total = sum(items);
+hit first
+let hit_total = sum(items);
 context
-let hit_total = sum(items);
-hit last
+let hit_total = sum(items);
";
        let mut app = App::new(loaded(patch), Options::default());
        app.set_folded(0, true);
        type_text(&mut app, "/hit");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.loaded.diff.content(app.current_row().unwrap()),
            "hit first"
        );
        assert!(draw(&mut app, 81, 10).contains("1/6"));

        app.set_folded(0, true);
        type_text(&mut app, "N");
        assert_eq!(
            app.loaded.diff.content(app.current_row().unwrap()),
            "hit last"
        );
        assert!(draw(&mut app, 81, 10).contains("6/6"));
    }

    #[test]
    fn find_underlines_either_match_in_one_grapheme() {
        let patch = "--- a/a\n+++ b/a\n@@ -1 +1 @@\n e\u{301}\u{301}\n";
        let mut app = App::new(loaded(patch), Options::default());
        let mut terminal = Terminal::new(TestBackend::new(81, 6)).unwrap();
        type_text(&mut app, "/\u{301}");
        press(&mut app, KeyCode::Enter);
        for position in ["1/2", "2/2"] {
            assert!(draw(&mut app, 81, 6).contains(position));
            terminal.draw(|f| app.draw(f)).unwrap();
            let cell = &terminal.backend().buffer()[(5, 2)];
            assert_eq!(cell.symbol(), "e\u{301}\u{301}");
            assert_eq!(cell.bg, Color::LightCyan);
            assert!(cell.modifier.contains(Modifier::UNDERLINED));
            type_text(&mut app, "n");
        }
    }

    #[test]
    fn find_highlights_every_occurrence_but_counts_shared_context_once() {
        let patch = "--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@\n aA aa\n-aa\n+AA\n";
        let mut app = App::new(loaded(patch), Options::default());
        let mut terminal = Terminal::new(TestBackend::new(81, 10)).unwrap();
        type_text(&mut app, "/aa");
        press(&mut app, KeyCode::Enter);
        for active in 0..4 {
            terminal.draw(|f| app.draw(f)).unwrap();
            let buffer = terminal.backend().buffer();
            let ordinary = buffer[(if active == 0 { 8 } else { 5 }, 2)].bg;
            assert_ne!(ordinary, buffer[(7, 2)].bg, "the space is not a match");
            for (x, y, n) in [
                (5, 2, 0),
                (46, 2, 0),
                (8, 2, 1),
                (49, 2, 1),
                (5, 3, 2),
                (46, 3, 3),
            ] {
                for col in x..=x + 1 {
                    let cell = &buffer[(col, y)];
                    assert_eq!(cell.bg != ordinary, n == active);
                    assert_eq!(cell.modifier.contains(Modifier::UNDERLINED), n == active);
                }
            }
            assert!(draw(&mut app, 81, 10).contains(&format!("{}/4", active + 1)));
            type_text(&mut app, "n");
        }
        press(&mut app, KeyCode::Esc);
        terminal.draw(|f| app.draw(f)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(5, 2)].bg, buffer[(7, 2)].bg);
        assert_eq!(buffer[(8, 2)].bg, buffer[(7, 2)].bg);
    }

    #[test]
    fn changing_layout_and_reloading_renumber_the_matches() {
        let patch = "--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@\n-old hit\n-old hit\n+new hit\n+new hit\n";
        let mut app = App::new(loaded(patch), Options::default());
        type_text(&mut app, "/hit");
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "n");
        assert!(draw(&mut app, 80, 12).contains("2/4"));
        let row = app.current_row();
        type_text(&mut app, "i");
        assert_eq!(app.current_row(), row);
        assert!(draw(&mut app, 80, 12).contains("3/4"));
        app.finish(Done::Load {
            result: Box::new(Ok(loaded(&patch.replace("old hit", "old")))),
            remember: None,
            background: true,
        });
        assert!(draw(&mut app, 80, 12).contains("1/2"));
    }

    #[test]
    fn find_keeps_the_selected_continuation_visible_until_the_cursor_moves_away() {
        let patch = big_patch(2).replace("line 1", &format!("HIT{}HIT", "x".repeat(400)));
        let mut app = App::new(loaded(&patch), Options::default());
        draw(&mut app, 81, 6);
        type_text(&mut app, "W/hit");
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "n");
        for _ in 0..2 {
            type_text(&mut app, "i");
            let screen = draw(&mut app, 81, 6);
            assert!(
                screen.contains("2/2") && screen.contains("xHIT"),
                "{screen}"
            );
        }
        type_text(&mut app, "ji");
        assert_eq!(
            app.loaded.diff.content(app.current_row().unwrap()),
            "line 2"
        );
    }

    #[test]
    fn find_reveals_literal_matches_past_wide_text_and_on_wrapped_continuations() {
        let patch = format!(
            "--- a/a\n+++ b/a\n@@ -1 +1 @@\n .x xx {}.x\n",
            "界".repeat(60)
        );
        let mut app = App::new(
            loaded(&patch),
            Options {
                layout: Layout::Inline,
                ..Options::default()
            },
        );
        draw(&mut app, 32, 6);
        type_text(&mut app, "/");
        app.paste(".X");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.left, 0);
        type_text(&mut app, "n");
        assert!(
            draw(&mut app, 32, 6)
                .lines()
                .any(|line| line.ends_with(".x"))
        );
        type_text(&mut app, "WN");
        assert!(draw(&mut app, 32, 6).contains(".x xx"));
        type_text(&mut app, "n");
        assert!(
            draw(&mut app, 32, 6)
                .lines()
                .any(|line| line.ends_with(".x"))
        );
    }

    #[test]
    fn cancelling_or_missing_a_search_keeps_the_cursor_in_place() {
        let mut app = app();
        let before = app.cursor;
        type_text(&mut app, "/q");
        press(&mut app, KeyCode::Esc);
        assert!(!app.quit);
        type_text(&mut app, "/main.rs");
        press(&mut app, KeyCode::Enter);
        assert!(draw(&mut app, 80, 12).contains("0/0 No match"));
        assert_eq!(app.cursor, before);
    }

    #[test]
    fn the_file_picker_lists_files_and_opens_one() {
        let mut app = App::new(loaded(TWO_FILES), Options::default());
        let screen = draw(&mut app, 100, 16);
        assert!(!screen.contains("▸ a.rs"));
        press(&mut app, KeyCode::Char('f'));
        assert!(matches!(app.dialog, Dialog::Files { selected: 0, .. }));
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("files"));
        assert!(screen.contains("filter changed files"));
        assert!(screen.contains("▸ M a.rs"));
        assert!(screen.contains("  M b.rs"));
        assert!(screen.contains("1 of 2"));

        press(&mut app, KeyCode::Down);
        assert!(matches!(app.dialog, Dialog::Files { selected: 1, .. }));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.dialog, Dialog::None));
        assert_eq!(app.cursor, 5);
        assert_eq!(app.loaded.diff.file_index(app.cursor), Some(1));

        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.dialog, Dialog::None));
        assert!(!app.quit);
    }

    #[test]
    fn the_file_picker_searches_the_changed_files() {
        let mut app = App::new(loaded(TWO_FILES), Options::default());
        press(&mut app, KeyCode::Char('f'));
        type_text(&mut app, "b.");
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("▸ M b.rs"), "{screen}");
        assert!(!screen.contains("M a.rs"), "{screen}");
        assert!(screen.contains("1 of 1 · 2 total"), "{screen}");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.loaded.diff.file_index(app.cursor), Some(1));

        // A search with no matches keeps the picker open and enter does nothing.
        press(&mut app, KeyCode::Char('f'));
        type_text(&mut app, "zzz");
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("no file matches"), "{screen}");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.dialog, Dialog::Files { .. }));

        // Escape empties the search first, then closes the picker.
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.dialog, Dialog::Files { .. }));
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("filter changed files"), "{screen}");
        assert!(screen.contains("a.rs"), "{screen}");
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.dialog, Dialog::None));
        assert!(!app.quit);
    }

    #[test]
    fn the_find_bar_edits_at_the_cursor() {
        let mut app = app();
        type_text(&mut app, "/mn");
        press(&mut app, KeyCode::Left);
        type_text(&mut app, "ai");
        assert!(draw(&mut app, 80, 12).contains("/mai▏n"));
        press(&mut app, KeyCode::Home);
        app.paste("x\ny");
        press_ctrl(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Backspace);
        assert!(draw(&mut app, 80, 12).contains("/xmai▏"));
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        press_ctrl(&mut app, KeyCode::Char('u'));
        assert!(draw(&mut app, 80, 12).contains("/▏ai"));
    }

    #[test]
    fn the_file_picker_query_edits_at_the_cursor_and_keeps_its_list_keys() {
        let mut app = App::new(loaded(TWO_FILES), Options::default());
        press(&mut app, KeyCode::Char('f'));
        type_text(&mut app, "brs");
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        type_text(&mut app, ".");
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("/ b.▏rs"), "{screen}");
        assert!(screen.contains("1 of 1 · 2 total"), "{screen}");

        press_ctrl(&mut app, KeyCode::Char('u'));
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("/ ▏rs"), "{screen}");
        assert!(screen.contains("1 of 2 · 2 total"), "{screen}");

        // The arrows and home still pick a row; moving the cursor leaves it.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        assert!(matches!(app.dialog, Dialog::Files { selected: 1, .. }));
        press_ctrl(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Home);
        assert!(matches!(app.dialog, Dialog::Files { selected: 0, .. }));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.loaded.diff.file_index(app.cursor), Some(1));

        press(&mut app, KeyCode::Char('f'));
        app.paste("b.rs\nignored");
        press_ctrl(&mut app, KeyCode::Char('a'));
        type_text(&mut app, "/");
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("/ /▏b.rs"), "{screen}");
    }

    #[test]
    fn the_composer_is_a_rule_above_the_footer() {
        let mut app = app();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "why?");
        let screen = draw(&mut app, 100, 16);
        let lines: Vec<&str> = screen.lines().collect();
        assert!(lines[15].contains("enter comment"));
        assert!(
            lines
                .iter()
                .any(|line| line.contains("src/main.rs L10") && line.contains('─'))
        );
        assert!(screen.contains("why?"));
    }

    #[test]
    fn the_comment_box_moves_between_lines_with_up_and_down() {
        let mut app = app();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "abcd");
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        type_text(&mut app, "ef");
        press(&mut app, KeyCode::Up);
        type_text(&mut app, "X");
        assert_eq!(
            app.composer.as_ref().map(Composer::text).as_deref(),
            Some("abXcd\nef")
        );
        press(&mut app, KeyCode::Down);
        type_text(&mut app, "Y");
        assert_eq!(
            app.composer.as_ref().map(Composer::text).as_deref(),
            Some("abXcd\nefY")
        );
    }

    #[test]
    fn shift_enter_starts_a_line_in_the_comment_box_and_alt_arrows_jump_a_word() {
        let mut app = app();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "ab cd");
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        type_text(&mut app, "ef");
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        type_text(&mut app, "X");
        assert_eq!(
            app.composer.as_ref().map(Composer::text).as_deref(),
            Some("Xab cd\nef")
        );
    }

    #[test]
    fn jumping_to_a_range_scrolls_the_whole_block_into_view() {
        let mut app = App::new(loaded(&big_patch(400)), Options::default());
        app.view = Rect::new(0, 1, 120, 10);
        app.scroll = 380;
        app.jump_to(&Anchor {
            file: "src/big.rs".to_owned(),
            side: Side::New,
            start_line: 250,
            end_line: 252,
        });
        assert_eq!(app.focus, Some((251, 253)));
        assert!(app.scroll <= 251);
        assert!(253 < app.scroll + 10);
        let screen = draw(&mut app, 100, 12);
        assert!(screen.contains("line 250"));
        assert!(screen.contains("line 252"));
    }

    #[test]
    fn visual_mode_stops_extending_on_escape() {
        let mut app = app();
        assert_eq!(app.cursor, 2);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('j'));
        assert!(app.visual);
        assert_eq!(app.range(), (3, 4));
        press(&mut app, KeyCode::Esc);
        assert!(!app.quit);
        assert!(!app.visual);
        assert!(app.selection.is_none(), "escape drops the highlight");
        assert!(app.focus.is_none());

        // Escape only quits once nothing is highlighted any more.
        press(&mut app, KeyCode::Esc);
        assert!(app.quit);
    }

    #[test]
    fn a_visual_range_comments_on_enter() {
        let mut app = app();
        assert_eq!(app.cursor, 2);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('C'));

        let composer = app.composer.as_ref().expect("a comment box");
        assert_eq!(composer.anchor.file, "src/main.rs");
        assert_eq!(composer.anchor.side, Side::New);
        assert_eq!(
            (composer.anchor.start_line, composer.anchor.end_line),
            (11, 12)
        );
        assert_eq!((composer.first, composer.last), (3, 5));

        type_text(&mut app, "why?");
        press(&mut app, KeyCode::Enter);
        assert!(app.composer.is_none());
        assert_eq!(app.comments.len(), 1);
        assert_eq!(app.comments[0].comment.body, "why?");
        assert_eq!(app.comments[0].comment.state, State::Draft);
    }

    #[test]
    fn ctrl_enter_pastes_into_the_agent() {
        let sent = Rc::new(RefCell::new(None));
        let mut app = app();
        let captured = sent.clone();
        app.deliver = Box::new(move |text| {
            *captured.borrow_mut() = Some(text.to_owned());
            Ok(agent::Agent {
                pane: "%3".to_owned(),
                command: "claude".to_owned(),
            })
        });
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "why?");
        press_ctrl(&mut app, KeyCode::Enter);
        assert!(app.composer.is_none());
        assert_eq!(app.comments.len(), 1);
        assert_eq!(app.comments[0].comment.state, State::Agent);

        let text = sent.borrow().clone().expect("the payload");
        assert!(text.contains("> src/main.rs L11"));
        assert!(text.contains("fn main()"));
        assert!(text.contains("-let b = 2;\n+let b = 3;"));
        assert!(text.contains("let a = 1;"));
        assert!(text.ends_with("why?\n"));
    }

    #[test]
    fn at_asks_the_agent_about_the_line_with_enter() {
        let sent = Rc::new(RefCell::new(None));
        let mut app = app();
        let captured = sent.clone();
        app.deliver = Box::new(move |text| {
            *captured.borrow_mut() = Some(text.to_owned());
            Ok(agent::Agent {
                pane: "%3".to_owned(),
                command: "claude".to_owned(),
            })
        });
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('@'));
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("ask the agent"), "{screen}");
        type_text(&mut app, "is this safe?");
        press(&mut app, KeyCode::Enter);
        assert!(app.composer.is_none());
        let text = sent.borrow().clone().expect("the payload");
        assert!(text.contains("> src/main.rs L11"));
        assert!(text.ends_with("is this safe?\n"));
        // ctrl+enter outside the box opens the same question box.
        press_ctrl(&mut app, KeyCode::Enter);
        assert_eq!(app.composer.as_ref().map(|c| c.purpose), Some(Purpose::Ask));
    }

    #[test]
    fn a_question_from_the_rex_palette_is_sent_about_the_line() {
        let sent = Rc::new(RefCell::new(None));
        let mut app = app();
        let captured = sent.clone();
        app.deliver = Box::new(move |text| {
            *captured.borrow_mut() = Some(text.to_owned());
            Ok(agent::Agent {
                pane: "%3".to_owned(),
                command: "claude".to_owned(),
            })
        });
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, remote::WAKE);
        type_text(&mut app, "ask why this change?");
        press(&mut app, KeyCode::Enter);
        let text = sent.borrow().clone().expect("the payload");
        assert!(text.contains("> src/main.rs L11"));
        assert!(text.ends_with("why this change?\n"));
        // Without a question it opens the box to type one.
        press(&mut app, remote::WAKE);
        type_text(&mut app, "ask");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.composer.as_ref().map(|c| c.purpose), Some(Purpose::Ask));
    }

    #[test]
    fn failed_agent_delivery_keeps_a_draft_and_copies_the_prompt() {
        let mut app = app();
        app.deliver = Box::new(|_| Err(agent::AgentFailed::NoTmux));
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "check this");
        press_ctrl(&mut app, KeyCode::Enter);

        assert_eq!(app.comments.len(), 1);
        assert_eq!(app.comments[0].comment.state, State::Draft);
        assert!(app.comments.is_empty() || app.comments[0].comment.body == "check this");
        let copied = app.copy.clone().expect("clipboard fallback");
        assert!(copied.contains("> src/main.rs L10"));
        assert!(copied.contains(" let a = 1;"));
        assert!(app.toast.as_ref().is_some_and(|toast| toast.error));
    }

    #[test]
    fn escape_cancels_the_comment() {
        let mut app = app();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "later");
        press(&mut app, KeyCode::Esc);
        assert!(app.composer.is_none());
        assert!(app.comments.is_empty());
        assert!(!app.quit);
    }

    #[test]
    fn github_posting_asks_first_and_returns_to_editing() {
        let mut app = app();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "post me");
        press_ctrl(&mut app, KeyCode::Char('g'));
        assert!(matches!(app.dialog, Dialog::Confirm(_)));
        press(&mut app, KeyCode::Char('n'));
        assert!(matches!(app.dialog, Dialog::None));
        assert_eq!(
            app.composer.as_ref().map(Composer::body).as_deref(),
            Some("post me")
        );
    }

    #[test]
    fn github_success_closes_posting_dialog() {
        let mut app = app();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "post me");
        press_ctrl(&mut app, KeyCode::Char('g'));
        let Dialog::Confirm(confirm) = std::mem::replace(
            &mut app.dialog,
            Dialog::Loading("Posting to GitHub…".to_owned()),
        ) else {
            panic!("posting must ask for confirmation first");
        };
        let index = app.add_comment(Comment {
            anchor: confirm.anchor,
            body: confirm.body,
            state: State::Draft,
        });
        // Substitute only the network worker's response; use the real receiver
        // and completion handler that the event loop calls.
        let (tx, rx) = mpsc::channel();
        app.job = Some(Job::Post {
            rx,
            index,
            composer: confirm.composer,
            added: true,
        });
        tx.send(Ok("owner/repo#12".to_owned())).unwrap();
        app.receive_job();

        assert!(app.job.is_none(), "the successful response was received");
        assert_eq!(app.comments[index].comment.state, State::Github);
        assert_eq!(
            app.toast.as_ref().unwrap().text,
            "Comment posted to owner/repo#12"
        );
        assert!(
            matches!(app.dialog, Dialog::None),
            "the Posting to GitHub dialog must close after success"
        );
    }

    #[test]
    fn copying_a_range_carries_its_anchor_and_patch() {
        let mut app = app();
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('y'));
        let copied = app.copy.clone().expect("copied");
        assert!(copied.starts_with(
            "> src/main.rs L11-L12 (new side). The diff includes the lines around that range:\n\n```diff\n"
        ));
        assert!(copied.contains("-let b = 2;\n+let b = 3;\n+let c = 4;"));
        assert!(!copied.contains("why?"));
    }

    #[test]
    fn jumping_to_a_comment_focuses_its_whole_range() {
        let mut app = app();
        app.add_comment(Comment {
            anchor: Anchor {
                file: "src/main.rs".to_owned(),
                side: Side::New,
                start_line: 11,
                end_line: 12,
            },
            body: "both".to_owned(),
            state: State::Draft,
        });
        press(&mut app, KeyCode::Char('m'));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.dialog, Dialog::None));
        assert_eq!(app.selection, Some(3));
        assert_eq!(app.cursor, 3);
        assert_eq!(app.focus, Some((3, 4)));
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|t| t.text == "src/main.rs L11-L12")
        );

        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.cursor, 4);
        assert!(app.focus.is_none());
        assert!(app.selection.is_none());
    }

    #[test]
    fn the_comments_panel_jumps_and_deletes() {
        let mut app = app();
        let comment = Comment {
            anchor: Anchor {
                file: "src/main.rs".to_owned(),
                side: Side::New,
                start_line: 12,
                end_line: 12,
            },
            body: "first".to_owned(),
            state: State::Draft,
        };
        app.add_comment(comment.clone());
        app.add_comment(Comment {
            body: "second".to_owned(),
            ..comment
        });
        press(&mut app, KeyCode::Char('m'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.comments.len(), 1);
        assert_eq!(app.comments[0].comment.body, "first");
        assert!(matches!(app.dialog, Dialog::Comments { selected: 0 }));
    }

    #[test]
    fn the_view_stays_near_the_cursor_in_a_huge_diff() {
        let mut app = App::new(loaded(&big_patch(5000)), Options::default());
        app.view = Rect::new(0, 1, 120, 12);
        app.cursor = 4000;
        app.follow_cursor();
        assert!(app.scroll <= app.cursor);
        assert!(app.cursor < app.scroll + 12);
        let screen = draw(&mut app, 100, 16);
        assert!(screen.contains("big.rs"));
        assert!(app.highlight.len() <= 1);
    }

    #[test]
    fn scrolling_back_up_keeps_the_first_files_name_on_screen() {
        let mut app = App::new(loaded(&big_patch(80)), Options::default());
        app.view = Rect::new(0, 1, 120, 12);
        press(&mut app, KeyCode::PageDown);
        assert!(app.scroll > 0);
        for _ in 0..20 {
            press(&mut app, KeyCode::Char('u'));
        }
        assert_eq!(app.scroll, 0, "the file heading scrolls back into view");
        assert_eq!(app.cursor, app.split.first_content().unwrap());

        // Plain d and u are the half-page keys the help has always shown.
        let first = app.cursor;
        press(&mut app, KeyCode::Char('d'));
        assert!(app.cursor > first);
        for _ in 0..20 {
            press(&mut app, KeyCode::Char('u'));
        }
        assert_eq!(app.scroll, 0, "the file heading scrolls back into view");
        assert_eq!(app.cursor, first);
        let screen = draw(&mut app, 100, 22);
        assert!(screen.contains("big.rs"));
    }

    #[test]
    fn the_wheel_scrolls_back_to_the_first_files_name() {
        let mut app = App::new(loaded(&big_patch(80)), Options::default());
        app.view = Rect::new(0, 1, 120, 12);
        for _ in 0..10 {
            wheel(&mut app, MouseEventKind::ScrollDown);
        }
        assert!(app.scroll > 0);
        for _ in 0..80 {
            wheel(&mut app, MouseEventKind::ScrollUp);
            // Each frame follows the cursor, which must not pull the view back
            // down onto the cursor while the wheel is still going up.
            app.follow_cursor();
        }
        assert_eq!(app.scroll, 0, "the file heading scrolls back into view");
        let screen = draw(&mut app, 100, 22);
        assert!(screen.contains("big.rs"));
    }

    #[test]
    fn the_horizontal_wheel_pans_code_but_not_gutters_or_selection() {
        let patch = PATCH
            .replace("let b = 2;", "000-old-TAIL")
            .replace("let b = 3;", "000-new-TAIL");
        for (layout, width, panned) in [
            (Layout::Split, 27, "▌ 11 old-TAIL│▌ 11 new-TAIL"),
            (Layout::Inline, 17, "▌ 11     old-TAIL\n▌     11 new-TAIL"),
        ] {
            let mut app = App::new(
                loaded(&patch),
                Options {
                    layout,
                    ..Options::default()
                },
            );
            app.scroll = 2;
            app.cursor = 3;
            app.selection = Some(2);
            let before = draw(&mut app, width, 5);
            assert!(!before.contains("TAIL"));

            wheel(&mut app, MouseEventKind::ScrollRight);
            let after = draw(&mut app, width, 5);
            assert!(after.contains(panned), "{layout:?}:\n{after}");
            assert_eq!((app.scroll, app.cursor, app.selection), (2, 3, Some(2)));

            wheel(&mut app, MouseEventKind::ScrollLeft);
            assert_eq!(draw(&mut app, width, 5), before);
            wheel(&mut app, MouseEventKind::ScrollLeft);
            assert_eq!(app.left, 0);
        }
    }

    #[test]
    fn a_split_pair_waits_for_the_taller_side_before_drawing_the_next_pair() {
        let patch = PATCH
            .replace("let b = 2;", "LEFT0001LEFT0002LEFTTAIL")
            .replace("let b = 3;", "R")
            .replace("let c = 4;", "NEXT");
        let mut app = App::new(loaded(&patch), Options::default());
        assert!(!draw(&mut app, 27, 12).contains("LEFTTAIL"));
        press(&mut app, KeyCode::Char('W'));
        let screen = draw(&mut app, 27, 12);
        let rows: Vec<_> = screen.lines().collect();
        let first = rows
            .iter()
            .position(|line| line.contains("LEFT0001"))
            .unwrap();
        assert!(rows[first].contains(" 11 LEFT0001│"));
        assert!(rows[first].ends_with("R"));
        assert_eq!(rows[first + 1], "     LEFT0002│");
        assert_eq!(rows[first + 2], "     LEFTTAIL│");
        assert!(rows[first + 3].ends_with("NEXT"));
    }

    #[test]
    fn turning_wrap_off_restores_the_pan_even_if_scroll_keys_were_pressed() {
        let patch = PATCH.replace("let b = 2;", "000-old-TAIL");
        let mut app = App::new(loaded(&patch), Options::default());
        draw(&mut app, 27, 12);
        press(&mut app, KeyCode::Char('L'));
        assert!(draw(&mut app, 27, 12).contains(" 11 old-TAIL"));
        press(&mut app, KeyCode::Char('W'));
        press(&mut app, KeyCode::Char('0'));
        wheel(&mut app, MouseEventKind::ScrollRight);
        let wrapped = draw(&mut app, 27, 12);
        assert!(wrapped.contains(" 11 000-old-") && wrapped.contains("     TAIL    │"));
        press(&mut app, KeyCode::Char('W'));
        assert!(draw(&mut app, 27, 12).contains(" 11 old-TAIL"));
    }

    #[test]
    fn inline_wrap_keeps_graphemes_and_colors_on_the_continuation() {
        let prefix = "\tlet name = \"界e\u{301}👩\u{200d}💻\"; let n = ";
        let patch = PATCH
            .replace("let b = 2;", &format!("{prefix}211;"))
            .replace("let b = 3;", &format!("{prefix}347;"));
        let mut app = App::new(
            loaded(&patch),
            Options {
                layout: Layout::Inline,
                wrap: true,
                ..Options::default()
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(25, 16)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buffer = terminal.backend().buffer();
        assert!((0..16).any(|y| {
            let code: String = (9..25).map(|x| buffer[(x, y)].symbol()).collect();
            code.trim_end() == "    let name ="
        }));
        let positions = || (0..16).flat_map(|y| (0..25).map(move |x| (x, y)));
        for symbol in ["界", "e\u{301}", "👩\u{200d}💻"] {
            assert!(
                positions().any(|pos| buffer[pos].symbol() == symbol),
                "{symbol}"
            );
        }
        let style = |buffer: &ratatui::buffer::Buffer| {
            let (x, y) = (0..buffer.area.height)
                .flat_map(|y| (0..buffer.area.width - 2).map(move |x| (x, y)))
                .find(|&(x, y)| {
                    buffer[(x, y)].symbol() == "3"
                        && buffer[(x + 1, y)].symbol() == "4"
                        && buffer[(x + 2, y)].symbol() == "7"
                })
                .expect("the complete changed number is visible");
            (buffer[(x, y)].fg, buffer[(x, y)].bg)
        };
        let wrapped = style(buffer);
        assert_ne!(wrapped.0, Color::Reset);
        assert_eq!(wrapped.1, app.palette.added_word);

        press(&mut app, KeyCode::Char('W'));
        let mut wide = Terminal::new(TestBackend::new(80, 16)).unwrap();
        wide.draw(|f| app.draw(f)).unwrap();
        assert_eq!(wrapped, style(wide.backend().buffer()));
    }

    #[test]
    fn a_background_reload_keeps_the_visible_part_of_a_tall_wrapped_line() {
        let code: String = (0..12).map(|n| format!("chunk{n:03}")).collect();
        let patch = big_patch(1).replace(" line 1", &format!(" {code}FINALEND"));
        let mut app = App::new(
            loaded(&patch),
            Options {
                layout: Layout::Inline,
                wrap: true,
                ..Options::default()
            },
        );
        draw(&mut app, 17, 5);
        press(&mut app, KeyCode::PageDown);
        let middle = draw(&mut app, 17, 5);
        assert!(middle.contains("chunk003") && !middle.contains("chunk000"));

        app.finish(Done::Load {
            result: Box::new(Ok(loaded(&format!("{patch}{TWO_FILES}")))),
            remember: None,
            background: true,
        });

        let after = draw(&mut app, 17, 5);
        assert!(
            after.contains("chunk003") && !after.contains("chunk000"),
            "{after}"
        );
    }

    #[test]
    fn a_highlighted_range_stays_whole_on_screen_when_a_narrower_pane_wraps_it() {
        let mut patch = big_patch(40);
        for n in 20..=22 {
            patch = patch.replace(
                &format!(" line {n}\n"),
                &format!(" L{n}-abcdefghijkl-END{n}\n"),
            );
        }
        let mut app = App::new(
            loaded(&patch),
            Options {
                wrap: true,
                ..Options::default()
            },
        );
        draw(&mut app, 120, 10);
        app.jump_to(&Anchor {
            file: "src/big.rs".to_owned(),
            side: Side::New,
            start_line: 20,
            end_line: 22,
        });
        assert!(draw(&mut app, 120, 10).contains("END22"));

        let narrow = draw(&mut app, 40, 10);
        assert!(
            narrow.contains("L20-") && narrow.contains("END22"),
            "{narrow}"
        );
    }

    #[test]
    fn a_glyph_wider_than_the_whole_code_column_is_marked_not_blanked() {
        let spans = |text: &str, avail: usize| {
            let mut spans = Vec::new();
            text_spans(
                &mut spans,
                text,
                TextOffset::default(),
                0,
                avail,
                Style::default(),
                None,
                &[],
                Color::Reset,
                None,
                None,
            );
            spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(spans("界x", 1), "…");
        // A glyph cut at the edge of a wide enough pane can be scrolled into view.
        assert_eq!(spans("a界", 2), "a ");
    }

    #[test]
    fn the_help_shows_wrap_and_sideways_scrolling_on_a_24_row_terminal() {
        let mut app = app();
        press(&mut app, KeyCode::Char('?'));
        let screen = draw(&mut app, 80, 24);
        assert!(screen.contains("wrap"), "{screen}");
        assert!(screen.contains("scroll sideways"), "{screen}");
    }

    #[test]
    fn clicking_an_inline_continuation_keeps_the_old_line_anchor_after_resize() {
        let patch = PATCH.replace("let b = 2;", "HEAD0001HEAD0002OLD_TAIL");
        let mut app = App::new(
            loaded(&patch),
            Options {
                layout: Layout::Inline,
                tabs: true,
                wrap: true,
                ..Options::default()
            },
        );
        let narrow = draw(&mut app, 17, 14);
        let row = narrow
            .lines()
            .position(|line| line.contains("OLD_TAIL"))
            .unwrap();
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 10,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        });
        assert!(draw(&mut app, 55, 14).contains("HEAD0001HEAD0002OLD_TAIL"));
        press(&mut app, KeyCode::Char('c'));
        let anchor = &app.composer.as_ref().unwrap().anchor;
        assert_eq!(
            (
                anchor.file.as_str(),
                anchor.side,
                anchor.start_line,
                anchor.end_line
            ),
            ("src/main.rs", Side::Old, 11, 11)
        );
    }

    #[test]
    fn paging_and_wheel_can_reach_the_end_of_one_tall_line() {
        let code: String = (0..12).map(|n| format!("chunk{n:03}")).collect();
        let patch = big_patch(1).replace(" line 1", &format!(" {code}FINALEND"));
        let mut app = App::new(
            loaded(&patch),
            Options {
                layout: Layout::Inline,
                wrap: true,
                ..Options::default()
            },
        );
        let top = draw(&mut app, 17, 5);
        assert!(top.contains("chunk000") && !top.contains("FINALEND"));
        press(&mut app, KeyCode::PageDown);
        let middle = draw(&mut app, 17, 5);
        assert!(middle.contains("chunk003") && !middle.contains("chunk000"));
        for _ in 0..6 {
            wheel(&mut app, MouseEventKind::ScrollDown);
            draw(&mut app, 17, 5);
        }
        let bottom = draw(&mut app, 17, 5);
        assert!(bottom.contains("FINALEND") && bottom.contains("big.rs"));
        press(&mut app, KeyCode::Char('g'));
        assert!(draw(&mut app, 17, 5).contains("chunk000"));
    }

    #[test]
    fn horizontal_scroll_stops_at_the_last_content_column() {
        // 14 display columns: the tab after "ab" occupies two, as does 界.
        let patch = PATCH.replace("let b = 3;", "ab\t界12345END");
        for (layout, width, limit) in [(Layout::Split, 26, 6), (Layout::Inline, 18, 5)] {
            let mut app = App::new(
                loaded(&patch),
                Options {
                    layout,
                    ..Options::default()
                },
            );
            draw(&mut app, width, 12);
            for _ in 0..20 {
                wheel(&mut app, MouseEventKind::ScrollRight);
            }
            assert_eq!(app.left, limit, "{layout:?}");
            assert!(draw(&mut app, width, 12).contains("END"));
            wheel(&mut app, MouseEventKind::ScrollLeft);
            assert_eq!(app.left, limit - 4);
            draw(&mut app, 80, 12);
            assert_eq!(app.left, 0, "all lines fit after resize");
            press(&mut app, KeyCode::Char('L'));
            assert_eq!(app.left, 0, "keys share the wheel limit");
        }
    }

    #[test]
    fn horizontal_scroll_clips_in_terminal_cells() {
        for (text, room, offset, expected) in
            [("\tabc", 4, 3, " abc"), ("a#\u{fe0f}X", 3, 1, "#\u{fe0f}X")]
        {
            let start = cells(text).saturating_sub(room);
            let mut spans = Vec::new();
            text_spans(
                &mut spans,
                text,
                TextOffset::default(),
                start,
                room,
                Style::default(),
                None,
                &[],
                Color::Reset,
                None,
                None,
            );
            assert_eq!(start, offset);
            assert_eq!(Line::from(spans).to_string(), expected);
        }
    }

    #[test]
    fn horizontal_scroll_reclamps_after_a_layout_switch_or_diff_refresh() {
        let patch = PATCH.replace("let b = 2;", "123456789abcde");
        let mut app = App::new(loaded(&patch), Options::default());
        draw(&mut app, 26, 12);
        for _ in 0..4 {
            wheel(&mut app, MouseEventKind::ScrollRight);
        }
        assert_eq!(app.left, 7, "the old side has seven columns for code");
        press(&mut app, KeyCode::Char('i'));
        draw(&mut app, 26, 12);
        assert_eq!(app.left, 0, "the whole line fits inline");
        press(&mut app, KeyCode::Char('i'));
        wheel(&mut app, MouseEventKind::ScrollRight);
        app.finish(Done::Load {
            result: Box::new(Ok(loaded(TWO_FILES))),
            remember: None,
            background: true,
        });
        draw(&mut app, 26, 12);
        assert_eq!(
            app.left, 0,
            "the replacement diff contains only short lines"
        );
    }

    #[test]
    fn the_horizontal_wheel_does_not_pan_behind_overlays_or_inputs() {
        for key in [
            KeyCode::Char('?'),
            KeyCode::Char('c'),
            KeyCode::Char('O'),
            KeyCode::Char('M'),
            remote::WAKE,
        ] {
            let mut app = app();
            draw(&mut app, 19, 12);
            wheel(&mut app, MouseEventKind::ScrollRight);
            assert!(app.left > 0);
            press(&mut app, KeyCode::Char('0'));
            press(&mut app, key);
            wheel(&mut app, MouseEventKind::ScrollRight);
            assert_eq!(app.left, 0, "after {key:?}");
        }
    }

    #[test]
    fn the_outline_window_keeps_the_horizontal_wheel_off_the_diff() {
        let mut app = app();
        draw(&mut app, 19, 12);
        wheel(&mut app, MouseEventKind::ScrollRight);
        assert!(app.left > 0);
        press(&mut app, KeyCode::Char('0'));
        press(&mut app, KeyCode::Char('T'));
        wheel(&mut app, MouseEventKind::ScrollRight);
        assert_eq!(app.left, 0, "the window covers the diff");
    }

    #[test]
    fn a_files_name_stays_pinned_while_its_lines_scroll() {
        let mut app = App::new(loaded(&big_patch(80)), Options::default());
        app.cursor = 8;
        app.scroll = 6;
        let screen = draw(&mut app, 100, 22);
        let rows: Vec<&str> = screen.lines().collect();
        assert!(
            rows[0].contains("big.rs"),
            "the file name heads the view even with its own row scrolled off:\n{screen}"
        );
        assert!(!rows[1].contains("big.rs"), "the heading is pinned once");

        app.scroll = 0;
        app.cursor = 2;
        let screen = draw(&mut app, 100, 22);
        let rows: Vec<&str> = screen.lines().collect();
        assert!(rows[0].contains("big.rs"));
        assert!(!rows[1].contains("big.rs"), "no duplicate heading");
    }

    #[test]
    fn a_click_under_the_pinned_name_lands_on_the_line_shown_there() {
        let mut app = App::new(loaded(&big_patch(80)), Options::default());
        app.view = Rect::new(0, 0, 120, 22);
        app.cursor = 8;
        app.scroll = 6;
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            app.cursor, 6,
            "the row under the pinned name is the top line"
        );
        assert!(app.selection.is_none());
    }

    pub(super) fn wheel(app: &mut App, kind: MouseEventKind) {
        app.mouse(MouseEvent {
            kind,
            column: 0,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
    }

    #[test]
    fn keys_skip_file_and_hunk_headings() {
        let mut app = app();
        assert_eq!(app.cursor, 2);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.cursor, 3);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.cursor, 2);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.cursor, 5);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.cursor, 2);
    }

    #[test]
    fn a_range_of_only_removed_lines_anchors_to_the_old_side() {
        let patch = "\
diff --git a/x b/x
--- a/x
+++ b/x
@@ -1,3 +1,2 @@
 one
-two
-three
+four
";
        let mut app = App::new(loaded(patch), Options::default());
        app.view = Rect::new(0, 1, 120, 20);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('C'));
        let composer = app.composer.as_ref().expect("a comment box");
        assert_eq!(composer.anchor.side, Side::Old);
        assert_eq!(composer.anchor.start_line, 3);
    }

    #[test]
    fn the_payload_quotes_the_range_and_fences_the_patch() {
        let diff = Diff::parse(PATCH.to_owned());
        let anchor = Anchor {
            file: "src/main.rs".to_owned(),
            side: Side::New,
            start_line: 11,
            end_line: 12,
        };
        let text = payload(&diff, &anchor, 4, 5, "both new");
        assert_eq!(
            text,
            "> src/main.rs L11-L12 (new side). The diff includes the lines around that range:\n\n```diff\n@@ -10,3 +10,4 @@ fn main() {\n let a = 1;\n-let b = 2;\n+let b = 3;\n+let c = 4;\n }\n```\n\nboth new\n"
        );
    }

    #[test]
    fn i_switches_to_one_column_with_removed_lines_above_added_ones() {
        let mut app = app();
        press(&mut app, KeyCode::Char('j'));
        let row = app.current_row();
        press(&mut app, KeyCode::Char('i'));
        assert_eq!(app.current_row(), row, "the cursor stays on its line");
        let screen = draw(&mut app, 100, 16);
        let lines: Vec<&str> = screen.lines().collect();
        let removed = lines.iter().position(|line| line.contains("let b = 2;"));
        let added = lines.iter().position(|line| line.contains("let b = 3;"));
        assert!(
            removed.is_some_and(|removed| added.is_some_and(|added| removed < added)),
            "removed above added, each on its own line:\n{screen}"
        );
        let context = lines
            .iter()
            .find(|line| line.contains("let a = 1;"))
            .expect("the context line");
        assert!(context.contains("10") && !context.contains('│'));
        assert_eq!(context.matches("let a = 1;").count(), 1, "drawn once");

        press(&mut app, KeyCode::Char('i'));
        let screen = draw(&mut app, 100, 16);
        assert!(
            screen
                .lines()
                .any(|line| line.contains("let b = 2;") && line.contains("let b = 3;"))
        );
    }

    #[test]
    fn switching_the_layout_remembers_it() {
        let store = Store::open(std::path::Path::new(":memory:")).expect("in-memory store");
        let mut app = App::new(
            loaded(PATCH),
            Options {
                store: Some(store),
                ..Options::default()
            },
        );
        let saved = |app: &App| {
            app.store
                .as_ref()
                .and_then(|store| store.load_diff_layout().expect("reads"))
        };
        press(&mut app, KeyCode::Char('i'));
        assert_eq!(saved(&app), Some(Layout::Inline));
        press(&mut app, KeyCode::Char('i'));
        assert_eq!(saved(&app), Some(Layout::Split));
        assert!(app.toast.is_none());
    }

    #[test]
    fn switching_the_layout_without_a_store_says_it_will_not_last() {
        let mut app = App::new(loaded(PATCH), Options::default());
        press(&mut app, KeyCode::Char('i'));
        let toast = app.toast.as_ref().expect("a toast");
        assert!(
            toast
                .text
                .starts_with("This layout lasts only until you quit")
        );
    }

    #[test]
    fn a_comment_on_an_inline_removed_line_anchors_to_the_old_side() {
        let mut app = App::new(
            loaded(PATCH),
            Options {
                layout: Layout::Inline,
                ..Options::default()
            },
        );
        app.view = Rect::new(0, 1, 120, 20);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('C'));
        let composer = app.composer.as_ref().expect("a comment box");
        assert_eq!(composer.anchor.side, Side::Old);
        assert_eq!(composer.anchor.start_line, 11);
    }

    #[test]
    fn a_diff_without_changes_says_so() {
        let mut app = App::new(loaded(""), Options::default());
        let screen = draw(&mut app, 80, 10);
        assert!(screen.contains("nothing changed"));
    }

    fn reviewing(patch: &str) -> App {
        let options = Options {
            margin: Margin {
                sends: Sends::Return,
                overview_first: true,
                ..Margin::default()
            },
            ..Options::default()
        };
        let mut app = App::new(loaded(patch), options);
        app.view = Rect::new(0, 1, 120, 20);
        app
    }

    fn outcome_text(app: &App) -> String {
        match &app.outcome {
            Some(Outcome::Sent { text, .. }) => text.clone(),
            other => panic!("expected a sent review, got {other:?}"),
        }
    }

    #[test]
    fn a_review_opens_on_an_overview_of_every_file() {
        let mut app = reviewing(TWO_FILES);
        let screen = draw(&mut app, 100, 12);
        assert!(screen.contains("Review · test"), "{screen}");
        assert!(screen.contains("2 files"), "{screen}");
        assert!(screen.contains("Whole change"), "{screen}");
        assert!(
            screen.contains("a.rs") && screen.contains("b.rs"),
            "{screen}"
        );
        assert_eq!(app.overview, Some(1));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.overview, None);
        assert_eq!(app.current_file(), Some(1));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.overview, Some(2));
    }

    #[test]
    fn pasting_goes_into_the_note_editor() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        app.paste("one\r\ntwo");
        assert_eq!(
            app.note_editor.as_ref().map(|e| e.text.text()).as_deref(),
            Some("one\ntwo")
        );
    }

    #[test]
    fn the_note_editor_edits_at_the_cursor() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "ac");
        press(&mut app, KeyCode::Left);
        type_text(&mut app, "b");
        press(&mut app, KeyCode::End);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        type_text(&mut app, "def");
        press(&mut app, KeyCode::Up);
        app.paste("X");
        assert_eq!(
            app.note_editor.as_ref().map(|e| e.text.text()).as_deref(),
            Some("abcX\ndef")
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(
            app.note_editor.as_ref().map(|e| e.text.text()).as_deref(),
            Some("abcXef")
        );
    }

    #[test]
    fn ctrl_enter_saves_a_note() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "hi");
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        assert!(app.note_editor.is_none());
        assert_eq!(app.notes.global.as_deref(), Some("hi"));
    }

    #[test]
    fn the_note_editor_draws_its_cursor_where_it_is() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "abc");
        press(&mut app, KeyCode::Left);
        let mut terminal = Terminal::new(TestBackend::new(30, 10)).expect("test terminal");
        terminal
            .draw(|f| {
                app.draw_note_editor(f, f.area());
            })
            .expect("draws");
        let reversed: Vec<&str> = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
            .map(|cell| cell.symbol())
            .collect();
        assert_eq!(reversed, ["c"]);
    }

    #[test]
    fn alt_backspace_over_a_wide_space_keeps_the_text_whole() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        app.paste("foo\u{3000}bar");
        app.key(KeyEvent {
            code: KeyCode::Backspace,
            modifiers: KeyModifiers::ALT,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
        assert_eq!(
            app.note_editor.as_ref().map(|e| e.text.text()).as_deref(),
            Some("foo\u{3000}")
        );
    }

    #[test]
    fn ctrl_w_deletes_a_word_in_the_note_editor() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        app.paste("keep this word");
        app.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(
            app.note_editor.as_ref().map(|e| e.text.text()).as_deref(),
            Some("keep this ")
        );
    }

    #[test]
    fn the_note_editor_fits_a_short_area() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        type_text(
            &mut app,
            "a note long enough to wrap onto several rows of text",
        );
        for height in [1, 2, 3, 4] {
            let mut terminal = Terminal::new(TestBackend::new(30, height)).expect("test terminal");
            terminal
                .draw(|f| {
                    app.draw_note_editor(f, f.area());
                })
                .expect("draws");
        }
    }

    #[test]
    fn a_note_on_a_renamed_files_old_path_moves_to_its_new_one() {
        let renamed = "\
diff --git a/old.rs b/new.rs
similarity index 90%
rename from old.rs
rename to new.rs
--- a/old.rs
+++ b/new.rs
@@ -1,1 +1,1 @@
-old
+new
";
        let saved = Rc::new(RefCell::new(None));
        let sink = saved.clone();
        let mut app = App::new(
            loaded(renamed),
            Options {
                margin: Margin {
                    draft: Some(r#"{"files":{"old.rs":"keep this"}}"#.into()),
                    save: Box::new(move |json| *sink.borrow_mut() = json.map(str::to_owned)),
                    sends: Sends::Return,
                    overview_first: true,
                    ..Margin::default()
                },
                ..Options::default()
            },
        );
        assert_eq!(
            app.notes.files.get("new.rs").map(String::as_str),
            Some("keep this")
        );
        assert!(
            saved
                .borrow()
                .as_deref()
                .is_some_and(|s| s.contains("new.rs"))
        );
        press(&mut app, KeyCode::Char('x'));
        assert!(app.notes.files.is_empty());
    }

    #[test]
    fn the_last_file_goes_on_to_the_overview_when_reviewing() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.current_file(), Some(1));
        press(&mut app, KeyCode::Char(']'));
        assert!(app.overview.is_some());
    }

    #[test]
    fn line_file_and_global_notes_go_out_as_one_review() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "split it up");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "rename the file");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "why two?");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.comments.len(), 1);
        assert_eq!(app.unsent(), 3);
        press(&mut app, KeyCode::Char('S'));
        assert!(matches!(app.dialog, Dialog::Verdict));
        press(&mut app, KeyCode::Char('c'));
        assert!(app.quit);
        let text = outcome_text(&app);
        assert!(
            text.starts_with("# Review of test: changes requested"),
            "{text}"
        );
        assert!(text.contains("Global: split it up"), "{text}");
        assert!(
            text.contains("## b.rs\n\n### 1. Whole file\n\nrename the file"),
            "{text}"
        );
        assert!(text.contains("+two"), "{text}");
        assert!(text.contains("why two?"), "{text}");
        assert_eq!(app.comments[0].comment.state, State::Agent);
        assert_eq!(app.notes.count(), 0);
    }

    #[test]
    fn in_a_plain_diff_s_delivers_the_review_to_the_agent_pane() {
        let sent = Rc::new(RefCell::new(None));
        let mut app = app();
        let captured = sent.clone();
        app.deliver = Box::new(move |text| {
            *captured.borrow_mut() = Some(text.to_owned());
            Ok(agent::Agent {
                pane: "%3".to_owned(),
                command: "claude".to_owned(),
            })
        });
        press(&mut app, KeyCode::Char('F'));
        type_text(&mut app, "looks fine");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('a'));
        assert!(!app.quit);
        let text = sent.borrow().clone().unwrap_or_default();
        assert!(
            text.starts_with("# Review of test: approved with notes"),
            "{text}"
        );
        assert!(
            text.contains("## src/main.rs\n\n### 1. Whole file\n\nlooks fine"),
            "{text}"
        );
        assert_eq!(app.notes.count(), 0);
    }

    #[test]
    fn requesting_changes_without_notes_is_refused() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('c'));
        assert!(!app.quit);
        assert_eq!(app.outcome, None);
    }

    #[test]
    fn viewed_files_are_ticked_in_the_overview() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('V'));
        assert!(app.notes.is_viewed(&app.loaded.diff, 0));
        let screen = draw(&mut app, 100, 12);
        assert!(screen.contains(" ✓ M a.rs"), "{screen}");
    }

    fn on_file(app: &App) -> Option<String> {
        app.current_file()
            .map(|file| app.loaded.diff.files()[file].path().to_owned())
    }

    #[test]
    fn h_folds_the_file_to_its_heading_and_l_opens_it() {
        let mut app = App::new(loaded(TWO_FILES), Options::default());
        draw(&mut app, 80, 12);
        let open = app.split.lines().len();
        press(&mut app, KeyCode::Char('h'));
        assert!(app.folded.contains("a.rs"));
        assert!(app.split.lines().len() < open);
        assert!(
            app.split.lines()[app.cursor].folded,
            "cursor rests on the heading"
        );
        assert_eq!(on_file(&app).as_deref(), Some("a.rs"));
        let screen = draw(&mut app, 80, 12);
        assert!(screen.contains("▸ a.rs"), "{screen}");
        assert!(
            !screen.contains("✓ viewed"),
            "folded isn't viewed: {screen}"
        );
        assert!(!screen.contains("old"), "{screen}");
        assert!(screen.contains("two"), "{screen}");
        // j moves from the folded heading into the next file.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(on_file(&app).as_deref(), Some("b.rs"));
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(on_file(&app).as_deref(), Some("a.rs"));
        press(&mut app, KeyCode::Char('l'));
        assert!(app.folded.is_empty());
        assert_eq!(app.split.lines().len(), open);
        assert!(
            app.split.lines()[app.cursor].is_content(),
            "cursor on its first line"
        );
        assert_eq!(on_file(&app).as_deref(), Some("a.rs"));
        assert!(draw(&mut app, 80, 12).contains("old"));
    }

    #[test]
    fn marking_a_file_viewed_folds_it_and_unmarking_opens_it() {
        let mut app = App::new(loaded(TWO_FILES), Options::default());
        press(&mut app, KeyCode::Char('w'));
        assert!(app.notes.is_viewed(&app.loaded.diff, 0));
        assert!(app.folded.contains("a.rs"));
        let screen = draw(&mut app, 80, 12);
        assert!(screen.contains("▸ a.rs +1 −1  ✓ viewed"), "{screen}");
        // Opened again, it still says viewed.
        press(&mut app, KeyCode::Char('l'));
        let screen = draw(&mut app, 80, 12);
        assert!(screen.contains("▎ a.rs +1 −1  ✓ viewed"), "{screen}");
        assert!(screen.contains("old"), "{screen}");
        press(&mut app, KeyCode::Char('w'));
        assert!(!app.notes.is_viewed(&app.loaded.diff, 0));
        assert!(app.folded.is_empty());
        assert!(!draw(&mut app, 80, 12).contains("✓ viewed"));
        // From the overview too.
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('w'));
        assert!(app.folded.contains("b.rs"));
    }

    #[test]
    fn viewed_files_open_folded_and_opening_one_from_the_overview_unfolds_it() {
        let mut first = App::new(loaded(TWO_FILES), Options::default());
        press(&mut first, KeyCode::Char('w'));
        let draft = first.notes.to_json();
        let options = Options {
            margin: Margin {
                draft,
                overview_first: true,
                ..Margin::default()
            },
            ..Options::default()
        };
        let mut app = App::new(loaded(TWO_FILES), options);
        assert!(app.folded.contains("a.rs"));
        assert!(app.split.lines()[app.cursor].folded);
        press(&mut app, KeyCode::Enter);
        assert!(app.folded.is_empty());
        assert_eq!(on_file(&app).as_deref(), Some("a.rs"));
    }

    #[test]
    fn a_folded_file_that_changes_on_reload_opens_again() {
        let mut app = App::new(loaded(TWO_FILES), Options::default());
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(app.folded.len(), 2);
        let changed = TWO_FILES.replace("+two", "+three");
        app.finish(Done::Load {
            result: Box::new(Ok(loaded(&changed))),
            remember: None,
            background: true,
        });
        assert!(app.folded.contains("a.rs"));
        assert!(!app.folded.contains("b.rs"));
    }

    #[test]
    fn quitting_a_review_with_unsent_notes_takes_a_second_q() {
        let mut app = reviewing(TWO_FILES);
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "hm");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.quit);
        press(&mut app, KeyCode::Char('q'));
        assert!(app.quit);
        assert_eq!(app.outcome, None);
    }

    #[test]
    fn notes_are_saved_as_they_change_and_come_back() {
        let saved = Rc::new(RefCell::new(None));
        let sink = saved.clone();
        let options = Options {
            margin: Margin {
                save: Box::new(move |json| *sink.borrow_mut() = json.map(str::to_owned)),
                ..Margin::default()
            },
            ..Options::default()
        };
        let mut app = App::new(loaded(PATCH), options);
        press(&mut app, KeyCode::Char('M'));
        type_text(&mut app, "kept");
        press(&mut app, KeyCode::Enter);
        let draft = saved.borrow().clone();
        let again = App::new(
            loaded(PATCH),
            Options {
                margin: Margin {
                    draft,
                    ..Margin::default()
                },
                ..Options::default()
            },
        );
        assert_eq!(again.notes.global.as_deref(), Some("kept"));
    }

    /// Three files under two directories, two of them a directory deep.
    const TREE: &str = "\
diff --git a/src/core/a.rs b/src/core/a.rs
--- a/src/core/a.rs
+++ b/src/core/a.rs
@@ -1,1 +1,2 @@
 one
+two
diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,1 +1,1 @@
-old main
+new main
diff --git a/docs/links.md b/docs/links.md
--- a/docs/links.md
+++ b/docs/links.md
@@ -1,1 +1,1 @@
-old link
+new link
";

    fn tree_app() -> App {
        let mut app = App::new(loaded(TREE), Options::default());
        app.view = Rect::new(0, 1, 120, 20);
        app
    }

    /// The outline's own columns of the screen, above the footer.
    fn beside(frame: &str) -> String {
        let rows: Vec<&str> = frame.lines().collect();
        let footer = if rows.len() >= 6 { 2 } else { 1 };
        rows[..rows.len().saturating_sub(footer)]
            .iter()
            .map(|row| {
                row.chars()
                    .take(OUTLINE_COLUMNS as usize)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The entry the outline marks as the one the cursor is in, as far as the
    /// row goes.
    fn picked(frame: &str) -> String {
        beside(frame)
            .lines()
            .find_map(|row| row.split_once('›').map(|(_, row)| row.to_owned()))
            .unwrap_or_default()
    }

    fn click(app: &mut App, column: u16, row: u16) {
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    #[test]
    fn a_release_over_the_outline_ends_a_drag_begun_in_the_diff() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        click(&mut app, 60, 3);
        assert!(app.drag_origin.is_some(), "the press began a drag");
        app.mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 10,
            row: 3,
            modifiers: KeyModifiers::NONE,
        });
        assert!(
            app.drag_origin.is_none(),
            "the release over the outline did not end the drag"
        );
        assert!(
            app.can_refresh(),
            "the diff waits on a drag that never ends"
        );
    }
    #[test]
    fn the_outline_beside_the_diff_lists_the_files_by_directory() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        let screen = draw(&mut app, 120, 20);
        let side = beside(&screen);
        for entry in ["src/", "core/", "a.rs", "main.rs", "docs/", "links.md"] {
            assert!(side.contains(entry), "{entry} missing:\n{screen}");
        }
        // The diff keeps a column of its own beside it, and still shows.
        assert!(app.view.x >= OUTLINE_COLUMNS);
        assert!(screen.contains("new main"), "{screen}");
        assert!(picked(&screen).contains("a.rs"), "{screen}");
    }

    /// `src` left for `docs` and met again: the directory is one entry.
    #[test]
    fn an_outline_move_opens_that_file() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        // Down the tree: a directory holds no file, so the move goes past it.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.current_file(), Some(1));
        let screen = draw(&mut app, 120, 20);
        assert!(screen.contains("new main"), "{screen}");
        assert!(picked(&screen).contains("main.rs"), "{screen}");
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.current_file(), Some(0));
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.current_file(), Some(2));
        assert!(draw(&mut app, 120, 20).contains("new link"));
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.current_file(), Some(0));
    }

    #[test]
    fn dragging_the_outline_s_edge_resizes_it_beside_the_diff() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        let drag = |app: &mut App, kind: MouseEventKind, column: u16| {
            app.mouse(MouseEvent {
                kind,
                column,
                row: 3,
                modifiers: KeyModifiers::NONE,
            });
        };
        drag(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            OUTLINE_COLUMNS - 1,
        );
        drag(&mut app, MouseEventKind::Drag(MouseButton::Left), 49);
        drag(&mut app, MouseEventKind::Up(MouseButton::Left), 49);
        draw(&mut app, 120, 20);
        assert_eq!(app.view.x, 50);
        assert!(
            app.drag_origin.is_none(),
            "the edge's drag is no drag in the diff"
        );
    }

    #[test]
    fn angle_brackets_resize_the_outline_beside_the_diff() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        assert_eq!(app.view.x, OUTLINE_COLUMNS);
        press(&mut app, KeyCode::Char('>'));
        draw(&mut app, 120, 20);
        assert_eq!(app.view.x, OUTLINE_COLUMNS + 4);
        press(&mut app, KeyCode::Char('<'));
        press(&mut app, KeyCode::Char('<'));
        draw(&mut app, 120, 20);
        assert_eq!(app.view.x, OUTLINE_COLUMNS - 4);
    }

    #[test]
    fn an_outline_move_to_a_file_with_no_hunks_puts_its_own_name_at_the_top() {
        // Pure renames have no hunks, so their headers sit one under the other.
        let patch: String = (0..30)
            .map(|n| {
                format!(
                    "diff --git a/old{n}.rs b/new{n}.rs\nsimilarity index 100%\nrename from old{n}.rs\nrename to new{n}.rs\n"
                )
            })
            .collect();
        let mut app = App::new(loaded(&patch), Options::default());
        draw(&mut app, 120, 20);
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        for _ in 0..5 {
            press(&mut app, KeyCode::Char('j'));
        }
        let screen = draw(&mut app, 120, 20);
        let top: String = screen
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .skip(OUTLINE_COLUMNS as usize)
            .collect();
        let file = app.current_file().expect("a file is under the cursor");
        let name = app.loaded.diff.files()[file].path().to_owned();
        assert!(top.contains(&name), "{name} is not at the top:\n{screen}");
    }

    #[test]
    fn an_outline_move_brings_that_file_to_the_top_of_the_diff() {
        // Three files, each taller than the screen, so a jump down lands the
        // next file's first line at the bottom unless the view is moved to it.
        let patch: String = ["a.rs", "b.rs", "c.rs"]
            .iter()
            .map(|name| {
                let added: String = (0..40).map(|n| format!("+{name} line {n}\n")).collect();
                format!(
                    "diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n@@ -0,0 +1,40 @@\n{added}"
                )
            })
            .collect();
        let mut app = App::new(loaded(&patch), Options::default());
        draw(&mut app, 120, 20);
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        for (key, name) in [('j', "b.rs"), ('j', "c.rs"), ('k', "b.rs")] {
            press(&mut app, KeyCode::Char(key));
            let screen = draw(&mut app, 120, 20);
            let top: String = screen
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .skip(OUTLINE_COLUMNS as usize)
                .collect();
            assert!(top.contains(name), "{name} is not at the top:\n{screen}");
        }
    }

    #[test]
    fn an_outline_move_brings_a_file_to_the_top_past_wrapped_lines() {
        // The first file's lines wrap, so it has more rows than lines.
        let long = "word ".repeat(60);
        let patch: String = ["a.rs", "b.rs"]
            .iter()
            .map(|name| {
                let added: String = (0..40)
                    .map(|n| format!("+{name} {n} {long}\n"))
                    .collect();
                format!(
                    "diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n@@ -0,0 +1,40 @@\n{added}"
                )
            })
            .collect();
        let mut app = App::new(loaded(&patch), Options::default());
        app.wrap = true;
        draw(&mut app, 120, 20);
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        press(&mut app, KeyCode::Char('j'));
        let screen = draw(&mut app, 120, 20);
        let top: String = screen
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .skip(OUTLINE_COLUMNS as usize)
            .collect();
        assert!(top.contains("b.rs"), "b.rs is not at the top:\n{screen}");
    }

    #[test]
    fn h_and_l_fold_the_directories_around_the_cursor() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        // The cursor is in `src/core`: h folds that, and the files under it go.
        press(&mut app, KeyCode::Char('h'));
        let side = beside(&draw(&mut app, 120, 20));
        assert!(!side.contains("a.rs"), "{side}");
        assert!(side.contains("main.rs"), "{side}");
        press(&mut app, KeyCode::Char('l'));
        assert!(beside(&draw(&mut app, 120, 20)).contains("a.rs"));
        // h again goes up a directory; l opens them from the inside out.
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Char('h'));
        let side = beside(&draw(&mut app, 120, 20));
        assert!(!side.contains("main.rs"), "{side}");
        press(&mut app, KeyCode::Char('l'));
        let side = beside(&draw(&mut app, 120, 20));
        assert!(
            !side.contains("a.rs"),
            "the outer fold still holds it:\n{side}"
        );
        press(&mut app, KeyCode::Char('l'));
        let side = beside(&draw(&mut app, 120, 20));
        assert!(side.contains("a.rs"), "{side}");
        assert!(side.contains("main.rs"), "{side}");
    }

    /// `src` holds the files the cursor walks to, and `docs` has one of its
    /// own before them.
    const DEEP: &str = "\
diff --git a/docs/c.md b/docs/c.md
--- a/docs/c.md
+++ b/docs/c.md
@@ -1,1 +1,1 @@
-old c
+new c
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,1 +1,1 @@
-old a
+new a
diff --git a/src/b.rs b/src/b.rs
--- a/src/b.rs
+++ b/src/b.rs
@@ -1,1 +1,1 @@
-old b
+new b
diff --git a/src/d.rs b/src/d.rs
--- a/src/d.rs
+++ b/src/d.rs
@@ -1,1 +1,1 @@
-old d
+new d
";

    #[test]
    fn folding_from_a_deep_file_leaves_the_other_directories_alone() {
        let mut app = App::new(loaded(DEEP), Options::default());
        app.view = Rect::new(0, 1, 120, 20);
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        // Past `docs/c.md` and the first two files of `src`, to `src/d.rs`.
        for _ in 0..3 {
            press(&mut app, KeyCode::Char('j'));
            draw(&mut app, 120, 20);
        }
        assert_eq!(app.current_file(), Some(3));
        press(&mut app, KeyCode::Char('h'));
        draw(&mut app, 120, 20);
        press(&mut app, KeyCode::Char('h'));
        let side = beside(&draw(&mut app, 120, 20));
        assert!(
            side.contains("▸ src/"),
            "the deep file's own directory folded:\n{side}"
        );
        assert!(
            side.contains("▾ docs/"),
            "a directory the file does not hang under was folded:\n{side}"
        );
        assert!(side.contains("c.md"), "{side}");
    }
    #[test]
    fn a_file_folded_in_the_diff_opens_when_the_outline_goes_to_it() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('h'));
        assert!(app.folded.contains("src/core/a.rs"));
        press(&mut app, KeyCode::Char('t'));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.current_file(), Some(1));
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.current_file(), Some(0));
        assert!(app.folded.is_empty(), "going to the file opens it");
    }

    #[test]
    fn a_match_inside_a_folded_directory_is_reached() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.current_file(), Some(2));
        press(&mut app, KeyCode::Char('h'));
        let frame = draw(&mut app, 120, 20);
        assert!(!beside(&frame).contains("links.md"), "{frame}");
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.current_file(), Some(1));
        // A fold holds nothing back from a search.
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "links");
        let frame = draw(&mut app, 120, 20);
        assert!(beside(&frame).contains("links.md"), "{frame}");
        // The match is gone to, and its directory shows around it.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.current_file(), Some(2));
        let frame = draw(&mut app, 120, 20);
        assert!(beside(&frame).contains("links.md"), "{frame}");
    }
    #[test]
    fn t_and_t_toggle_and_switch_the_outline_form() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.form(), Some(OutlineForm::Sidebar));
        press(&mut app, KeyCode::Char('t'));
        assert!(app.outline.is_none());
        press(&mut app, KeyCode::Char('T'));
        assert_eq!(app.form(), Some(OutlineForm::Window));
        // A fold made in one form is kept in the other.
        press(&mut app, KeyCode::Char('h'));
        let shown = |app: &App| -> Vec<String> {
            let open = app.outline.as_ref().expect("the outline is open");
            open.tree
                .visible()
                .iter()
                .map(|&node| open.tree.nodes[node].label.clone())
                .collect()
        };
        let folded = shown(&app);
        assert!(!folded.iter().any(|label| label == "a.rs"), "{folded:?}");
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.form(), Some(OutlineForm::Sidebar));
        assert_eq!(shown(&app), folded);
        press(&mut app, KeyCode::Char('T'));
        assert_eq!(app.form(), Some(OutlineForm::Window));
        assert_eq!(shown(&app), folded);
        press(&mut app, KeyCode::Char('T'));
        assert!(app.outline.is_none());
    }
    #[test]
    fn a_window_over_the_diff_takes_every_key() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('T'));
        let before = (
            app.current_file(),
            app.toast.as_ref().map(|toast| toast.text.clone()),
        );
        // Nothing reaches the diff behind the window: not its overview, its
        // reloads, nor its next file.
        for key in ['O', 'r', 'o', ']'] {
            press(&mut app, KeyCode::Char(key));
        }
        assert!(app.overview.is_none());
        assert_eq!(app.current_file(), before.0);
        assert_eq!(app.toast.as_ref().map(|toast| toast.text.clone()), before.1);
        assert_eq!(app.form(), Some(OutlineForm::Window));
        // `q` closes the window and leaves the diff open.
        press(&mut app, KeyCode::Char('q'));
        assert_eq!(app.form(), None);
        assert!(!app.quit);
    }
    #[test]
    fn a_diff_without_files_says_there_is_nothing_to_outline() {
        let mut app = App::new(loaded(""), Options::default());
        app.view = Rect::new(0, 1, 120, 20);
        press(&mut app, KeyCode::Char('t'));
        assert!(app.outline.is_none());
        assert_eq!(
            app.toast.as_ref().map(|toast| toast.text.as_str()),
            Some("This diff has no files")
        );
    }

    #[test]
    fn only_a_file_click_in_the_outline_leaves_the_review_overview() {
        let mut app = reviewing(TREE);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('t'));
        press(&mut app, KeyCode::Tab);
        draw(&mut app, 120, 20);
        assert_eq!(app.overview, Some(1));
        for row in [0, 1, 8] {
            click(&mut app, 3, row);
            assert_eq!(app.overview, Some(1));
        }
        click(&mut app, 3, 4);
        assert_eq!(app.overview, None);
        assert_eq!(app.current_file(), Some(1));
        assert!(draw(&mut app, 120, 20).contains("new main"));
    }

    #[test]
    fn a_click_on_the_outline_is_not_a_click_on_the_diff() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        draw(&mut app, 120, 20);
        click(&mut app, 3, 6);
        // The click follows the outline entry; it starts no diff selection or drag.
        assert!(app.drag_origin.is_none() && app.selection.is_none());
        let on_entry = (app.cursor, app.scroll);
        // The diff itself still takes a click.
        click(&mut app, 100, 6);
        assert_ne!((app.cursor, app.scroll), on_entry);
    }

    /// Files of `lines` rows each, so the diff is taller than the screen.
    fn tall_tree(lines: usize) -> String {
        let mut patch = String::new();
        for name in ["a", "b"] {
            patch.push_str(&format!(
                "diff --git a/{name}.rs b/{name}.rs\n--- a/{name}.rs\n+++ b/{name}.rs\n@@ -1,{lines} +1,{lines} @@\n"
            ));
            for line in 1..=lines {
                patch.push_str(&format!(" line {line}\n"));
            }
        }
        patch
    }

    #[test]
    fn the_outline_follows_the_diff_as_the_wheel_moves_it() {
        let mut app = App::new(loaded(&tall_tree(30)), Options::default());
        app.view = Rect::new(0, 1, 120, 20);
        press(&mut app, KeyCode::Char('t'));
        assert!(picked(&draw(&mut app, 120, 20)).contains("a.rs"));
        // The cursor is the authority: a wheel over the panel scrolls the
        // diff, and the panel marks the file the cursor came to.
        for _ in 0..10 {
            wheel(&mut app, MouseEventKind::ScrollDown);
        }
        let screen = draw(&mut app, 120, 20);
        assert_eq!(app.current_file(), Some(1));
        assert!(picked(&screen).contains("b.rs"), "{screen}");
    }

    #[test]
    fn a_reload_changes_the_tree() {
        let mut app = tree_app();
        press(&mut app, KeyCode::Char('t'));
        assert!(beside(&draw(&mut app, 120, 20)).contains("main.rs"));
        let remember = app.remember();
        app.finish(Done::Load {
            result: Box::new(Ok(loaded(TWO_FILES))),
            remember,
            background: true,
        });
        let side = beside(&draw(&mut app, 120, 20));
        assert!(side.contains("a.rs") && side.contains("b.rs"), "{side}");
        assert!(!side.contains("main.rs"), "{side}");
    }

    #[test]
    fn a_screen_too_narrow_for_both_keeps_the_diff_alone() {
        let mut app = tree_app();
        app.view.width = OUTLINE_MIN_SCREEN - 1;
        press(&mut app, KeyCode::Char('t'));
        assert!(app.outline.is_none());
        assert_eq!(
            app.toast.as_ref().map(|toast| toast.text.as_str()),
            Some("The screen is too narrow for the outline")
        );
        app.view.width = OUTLINE_MIN_SCREEN;
        press(&mut app, KeyCode::Char('t'));
        assert!(app.outline.is_some());
        draw(&mut app, OUTLINE_MIN_SCREEN - 1, 20);
        assert!(app.outline.is_none());
    }

    #[test]
    fn dragging_lines_copies_their_code_on_release() {
        let mut app = app();
        press(&mut app, KeyCode::Char('i'));
        let screen = draw(&mut app, 100, 20);
        let row_of = |needle: &str| {
            screen
                .lines()
                .position(|line| line.contains(needle))
                .expect(needle) as u16
        };
        let first = row_of("let b = 2;");
        let last = row_of("let c = 4;");
        let send = |app: &mut App, kind: MouseEventKind, row: u16| {
            app.mouse(MouseEvent {
                kind,
                column: 20,
                row,
                modifiers: KeyModifiers::NONE,
            });
        };
        send(&mut app, MouseEventKind::Down(MouseButton::Left), first);
        send(&mut app, MouseEventKind::Drag(MouseButton::Left), last);
        send(&mut app, MouseEventKind::Up(MouseButton::Left), last);
        assert_eq!(
            app.copy.as_deref(),
            Some("let b = 2;\nlet b = 3;\nlet c = 4;")
        );
        assert_eq!(
            app.toast.as_ref().map(|toast| toast.text.as_str()),
            Some("Copied 3 lines")
        );
    }

    #[test]
    fn dragging_one_side_in_split_view_copies_only_that_side() {
        let mut app = app();
        let screen = draw(&mut app, 100, 20);
        let row = screen
            .lines()
            .position(|line| line.contains("let b = 3;"))
            .expect("added row") as u16;
        let next = screen
            .lines()
            .position(|line| line.contains("let c = 4;"))
            .expect("second added row") as u16;
        let right_col = 75;
        let send = |app: &mut App, kind: MouseEventKind, y: u16| {
            app.mouse(MouseEvent {
                kind,
                column: right_col,
                row: y,
                modifiers: KeyModifiers::NONE,
            });
        };
        send(&mut app, MouseEventKind::Down(MouseButton::Left), row);
        send(&mut app, MouseEventKind::Drag(MouseButton::Left), next);
        send(&mut app, MouseEventKind::Up(MouseButton::Left), next);
        assert_eq!(app.copy.as_deref(), Some("let b = 3;\nlet c = 4;"));
    }

    #[test]
    fn clicking_without_dragging_does_not_copy_in_diff() {
        let mut app = app();
        let screen = draw(&mut app, 100, 20);
        let row = screen
            .lines()
            .position(|line| line.contains("let a = 1;"))
            .expect("context row") as u16;
        click(&mut app, 20, row);
        app.mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 20,
            row,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.copy, None);
    }

    #[test]
    fn dragging_over_the_review_overview_does_not_copy_hidden_diff_rows() {
        let mut app = reviewing(TWO_FILES);
        draw(&mut app, 100, 20);
        assert!(app.overview.is_some());
        let send = |app: &mut App, kind: MouseEventKind, row: u16| {
            app.mouse(MouseEvent {
                kind,
                column: 75,
                row,
                modifiers: KeyModifiers::NONE,
            });
        };
        send(&mut app, MouseEventKind::Down(MouseButton::Left), 3);
        send(&mut app, MouseEventKind::Drag(MouseButton::Left), 6);
        send(&mut app, MouseEventKind::Up(MouseButton::Left), 6);
        assert_eq!(app.copy, None);
        assert!(app.drag_origin.is_none());
    }

    #[test]
    fn next_and_previous_hunk_jump_between_hunks_and_skip_folded_files() {
        let patch = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ a/a.rs
@@ -1,4 +1,4 @@
 ctx1
 ctx2
-a_one
+a_one_new
 ctx3
@@ -10,4 +10,4 @@
 ctx4
 ctx5
-a_two
+a_two_new
 ctx6
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ a/b.rs
@@ -1,1 +1,1 @@
-b_one
+b_one_new
diff --git a/c.rs b/c.rs
--- a/c.rs
+++ a/c.rs
@@ -1,3 +1,3 @@
 ctx7
-c_one
+c_one_new
";
        let mut app = App::new(loaded(patch), Options::default());
        draw(&mut app, 100, 8);
        let row_text = |app: &App| -> String {
            let row = app.current_row().expect("cursor on content");
            app.loaded.diff.content(row).to_owned()
        };
        assert_eq!(row_text(&app), "ctx1");

        // From hunk 0's leading context, `}` advances to hunk 1's first edit,
        // and the cursor stays within the visible viewport even with a pinned header.
        app.key(KeyEvent::new(KeyCode::Char('}'), KeyModifiers::NONE));
        assert_eq!(row_text(&app), "a_two_new");
        let first = app.screen_line(app.cursor);
        assert!(
            first >= app.scroll && first < app.scroll + app.screen_room(app.scroll),
            "cursor off screen (first={first}, scroll={}, room={})",
            app.scroll,
            app.screen_room(app.scroll)
        );

        // Fold b.rs so `}` skips directly to c.rs's first edit.
        app.set_folded(1, true);
        app.key(KeyEvent::new(KeyCode::Char('}'), KeyModifiers::NONE));
        assert_eq!(row_text(&app), "c_one_new");

        // `{` jumps back over folded b.rs to hunk 1's first edit, then to hunk 0's first edit.
        app.key(KeyEvent::new(KeyCode::Char('{'), KeyModifiers::NONE));
        assert_eq!(row_text(&app), "a_two_new");
        app.key(KeyEvent::new(KeyCode::Char('{'), KeyModifiers::NONE));
        assert_eq!(row_text(&app), "a_one_new");

        // In split view, a linediff-shifted replacement lands on its first added line
        // and `}` advances to the next hunk without getting stuck inside the block.
        let shifted = "\
diff --git a/s.rs b/s.rs
--- a/s.rs
+++ a/s.rs
@@ -1,2 +1,4 @@
-let x = 1;
+let a = 0;
+let b = 0;
+let x = 2;
 ctx
@@ -10,1 +12,1 @@
-old
+new
";
        let mut shifted_app = App::new(loaded(shifted), Options::default());
        draw(&mut shifted_app, 100, 12);
        shifted_app.key(KeyEvent::new(KeyCode::Char('}'), KeyModifiers::NONE));
        assert_eq!(row_text(&shifted_app), "new");
    }

    #[test]
    fn scrolloff_with_wrap_still_pages_through_a_tall_wrapped_line() {
        let long = "w".repeat(600);
        let patch = format!(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ a/a.rs\n@@ -1,3 +1,3 @@\n-{long}\n+{long}\n after_tall\n"
        );
        // Half-page down with scrolloff = 999 on an even-room viewport must reach `after_tall`.
        let mut app = App::new(
            loaded(&patch),
            Options {
                layout: Layout::Inline,
                wrap: true,
                scrolloff: 999,
                ..Options::default()
            },
        );
        draw(&mut app, 40, 12); // body height = 10
        for _ in 0..10 {
            app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        }
        assert_eq!(
            app.scroll,
            app.max_scroll(),
            "expected ctrl+d with scrolloff=999 to reach max_scroll past the tall wrapped line"
        );
        assert!(
            draw(&mut app, 40, 12).contains("after_tall"),
            "expected `after_tall` to be visible after ctrl+d"
        );

        // Mouse wheel down with scrolloff = 3 must also advance past the tall wrapped line.
        let mut wheel_app = App::new(
            loaded(&patch),
            Options {
                layout: Layout::Inline,
                wrap: true,
                scrolloff: 3,
                ..Options::default()
            },
        );
        draw(&mut wheel_app, 40, 12);
        for _ in 0..12 {
            wheel_app.mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 10,
                row: 5,
                modifiers: KeyModifiers::NONE,
            });
            draw(&mut wheel_app, 40, 12);
        }
        assert_eq!(
            wheel_app.scroll,
            wheel_app.max_scroll(),
            "expected wheel down with scrolloff=3 to reach max_scroll"
        );
    }

    #[test]
    fn scrolloff_keeps_focused_comments_and_mouse_drags_in_place() {
        let mut patch =
            String::from("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ a/a.rs\n@@ -1,40 +1,40 @@\n");
        for i in 1..=40 {
            patch.push_str(&format!(" line_{i:02}\n"));
        }
        let mut app = App::new(
            loaded(&patch),
            Options {
                scrolloff: 5,
                ..Options::default()
            },
        );
        draw(&mut app, 80, 14); // body height = 12
        // Focus a multi-line comment range (lines 20..=27) and draw: scroll must keep the range visible.
        app.cursor = 20;
        app.focus = Some((20, 27));
        app.follow_focus(20, 27);
        let expected_scroll = app.scroll;
        draw(&mut app, 80, 14);
        assert_eq!(app.scroll, expected_scroll);

        // Shrinking only the height (without a width reflow) keeps the focused range on screen.
        app.cursor = 25;
        app.focus = Some((25, 27));
        app.scroll = 19;
        draw(&mut app, 80, 8); // body height = 6, room = 5
        let end = app.screen_line(28);
        assert!(
            app.screen_line(25) >= app.scroll && end <= app.scroll + app.screen_room(app.scroll),
            "focused range off screen after height shrink (scroll={}, room={})",
            app.scroll,
            app.screen_room(app.scroll)
        );
        draw(&mut app, 80, 14);

        // Dragging inside the top scrolloff margin must not scroll the viewport under the pointer.
        app.focus = None;
        app.scroll = 15;
        let send = |app: &mut App, kind: MouseEventKind, row: u16| {
            app.mouse(MouseEvent {
                kind,
                column: 60,
                row,
                modifiers: KeyModifiers::NONE,
            });
        };
        send(&mut app, MouseEventKind::Down(MouseButton::Left), 2);
        draw(&mut app, 80, 14);
        assert_eq!(app.scroll, 15);
        send(&mut app, MouseEventKind::Drag(MouseButton::Left), 3);
        draw(&mut app, 80, 14);
        assert_eq!(app.scroll, 15);
    }

    #[test]
    fn scrolloff_keeps_context_above_and_below_cursor_and_centers_when_large() {
        let mut patch =
            String::from("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ a/a.rs\n@@ -1,40 +1,40 @@\n");
        for i in 1..=40 {
            patch.push_str(&format!(" line_{i:02}\n"));
        }
        let mut app = App::new(
            loaded(&patch),
            Options {
                scrolloff: 2,
                ..Options::default()
            },
        );
        draw(&mut app, 80, 12); // body height = 10
        assert_eq!(app.scroll, 0);

        // Move down past (10 - 2 = 8) rows; scroll advances to keep 2 rows below cursor.
        for _ in 0..8 {
            app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        let first = app.screen_line(app.cursor);
        assert!(
            first + 2 < app.scroll + app.screen_room(app.scroll),
            "expected at least 2 rows below cursor (first={first}, scroll={})",
            app.scroll
        );

        // Large scrolloff centers the cursor after half-page jumps.
        app.scrolloff = 999;
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        let room = app.screen_room(app.scroll);
        let offset = app.screen_line(app.cursor) - app.scroll;
        let expected_mid = room / 2;
        assert!(
            offset.abs_diff(expected_mid) <= 1,
            "expected centered cursor (offset={offset}, room={room})"
        );

        // Jumping up keeps context above the cursor too.
        app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        let offset = app.screen_line(app.cursor) - app.scroll;
        assert!(
            offset >= (room.saturating_sub(1)) / 2,
            "expected centered cursor moving up (offset={offset}, room={room})"
        );
    }

    #[test]
    fn scrolloff_with_wrap_keeps_margins_around_fitting_lines_and_scrolls_smoothly() {
        let mut patch =
            String::from("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ a/a.rs\n@@ -1,35 +1,35 @@\n");
        for i in 1..=18 {
            patch.push_str(&format!(" before_{i:02}\n"));
        }
        // Width 40 inline gutter is 8 columns, leaving 32 columns per wrapped row;
        // 140 chars wraps to 5 rows (`span = 5`), fitting with `2 + 5 + 2 <= 9`.
        let wrapped = format!("wrapped_{}", "x".repeat(132));
        patch.push_str(&format!("+{wrapped}\n"));
        for i in 1..=16 {
            patch.push_str(&format!(" after_{i:02}\n"));
        }
        let mut app = App::new(
            loaded(&patch),
            Options {
                layout: Layout::Inline,
                wrap: true,
                scrolloff: 2,
                ..Options::default()
            },
        );
        draw(&mut app, 40, 12); // body height = 10, pinned header leaves room = 9
        let wrapped_line = (0..app.split.lines().len())
            .find(|&line| app.screen_line(line + 1) - app.screen_line(line) == 5)
            .expect("expected a 5-row wrapped line");
        while app.cursor <= wrapped_line {
            app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        // Moving back up onto the 5-row wrapped line must restore 2 context rows above `first`.
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(app.cursor, wrapped_line);
        let first = app.screen_line(wrapped_line);
        let last = app.screen_line(wrapped_line + 1) - 1;
        assert!(
            first >= app.scroll + 2 && last + 2 < app.scroll + app.screen_room(app.scroll),
            "expected 2 context rows above and below wrapped line (first={first}, last={last}, scroll={}, room={})",
            app.scroll,
            app.screen_room(app.scroll)
        );

        // When `span + 2 * scrolloff > room`, margins clamp symmetrically without bouncing on redraw.
        app.scrolloff = 4;
        app.follow_cursor();
        let settled = app.scroll;
        draw(&mut app, 40, 12);
        assert_eq!(app.scroll, settled);
        assert!(first >= app.scroll + 2 && last + 2 < app.scroll + app.screen_room(app.scroll));

        // Wheel down and ctrl+d must advance smoothly past the 5-row wrapped line without snapping back.
        app.scrolloff = 2;
        app.follow_cursor();
        let before_wheel = app.scroll;
        app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        draw(&mut app, 40, 12);
        assert_eq!(app.scroll, before_wheel + WHEEL_ROWS);

        app.follow_cursor();
        let before_half_page = app.scroll;
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        draw(&mut app, 40, 12);
        assert!(app.scroll > before_half_page);

        // In a 2-row body, scrolling up to the first edit keeps the cursor visible; a 3-row body keeps both headings.
        let mut tiny = App::new(loaded(&patch), Options::default());
        draw(&mut tiny, 80, 4); // body height = 2
        tiny.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        tiny.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        tiny.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        tiny.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        let screen = draw(&mut tiny, 80, 4);
        assert!(
            screen.contains("before_01"),
            "cursor off screen in 2-row body:\n{screen}"
        );
        let three_row = draw(&mut tiny, 80, 5); // body height = 3
        tiny.follow_cursor();
        let three_row_after = draw(&mut tiny, 80, 5);
        assert_eq!(tiny.scroll, 0, "{three_row}\n---\n{three_row_after}");

        // Searching a long unwrapped line and toggling wrap on keeps the matched tail visible.
        let mut search_app = App::new(
            loaded(&patch.replace(&wrapped, &format!("{wrapped}NEEDLE"))),
            Options {
                layout: Layout::Inline,
                wrap: false,
                ..Options::default()
            },
        );
        draw(&mut search_app, 40, 12);
        search_app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "NEEDLE".chars() {
            search_app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        search_app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        search_app.key(KeyEvent::new(KeyCode::Char('W'), KeyModifiers::NONE));
        let wrapped_match = draw(&mut search_app, 40, 12);
        assert!(
            wrapped_match.contains("NEEDLE"),
            "match clipped after toggling wrap on:\n{wrapped_match}"
        );

        // Paging and wheeling upward across non-content file boundaries with scrolloff > 0 reaches scroll 0.
        let mut multi = String::from(
            "diff --git a/one.rs b/one.rs\n--- a/one.rs\n+++ b/one.rs\n@@ -1,15 +1,15 @@\n",
        );
        for i in 1..=14 {
            multi.push_str(&format!(" one_{i:02}\n"));
        }
        multi.push_str("+one_last\n\\ No newline at end of file\n");
        multi.push_str(
            "diff --git a/two.rs b/two.rs\n--- a/two.rs\n+++ b/two.rs\n@@ -1,15 +1,15 @@\n",
        );
        for i in 1..=15 {
            multi.push_str(&format!(" two_{i:02}\n"));
        }
        let mut boundary_app = App::new(
            loaded(&multi),
            Options {
                layout: Layout::Inline,
                wrap: true,
                scrolloff: 2,
                ..Options::default()
            },
        );
        draw(&mut boundary_app, 40, 10); // body height = 8, pinned header leaves room = 7
        boundary_app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
        for _ in 0..20 {
            boundary_app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
            draw(&mut boundary_app, 40, 10);
        }
        assert_eq!(boundary_app.scroll, 0);

        // Directional wheel snapping over non-content rows restores the configured scrolloff margin.
        let mut snap_patch = String::from(
            "diff --git a/one.rs b/one.rs\n--- a/one.rs\n+++ b/one.rs\n@@ -1,3 +1,3 @@\n one_01\n one_02\n+one_03\n\\ No newline at end of file\n",
        );
        snap_patch.push_str(
            "diff --git a/two.rs b/two.rs\n--- a/two.rs\n+++ b/two.rs\n@@ -1,10 +1,10 @@\n",
        );
        for i in 1..=10 {
            snap_patch.push_str(&format!(" two_{i:02}\n"));
        }
        let mut snap_app = App::new(
            loaded(&snap_patch),
            Options {
                layout: Layout::Inline,
                wrap: true,
                scrolloff: 2,
                ..Options::default()
            },
        );
        draw(&mut snap_app, 40, 10); // body height = 8, pinned header leaves room = 7
        snap_app.mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(snap_app.cursor, 8);
        assert_eq!(snap_app.scroll, 4);
        draw(&mut snap_app, 40, 10);
        assert_eq!(snap_app.scroll, 4);

        // Clicking a partly visible wrapped line in PatchView keeps the viewport in place.
        let mut pv = PatchView::new(crate::config::DiffConfig {
            wrap: true,
            scrolloff: 2,
            ..Default::default()
        });
        pv.show(Diff::parse(patch), Path::new("."), false);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        let area = Rect::new(0, 0, 40, 10);
        terminal.draw(|f| pv.draw(f, area)).unwrap();
        pv.0.scroll_vertical(true, first + 2);
        terminal.draw(|f| pv.draw(f, area)).unwrap();
        let before_click = pv.0.scroll;
        pv.click(1);
        terminal.draw(|f| pv.draw(f, area)).unwrap();
        assert_eq!(pv.0.cursor, wrapped_line);
        assert_eq!(pv.0.scroll, before_click);
    }
}
