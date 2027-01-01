//! The reader: pages on screen, keys, mouse selection, highlights and figures.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::Engine;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate, WindowSize};
use dither_ratatui::dither_core::Field;
use image::{DynamicImage, GenericImageView, RgbaImage};
use ratatui::Frame;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::{Image, Resize};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::agent::{self, Agent, AgentFailed};
use crate::aloud::{self, Backend, Cut, Narrator, Said, Spot, Status};
use crate::art;
use crate::article;
use crate::config::KeysConfig;
use crate::doc::{Doc, ImageRef, WATCH_TICK, Watch};
use crate::docindex::{HeadingSlugs, Target};
use crate::docs::{self, Guide, Jump};
use crate::edge;
use crate::find::Query;
use crate::follow::{self, Follow};
use crate::highlight::{self, Highlight};
use crate::hue::Hue;
use crate::kitty::{self, Kitty};
use crate::look::Look;
use crate::mono::{self, Rgb};
use crate::news::News;
use crate::outline::{self, Ask, OpenOutline, OutlineAction, OutlineForm, Pinned};
use crate::picture;
use crate::progress::{Bookmark, ImageMode, Progress, Scroll};
use crate::readerkeys::{BookmarksAction, InkAction, ReaderAction};
use crate::readertext::{self, Paint};
use crate::remote::{self, Command};
use crate::render::{self, DIM, Laid};
use crate::stroke::{self, Cells, Corner, FRAME_PAD, Point, Stroke, Trace};
use crate::textbox::TextBox;
use crate::translate;
use crate::usage;
use crate::windowtitle::window_title;

#[path = "../../../src/terminalquery.rs"]
mod terminalquery;
pub(crate) use terminalquery::{query_color_scheme, query_terminal};

const SPEECH_SENTENCE_REWIND: usize = 76;
/// Windows at least this big show one page per screen; smaller ones scroll.
const PAGED_MIN_WIDTH: u16 = 100;
/// Columns `<` and `>` take from or add to the reading column.
const WIDTH_STEP: u16 = 8;
const IMAGE_KEY_STEP: i32 = 4;
/// The narrowest column `<` goes to.
const MIN_WIDTH: u16 = 20;
const OUTLINE_COLUMNS: u16 = 32;
const OUTLINE_MIN_SCREEN: u16 = OUTLINE_COLUMNS + MIN_WIDTH + 4;

/// How wide the reading column is asked to be, before the screen limits it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadingWidth {
    Columns(u16),
    /// As wide as the screen allows.
    Fit,
}

impl ReadingWidth {
    /// The column width this asks for on a screen with `room` columns to spare.
    fn within(self, room: u16) -> u16 {
        match self {
            ReadingWidth::Columns(columns) => columns.min(room),
            ReadingWidth::Fit => room,
        }
        .max(1)
    }
}
const PAGED_MIN_HEIGHT: u16 = 24;
/// The footer line with a blank row above and below it.
const FOOTER_ROWS: u16 = 3;
/// Rows one turn of the mouse wheel scrolls.
const WHEEL_STEP: isize = 3;
/// Ink for painted images when the terminal doesn't report its text color.
pub(crate) const FALLBACK_INK: Rgb = [220, 220, 220];
/// Paper under diagrams when the terminal doesn't report its background.
pub(crate) const FALLBACK_PAPER: Rgb = [30, 30, 30];
/// Laid-out pages kept on each side of the one being read.
const KEPT_PAGES: usize = 4;
/// How much of a page's first line names its bookmark.
const BOOKMARK_LABEL_CHARS: usize = 48;
/// How much text to look for when an edited page is reopened from history.
const HISTORY_ANCHOR_CHARS: usize = 48;
/// How long a search reads pages before the screen is drawn and keys are read again.
const SEARCH_SLICE: Duration = Duration::from_millis(30);
/// How often the word read aloud is checked: fast enough that the mark
/// keeps up with the voice at 4×.
const NARRATION_TICK: Duration = Duration::from_millis(15);

/// Ink is drawn over figures.
const INK_LAYER: i32 = 1;
/// How close, in cells, the eraser has to pass to a stroke to take it.
const ERASER_REACH: f32 = 0.7;
/// How close, in cells, a click has to be to a stroke to pick it up.
const PICK_REACH: f32 = 1.0;
/// A picked stroke's frame is drawn over all ink.
const FRAME_LAYER: i32 = 2;
/// How much `+` grows a picked stroke, and `-` shrinks it.
const GROW: f32 = 1.15;

const SELECTION: Color = Color::Indexed(8);
// Dark ink on the light marker colors reads the same on light and dark themes.
const MARK_INK: Color = Color::Rgb(20, 20, 20);
/// Search matches in light orange, the one the reader is on in a deeper orange.
const FOUND: Color = Color::Rgb(255, 196, 140);
const FOUND_HERE: Color = Color::Rgb(255, 128, 48);

/// `Paged` shows one source page per screen; `Scroll` stacks every page in
/// one column with the page number between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Paged,
    Scroll,
}

struct PageLayout {
    laid: Rc<Laid>,
    text: translate::PageText,
    source_images: Option<HashSet<String>>,
    matches: Option<(Query, PageMatches)>,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct BlockId {
    origin: translate::Origin,
    offset: usize,
}

impl BlockId {
    fn source(self) -> usize {
        match self.origin {
            translate::Origin::Source(byte) => byte,
            translate::Origin::Translation { source, .. } => source,
        }
    }
}

struct TextAnchor {
    id: BlockId,
    text: Vec<char>,
    within: usize,
    old_offset: usize,
    old_len: usize,
}

impl TextAnchor {
    fn resolve(&self, page: &PageLayout) -> usize {
        let (mut paired, mut root) = (None, None);
        for (id, start, text) in page.text_blocks() {
            if id == self.id && self.text == text {
                return start + self.within.min(text.len());
            }
            if id.source() == self.id.source() {
                root.get_or_insert(start);
                if id.offset == self.id.offset {
                    paired.get_or_insert(start);
                }
            }
        }
        paired
            .or(root)
            .unwrap_or(self.old_offset * page.laid.text.len() / self.old_len)
    }
}

struct Place {
    blocks: Vec<(BlockId, Vec<char>, isize)>,
    offset: usize,
    rows: usize,
}

impl PageLayout {
    fn text_blocks(&self) -> impl Iterator<Item = (BlockId, usize, &[char])> {
        let mut start = 0;
        let (mut previous, mut ordinal) = (None, 0);
        self.laid
            .text
            .split(|c| *c == '\n')
            .filter_map(move |text| {
                let offset = start;
                start += text.len() + 1;
                let roots = &self.laid.markdown_blocks;
                let root = roots.partition_point(|&(first, _)| first <= offset);
                let &(first, byte) = roots.get(root.checked_sub(1)?)?;
                if text.is_empty() {
                    return None;
                }
                if previous == Some(first) {
                    ordinal += 1;
                } else {
                    (previous, ordinal) = (Some(first), 0);
                }
                let id = BlockId {
                    origin: self.text.origin(byte),
                    offset: ordinal,
                };
                Some((id, offset, text))
            })
    }

    fn anchor(&self, offset: usize) -> Option<TextAnchor> {
        let (id, start, text) = self
            .text_blocks()
            .take_while(|&(_, start, _)| start <= offset)
            .last()?;
        Some(TextAnchor {
            id,
            text: text.to_vec(),
            within: offset - start,
            old_offset: offset,
            old_len: self.laid.text.len(),
        })
    }

    /// Rows containing text ranges, indexed once for the blocks on this page.
    fn blocks(&self) -> impl Iterator<Item = (BlockId, &[char], usize)> {
        let mut segments: Vec<_> = self
            .laid
            .rows
            .iter()
            .enumerate()
            .flat_map(|(row, line)| {
                line.segs.iter().filter_map(move |seg| {
                    seg.offset
                        .map(|offset| (offset + seg.text.chars().count(), row))
                })
            })
            .collect();
        segments.sort_unstable();
        self.text_blocks().filter_map(move |(id, offset, text)| {
            let &(_, row) = segments.get(segments.partition_point(|&(end, _)| end <= offset))?;
            Some((id, text, row))
        })
    }
}

impl Place {
    fn offset_in(&self, page: &PageLayout, prefix: usize) -> usize {
        let blocks: Vec<_> = page.blocks().collect();
        let by_id: HashMap<_, _> = blocks
            .iter()
            .map(|&(id, text, row)| (id, (text, row)))
            .collect();
        for (id, text, screen) in &self.blocks {
            if let Some(&(found, row)) = by_id.get(id)
                && found == text
            {
                return ((row + prefix) as isize - screen).max(0) as usize;
            }
        }
        let (mut by_source, mut by_root) = (HashMap::new(), HashMap::new());
        for &(id, _, row) in &blocks {
            by_source.entry((id.source(), id.offset)).or_insert(row);
            by_root.entry(id.source()).or_insert(row);
        }
        for (id, _, screen) in &self.blocks {
            if let Some(&row) = by_source.get(&(id.source(), id.offset)) {
                return ((row + prefix) as isize - screen).max(0) as usize;
            }
        }
        for (id, _, screen) in &self.blocks {
            if let Some(&row) = by_root.get(&id.source()) {
                return ((row + prefix) as isize - screen).max(0) as usize;
            }
        }
        // If the structure changed, use text that occurs exactly once.
        let mut unique = HashMap::new();
        for (_, text, row) in blocks {
            unique
                .entry(text)
                .and_modify(|match_| *match_ = None)
                .or_insert(Some(row));
        }
        for (_, text, screen) in &self.blocks {
            if let Some(&Some(row)) = unique.get(text.as_slice()) {
                return ((row + prefix) as isize - screen).max(0) as usize;
            }
        }
        self.offset * page.laid.rows.len() / self.rows
    }
}

/// A place in a document, with a text anchor in case the page changes or reflows.
#[derive(Debug, PartialEq)]
pub(crate) struct Viewport {
    page: usize,
    offset: usize,
    anchor: Option<HistoryAnchor>,
    width: u16,
    mode: Mode,
    look: Option<crate::doc::Look>,
    font: Option<(String, (u16, u16))>,
    image: Option<ImageViewport>,
}

#[derive(Debug, PartialEq)]
struct ImageViewport {
    zoom: i32,
    terminal_zoom: f64,
    pan: i32,
    position: Option<PicturePosition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PicturePosition {
    offset: usize,
    top: usize,
    rows: u16,
}

/// A picture uploaded to kitty, and the width in pixels it was drawn at.
struct Canvas {
    href: String,
    mode: ImageMode,
    width: u32,
    image: kitty::Image,
    size: (u32, u32),
}

#[derive(Clone, Default)]
struct FrameOutput(Rc<RefCell<Vec<u8>>>);

impl Write for FrameOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl FrameOutput {
    fn present(&self, mut out: impl Write) -> io::Result<()> {
        let mut bytes = self.0.borrow_mut();
        crossterm::queue!(out, BeginSynchronizedUpdate)?;
        let drawn = out.write_all(&bytes);
        let ended = execute!(out, EndSynchronizedUpdate);
        bytes.clear();
        drawn.and(ended)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct HistoryAnchor {
    offset: usize,
    excerpt: Vec<char>,
    page_hash: u64,
}

#[derive(Debug, PartialEq)]
struct ReadingLocation {
    path: PathBuf,
    viewport: Viewport,
}

/// Places reached through reader navigation in the current open session.
#[derive(Debug, Default)]
pub(crate) struct ReaderHistory {
    back: VecDeque<ReadingLocation>,
    forward: VecDeque<ReadingLocation>,
    docs_back: VecDeque<(url::Url, Viewport)>,
    docs_forward: VecDeque<(url::Url, Viewport)>,
}

impl ReaderHistory {
    const LIMIT: usize = 100;

    fn push<T: PartialEq>(stack: &mut VecDeque<T>, location: T) {
        if stack.back() == Some(&location) {
            return;
        }
        if stack.len() == Self::LIMIT {
            stack.pop_front();
        }
        stack.push_back(location);
    }
}

/// What floats over the text: nothing, the key list, the go-to-page box,
/// the find box with what's typed so far, the question for an agent, or the
/// bookmark list with the one picked.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Dialog {
    None,
    Help,
    /// How to highlight, pick colors and draw.
    Guide,
    Goto {
        digits: String,
        page_count: usize,
    },
    Find {
        typed: TextBox,
    },
    Topics {
        typed: TextBox,
        selected: usize,
        submitted: bool,
    },
    /// A question about `passage`, the selection copied when the box opened.
    Ask {
        typed: TextBox,
        passage: String,
        context: String,
    },
    Bookmarks {
        selected: usize,
    },
    /// The voices to read aloud with, filtered by what's typed.
    /// `selected` is the row moved to; until then, the voice reading now.
    Voices {
        typed: TextBox,
        selected: Option<usize>,
    },
    /// The tree stays in `outline`; this only holds the keys.
    Outline,
}

/// Which way to move through pages or history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Forward,
    Backward,
}

struct PendingDocs {
    fetched: mpsc::Receiver<Result<docs::Fetched, docs::DocsFailed>>,
    direction: Option<Direction>,
}

impl Direction {
    /// The page looked at `step` pages on from `from`, wrapping round the end.
    fn page(self, from: usize, step: usize, pages: usize) -> usize {
        match self {
            Direction::Forward => (from + step) % pages,
            Direction::Backward => (from + pages - step % pages) % pages,
        }
    }
}

/// Where the query was found: characters `start..end` of a page's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Match {
    page: usize,
    start: usize,
    end: usize,
}

/// How far a search has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seek {
    /// Reading pages for the next match. Matches on `from`'s page count from
    /// its offset on (or, going back, before it); `step` pages have been read.
    /// The search wraps round, ending on the part of `from`'s page it skipped.
    Seeking {
        direction: Direction,
        from: TextPos,
        step: usize,
    },
    Found(Match),
    Missing,
}

struct Search {
    query: Query,
    seek: Seek,
}

type PageMatches = Rc<Vec<(usize, usize)>>;

/// Finds visible text and reports matches in the original page offsets.
fn page_matches(query: &Query, laid: &Laid) -> Vec<(usize, usize)> {
    if laid.hidden_link_urls.is_empty() {
        return query.matches(&laid.text);
    }

    let mut text = Vec::with_capacity(laid.text.len());
    let mut start = 0;
    for hidden in &laid.hidden_link_urls {
        text.extend_from_slice(&laid.text[start..hidden.start]);
        start = hidden.end;
    }
    text.extend_from_slice(&laid.text[start..]);
    let mut found = query.matches(&text);
    let mut hidden = laid.hidden_link_urls.iter().peekable();
    let mut skipped = 0;
    let mut original = |offset| {
        while let Some(range) = hidden.next_if(|r| r.start <= offset + skipped) {
            skipped += range.len();
        }
        offset + skipped
    };
    for (start, end) in &mut found {
        *start = original(*start);
        *end = original(*end - 1) + 1;
    }
    found
}

/// A place in a page's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TextPos {
    page: usize,
    offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Selection {
    anchor: TextPos,
    head: TextPos,
}

impl Selection {
    fn range(self) -> (TextPos, TextPos) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

/// What dragging the mouse does: select text, draw, rub strokes out, or
/// pick a stroke up to move and resize it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Select,
    Pen,
    Eraser,
    Move,
}

/// A stroke, and the serial its drawn images are kept under.
#[derive(Debug, Clone, PartialEq)]
struct Inked {
    serial: u64,
    stroke: Stroke,
}

/// What the mouse button held down is doing.
#[derive(Debug, Clone, PartialEq)]
enum Drag {
    Idle,
    Selecting,
    FollowingFigure(render::Link),
    Panning {
        x: u16,
        y: u16,
    },
    Inking(Inked),
    /// `erased` once a stroke has gone, so letting go saves.
    Erasing {
        erased: bool,
    },
    /// Carrying the picked stroke: `from` is the cell the mouse took hold
    /// at, `original` the stroke as it was then.
    Moving {
        from: (u16, u16),
        original: Stroke,
    },
    /// Stretching the picked stroke by one corner of its frame.
    Resizing {
        corner: Corner,
        original: Stroke,
    },
}

/// A stroke's image as drawn: which stroke, how far it had got, the cells
/// of it on screen, measured from its anchor, and whether it's the stroke
/// or the frame round it when picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct InkKey {
    serial: u64,
    points: usize,
    clip: Cells,
    frame: bool,
}

enum Remote {
    Loading,
    Ready(Rc<RgbaImage>),
    Failed,
}

/// A figure slice ready to draw.
enum Drawn {
    Kitty(kitty::Image),
    Protocol(Protocol),
}

/// A figure drawn for one image mode and one visible slice of its rows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProtocolKey {
    href: String,
    mode: ImageMode,
    cols: u16,
    from: u16,
    to: u16,
    left: u16,
    visible_cols: u16,
}

#[derive(Clone, Copy)]
struct PendingAnchor {
    page: usize,
    offset: usize,
    target: AnchorTarget,
}

#[derive(Clone, Copy)]
enum AnchorTarget {
    Text { offset: usize, screen_row: usize },
    Figure { index: usize, row: usize },
}

impl AnchorTarget {
    fn text(offset: usize) -> Self {
        Self::Text {
            offset,
            screen_row: 0,
        }
    }
}

/// What is marked on a row besides its own styling: the selection, the
/// search's matches on its page, and the match the reader is on.
#[derive(Clone, Copy)]
struct Marks<'a> {
    selection: Option<(TextPos, TextPos)>,
    found: &'a [(usize, usize)],
    here: Option<Match>,
    /// The word being read aloud.
    said: Option<Said>,
}

impl Marks<'_> {
    fn style(
        self,
        mut style: Style,
        highlights: &[Highlight],
        page: usize,
        source: Option<std::ops::Range<usize>>,
    ) -> Style {
        let Some(source) = source else { return style };
        let overlaps = |start, end| source.start < end && start < source.end;
        if let Some(h) = highlights
            .iter()
            .find(|h| h.page == page && overlaps(h.start, h.end))
        {
            style = style.bg(h.hue.marker()).fg(MARK_INK);
        }
        let i = self.found.partition_point(|&(_, end)| end <= source.start);
        if self
            .found
            .get(i)
            .is_some_and(|&(start, _)| start < source.end)
        {
            let here = self
                .here
                .is_some_and(|m| m.page == page && overlaps(m.start, m.end));
            style = style.bg(if here { FOUND_HERE } else { FOUND }).fg(MARK_INK);
        }
        if self
            .said
            .is_some_and(|s| s.page == page && overlaps(s.start, s.end))
        {
            style = style
                .fg(Color::Reset)
                .bg(Color::Reset)
                .add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        let first = TextPos {
            page,
            offset: source.start,
        };
        let last = TextPos {
            page,
            offset: source.end,
        };
        if self
            .selection
            .is_some_and(|(start, end)| start < last && first < end)
        {
            style = style.bg(SELECTION).fg(Color::Reset);
        }
        style
    }
}

/// What a row on screen shows.
#[derive(Debug, Clone, Copy)]
struct ScreenRow {
    page: usize,
    row: usize,
}

/// Hears the full set of highlights after each change.
pub type HighlightsListener = Box<dyn FnMut(&[Highlight])>;

/// Opens a web link outside leaf.
type UrlOpener = Box<dyn Fn(&str) -> io::Result<()>>;
pub type BookmarksListener = Box<dyn FnMut(&[Bookmark])>;
pub type StrokesListener = Box<dyn FnMut(&[Stroke])>;

pub struct ViewerOptions {
    pub max_text_width: u16,
    /// Tallest an inline figure or equation gets, in rows.
    pub max_image_rows: u16,
    pub colorful_markdown: bool,
    pub hide_link_urls: bool,
    /// The engine from `[translate]`, if configured.
    pub translate: Option<translate::Engine>,
    /// The keys the reader answers to, as `[keys.reader]` sets them.
    pub keys: KeysConfig,
    /// The outline sidebar's width when it first opens, as `[outline] width` sets it.
    pub outline_width: u16,
    /// For paged documents, where reading resumes (1-based).
    pub start_page: Option<usize>,
    pub image_mode: ImageMode,
    pub highlights: Vec<Highlight>,
    pub(crate) on_first_draw: Option<Box<dyn FnOnce() -> io::Result<()>>>,
    /// Hears each page the reader settles on (1-based).
    pub on_page: Box<dyn FnMut(Progress)>,
    /// For documents without pages, where reading resumes: a place in the page text.
    pub start_anchor: Option<usize>,
    pub(crate) start_heading: Option<String>,
    /// A session history position takes precedence over saved reading progress.
    pub(crate) start_viewport: Option<Viewport>,
    pub(crate) start_notice: Option<String>,
    /// Hears the place in a document without pages as each percent goes by, and on quitting.
    pub on_scroll: Box<dyn FnMut(Scroll)>,
    pub on_image_mode: Box<dyn FnMut(ImageMode)>,
    /// Hears every highlight there is, each time one is added or cleared.
    pub on_highlights: HighlightsListener,
    /// Marked pages or text positions, in document order.
    pub bookmarks: Vec<Bookmark>,
    /// Hears every bookmark there is, each time one is added or removed.
    pub on_bookmarks: BookmarksListener,
    /// Ink drawn on the document, oldest first.
    pub strokes: Vec<Stroke>,
    /// Hears every stroke there is, each time one is drawn or erased.
    pub on_strokes: StrokesListener,
    /// The voice that reads aloud, by its service name.
    pub voice: String,
    /// How fast it reads, 1.0 being normal.
    pub speed: f32,
    pub on_voice: Box<dyn FnMut(&str)>,
    pub on_speed: Box<dyn FnMut(f32)>,
    /// Whether the note that the translate command may send text out was shown before.
    pub translate_noted: bool,
    pub on_translate_noted: Box<dyn FnMut()>,
    /// Where speech comes from and goes.
    pub speech: Backend,
    /// Path or URL this document was opened from, when leaf knows it.
    pub source: Option<String>,
    pub docs: Option<Guide>,
    /// Original filesystem path, which may differ from the progress key.
    pub picture_path: Option<PathBuf>,
    pub watch: Option<Watch>,
}

impl Default for ViewerOptions {
    fn default() -> Self {
        ViewerOptions {
            max_text_width: crate::config::DEFAULT_MAX_WIDTH,
            max_image_rows: crate::config::DEFAULT_MAX_IMAGE_ROWS,
            colorful_markdown: false,
            hide_link_urls: false,
            translate: None,
            keys: KeysConfig::default(),
            outline_width: outline::SIDEBAR_COLUMNS,
            start_page: None,
            image_mode: ImageMode::Color,
            highlights: Vec::new(),
            on_first_draw: None,
            on_page: Box::new(|_| {}),
            start_anchor: None,
            start_heading: None,
            start_viewport: None,
            start_notice: None,
            on_scroll: Box::new(|_| {}),
            on_image_mode: Box::new(|_| {}),
            on_highlights: Box::new(|_| {}),
            bookmarks: Vec::new(),
            on_bookmarks: Box::new(|_| {}),
            strokes: Vec::new(),
            on_strokes: Box::new(|_| {}),
            voice: edge::DEFAULT_VOICE.to_owned(),
            speed: 1.0,
            on_voice: Box::new(|_| {}),
            on_speed: Box::new(|_| {}),
            translate_noted: false,
            on_translate_noted: Box::new(|| {}),
            speech: Backend::Edge,
            source: None,
            docs: None,
            picture_path: None,
            watch: None,
        }
    }
}

pub struct App {
    doc: Doc,
    options: ViewerOptions,
    link_urls: render::LinkUrls,
    picker: Picker,
    reader_font: Option<String>,
    font_notice: Option<String>,
    font_cell: (u16, u16),
    font_images: HashMap<(u64, u16, u16), (Vec<Paint>, kitty::Image)>,
    /// Column width pages are laid out at.
    width: u16,
    /// Starts at the configured width; `<`, `>` and `=` change it.
    reading_width: ReadingWidth,
    /// Columns the last frame left for the reading column; unbounded before it.
    room: u16,
    /// How wide the outline's sidebar is asked to be; `<` and `>` change it for the session.
    outline_columns: u16,
    /// The columns the last frame gave the sidebar, 0 when it isn't shown.
    beside: u16,
    /// The terminal's width, from the last frame or a resize since; unbounded before either.
    screen_width: u16,
    /// Set by a resize: the next frame clears the screen and draws every cell.
    repaint: bool,
    laid: HashMap<usize, PageLayout>,
    mode: Mode,
    /// The page being read: in paged mode the one shown, when scrolling the one at the top.
    current: usize,
    /// Rows of the current page scrolled past.
    offset: usize,
    /// Rows the text area shows.
    view_height: u16,
    /// Picture and original page zoom, in steps relative to the default size.
    image_zoom: i32,
    terminal_zoom: f64,
    image_window: Option<WindowSize>,
    picture_position: Option<PicturePosition>,
    /// Horizontal pan in cells relative to the center of a wide image.
    image_pan: i32,
    image_mode: ImageMode,
    /// How an office document is shown (`o` switches); `None` for other documents.
    shown_as: Option<crate::doc::Look>,
    /// Original, translated or both (`w` goes round).
    translation: translate::Mode,
    translator: Option<translate::Translator>,
    translation_notice: Option<String>,
    translation_notice_drawn: bool,
    translation_status: Option<String>,
    pending_narration: Option<(Spot, TextAnchor)>,
    ink: Option<Rgb>,
    paper: Option<Rgb>,
    /// The theme and the UI setting, followed while the document is open.
    look: Look,
    /// This version's notes, up once after an update until OK.
    news: Option<News>,
    /// Time spent reading, for the home screen's heat map.
    clock: usage::Clock,
    highlights: Vec<Highlight>,
    /// The color new highlights and ink come in.
    hue: Hue,
    /// A word in the footer about the last key, gone at the next one.
    notice: Option<String>,
    agents_enabled: bool,
    /// Where a question about a selection is sent. Tests stand in for the
    /// agent pane; otherwise leaf finds one in this Rex session.
    ask: Option<Box<dyn FnMut(&str) -> Result<Agent, AgentFailed>>>,
    /// Opens a web link from the page. Tests stand in for the browser.
    open_url: UrlOpener,
    /// A command from Rex's command palette, being typed in after F12.
    rex_command: Option<String>,
    bookmarks: Vec<Bookmark>,
    outline: Option<OpenOutline>,
    selection: Option<Selection>,
    tool: Tool,
    drag: Drag,
    strokes: Vec<Inked>,
    /// The serial the next stroke gets.
    next_serial: u64,
    /// Strokes' images the terminal holds, for the parts of them on screen.
    ink_drawn: HashMap<InkKey, kitty::Image>,
    /// The serial of the stroke picked up with the move tool.
    picked: Option<u64>,
    dialog: Dialog,
    remote: HashMap<String, Remote>,
    fetched_tx: mpsc::Sender<(String, Option<RgbaImage>)>,
    fetched_rx: mpsc::Receiver<(String, Option<RgbaImage>)>,
    /// Figures' pixels while on screen; `None` for one that can't be decoded, so it isn't tried again each draw.
    pixels: HashMap<(String, ImageMode), Option<Rc<RgbaImage>>>,
    protocols: HashMap<ProtocolKey, Drawn>,
    /// Set when kitty images are placed directly instead of through ratatui-image.
    kitty: Option<Kitty>,
    /// The kitty images the last draw wants on screen.
    placements: Vec<(kitty::Image, Rect)>,
    /// A standalone picture held by the terminal, which zoom and pan crop.
    canvas: Option<Canvas>,
    /// The text column on screen, and what each of its rows shows, as last drawn.
    column: Rect,
    screen: Vec<Option<ScreenRow>>,
    reported: Option<Progress>,
    /// A source offset survives reflow; a wrapped row number does not.
    anchor: Option<PendingAnchor>,
    reported_scroll: Option<Scroll>,
    copy: Option<String>,
    copy_context: Option<String>,
    search: Option<Search>,
    pending_docs: Option<PendingDocs>,
    narrator: Narrator,
    /// Whether the screen keeps the word being read aloud in view. Scrolling
    /// away lets it go; it picks up again once the word is back on screen.
    follow: bool,
    watch: Option<Watch>,
    /// For a picture file with others beside it: its place among them and how many there are.
    folder: Option<(usize, usize)>,
    /// A request to open another document, once the reader has closed.
    go: Option<Go>,
    quit: bool,
}

/// The row picked in the voice list: the one moved to, or else the voice
/// reading now when nothing's typed, or the best match when something is.
fn picked_voice(
    ranked: &[&edge::Voice],
    current: &str,
    typed: &str,
    selected: Option<usize>,
) -> usize {
    selected
        .unwrap_or_else(|| match typed {
            "" => ranked.iter().position(|v| v.name == current).unwrap_or(0),
            _ => 0,
        })
        .min(ranked.len().saturating_sub(1))
}

fn char_width(c: char) -> u16 {
    c.width().unwrap_or(0) as u16
}

/// Where the ink's corner goes when a frame's `corner` handle is dragged to
/// `p`: the frame stands off the ink, so the handle sits that far outside it.
fn handle_to_ink(corner: Corner, p: Point) -> Point {
    let (sx, sy) = match corner {
        Corner::TopLeft => (1.0, 1.0),
        Corner::TopRight => (-1.0, 1.0),
        Corner::BottomRight => (-1.0, -1.0),
        Corner::BottomLeft => (1.0, -1.0),
    };
    Point {
        x: p.x + sx * FRAME_PAD.x,
        y: p.y + sy * FRAME_PAD.y,
    }
}

impl App {
    pub fn new(doc: Doc, mut options: ViewerOptions, picker: Picker) -> Self {
        let current = match (doc.page_count, options.start_page) {
            (Some(count), Some(start)) => start.clamp(1, count.max(1)) - 1,
            _ => 0,
        };
        let (doc_paged, options_anchor) = (doc.page_count.is_some(), options.start_anchor);
        let (fetched_tx, fetched_rx) = mpsc::channel();
        let kitty = (picker.protocol_type() == ProtocolType::Kitty && !picker.tmux_detected())
            .then(Kitty::default);
        let strokes: Vec<Inked> = options
            .strokes
            .iter()
            .zip(0..)
            .map(|(stroke, serial)| Inked {
                serial,
                stroke: stroke.clone(),
            })
            .collect();
        let watch = options.watch.take();
        let notice = options.start_notice.take();
        if let Some(look) = options
            .start_viewport
            .as_ref()
            .and_then(|viewport| viewport.look)
        {
            doc.source.set_look(look);
        }
        let folder = Self::folder_place(&doc, options.picture_path.as_deref());
        let narrator = Narrator::new(
            options.voice.clone(),
            options.speed,
            std::mem::replace(&mut options.speech, Backend::Edge),
        );
        let font = picker.font_size();
        let mut look = Look::detect();
        look.watch_reader_font();
        let saved_font = look.reader_font().map(str::to_owned);
        let mut app = App {
            narrator,
            follow: true,
            next_serial: strokes.len() as u64,
            strokes,
            tool: Tool::Select,
            drag: Drag::Idle,
            picked: None,
            ink_drawn: HashMap::new(),
            image_mode: options.image_mode,
            shown_as: doc.source.look(),
            translation: translate::Mode::Original,
            translator: options.translate.clone().map(translate::Translator::new),
            translation_notice: None,
            translation_notice_drawn: false,
            translation_status: None,
            pending_narration: None,
            highlights: options.highlights.clone(),
            hue: Hue::default(),
            notice,
            agents_enabled: crate::Feature::Agents.enabled(),
            ask: None,
            open_url: Box::new(crate::prmedia::open),
            rex_command: None,
            bookmarks: options.bookmarks.clone(),
            outline: None,
            reading_width: ReadingWidth::Columns(options.max_text_width),
            image_zoom: 0,
            terminal_zoom: 1.0,
            image_window: None,
            picture_position: None,
            image_pan: 0,
            room: u16::MAX,
            screen_width: u16::MAX,
            repaint: false,
            outline_columns: options.outline_width,
            beside: 0,
            doc,
            link_urls: if options.docs.is_some() {
                render::LinkUrls::LabelsOnly
            } else if options.hide_link_urls {
                render::LinkUrls::Hide
            } else {
                render::LinkUrls::Show
            },
            options,
            picker,
            reader_font: None,
            font_notice: None,
            font_cell: readertext::raster_cell((font.width, font.height)),
            font_images: HashMap::new(),
            width: 0,
            laid: HashMap::new(),
            mode: Mode::Scroll,
            current,
            offset: 0,
            view_height: 1,
            ink: None,
            paper: None,
            news: News::unseen(look.store().as_deref()),
            clock: usage::Clock::recording(look.store()),
            look,
            selection: None,
            dialog: Dialog::None,
            remote: HashMap::new(),
            fetched_tx,
            fetched_rx,
            pixels: HashMap::new(),
            protocols: HashMap::new(),
            kitty,
            placements: Vec::new(),
            canvas: None,
            column: Rect::default(),
            screen: Vec::new(),
            reported: None,
            anchor: if doc_paged {
                None
            } else {
                options_anchor.map(|text| PendingAnchor {
                    page: 0,
                    offset: 0,
                    target: AnchorTarget::text(text),
                })
            },
            reported_scroll: None,
            copy: None,
            copy_context: None,
            search: None,
            pending_docs: None,
            watch,
            folder,
            go: None,
            quit: false,
        };
        app.set_reader_font(saved_font);
        app
    }

    fn sync_reader_font(&mut self, previous: Option<&str>, previous_rev: u64) {
        if self.look.reader_font() != previous
            || (self.look.reader_font_rev() != previous_rev
                && self.reader_font.as_deref() != self.look.reader_font())
        {
            self.set_reader_font(self.look.reader_font().map(str::to_owned));
        }
    }

    fn set_reader_font(&mut self, requested: Option<String>) {
        self.font_notice = None;
        let family = requested.filter(|family| {
            if self.kitty.is_none() {
                self.font_notice =
                    Some("reader fonts need Kitty graphics here · using terminal font".into());
                return false;
            }
            if !crate::readerfont::available(family) {
                self.font_notice = Some(format!("{family} is missing · using terminal font"));
                return false;
            }
            true
        });
        if self.reader_font != family {
            self.reflow_reader_font();
            self.reader_font = family;
        }
    }

    fn reflow_reader_font(&mut self) {
        if self.width > 0
            && self.anchor.is_none()
            && let Some(text) = self.first_anchor()
        {
            self.anchor = Some(PendingAnchor {
                page: self.current,
                offset: self.offset,
                target: AnchorTarget::text(text),
            });
        }
        self.laid.clear();
    }

    /// Where a picture file sits among the pictures in its folder, if it has company.
    fn folder_place(doc: &Doc, source: Option<&Path>) -> Option<(usize, usize)> {
        let path = source?;
        if doc.page_count.is_some() || !picture::is_picture(path) || !path.is_file() {
            return None;
        }
        let all = picture::in_folder(path);
        let here = all.iter().position(|p| p == path)?;
        (all.len() > 1).then_some((here + 1, all.len()))
    }

    /// Turns a page forward or back. On a picture file it moves to the next or
    /// previous picture in the folder instead: the reader closes and `main`
    /// opens that one, so each picture keeps its own place, ink and bookmarks.
    fn turn(&mut self, forward: bool) {
        if self.folder.is_some() {
            let step = if forward { 1 } else { -1 };
            if let Some(path) = self.options.picture_path.clone() {
                self.go = Some(Go::Neighbour { path, step });
                self.quit = true;
            }
        } else if forward {
            self.go_to_page(self.current + 1, false);
        } else {
            self.go_to_page(self.current.saturating_sub(1), false);
        }
    }

    /// Reads the watched file again once a change to it has settled.
    fn reload(&mut self) -> bool {
        if self.selection.is_some() || self.overlaying() || !matches!(self.drag, Drag::Idle) {
            return false;
        }
        let Some(watch) = &mut self.watch else {
            return false;
        };
        if self.doc.source.stale() {
            watch.invalidate();
        }
        let Some(doc) = watch.document() else {
            return false;
        };
        if self.narrator.active() {
            self.narrator.stop();
            self.notice = Some("the file changed, so reading aloud stopped".into());
        }
        self.hold_anchor();
        if let Some(translator) = &self.translator {
            translator.cancel();
        }
        // Figure indices belong to the old document. Keep the current row instead.
        if self
            .anchor
            .is_some_and(|anchor| matches!(anchor.target, AnchorTarget::Figure { .. }))
        {
            self.anchor = None;
        }
        self.doc = doc;
        if let Some(look) = self.shown_as {
            self.doc.source.set_look(look);
        }
        self.current = self.current.min(self.last());
        self.laid.clear();
        self.retain_protocols(|_| false);
        if let (Some(canvas), Some(kitty)) = (self.canvas.take(), self.kitty.as_mut()) {
            kitty.free(canvas.image);
        }
        self.pixels.clear();
        self.selection = None;
        let last = self.last();
        if let Some(Search {
            seek: Seek::Seeking { from, step, .. },
            ..
        }) = &mut self.search
        {
            from.page = from.page.min(last);
            *step = 0;
        } else {
            self.search = None;
        }
        true
    }

    fn pages(&self) -> usize {
        self.doc.pages()
    }

    fn last(&self) -> usize {
        self.pages().saturating_sub(1)
    }

    fn image_size(&self, href: &str, cell: (u16, u16)) -> Option<render::ImageSize> {
        match Doc::image_ref(href) {
            ImageRef::Embedded(id) => {
                let pixels = self.doc.source.image_size(id)?;
                let mut size = render::ImageSize {
                    pixels,
                    kind: if self.doc.source.is_page(id) {
                        render::ImageKind::Page
                    } else {
                        render::ImageKind::Figure
                    },
                };
                let base = if self.doc.source.is_picture() {
                    // Leave the reader's top padding and the row after the picture.
                    let rows = self.view_height.saturating_sub(2).max(1);
                    let fit = f64::from(rows) * f64::from(cell.1.max(1)) * f64::from(pixels.0)
                        / (f64::from(cell.0.max(1)) * f64::from(pixels.1.max(1)));
                    Some((fit.floor() as u16).clamp(1, self.width.max(1)))
                } else if size.kind == render::ImageKind::Page
                    && (self.image_zoom != 0 || self.terminal_zoom != 1.0)
                {
                    // The original page's default width is measured in the cells
                    // from before the terminal changed font size.
                    let room = (f64::from(self.room) * self.terminal_zoom).round() as u16;
                    let width = self.reading_width.within(room);
                    Some(render::image_cells(width, size, cell, u16::MAX).0)
                } else {
                    None
                };
                if let Some(base) = base {
                    let mut factor =
                        1.25_f64.powf(f64::from(self.image_zoom) / f64::from(IMAGE_KEY_STEP));
                    if self.doc.source.is_picture() {
                        factor *= self.terminal_zoom;
                    }
                    size.kind = render::ImageKind::Zoomed(
                        ((f64::from(base) * factor).round() as u16).max(1),
                    );
                }
                Some(size)
            }
            ImageRef::Remote(url) => match self.remote.get(url) {
                Some(Remote::Ready(image)) => Some(image.dimensions().into()),
                _ => None,
            },
        }
    }

    fn markdown_colors(&self) -> render::MarkdownColors {
        let colors = self.look.colors();
        if self.options.colorful_markdown {
            render::MarkdownColors::colorful(colors)
        } else {
            render::MarkdownColors::uniform(colors)
        }
    }

    fn laid(&mut self, page: usize) -> Rc<Laid> {
        if let Some(layout) = self.laid.get(&page) {
            return layout.laid.clone();
        }
        let source = self.doc.source.page(page);
        let text = match &self.translator {
            Some(translator) => translator.display(self.translation, page, source.clone()),
            None => translate::PageText::source(source.clone()),
        };
        let source_images =
            (!Rc::ptr_eq(&source, &text.markdown)).then(|| render::image_destinations(&source));
        let layout = self.layout_page(text, source_images);
        let laid = layout.laid.clone();
        self.laid.insert(page, layout);
        laid
    }

    fn original_layout(&self, page: usize) -> PageLayout {
        self.layout_page(
            translate::PageText::source(self.doc.source.page(page)),
            None,
        )
    }

    fn layout_page(
        &self,
        text: translate::PageText,
        source_images: Option<HashSet<String>>,
    ) -> PageLayout {
        let family = if self.image_controls() {
            None
        } else {
            self.reader_font.as_deref()
        };
        let cell = if family.is_some() {
            self.font_cell
        } else {
            self.image_cell()
        };
        let sizes = |href: &str| {
            if matches!(Doc::image_ref(href), ImageRef::Remote(_))
                && source_images
                    .as_ref()
                    .is_some_and(|images| !images.contains(href))
            {
                Some(render::ImageSize::from((8, 8)))
            } else {
                self.image_size(href, cell)
            }
        };
        let laid = Rc::new(render::layout_reader(
            &text.markdown,
            self.width,
            cell,
            &sizes,
            self.markdown_colors(),
            self.link_urls,
            family,
            self.options.max_image_rows,
        ));
        PageLayout {
            laid,
            text,
            source_images,
            matches: None,
        }
    }

    /// Rows above a page's text: top padding, or the page number between pages when scrolling.
    fn prefix(&self, page: usize) -> usize {
        if self.mode == Mode::Scroll && page > 0 && self.doc.page_count.is_some() {
            3
        } else {
            1
        }
    }

    fn height(&mut self, page: usize) -> usize {
        let laid = self.laid(page);
        // A page with nothing on it says so.
        self.prefix(page) + laid.rows.len().max(if self.blank(page) { 3 } else { 0 })
    }

    fn blank(&mut self, page: usize) -> bool {
        self.laid(page);
        self.laid[&page].text.markdown.is_empty()
    }

    fn view(&self) -> usize {
        self.view_height as usize
    }

    /// Furthest the current page scrolls in paged mode.
    fn max_offset(&mut self) -> usize {
        let height = self.height(self.current);
        height.saturating_sub(self.view())
    }

    /// Rows from the top of the screen to the end of the document, counting up to a screen's worth.
    fn rows_to_end(&mut self) -> usize {
        let mut rows = self.height(self.current).saturating_sub(self.offset);
        let mut page = self.current + 1;
        while rows <= self.view() && page < self.pages() {
            rows += self.height(page);
            page += 1;
        }
        rows
    }

    fn at_bottom(&mut self) -> bool {
        match self.mode {
            Mode::Paged => self.offset >= self.max_offset(),
            Mode::Scroll => self.rows_to_end() <= self.view(),
        }
    }

    /// Scrolls by `delta` rows; paged mode stays on its page.
    fn scroll_by(&mut self, delta: isize) {
        self.anchor = None;
        match self.mode {
            Mode::Paged => {
                let max = self.max_offset();
                self.offset = self.offset.saturating_add_signed(delta).min(max);
            }
            Mode::Scroll => {
                if delta >= 0 {
                    self.offset += delta as usize;
                    while self.current < self.last() && self.offset >= self.height(self.current) {
                        self.offset -= self.height(self.current);
                        self.current += 1;
                    }
                    self.clamp_end();
                } else {
                    let mut up = delta.unsigned_abs();
                    while up > self.offset && self.current > 0 {
                        up -= self.offset;
                        self.current -= 1;
                        self.offset = self.height(self.current);
                    }
                    self.offset = self.offset.saturating_sub(up);
                }
            }
        }
    }

    /// When scrolling, the end of the document stops at the bottom of the screen.
    fn clamp_end(&mut self) {
        let rows = self.rows_to_end();
        if rows < self.view() && (self.current > 0 || self.offset > 0) {
            let back = (self.view() - rows) as isize;
            self.scroll_by(-back);
        }
    }

    fn go_to_page(&mut self, page: usize, bottom: bool) {
        self.anchor = None;
        self.current = page.min(self.last());
        self.offset = 0;
        if bottom {
            self.offset = match self.mode {
                Mode::Paged => self.max_offset(),
                Mode::Scroll => self.height(self.current).saturating_sub(self.view()),
            };
        }
        if self.mode == Mode::Scroll {
            self.clamp_end();
        }
    }

    /// The page the reader is on: at the very end, the last page, even if it starts below the top.
    fn reading(&mut self) -> usize {
        if self.mode == Mode::Scroll && self.at_bottom() {
            self.last()
        } else {
            self.current
        }
    }

    fn footer(&mut self) -> String {
        let mut footer = self.searched();
        let keys = &self.options.keys;
        let escape = keys.reader.first(ReaderAction::Escape);
        match self.tool {
            Tool::Select => {}
            Tool::Pen => {
                footer = format!(
                    "{footer} · pen {} · {} eraser · {escape} stop",
                    self.hue.name(),
                    keys.reader.first(ReaderAction::Eraser)
                )
            }
            Tool::Eraser => {
                footer = format!(
                    "{footer} · eraser · {} pen · {escape} stop",
                    keys.reader.first(ReaderAction::Pen)
                )
            }
            Tool::Move if self.picked.is_some() => {
                footer = format!(
                    "{footer} · drag or arrows move · corners or {} resize · {} delete · {escape} done",
                    keys.ink.pair(InkAction::Grow, InkAction::Shrink),
                    keys.ink.first(InkAction::Delete)
                )
            }
            Tool::Move => footer = format!("{footer} · move: click ink to pick it · {escape} stop"),
        }
        let mark = match self.narrator.status() {
            Status::Idle => None,
            Status::Loading => Some("…"),
            Status::Speaking => Some("▶"),
            Status::Paused => Some("❚❚"),
        };
        if let Some(mark) = mark {
            footer = format!(
                "{footer} · {mark} {} {}",
                self.narrator.voice_label(),
                aloud::speed_label(self.narrator.speed())
            );
        }
        let hidden = self.no_ink().is_some() && {
            let pages: HashSet<usize> = self.screen.iter().flatten().map(|s| s.page).collect();
            self.strokes.iter().any(|i| pages.contains(&i.stroke.page))
        };
        if self.image_controls() && self.picked.is_none() {
            let zoom = keys
                .reader
                .pair(ReaderAction::ZoomIn, ReaderAction::ZoomOut);
            let reset = keys.reader.first(ReaderAction::ZoomReset);
            footer = format!("{footer} · {zoom} zoom · {reset} reset");
        }
        if let Some(look) = self.shown_as {
            let images = match self.image_mode {
                ImageMode::Color => "i paint",
                ImageMode::Mono => "i real colors",
            };
            footer = match look {
                crate::doc::Look::Original => {
                    format!("{footer} · {images} · o terminal font")
                }
                crate::doc::Look::Terminal => format!("{footer} · o original look"),
            };
        }
        let mode = match self.translation {
            translate::Mode::Original => None,
            translate::Mode::Translated => Some(("translated", "both")),
            translate::Mode::Both => Some(("both languages", "original")),
        };
        if let Some((mode, next)) = mode {
            footer = format!("{footer} · {mode}");
            let key = keys.reader.first(ReaderAction::Translate);
            if !key.is_empty() {
                footer = format!("{footer} · {key} {next}");
            }
        }
        if let Some(status) = &self.translation_status {
            footer = format!("{status} · {footer}");
        }
        if self.pending_docs.is_some() {
            return format!("Opening documentation… · {escape} cancel");
        }
        if let Some(guide) = &self.options.docs
            && self.notice.is_none()
            && self.search.is_none()
            && self.tool == Tool::Select
        {
            let host = guide.url.host_str().unwrap_or_default();
            footer = format!("{footer} · {host}");
            for (action, label) in [
                (ReaderAction::FindDocs, "topics"),
                (ReaderAction::Ask, "ask"),
            ] {
                if action == ReaderAction::Ask && !self.agents_enabled {
                    continue;
                }
                let key = keys.reader.first(action);
                if !key.is_empty() {
                    footer.push_str(&format!(" · {key} {label}"));
                }
            }
        }
        if let Some(notice) = &self.notice {
            format!("{footer} · {notice}")
        } else {
            if let Some(notice) = &self.font_notice {
                footer = format!("{footer} · {notice}");
            }
            if hidden {
                footer = format!("{footer} · drawings here need Kitty graphics to show");
            }
            footer
        }
    }

    /// The place, and how the search is going.
    fn searched(&mut self) -> String {
        let place = self.place();
        let Some(search) = &self.search else {
            return place;
        };
        let query = search.query.typed();
        match search.seek {
            Seek::Seeking { .. } if self.doc.source.stale() => {
                format!("file changed · waiting to search \"{query}\"")
            }
            Seek::Seeking {
                direction,
                from,
                step,
            } => {
                let page =
                    direction.page(from.page, step.min(self.pages()), self.pages().max(1)) + 1;
                format!("searching \"{query}\" · page {page} / {}", self.pages())
            }
            Seek::Found(_) => format!("{place} · \"{query}\" n/N"),
            Seek::Missing => format!("{place} · \"{query}\" not found"),
        }
    }

    /// Where the reader is: the page and how far through, or how far down a page-less document.
    fn place(&mut self) -> String {
        match self.doc.page_count {
            None => {
                let marked = if !self.bookmarks.is_empty()
                    && self
                        .bookmark_position()
                        .is_some_and(|at| self.bookmarked(at))
                {
                    " · bookmarked"
                } else {
                    ""
                };
                let percent = self.scrolled();
                match self.folder {
                    Some((here, all)) => format!("{here} / {all} · {percent}%{marked}"),
                    None => format!("{percent}%{marked}"),
                }
            }
            Some(count) => {
                let reading = self.reading();
                let progress = Progress::of(reading + 1, count);
                let marked = if self.bookmarked(reading) {
                    " · bookmarked"
                } else {
                    ""
                };
                format!(
                    "{} / {} · {}%{marked}",
                    progress.page, progress.page_count, progress.percent
                )
            }
        }
    }

    /// How far down a page-less document the screen is.
    fn scrolled(&mut self) -> usize {
        let max = self.height(0).saturating_sub(self.view());
        (self.offset * 100).checked_div(max).unwrap_or(100)
    }

    fn first_anchor(&mut self) -> Option<usize> {
        let laid = self.laid(self.current);
        let top = self.offset.saturating_sub(self.prefix(self.current));
        Self::first_text_anchor(&laid, top).map(|(_, offset)| offset)
    }

    fn first_text_anchor(laid: &Laid, top: usize) -> Option<(usize, usize)> {
        laid.rows
            .iter()
            .enumerate()
            .skip(top)
            .find_map(|(row, line)| {
                line.segs
                    .iter()
                    .find_map(|seg| seg.offset)
                    .map(|offset| (row, offset))
            })
    }

    fn top_anchor(&mut self) -> usize {
        self.first_anchor()
            .unwrap_or_else(|| self.laid(self.current).text.len())
    }

    /// Current viewport measured in the source layout for persisted locations.
    fn source_viewport(&mut self) -> (Rc<Laid>, usize) {
        if self.translation == translate::Mode::Original {
            return (self.laid(self.current), self.offset);
        }
        let source = self.original_layout(self.current);
        let offset = self.note_place().map_or(0, |place| {
            place.offset_in(&source, self.prefix(self.current))
        });
        (source.laid, offset)
    }

    fn reading_location(&mut self) -> Option<ReadingLocation> {
        let path = std::path::absolute(self.options.picture_path.as_deref()?).ok()?;
        Some(ReadingLocation {
            path,
            viewport: self.viewport(),
        })
    }

    fn viewport(&mut self) -> Viewport {
        let (laid, offset) = self.source_viewport();
        let top = offset.saturating_sub(self.prefix(self.current));
        let anchor = Self::first_text_anchor(&laid, top).map(|(_, offset)| {
            let end = (offset + HISTORY_ANCHOR_CHARS).min(laid.text.len());
            HistoryAnchor {
                offset,
                excerpt: laid.text[offset..end].to_vec(),
                page_hash: self.current_page_hash(),
            }
        });
        Viewport {
            page: self.current,
            offset,
            anchor,
            width: self.width,
            mode: self.mode,
            look: self.shown_as,
            font: self
                .reader_font
                .clone()
                .map(|family| (family, self.font_cell)),
            image: self.image_controls().then(|| ImageViewport {
                zoom: self.image_zoom,
                terminal_zoom: self.terminal_zoom,
                pan: self.image_pan,
                position: self.picture_position(),
            }),
        }
    }

    fn current_page_hash(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        if let Some(page) = self.laid.get(&self.current)
            && page.source_images.is_none()
        {
            page.text.markdown.hash(&mut hasher);
        } else {
            self.doc.source.page(self.current).hash(&mut hasher);
        }
        hasher.finish()
    }

    fn restore_viewport(&mut self, viewport: Viewport) {
        self.current = viewport.page.min(self.last());
        self.offset = viewport.offset;
        if self.current != viewport.page {
            return;
        }
        if let Some(image) = viewport.image
            && self.image_controls()
        {
            self.image_zoom = image.zoom;
            self.terminal_zoom = image.terminal_zoom;
            self.image_pan = image.pan;
            self.laid.clear();
            if let Some(position) = image.position {
                self.restore_picture_position(position);
            }
        }
        let Some(anchor) = viewport.anchor else {
            return;
        };
        if anchor.page_hash != self.current_page_hash() {
            let laid = self.laid(self.current);
            let offset = laid
                .text
                .windows(anchor.excerpt.len())
                .enumerate()
                .filter(|(_, text)| *text == anchor.excerpt)
                .map(|(offset, _)| offset)
                .min_by_key(|offset| offset.abs_diff(anchor.offset));
            if let Some(offset) = offset {
                self.scroll_to_anchor(offset);
                return;
            }
        }
        let same_font = match (&self.reader_font, &viewport.font) {
            (None, None) => true,
            (Some(family), Some((old, cell))) => family == old && self.font_cell == *cell,
            _ => false,
        };
        if self.width != viewport.width || self.mode != viewport.mode || !same_font {
            self.scroll_to_anchor(anchor.offset);
        }
    }

    fn scroll_to_anchor(&mut self, anchor: usize) {
        let laid = self.laid(self.current);
        let holds = |seg: &render::Seg| {
            seg.offset
                .is_some_and(|o| o + seg.text.chars().count() > anchor)
        };
        let row = laid
            .rows
            .iter()
            .position(|row| row.segs.iter().any(holds))
            .unwrap_or(laid.rows.len());
        let prefix = self.prefix(self.current);
        self.offset = row
            + if row == 0 {
                self.offset.min(prefix)
            } else {
                prefix
            };
    }

    fn hold_anchor(&mut self) {
        if !self.doc.source.is_picture()
            && (self.mode == Mode::Scroll || self.reader_font.is_some())
            && self.width > 0
            && self.anchor.is_none()
        {
            self.anchor = Some(PendingAnchor {
                page: self.current,
                offset: self.offset,
                target: AnchorTarget::text(self.top_anchor()),
            });
        }
    }

    /// Cell-size changes reflow figures even on paged documents. Figure rows
    /// have no text offsets, so use the figure's order on the page.
    fn hold_image_anchor(&mut self) {
        if self.anchor.is_some() || self.doc.source.is_picture() {
            return;
        }
        let Some(layout) = self.laid.get(&self.current) else {
            return;
        };
        let Some(top) = self.offset.checked_sub(self.prefix(self.current)) else {
            return;
        };
        let laid = &layout.laid;
        let target = laid
            .figures
            .iter()
            .enumerate()
            .find_map(|(index, figure)| {
                let row = top.checked_sub(figure.top)?;
                (row < usize::from(figure.rows)).then_some(AnchorTarget::Figure { index, row })
            })
            .or_else(|| {
                Self::first_text_anchor(laid, top).map(|(row, offset)| AnchorTarget::Text {
                    offset,
                    screen_row: row - top,
                })
            });
        self.anchor = target.map(|target| PendingAnchor {
            page: self.current,
            offset: self.offset,
            target,
        });
    }

    fn restore_anchor(&mut self, target: AnchorTarget) {
        match target {
            AnchorTarget::Text { offset, screen_row } => {
                self.scroll_to_anchor(offset);
                self.offset = self.offset.saturating_sub(screen_row);
            }
            AnchorTarget::Figure { index, row } => {
                if let Some(figure) = self.laid(self.current).figures.get(index) {
                    let row = row.min(usize::from(figure.rows).saturating_sub(1));
                    self.offset = self.prefix(self.current) + figure.top + row;
                }
            }
        }
    }

    /// Reports the place in a page-less document when its percent changes, or
    /// on `settling` (quitting) whenever it moved at all.
    fn report_scroll(&mut self, settling: bool) {
        // The place is saved as an offset into the document's own text, which a translation isn't.
        if self.translation != translate::Mode::Original {
            return;
        }
        let scroll = Scroll {
            anchor: self.top_anchor(),
            percent: self.scrolled(),
        };
        let due = match self.reported_scroll {
            None => true,
            Some(last) => last.percent != scroll.percent || (settling && last != scroll),
        };
        if due {
            self.reported_scroll = Some(scroll);
            (self.options.on_scroll)(scroll);
        }
    }

    fn report_page(&mut self) {
        if self.translation != translate::Mode::Original {
            return;
        }
        let Some(count) = self.doc.page_count else {
            return self.report_scroll(false);
        };
        let progress = Progress::of(self.reading() + 1, count);
        if self.reported != Some(progress) {
            self.reported = Some(progress);
            (self.options.on_page)(progress);
        }
    }

    /// Lets go of laid-out pages and pixels far from the reader.
    fn prune(&mut self) {
        let (from, to) = (
            self.current.saturating_sub(KEPT_PAGES),
            self.current + KEPT_PAGES,
        );
        self.laid.retain(|page, _| (from..=to).contains(page));
    }

    fn receive_images(&mut self) -> bool {
        let mut arrived = false;
        while let Ok((url, image)) = self.fetched_rx.try_recv() {
            self.remote.insert(
                url,
                image.map_or(Remote::Failed, |i| Remote::Ready(Rc::new(i))),
            );
            arrived = true;
        }
        arrived
    }

    /// The highlights to paint: none while a translation is shown.
    fn shown_highlights(&self) -> &[Highlight] {
        match self.translation {
            translate::Mode::Original => &self.highlights,
            _ => &[],
        }
    }

    fn loading(&self) -> bool {
        self.remote.values().any(|r| matches!(r, Remote::Loading))
            || self.translator.as_ref().is_some_and(|t| t.busy())
            || self.pending_docs.is_some()
            || self.options.docs.as_ref().is_some_and(Guide::loading)
    }

    /// Images and translations can arrive on the same tick. Capture the
    /// viewport from the cached layout before invalidating it for either.
    fn receive_layout_updates(&mut self) -> bool {
        let images = self.receive_images();
        let mut pages = self
            .translator
            .as_ref()
            .map_or_else(HashSet::new, |t| t.receive());
        if self.translation == translate::Mode::Original {
            pages.clear();
        }
        if !images && pages.is_empty() {
            return false;
        }
        self.refresh_translation_layout(&pages, images);
        true
    }

    fn refresh_translation_layout(&mut self, pages: &HashSet<usize>, images: bool) {
        if self
            .narrator
            .has_pending_passage(|page| pages.contains(&page))
        {
            self.narrator.reset_position();
            self.pending_narration = None;
            self.notice = Some("the translation changed, so reading aloud stopped".into());
        }
        let found = self
            .found_here()
            .filter(|found| pages.contains(&found.page));
        let match_anchor = found.and_then(|found| self.laid.get(&found.page)?.anchor(found.start));
        let translated_here = pages.contains(&self.current);
        let place = if translated_here {
            self.note_place()
        } else {
            if images {
                self.hold_anchor();
            }
            None
        };
        self.laid.retain(|page, _| !images && !pages.contains(page));
        if !pages.is_empty() {
            self.retain_protocols(|_| false);
        }
        // An open Ask already owns its exact selection and context.
        if self.selection.is_some_and(|selection| {
            let (start, end) = selection.range();
            pages
                .iter()
                .any(|page| (start.page..=end.page).contains(page))
        }) {
            self.selection = None;
            self.drag = Drag::Idle;
        }
        if self
            .anchor
            .is_some_and(|anchor| pages.contains(&anchor.page))
        {
            self.anchor = None;
        }
        if let Some(place) = place {
            self.restore_place(place);
        }
        if let Some(found) = found
            && let Some(mut search) = self.search.take()
        {
            let matches = self.matches_for(found.page, &search.query);
            let near = match_anchor.map_or(found.start, |anchor| {
                anchor.resolve(&self.laid[&found.page])
            });
            search.seek = matches
                .iter()
                .copied()
                .min_by_key(|&(start, _)| start.abs_diff(near))
                .map_or(Seek::Missing, |(start, end)| {
                    Seek::Found(Match {
                        page: found.page,
                        start,
                        end,
                    })
                });
            self.search = Some(search);
        } else {
            self.restart_changed_search(pages);
        }
    }

    fn restart_changed_search(&mut self, pages: &HashSet<usize>) {
        if pages.is_empty() {
            return;
        }
        let Some(seek) = self.search.as_ref().map(|search| search.seek) else {
            return;
        };
        let (direction, mut from) = match seek {
            Seek::Seeking {
                direction, from, ..
            } => (direction, from),
            _ => return,
        };
        if pages.contains(&from.page) {
            from.offset = if from.page == self.current {
                self.first_anchor().unwrap_or(0)
            } else if direction == Direction::Backward {
                self.laid(from.page).text.len()
            } else {
                0
            };
        }
        if let Some(search) = &mut self.search {
            search.seek = Seek::Seeking {
                direction,
                from,
                step: 0,
            };
        }
    }

    fn ink(&mut self) -> Rgb {
        *self
            .ink
            .get_or_insert_with(|| query_color(10).unwrap_or(FALLBACK_INK))
    }

    fn paper(&mut self) -> Rgb {
        *self
            .paper
            .get_or_insert_with(|| query_color(11).unwrap_or(FALLBACK_PAPER))
    }

    /// The pixels of a figure in the current image mode, decoding or fetching as needed.
    fn figure_pixels(&mut self, href: &str, cols: u16) -> Option<Rc<RgbaImage>> {
        let key = (href.to_owned(), self.image_mode);
        if let Some(pixels) = self.pixels.get(&key) {
            return pixels.clone();
        }
        self.render_figure(href, u32::from(cols) * u32::from(self.image_cell().0))
    }

    /// A figure's pixels drawn `width` pixels wide, replacing any it had.
    fn render_figure(&mut self, href: &str, width: u32) -> Option<Rc<RgbaImage>> {
        let key = (href.to_owned(), self.image_mode);
        let original = match Doc::image_ref(href) {
            // The source draws this image in the terminal colors.
            ImageRef::Embedded(id) if self.doc.source.is_themed_image(id) => {
                let (ink, paper) = (self.ink(), self.paper());
                let pixels = self.doc.source.draw(id, width, ink, paper).map(Rc::new);
                self.pixels.insert(key, pixels.clone());
                return pixels;
            }
            ImageRef::Embedded(id) => match self.doc.source.decode(id, width) {
                Some(image) => Rc::new(image),
                None => {
                    self.pixels.insert(key, None);
                    return None;
                }
            },
            ImageRef::Remote(url) => match self.remote.get(url) {
                Some(Remote::Ready(image)) => image.clone(),
                Some(_) => return None,
                None => {
                    self.remote.insert(url.to_owned(), Remote::Loading);
                    let (tx, url) = (self.fetched_tx.clone(), url.to_owned());
                    std::thread::spawn(move || {
                        let image = article::fetch_image(&url);
                        let _ = tx.send((url, image));
                    });
                    return None;
                }
            },
        };
        let pixels = match self.image_mode {
            ImageMode::Color => original,
            ImageMode::Mono => {
                let ink = self.ink();
                Rc::new(mono::paint(&original, ink))
            }
        };
        self.pixels.insert(key, Some(pixels.clone()));
        Some(pixels)
    }

    // -----------------------------------------------------------------------
    // Drawing.

    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        self.screen_width = area.width;
        if self.form() == Some(OutlineForm::Sidebar) && area.width < OUTLINE_MIN_SCREEN {
            self.outline = None;
        }
        let beside = match self.form() {
            Some(OutlineForm::Sidebar) => {
                outline::sidebar(self.outline_columns, area.width, MIN_WIDTH + 4)
            }
            _ => 0,
        };
        self.beside = beside;
        let text = Rect {
            x: area.x + beside,
            width: area.width - beside,
            ..area
        };
        self.room = text.width.saturating_sub(4);
        let width = if self.doc.source.is_picture() {
            self.room.max(1)
        } else {
            self.reading_width.within(self.room)
        };
        let view_height = area.height.saturating_sub(FOOTER_ROWS).max(1);
        let mode = if self.doc.page_count.is_some()
            && text.width >= PAGED_MIN_WIDTH
            && text.height >= PAGED_MIN_HEIGHT
        {
            Mode::Paged
        } else {
            Mode::Scroll
        };
        if let Some(pending) = self.anchor
            && (pending.page != self.current || pending.offset != self.offset)
        {
            self.anchor = None;
        }
        if width != self.width
            || mode != self.mode
            || (self.doc.source.is_picture() && view_height != self.view_height)
        {
            self.hold_anchor();
            self.hold_picture_position();
            // Paged and scrolled count rows differently, so a switch, such as the sidebar
            // opening, keeps the text read at the top rather than the page's start.
            if mode != self.mode && self.width > 0 && self.anchor.is_none() {
                self.anchor = Some(PendingAnchor {
                    page: self.current,
                    offset: self.offset,
                    target: AnchorTarget::text(self.top_anchor()),
                });
            }
            self.width = width;
            self.laid.clear();
            self.retain_protocols(|_| false);
            self.pixels.clear();
            if mode != self.mode {
                self.mode = mode;
                self.offset = 0;
            }
        }
        self.view_height = view_height;
        let anchor = self.anchor.take().map(|pending| pending.target);
        let picture = self
            .picture_position
            .take()
            .filter(|p| p.offset == self.offset);
        let jump = self
            .options
            .docs
            .as_mut()
            .and_then(|guide| guide.jump.take());
        if let Some(viewport) = self.options.start_viewport.take() {
            self.restore_viewport(viewport);
        } else if let Some(jump) = jump {
            self.jump_to_topic(jump);
        } else if let Some(position) = picture {
            self.restore_picture_position(position);
        } else if let Some(anchor) = anchor {
            self.restore_anchor(anchor);
        }
        // Keep the restored position if the local heading is missing.
        if let Some(tag) = self.options.start_heading.take() {
            self.jump_to_topic(Jump::Heading(tag));
        }
        self.offset = match self.mode {
            Mode::Paged => self.offset.min(self.max_offset()),
            Mode::Scroll => self.offset.min(self.height(self.current).saturating_sub(1)),
        };
        if self.mode == Mode::Scroll {
            self.clamp_end();
        }
        self.prune();
        self.column = Rect {
            x: text.x + (text.width - width) / 2,
            y: area.y,
            width,
            height: self.view_height,
        };

        let screen = self.visible_rows();
        self.screen = screen;
        self.request_visible_translations();
        // The text also moves without a key: by a reload, or a followed link.
        self.sync_outline();
        let ink = self.look.ink();
        if let Some(ink) = ink {
            art::curtains(f.buffer_mut(), text, self.column, ink);
        }

        self.placements.clear();
        let selection = self.selection.map(Selection::range);
        let screen = self.screen.clone();
        let found = self.matches_on(&screen);
        for (y, slot) in screen.iter().enumerate() {
            let Some(ScreenRow { page, row }) = *slot else {
                continue;
            };
            let marks = Marks {
                selection,
                found: found.get(&page).map_or(&[], |hits| hits.as_slice()),
                here: self.found_here(),
                said: self.narrator.said(),
            };
            self.draw_row(f, page, row, self.column.y + y as u16, marks);
        }
        self.draw_figures(f, &screen);
        self.draw_strokes(text);
        if beside > 0 {
            self.draw_outline_side(f, Rect::new(area.x, area.y, beside, self.view_height));
        }

        // The footer sits on a bar that dissolves up into the page.
        if let (true, Some(ink)) = (area.height >= FOOTER_ROWS, ink) {
            let bar = Rect {
                y: area.bottom() - 2,
                height: 2,
                ..area
            };
            art::surface(f.buffer_mut(), bar, ink);
            let edge = Rect {
                y: bar.y - 1,
                height: 1,
                ..area
            };
            art::dissolve(f.buffer_mut(), edge, ink, art::Bar::Below);
        }
        let footer = self.footer();
        let footer_area = Rect {
            x: area.x,
            y: area.y + area.height.saturating_sub(2),
            width: area.width,
            height: 1.min(area.height),
        };
        f.render_widget(
            Paragraph::new(footer)
                .style(Style::default().fg(DIM))
                .alignment(Alignment::Center),
            footer_area,
        );

        let panel = match self.dialog.clone() {
            Dialog::None => None,
            Dialog::Help => Some(self.draw_help(f, area)),
            Dialog::Guide => Some(self.draw_guide(f, area)),
            Dialog::Goto { digits, page_count } => {
                Some(self.draw_goto(f, area, &digits, page_count))
            }
            Dialog::Find { typed } => Some(self.draw_find(f, area, &typed)),
            Dialog::Topics {
                typed, selected, ..
            } => self.draw_topics(f, area, &typed, selected),
            Dialog::Ask { typed, passage, .. } => Some(self.draw_ask(f, area, &typed, &passage)),
            Dialog::Bookmarks { selected } => Some(self.draw_bookmarks(f, area, selected)),
            Dialog::Voices { typed, selected } => Some(self.draw_voices(f, area, &typed, selected)),
            Dialog::Outline => self.draw_outline_window(f, area),
        };
        let news = self.news.as_mut().map(|news| news.draw(f, ink));
        // Kitty images sit above the text, so any under a panel would hide it.
        let mut cuts = Vec::new();
        if let Some(panel) = panel {
            if let Some(ink) = ink {
                art::shadow(f.buffer_mut(), panel, ink);
            }
            cuts.push(panel);
        }
        if let Some(news) = news {
            cuts.push(news);
        }
        if !cuts.is_empty() {
            self.placements
                .retain(|(_, rect)| !cuts.iter().any(|cut| rect.intersects(*cut)));
        }
        self.translation_notice_drawn = false;
        if let Some(destination) = &self.translation_notice
            && panel.is_none()
            && news.is_none()
            && area.height >= FOOTER_ROWS
        {
            let area = Rect {
                height: FOOTER_ROWS,
                y: area.bottom().saturating_sub(FOOTER_ROWS),
                ..footer_area
            };
            self.translation_notice_drawn = destination.width() <= usize::from(area.width)
                && "Send text to".width() <= usize::from(area.width);
            let notice = if self.translation_notice_drawn {
                let key = self.options.keys.reader.first(ReaderAction::Translate);
                let hint = if key.is_empty() {
                    String::new()
                } else {
                    format!("Press {key} again to translate")
                };
                format!("Send text to\n{destination}\n{hint}")
            } else {
                "Widen the terminal to show the translation destination".into()
            };
            f.render_widget(ratatui::widgets::Clear, area);
            f.render_widget(
                Paragraph::new(notice)
                    .style(Style::default().fg(DIM))
                    .alignment(Alignment::Center)
                    .wrap(ratatui::widgets::Wrap { trim: false }),
                area,
            );
        }
        self.draw_font_rows(&screen, selection, &found, &cuts);
        if let Some(kitty) = &mut self.kitty {
            let used: HashSet<_> = self.placements.iter().map(|(image, _)| image.id).collect();
            self.font_images.retain(|_, (_, image)| {
                let keep = used.contains(&image.id);
                if !keep {
                    kitty.free(*image);
                }
                keep
            });
        }
    }

    fn matches_for(&mut self, page: usize, query: &Query) -> PageMatches {
        if let Some((previous, found)) = self.laid.get(&page).and_then(|p| p.matches.as_ref())
            && previous == query
        {
            return found.clone();
        }
        let laid = self.laid(page);
        let found = Rc::new(page_matches(query, &laid));
        if let Some(layout) = self.laid.get_mut(&page) {
            layout.matches = Some((query.clone(), found.clone()));
        }
        found
    }

    /// Every match of the search on the pages on screen.
    fn matches_on(&mut self, screen: &[Option<ScreenRow>]) -> HashMap<usize, PageMatches> {
        let Some(query) = self.search.as_ref().map(|s| s.query.clone()) else {
            return HashMap::new();
        };
        let mut found = HashMap::new();
        for page in screen.iter().flatten().map(|s| s.page) {
            found
                .entry(page)
                .or_insert_with(|| self.matches_for(page, &query));
        }
        found
    }

    fn found_here(&self) -> Option<Match> {
        match self.search.as_ref()?.seek {
            Seek::Found(here) => Some(here),
            _ => None,
        }
    }

    fn draw_row(&mut self, f: &mut Frame, page: usize, row: usize, y: u16, marks: Marks) {
        let prefix = self.prefix(page);
        let column = self.column;
        let buf = f.buffer_mut();
        if row < prefix {
            if prefix == 3 && row == 1 {
                let label = format!("·  {}  ·", page + 1);
                let label_width = label.chars().count() as u16;
                let x = column.x + column.width.saturating_sub(label_width) / 2;
                buf.set_string(x, y, label, Style::default().fg(DIM));
                let row = Rect {
                    y,
                    height: 1,
                    ..column
                };
                if let Some(ink) = self.tints() {
                    art::rule(buf, row, label_width, ink);
                }
            }
            return;
        }
        let laid = self.laid(page);
        if laid.rows.is_empty() && self.blank(page) {
            if row == prefix + 1 {
                let label = "blank page";
                buf.set_string(
                    column.x + (column.width.saturating_sub(10)) / 2,
                    y,
                    label,
                    Style::default().fg(DIM),
                );
            }
            return;
        }
        let Some(line) = laid.rows.get(row - prefix) else {
            return;
        };
        let font_line = laid.font_rows.get(&(row - prefix));
        let drawn = font_line.is_some() && self.kitty.is_some();
        let buf = f.buffer_mut();
        let highlights = self.shown_highlights();
        let right = column.right().min(buf.area.right());
        for seg in &line.segs {
            if drawn
                && font_line
                    .is_some_and(|line| f32::from(seg.x) * f32::from(self.font_cell.0) >= line.left)
            {
                continue;
            }
            let mut marks = marks;
            if let Some(offset) = seg.offset
                && !marks.found.is_empty()
            {
                let first = marks.found.partition_point(|&(_, end)| end <= offset);
                let found = &marks.found[first..];
                let limit = offset + seg.text.len();
                marks.found = &found[..found.partition_point(|&(start, _)| start < limit)];
            }
            let marked = marks.selection.is_some()
                || !marks.found.is_empty()
                || marks.said.is_some()
                || !highlights.is_empty();
            let mut x = column.x + seg.x;
            for (i, c) in seg.text.chars().enumerate() {
                if x >= right {
                    break;
                }
                let style = if marked {
                    marks.style(
                        seg.style,
                        highlights,
                        page,
                        seg.offset.map(|o| o + i..o + i + 1),
                    )
                } else {
                    seg.style
                };
                if matches!(c, ' '..='~') {
                    buf[(x, y)].set_char(c).set_style(style);
                    x += 1;
                } else {
                    buf.set_string(x, y, c.encode_utf8(&mut [0; 4]), style);
                    x += char_width(c);
                }
            }
        }
    }

    fn draw_font_rows(
        &mut self,
        screen: &[Option<ScreenRow>],
        selection: Option<(TextPos, TextPos)>,
        found: &HashMap<usize, PageMatches>,
        cuts: &[Rect],
    ) {
        if self.kitty.is_none() || self.column.width == 0 {
            return;
        }
        let here = self.found_here();
        let said = self.narrator.said();
        for (row_y, slot) in screen.iter().enumerate() {
            let Some(ScreenRow { page, row }) = *slot else {
                continue;
            };
            let prefix = self.prefix(page);
            if row < prefix {
                continue;
            }
            let laid = self.laid(page);
            let Some(line) = laid.font_rows.get(&(row - prefix)) else {
                continue;
            };
            if line.clusters.is_empty() {
                continue;
            }
            let y = self.column.y + row_y as u16;
            let visible = row_spans(self.column.x..self.column.right(), y, cuts);
            if visible.is_empty() {
                continue;
            }
            let marks = Marks {
                selection,
                found: found.get(&page).map_or(&[], |hits| hits.as_slice()),
                here,
                said,
            };
            self.place_font_row(line, page, y, marks, &visible);
        }
    }

    fn place_font_row(
        &mut self,
        line: &readertext::Line,
        page: usize,
        y: u16,
        marks: Marks,
        visible: &[std::ops::Range<u16>],
    ) {
        let colors = self.look.colors();
        let fg = *self.ink.get_or_insert_with(|| {
            query_color(10).unwrap_or(if colors.light { [32; 3] } else { FALLBACK_INK })
        });
        let paints = line
            .clusters
            .iter()
            .map(|cluster| {
                let style = marks.style(
                    cluster.style,
                    self.shown_highlights(),
                    page,
                    cluster.source.clone(),
                );
                Paint::new(style, colors, fg)
            })
            .collect::<Vec<_>>();
        let Some(kitty) = &mut self.kitty else {
            return;
        };
        let (cell_w, cell_h) = self.font_cell;
        let mut full_pixels: Option<RgbaImage> = None;
        for span in visible {
            let col = span.start - self.column.x;
            let cols = span.end - span.start;
            let rect = Rect::new(span.start, y, cols, 1);
            let key = (line.id, col, cols);
            if let Some((previous, image)) = self.font_images.get(&key)
                && *previous == paints
            {
                self.placements.push((*image, rect));
                continue;
            }
            let full = full_pixels.get_or_insert_with(|| {
                line.pixels(u32::from(self.column.width) * u32::from(cell_w), &paints)
            });
            let uploaded = if col == 0 && cols == self.column.width {
                kitty.upload(full, cols, 1, 0)
            } else {
                let slice = image::imageops::crop_imm(
                    full,
                    u32::from(col) * u32::from(cell_w),
                    0,
                    u32::from(cols) * u32::from(cell_w),
                    u32::from(cell_h),
                )
                .to_image();
                kitty.upload(&slice, cols, 1, 0)
            };
            let Some(image) = uploaded else {
                continue;
            };
            if let Some((_, old)) = self.font_images.insert(key, (paints.clone(), image)) {
                kitty.free(old);
            }
            self.placements.push((image, rect));
        }
    }

    /// Draws the visible part of each figure on screen.
    fn draw_figures(&mut self, f: &mut Frame, screen: &[Option<ScreenRow>]) {
        let mut used: HashSet<ProtocolKey> = HashSet::new();
        let mut pixels_used: HashSet<(String, ImageMode)> = HashSet::new();
        let pages: Vec<usize> = {
            let mut pages: Vec<usize> = screen.iter().flatten().map(|s| s.page).collect();
            pages.dedup();
            pages
        };
        for page in pages {
            let laid = self.laid(page);
            let prefix = self.prefix(page);
            for figure in &laid.figures {
                let top = prefix + figure.top;
                let visible: Vec<usize> = screen
                    .iter()
                    .enumerate()
                    .filter_map(|(y, s)| {
                        s.filter(|s| {
                            s.page == page && s.row >= top && s.row < top + figure.rows as usize
                        })
                        .map(|_| y)
                    })
                    .collect();
                let (Some(&first_y), Some(&last_y)) = (visible.first(), visible.last()) else {
                    continue;
                };
                let from = (screen[first_y].map_or(top, |s| s.row) - top) as u16;
                let to = from + (last_y - first_y + 1) as u16;
                if matches!(Doc::image_ref(&figure.href), ImageRef::Remote(_))
                    && self.laid[&page]
                        .source_images
                        .as_ref()
                        .is_some_and(|images| !images.contains(&figure.href))
                {
                    let rect = Rect::new(
                        self.column.x,
                        first_y as u16 + self.column.y,
                        self.column.width,
                        1,
                    );
                    f.render_widget(
                        Paragraph::new("[image from translation omitted]")
                            .style(Style::default().fg(DIM)),
                        rect,
                    );
                    continue;
                }
                let cols = figure.cols.min(self.column.width.saturating_sub(figure.x));
                if cols == 0 {
                    continue;
                }
                let overflow = figure.cols - cols;
                let left =
                    (i32::from(overflow / 2) + self.image_pan).clamp(0, i32::from(overflow)) as u16;
                if self.doc.source.is_picture() && self.kitty.is_some() {
                    let rect = Rect {
                        x: self.column.x + figure.x,
                        y: self.column.y + first_y as u16,
                        width: cols,
                        height: to - from,
                    };
                    self.place_canvas(figure, rect, left, from);
                    continue;
                }
                let pixels = self.figure_pixels(&figure.href, figure.cols);
                pixels_used.insert((figure.href.clone(), self.image_mode));
                let Some(pixels) = pixels else {
                    // An image still downloading shows a moving field in its place.
                    let arriving = matches!(
                        Doc::image_ref(&figure.href),
                        ImageRef::Remote(url) if matches!(self.remote.get(url), Some(Remote::Loading))
                    );
                    if let (true, Some(ink)) = (arriving, self.tints()) {
                        let rect = Rect {
                            x: self.column.x + figure.x,
                            y: self.column.y + first_y as u16,
                            width: cols,
                            height: (last_y - first_y + 1) as u16,
                        };
                        art::field(f.buffer_mut(), rect, ink, Field::Noise, art::clock());
                    }
                    continue;
                };
                let key = ProtocolKey {
                    href: figure.href.clone(),
                    mode: self.image_mode,
                    cols: figure.cols,
                    from,
                    to,
                    left,
                    visible_cols: cols,
                };
                if !self.protocols.contains_key(&key) {
                    // Crop before uploading so the terminal only draws the visible cells.
                    let (w, h) = pixels.dimensions();
                    let pixel_at = |pixels: u32, at: u16, cells: u16| {
                        (u64::from(pixels) * u64::from(at) / u64::from(cells)) as u32
                    };
                    let x0 = pixel_at(w, left, figure.cols);
                    let x1 = pixel_at(w, left + cols, figure.cols).max(x0 + 1);
                    let y0 = pixel_at(h, from, figure.rows);
                    let y1 = pixel_at(h, to, figure.rows).max(y0 + 1);
                    let slice =
                        image::imageops::crop_imm(pixels.as_ref(), x0, y0, x1 - x0, y1 - y0);
                    // Protocols never scale an image up, so it's sized to fill its cells first.
                    let (cell_width, cell_height) = self.image_cell();
                    let (box_w, box_h) = (
                        f32::from(cols) * f32::from(cell_width),
                        f32::from(to - from) * f32::from(cell_height),
                    );
                    let scale = (box_w / slice.width() as f32).min(box_h / slice.height() as f32);
                    let clipped = cols < figure.cols || to - from < figure.rows;
                    let page_image = matches!(Doc::image_ref(&figure.href),
                        ImageRef::Embedded(id) if self.doc.source.is_page(id));
                    let fitted = if clipped && (self.doc.source.is_picture() || page_image) {
                        // Fit the crop's exact size rather than its whole pixels: a
                        // tiny raster rounds several cells to the same source pixel.
                        // The figure's rows are rounded, so filling the cell box
                        // would stretch a wide picture.
                        let exact_w = w as f32 * f32::from(cols) / f32::from(figure.cols);
                        let exact_h = h as f32 * f32::from(to - from) / f32::from(figure.rows);
                        let scale = (box_w / exact_w).min(box_h / exact_h);
                        (
                            ((exact_w * scale) as u32).max(1),
                            ((exact_h * scale) as u32).max(1),
                        )
                    } else {
                        (
                            ((slice.width() as f32 * scale) as u32).max(1),
                            ((slice.height() as f32 * scale) as u32).max(1),
                        )
                    };
                    let slice = crate::scale::resize(&slice, fitted);
                    let drawn = match &mut self.kitty {
                        Some(kitty) => {
                            let is_math = matches!(Doc::image_ref(&figure.href),
                                ImageRef::Embedded(id) if crate::math::source(id).is_some());
                            if is_math {
                                // Kitty stretches an image to its full cell rectangle.
                                // Pad the equation so glyphs keep their proportions.
                                let mut padded = RgbaImage::new(box_w as u32, box_h as u32);
                                let x = padded.width().saturating_sub(slice.width()) / 2;
                                let y = padded.height().saturating_sub(slice.height()) / 2;
                                image::imageops::replace(&mut padded, &slice, x.into(), y.into());
                                kitty.upload(&padded, cols, to - from, 0).map(Drawn::Kitty)
                            } else {
                                let cells = |px: u32, cell: u16, max: u16| {
                                    (px.div_ceil(cell.max(1) as u32) as u16).clamp(1, max)
                                };
                                let (cols, rows) = (
                                    cells(slice.width(), cell_width, cols),
                                    cells(slice.height(), cell_height, to - from),
                                );
                                kitty.upload(&slice, cols, rows, 0).map(Drawn::Kitty)
                            }
                        }
                        None => self
                            .picker
                            .new_protocol(
                                DynamicImage::ImageRgba8(slice),
                                Size::new(cols, to - from),
                                Resize::Fit(None),
                            )
                            .ok()
                            .map(Drawn::Protocol),
                    };
                    let Some(drawn) = drawn else { continue };
                    self.protocols.insert(key.clone(), drawn);
                }
                let Some(drawn) = self.protocols.get(&key) else {
                    continue;
                };
                let size = match drawn {
                    Drawn::Kitty(image) => Size::new(image.cols, image.rows),
                    Drawn::Protocol(protocol) => protocol.size(),
                };
                let x = self.column.x + figure.x + cols.saturating_sub(size.width) / 2;
                // A figure cut off at the top sits against the bottom of its visible rows.
                let y = if from > 0 {
                    self.column.y + last_y as u16 + 1 - size.height.min(to - from)
                } else {
                    self.column.y + first_y as u16
                };
                let rect = Rect {
                    x,
                    y,
                    width: size.width,
                    height: size.height.min(to - from),
                };
                match drawn {
                    Drawn::Kitty(image) => self.placements.push((*image, rect)),
                    Drawn::Protocol(protocol) => {
                        f.render_widget(Image::new(protocol).allow_clipping(true), rect)
                    }
                }
                used.insert(key);
            }
        }
        self.retain_protocols(|key| used.contains(key));
        self.pixels.retain(|key, _| pixels_used.contains(key));
    }

    /// Shows the part of a standalone picture at `left` columns and `from`
    /// rows into `figure` over `rect`. The picture goes to the terminal once,
    /// at the smallest halving of its own size that still covers the figure,
    /// and zoom and pan only change which of its pixels the placement shows.
    /// Cropping and uploading on every scroll step made zooming lag.
    fn place_canvas(&mut self, figure: &render::Figure, rect: Rect, left: u16, from: u16) {
        let ImageRef::Embedded(id) = Doc::image_ref(&figure.href) else {
            return;
        };
        let Some((native, _)) = self.doc.source.image_size(id) else {
            return;
        };
        let shown = u32::from(figure.cols) * u32::from(self.image_cell().0);
        let mut width = native.max(1);
        while width / 2 >= shown.max(1) {
            width /= 2;
        }
        let current = self.canvas.as_ref().is_some_and(|canvas| {
            canvas.href == figure.href && canvas.mode == self.image_mode && canvas.width == width
        });
        if !current {
            let Some(pixels) = self.render_figure(&figure.href, width) else {
                return;
            };
            let Some(kitty) = self.kitty.as_mut() else {
                return;
            };
            let Some(image) = kitty.upload(&pixels, rect.width, rect.height, 0) else {
                return;
            };
            if let Some(old) = self.canvas.take() {
                kitty.free(old.image);
            }
            self.canvas = Some(Canvas {
                href: figure.href.clone(),
                mode: self.image_mode,
                width,
                image,
                size: pixels.dimensions(),
            });
        }
        let Some(canvas) = &self.canvas else {
            return;
        };
        let (w, h) = canvas.size;
        let at = |pixels: u32, cells: u16, of: u16| {
            (u64::from(pixels) * u64::from(cells) / u64::from(of.max(1))) as u32
        };
        let (x, y) = (at(w, left, figure.cols), at(h, from, figure.rows));
        let crop = kitty::Crop {
            x,
            y,
            width: at(w, left + rect.width, figure.cols)
                .saturating_sub(x)
                .max(1),
            height: at(h, from + rect.height, figure.rows)
                .saturating_sub(y)
                .max(1),
        };
        let image = kitty::Image {
            cols: rect.width,
            rows: rect.height,
            crop: Some(crop),
            ..canvas.image
        };
        self.placements.push((image, rect));
    }

    /// The redraw after a resize clears the screen, and kitty's placements with
    /// it. Rex and Ghostty drop the uploaded figures too, so placing the old
    /// ids again shows nothing: every figure and stroke is uploaded afresh.
    fn resized(&mut self, width: u16) {
        self.screen_width = width;
        self.repaint = true;
        if let Ok(window) = crossterm::terminal::window_size() {
            let cell = Self::cell_pixels(&window);
            self.observe_image_window(window);
            if let Some(cell) = cell
                && self.font_cell != readertext::raster_cell(cell)
            {
                if self.reader_font.is_some() {
                    self.reflow_reader_font();
                }
                self.font_cell = readertext::raster_cell(cell);
            }
        }
        if let Some(kitty) = &mut self.kitty {
            kitty.reset();
            for (_, image) in self.ink_drawn.drain() {
                kitty.free(image);
            }
            for (_, (_, image)) in self.font_images.drain() {
                kitty.free(image);
            }
            // The reset only takes placements down; this frees the pixels.
            if let Some(canvas) = self.canvas.take() {
                kitty.free(canvas.image);
            }
        }
        self.canvas = None;
        self.retain_protocols(|_| false);
    }

    /// Draws a frame. After a resize, the terminal may have dropped cells that
    /// ratatui still counts as drawn: a pane that opens beside leaf and closes
    /// before the next frame leaves the same size, so ratatui wouldn't clear.
    fn paint<B: ratatui::backend::Backend>(
        &mut self,
        terminal: &mut ratatui::Terminal<B>,
    ) -> Result<(), B::Error> {
        if std::mem::take(&mut self.repaint) {
            // `Terminal::clear` would also ask the terminal where its cursor is
            // and wait for the answer. Forgetting the last frame is enough.
            terminal
                .backend_mut()
                .clear_region(ratatui::backend::ClearType::All)?;
            terminal.swap_buffers();
        }
        terminal.draw(|f| self.draw(f))?;
        Ok(())
    }

    /// Keeps the drawn figures `keep` accepts, freeing the terminal's copy of the rest.
    fn retain_protocols(&mut self, keep: impl Fn(&ProtocolKey) -> bool) {
        let kitty = &mut self.kitty;
        self.protocols.retain(|key, drawn| {
            let kept = keep(key);
            if let (false, Drawn::Kitty(image), Some(kitty)) = (kept, &drawn, kitty.as_mut()) {
                kitty.free(*image);
            }
            kept
        });
    }

    /// The dither's tints, or `None` with the classic UI.
    fn tints(&self) -> Option<art::Ink> {
        self.look.ink()
    }

    fn panel(
        f: &mut Frame,
        area: Rect,
        ink: Option<art::Ink>,
        title: &str,
        lines: Vec<Line>,
        width: u16,
    ) -> Rect {
        let height = lines.len() as u16 + 4;
        let width = (width + 8).min(area.width);
        let rect = Rect {
            x: area.x + area.width.saturating_sub(width) / 2,
            y: area.y + area.height.saturating_sub(height) / 2,
            width,
            height: height.min(area.height),
        };
        f.render_widget(Clear, rect);
        if let Some(ink) = ink {
            art::surface(f.buffer_mut(), rect, ink);
        }
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(DIM))
            .title(
                Line::from(format!(" {title} "))
                    .style(Style::default().fg(DIM))
                    .centered(),
            );
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let body = Rect {
            x: inner.x + 3,
            y: inner.y + 1,
            width: inner.width.saturating_sub(6),
            height: inner.height.saturating_sub(2),
        };
        f.render_widget(Paragraph::new(lines), body);
        rect
    }

    /// The keys as `[keys.reader]` binds them, so a rebound key shows here too.
    fn help_rows(&self) -> Vec<(String, &'static str)> {
        use ReaderAction as A;
        let paged = self.doc.page_count.is_some();
        let keys = |actions: &[ReaderAction]| self.options.keys.reader.labels(actions);
        let mut rows = Vec::new();
        if paged {
            rows.push((
                keys(&[A::PreviousPage, A::NextPage]),
                "previous / next page",
            ));
        } else if self.folder.is_some() {
            rows.push((
                keys(&[A::PreviousPage, A::NextPage]),
                "previous / next picture in the folder",
            ));
        }
        rows.extend([
            (
                keys(&[A::LinkBack, A::LinkForward]),
                "back / forward through followed links",
            ),
            (keys(&[A::ScrollDown, A::ScrollUp]), "scroll"),
            (
                keys(&[A::HalfScreenDown, A::HalfScreenUp]),
                "half screen down / up",
            ),
            (
                keys(&[A::ScreenDown, A::ScreenUp]),
                "next / previous screen",
            ),
        ]);
        rows.push((
            keys(&[A::First, A::Last]),
            if paged {
                "first / last page"
            } else {
                "top / bottom"
            },
        ));
        if paged {
            rows.push((
                keys(&[A::GoToPage, A::Outline, A::OutlineWindow]),
                "go to page / outline beside or over the text",
            ));
        } else {
            rows.push((
                keys(&[A::Outline, A::OutlineWindow]),
                "outline beside or over the text",
            ));
        }
        if self.outline.is_some() {
            rows.push((
                self.options
                    .keys
                    .outline
                    .labels(&[OutlineAction::Narrower, OutlineAction::Wider]),
                "narrow or widen the outline beside the text (or drag its edge)",
            ));
        }
        if self.options.docs.is_some() {
            rows.push((keys(&[A::FindDocs]), "search documentation topics"));
        }
        rows.extend([
            (keys(&[A::Bookmark]), "bookmark this spot, or remove it"),
            (keys(&[A::Bookmarks]), "bookmarks"),
            (
                if self.options.docs.is_some() {
                    self.options.keys.reader.first(A::Find)
                } else {
                    keys(&[A::Find])
                },
                "find text",
            ),
            (
                keys(&[A::NextMatch, A::PreviousMatch]),
                "next / previous match",
            ),
        ]);
        if crate::Feature::Aloud.enabled() {
            rows.extend([
                (keys(&[A::ReadAloud]), "read aloud from here; pause / go on"),
                (keys(&[A::StopReading]), "stop reading aloud"),
                (keys(&[A::Slower, A::Faster]), "read slower / faster"),
                (
                    keys(&[A::PreviousSentence, A::NextSentence]),
                    "previous / next sentence aloud",
                ),
                (keys(&[A::Voices]), "pick a voice"),
            ]);
        }
        if self.image_controls() {
            rows.push((
                keys(&[A::ZoomIn, A::ZoomOut, A::ZoomReset]),
                "zoom in / out / reset",
            ));
            rows.push((keys(&[A::PanLeft, A::PanRight]), "pan left / right"));
            if self.doc.source.is_picture() {
                rows.push(("scroll / drag".into(), "zoom / pan a picture"));
            }
        } else {
            rows.push((
                keys(&[A::Narrower, A::Wider, A::FitWidth]),
                "narrower / wider / fit column",
            ));
        }
        if let Some(look) = self.shown_as {
            rows.push((
                keys(&[A::Look]),
                match look {
                    crate::doc::Look::Original => "show in the terminal's font",
                    crate::doc::Look::Terminal => "show as designed",
                },
            ));
        }
        if self.translator.is_some() {
            rows.push((keys(&[A::Translate]), "translated / both / original"));
        }
        rows.push((
            keys(&[A::Images]),
            if self.image_mode == ImageMode::Color {
                "paint images"
            } else {
                "show original images"
            },
        ));
        rows.extend([(
            "drag  click".to_owned(),
            "select and copy text; click follows a link",
        )]);
        if self.agents_enabled {
            rows.push((
                keys(&[A::Ask]),
                "ask an agent about the selection (⇧⌘A in Rex)",
            ));
        }
        rows.extend([
            (keys(&[A::Highlight]), "highlight selection, or clear one"),
            ("1-6".to_owned(), "pick a color; paints the selection"),
            (
                keys(&[A::Pen, A::Eraser]),
                "pen / eraser: drag to draw or erase",
            ),
            (keys(&[A::MoveInk]), "move tool: pick, move, resize ink"),
            (keys(&[A::Guide]), "how to highlight and draw"),
            (keys(&[A::Help, A::Quit]), "help / quit"),
        ]);
        // Last, so a short screen clips this hint and not `quit`.
        if self.translator.is_none() && crate::Feature::Translate.enabled() {
            rows.push((
                keys(&[A::Translate]),
                "translate (run leaf config translate first)",
            ));
        }
        // An action left with no key has nothing to show.
        rows.retain(|(keys, _)| !keys.is_empty());
        rows
    }

    fn draw_help(&self, f: &mut Frame, area: Rect) -> Rect {
        let rows = self.help_rows();
        let key_width = rows
            .iter()
            .map(|(keys, _)| unicode_width::UnicodeWidthStr::width(keys.as_str()) + 2)
            .max()
            .unwrap_or(0)
            .max(12);
        let width = key_width as u16
            + rows
                .iter()
                .map(|(_, a)| a.chars().count() as u16)
                .max()
                .unwrap_or(0);
        let lines = rows
            .into_iter()
            .map(|(keys, action)| {
                Line::from(vec![
                    Span::styled(
                        crate::keymap::pad_end(&keys, key_width),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(action, Style::default().fg(DIM)),
                ])
            })
            .collect();
        Self::panel(f, area, self.tints(), "Keys", lines, width)
    }

    /// How to mark up a document: highlights, colors, the pen and the eraser.
    fn draw_guide(&self, f: &mut Frame, area: Rect) -> Rect {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dim = Style::default().fg(DIM);
        let heading = |text: &'static str| Line::from(Span::styled(text, bold));
        let step = |keys: &str, action: &'static str| {
            Line::from(vec![
                Span::styled(format!("  {keys:<10}"), bold),
                Span::styled(action, dim),
            ])
        };
        let swatches: Vec<Span> = Hue::ALL
            .iter()
            .zip(1..)
            .flat_map(|(hue, n)| {
                [
                    Span::styled(
                        format!(" {n} {} ", hue.name()),
                        Style::default().bg(hue.marker()).fg(MARK_INK),
                    ),
                    Span::raw(" "),
                ]
            })
            .collect();
        let mut lines = vec![
            heading("Highlight"),
            step("drag", "select text; it's copied as you let go"),
        ];
        let ask = self.options.keys.reader.first(ReaderAction::Ask);
        if self.agents_enabled && !ask.is_empty() {
            lines.push(step(&ask, "ask an open agent about that selection"));
        }
        lines.extend([
            step("y", "highlight it, or clear a highlight it touches"),
            Line::raw(""),
            heading("Colors"),
            Line::from([vec![Span::raw("  ")], swatches].concat()),
            step("1-6", "pick a color; paints a selection too"),
            Line::raw(""),
            heading("Draw"),
            step("d", "pen: drag anywhere to draw"),
            step("e", "eraser: drag over a stroke to rub it out"),
            step("esc", "back to selecting text"),
            step("", "lines, boxes, triangles and circles snap clean"),
            step("", "ink sticks to the word it starts on"),
            Line::raw(""),
            heading("Move and resize"),
            step("v", "move tool: click a stroke to pick it"),
            step("drag", "move it; drag a corner to resize"),
            step("←↓↑→ +-", "nudge (or hjkl) · bigger / smaller"),
            step("1-6  x", "recolor · delete · esc lets go"),
        ]);
        if self.no_ink().is_some() {
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                "  Drawing needs Kitty graphics, and not inside tmux.",
                dim,
            )));
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "  saved as you go · esc close",
            dim,
        )));
        Self::panel(f, area, self.tints(), "Mark up", lines, 58)
    }

    fn draw_goto(&self, f: &mut Frame, area: Rect, digits: &str, page_count: usize) -> Rect {
        let hint = "enter go · esc cancel";
        let lines = vec![
            Line::from(vec![
                Span::styled(
                    digits.to_owned(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw("▏"),
                Span::styled(format!(" / {page_count}"), Style::default().fg(DIM)),
            ])
            .centered(),
            Line::default(),
            Line::from(Span::styled(hint, Style::default().fg(DIM))).centered(),
        ];
        Self::panel(
            f,
            area,
            self.tints(),
            "Go to page",
            lines,
            hint.chars().count() as u16,
        )
    }

    fn draw_find(&self, f: &mut Frame, area: Rect, typed: &TextBox) -> Rect {
        let hint = "enter find · esc cancel";
        // `panel` adds 8 cells around the text, so a long text is cut to the rest.
        let width = (hint.chars().count() as u16)
            .max(typed.text().width() as u16 + 1)
            .min(area.width.saturating_sub(8).max(2));
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let (before, after) = typed.shown(usize::from(width) - 1);
        let lines = vec![
            Line::from(vec![
                Span::styled(before, bold),
                Span::raw("▏"),
                Span::styled(after, bold),
            ]),
            Line::default(),
            Line::from(Span::styled(hint, Style::default().fg(DIM))).centered(),
        ];
        Self::panel(f, area, self.tints(), "Find", lines, width)
    }

    fn draw_topics(
        &self,
        f: &mut Frame,
        area: Rect,
        typed: &TextBox,
        selected: usize,
    ) -> Option<Rect> {
        let guide = self.options.docs.as_ref()?;
        let width = area.width.saturating_sub(8).min(68);
        let (before, after) = typed.shown(usize::from(width.saturating_sub(1)));
        let dim = Style::default().fg(DIM);
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut lines = vec![
            Line::from(vec![
                Span::styled(before, bold),
                Span::raw("▏"),
                Span::styled(after, bold),
                Span::styled(
                    if typed.is_empty() {
                        "Search topics…"
                    } else {
                        ""
                    },
                    dim,
                ),
            ]),
            Line::default(),
        ];
        let matches = guide.index.search(&typed.text());
        let room = usize::from(area.height.saturating_sub(9))
            .clamp(1, 8)
            .min(matches.len().max(1));
        let first = (selected + 1).saturating_sub(room);
        for (index, entry) in matches.iter().enumerate().skip(first).take(room) {
            let (mark, style) = if selected == index {
                ("› ", bold)
            } else {
                ("  ", Style::default())
            };
            let room = usize::from(width).saturating_sub(entry.label.width() + 4);
            lines.push(Line::from(vec![
                Span::styled(format!("{mark}{}", entry.label), style),
                Span::styled(format!("  {}", entry.target.short_detail(room)), dim),
            ]));
        }
        let hint = if guide.loading() {
            "Loading topics…"
        } else if matches.is_empty() {
            "No topic · enter find on page · esc close"
        } else if guide.limited() {
            "Page links only · enter open · esc close"
        } else {
            "↑/↓ pick · enter open · esc close"
        };
        lines.resize(3 + room, Line::default());
        lines.push(Line::from(Span::styled(hint, dim)).centered());
        Some(Self::panel(
            f,
            area,
            self.tints(),
            "Documentation",
            lines,
            width,
        ))
    }

    fn draw_ask(&self, f: &mut Frame, area: Rect, typed: &TextBox, passage: &str) -> Rect {
        let hint = format!(
            "enter ask · {} line · esc cancel",
            crate::keyboard::newline()
        );
        let source = self
            .options
            .docs
            .as_ref()
            .filter(|_| area.height >= 10)
            .map(|g| g.url.as_str());
        let preview: String = if source.is_some() {
            Self::short_bookmark_label(passage.chars())
        } else {
            passage.chars().take(42).collect()
        };
        let widest = typed
            .text()
            .split('\n')
            .map(|line| line.width())
            .max()
            .unwrap_or(0);
        // `panel` adds 8 cells around the text, so the question wraps inside the rest.
        let width = (hint.chars().count() as u16)
            .max(preview.chars().count() as u16 + 2)
            .max(source.map_or(0, |url| url.width().min(68) as u16))
            .max(widest.min(64) as u16 + 1)
            .min(area.width.saturating_sub(8));
        // The caret takes a cell of its own, which `width` already holds: it is one more than the widest line.
        let (question, caret) =
            wrap_question_at(&typed.with_caret('▏'), width as usize, typed.cursor());
        // The preview, the hint, two blank rows and the panel's own 4 rows take 8 rows.
        // When the question is taller than the rest, the lines up to the cursor's show.
        let rows = (area.height.saturating_sub(8 + u16::from(source.is_some())) as usize).max(1);
        let first = (caret + 1).saturating_sub(rows);
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut lines = vec![Line::from(Span::styled(
            format!("“{preview}”"),
            Style::default().fg(DIM),
        ))];
        if let Some(url) = source {
            lines.push(Line::from(Span::styled(url, Style::default().fg(DIM))));
        }
        lines.push(Line::default());
        lines.extend(
            question
                .into_iter()
                .skip(first)
                .take(rows)
                .map(|line| Line::from(Span::styled(line, bold))),
        );
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(hint, Style::default().fg(DIM))).centered());
        Self::panel(f, area, self.tints(), "Ask", lines, width)
    }

    fn draw_bookmarks(&self, f: &mut Frame, area: Rect, selected: usize) -> Rect {
        let keys = &self.options.keys.bookmarks;
        let hint = format!(
            "{} go · {} remove · {} close",
            keys.first(BookmarksAction::Open),
            keys.first(BookmarksAction::Delete),
            keys.first(BookmarksAction::Close)
        );
        let hint = hint.as_str();
        if self.bookmarks.is_empty() {
            let lines = vec![
                Line::from(Span::styled(
                    format!(
                        "No bookmarks yet. Press {} to mark this spot.",
                        self.options.keys.reader.first(ReaderAction::Bookmark)
                    ),
                    Style::default().fg(DIM),
                ))
                .centered(),
            ];
            return Self::panel(f, area, self.tints(), "Bookmarks", lines, 42);
        }
        // As many as fit, keeping the picked one in view.
        let room = (area.height as usize).saturating_sub(8).max(1);
        let first = selected
            .saturating_sub(room - 1)
            .min(self.bookmarks.len().saturating_sub(room));
        let number_width = self.doc.page_count.map(|pages| pages.to_string().len());
        let mut lines: Vec<Line> = self.bookmarks[first..]
            .iter()
            .take(room)
            .enumerate()
            .map(|(i, b)| {
                let picked = first + i == selected;
                let style = if picked {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(DIM)
                };
                let pointer = Span::styled(if picked { "› " } else { "  " }, style);
                let label = Span::styled(b.label.as_str(), style);
                if let Some(number_width) = number_width {
                    Line::from(vec![
                        pointer,
                        Span::styled(
                            format!("{:>number_width$}  ", b.position + 1),
                            Style::default().fg(DIM),
                        ),
                        label,
                    ])
                } else {
                    Line::from(vec![pointer, label])
                }
            })
            .collect();
        let width = lines
            .iter()
            .map(|l| l.width() as u16)
            .max()
            .unwrap_or(0)
            .max(hint.chars().count() as u16);
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(hint, Style::default().fg(DIM))).centered());
        Self::panel(f, area, self.tints(), "Bookmarks", lines, width)
    }

    /// The voice picker: a search box over every voice, or a word that
    /// they're on their way. The list keeps its size as the search narrows it.
    fn draw_voices(
        &mut self,
        f: &mut Frame,
        area: Rect,
        typed: &TextBox,
        selected: Option<usize>,
    ) -> Rect {
        let hint = "↑/↓ pick · enter use · esc close";
        let current = self.narrator.voice().to_owned();
        let (before, after) = typed.shown(40);
        let search = Line::from(vec![
            Span::styled("search  ", Style::default().fg(DIM)),
            Span::styled(before, Style::default().add_modifier(Modifier::BOLD)),
            Span::raw("▏"),
            Span::styled(after, Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                if typed.is_empty() {
                    "name, language or gender"
                } else {
                    ""
                },
                Style::default().fg(DIM),
            ),
        ]);
        let Some(voices) = self.narrator.voices() else {
            let lines = vec![
                search,
                Line::default(),
                Line::from(Span::styled("Loading voices…", Style::default().fg(DIM))),
            ];
            return Self::panel(f, area, self.tints(), "Voice", lines, 52);
        };
        let typed = typed.text();
        let ranked = aloud::rank(voices, &typed);
        let picked = picked_voice(&ranked, &current, &typed, selected);
        let room = (area.height as usize)
            .saturating_sub(12)
            .clamp(1, voices.len().max(1));
        let first = picked
            .saturating_sub(room - 1)
            .min(ranked.len().saturating_sub(room));
        // Sized for every voice, so the panel holds still while typing.
        let name_width = voices
            .iter()
            .map(|v| v.short().chars().count())
            .max()
            .unwrap_or(0);
        let about_width = voices
            .iter()
            .map(|v| v.language.chars().count() + v.gender.chars().count() + 3)
            .max()
            .unwrap_or(0);
        let mut lines = vec![
            search,
            Line::from(Span::styled(
                format!("{} of {}", ranked.len(), voices.len()),
                Style::default().fg(DIM),
            )),
            Line::default(),
        ];
        if ranked.is_empty() {
            lines.push(Line::from(Span::styled(
                "No voice matches. Try a name, language or gender.",
                Style::default().fg(DIM),
            )));
        }
        lines.extend(
            ranked
                .iter()
                .enumerate()
                .skip(first)
                .take(room)
                .map(|(i, v)| {
                    let style = if i == picked {
                        Style::default().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    let mark = match (i == picked, v.name == current) {
                        (true, _) => "› ",
                        (false, true) => "• ",
                        (false, false) => "  ",
                    };
                    Line::from(vec![
                        Span::styled(mark, style),
                        Span::styled(format!("{:<name_width$}  ", v.short()), style),
                        Span::styled(
                            format!("{} · {}", v.language, v.gender.to_lowercase()),
                            Style::default().fg(DIM),
                        ),
                    ])
                }),
        );
        let shown = ranked.len().saturating_sub(first).min(room).max(1);
        lines.extend((shown..room).map(|_| Line::default()));
        let width = (name_width + about_width + 4).max(hint.chars().count()) as u16;
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(hint, Style::default().fg(DIM))).centered());
        Self::panel(f, area, self.tints(), "Voice", lines, width)
    }

    /// Typing in the voice picker searches; enter reads in the picked voice
    /// from the word being read. While the list loads, only the search works.
    fn voices_key(&mut self, key: &KeyEvent, mut typed: TextBox, selected: Option<usize>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let current = self.narrator.voice().to_owned();
        let query = typed.text();
        let pick = self.narrator.voices().map(|voices| {
            let ranked = aloud::rank(voices, &query);
            let at = picked_voice(&ranked, &current, &query, selected);
            (
                at,
                ranked.len(),
                ranked
                    .get(at)
                    .map(|v| (v.name.clone(), v.short().to_owned())),
            )
        });
        let up = matches!(key.code, KeyCode::Up | KeyCode::BackTab)
            || (ctrl && matches!(key.code, KeyCode::Char('p' | 'k')));
        let down = matches!(key.code, KeyCode::Down | KeyCode::Tab)
            || (ctrl && matches!(key.code, KeyCode::Char('n' | 'j')));
        match (key.code, pick) {
            (KeyCode::Esc, _) => self.dialog = Dialog::None,
            (KeyCode::Enter, Some((_, _, Some((name, short))))) => {
                self.dialog = Dialog::None;
                self.use_voice(name, &short);
            }
            (_, Some((at, _, _))) if up => {
                self.dialog = Dialog::Voices {
                    typed,
                    selected: Some(at.saturating_sub(1)),
                }
            }
            (_, Some((at, count, _))) if down => {
                self.dialog = Dialog::Voices {
                    typed,
                    selected: Some((at + 1).min(count.saturating_sub(1))),
                }
            }
            _ => {
                let changed = typed.line_key(key);
                self.dialog = Dialog::Voices {
                    typed,
                    selected: if changed { None } else { selected },
                };
            }
        }
    }

    /// Reads in `name` from now on, and remembers it for next time.
    fn use_voice(&mut self, name: String, short: &str) {
        (self.options.on_voice)(&name);
        let reading = self.narrator.active();
        self.narrator.set_voice(name);
        self.follow = true;
        self.notice = Some(if reading {
            format!("reading in {short}")
        } else {
            format!("{short} reads next · a to start")
        });
    }

    /// Collects the command line Rex types after F12; enter carries it out.
    fn rex_key(&mut self, key: &KeyEvent, mut line: String) {
        match key.code {
            KeyCode::Enter => {
                self.rex_command = None;
                self.obey_rex(remote::Command::parse(&line));
            }
            KeyCode::Esc => self.rex_command = None,
            KeyCode::Char(c) if line.len() < remote::LONGEST => {
                line.push(c);
                self.rex_command = Some(line);
            }
            _ => self.rex_command = Some(line),
        }
    }

    /// Carries out what Rex's command palette asked for.
    fn obey_rex(&mut self, command: Result<Command, String>) {
        self.notice = None;
        {
            match command {
                Ok(Command::Ask(question)) => {
                    if let Err(why) = crate::Feature::Agents.require() {
                        self.notice = Some(why);
                        return;
                    }
                    let passage = self.selected_text();
                    if passage.trim().is_empty() {
                        self.notice = Some("select some text, then ask".into());
                    } else if question.trim().is_empty() {
                        self.open_ask();
                    } else {
                        self.dialog = Dialog::None;
                        self.submit_ask(&passage, &question);
                    }
                }
                Ok(Command::Quit) => self.quit = true,
                Ok(_) if !crate::Feature::Aloud.enabled() => {
                    self.notice = crate::Feature::Aloud.require().err();
                }
                Ok(Command::Play) => self.read_aloud(),
                Ok(Command::Stop) => {
                    if self.narrator.active() {
                        self.narrator.stop();
                    }
                    self.notice = Some("stopped reading aloud".into());
                }
                Ok(Command::Faster) => self.change_speed(true),
                Ok(Command::Slower) => self.change_speed(false),
                Ok(Command::Next) => self.skip_sentence(Direction::Forward),
                Ok(Command::Previous) => self.skip_sentence(Direction::Backward),
                Ok(Command::Voices) => self.open_voices(),
                Ok(Command::Voice(name)) => {
                    let short = edge::built_in()
                        .iter()
                        .chain(self.narrator.voices().unwrap_or(&[]))
                        .find(|voice| voice.name == name)
                        .map(|voice| voice.short().to_owned())
                        .unwrap_or_else(|| name.clone());
                    self.use_voice(name, &short);
                }
                Err(message) => self.notice = Some(message),
            }
        }
    }

    /// Opens the voice picker on the voice reading now.
    fn open_voices(&mut self) {
        self.narrator.prepare_voices();
        self.dialog = Dialog::Voices {
            typed: TextBox::default(),
            selected: None,
        };
    }

    // -----------------------------------------------------------------------
    // Reading aloud.

    /// Where the text on screen starts: the sentence the top line is in, if it
    /// began just above.
    fn screen_top(&mut self) -> Spot {
        for slot in self.screen.clone().into_iter().flatten() {
            let prefix = self.prefix(slot.page);
            if slot.row < prefix {
                continue;
            }
            let laid = self.laid(slot.page);
            let first = laid
                .rows
                .get(slot.row - prefix)
                .and_then(|row| row.segs.iter().find_map(|seg| seg.offset));
            if let Some(offset) = first {
                let start = aloud::sentence_start(&laid.text, offset);
                return Spot {
                    page: slot.page,
                    offset: if offset - start <= SPEECH_SENTENCE_REWIND {
                        start
                    } else {
                        offset
                    },
                };
            }
        }
        Spot {
            page: self.current,
            offset: 0,
        }
    }

    /// The screen row character `offset` of `page` is on, as last drawn.
    fn screen_row(&mut self, page: usize, offset: usize) -> Option<usize> {
        let row = self.laid(page).locate(offset).0 + self.prefix(page);
        self.screen
            .iter()
            .position(|s| s.is_some_and(|s| s.page == page && s.row == row))
    }

    /// Scrolls so character `offset` of `page` sits a third of the way down.
    fn show(&mut self, page: usize, offset: usize) {
        self.anchor = None;
        let row = self.laid(page).locate(offset).0 + self.prefix(page);
        self.current = page.min(self.last());
        let offset = row.saturating_sub(self.view() / 3);
        match self.mode {
            Mode::Paged => self.offset = offset.min(self.max_offset()),
            Mode::Scroll => {
                self.offset = offset;
                self.clamp_end();
            }
        }
    }

    /// `a`: reads aloud from the selection, from where reading stopped if
    /// that's on screen, or from the top of the screen; while reading, pauses
    /// and carries on.
    fn read_aloud(&mut self) {
        self.follow = true;
        if self.narrator.active() {
            return self.narrator.toggle();
        }
        // A page drawn as designed is a picture, with no words to read, so
        // reading aloud shows the words and starts at the top of the page.
        if self.shown_as == Some(crate::doc::Look::Original) {
            self.toggle_look();
            self.notice = Some("reading the text aloud; o shows the design again".into());
            self.narrator.start(Spot {
                page: self.current,
                offset: 0,
            });
            return;
        }
        let from = match self.selection.map(Selection::range) {
            Some((start, end)) if start != end => {
                self.selection = None;
                Spot {
                    page: start.page,
                    offset: start.offset,
                }
            }
            _ => match self.narrator.resume() {
                Some(spot) if self.screen_row(spot.page, spot.offset).is_some() => spot,
                _ => self.screen_top(),
            },
        };
        self.pending_narration = None;
        if !self.request_narration_page(from.page) {
            self.laid(from.page);
            self.pending_narration = self.laid[&from.page]
                .anchor(from.offset)
                .map(|anchor| (from, anchor));
        }
        self.narrator.start(from);
    }

    /// `,` and `.`: back to the start of this sentence (or the one before,
    /// just after one starts), or on to the next.
    fn skip_sentence(&mut self, direction: Direction) {
        let Some(here) = self.narrator.here() else {
            return;
        };
        if !self.request_narration_page(here.page) {
            return;
        }
        let laid = self.laid(here.page);
        let text = &laid.text;
        let target = match direction {
            Direction::Forward => {
                let end = aloud::sentence_end(text, here.offset);
                if text[end.min(text.len())..]
                    .iter()
                    .any(|c| c.is_alphanumeric())
                {
                    Spot {
                        page: here.page,
                        offset: end,
                    }
                } else if here.page < self.last() {
                    Spot {
                        page: here.page + 1,
                        offset: 0,
                    }
                } else {
                    return;
                }
            }
            Direction::Backward => {
                let start = aloud::sentence_start(text, here.offset);
                // Just into a sentence, back goes to the one before.
                let words_in = text[start..here.offset.min(text.len())]
                    .iter()
                    .filter(|c| c.is_whitespace())
                    .count();
                if words_in >= 2 {
                    Spot {
                        page: here.page,
                        offset: start,
                    }
                } else if start > 0 {
                    let mut before = start;
                    while before > 0 && text[before - 1].is_whitespace() {
                        before -= 1;
                    }
                    Spot {
                        page: here.page,
                        offset: aloud::sentence_start(text, before.saturating_sub(1)),
                    }
                } else if here.page > 0 {
                    if !self.request_narration_page(here.page - 1) {
                        return;
                    }
                    let previous = self.laid(here.page - 1);
                    let last = previous.text.len().saturating_sub(2);
                    Spot {
                        page: here.page - 1,
                        offset: aloud::sentence_start(&previous.text, last),
                    }
                } else {
                    Spot {
                        page: here.page,
                        offset: 0,
                    }
                }
            }
        };
        self.follow = true;
        if !self.narrator.seek(target) {
            self.narrator.start(target);
        }
    }

    fn change_speed(&mut self, faster: bool) {
        let speed = aloud::step_speed(self.narrator.speed(), faster);
        if speed != self.narrator.speed() {
            self.narrator.set_speed(speed);
            (self.options.on_speed)(speed);
        }
        self.notice = Some(format!("speed {}", aloud::speed_label(speed)));
    }

    /// Narration can turn a page even when the screen has never shown it.
    fn request_narration_page(&self, page: usize) -> bool {
        if self.translation != translate::Mode::Original
            && let Some(translator) = &self.translator
        {
            let source = self.doc.source.page(page);
            let (done, total) = translator.request(page, &source);
            return done == total || translator.has_failure(page, &source);
        }
        true
    }

    /// Feeds the narrator text, takes in its speech, and keeps the word being
    /// read in view. True when the screen should be drawn again.
    fn narrate(&mut self) -> bool {
        if !self.narrator.active() {
            self.pending_narration = None;
        }
        let pages = self.pages();
        // A run of empty pages is crossed a few at a time, between keys.
        for _ in 0..8 {
            let Some((from, budget)) = self.narrator.wants() else {
                break;
            };
            let cut = if from.page >= pages {
                Cut::End
            } else {
                if !self.request_narration_page(from.page) {
                    break;
                }
                let laid = self.laid(from.page);
                let offset = match self.pending_narration.take() {
                    Some((spot, anchor)) if spot == from => anchor.resolve(&self.laid[&from.page]),
                    _ => from.offset,
                };
                match aloud::cut(&laid.text, offset, budget) {
                    Some((start, end)) => Cut::Passage {
                        page: from.page,
                        start,
                        text: laid.text[start..end].to_vec(),
                    },
                    None => Cut::PageDone,
                }
            };
            self.narrator.give(cut);
        }
        let before = self.narrator.said();
        let mut changed = self.narrator.tick();
        if let Some(notice) = self.narrator.take_notice() {
            self.notice = Some(notice);
            changed = true;
        }
        if let Some(said) = self.narrator.said()
            && Some(said) != before
        {
            let y = self.screen_row(said.page, said.start);
            if y.is_some() {
                self.follow = true;
            }
            // Turn before the word reaches the very bottom, so the next line shows too.
            let near_bottom = |y: usize| self.view() > 6 && y + 2 >= self.view();
            if self.follow && y.is_none_or(near_bottom) {
                self.show(said.page, said.start);
            }
        }
        changed
    }

    // -----------------------------------------------------------------------
    // Bookmarks.

    fn bookmark_position(&mut self) -> Option<usize> {
        if self.doc.page_count.is_some() {
            return Some(if self.translation == translate::Mode::Original {
                self.reading()
            } else {
                self.current
            });
        }
        let (laid, offset) = self.source_viewport();
        let top = offset.saturating_sub(self.prefix(0));
        let first_text = Self::first_text_anchor(&laid, top);
        let mut omitted = 0;
        for heading in &laid.big_headings {
            // The viewport may start in padding, or above the heading after clamping.
            if top < heading.rows.end && first_text.is_none_or(|(row, _)| heading.rows.start < row)
            {
                return Some(heading.text_offset + omitted);
            }
            omitted += heading.text_len;
        }
        let (_, anchor) = first_text?;
        // Soft wraps move with the window; the start of the text block doesn't.
        let start = laid.text[..anchor]
            .iter()
            .rposition(|&ch| ch == '\n')
            .map_or(0, |at| at + 1);
        // Large headings occupy rows but are omitted from selectable text.
        // Count their characters so bookmarks use the same offsets at every width.
        Some(
            start
                + laid
                    .big_headings
                    .iter()
                    .take_while(|heading| heading.text_offset <= start)
                    .map(|heading| heading.text_len)
                    .sum::<usize>(),
        )
    }

    /// Resolves a bookmark to a text offset, or the row of a large heading.
    fn bookmark_destination(laid: &Laid, mut position: usize) -> Result<usize, usize> {
        for heading in &laid.big_headings {
            if position < heading.text_offset {
                break;
            }
            if position < heading.text_offset + heading.text_len {
                return Err(heading.rows.start);
            }
            position -= heading.text_len;
        }
        Ok(position)
    }

    fn bookmarked(&self, position: usize) -> bool {
        self.bookmarks
            .binary_search_by_key(&position, |b| b.position)
            .is_ok()
    }

    fn bookmark_label(&mut self, position: usize) -> String {
        let paged = self.doc.page_count.is_some();
        let page = if paged { position } else { 0 };
        let laid = if self.translation == translate::Mode::Original {
            self.laid(page)
        } else {
            self.original_layout(page).laid
        };
        if paged {
            return Self::short_bookmark_label(laid.text.iter().copied());
        }
        match Self::bookmark_destination(&laid, position) {
            Ok(start) => Self::short_bookmark_label(laid.text[start..].iter().copied()),
            Err(row) => laid
                .headings
                .iter()
                .find(|heading| heading.row == row)
                .map(|heading| Self::short_bookmark_label(heading.title.chars()))
                .unwrap_or_default(),
        }
    }

    fn short_bookmark_label(text: impl Iterator<Item = char>) -> String {
        let mut line = text
            .skip_while(|ch| ch.is_whitespace())
            .take_while(|&ch| ch != '\n');
        let mut label: String = line.by_ref().take(BOOKMARK_LABEL_CHARS).collect();
        if line.any(|ch| !ch.is_whitespace()) {
            label.push('…');
        } else {
            label.truncate(label.trim_end().len());
        }
        label
    }

    fn toggle_bookmark(&mut self) {
        let Some(position) = self.bookmark_position() else {
            return;
        };
        match self
            .bookmarks
            .binary_search_by_key(&position, |b| b.position)
        {
            Ok(at) => {
                self.bookmarks.remove(at);
            }
            Err(at) => {
                let label = self.bookmark_label(position);
                self.bookmarks.insert(at, Bookmark { position, label });
            }
        }
        (self.options.on_bookmarks)(&self.bookmarks);
    }

    /// Moving through the list; enter returns to the picked place.
    fn bookmarks_key(&mut self, key: &KeyEvent, selected: usize) {
        let last = self.bookmarks.len().saturating_sub(1);
        match self.options.keys.bookmarks.actions(key).first() {
            Some(BookmarksAction::Close) => self.dialog = Dialog::None,
            Some(BookmarksAction::Down) => {
                self.dialog = Dialog::Bookmarks {
                    selected: (selected + 1).min(last),
                }
            }
            Some(BookmarksAction::Up) => {
                self.dialog = Dialog::Bookmarks {
                    selected: selected.saturating_sub(1),
                }
            }
            Some(BookmarksAction::Open) => {
                self.dialog = Dialog::None;
                if let Some(position) = self.bookmarks.get(selected).map(|b| b.position) {
                    if self.doc.page_count.is_some() {
                        self.go_to_page(position, false);
                    } else {
                        self.set_translation(translate::Mode::Original);
                        self.anchor = None;
                        match Self::bookmark_destination(&self.laid(0), position) {
                            Ok(anchor) => self.scroll_to_anchor(anchor),
                            Err(row) => self.offset = row + self.prefix(0),
                        }
                    }
                }
            }
            // A held key would remove one bookmark after another.
            Some(BookmarksAction::Delete)
                if key.kind == KeyEventKind::Press
                    && selected <= last
                    && !self.bookmarks.is_empty() =>
            {
                self.bookmarks.remove(selected);
                (self.options.on_bookmarks)(&self.bookmarks);
                self.dialog = Dialog::Bookmarks {
                    selected: selected.min(self.bookmarks.len().saturating_sub(1)),
                };
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Outline.

    fn form(&self) -> Option<OutlineForm> {
        debug_assert!(
            self.outline.is_some() || !matches!(self.dialog, Dialog::Outline),
            "the outline window is open with no tree"
        );
        self.outline
            .as_ref()
            .map(|open| open.form(matches!(self.dialog, Dialog::Outline)))
    }

    /// Whether a panel holds the keys: a dialog.
    fn overlaying(&self) -> bool {
        self.dialog != Dialog::None
    }

    fn close_outline(&mut self) {
        self.outline = None;
        if matches!(self.dialog, Dialog::Outline) {
            self.dialog = Dialog::None;
        }
    }

    /// `t`/`T`: toggle the outline beside the text or over it. The form
    /// already shown closes; the other form switches to it, tree and all.
    fn toggle_outline(&mut self, form: OutlineForm) {
        if self.form() == Some(form) {
            self.close_outline();
            return;
        }
        // A resize since the last frame counts: keys and resizes are handled before the next draw.
        if form == OutlineForm::Sidebar && self.screen_width < OUTLINE_MIN_SCREEN {
            self.notice = Some("the screen is too narrow for the outline".into());
            return;
        }
        if self.outline.is_none() {
            let nodes = self.outline_nodes();
            if nodes.is_empty() {
                self.notice = Some("this page has no headings".into());
                return;
            }
            let mut open = OpenOutline::new(outline::Outline::new(nodes))
                .with_keys(self.options.keys.outline.clone());
            open.page = self.outline_page();
            self.outline = Some(open);
        }
        // Only the outline's own window can be open here: any other dialog
        // would have taken the key.
        self.dialog = match form {
            OutlineForm::Sidebar => Dialog::None,
            OutlineForm::Window => Dialog::Outline,
        };
    }

    /// The document's own bookmarks when it has them, else the page's headings.
    fn outline_nodes(&mut self) -> Vec<outline::OutlineNode> {
        if !self.doc.bookmarks.is_empty() {
            return outline::from_bookmarks(&self.doc.bookmarks);
        }
        outline::from_headings(&self.laid(self.current).headings)
    }

    fn outline_page(&self) -> Option<usize> {
        self.doc.bookmarks.is_empty().then_some(self.current)
    }

    /// From the reader's own place, not the last frame drawn.
    fn heading_under_top(&mut self) -> Option<usize> {
        let page = self.current;
        let row = self.offset.saturating_sub(self.prefix(page));
        let laid = self.laid(page);
        outline::heading_at(&laid.headings, row)
    }

    /// The entry a jump pinned while the text stays where it landed, else the one at the top
    /// of the page.
    fn outline_here(&mut self) -> Option<usize> {
        let pinned = self.outline.as_ref()?.pinned;
        let still = pinned.filter(|pin| pin.landed == (self.current, self.offset));
        if let Some(pin) = still {
            return Some(pin.node);
        }
        if let Some(open) = self.outline.as_mut() {
            open.pinned = None;
        }
        if self
            .outline
            .as_ref()
            .is_some_and(|open| open.page.is_none())
        {
            return outline::page_at(&self.doc.bookmarks, self.current);
        }
        let index = self.heading_under_top()?;
        self.outline
            .as_ref()?
            .tree
            .at(outline::Locator::Text(index))
    }

    fn outline_go(&mut self, node: usize) {
        let Some(locator) = self
            .outline
            .as_ref()
            .and_then(|open| open.tree.nodes[node].locator)
        else {
            return;
        };
        match locator {
            // The diff view resolves its own; the rest are the reader's.
            outline::Locator::Diff(_) => return,
            outline::Locator::Text(index) => self.show_heading(index),
            outline::Locator::Page(page) => self.go_to_page(page, false),
        }
        let landed = (self.current, self.offset);
        if let Some(open) = self.outline.as_mut() {
            open.pinned = Some(Pinned { node, landed });
        }
    }

    /// Puts the heading at the top, as far as the end of the page allows.
    fn show_heading(&mut self, index: usize) {
        self.anchor = None;
        let laid = self.laid(self.current);
        let Some(heading) = laid.heading(index) else {
            return;
        };
        let row = self.prefix(self.current) + heading.row;
        match self.mode {
            Mode::Paged => self.offset = row.min(self.max_offset()),
            Mode::Scroll => {
                self.offset = row;
                self.clamp_end();
            }
        }
    }

    fn outline_key(&mut self, key: &KeyEvent) -> bool {
        // Before the next draw: a jump earlier in this batch of keys must be seen by the next.
        self.sync_outline();
        let rows = match self.form() {
            Some(OutlineForm::Window) => (self.view_height + FOOTER_ROWS).saturating_sub(8),
            _ => self.view_height.saturating_sub(2),
        };
        let Some((taken, ask)) = self.outline.as_mut().map(|open| open.key(key, rows)) else {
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

    /// Headings on another page are another tree even when they read the same.
    fn sync_outline(&mut self) {
        if self.outline.is_none() {
            return;
        }
        let nodes = self.outline_nodes();
        let page = self.outline_page();
        if let Some(open) = self.outline.as_mut()
            && open.retarget(nodes, open.page != page)
        {
            open.page = page;
        }
        let here = self.outline_here();
        if let Some(open) = self.outline.as_mut() {
            open.follows(here);
        }
    }

    fn draw_outline_side(&mut self, f: &mut Frame, area: Rect) {
        let here = self.outline_here();
        let Some(open) = self.outline.as_ref() else {
            return;
        };
        let rows = (area.height as usize).saturating_sub(2);
        let lines = open.lines(
            here,
            rows,
            "No headings on this page.",
            |entry, style, _| vec![Span::styled(entry.label.to_owned(), style)],
        );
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

    fn draw_outline_window(&mut self, f: &mut Frame, area: Rect) -> Option<Rect> {
        let here = self.outline_here();
        let open = self.outline.as_ref()?;
        let rows = (area.height as usize).saturating_sub(8);
        let lines = open.lines(
            here,
            rows,
            "No headings on this page.",
            |entry, style, _| vec![Span::styled(entry.label.to_owned(), style)],
        );
        let width = lines
            .iter()
            .map(|line| line.width() as u16)
            .max()
            .unwrap_or(0);
        Some(Self::panel(f, area, self.tints(), "Outline", lines, width))
    }

    // -----------------------------------------------------------------------
    // Search.

    fn seeking(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|s| matches!(s.seek, Seek::Seeking { .. }))
            && !self.doc.source.stale()
    }

    /// Searches from `from`, reading pages for a while.
    fn seek(&mut self, query: Query, direction: Direction, from: TextPos) {
        self.search = Some(Search {
            query,
            seek: Seek::Seeking {
                direction,
                from,
                step: 0,
            },
        });
        self.advance_search(SEARCH_SLICE);
    }

    /// Reads pages for the next match until one is found, every page has
    /// been read, or `budget` runs out; the event loop carries on from there.
    fn advance_search(&mut self, budget: Duration) {
        let Some(search) = self.search.take() else {
            return;
        };
        let Seek::Seeking {
            direction,
            from,
            mut step,
        } = search.seek
        else {
            self.search = Some(search);
            return;
        };
        let started = Instant::now();
        let pages = self.pages();
        let seek = loop {
            if self.doc.source.stale() {
                break search.seek;
            }
            if pages == 0 || step > pages {
                break Seek::Missing;
            }
            let page = direction.page(from.page, step, pages);
            let cached = self.laid.contains_key(&page);
            let candidate = cached
                || self.translation != translate::Mode::Original
                || self.doc.source.may_contain(page, &search.query);
            if candidate && !self.doc.source.stale() {
                let found = self.matches_for(page, &search.query);
                if self.doc.source.stale() {
                    break search.seek;
                }
                let ranges = if step == 0 || step == pages {
                    let cut = found.partition_point(|&(start, _)| start < from.offset);
                    if (direction == Direction::Forward) == (step == 0) {
                        &found[cut..]
                    } else {
                        &found[..cut]
                    }
                } else {
                    found.as_slice()
                };
                let hit = match direction {
                    Direction::Forward => ranges.first(),
                    Direction::Backward => ranges.last(),
                };
                if let Some(&(start, end)) = hit {
                    break Seek::Found(Match { page, start, end });
                }
                if !cached {
                    self.laid.remove(&page);
                }
            }
            step += 1;
            if started.elapsed() >= budget {
                break Seek::Seeking {
                    direction,
                    from,
                    step,
                };
            }
        };
        if let Seek::Found(found) = seek {
            self.reveal(found);
        }
        self.search = Some(Search { seek, ..search });
    }

    /// The match after (or before) the one the reader is on.
    fn next_match(&mut self, direction: Direction) {
        let Some(Search {
            query,
            seek: Seek::Found(here),
        }) = &self.search
        else {
            return;
        };
        let offset = match direction {
            Direction::Forward => here.start + 1,
            Direction::Backward => here.start,
        };
        self.seek(
            query.clone(),
            direction,
            TextPos {
                page: here.page,
                offset,
            },
        );
    }

    /// Turns to a match's page and, if it is below the first screen, scrolls
    /// it a third of the way down.
    fn reveal(&mut self, found: Match) {
        self.go_to_page(found.page, false);
        let laid = self.laid(found.page);
        let holds = |seg: &render::Seg| {
            seg.offset
                .is_some_and(|o| o <= found.start && found.start < o + seg.text.chars().count())
        };
        let row = laid
            .rows
            .iter()
            .position(|row| row.segs.iter().any(holds))
            .unwrap_or(0)
            + self.prefix(found.page);
        if row >= self.view() {
            let offset = row.saturating_sub(self.view() / 3);
            self.offset = match self.mode {
                Mode::Paged => offset.min(self.max_offset()),
                Mode::Scroll => offset,
            };
            if self.mode == Mode::Scroll {
                self.clamp_end();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Input.

    fn screen_step(&self) -> isize {
        self.view().saturating_sub(2).max(1) as isize
    }

    /// Typing in the go-to box: only digits that keep it a page in the book are taken.
    fn goto_key(&mut self, key: &KeyEvent, digits: String, page_count: usize) {
        match key.code {
            KeyCode::Esc => self.dialog = Dialog::None,
            KeyCode::Enter => {
                self.dialog = Dialog::None;
                if let Ok(page) = digits.parse::<usize>() {
                    self.go_to_page(page - 1, false);
                }
            }
            KeyCode::Backspace => {
                let mut digits = digits;
                digits.pop();
                self.dialog = Dialog::Goto { digits, page_count };
            }
            KeyCode::Char(c) if c.is_ascii_digit() => {
                let next = format!("{digits}{c}");
                if !next.starts_with('0') && next.parse::<usize>().is_ok_and(|n| n <= page_count) {
                    self.dialog = Dialog::Goto {
                        digits: next,
                        page_count,
                    };
                }
            }
            _ => {}
        }
    }

    /// `@` or ctrl+enter: ask an agent about the selection.
    fn open_ask(&mut self) {
        let passage = self.selected_text();
        if passage.trim().is_empty() {
            self.notice = Some("select some text, then ask".into());
            return;
        }
        self.dialog = Dialog::Ask {
            typed: TextBox::default(),
            context: self.selection_context(&passage),
            passage,
        };
        agent::report_status("blocked", "Question about the selection");
    }

    fn ask_key(&mut self, key: &KeyEvent, mut typed: TextBox, passage: String, context: String) {
        let alt = key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => {
                self.dialog = Dialog::None;
                agent::report_status("idle", "Reading");
                return;
            }
            KeyCode::Enter if !alt && typed.text().trim().is_empty() => {
                self.notice = Some("type a question".into());
            }
            KeyCode::Enter if !alt => {
                self.dialog = Dialog::None;
                return self.send_question(&context, &typed.text());
            }
            _ => {
                typed.key(key);
            }
        }
        self.dialog = Dialog::Ask {
            typed,
            passage,
            context,
        };
    }

    /// Sends the selection, the lines around it and the question to the agent.
    fn submit_ask(&mut self, passage: &str, question: &str) {
        let context = self.selection_context(passage);
        self.send_question(&context, question);
    }

    fn send_question(&mut self, context: &str, question: &str) {
        let prompt = agent::with_question(context, question);
        match self.send_ask(&prompt) {
            Ok(found) => {
                self.notice = Some(format!("sent to {}", found.command));
                agent::report_status("idle", &format!("Sent to {}", found.command));
            }
            Err(error) => {
                self.copy = Some(prompt);
                self.copy_context = None;
                self.notice = Some(error.to_string());
                agent::report_status("error", "Couldn't reach the agent");
            }
        }
    }

    /// Document, page and the lines around `fallback`, which is the selection.
    fn selection_context(&mut self, fallback: &str) -> String {
        let mut excerpts: Vec<agent::Excerpt> = self
            .selected_ranges()
            .into_iter()
            .map(|range| agent::Excerpt {
                page: self.doc.page_count.map(|_| range.page + 1),
                text: self.laid(range.page).text.iter().collect(),
                start: range.start,
                end: range.end,
            })
            .collect();
        if excerpts.is_empty() && !fallback.trim().is_empty() {
            excerpts.push(agent::Excerpt {
                page: None,
                text: fallback.to_owned(),
                start: 0,
                end: fallback.chars().count(),
            });
        }
        agent::prompt(
            &self.doc.title,
            self.options
                .docs
                .as_ref()
                .map(|guide| guide.url.as_str())
                .or(self.options.source.as_deref()),
            &excerpts,
            "",
        )
    }

    fn send_ask(&mut self, text: &str) -> Result<Agent, AgentFailed> {
        if let Some(deliver) = self.ask.as_mut() {
            return deliver(text);
        }
        agent::deliver(text)
    }

    /// Typing in the find box; enter searches from the page being read.
    fn find_key(&mut self, key: &KeyEvent, mut typed: TextBox) {
        match key.code {
            KeyCode::Esc => self.dialog = Dialog::None,
            KeyCode::Enter => {
                self.dialog = Dialog::None;
                if let Some(query) = Query::new(&typed.text()) {
                    self.seek(
                        query,
                        Direction::Forward,
                        TextPos {
                            page: self.current,
                            offset: 0,
                        },
                    );
                }
            }
            _ => {
                typed.line_key(key);
                self.dialog = Dialog::Find { typed };
            }
        }
    }

    fn topics_key(&mut self, key: KeyEvent, mut typed: TextBox, mut selected: usize) {
        use crate::popover::{self, Edit};
        let Some(guide) = &self.options.docs else {
            return;
        };
        let matches = guide.index.search(&typed.text());
        match popover::edit(
            key.code,
            key.modifiers,
            &mut typed,
            &mut selected,
            matches.len(),
        ) {
            Edit::Quit => self.dialog = Dialog::None,
            Edit::Choose => {
                if let Some(entry) = matches.get(selected) {
                    let target = entry.target.clone();
                    self.dialog = Dialog::None;
                    self.request_docs(target, None);
                } else if guide.loading() {
                    self.dialog = Dialog::Topics {
                        typed,
                        selected,
                        submitted: true,
                    };
                } else {
                    self.find_key(&key, typed);
                }
            }
            _ => {
                self.dialog = Dialog::Topics {
                    typed,
                    selected,
                    submitted: false,
                }
            }
        }
    }

    fn jump_to_topic(&mut self, jump: Jump) {
        match jump {
            Jump::Markdown(byte) => {
                let laid = self.laid(0);
                if let Some((_, index)) = laid
                    .markdown_headings
                    .iter()
                    .find(|(span, _)| span.contains(&byte))
                {
                    self.show_heading(*index);
                } else if let Some(&(offset, _)) = laid
                    .markdown_blocks
                    .iter()
                    .min_by_key(|(_, start)| start.abs_diff(byte))
                {
                    self.scroll_to_anchor(offset);
                }
            }
            Jump::Heading(tag) => {
                if let Some(number) = tag
                    .strip_prefix("page=")
                    .and_then(|n| n.parse::<usize>().ok())
                    && self.doc.page_count.is_some()
                {
                    self.go_to_page(number.saturating_sub(1).min(self.last()), false);
                    return;
                }
                let wanted = HeadingSlugs::slug(&tag);
                let mut slugs = HeadingSlugs::default();
                if let Some(heading) = self
                    .laid(self.current)
                    .headings
                    .iter()
                    .find(|h| slugs.next(&h.title) == wanted)
                {
                    self.show_heading(heading.index);
                } else {
                    self.notice = Some(format!("section {tag} not found"));
                }
            }
            Jump::Text(text) => {
                if let Some(query) = Query::new(&text) {
                    self.seek(query, Direction::Forward, TextPos { page: 0, offset: 0 });
                }
            }
        }
    }

    fn key(&mut self, key: KeyEvent, history: &mut ReaderHistory) {
        let place = (self.current, self.offset);
        self.act(key, history);
        // Scrolling away from the word being read stops the screen following it.
        if place != (self.current, self.offset) {
            self.follow = false;
        }
    }

    fn act(&mut self, key: KeyEvent, history: &mut ReaderHistory) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        // Before any dialog, which would otherwise take the keys as typing.
        if key.code == remote::WAKE {
            self.rex_command = Some(String::new());
            return;
        }
        if let Some(line) = self.rex_command.take() {
            return self.rex_key(&key, line);
        }
        if News::key(&mut self.news, key) {
            return;
        }
        if self.pending_docs.is_some() {
            let keys = self.options.keys.reader.actions(&key);
            if keys.contains(&ReaderAction::Escape) {
                self.pending_docs = None;
            } else if keys.contains(&ReaderAction::Quit) {
                self.quit = true;
            }
            return;
        }
        match self.dialog.clone() {
            Dialog::Goto { digits, page_count } => return self.goto_key(&key, digits, page_count),
            Dialog::Find { typed } => return self.find_key(&key, typed),
            Dialog::Topics {
                typed, selected, ..
            } => return self.topics_key(key, typed, selected),
            Dialog::Ask {
                typed,
                passage,
                context,
            } => {
                return self.ask_key(&key, typed, passage, context);
            }
            Dialog::Bookmarks { selected } => return self.bookmarks_key(&key, selected),
            Dialog::Voices { typed, selected } => return self.voices_key(&key, typed, selected),
            // Every key is the window's.
            Dialog::Outline => {
                self.outline_key(&key);
                return;
            }
            Dialog::Help | Dialog::Guide => {
                let closes = self
                    .options
                    .keys
                    .reader
                    .actions(&key)
                    .into_iter()
                    .any(|action| {
                        matches!(
                            action,
                            ReaderAction::Quit
                                | ReaderAction::Help
                                | ReaderAction::Guide
                                | ReaderAction::Escape
                        )
                    });
                if closes {
                    self.dialog = Dialog::None;
                }
                return;
            }
            Dialog::None => {}
        }
        self.notice = None;
        // The keys the outline doesn't take reach the reader's own bindings.
        if self.outline.is_some() && self.outline_key(&key) {
            return;
        }
        if self.tool == Tool::Move && self.arrange_key(&key) {
            return;
        }
        for action in self.options.keys.reader.actions(&key) {
            if self.perform(action, &key, history) {
                return;
            }
        }
    }

    /// Lets go of a picked stroke, puts the pen down, then lets go of a
    /// selection, then a search, then stops reading aloud, then quits.
    fn escape(&mut self) {
        if self.picked.take().is_some() {
        } else if self.tool != Tool::Select {
            self.tool = Tool::Select;
        } else if self.selection.take().is_none() {
            if self.search.take().is_some() {
                for page in self.laid.values_mut() {
                    page.matches = None;
                }
            } else if self.narrator.active() {
                self.narrator.stop();
            } else if self.translation != translate::Mode::Original {
                self.set_translation(translate::Mode::Original);
            } else {
                self.quit = true;
            }
        }
    }

    /// Does what `action` asks, and says whether it did anything. One that
    /// can't act now lets the next action bound to the same key have it.
    fn perform(
        &mut self,
        action: ReaderAction,
        key: &KeyEvent,
        history: &mut ReaderHistory,
    ) -> bool {
        let paged = self.mode == Mode::Paged;
        let pressed = key.kind == KeyEventKind::Press;
        let tool = match action {
            ReaderAction::Ask => Some(crate::Feature::Agents),
            ReaderAction::Translate => Some(crate::Feature::Translate),
            ReaderAction::ReadAloud
            | ReaderAction::Voices
            | ReaderAction::Slower
            | ReaderAction::Faster
            | ReaderAction::NextSentence
            | ReaderAction::PreviousSentence => Some(crate::Feature::Aloud),
            _ => None,
        };
        if let Some(feature) = tool
            && let Err(e) = feature.require()
        {
            self.notice = Some(e);
            return true;
        }
        if matches!(
            action,
            ReaderAction::ScrollDown
                | ReaderAction::ScrollUp
                | ReaderAction::HalfScreenDown
                | ReaderAction::HalfScreenUp
                | ReaderAction::ScreenDown
                | ReaderAction::ScreenUp
                | ReaderAction::First
                | ReaderAction::Last
        ) {
            // The place moves now, so a zoom earlier in the same frame mustn't
            // put back the place from before it.
            self.picture_position = None;
        }
        match action {
            ReaderAction::Help => self.dialog = Dialog::Help,
            ReaderAction::Guide => self.dialog = Dialog::Guide,
            ReaderAction::GoToPage => {
                if let Some(page_count) = self.doc.page_count {
                    self.dialog = Dialog::Goto {
                        digits: String::new(),
                        page_count,
                    };
                }
            }
            ReaderAction::Outline => self.toggle_outline(OutlineForm::Sidebar),
            ReaderAction::OutlineWindow => self.toggle_outline(OutlineForm::Window),
            ReaderAction::Bookmark if pressed => self.toggle_bookmark(),
            ReaderAction::Bookmarks => {
                let selected = self.bookmark_position().map_or(0, |position| {
                    self.bookmarks
                        .partition_point(|b| b.position <= position)
                        .saturating_sub(1)
                });
                self.dialog = Dialog::Bookmarks { selected };
            }
            ReaderAction::FindDocs if self.options.docs.is_some() => {
                if let Some(guide) = &mut self.options.docs {
                    guide.search();
                }
                self.dialog = Dialog::Topics {
                    typed: TextBox::default(),
                    selected: 0,
                    submitted: false,
                };
            }
            ReaderAction::Find => {
                self.dialog = Dialog::Find {
                    typed: TextBox::default(),
                }
            }
            ReaderAction::NextMatch if self.found_here().is_some() => {
                self.next_match(Direction::Forward)
            }
            ReaderAction::PreviousMatch => self.next_match(Direction::Backward),
            ReaderAction::Quit => self.quit = true,
            ReaderAction::Highlight => self.toggle_highlight(),
            ReaderAction::Ask if pressed => self.open_ask(),
            ReaderAction::ScrollDown => self.scroll_by(1),
            ReaderAction::ScrollUp => self.scroll_by(-1),
            ReaderAction::HalfScreenDown => self.scroll_by(self.screen_step() / 2),
            ReaderAction::HalfScreenUp => self.scroll_by(-(self.screen_step() / 2)),
            ReaderAction::ScreenDown => self.next_screen(paged),
            ReaderAction::ScreenUp => self.previous_screen(paged),
            ReaderAction::NextPage => self.turn(true),
            ReaderAction::PreviousPage => self.turn(false),
            ReaderAction::LinkBack => self.revisit(history, Direction::Backward),
            ReaderAction::LinkForward => self.revisit(history, Direction::Forward),
            ReaderAction::First => self.go_to_page(0, false),
            ReaderAction::Last => self.go_to_page(self.last(), !paged),
            ReaderAction::Images => self.toggle_images(),
            ReaderAction::Look => self.toggle_look(),
            ReaderAction::Translate => {
                if pressed {
                    self.next_translation();
                }
            }
            ReaderAction::Pen => self.take_tool(Tool::Pen),
            ReaderAction::Eraser => self.take_tool(Tool::Eraser),
            ReaderAction::MoveInk => self.take_tool(Tool::Move),
            ReaderAction::ReadAloud if pressed => self.read_aloud(),
            ReaderAction::StopReading if self.narrator.active() => self.narrator.stop(),
            ReaderAction::Voices => self.open_voices(),
            ReaderAction::Slower => self.change_speed(false),
            ReaderAction::Faster => self.change_speed(true),
            ReaderAction::ZoomIn if self.image_controls() => self.zoom_image(IMAGE_KEY_STEP),
            ReaderAction::ZoomOut if self.image_controls() => self.zoom_image(-IMAGE_KEY_STEP),
            ReaderAction::ZoomReset if self.image_controls() => {
                self.image_pan = 0;
                self.image_zoom = 0;
                self.terminal_zoom = 1.0;
                self.relayout_images();
                self.offset = 0;
                self.anchor = None;
            }
            ReaderAction::PanLeft if self.image_controls() => {
                self.pan_image(-i32::from(WIDTH_STEP))
            }
            ReaderAction::PanRight if self.image_controls() => {
                self.pan_image(i32::from(WIDTH_STEP))
            }
            // From the width the screen allows, so a column it narrowed answers at
            // once, and from the one asked for, so presses before the next frame add up.
            ReaderAction::Narrower => {
                let now = self.reading_width.within(self.room);
                self.reading_width =
                    ReadingWidth::Columns(now.saturating_sub(WIDTH_STEP).max(MIN_WIDTH))
            }
            ReaderAction::Wider => {
                let now = self.reading_width.within(self.room);
                self.reading_width = ReadingWidth::Columns(now.saturating_add(WIDTH_STEP))
            }
            ReaderAction::FitWidth => {
                self.reading_width = match self.reading_width {
                    ReadingWidth::Fit => ReadingWidth::Columns(self.options.max_text_width),
                    ReadingWidth::Columns(_) => ReadingWidth::Fit,
                }
            }
            ReaderAction::PreviousSentence => self.skip_sentence(Direction::Backward),
            ReaderAction::NextSentence => self.skip_sentence(Direction::Forward),
            ReaderAction::Escape => self.escape(),
            ReaderAction::Color1
            | ReaderAction::Color2
            | ReaderAction::Color3
            | ReaderAction::Color4
            | ReaderAction::Color5
            | ReaderAction::Color6 => match action.hue() {
                Some(hue) => self.pick_hue(hue),
                None => return false,
            },
            ReaderAction::Bookmark
            | ReaderAction::FindDocs
            | ReaderAction::NextMatch
            | ReaderAction::Ask
            | ReaderAction::ReadAloud
            | ReaderAction::StopReading
            | ReaderAction::ZoomIn
            | ReaderAction::ZoomOut
            | ReaderAction::ZoomReset
            | ReaderAction::PanLeft
            | ReaderAction::PanRight => return false,
        }
        true
    }

    /// Paged: finish the page on screen, then turn it.
    fn next_screen(&mut self, paged: bool) {
        if paged && self.at_bottom() {
            if self.current < self.last() {
                self.go_to_page(self.current + 1, false);
            }
        } else {
            self.scroll_by(self.screen_step());
        }
    }

    /// Scrolls by a turn of the wheel. In paged mode the wheel runs on past a
    /// page's edge: down from its end turns to the next page, up from its top
    /// to the end of the previous one.
    fn wheel(&mut self, delta: isize) {
        if self.mode == Mode::Paged {
            if delta > 0 && self.at_bottom() && self.current < self.last() {
                return self.go_to_page(self.current + 1, false);
            }
            if delta < 0 && self.offset == 0 && self.current > 0 {
                return self.go_to_page(self.current - 1, true);
            }
        }
        self.scroll_by(delta);
    }

    fn previous_screen(&mut self, paged: bool) {
        if paged && self.offset == 0 && self.current > 0 {
            self.go_to_page(self.current - 1, true);
        } else {
            self.scroll_by(-self.screen_step());
        }
    }

    /// Switches an office document between its own design and terminal text,
    /// staying on the same page.
    fn toggle_look(&mut self) {
        let Some(look) = self.shown_as.map(crate::doc::Look::other) else {
            return;
        };
        // What was being read aloud is gone from the page, as on a reload.
        if self.narrator.active() {
            self.narrator.stop();
            self.notice = Some("the page changed, so reading aloud stopped".into());
        }
        let drag = std::mem::replace(&mut self.drag, Drag::Idle);
        self.finish_ink_drag(drag);
        if look == crate::doc::Look::Original {
            self.set_translation(translate::Mode::Original);
        }
        self.shown_as = Some(look);
        self.doc.source.set_look(look);
        self.laid.clear();
        self.retain_protocols(|_| false);
        self.pixels.clear();
        self.selection = None;
        self.search = None;
        self.anchor = None;
        self.offset = 0;
    }

    fn visible_rows(&mut self) -> Vec<Option<ScreenRow>> {
        // What each row of the screen shows.
        let mut screen = Vec::with_capacity(self.view());
        let (mut page, mut row) = (self.current, self.offset);
        while screen.len() < self.view() && page < self.pages() {
            if row < self.height(page) {
                screen.push(Some(ScreenRow { page, row }));
                row += 1;
            } else if self.mode == Mode::Paged {
                break;
            } else {
                page += 1;
                row = 0;
            }
        }
        screen.resize(self.view(), None);
        screen
    }

    fn retry_visible_failures(&mut self) -> bool {
        let visible = self.visible_rows();
        let Some(translator) = &self.translator else {
            return false;
        };
        let mut retried = HashSet::new();
        let mut previous = None;
        for page in visible.iter().flatten().map(|row| row.page) {
            if previous.replace(page) == Some(page) {
                continue;
            }
            let source = self.doc.source.page(page);
            if translator.take_failure(page, &source).is_some() {
                retried.insert(page);
                translator.request(page, &source);
            }
        }
        if retried.is_empty() {
            return false;
        }
        self.refresh_translation_layout(&retried, false);
        true
    }

    fn request_visible_translations(&mut self) {
        self.translation_status = None;
        if self.translation == translate::Mode::Original {
            return;
        }
        let Some(translator) = &self.translator else {
            return;
        };
        let mut pages = HashSet::new();
        let mut errors = Vec::new();
        let (mut done, mut total) = (0, 0);
        for page in self.screen.iter().flatten().map(|row| row.page) {
            if !pages.insert(page) {
                continue;
            }
            let source = self.doc.source.page(page);
            if let Some(error) = translator.failure_message(page, &source) {
                errors.push((page + 1, error));
            } else {
                let (ready, chunks) = translator.request(page, &source);
                done += ready;
                total += chunks;
            }
        }
        self.translation_status = match errors.as_slice() {
            [] => (done < total).then(|| format!("translating {done}/{total}…")),
            [(page, error)] => Some(format!("Translation failed on page {page} · {error}")),
            errors => {
                let failed = errors
                    .iter()
                    .map(|(page, _)| page.to_string())
                    .collect::<Vec<_>>();
                let details = errors
                    .iter()
                    .map(|(page, error)| format!("{page}: {error}"))
                    .collect::<Vec<_>>();
                Some(format!(
                    "Translation failed on pages {} · {}",
                    failed.join(", "),
                    details.join(" · ")
                ))
            }
        };
    }

    /// Goes round original, translated and both, staying on the same page.
    fn next_translation(&mut self) {
        let Some(translator) = &self.translator else {
            self.notice = Some("run `leaf config translate` to set up translation".into());
            return;
        };
        if !self.options.translate_noted {
            if !self.translation_notice_drawn {
                self.translation_notice = Some(translator.destination().escape_debug().to_string());
                return;
            }
            self.options.translate_noted = true;
            (self.options.on_translate_noted)();
        }
        self.translation_notice = None;
        if self.shown_as == Some(crate::doc::Look::Original) {
            self.toggle_look();
        }
        if self.translation != translate::Mode::Original && self.retry_visible_failures() {
            return;
        }
        let next = self.translation.next();
        self.set_translation(next);
        if next != translate::Mode::Original {
            self.retry_visible_failures();
        }
    }

    fn set_translation(&mut self, mode: translate::Mode) {
        if self.translation == mode {
            return;
        }
        let reading = self.narrator.active();
        self.narrator.reset_position();
        self.pending_narration = None;
        if reading {
            self.notice = Some("the page changed, so reading aloud stopped".into());
        }
        let drag = std::mem::replace(&mut self.drag, Drag::Idle);
        self.finish_ink_drag(drag);
        let place = self.note_place();
        self.translation = mode;
        if mode == translate::Mode::Original {
            if let Some(translator) = &self.translator {
                translator.cancel();
            }
        } else {
            self.tool = Tool::Select;
            self.picked = None;
        }
        self.laid.clear();
        self.retain_protocols(|_| false);
        self.selection = None;
        self.search = None;
        self.anchor = None;
        if let Some(place) = place {
            self.restore_place(place);
        }
    }

    /// Records the blocks from the top edge down, before their page reflows.
    fn note_place(&self) -> Option<Place> {
        if self.width == 0 {
            return None;
        }
        let page = self.laid.get(&self.current)?;
        let prefix = self.prefix(self.current) as isize;
        let (top, view) = (self.offset as isize, self.view() as isize);
        let (mut shown, mut above) = (Vec::new(), None);
        for (id, text, row) in page.blocks() {
            let row = row as isize + prefix;
            let screen = row - top;
            if screen < 0 {
                above = Some((id, text, screen));
            } else if screen < view {
                shown.push((id, text, screen));
            }
        }
        shown.extend(above);
        Some(Place {
            blocks: shown
                .into_iter()
                .map(|(id, text, screen)| (id, text.to_vec(), screen))
                .collect(),
            offset: self.offset,
            rows: page.laid.rows.len().max(1),
        })
    }

    fn restore_place(&mut self, place: Place) {
        self.laid(self.current);
        self.offset = place.offset_in(&self.laid[&self.current], self.prefix(self.current));
    }

    /// Highlights and ink are placed in the original's text, so while a
    /// translation is shown they are hidden and can't be added.
    fn marks_hidden(&mut self) -> bool {
        let hidden = self.translation != translate::Mode::Original;
        if hidden {
            self.notice = Some("highlights and ink go on the original; press w to show it".into());
        }
        hidden
    }

    fn toggle_images(&mut self) {
        self.image_mode = match self.image_mode {
            ImageMode::Color => ImageMode::Mono,
            ImageMode::Mono => ImageMode::Color,
        };
        (self.options.on_image_mode)(self.image_mode);
    }

    fn image_controls(&self) -> bool {
        self.doc.source.is_picture() || self.shown_as == Some(crate::doc::Look::Original)
    }

    fn cell_pixels(window: &WindowSize) -> Option<(u16, u16)> {
        Some((
            window
                .width
                .checked_div(window.columns)
                .filter(|&n| n > 0)?,
            window.height.checked_div(window.rows).filter(|&n| n > 0)?,
        ))
    }

    /// A cell's size in pixels, as the terminal last reported it. The size
    /// asked for at startup goes stale: a pane that has just opened answers
    /// with a placeholder until its window lays it out, and figures drawn
    /// for that size reach the screen stretched and soft.
    fn image_cell(&self) -> (u16, u16) {
        match self.image_window.as_ref().and_then(Self::cell_pixels) {
            Some(cell) => cell,
            None => {
                let font = self.picker.font_size();
                (font.width, font.height)
            }
        }
    }

    fn observe_image_window(&mut self, window: WindowSize) {
        if self.kitty.is_none() {
            return;
        }
        let Some(cell) = Self::cell_pixels(&window) else {
            return;
        };
        if self.image_cell() != cell {
            // Rex's Cmd zoom changes the grid while the pane stays the same
            // size in pixels, give or take one cell of rounding at each edge.
            if self.image_controls()
                && let Some(previous) = self.image_window.as_ref()
                && let Some(old_cell) = Self::cell_pixels(previous)
                && window.width.abs_diff(previous.width) <= cell.0.max(old_cell.0).saturating_mul(2)
                && window.height.abs_diff(previous.height)
                    <= cell.1.max(old_cell.1).saturating_mul(2)
            {
                self.terminal_zoom *= f64::from(cell.1) / f64::from(old_cell.1);
                self.terminal_zoom = self.terminal_zoom.clamp(0.25, 6.0);
            }
            self.hold_image_anchor();
            self.relayout_images();
        }
        self.image_window = Some(window);
    }

    fn zoom_image(&mut self, delta: i32) {
        let step = (self.image_zoom + delta).clamp(-6 * IMAGE_KEY_STEP, 8 * IMAGE_KEY_STEP);
        if step != self.image_zoom {
            self.image_zoom = step;
            self.relayout_images();
        }
    }

    fn relayout_images(&mut self) {
        self.hold_picture_position();
        self.laid.clear();
        self.retain_protocols(|_| false);
        self.pixels.clear();
    }

    fn picture_position(&self) -> Option<PicturePosition> {
        if !self.doc.source.is_picture() {
            return None;
        }
        let figure = self.laid.get(&0)?.laid.figures.first()?;
        let top = figure.top + self.prefix(0);
        (self.offset > top).then_some(PicturePosition {
            offset: self.offset,
            top,
            rows: figure.rows,
        })
    }

    fn hold_picture_position(&mut self) {
        if self.picture_position.is_none() {
            self.picture_position = self.picture_position();
        }
    }

    fn restore_picture_position(&mut self, position: PicturePosition) {
        let laid = self.laid(0);
        if let Some(figure) = laid.figures.first() {
            let relative = (position.offset - position.top) * usize::from(figure.rows)
                / usize::from(position.rows);
            self.offset = figure.top + self.prefix(0) + relative;
        }
    }

    fn pan_image(&mut self, delta: i32) {
        let width = self.width;
        let page = self.reading();
        let layout = self.laid(page);
        let overflow = layout
            .figures
            .iter()
            .map(|f| f.cols)
            .max()
            .unwrap_or(0)
            .saturating_sub(width);
        let left = i32::from(overflow / 2);
        let right = i32::from(overflow) - left;
        self.image_pan = (self.image_pan.clamp(-left, right) + delta).clamp(-left, right);
    }

    /// The link drawn in the screen cell at `x`, `y`, if any. Unlike `hit`,
    /// only a cell the link's own text covers counts.
    fn link_under(&mut self, x: u16, y: u16) -> Option<render::Link> {
        let row = y.checked_sub(self.column.y)?;
        let slot = (*self.screen.get(row as usize)?)?;
        let laid = self.laid(slot.page);
        let index = slot.row.checked_sub(self.prefix(slot.page))?;
        let row = laid.rows.get(index)?;
        let col = x.checked_sub(self.column.x)?;
        if let Some(line) = laid.font_rows.get(&index) {
            let cell = f32::from(self.font_cell.0);
            let start = f32::from(col) * cell;
            return line
                .offsets_in(start..start + cell)
                .into_iter()
                .find_map(|offset| laid.link_at(offset))
                .cloned();
        }
        for seg in &row.segs {
            let Some(offset) = seg.offset else { continue };
            let mut sx = seg.x;
            for (n, c) in seg.text.chars().enumerate() {
                let w = char_width(c).max(1);
                if (sx..sx + w).contains(&col) {
                    return laid.link_at(offset + n).cloned();
                }
                sx += w;
            }
        }
        None
    }

    fn figure_link_under(&mut self, x: u16, y: u16) -> Option<render::Link> {
        let col = x.checked_sub(self.column.x)?;
        let row = y.checked_sub(self.column.y)?;
        let slot = (*self.screen.get(row as usize)?)?;
        let row = slot.row.checked_sub(self.prefix(slot.page))?;
        self.laid(slot.page)
            .figures
            .iter()
            .find(|figure| {
                (figure.top..figure.top + figure.rows as usize).contains(&row)
                    && (figure.x..figure.x + figure.cols).contains(&col)
            })?
            .link
            .clone()
    }

    fn request_docs(&mut self, target: Target, direction: Option<Direction>) {
        self.pending_docs = Some(PendingDocs {
            fetched: docs::Fetched::request(target),
            direction,
        });
    }

    fn receive_docs(&mut self, history: &mut ReaderHistory) -> bool {
        let Some(guide) = &mut self.options.docs else {
            return false;
        };
        let updated = guide.receive();
        let Some(request) = &self.pending_docs else {
            if updated
                && let Dialog::Topics {
                    ref typed,
                    selected,
                    submitted: true,
                } = self.dialog
            {
                self.topics_key(KeyCode::Enter.into(), typed.clone(), selected);
            }
            return updated;
        };
        let direction = request.direction;
        let result = match request.fetched.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return updated,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending_docs = None;
                self.notice = Some("couldn't load the page, try again".into());
                return true;
            }
        };
        self.pending_docs = None;
        let url = guide.url.clone();
        let doc = match result.and_then(|page| page.open(guide)) {
            Ok(doc) => doc,
            Err(error) => {
                self.notice = Some(error.to_string());
                return true;
            }
        };
        let origin = (url, self.viewport());
        let viewport = match direction {
            None => {
                ReaderHistory::push(&mut history.docs_back, origin);
                history.docs_forward.clear();
                None
            }
            Some(Direction::Backward) => {
                ReaderHistory::push(&mut history.docs_forward, origin);
                history.docs_back.pop_back().map(|(_, view)| view)
            }
            Some(Direction::Forward) => {
                ReaderHistory::push(&mut history.docs_back, origin);
                history.docs_forward.pop_back().map(|(_, view)| view)
            }
        };
        if let Some(guide) = self.options.docs.take() {
            self.go = Some(Go::Docs {
                page: Box::new(docs::Page { doc, guide }),
                viewport,
            });
            self.quit = true;
        }
        true
    }

    /// Opens a web link in the browser or loads a local link in the reader.
    fn follow_link(&mut self, link: &render::Link, history: &mut ReaderHistory) {
        if let Some(guide) = &self.options.docs
            && let render::Link::Url(href) = link
            && let Some(url) = guide.link(href)
        {
            self.request_docs(Target::Web(url), None);
            return;
        }
        let doc = self
            .options
            .picture_path
            .as_deref()
            .filter(|path| path.is_file());
        match follow::resolve(link, doc) {
            Ok(Follow::Web(url)) => {
                self.notice = Some(match (self.open_url)(&url) {
                    Ok(()) => format!("opened {url}"),
                    Err(e) => format!("couldn't open {url} ({e})"),
                });
            }
            Ok(Follow::Open(path)) => match crate::load_file(&path) {
                Ok(doc) => {
                    if let Some(origin) = self.reading_location() {
                        ReaderHistory::push(&mut history.back, origin);
                    }
                    history.forward.clear();
                    self.go = Some(Go::Open {
                        path,
                        doc,
                        viewport: None,
                        notice: None,
                    });
                    self.quit = true;
                }
                Err(why) => self.notice = Some(why),
            },
            Err(why) => self.notice = Some(why),
        }
    }

    fn revisit(&mut self, history: &mut ReaderHistory, direction: Direction) {
        if self.options.docs.is_some() {
            let stack = match direction {
                Direction::Backward => &history.docs_back,
                Direction::Forward => &history.docs_forward,
            };
            if let Some((url, _)) = stack.back() {
                self.request_docs(Target::Web(url.clone()), Some(direction));
            }
            return;
        }
        let (from, to) = match direction {
            Direction::Backward => (&mut history.back, &mut history.forward),
            Direction::Forward => (&mut history.forward, &mut history.back),
        };
        while let Some(location) = from.pop_back() {
            let path = &location.path;
            let doc = match path.is_file().then(|| crate::load_file(path)) {
                Some(Ok(doc)) => doc,
                Some(Err(why))
                    if crate::OFFICE_LOADER.get().is_none()
                        && crate::builtin::file(path) == crate::Feature::Office =>
                {
                    self.notice = Some(why);
                    from.push_back(location);
                    return;
                }
                _ => {
                    self.notice = Some("skipped unavailable file in history".into());
                    continue;
                }
            };
            if let Some(origin) = self.reading_location() {
                ReaderHistory::push(to, origin);
            }
            self.go = Some(Go::Open {
                path: location.path,
                doc,
                viewport: Some(location.viewport),
                notice: self.notice.take(),
            });
            self.quit = true;
            break;
        }
    }

    /// Where in the text a screen cell falls: the character under it, or
    /// the nearest edge of the text on its row.
    fn hit(&mut self, x: u16, y: u16) -> Option<TextPos> {
        let y = y.clamp(self.column.y, self.column.bottom().saturating_sub(1));
        let slot = (*self.screen.get((y - self.column.y) as usize)?)?;
        let laid = self.laid(slot.page);
        let prefix = self.prefix(slot.page);
        let col = x.saturating_sub(self.column.x);
        let text_rows = laid
            .rows
            .iter()
            .enumerate()
            .skip(slot.row.saturating_sub(prefix));
        for (i, row) in text_rows {
            if let Some(line) = laid.font_rows.get(&i) {
                let offset = if i + prefix != slot.row {
                    row.segs.iter().find_map(|seg| seg.offset)
                } else {
                    let pixel = (f32::from(col) + 0.5) * f32::from(self.font_cell.0);
                    line.offset_at(pixel, true)
                };
                if let Some(offset) = offset {
                    return Some(TextPos {
                        page: slot.page,
                        offset,
                    });
                }
                continue;
            }
            let segs: Vec<&render::Seg> = row.segs.iter().filter(|s| s.offset.is_some()).collect();
            let (Some(first), Some(last)) = (segs.first(), segs.last()) else {
                continue;
            };
            // A row below the one pointed at: its start.
            if i + prefix != slot.row || col < first.x {
                return first.offset.map(|offset| TextPos {
                    page: slot.page,
                    offset,
                });
            }
            for seg in &segs {
                let mut sx = seg.x;
                for (n, c) in seg.text.chars().enumerate() {
                    let w = char_width(c).max(1);
                    if col < sx + w {
                        return seg.offset.map(|o| TextPos {
                            page: slot.page,
                            offset: o + n,
                        });
                    }
                    sx += w;
                }
            }
            return last.offset.map(|o| TextPos {
                page: slot.page,
                offset: o + last.text.chars().count(),
            });
        }
        Some(TextPos {
            page: slot.page,
            offset: laid.text.len(),
        })
    }

    fn mouse(&mut self, mouse: MouseEvent, history: &mut ReaderHistory) {
        if News::mouse(&mut self.news, mouse) || self.overlaying() || self.pending_docs.is_some() {
            return;
        }
        let beside = self.beside;
        if let Some(open) = self.outline.as_mut() {
            let (taken, width) = open.edge_mouse(mouse.kind, mouse.column, beside);
            if let Some(width) = width {
                self.outline_columns = width;
            }
            if taken {
                return;
            }
        }
        // A click or a scroll on the sidebar moves the outline; a release is let
        // through, so a drag begun in the text still ends.
        if self.form() == Some(OutlineForm::Sidebar)
            && mouse.column < self.beside
            && mouse.row < self.view_height
        {
            let rows = self.view_height.saturating_sub(2);
            let (taken, node) = self
                .outline
                .as_mut()
                .map(|open| open.panel_mouse(mouse.kind, mouse.row, rows))
                .unwrap_or((false, None));
            if let Some(node) = node {
                let place = (self.current, self.offset);
                self.outline_go(node);
                if place != (self.current, self.offset) {
                    self.follow = false;
                }
                // The next queued event must not step from the stale selection.
                if let Some(open) = self.outline.as_mut() {
                    open.follows(Some(node));
                }
            }
            if taken {
                return;
            }
        }
        // A release is let through, so a drag begun in the text still ends.
        if self.form() == Some(OutlineForm::Sidebar)
            && mouse.column < self.beside
            && mouse.row < self.view_height
            && !matches!(mouse.kind, MouseEventKind::Up(_))
        {
            return;
        }
        let (x, y) = (mouse.column, mouse.row);
        match (mouse.kind, self.tool) {
            (MouseEventKind::Down(MouseButton::Left), Tool::Select)
                if self.doc.source.is_picture()
                    && (self.image_zoom > 0 || self.terminal_zoom > 1.0)
                    && self.column.contains((x, y).into()) =>
            {
                self.selection = None;
                self.drag = Drag::Panning { x, y };
            }
            (MouseEventKind::Down(MouseButton::Left), Tool::Select) => {
                if let Some(link) = self.figure_link_under(x, y) {
                    self.selection = None;
                    self.drag = Drag::FollowingFigure(link);
                    return;
                }
                self.selection = self.hit(x, y).map(|at| Selection {
                    anchor: at,
                    head: at,
                });
                if self.selection.is_some() {
                    self.drag = Drag::Selecting;
                }
            }
            (MouseEventKind::Down(MouseButton::Left), Tool::Pen) => {
                self.selection = None;
                if let Some(at) = self.hit(x, y)
                    && let Some(point) = self.point_from(at.page, at.offset, x, y)
                {
                    let serial = self.next_serial;
                    self.next_serial += 1;
                    self.drag = Drag::Inking(Inked {
                        serial,
                        stroke: Stroke::begin(at.page, at.offset, self.hue, point),
                    });
                }
            }
            (MouseEventKind::Down(MouseButton::Left), Tool::Eraser) => {
                self.selection = None;
                let erased = self.erase_at(x, y);
                self.drag = Drag::Erasing { erased };
            }
            (MouseEventKind::Down(MouseButton::Left), Tool::Move) => {
                self.selection = None;
                self.take_hold(x, y);
            }
            (MouseEventKind::Drag(MouseButton::Left), _) => match &self.drag {
                Drag::Idle => {}
                Drag::FollowingFigure(_) => self.drag = Drag::Idle,
                Drag::Panning {
                    x: last_x,
                    y: last_y,
                } => {
                    let dx = i32::from(*last_x) - i32::from(x);
                    let dy = *last_y as isize - y as isize;
                    self.pan_image(dx);
                    self.picture_position = None;
                    self.offset = self.offset.saturating_add_signed(dy).min(self.max_offset());
                    self.drag = Drag::Panning { x, y };
                }
                Drag::Selecting => {
                    if let (Some(selection), Some(head)) = (self.selection, self.hit(x, y)) {
                        self.selection = Some(Selection { head, ..selection });
                    }
                }
                Drag::Inking(inked) => {
                    let (page, anchor) = (inked.stroke.page, inked.stroke.anchor);
                    if let Some(point) = self.point_from(page, anchor, x, y)
                        && let Drag::Inking(inked) = &mut self.drag
                    {
                        inked.stroke.extend(point);
                    }
                }
                Drag::Erasing { erased } => {
                    let erased = *erased;
                    let now = self.erase_at(x, y);
                    self.drag = Drag::Erasing {
                        erased: erased || now,
                    };
                }
                Drag::Moving { from, original } => {
                    let (from, mut stroke) = (*from, original.clone());
                    stroke.shift(x as f32 - from.0 as f32, y as f32 - from.1 as f32);
                    self.replace_picked(stroke);
                }
                Drag::Resizing { corner, original } => {
                    let (corner, original) = (*corner, original.clone());
                    if let Some(p) = self.point_from(original.page, original.anchor, x, y) {
                        let to = original.extent().dragged(corner, handle_to_ink(corner, p));
                        self.replace_picked(original.fitted(to));
                    }
                }
            },
            (MouseEventKind::Up(MouseButton::Left), _) => {
                match std::mem::replace(&mut self.drag, Drag::Idle) {
                    Drag::Idle | Drag::Panning { .. } | Drag::Erasing { erased: false } => {}
                    Drag::FollowingFigure(link) => {
                        if self.figure_link_under(x, y).as_ref() == Some(&link) {
                            self.follow_link(&link, history);
                        }
                    }
                    Drag::Selecting => {
                        let text = self.selected_text();
                        if text.is_empty() {
                            self.selection = None;
                            // A click, not a drag: follow the link under it.
                            if let Some(link) = self.link_under(x, y) {
                                self.follow_link(&link, history);
                            }
                        } else {
                            // Taking over the mouse turns off the terminal's own selection, so copy here.
                            self.copy_context = (self.agents_enabled
                                && self.translation == translate::Mode::Original)
                                .then(|| self.selection_context(&text));
                            self.notice = Some(match text.chars().count() {
                                1 => "copied 1 character".to_owned(),
                                n => format!("copied {n} characters"),
                            });
                            self.copy = Some(text);
                        }
                    }
                    drag => self.finish_ink_drag(drag),
                }
            }
            (MouseEventKind::ScrollUp | MouseEventKind::ScrollDown, Tool::Select)
                if self.doc.source.is_picture()
                    && mouse.modifiers.is_empty()
                    && self.column.contains((x, y).into()) =>
            {
                self.zoom_image(if mouse.kind == MouseEventKind::ScrollUp {
                    1
                } else {
                    -1
                });
            }
            (MouseEventKind::ScrollDown, _) => {
                self.follow = false;
                self.wheel(WHEEL_STEP)
            }
            (MouseEventKind::ScrollUp, _) => {
                self.follow = false;
                self.wheel(-WHEEL_STEP)
            }
            _ => {}
        }
    }

    fn finish_ink_drag(&mut self, drag: Drag) {
        match drag {
            Drag::Inking(inked) => {
                let font = self.picker.font_size();
                let stroke = inked.stroke.tidied((font.width, font.height));
                // A tidied stroke is drawn afresh, not from the images of it being drawn.
                let serial = if stroke.trace == Trace::Shape {
                    self.next_serial += 1;
                    self.next_serial - 1
                } else {
                    inked.serial
                };
                self.strokes.push(Inked { serial, stroke });
                self.report_strokes();
            }
            Drag::Erasing { erased: true } => self.report_strokes(),
            Drag::Moving { original, .. } | Drag::Resizing { original, .. } => {
                if self.picked_stroke() != Some(&original) {
                    self.reanchor_picked();
                    self.report_strokes();
                }
            }
            _ => {}
        }
    }

    /// The screen cell a page's character `anchor` is drawn in, if the page is on screen.
    fn anchor_cell(&mut self, page: usize, anchor: usize) -> Option<(i32, i32)> {
        let (y, slot) = self
            .screen
            .iter()
            .enumerate()
            .find_map(|(y, s)| s.filter(|s| s.page == page).map(|s| (y, s)))?;
        let top = self.column.y as i32 + y as i32 - slot.row as i32;
        let (row, col) = self.laid(page).locate(anchor);
        Some((
            self.column.x as i32 + col as i32,
            top + (self.prefix(page) + row) as i32,
        ))
    }

    /// The middle of screen cell `x`, `y`, measured from a page's character `anchor`.
    fn point_from(&mut self, page: usize, anchor: usize, x: u16, y: u16) -> Option<Point> {
        let (ox, oy) = self.anchor_cell(page, anchor)?;
        Some(Point {
            x: x as f32 + 0.5 - ox as f32,
            y: y as f32 + 0.5 - oy as f32,
        })
    }

    /// Rubs out every stroke on screen passing through cell `x`, `y`; says whether any went.
    fn erase_at(&mut self, x: u16, y: u16) -> bool {
        let pins: Vec<(usize, usize)> = self
            .strokes
            .iter()
            .map(|i| (i.stroke.page, i.stroke.anchor))
            .collect();
        let points: Vec<Option<Point>> = pins
            .into_iter()
            .map(|(page, anchor)| self.point_from(page, anchor, x, y))
            .collect();
        let before = self.strokes.len();
        let mut points = points.into_iter();
        self.strokes.retain(|inked| {
            !points
                .next()
                .flatten()
                .is_some_and(|p| inked.stroke.near(p, ERASER_REACH))
        });
        self.strokes.len() != before
    }

    fn picked_index(&self) -> Option<usize> {
        let serial = self.picked?;
        self.strokes.iter().position(|i| i.serial == serial)
    }

    fn picked_stroke(&self) -> Option<&Stroke> {
        self.picked_index().map(|i| &self.strokes[i].stroke)
    }

    /// Puts `stroke` in place of the picked one, under a new serial so it's drawn afresh.
    fn replace_picked(&mut self, stroke: Stroke) {
        let Some(i) = self.picked_index() else {
            return;
        };
        let serial = self.next_serial;
        self.next_serial += 1;
        self.strokes[i] = Inked { serial, stroke };
        self.picked = Some(serial);
    }

    /// With the move tool: a corner handle or the inside of the picked
    /// stroke's frame takes hold of it; otherwise the topmost stroke under
    /// the mouse is picked, ready to carry, or nothing is.
    fn take_hold(&mut self, x: u16, y: u16) {
        if let Some(stroke) = self.picked_stroke().cloned()
            && let Some(p) = self.point_from(stroke.page, stroke.anchor, x, y)
        {
            let frame = stroke.extent().padded(FRAME_PAD);
            let handle = Corner::ALL.into_iter().find(|&c| {
                let h = frame.corner(c);
                (p.x - h.x).abs() <= 1.0 && (p.y - h.y).abs() <= 0.75
            });
            if let Some(corner) = handle {
                self.drag = Drag::Resizing {
                    corner,
                    original: stroke,
                };
                return;
            }
            if frame.padded(Point { x: 0.5, y: 0.5 }).contains(p) {
                self.drag = Drag::Moving {
                    from: (x, y),
                    original: stroke,
                };
                return;
            }
        }
        self.picked = None;
        for i in (0..self.strokes.len()).rev() {
            let (page, anchor) = (self.strokes[i].stroke.page, self.strokes[i].stroke.anchor);
            if let Some(p) = self.point_from(page, anchor, x, y)
                && self.strokes[i].stroke.near(p, PICK_REACH)
            {
                self.picked = Some(self.strokes[i].serial);
                self.drag = Drag::Moving {
                    from: (x, y),
                    original: self.strokes[i].stroke.clone(),
                };
                return;
            }
        }
    }

    /// Pins the picked stroke to the word now under its first point, so a
    /// stroke carried to another paragraph moves with that one when text reflows.
    fn reanchor_picked(&mut self) {
        let Some(i) = self.picked_index() else {
            return;
        };
        let stroke = self.strokes[i].stroke.clone();
        let Some((ox, oy)) = self.anchor_cell(stroke.page, stroke.anchor) else {
            return;
        };
        let (sx, sy) = (
            ox as f32 + stroke.points[0].x,
            oy as f32 + stroke.points[0].y,
        );
        if sx < 0.0 || sy < 0.0 || sx > u16::MAX as f32 || sy > u16::MAX as f32 {
            return;
        }
        let Some(at) = self.hit(sx as u16, sy as u16) else {
            return;
        };
        let Some((nx, ny)) = self.anchor_cell(at.page, at.offset) else {
            return;
        };
        let mut moved = stroke;
        moved.shift((ox - nx) as f32, (oy - ny) as f32);
        moved.page = at.page;
        moved.anchor = at.offset;
        self.strokes[i].stroke = moved;
    }

    /// Keys for the picked stroke: arrows or `hjkl` nudge it a cell, `+`
    /// and `-` resize it, a number recolors it, and `x` deletes it. Says
    /// whether the key was one of them.
    fn arrange_key(&mut self, key: &KeyEvent) -> bool {
        let Some(stroke) = self.picked_stroke().cloned() else {
            return false;
        };
        let ink = self.options.keys.ink.actions(key).first().copied();
        let hue = self
            .options
            .keys
            .reader
            .actions(key)
            .into_iter()
            .find_map(ReaderAction::hue);
        let nudge = |dx: f32, dy: f32| {
            let mut moved = stroke.clone();
            moved.shift(dx, dy);
            moved
        };
        let changed = match (ink, hue) {
            (Some(InkAction::Left), _) => nudge(-1.0, 0.0),
            (Some(InkAction::Right), _) => nudge(1.0, 0.0),
            (Some(InkAction::Up), _) => nudge(0.0, -1.0),
            (Some(InkAction::Down), _) => nudge(0.0, 1.0),
            (Some(InkAction::Grow), _) => stroke.fitted(stroke.extent().scaled(GROW)),
            (Some(InkAction::Shrink), _) => stroke.fitted(stroke.extent().scaled(1.0 / GROW)),
            (Some(InkAction::Delete), _) => {
                if let Some(i) = self.picked_index() {
                    self.strokes.remove(i);
                }
                self.picked = None;
                self.report_strokes();
                return true;
            }
            (None, Some(hue)) => {
                self.hue = hue;
                Stroke { hue, ..stroke }
            }
            (None, None) => return false,
        };
        self.replace_picked(changed);
        self.reanchor_picked();
        self.report_strokes();
        true
    }

    fn report_strokes(&mut self) {
        let strokes: Vec<Stroke> = self.strokes.iter().map(|i| i.stroke.clone()).collect();
        (self.options.on_strokes)(&strokes);
    }

    /// Why ink can't be drawn here, when it can't.
    fn no_ink(&self) -> Option<&'static str> {
        match (&self.kitty, self.picker.tmux_detected()) {
            (Some(_), _) => None,
            (None, true) => Some("drawing needs Kitty graphics, which leaf can't use inside tmux"),
            (None, false) => Some(
                "drawing needs Kitty graphics, which this terminal doesn't have; try Kitty, Ghostty or WezTerm",
            ),
        }
    }

    /// Takes up `tool`, or says why ink can't be drawn.
    fn take_tool(&mut self, tool: Tool) {
        if let Some(reason) = self.no_ink() {
            self.notice = Some(reason.to_owned());
            return;
        }
        if self.marks_hidden() {
            return;
        }
        self.selection = None;
        self.picked = None;
        self.tool = tool;
    }

    /// Draws the part of each stroke on screen, and the one being drawn.
    fn draw_strokes(&mut self, area: Rect) {
        if self.kitty.is_none() {
            return;
        }
        let pages: HashSet<usize> = self.screen.iter().flatten().map(|s| s.page).collect();
        let live = match &self.drag {
            Drag::Inking(inked) => Some(inked),
            _ => None,
        };
        let pins: HashSet<(usize, usize)> = self
            .strokes
            .iter()
            .chain(live)
            .map(|i| (i.stroke.page, i.stroke.anchor))
            .filter(|(page, _)| pages.contains(page))
            .collect();
        let origins: HashMap<(usize, usize), (i32, i32)> = pins
            .into_iter()
            .filter_map(|pin| Some((pin, self.anchor_cell(pin.0, pin.1)?)))
            .collect();
        let font = self.picker.font_size();
        let view = Cells {
            left: area.x as i32,
            top: self.column.y as i32,
            cols: area.width,
            rows: self.view_height,
        };
        let Some(kitty) = &mut self.kitty else {
            return;
        };
        let live = match &self.drag {
            Drag::Inking(inked) => Some(inked),
            _ => None,
        };
        let mut used = HashSet::new();
        let strokes = match self.translation {
            translate::Mode::Original => &self.strokes[..],
            _ => &[],
        };
        for inked in strokes.iter().chain(live) {
            let stroke = &inked.stroke;
            let Some(&(ox, oy)) = origins.get(&(stroke.page, stroke.anchor)) else {
                continue;
            };
            let Some(visible) = stroke.bounds().shift(ox, oy).intersect(view) else {
                continue;
            };
            let key = InkKey {
                serial: inked.serial,
                points: stroke.points.len(),
                clip: visible.shift(-ox, -oy),
                frame: false,
            };
            let image = match self.ink_drawn.get(&key) {
                Some(image) => *image,
                None => {
                    let Some(image) =
                        stroke
                            .paint(key.clip, (font.width, font.height))
                            .and_then(|pixels| {
                                kitty.upload(&pixels, visible.cols, visible.rows, INK_LAYER)
                            })
                    else {
                        continue;
                    };
                    self.ink_drawn.insert(key, image);
                    image
                }
            };
            let rect = Rect {
                x: visible.left as u16,
                y: visible.top as u16,
                width: visible.cols,
                height: visible.rows,
            };
            self.placements.push((image, rect));
            used.insert(key);
        }
        // The picked stroke's frame, with a handle at each corner.
        let picked = self
            .picked
            .and_then(|serial| self.strokes.iter().find(|i| i.serial == serial));
        if let Some(inked) = picked
            && let Some(&(ox, oy)) = origins.get(&(inked.stroke.page, inked.stroke.anchor))
            && let Some(visible) = inked.stroke.frame_bounds().shift(ox, oy).intersect(view)
        {
            let key = InkKey {
                serial: inked.serial,
                points: inked.stroke.points.len(),
                clip: visible.shift(-ox, -oy),
                frame: true,
            };
            let image = match self.ink_drawn.get(&key) {
                Some(image) => Some(*image),
                None => {
                    stroke::paint_frame(inked.stroke.extent(), key.clip, (font.width, font.height))
                        .and_then(|pixels| {
                            kitty.upload(&pixels, visible.cols, visible.rows, FRAME_LAYER)
                        })
                        .inspect(|image| {
                            self.ink_drawn.insert(key, *image);
                        })
                }
            };
            if let Some(image) = image {
                let rect = Rect {
                    x: visible.left as u16,
                    y: visible.top as u16,
                    width: visible.cols,
                    height: visible.rows,
                };
                self.placements.push((image, rect));
                used.insert(key);
            }
        }
        self.ink_drawn.retain(|key, image| {
            let kept = used.contains(key);
            if !kept {
                kitty.free(*image);
            }
            kept
        });
    }

    /// The selection as ranges of page text, one per page it spans.
    fn selected_ranges(&mut self) -> Vec<Highlight> {
        let Some((start, end)) = self.selection.map(Selection::range) else {
            return Vec::new();
        };
        let mut ranges = Vec::new();
        for page in start.page..=end.page {
            let laid = self.laid(page);
            let text = &laid.text;
            let from = if page == start.page { start.offset } else { 0 }.min(text.len());
            let to = if page == end.page {
                end.offset
            } else {
                text.len()
            }
            .min(text.len());
            if from < to {
                let slice: String = text[from..to].iter().collect();
                ranges.push(Highlight {
                    page,
                    start: from,
                    end: to,
                    text: slice.trim_end_matches('\n').to_owned(),
                    hue: self.hue,
                });
            }
        }
        ranges
    }

    fn selected_text(&mut self) -> String {
        self.selected_ranges()
            .into_iter()
            .map(|r| r.text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Highlights the selection, or clears highlights it touches.
    fn toggle_highlight(&mut self) {
        if self.selection.is_none() || self.marks_hidden() {
            return;
        }
        let ranges = highlight::merge(self.selected_ranges());
        self.highlights = highlight::toggle(&self.highlights, &ranges);
        self.selection = None;
        (self.options.on_highlights)(&self.highlights);
    }

    /// Makes `hue` the color of new highlights and ink. A selection is
    /// painted in it straight away: the highlights it touches change
    /// color, or it becomes one.
    fn pick_hue(&mut self, hue: Hue) {
        self.hue = hue;
        self.notice = Some(format!("{} picked", hue.name()));
        if self.selection.is_none() || self.marks_hidden() {
            return;
        }
        let ranges = highlight::merge(self.selected_ranges());
        self.highlights = highlight::paint(&self.highlights, &ranges, hue);
        self.selection = None;
        (self.options.on_highlights)(&self.highlights);
    }

    fn event_loop(
        &mut self,
        history: &mut ReaderHistory,
        mut present: impl FnMut(&mut Self) -> io::Result<()>,
        mut receive: impl FnMut() -> Option<Result<Command, String>>,
    ) -> io::Result<()> {
        // Set when the loop woke only to follow the narration.
        let mut quiet = false;
        loop {
            let reloaded = self.reload();
            if self.receive_docs(history) {
                quiet = false;
            }
            if self.receive_layout_updates() || reloaded {
                quiet = false;
            }
            self.advance_search(SEARCH_SLICE);
            let narrated = self.narrate();
            // Listening counts as reading.
            if narrated {
                self.clock.touch();
            }
            // Following the terminal's theme reads its reply from stdin, so it's
            // asked only after a wait that no key broke.
            let markdown_colors = self.markdown_colors();
            let font = self.look.reader_font().map(str::to_owned);
            let font_rev = self.look.reader_font_rev();
            let colors = self.look.colors();
            if self.look.refresh(quiet && !event::poll(Duration::ZERO)?) {
                self.sync_reader_font(font.as_deref(), font_rev);
                if self.look.colors() != colors {
                    self.ink = None;
                }
                if self.markdown_colors() != markdown_colors {
                    self.laid.clear();
                }
                quiet = false;
            }
            // Between words nothing on screen changes, so there's nothing to draw.
            if narrated || !quiet {
                present(self)?;
                if let Some(first_draw) = self.options.on_first_draw.take() {
                    first_draw()?;
                }
            }
            if let Some(text) = self.copy.take() {
                agent::remember(&text, self.copy_context.take().as_deref());
                let encoded = base64::engine::general_purpose::STANDARD.encode(text);
                let mut out = io::stdout();
                // A terminal that refuses the clipboard write only loses the copy.
                let _ = write!(out, "\x1b]52;c;{encoded}\x07").and_then(|_| out.flush());
            }
            self.report_page();
            if self.quit {
                if self.doc.page_count.is_none() {
                    self.report_scroll(true);
                }
                if let Some(kitty) = &mut self.kitty {
                    kitty.flush(&mut io::stdout(), &[])?;
                }
                return Ok(());
            }
            if let Some(command) = receive() {
                self.obey_rex(command);
                quiet = false;
                continue;
            }
            // A search keeps reading pages between keys, the word read aloud
            // is followed closely, and images downloading are checked for
            // often; otherwise sleep until something happens.
            let wait = if self.seeking() {
                Some(Duration::ZERO)
            } else if self.narrator.busy() {
                Some(NARRATION_TICK)
            } else {
                self.loading().then_some(Duration::from_millis(100))
            };
            // Wakes in time to follow the theme and the UI setting.
            let due = self.look.due();
            let due = match self.watch {
                Some(_) => due.min(WATCH_TICK),
                None => due,
            };
            let wait = Some(wait.map_or(due, |wait| wait.min(due)));
            quiet = false;
            if let Some(wait) = wait
                && !event::poll(remote::wait(wait))?
            {
                quiet = !self.seeking() && !self.loading();
                continue;
            }
            // Handle everything already waiting before drawing again.
            loop {
                self.clock.touch();
                match event::read()? {
                    Event::Key(key) => self.key(key, history),
                    Event::Mouse(mouse) => self.mouse(mouse, history),
                    Event::Resize(width, _) => self.resized(width),
                    _ => {}
                }
                if self.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }

    fn present_frame(
        &mut self,
        terminal: &mut ratatui::Terminal<CrosstermBackend<FrameOutput>>,
        output: &mut FrameOutput,
        out: impl Write,
    ) -> io::Result<()> {
        self.paint(terminal)?;
        if let Some(kitty) = &mut self.kitty {
            kitty.flush(output, &self.placements)?;
        }
        output.present(out)
    }
}

/// Asks the terminal for its text (OSC 10) or background (OSC 11) color, so
/// painted images and diagrams match the text.
pub(crate) fn query_color(code: u8) -> Option<Rgb> {
    let reply = query_terminal(&format!("\x1b]{code};?\x1b\\"))?;
    parse_color_reply(&String::from_utf8_lossy(&reply))
}

/// Reads "rgb:RRRR/GGGG/BBBB" (one to four hex digits a channel) from an OSC
/// color reply; some terminals answer "rgba:" with an alpha channel after.
pub(crate) fn parse_color_reply(reply: &str) -> Option<Rgb> {
    let (_, rgb) = reply
        .split_once("rgb:")
        .or_else(|| reply.split_once("rgba:"))?;
    let mut channels = rgb.split(['/', '\x07', '\x1b']);
    let mut channel = || {
        let hex = channels.next()?;
        if !(1..=4).contains(&hex.len()) {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        let max = (1u32 << (4 * hex.len())) - 1;
        Some((value * 255 / max) as u8)
    };
    Some([channel()?, channel()?, channel()?])
}

fn row_spans(row: std::ops::Range<u16>, y: u16, cuts: &[Rect]) -> Vec<std::ops::Range<u16>> {
    let mut visible = vec![row];
    for cut in cuts {
        if !(cut.y..cut.bottom()).contains(&y) {
            continue;
        }
        let mut next = Vec::with_capacity(visible.len() + 1);
        for span in visible {
            if cut.right() <= span.start || cut.x >= span.end {
                next.push(span);
            } else {
                if span.start < cut.x {
                    next.push(span.start..cut.x);
                }
                if cut.right() < span.end {
                    next.push(cut.right()..span.end);
                }
            }
        }
        visible = next;
    }
    visible
}

/// What the reader asks `main` to open next.
pub(crate) enum Go {
    Docs {
        page: Box<docs::Page>,
        viewport: Option<Viewport>,
    },
    /// The next or previous picture in the same folder as `path`, the picture
    /// that was open: `step` is 1 for the next, -1 for the previous.
    Neighbour { path: PathBuf, step: i32 },
    /// A loaded file reached through a link or the session's history.
    Open {
        path: PathBuf,
        doc: Doc,
        viewport: Option<Viewport>,
        notice: Option<String>,
    },
}

/// Runs the reader in the terminal until the reader quits, or asks for
/// another document.
pub(crate) fn run(
    doc: Doc,
    options: ViewerOptions,
    history: &mut ReaderHistory,
) -> io::Result<Option<Go>> {
    static PANIC_HOOK: std::sync::Once = std::sync::Once::new();
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = execute!(io::stdout(), DisableMouseCapture);
            previous(info);
        }));
    });
    ratatui::init();
    // The title names the terminal tab; on screen it would only take rows from the text.
    let setup = execute!(io::stdout(), EnableMouseCapture, window_title(&doc.title))
        .and_then(|()| crate::keyboard::enhance());
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    // Lets Rex's command palette find this reader; Rex drops it if leaf dies.
    remote::announce(remote::Kind::Document, &doc.title);
    let mut app = App::new(doc, options, picker);
    if let Ok(window) = crossterm::terminal::window_size() {
        app.observe_image_window(window);
    }
    let result = setup.and_then(|_| {
        // Build the frame in memory before opening the terminal's synchronized
        // update, whose timeout can expire while a large image is rendering.
        let mut output = FrameOutput::default();
        let mut terminal = ratatui::Terminal::new(CrosstermBackend::new(output.clone()))?;
        app.event_loop(
            history,
            |app| app.present_frame(&mut terminal, &mut output, io::stdout().lock()),
            remote::receive,
        )
    });
    crate::keyboard::restore();
    remote::withdraw(remote::Kind::Document);
    // The frames went through `FrameOutput`, so the cursor the viewer's
    // terminal shows as it drops never reached stdout.
    let _ = execute!(io::stdout(), DisableMouseCapture, crossterm::cursor::Show);
    ratatui::restore();
    result.map(|()| app.go.take())
}

#[cfg(test)]
fn wrap_question(text: &str, width: usize) -> Vec<String> {
    wrap_question_at(text, width, usize::MAX).0
}

/// Breaks a question at its line breaks, then at the last space that fits in
/// `width` cells. A word wider than that breaks where it must. A typed space
/// stays, so the cursor stays after it. Also says which line holds
/// character `mark` of `text`.
fn wrap_question_at(text: &str, width: usize, mark: usize) -> (Vec<String>, usize) {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut marked = 0;
    // Where each character of `line` came from in `text`.
    let mut from: Vec<usize> = Vec::new();
    let mut push = |lines: &mut Vec<String>, line: String, from: &[usize]| {
        if from.contains(&mark) {
            marked = lines.len();
        }
        lines.push(line);
    };
    let mut at = 0;
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut used = 0;
        from.clear();
        for ch in paragraph.chars() {
            let cells = ch.width().unwrap_or(0);
            if used + cells > width && !line.is_empty() {
                // A space that doesn't fit is where the line breaks.
                if ch == ' ' {
                    push(&mut lines, std::mem::take(&mut line), &from);
                    from.clear();
                    used = 0;
                    at += 1;
                    continue;
                }
                // The word being typed moves down whole when a space comes before it.
                let carried = match line.rfind(' ') {
                    Some(space) if space + 1 < line.len() => line.split_off(space + 1),
                    _ => String::new(),
                };
                let carried_from = from.split_off(from.len() - carried.chars().count());
                push(&mut lines, std::mem::replace(&mut line, carried), &from);
                from = carried_from;
                used = line.width();
            }
            line.push(ch);
            from.push(at);
            used += cells;
            at += 1;
        }
        push(&mut lines, line, &from);
        // The `\n` after the paragraph.
        at += 1;
    }
    (lines, marked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEventState, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::cell::RefCell;

    struct Book(Vec<String>);

    impl crate::doc::Source for Book {
        fn page(&self, index: usize) -> Rc<str> {
            self.0[index].as_str().into()
        }
        fn image_size(&self, _: &str) -> Option<(u32, u32)> {
            None
        }
        fn decode(&self, _: &str, _: u32) -> Option<RgbaImage> {
            None
        }
    }

    fn book(pages: &[&str]) -> Doc {
        Doc {
            title: "Book".into(),
            page_count: Some(pages.len()),
            bookmarks: Vec::new(),
            source: Box::new(Book(pages.iter().map(|p| p.to_string()).collect())),
        }
    }

    /// A book with its own bookmarks, as a PDF or EPUB would carry them.
    fn bookmarked(pages: &[&str], bookmarks: &[(&str, usize, usize)]) -> Doc {
        Doc {
            bookmarks: bookmarks
                .iter()
                .map(|&(title, depth, page)| crate::doc::Bookmark {
                    title: title.to_owned(),
                    depth,
                    page,
                })
                .collect(),
            ..book(pages)
        }
    }

    struct Screen {
        app: App,
        terminal: Terminal<TestBackend>,
        history: ReaderHistory,
    }

    impl Screen {
        fn new(doc: Doc, width: u16, height: u16, options: ViewerOptions) -> Self {
            let app = App::new(doc, options, Picker::halfblocks());
            let mut screen = Screen {
                app,
                terminal: Terminal::new(TestBackend::new(width, height)).expect("test terminal"),
                history: ReaderHistory::default(),
            };
            screen.draw();
            screen
        }

        fn draw(&mut self) -> String {
            let app = &mut self.app;
            app.paint(&mut self.terminal).expect("draws");
            app.report_page();
            let buffer = self.terminal.backend().buffer();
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

        /// Sends a key without drawing, as two keys can arrive before the next
        /// frame is.
        fn tap(&mut self, code: KeyCode) {
            self.key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            });
        }

        fn press(&mut self, code: KeyCode) -> String {
            self.tap(code);
            self.draw()
        }

        fn key(&mut self, key: KeyEvent) {
            self.app.key(key, &mut self.history);
        }

        fn open_next(&mut self, options: ViewerOptions) -> String {
            assert!(
                self.app.quit,
                "the reader should leave the current document"
            );
            let Some(Go::Open {
                path,
                doc,
                viewport,
                notice,
            }) = self.app.go.take()
            else {
                panic!("the reader should have loaded a destination");
            };
            let options = ViewerOptions {
                watch: Some(Watch::live(path.clone())),
                picture_path: Some(path),
                start_viewport: viewport,
                start_notice: notice,
                ..options
            };
            self.app = App::new(doc, options, Picker::halfblocks());
            self.draw()
        }

        fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) -> String {
            self.app.mouse(
                MouseEvent {
                    kind,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                },
                &mut self.history,
            );
            self.draw()
        }

        /// Screen position of `text`.
        fn find(&mut self, text: &str) -> (u16, u16) {
            let frame = self.draw();
            frame
                .lines()
                .enumerate()
                .find_map(|(y, line)| {
                    line.find(text)
                        .map(|x| (line[..x].chars().count() as u16, y as u16))
                })
                .expect("text is on screen")
        }

        /// The rows of the text column, clear of `columns` on its left.
        fn text(&mut self, columns: u16) -> Vec<String> {
            self.draw()
                .lines()
                .map(|line| line.chars().skip(columns as usize).collect())
                .collect()
        }
    }

    /// A markdown file on disk, read in a screen whose browser records what it was asked to open.
    fn linked_note(name: &str, text: &str) -> (Screen, PathBuf, Rc<RefCell<Vec<String>>>) {
        let dir = std::env::temp_dir().join(format!("leaf-links-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("today.md");
        std::fs::write(&path, text).unwrap();
        std::fs::write(dir.join("plan.md"), "# Plan").unwrap();
        let options = ViewerOptions {
            picture_path: Some(path.clone()),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(crate::markdown::open(&path).unwrap(), 80, 20, options);
        let opened = Rc::new(RefCell::new(Vec::new()));
        let log = opened.clone();
        s.app.open_url = Box::new(move |url| {
            log.borrow_mut().push(url.to_owned());
            Ok(())
        });
        (s, dir, opened)
    }

    fn click(s: &mut Screen, (x, y): (u16, u16)) {
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x, y);
    }

    fn click_text(s: &mut Screen, label: &str) {
        let position = s.find(label);
        click(s, position);
    }

    #[test]
    fn a_font_switch_reflows_in_place_and_links_and_selection_follow_the_pixels() {
        let Some(family) = ["Georgia", "DejaVu Serif", "Liberation Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let first =
            "This opening paragraph contains enough words to wrap around the reading column. "
                .repeat(5);
        let last = "More text to leave space below the link when the book reflows. ".repeat(45);
        let text = format!(
            "{first}\n\n[The reference link](https://example.org) is in this paragraph.\n\n{last}"
        );
        let options = ViewerOptions {
            hide_link_urls: true,
            ..ViewerOptions::default()
        };
        let mut screen = Screen::new(book(&[&text]), 55, 14, options);
        screen.app.scroll_by(3);
        screen.draw();
        let before = screen.app.top_anchor();
        let source = screen.app.laid(0).text.clone();
        screen.app.kitty = Some(Kitty::default());
        screen.app.ink = Some(FALLBACK_INK);
        screen.app.font_cell = (9, 20);
        screen.app.set_reader_font(Some(family.into()));
        screen.draw();
        assert_eq!(screen.app.laid(0).text, source);
        assert_eq!(screen.app.screen_row(0, before), Some(0));
        assert!(!screen.app.placements.is_empty());

        let laid = screen.app.laid(0);
        let (range, target) = laid.links.first().unwrap().clone();
        screen.app.scroll_to_anchor(range.start);
        screen.draw();
        let y = screen.app.screen_row(0, range.start).unwrap() as u16;
        let x = screen.app.column.x..screen.app.column.right();
        let link_cell = x
            .clone()
            .find(|&x| screen.app.link_under(x, y) == Some(target.clone()))
            .expect("the drawn link can be reached by the mouse");
        let start = screen.app.hit(link_cell, y).unwrap();
        assert!(range.contains(&start.offset));
        // A cell is wider than some glyphs, so in narrow fonts no cell lands
        // exactly on the character after the link. Take the first one past it.
        let end = x
            .filter_map(|x| screen.app.hit(x, y))
            .find(|at| at.offset >= range.end)
            .expect("a cell past the link can be hit");
        screen.app.selection = Some(Selection {
            anchor: start,
            head: end,
        });
        let expected: String = source[start.offset..end.offset].iter().collect();
        assert_eq!(screen.app.selected_text(), expected);
        screen.draw();

        screen.app.set_reader_font(None);
        let frame = screen.draw();
        assert!(frame.contains("The reference link"));
        assert!(screen.app.placements.is_empty());
        assert_eq!(screen.app.selected_text(), expected);
    }

    #[test]
    fn a_saved_font_falls_back_when_the_terminal_cannot_draw_it() {
        let mut screen = Screen::new(
            book(&["A paragraph of text."]),
            100,
            12,
            ViewerOptions::default(),
        );
        screen.app.set_reader_font(Some("Georgia".into()));
        let frame = screen.draw();
        assert!(frame.contains("A paragraph of text."));
        assert!(screen.app.laid(0).font_rows.is_empty());
        assert!(frame.contains("using terminal font"));
    }

    #[test]
    fn hidden_drawings_notice_stays_visible_with_a_font_fallback_notice() {
        let options = ViewerOptions {
            strokes: vec![Stroke::begin(0, 0, Hue::Red, Point { x: 1.0, y: 1.0 })],
            ..ViewerOptions::default()
        };
        let mut screen = Screen::new(book(&["A paragraph of text."]), 120, 12, options);
        screen.app.set_reader_font(Some("Georgia".into()));
        screen.app.notice = Some("saved".into());
        let frame = screen.draw();
        assert!(frame.contains("saved"));
        screen.app.notice = None;
        let frame = screen.draw();
        assert!(frame.contains("using terminal font"));
        assert!(frame.contains("drawings here need Kitty graphics to show"));
    }

    #[test]
    fn navigation_discards_a_pending_resize_anchor() {
        let Some(family) = ["Georgia", "DejaVu Serif", "Liberation Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let page_a = (0..25)
            .map(|i| format!("Line {i} on page A."))
            .collect::<Vec<_>>()
            .join("\n\n");
        let page_b = (0..25)
            .map(|i| format!("Line {i} on page B."))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut screen = Screen::new(book(&[&page_a, &page_b]), 60, 10, ViewerOptions::default());
        screen.app.kitty = Some(Kitty::default());
        screen.app.ink = Some(FALLBACK_INK);
        screen.app.font_cell = (9, 20);
        screen.app.set_reader_font(Some(family.into()));
        screen.draw();
        screen.app.scroll_by(8);
        screen.draw();
        assert!(screen.app.offset > 0);
        screen.app.reflow_reader_font();
        screen.app.go_to_page(1, false);
        screen.draw();
        assert_eq!(screen.app.current, 1);
        assert_eq!(screen.app.offset, 0);
    }

    #[test]
    fn find_panel_clips_proportional_rows_instead_of_dropping_them() {
        let Some(family) = ["Georgia", "DejaVu Serif", "Liberation Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let body = (0..12)
            .map(|i| format!("Paragraph {i} with enough words to fill the column width."))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut screen = Screen::new(book(&[&body]), 100, 14, ViewerOptions::default());
        screen.app.kitty = Some(Kitty::default());
        screen.app.ink = Some(FALLBACK_INK);
        screen.app.font_cell = (9, 20);
        screen.app.set_reader_font(Some(family.into()));
        screen.draw();
        screen.app.dialog = Dialog::Find {
            typed: "Paragraph".into(),
        };
        screen.draw();
        let column = screen.app.column;
        let has_split =
            screen.app.placements.iter().any(|(_, rect)| {
                rect.x == column.x && rect.width < column.width && rect.height == 1
            }) && screen.app.placements.iter().any(|(_, rect)| {
                rect.right() == column.right() && rect.width < column.width && rect.height == 1
            });
        assert!(
            has_split,
            "expected left and right clipped slices beside Find panel"
        );
    }

    #[test]
    fn narrow_proportional_link_is_clickable_across_its_cell() {
        let Some(family) = ["Georgia", "DejaVu Serif", "Liberation Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let options = ViewerOptions {
            hide_link_urls: true,
            ..ViewerOptions::default()
        };
        let mut screen = Screen::new(book(&["[i](#target) follows"]), 80, 10, options);
        screen.app.kitty = Some(Kitty::default());
        screen.app.ink = Some(FALLBACK_INK);
        screen.app.font_cell = (24, 24);
        screen.app.set_reader_font(Some(family.into()));
        screen.draw();
        let laid = screen.app.laid(0);
        let (range, target) = laid.links.first().unwrap().clone();
        let line = laid.font_rows.values().next().unwrap();
        assert_eq!(
            line.offset_at(12.0, false).and_then(|o| laid.link_at(o)),
            None
        );
        let y = screen.app.screen_row(0, range.start).unwrap() as u16;
        assert_eq!(screen.app.link_under(screen.app.column.x, y), Some(target));
    }

    #[test]
    fn reselecting_an_unresolved_font_retries_resolution() {
        use crate::progress::Store;

        let path = std::env::temp_dir().join(format!(
            "leaf-viewer-font-reselect-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let writer = Store::open(&path).unwrap();
        writer.save_reader_font(Some("NoSuchReaderFont")).unwrap();

        let mut screen = Screen::new(book(&["Body text."]), 80, 10, ViewerOptions::default());
        screen.app.kitty = Some(Kitty::default());
        screen.app.look.set_test_store(Store::open(&path).unwrap());
        screen.app.look.watch_reader_font();
        screen
            .app
            .set_reader_font(screen.app.look.reader_font().map(str::to_owned));
        assert_eq!(screen.app.reader_font, None);
        assert!(
            screen
                .app
                .font_notice
                .as_deref()
                .is_some_and(|notice| notice.contains("NoSuchReaderFont"))
        );

        let previous = screen.app.look.reader_font().map(str::to_owned);
        let previous_rev = screen.app.look.reader_font_rev();
        writer.save_reader_font(Some("NoSuchReaderFont")).unwrap();
        let mut look = Look::detect();
        look.set_test_store(Store::open(&path).unwrap());
        look.watch_reader_font();
        screen.app.look = look;
        screen.app.font_notice = None;
        screen
            .app
            .sync_reader_font(previous.as_deref(), previous_rev);
        assert_ne!(screen.app.look.reader_font_rev(), previous_rev);
        assert!(
            screen
                .app
                .font_notice
                .as_deref()
                .is_some_and(|notice| notice.contains("NoSuchReaderFont"))
        );

        screen.app.reader_font = Some("NoSuchReaderFont".into());
        screen.app.font_notice = None;
        let active_rev = screen.app.look.reader_font_rev();
        writer.save_reader_font(Some("NoSuchReaderFont")).unwrap();
        let mut look = Look::detect();
        look.set_test_store(Store::open(&path).unwrap());
        look.watch_reader_font();
        screen.app.look = look;
        screen
            .app
            .sync_reader_font(Some("NoSuchReaderFont"), active_rev);
        assert_eq!(screen.app.font_notice, None);
        drop(screen);
        drop(writer);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn clicking_a_web_link_opens_it_in_the_browser() {
        let (mut s, dir, opened) = linked_note("web", "Read [the docs](https://x.dev/a) now.");
        let (x, y) = s.find("docs");
        click(&mut s, (x + 1, y));
        assert_eq!(*opened.borrow(), ["https://x.dev/a"]);
        assert!(!s.app.quit);
        // The URL shown after the label opens it too.
        let (x, y) = s.find("x.dev");
        click(&mut s, (x, y));
        assert_eq!(opened.borrow().len(), 2);
        // Plain text beside a link is just text.
        let (x, y) = s.find("Read");
        click(&mut s, (x, y));
        let (x, y) = s.find("now");
        click(&mut s, (x + 1, y));
        assert_eq!(opened.borrow().len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_linked_badge_opens_its_destination_on_click() {
        let url = "https://example.com/sponsor";
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='64' height='28'><rect width='64' height='28'/></svg>";
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, svg);
        let markdown = format!(
            r#"<a href="{url}"><img src="data:image/svg+xml;base64,{encoded}" alt="Sponsor"></a>"#
        );
        let (mut s, dir, opened) = linked_note("badge", &markdown);
        let badge = s.app.laid(0).figures[0].clone();
        let x = s.app.column.x + badge.x;
        let y = s.app.column.y + (s.app.prefix(0) + badge.top) as u16;
        click(&mut s, (x, y));
        assert_eq!(*opened.borrow(), [url]);

        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 1, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 1, y);
        assert_eq!(*opened.borrow(), [url]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clicking_a_label_works_with_the_url_hidden() {
        let options = ViewerOptions {
            hide_link_urls: true,
            ..ViewerOptions::default()
        };
        let url = "https://x.dev/a";
        let mut s = Screen::new(
            Doc::whole("Notes", format!("Read [the docs]({url}) now.")),
            80,
            20,
            options,
        );
        let opened = Rc::new(RefCell::new(Vec::new()));
        let log = opened.clone();
        s.app.open_url = Box::new(move |url| {
            log.borrow_mut().push(url.to_owned());
            Ok(())
        });
        let frame = s.draw();
        assert!(frame.contains("Read the docs now."));
        assert!(!frame.contains(url));
        click_text(&mut s, "docs");
        assert_eq!(*opened.borrow(), [url]);
    }

    #[test]
    fn clicking_a_wikilink_opens_its_note_in_leaf() {
        let (mut s, dir, opened) = linked_note("wiki", "Next: [[plan|the plan]] and [[nowhere]].");
        let (x, y) = s.find("nowhere");
        click(&mut s, (x, y));
        assert!(!s.app.quit);
        assert!(s.draw().contains("no note named nowhere"));
        let (x, y) = s.find("the plan");
        click(&mut s, (x + 2, y));
        assert!(matches!(&s.app.go, Some(Go::Open { path, .. }) if *path == dir.join("plan.md")));
        assert!(s.app.quit);
        assert!(opened.borrow().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_restores_the_exact_row_in_both_directions() {
        let filler = "A short paragraph.\n\n".repeat(40);
        let text = format!(
            "{}[[plan|Open Plan]]\n\n{filler}",
            "A short paragraph.\n\n".repeat(10)
        );
        let (mut s, dir, _) = linked_note("history-rows", &text);
        std::fs::write(dir.join("plan.md"), &filler).unwrap();
        // Row 12 is between paragraphs. Its next text anchor is on row 13.
        s.app.scroll_by(12);
        let origin = s.app.reading_location().unwrap();
        assert_eq!(origin.viewport.offset, 12);
        click_text(&mut s, "Open Plan");
        let anchor = origin
            .viewport
            .anchor
            .as_ref()
            .expect("text follows the blank row")
            .offset;
        assert_eq!(s.app.screen_row(origin.viewport.page, anchor), Some(1));
        assert_eq!(s.history.back.back(), Some(&origin));
        s.open_next(ViewerOptions::default());
        s.app.scroll_by(22);
        let destination = s.app.reading_location().unwrap();
        assert_eq!(destination.viewport.offset, 22);

        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions {
            start_anchor: Some(0),
            ..ViewerOptions::default()
        });
        assert_eq!(s.app.reading_location(), Some(origin));

        s.press(KeyCode::Char('L'));
        s.open_next(ViewerOptions::default());
        assert_eq!(s.app.reading_location(), Some(destination));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_finds_the_same_text_after_edits_above_it_while_away() {
        let filler = "A short paragraph.\n\n".repeat(40);
        let intro = "A paragraph before the saved position.\n\n".repeat(6);
        let text = format!("{intro}The saved passage. [[plan|Open Plan]]\n\n{filler}");
        let plan = format!("{intro}The saved line in the plan.\n\n{filler}");
        let (mut s, dir, _) = linked_note("history-edits", &text);
        let plan_path = dir.join("plan.md");
        std::fs::write(&plan_path, plan).unwrap();
        let (_, row) = s.find("The saved passage.");
        s.app.scroll_by(row as isize);
        assert_eq!(s.find("The saved passage.").1, 0);
        click_text(&mut s, "Open Plan");
        s.open_next(ViewerOptions::default());

        let (_, row) = s.find("The saved line in the plan.");
        s.app.scroll_by(row as isize);
        assert_eq!(s.find("The saved line in the plan.").1, 0);
        std::fs::write(
            dir.join("today.md"),
            format!("{}{}", "A new paragraph.\n\n".repeat(14), text),
        )
        .unwrap();

        s.press(KeyCode::Char('H'));
        let frame = s.open_next(ViewerOptions::default());
        assert!(frame.starts_with("  The saved passage."), "{frame}");

        std::fs::write(
            &plan_path,
            format!("The saved line in the plan.\n\n{filler}"),
        )
        .unwrap();
        s.press(KeyCode::Char('L'));
        let frame = s.open_next(ViewerOptions::default());
        assert!(
            frame.starts_with("  The saved line in the plan."),
            "{frame}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_reflows_text_when_the_terminal_is_resized_while_away() {
        let words = "one two three four five six seven eight nine ten ";
        let text = format!(
            "{} [[plan|Open Plan]] {}",
            words.repeat(20),
            words.repeat(60)
        );
        let (mut s, dir, _) = linked_note("history-reflow", &text);
        s.app.scroll_by(10);
        let before = s.app.reading_location().unwrap().viewport;
        let anchor = before.anchor.expect("visible text has an anchor").offset;
        click_text(&mut s, "Open Plan");
        s.open_next(ViewerOptions::default());

        s.terminal.backend_mut().resize(44, 20);
        s.draw();
        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions::default());
        assert_ne!(s.app.width, before.width);
        assert_ne!(s.app.offset, before.offset);
        assert_eq!(s.app.screen_row(before.page, anchor), Some(0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_restores_an_office_page_and_look_across_reader_modes() {
        let (mut s, dir, _) = linked_note("history-office", "[Open sheet](sheet.csv)");
        let rows = (1..=150)
            .map(|row| format!("{row},Row {row}\n"))
            .collect::<String>();
        std::fs::write(dir.join("sheet.csv"), format!("Number,Name\n{rows}")).unwrap();
        s.terminal.backend_mut().resize(120, 30);
        click_text(&mut s, "Open sheet");
        s.open_next(ViewerOptions::default());
        s.press(KeyCode::Char('o'));
        s.press(KeyCode::Char('l'));
        s.app.scroll_by(8);
        let before = s.app.reading_location().unwrap().viewport;
        assert_eq!(before.mode, Mode::Paged);
        assert_eq!(before.page, 1);
        assert_eq!(before.look, Some(crate::doc::Look::Terminal));
        let anchor = before
            .anchor
            .expect("visible cells have a text anchor")
            .offset;

        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions::default());
        s.terminal.backend_mut().resize(120, 20);
        s.draw();
        s.press(KeyCode::Char('L'));
        s.open_next(ViewerOptions {
            start_page: Some(1),
            ..ViewerOptions::default()
        });
        assert_eq!(s.app.mode, Mode::Scroll);
        assert_eq!(s.app.width, before.width);
        assert_eq!(s.app.current, before.page);
        assert_eq!(s.app.shown_as, before.look);
        assert_eq!(s.app.screen_row(before.page, anchor), Some(0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_office_link_joins_the_existing_history_only_after_the_provider_opens_it() {
        let (mut s, dir, _) = linked_note("office-provider", "[[plan|Open Plan]]");
        let plan = dir.join("plan.md");
        let report = dir.join("report.docx");
        std::fs::write(&plan, "[Other](other.md) [Report](report.docx)").unwrap();
        std::fs::write(dir.join("other.md"), "Another file").unwrap();
        std::fs::write(&report, "broken").unwrap();
        click_text(&mut s, "Open Plan");
        s.open_next(ViewerOptions::default());
        click_text(&mut s, "Other");
        s.open_next(ViewerOptions::default());
        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions::default());
        search(&mut s, "Report");
        let origin = s.app.reading_location().unwrap();
        let layout = s.app.laid(0);
        click_text(&mut s, "Report");
        assert!(!s.app.quit && s.app.go.is_none());
        assert!(s.app.notice.as_deref().unwrap().contains("readable Word"));
        assert!(s.app.search.is_some() && Rc::ptr_eq(&layout, &s.app.laid(0)));
        assert_eq!(s.history.back.len(), 1);
        assert_eq!(s.history.forward.back().unwrap().path, dir.join("other.md"));

        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"<document><body><p><r><t>Read this report</t></r></p></body></document>")
            .unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        std::fs::write(&report, &bytes).unwrap();
        click_text(&mut s, "Report");
        assert_eq!(s.history.back.back(), Some(&origin));
        assert!(s.history.forward.is_empty());
        s.open_next(ViewerOptions::default());
        assert!(s.app.doc.source.is_page("page-0"));
        assert!(s.app.doc.source.image_size("page-0").is_some());
        assert_eq!(s.app.doc.source.decode("page-0", 32).unwrap().width(), 32);
        assert!(s.press(KeyCode::Char('o')).contains("Read this report"));
        let destination = s.app.reading_location().unwrap();
        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions::default());
        assert_eq!(s.app.reading_location(), Some(origin));
        assert_eq!(s.history.back.back().unwrap().path, dir.join("today.md"));

        search(&mut s, "Report");
        let layout = s.app.laid(0);
        std::fs::remove_file(plan).unwrap();
        std::fs::write(&report, "broken again").unwrap();
        s.press(KeyCode::Char('L'));
        assert!(!s.app.quit && s.app.go.is_none());
        assert!(s.app.notice.as_deref().unwrap().contains("readable Word"));
        assert!(s.app.search.is_some() && Rc::ptr_eq(&layout, &s.app.laid(0)));
        assert_eq!(s.history.back.len(), 1);
        assert_eq!(s.history.forward.back(), Some(&destination));

        std::fs::write(&report, bytes).unwrap();
        s.press(KeyCode::Char('L'));
        let frame = s.open_next(ViewerOptions::default());
        assert!(frame.contains("Read this report"), "{frame}");
        assert_eq!(s.app.reading_location(), Some(destination));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_restores_the_zoom_and_pan_of_a_picture() {
        let (mut s, dir, _) = linked_note("history-image", "[Open image](picture.bmp)");
        RgbaImage::from_pixel(64, 64, image::Rgba([255, 0, 0, 255]))
            .save(dir.join("picture.bmp"))
            .unwrap();
        s.terminal.backend_mut().resize(100, 30);
        click_text(&mut s, "Open image");
        s.open_next(ViewerOptions::default());
        for _ in 0..5 {
            s.tap(KeyCode::Char('+'));
        }
        s.draw();
        s.key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        s.press(KeyCode::Down);
        let picture = s.app.reading_location().unwrap();
        assert_eq!(picture.viewport.anchor, None);
        assert!(s.app.image_pan > 0);
        let zoomed = s.app.laid(0).figures[0].cols;

        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions::default());
        s.press(KeyCode::Char('L'));
        s.open_next(ViewerOptions::default());
        assert_eq!(s.app.reading_location(), Some(picture));
        assert_eq!(s.app.laid(0).figures[0].cols, zoomed);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn forward_skips_a_deleted_office_file_and_continues_to_the_next_document() {
        let (mut s, dir, _) = linked_note("history-missing-office", "[Plan](plan.md)");
        std::fs::write(dir.join("plan.md"), "# Plan").unwrap();
        click_text(&mut s, "Plan");
        s.open_next(ViewerOptions::default());
        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions::default());
        let mut deleted = s.app.reading_location().unwrap();
        deleted.path = dir.join("deleted.docx");
        s.history.forward.push_back(deleted);
        s.press(KeyCode::Char('L'));
        let frame = s.open_next(ViewerOptions::default());
        assert!(frame.contains("skipped unavailable file in history"));
        assert_eq!(s.app.doc.title, "plan");
        assert!(s.history.forward.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_skips_missing_files_and_shows_the_notice_where_it_lands() {
        let (mut s, dir, _) = linked_note("history-missing", "[[plan|Open Plan]]");
        std::fs::write(dir.join("plan.md"), "[[later|Read Later]]").unwrap();
        std::fs::write(dir.join("later.md"), "# Later").unwrap();
        click_text(&mut s, "Open Plan");
        s.open_next(ViewerOptions::default());
        click_text(&mut s, "Read Later");
        s.open_next(ViewerOptions::default());

        std::fs::remove_file(dir.join("plan.md")).unwrap();
        s.press(KeyCode::Char('H'));
        let frame = s.open_next(ViewerOptions::default());
        assert!(
            frame.contains("skipped unavailable file in history"),
            "{frame}"
        );
        assert_eq!(s.app.doc.title, "today");
        assert_eq!(s.history.forward.len(), 1);

        std::fs::remove_file(dir.join("later.md")).unwrap();
        let frame = s.press(KeyCode::Char('L'));
        assert!(
            frame.contains("skipped unavailable file in history"),
            "{frame}"
        );
        assert!(!s.app.quit);
        assert!(s.app.go.is_none());
        assert!(s.history.forward.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_successful_new_link_clears_forward_history() {
        let links = "[[plan|Open Plan]] [Open broken](broken.txt) [[other|Open Other]]";
        let (mut s, dir, _) = linked_note("history-branch", links);
        std::fs::write(dir.join("broken.txt"), b"\0binary").unwrap();
        std::fs::write(dir.join("other.md"), "# Other").unwrap();
        click_text(&mut s, "Open Plan");
        s.open_next(ViewerOptions::default());
        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions::default());

        click_text(&mut s, "Open broken");
        assert!(!s.app.quit);
        assert!(s.app.go.is_none());
        assert!(s.draw().contains("Can't open"));
        assert!(s.history.back.is_empty());
        assert_eq!(s.history.forward.len(), 1);

        click_text(&mut s, "Open Other");
        s.open_next(ViewerOptions::default());
        assert_eq!(s.app.doc.title, "other");
        assert_eq!(s.history.back.len(), 1);
        assert!(s.history.forward.is_empty());
        s.press(KeyCode::Char('L'));
        assert!(!s.app.quit);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_stacks_keep_the_latest_hundred_distinct_adjacent_positions() {
        let mut history = ReaderHistory::default();
        let at = |offset| ReadingLocation {
            path: std::env::temp_dir().join("note.md"),
            viewport: Viewport {
                page: 0,
                offset,
                anchor: None,
                width: 76,
                mode: Mode::Scroll,
                look: None,
                font: None,
                image: None,
            },
        };
        for stack in [&mut history.back, &mut history.forward] {
            for offset in 0..102 {
                ReaderHistory::push(stack, at(offset));
                ReaderHistory::push(stack, at(offset));
            }
            assert_eq!(stack.len(), 100);
            assert_eq!(stack.front(), Some(&at(2)));
            assert_eq!(stack.back(), Some(&at(101)));
        }
    }

    #[test]
    fn history_keys_leave_dialogs_and_prompts_in_control_after_reload() {
        let (mut s, dir, _) = linked_note("history-prompts", "[[plan|Open Plan]]");
        let plan = dir.join("plan.md");
        std::fs::write(&plan, "[[later|Read Later]]").unwrap();
        std::fs::write(dir.join("later.md"), "# Later").unwrap();
        click_text(&mut s, "Open Plan");
        s.open_next(ViewerOptions::default());
        click_text(&mut s, "Read Later");
        s.open_next(ViewerOptions::default());
        s.press(KeyCode::Char('H'));
        s.open_next(ViewerOptions::default());

        std::fs::write(&plan, "Updated Plan").unwrap();
        std::thread::sleep(crate::doc::LIVE_TICK);
        assert!(s.app.reload());
        assert!(s.draw().contains("Updated Plan"));
        assert_eq!(s.history.back.len(), 1);
        assert_eq!(s.history.forward.len(), 1);

        let help = s.press(KeyCode::Char('?'));
        assert!(help.contains("back / forward through followed links"));
        for key in ['H', 'L'] {
            s.press(KeyCode::Char(key));
        }
        assert_eq!(s.app.dialog, Dialog::Help);
        s.press(KeyCode::Esc);

        s.press(KeyCode::Char('f'));
        for key in ['H', 'L'] {
            s.press(KeyCode::Char(key));
        }
        assert_eq!(s.app.dialog, Dialog::Find { typed: "HL".into() });
        s.press(KeyCode::Esc);

        s.press(remote::WAKE);
        for key in ['H', 'L'] {
            s.press(KeyCode::Char(key));
        }
        assert_eq!(s.app.rex_command.as_deref(), Some("HL"));
        assert!(!s.app.quit);
        assert!(s.app.go.is_none());
        assert_eq!(s.history.back.len(), 1);
        assert_eq!(s.history.forward.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dragging_across_a_link_selects_instead_of_following_it() {
        let (mut s, dir, opened) = linked_note("drag", "Read [the docs](https://x.dev/a) now.");
        let (x, y) = s.find("the docs");
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 5, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 5, y);
        assert!(opened.borrow().is_empty());
        assert_eq!(s.app.copy.as_deref(), Some("the d"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn headings_follow_the_reader_theme() {
        for (colors, expected) in crate::scheme::HEADING_COLOR_CASES {
            let doc = book(&["## Heading"]);
            let mut app = App::new(doc, ViewerOptions::default(), Picker::halfblocks());
            app.look.set_test_colors(colors);
            let mut screen = Screen {
                app,
                terminal: Terminal::new(TestBackend::new(80, 20)).expect("test terminal"),
                history: ReaderHistory::default(),
            };
            let position = screen.find("Heading");
            assert_eq!(screen.terminal.backend().buffer()[position].fg, expected);
        }
    }

    #[test]
    fn reader_can_color_heading_levels_and_link_labels() {
        let md = "# Top heading that wraps in a narrow column\n\
                  ## Second\n### Third\n###### Sixth\n\n\
                  Body [**docs**](guide.md) and [[notes|Wiki]].\n\n\
                  > [Quoted](#anchor) and `snippet`";
        for enabled in [false, true] {
            let mut screen = Screen::new(
                book(&[md]),
                40,
                30,
                ViewerOptions {
                    colorful_markdown: enabled,
                    ..ViewerOptions::default()
                },
            );
            for (text, default, colorful) in [
                ("Top", Color::LightBlue, Color::LightMagenta),
                ("Second", Color::LightBlue, Color::LightBlue),
                ("Third", Color::LightBlue, Color::LightGreen),
                ("Sixth", Color::LightBlue, Color::LightGreen),
                ("Body", Color::Reset, Color::Reset),
                ("docs", Color::Reset, Color::LightCyan),
                ("Wiki", Color::Reset, Color::LightCyan),
                ("guide.md", render::DIM, render::DIM),
                ("Quoted", render::DIM, Color::LightCyan),
                ("snippet", render::DIM, render::DIM),
            ] {
                let position = screen.find(text);
                let cell = &screen.terminal.backend().buffer()[position];
                assert_eq!(cell.fg, if enabled { colorful } else { default }, "{text}");
                if matches!(text, "docs" | "Wiki" | "Quoted") {
                    assert!(cell.modifier.contains(Modifier::UNDERLINED), "{text}");
                }
            }
        }
    }

    /// A page with one figure that never decodes, counting the tries.
    struct Broken(Rc<std::cell::Cell<usize>>);

    impl crate::doc::Source for Broken {
        fn page(&self, _: usize) -> Rc<str> {
            "Before\n\n![](leaf-image:mask)\n\nAfter".into()
        }
        fn image_size(&self, _: &str) -> Option<(u32, u32)> {
            Some((160, 80))
        }
        fn decode(&self, _: &str, _: u32) -> Option<RgbaImage> {
            self.0.set(self.0.get() + 1);
            None
        }
    }

    #[test]
    fn a_live_picture_uses_its_own_loader() {
        let path =
            std::env::temp_dir().join(format!("leaf-picture-live-{}.png", std::process::id()));
        RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
            .save(&path)
            .unwrap();
        let options = ViewerOptions {
            watch: Some(Watch::new(path.clone())),
            ..ViewerOptions::default()
        };
        let mut screen = Screen::new(
            crate::load(path.to_str().unwrap()).unwrap(),
            80,
            20,
            options,
        );
        assert_eq!(screen.app.doc.source.image_size("0"), Some((2, 2)));
        RgbaImage::from_pixel(8, 4, image::Rgba([0, 255, 0, 255]))
            .save(&path)
            .unwrap();
        std::thread::sleep(WATCH_TICK);
        assert!(!screen.app.reload());
        std::thread::sleep(WATCH_TICK);
        assert!(screen.app.reload());
        assert_eq!(screen.app.doc.source.image_size("0"), Some((8, 4)));
        screen.draw();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn review_fix_cached_frames_do_not_reread_page_text() {
        struct Counted {
            text: Rc<str>,
            reads: Rc<std::cell::Cell<usize>>,
        }

        impl crate::doc::Source for Counted {
            fn page(&self, _: usize) -> Rc<str> {
                self.reads.set(self.reads.get() + 1);
                self.text.clone()
            }

            fn image_size(&self, _: &str) -> Option<(u32, u32)> {
                None
            }

            fn decode(&self, _: &str, _: u32) -> Option<RgbaImage> {
                None
            }
        }

        for text in ["", "A cached page\n\nAnother paragraph."] {
            let reads = Rc::new(std::cell::Cell::new(0));
            let doc = Doc {
                title: "Counted book".into(),
                page_count: Some(1),
                bookmarks: Vec::new(),
                source: Box::new(Counted {
                    text: text.into(),
                    reads: reads.clone(),
                }),
            };
            let mut screen = Screen::new(doc, 120, 30, ViewerOptions::default());
            let frame = screen.draw();
            assert!(frame.contains(if text.is_empty() {
                "blank page"
            } else {
                "A cached page"
            }));
            assert_eq!(reads.get(), 1, "cached frames reread the source page");
            screen.draw();
            assert_eq!(reads.get(), 1);
            screen.app.laid.clear();
            screen.draw();
            assert_eq!(reads.get(), 2, "invalidated layout must reread once");
        }
    }

    #[test]
    fn review_fix_progress_reports_changed_page_count_without_navigation() {
        let pages = Rc::new(RefCell::new(Vec::new()));
        let heard = pages.clone();
        let options = ViewerOptions {
            on_page: Box::new(move |page| heard.borrow_mut().push(page)),
            ..ViewerOptions::default()
        };
        let mut screen = Screen::new(book(&["Alpha"]), 120, 30, options);
        assert_eq!(pages.borrow().len(), 1);
        screen.app.doc = book(&["Alpha", "Bravo"]);
        screen.app.laid.clear();
        screen.draw();
        assert_eq!(
            pages.borrow().len(),
            2,
            "replacement count was not reported"
        );
        assert_eq!(
            *pages.borrow(),
            vec![Progress::of(1, 1), Progress::of(1, 2)]
        );
        screen.press(KeyCode::Right);
        assert_eq!(pages.borrow().last(), Some(&Progress::of(2, 2)));
        screen.draw();
        assert_eq!(
            pages.borrow().len(),
            3,
            "unchanged progress was reported twice"
        );
    }

    /// A page with one figure that decodes to a solid square.
    struct Pictured;

    impl crate::doc::Source for Pictured {
        fn page(&self, _: usize) -> Rc<str> {
            format!(
                "Before\n\n![](leaf-image:square)\n\nAfter\n\n{}",
                "More text.\n\n".repeat(30)
            )
            .into()
        }
        fn image_size(&self, _: &str) -> Option<(u32, u32)> {
            Some((160, 80))
        }
        fn decode(&self, _: &str, _: u32) -> Option<RgbaImage> {
            Some(RgbaImage::from_pixel(
                160,
                80,
                image::Rgba([0, 0, 255, 255]),
            ))
        }
    }

    fn figure_ids(s: &Screen) -> Vec<u32> {
        s.app
            .placements
            .iter()
            .filter(|(image, _)| image.layer == 0)
            .map(|(image, _)| image.id)
            .collect()
    }

    /// A page with one tall figure that decodes to a solid rectangle.
    struct Tall;

    impl crate::doc::Source for Tall {
        fn page(&self, _: usize) -> Rc<str> {
            "Before\n\n![](leaf-image:tall)\n\nAfter".into()
        }
        fn image_size(&self, _: &str) -> Option<(u32, u32)> {
            Some((160, 2000))
        }
        fn decode(&self, _: &str, _: u32) -> Option<RgbaImage> {
            Some(RgbaImage::from_pixel(
                160,
                2000,
                image::Rgba([0, 0, 255, 255]),
            ))
        }
    }

    fn tall_book() -> Doc {
        Doc {
            title: "Tall".into(),
            page_count: None,
            bookmarks: Vec::new(),
            source: Box::new(Tall),
        }
    }

    #[test]
    fn a_tall_figure_grows_and_scrolls_when_max_image_rows_is_raised() {
        let options = ViewerOptions {
            max_image_rows: 100,
            ..ViewerOptions::default()
        };
        let mut screen = Screen::new(tall_book(), 80, 20, options);
        let mut frame = screen.draw();
        assert!(frame.contains("Before"), "{frame}");
        let rows = screen.app.laid(0).figures[0].rows;
        assert!(rows > 28, "{rows}");
        for _ in 0..20 {
            if frame.contains("After") {
                break;
            }
            frame = screen.press(KeyCode::Char(' '));
        }
        assert!(
            frame.contains("After"),
            "the end of the figure is reachable"
        );
    }

    #[test]
    fn a_tall_figure_stays_at_28_rows_by_default() {
        let mut screen = Screen::new(tall_book(), 80, 20, ViewerOptions::default());
        screen.draw();
        assert_eq!(screen.app.laid(0).figures[0].rows, 28);
    }

    #[test]
    fn a_resize_uploads_figures_again_because_terminals_may_drop_them() {
        let doc = Doc {
            title: "Book".into(),
            page_count: Some(1),
            bookmarks: Vec::new(),
            source: Box::new(Pictured),
        };
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        s.app.kitty = Some(Kitty::default());
        // The first frame drew it in half blocks, before kitty was there.
        s.app.protocols.clear();
        s.draw();
        let before = figure_ids(&s);
        assert_eq!(before.len(), 1);
        // The column stays 76 wide, so nothing else would make the figure change.
        s.app.resized(118);
        s.terminal.backend_mut().resize(118, 30);
        s.draw();
        let after = figure_ids(&s);
        assert_eq!(after.len(), 1);
        assert_ne!(
            before, after,
            "the figure kept an id the terminal may have dropped"
        );
    }

    #[test]
    fn a_figure_is_drawn_for_the_cell_size_the_pane_settles_on() {
        let doc = Doc {
            title: "Book".into(),
            page_count: Some(1),
            bookmarks: Vec::new(),
            source: Box::new(Pictured),
        };
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        s.app.kitty = Some(Kitty::default());
        s.app.protocols.clear();
        let uploaded_at = |s: &mut Screen, cell_width: u16, cell_height: u16| {
            s.app.observe_image_window(WindowSize {
                columns: 120,
                rows: 30,
                width: 120 * cell_width,
                height: 30 * cell_height,
            });
            s.draw();
            let mut sent = Vec::new();
            let placements = s.app.placements.clone();
            s.app
                .kitty
                .as_mut()
                .unwrap()
                .flush(&mut sent, &placements)
                .unwrap();
            String::from_utf8_lossy(&sent).into_owned()
        };
        // A pane that has just opened reports a placeholder cell.
        let early = uploaded_at(&mut s, 8, 16);
        assert!(early.contains("s=160,v=80,"), "{early:?}");
        // The figure covers 20 columns and 5 rows, now of 20 by 40 pixels.
        let settled = uploaded_at(&mut s, 20, 40);
        assert!(settled.contains("s=400,v=200,"), "{settled:?}");
    }

    fn resize_figure_cells(screen: &mut Screen, width: u16, height: u16) -> String {
        screen.app.observe_image_window(WindowSize {
            columns: 120,
            rows: 30,
            width: 120 * width,
            height: 30 * height,
        });
        screen.draw()
    }

    #[test]
    fn cell_resize_keeps_the_top_of_the_viewport_inside_a_figure() {
        let doc = Doc {
            title: "Markdown".into(),
            page_count: None,
            bookmarks: Vec::new(),
            source: Box::new(Pictured),
        };
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        s.app.kitty = Some(Kitty::default());
        resize_figure_cells(&mut s, 8, 16);
        let top = s.app.laid(0).figures[0].top + s.app.prefix(0);
        s.app.scroll_by((top + 2) as isize);
        s.draw();
        assert_eq!(s.app.offset, top + 2);

        resize_figure_cells(&mut s, 20, 40);
        assert_eq!(s.app.offset, top + 2);

        resize_figure_cells(&mut s, 4, 32);
        assert_eq!(s.app.laid(0).figures[0].rows, 1);
        assert_eq!(s.app.offset, top);
    }

    #[test]
    fn cell_resize_keeps_paged_text_below_a_resized_figure_in_place() {
        let doc = Doc {
            title: "Book".into(),
            page_count: Some(1),
            bookmarks: Vec::new(),
            source: Box::new(Pictured),
        };
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        s.app.kitty = Some(Kitty::default());
        resize_figure_cells(&mut s, 8, 16);
        assert_eq!(s.app.mode, Mode::Paged);
        let laid = s.app.laid(0);
        assert_eq!(laid.figures[0].rows, 5);
        let after = laid.text.iter().position(|&c| c == 'A').unwrap();
        s.app.scroll_to_anchor(after);
        assert_eq!(s.draw().lines().next().unwrap().trim(), "After");

        let resized = resize_figure_cells(&mut s, 10, 16);
        assert_eq!(s.app.laid(0).figures[0].rows, 6);
        assert_eq!(resized.lines().next().unwrap().trim(), "After");
    }

    #[test]
    fn live_reload_discards_a_pending_figure_anchor() {
        let dir = picture_folder(&["a.bmp", "b.bmp", "new.bmp"], "resize-reload");
        let path = dir.join("note.md");
        let markdown = format!(
            "Before\n\n![](a.bmp)\n\n![](b.bmp)\n\n{}",
            "More text.\n\n".repeat(30)
        );
        std::fs::write(&path, &markdown).unwrap();
        let mut s = Screen::new(
            crate::load_file(&path).unwrap(),
            120,
            30,
            ViewerOptions {
                watch: Some(Watch::live(path.clone())),
                ..ViewerOptions::default()
            },
        );
        s.app.kitty = Some(Kitty::default());
        resize_figure_cells(&mut s, 8, 16);
        let offset = s.app.laid(0).figures[1].top + s.app.prefix(0);
        s.app.scroll_by(offset as isize);
        s.draw();

        s.app.observe_image_window(WindowSize {
            columns: 120,
            rows: 30,
            width: 120 * 20,
            height: 30 * 40,
        });
        assert!(matches!(
            s.app.anchor.map(|anchor| anchor.target),
            Some(AnchorTarget::Figure { index: 1, .. })
        ));

        std::fs::write(&path, format!("![](new.bmp)\n\nAdded text.\n\n{markdown}")).unwrap();
        std::thread::sleep(crate::doc::LIVE_TICK);
        assert!(s.app.reload());
        s.draw();
        let laid = s.app.laid(0);
        assert_eq!(laid.figures.len(), 3);
        assert_ne!(laid.figures[1].top + s.app.prefix(0), offset);
        assert_eq!(s.app.offset, offset);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_resize_uploads_ink_again_too() {
        let (mut s, _, _) = with_a_line();
        let ink = |s: &Screen| -> Vec<u32> {
            s.app
                .placements
                .iter()
                .filter(|(image, _)| image.layer == INK_LAYER)
                .map(|(image, _)| image.id)
                .collect()
        };
        let before = ink(&s);
        assert_eq!(before.len(), 1);
        s.app.resized(120);
        s.draw();
        let after = ink(&s);
        assert_eq!(after.len(), 1);
        assert_ne!(
            before, after,
            "the ink kept an id the terminal may have dropped"
        );
    }

    #[test]
    fn the_reader_draws_the_whole_page_again_after_the_pane_gets_narrow_and_wide_again() {
        let text = "a long line of words that runs past the middle of the pane ".repeat(6);
        let mut screen = Screen::new(book(&[&text]), 80, 12, ViewerOptions::default());
        let before = screen.draw();
        // A pane opens beside leaf and closes: the terminal erases the cells the
        // narrow pane lost, and leaf reads both resizes before it draws again.
        let blank = ratatui::buffer::Cell::default();
        let erased = (0..12).flat_map(|y| (40..80).map(move |x| (x, y)));
        ratatui::backend::Backend::draw(
            screen.terminal.backend_mut(),
            erased.map(|(x, y)| (x, y, &blank)),
        )
        .expect("erases");
        screen.app.resized(80);
        assert_eq!(screen.draw(), before);
    }

    #[test]
    fn width_keys_pressed_before_the_next_frame_all_count() {
        let mut s = Screen::new(
            Doc::whole("Notes", "A".repeat(300)),
            160,
            30,
            ViewerOptions::default(),
        );
        let key = |code| KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        s.key(key(KeyCode::Char('<')));
        s.key(key(KeyCode::Char('<')));
        s.draw();
        assert_eq!(s.app.column.width, 76 - 2 * WIDTH_STEP);
        s.key(key(KeyCode::Char('>')));
        s.key(key(KeyCode::Char('>')));
        s.key(key(KeyCode::Char('>')));
        s.draw();
        assert_eq!(s.app.column.width, 76 + WIDTH_STEP);
    }

    #[test]
    fn angle_brackets_narrow_and_widen_the_column_and_equals_fits_the_screen() {
        let mut s = Screen::new(
            Doc::whole("Notes", "A".repeat(300)),
            160,
            30,
            ViewerOptions::default(),
        );
        assert_eq!(s.app.column.width, 76);
        s.press(KeyCode::Char('<'));
        assert_eq!(s.app.column.width, 76 - WIDTH_STEP);
        s.press(KeyCode::Char('>'));
        s.press(KeyCode::Char('>'));
        assert_eq!(s.app.column.width, 76 + WIDTH_STEP);
        s.press(KeyCode::Char('='));
        assert_eq!(s.app.column.width, 156);
        // Wider than the screen stays inside it, and narrowing starts from what's shown.
        s.press(KeyCode::Char('>'));
        assert_eq!(s.app.column.width, 156);
        s.press(KeyCode::Char('<'));
        assert_eq!(s.app.column.width, 156 - WIDTH_STEP);
        s.press(KeyCode::Char('='));
        assert_eq!(s.app.column.width, 156);
        // Fitting again goes back to the configured width.
        s.press(KeyCode::Char('='));
        assert_eq!(s.app.column.width, 76);
        for _ in 0..40 {
            s.press(KeyCode::Char('<'));
        }
        assert_eq!(s.app.column.width, MIN_WIDTH);
    }

    #[test]
    fn a_figure_that_cant_be_decoded_is_tried_once_while_on_screen() {
        let tries = Rc::new(std::cell::Cell::new(0));
        let doc = Doc {
            title: "Book".into(),
            page_count: Some(1),
            bookmarks: Vec::new(),
            source: Box::new(Broken(tries.clone())),
        };
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        s.draw();
        s.draw();
        assert!(s.draw().contains("After"));
        assert_eq!(tries.get(), 1);
    }

    #[test]
    fn a_wide_window_shows_one_page_at_a_time_and_right_turns_it() {
        let mut s = Screen::new(
            book(&["Alpha text", "Bravo text", "Charlie text"]),
            120,
            30,
            ViewerOptions::default(),
        );
        let frame = s.draw();
        assert!(
            frame.contains("Alpha text") && !frame.contains("Bravo text"),
            "{frame}"
        );
        assert!(frame.contains("1 / 3 · 33%"));
        let frame = s.press(KeyCode::Right);
        assert!(
            frame.contains("Bravo text") && frame.contains("2 / 3"),
            "{frame}"
        );
        let frame = s.press(KeyCode::Char('G'));
        assert!(frame.contains("Charlie text") && frame.contains("3 / 3 · 100%"));
    }

    #[test]
    fn a_narrow_window_scrolls_through_pages_with_numbers_between() {
        let mut s = Screen::new(
            book(&["Alpha text", "Bravo text"]),
            60,
            20,
            ViewerOptions::default(),
        );
        let frame = s.draw();
        assert!(
            frame.contains("Alpha text")
                && frame.contains("·  2  ·")
                && frame.contains("Bravo text"),
            "{frame}"
        );
    }

    #[test]
    fn configured_width_controls_wrapping_and_centering() {
        assert_eq!(ViewerOptions::default().max_text_width, 76);
        for (maximum, terminal_width, width, x) in [
            (150, 160, 150, 5),
            (40, 160, 40, 60),
            (150, 60, 56, 2),
            (1, 160, 1, 79),
            (65535, 160, 156, 2),
        ] {
            let mut s = Screen::new(
                Doc::whole("Notes", "A".repeat(200)),
                terminal_width,
                30,
                ViewerOptions {
                    max_text_width: maximum,
                    ..ViewerOptions::default()
                },
            );
            assert_eq!(s.app.column, Rect::new(x, 0, width, 27));
            assert!(s.draw().contains(&"A".repeat(width as usize)));
        }
    }

    #[test]
    fn wide_tables_and_code_stay_inside_the_reading_column() {
        let table = "T".repeat(90);
        let code = "C".repeat(100);
        let text = format!("| Header |\n| --- |\n| {table} |\n\n```\n{code}\n```");
        let mut s = Screen::new(
            Doc::whole("Notes", text),
            160,
            30,
            ViewerOptions {
                max_text_width: 150,
                ..ViewerOptions::default()
            },
        );
        let frame = s.draw();
        assert!(frame.contains(&table) && frame.contains(&code));
        let column = s.app.column;
        assert!(frame.lines().any(|line| {
            let line = line.trim();
            line.starts_with('┌') && line.ends_with('┐')
        }));
        for line in frame.lines().take(column.height as usize) {
            assert!(line.chars().take(column.x as usize).all(|c| c == ' '));
            assert!(line.chars().skip(column.right() as usize).all(|c| c == ' '));
        }
    }

    #[test]
    fn reading_resumes_on_the_saved_page_and_page_changes_are_reported() {
        let pages = Rc::new(RefCell::new(Vec::new()));
        let heard = pages.clone();
        let options = ViewerOptions {
            start_page: Some(2),
            on_page: Box::new(move |p| heard.borrow_mut().push(p)),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&["Alpha", "Bravo", "Charlie"]), 120, 30, options);
        assert!(s.draw().contains("Bravo"));
        s.press(KeyCode::Char('l'));
        assert_eq!(
            *pages.borrow(),
            vec![Progress::of(2, 3), Progress::of(3, 3)]
        );
    }

    #[test]
    fn a_document_without_pages_resumes_at_its_line_at_any_width() {
        let text: String = (1..=80).map(|i| format!("Line {i}\n\n")).collect();
        let places = Rc::new(RefCell::new(Vec::new()));
        let heard = places.clone();
        let options = ViewerOptions {
            on_scroll: Box::new(move |p| heard.borrow_mut().push(p)),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(Doc::whole("Notes", text.clone()), 120, 30, options);
        s.press(KeyCode::Char(' '));
        // The text alone: wide screens dither their margins with half blocks.
        let frame = s.draw().replace(['▀', '▄'], " ");
        let top = frame
            .lines()
            .find(|l| !l.trim().is_empty())
            .expect("a line shows")
            .trim()
            .to_owned();
        s.app.report_scroll(true);
        let place = *places.borrow().last().expect("a place was heard");
        assert!(place.percent > 0, "{place:?}");

        let options = ViewerOptions {
            start_anchor: Some(place.anchor),
            ..ViewerOptions::default()
        };
        let mut again = Screen::new(Doc::whole("Notes", text), 80, 30, options);
        let frame = again.draw();
        assert_eq!(
            frame.lines().find(|l| !l.trim().is_empty()).map(str::trim),
            Some(top.as_str()),
            "{frame}"
        );
    }

    #[test]
    fn resizing_keeps_the_source_anchor_when_wide_text_reflows() {
        let text = "one two three four five six seven eight nine ten ".repeat(300);
        for (paged, before, after, width) in [(false, 160, 44, 40), (true, 90, 80, 76)] {
            let doc = if paged {
                book(&["Before", &text, "After"])
            } else {
                Doc::whole("Notes", text.clone())
            };
            let mut s = Screen::new(
                doc,
                before,
                30,
                ViewerOptions {
                    max_text_width: 150,
                    start_page: Some(2),
                    ..ViewerOptions::default()
                },
            );
            assert_eq!(s.app.mode, Mode::Scroll);
            s.press(KeyCode::Char(' '));
            let anchor = s.app.screen_top();
            let rows = s.app.laid(anchor.page).rows.len();
            assert!(anchor.offset > 76);
            s.terminal.backend_mut().resize(after, 30);
            s.draw();
            assert_eq!(s.app.column.width, width);
            assert_eq!(s.app.current, anchor.page);
            assert!(s.app.laid(anchor.page).rows.len() > rows);
            assert_eq!(s.app.screen_row(anchor.page, anchor.offset), Some(0));
        }
    }

    fn translating(script: &str, noted: bool) -> ViewerOptions {
        ViewerOptions {
            translate: Some(translate::Engine::Command(vec![
                "sh".into(),
                "-c".into(),
                script.into(),
            ])),
            translate_noted: noted,
            ..ViewerOptions::default()
        }
    }

    /// The offset of the first block of the page's text that reads `words`.
    fn block_at(s: &mut Screen, words: &str) -> usize {
        let laid = s.app.laid(s.app.current);
        let text: String = laid.text.iter().collect();
        text.find(words)
            .map(|byte| text[..byte].chars().count())
            .expect(words)
    }

    #[test]
    fn a_translation_that_comes_in_above_the_screen_keeps_the_block_read() {
        // The long first block is a chunk of its own; its translation is twice as long.
        let top = "top ".repeat(300).trim_end().to_owned();
        let lines: String = (1..=40).map(|i| format!("\n\nLine {i}")).collect();
        let script = r#"input=$(cat); case "$input" in top*) sleep 1; printf '%s\n\n%s' "$input" "$input";; *) printf %s "$input";; esac"#;
        let mut s = Screen::new(
            Doc::whole("Notes", format!("{top}{lines}")),
            120,
            30,
            translating(script, true),
        );
        s.press(KeyCode::Char('w'));
        s.app.offset = s.app.laid(0).locate(block_at(&mut s, "Line 20")).0 + 1 - 3;
        s.draw();
        let at = block_at(&mut s, "Line 20");
        let before = s.app.screen_row(0, at).expect("the block is on screen");
        let rows = s.app.laid(0).rows.len();
        // The lines come back first and the long block after.
        while s.app.translator.as_ref().is_some_and(|t| t.busy()) {
            s.app.receive_layout_updates();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        s.draw();
        assert!(
            s.app.laid(0).rows.len() > rows,
            "the translation should be longer"
        );
        let at = block_at(&mut s, "Line 20");
        assert_eq!(s.app.screen_row(0, at), Some(before));
    }

    #[test]
    fn switching_the_translation_keeps_the_block_read() {
        let text: String = (1..=60).map(|i| format!("Line {i}\n\n")).collect();
        let mut s = Screen::new(Doc::whole("Notes", text), 120, 30, translating("cat", true));
        s.app.offset = s.app.laid(0).locate(block_at(&mut s, "Line 30")).0 + 1;
        s.draw();
        let at = block_at(&mut s, "Line 30");
        let before = s.app.screen_row(0, at).expect("the block is on screen");
        s.press(KeyCode::Char('w'));
        s.press(KeyCode::Char('w'));
        assert_eq!(s.app.translation, translate::Mode::Both);
        let at = block_at(&mut s, "Line 30");
        assert_eq!(s.app.screen_row(0, at), Some(before));
    }

    #[test]
    fn the_first_w_says_where_the_text_goes_and_translates_on_the_next() {
        let noted = Rc::new(RefCell::new(0));
        let heard = noted.clone();
        let mut options = translating("cat", false);
        options.on_translate_noted = Box::new(move || *heard.borrow_mut() += 1);
        let mut s = Screen::new(Doc::whole("Notes", "hello"), 120, 30, options);
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE);
        s.app.key(key, &mut s.history);
        s.app.key(key, &mut s.history);
        assert_eq!(*noted.borrow(), 0);
        assert_eq!(s.app.translation, translate::Mode::Original);
        let frame = s.draw();
        assert!(
            frame.contains("Send text to") && frame.contains("sh"),
            "{frame}"
        );
        s.app.key(
            KeyEvent {
                kind: KeyEventKind::Repeat,
                ..key
            },
            &mut s.history,
        );
        assert_eq!(s.app.translation, translate::Mode::Original);
        s.press(KeyCode::Char('w'));
        assert_eq!(s.app.translation, translate::Mode::Translated);
        assert_eq!(*noted.borrow(), 1);
    }

    fn finish_translating(s: &mut Screen) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while s.app.translator.as_ref().unwrap().busy() {
            assert!(Instant::now() < deadline, "translation did not finish");
            s.app.receive_layout_updates();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn find_does_not_translate_pages_it_only_scans() {
        let mut s = Screen::new(
            book(&["First page", "Second page", "Third page"]),
            120,
            30,
            translating("tr a-z A-Z", true),
        );
        s.press(KeyCode::Char('w'));
        finish_translating(&mut s);
        search(&mut s, "missing word");
        assert!(!s.app.translator.as_ref().unwrap().busy());
        assert_eq!(
            s.app.laid(1).text.iter().collect::<String>(),
            "Second page\n"
        );
        assert_eq!(s.app.bookmark_label(0), "First page");
    }

    #[test]
    fn narration_waits_for_the_next_pages_translation() {
        let mut s = Screen::new(
            book(&["First page", "Second page"]),
            120,
            30,
            aloud(translating("tr a-z A-Z", true)),
        );
        s.press(KeyCode::Char('w'));
        finish_translating(&mut s);
        // Simulate the narrator requesting its next page before the reader turns.
        let next = Spot { page: 1, offset: 0 };
        s.app.narrator.start(next);
        s.app.narrate();
        assert_eq!(s.app.narrator.wants().unwrap().0, next);
        finish_translating(&mut s);
        s.app.narrate();
        assert_ne!(s.app.narrator.wants().map(|(spot, _)| spot), Some(next));
        assert_eq!(
            s.app.laid(1).text.iter().collect::<String>(),
            "SECOND PAGE\n"
        );
    }

    #[test]
    fn a_clipped_translation_destination_cannot_be_confirmed() {
        let mut options = translating("cat", false);
        options.translate = Some(translate::Engine::Command(vec![
            "/example/long-translation-program".into(),
        ]));
        let mut s = Screen::new(Doc::whole("Notes", "hello"), 12, 16, options);
        s.press(KeyCode::Char('w'));
        s.press(KeyCode::Char('w'));
        assert!(!s.app.options.translate_noted);
        assert_eq!(s.app.translation, translate::Mode::Original);
        s.terminal.backend_mut().resize(100, 20);
        let frame = s.draw();
        assert!(
            frame.contains("/example/long-translation-program"),
            "{frame}"
        );
        assert!(!s.app.options.translate_noted);
        s.press(KeyCode::Char('w'));
        assert!(s.app.options.translate_noted);
    }

    #[test]
    fn scrolling_reports_and_retries_a_failed_second_visible_page() {
        let mut s = Screen::new(
            book(&["first page", "second page"]),
            80,
            20,
            translating(
                r#"input=$(cat); case "$input" in second*) exit 1;; *) printf %s "$input" | tr a-z A-Z;; esac"#,
                true,
            ),
        );
        s.press(KeyCode::Char('w'));
        finish_translating(&mut s);
        let frame = s.draw();
        assert_eq!(s.app.current, 0);
        assert!(
            frame.contains("page 2") && frame.contains("FIRST PAGE"),
            "{frame}"
        );
        assert!(frame.contains("second page"), "{frame}");
        assert!(!s.app.translator.as_ref().unwrap().busy());
        s.press(KeyCode::Char('w'));
        let translator = s.app.translator.as_ref().unwrap();
        assert!(translator.busy());
        assert_eq!(translator.request(0, "first page"), (1, 1));
        assert!(!translator.has_failure(1, "second page"));
    }

    #[test]
    fn find_refreshes_without_jumping_to_an_old_match() {
        let body = format!(
            "needle\n\n{}\n\nMarker\n\n{}",
            "first ".repeat(300),
            "tail ".repeat(400)
        );
        let mut s = Screen::new(
            Doc::whole("Notes", body),
            120,
            20,
            translating("tr a-z A-Z", true),
        );
        s.press(KeyCode::Char('w'));
        search(&mut s, "needle");
        let at = block_at(&mut s, "Marker");
        s.app.offset = s.app.laid(0).locate(at).0 + s.app.prefix(0);
        s.draw();
        finish_translating(&mut s);
        s.app.advance_search(Duration::from_secs(1));
        s.draw();
        let marker = block_at(&mut s, "MARKER");
        assert_eq!(s.app.screen_row(0, marker), Some(0));
        assert!(s.app.found_here().is_some());
    }

    #[test]
    fn translation_only_images_are_never_fetched_by_a_draw() {
        let url = "http://127.0.0.1:1/from-translation.png";
        let mut s = Screen::new(
            Doc::whole("Notes", "Original text"),
            120,
            20,
            translating(
                &format!("cat >/dev/null && printf '![translated]({url})'"),
                true,
            ),
        );
        s.press(KeyCode::Char('w'));
        finish_translating(&mut s);
        let frame = s.draw();
        assert!(frame.contains("image from translation omitted"), "{frame}");
        assert!(!s.app.remote.contains_key(url));
    }

    #[test]
    fn a_failed_bilingual_page_retries_before_narration_can_read_source() {
        let mut s = Screen::new(
            Doc::whole("Notes", "Page text"),
            120,
            20,
            aloud(translating("sleep .1; exit 1", true)),
        );
        s.press(KeyCode::Char('w'));
        s.press(KeyCode::Char('w'));
        finish_translating(&mut s);
        assert_eq!(s.app.translation, translate::Mode::Both);
        let translate = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE);
        let narrate = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        s.app.key(translate, &mut s.history);
        s.app.key(narrate, &mut s.history);
        s.app.narrate();
        assert_eq!(s.app.translation, translate::Mode::Both);
        assert!(s.app.pending_narration.is_some());
        assert!(!s.app.narrator.has_pending_passage(|_| true));
    }

    #[test]
    fn a_translated_list_preserves_the_selected_item_and_viewport() {
        let source = (1..=18)
            .map(|i| format!("{i}. Item {i} {}", "short ".repeat(18)))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut s = Screen::new(
            Doc::whole("Notes", source),
            120,
            12,
            aloud(translating(
                "sed 's/Item/Translated/;s/short/longer/g'",
                true,
            )),
        );
        let selected = block_at(&mut s, "Item 8 ");
        s.app.offset = s.app.laid(0).locate(selected).0 + s.app.prefix(0);
        s.draw();
        s.press(KeyCode::Char('w'));
        s.app.selection = Some(Selection {
            anchor: TextPos {
                page: 0,
                offset: selected,
            },
            head: TextPos {
                page: 0,
                offset: selected + 4,
            },
        });
        s.press(KeyCode::Char('a'));
        assert!(s.app.pending_narration.is_some());
        finish_translating(&mut s);
        s.draw();
        let translated = block_at(&mut s, "Translated 8 ");
        assert_eq!(s.app.screen_row(0, translated), Some(0));
        s.app.narrate();
        assert_eq!(s.app.narrator.here().unwrap().offset, translated);
    }

    #[test]
    fn find_keeps_its_query_when_a_translation_arrives_mid_search() {
        let mut s = Screen::new(
            book(&["uno", "dos", "Buscar"]),
            120,
            30,
            translating("tr a-z A-Z", true),
        );
        s.press(KeyCode::Char('w'));
        s.app.search = Some(Search {
            query: Query::new("Buscar").unwrap(),
            seek: Seek::Seeking {
                direction: Direction::Forward,
                from: TextPos { page: 1, offset: 0 },
                step: 1,
            },
        });
        finish_translating(&mut s);
        assert!(matches!(
            s.app.search.as_ref().map(|search| search.seek),
            Some(Seek::Seeking { step: 0, .. })
        ));
        s.app.advance_search(Duration::from_secs(1));
        assert_eq!(s.app.found_here().unwrap().page, 2);
    }

    #[test]
    fn narration_waits_at_the_selected_paragraph_and_uses_its_translation() {
        let mut s = Screen::new(
            Doc::whole("Notes", "Beginning.\n\nSelected paragraph."),
            120,
            30,
            aloud(translating("tr a-z A-Z", true)),
        );
        s.press(KeyCode::Char('w'));
        let start = block_at(&mut s, "Selected paragraph.");
        s.app.selection = Some(Selection {
            anchor: TextPos {
                page: 0,
                offset: start,
            },
            head: TextPos {
                page: 0,
                offset: start + 8,
            },
        });
        s.press(KeyCode::Char('a'));
        assert!(s.app.pending_narration.is_some());
        finish_translating(&mut s);
        listen(&mut s, 0.0);
        assert_eq!(marked(&mut s), "SELECTED");
    }

    #[test]
    fn an_image_and_translation_arriving_together_keep_the_paired_paragraph() {
        let url = "https://example.invalid/image.png";
        let body = format!(
            "![image]({url})\n\n{}\n\nSecond paragraph\n\n{}",
            "middle ".repeat(200),
            "tail ".repeat(800)
        );
        let mut app = App::new(
            Doc::whole("Notes", body),
            translating(
                "sed 's/middle/middle middle middle/g; s/Second paragraph/Translated paragraph/; s/tail/end/g'",
                true,
            ),
            Picker::halfblocks(),
        );
        app.remote.insert(url.to_owned(), Remote::Loading);
        let mut s = Screen {
            app,
            terminal: Terminal::new(TestBackend::new(120, 20)).unwrap(),
            history: ReaderHistory::default(),
        };
        s.draw();
        let at = block_at(&mut s, "Second paragraph");
        s.app.offset = s.app.laid(0).locate(at).0 + s.app.prefix(0);
        s.draw();
        s.press(KeyCode::Char('w'));
        let deadline = Instant::now() + Duration::from_secs(5);
        while s.app.translator.as_ref().unwrap().busy() {
            assert!(Instant::now() < deadline);
            // Supply an image on every tick so it coincides with a chunk answer.
            s.app
                .fetched_tx
                .send((url.to_owned(), Some(RgbaImage::new(4, 80))))
                .unwrap();
            s.app.receive_layout_updates();
            s.draw();
            std::thread::sleep(Duration::from_millis(5));
        }
        s.draw();
        let translated = block_at(&mut s, "Translated paragraph");
        let row = s.app.laid(0).locate(translated).0 + s.app.prefix(0);
        assert_eq!(
            s.app.screen_row(0, translated),
            Some(0),
            "viewport starts at row {}, translated paragraph is at row {}",
            s.app.offset,
            row,
        );
    }

    #[test]
    fn a_repeated_paragraph_keeps_its_source_occurrence_and_history_position() {
        let middle = "middle ".repeat(190);
        let tail = "End paragraph. ".repeat(350);
        let markdown = format!("Repeated\n\n{middle}\n\nRepeated\n\n{tail}");
        let mut options = translating(
            r#"input=$(cat); case "$input" in middle*) sleep .2; printf '%s %s %s' "$input" "$input" "$input";; *) printf %s "$input";; esac"#,
            true,
        );
        options.picture_path = Some("reading.md".into());
        let mut s = Screen::new(Doc::whole("Notes", markdown), 120, 15, options);
        let row = |s: &Screen| {
            s.app.laid[&0]
                .blocks()
                .filter(|(_, text, _)| text.iter().collect::<String>() == "Repeated")
                .last()
                .unwrap()
                .2
        };
        let source_row = row(&s);
        s.app.offset = source_row + s.app.prefix(0);
        s.draw();
        s.press(KeyCode::Char('w'));
        finish_translating(&mut s);
        s.draw();
        assert!(row(&s) > source_row);
        assert_eq!(s.app.offset, row(&s) + s.app.prefix(0));
        let viewport = s.app.reading_location().unwrap().viewport;
        assert_eq!(viewport.offset, source_row + s.app.prefix(0));
        assert!(
            viewport
                .anchor
                .unwrap()
                .excerpt
                .starts_with(&"Repeated".chars().collect::<Vec<_>>())
        );
    }

    #[test]
    fn without_translate_settings_w_and_help_name_the_setup_command() {
        let mut s = Screen::new(
            Doc::whole("Notes", "hello"),
            120,
            60,
            ViewerOptions::default(),
        );
        let frame = s.press(KeyCode::Char('w'));
        assert!(
            frame.contains("run `leaf config translate` to set up translation"),
            "{frame}"
        );
        let frame = s.press(KeyCode::Char('?'));
        assert!(
            frame.contains("translate (run leaf config translate first)"),
            "{frame}"
        );
    }

    #[test]
    fn a_translation_is_off_until_w_is_pressed() {
        let mut s = Screen::new(
            Doc::whole("Notes", "hello"),
            120,
            30,
            translating("exit 1", true),
        );
        assert_eq!(s.app.translation, translate::Mode::Original);
        assert!(!s.app.translator.as_ref().unwrap().busy());
        assert!(s.draw().contains("hello"));
    }

    #[test]
    fn space_finishes_a_long_page_before_turning_it() {
        let long: String = (1..=60).map(|i| format!("Line {i}\n\n")).collect();
        let mut s = Screen::new(
            book(&[&long, "Next page"]),
            120,
            30,
            ViewerOptions::default(),
        );
        let frame = s.press(KeyCode::Char(' '));
        assert!(
            !frame.contains("Next page") && frame.contains("1 / 2"),
            "{frame}"
        );
        let mut frame = frame;
        for _ in 0..10 {
            if frame.contains("Next page") {
                break;
            }
            frame = s.press(KeyCode::Char(' '));
        }
        assert!(frame.contains("Next page"), "{frame}");
        let frame = s.press(KeyCode::Char('b'));
        assert!(
            frame.contains("Line 60"),
            "b goes back to the end of the previous page: {frame}"
        );
    }

    #[test]
    fn the_wheel_scrolls_through_to_the_next_and_previous_page() {
        let long: String = (1..=60).map(|i| format!("Line {i}\n\n")).collect();
        let mut s = Screen::new(
            book(&[&long, "Next page"]),
            120,
            30,
            ViewerOptions::default(),
        );
        let mut frame = s.draw();
        for _ in 0..60 {
            if frame.contains("Next page") {
                break;
            }
            frame = s.mouse(MouseEventKind::ScrollDown, 60, 10);
        }
        assert!(
            frame.contains("Next page") && frame.contains("2 / 2"),
            "{frame}"
        );
        let frame = s.mouse(MouseEventKind::ScrollUp, 60, 10);
        assert!(
            frame.contains("Line 60") && frame.contains("1 / 2"),
            "the wheel goes back to the end of the previous page: {frame}"
        );
    }

    #[test]
    fn m_bookmarks_the_page_and_the_list_turns_back_to_it() {
        let saved = Rc::new(RefCell::new(Vec::new()));
        let heard = saved.clone();
        let options = ViewerOptions {
            on_bookmarks: Box::new(move |b| *heard.borrow_mut() = b.to_vec()),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&["Alpha", "Bravo text", "Charlie"]), 120, 30, options);
        s.draw();
        s.press(KeyCode::Char('l'));
        assert!(s.press(KeyCode::Char('m')).contains("bookmarked"));
        assert_eq!(
            *saved.borrow(),
            vec![Bookmark {
                position: 1,
                label: "Bravo text".into()
            }]
        );
        s.press(KeyCode::Char('G'));
        let list = s.press(KeyCode::Char('\''));
        assert!(
            list.contains("Bookmarks") && list.contains("Bravo text"),
            "{list}"
        );
        let frame = s.press(KeyCode::Enter);
        assert!(
            frame.contains("Bravo text") && frame.contains("2 / 3"),
            "{frame}"
        );
        s.press(KeyCode::Char('m'));
        assert!(saved.borrow().is_empty());
    }

    #[test]
    fn text_bookmarks_reopen_at_their_paragraphs_after_reflow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("leaf.db");
        let mut store = crate::progress::Store::open(&path).unwrap();
        let key = "https://example.com/article";
        let url = key.parse().unwrap();
        let (first, second) = ("First marked paragraph", "Second marked paragraph");
        let filler = "A few words to wrap across the screen. ".repeat(20);
        let text = format!("{filler}\n\n{first}. {filler}\n\n{second}. {filler}\n\n{filler}");
        let article = || crate::markdown::from_url("Article".into(), &text, &url);
        let mut screen = Screen::new(
            article(),
            44,
            12,
            ViewerOptions {
                on_bookmarks: Box::new(move |b| store.save_bookmarks(key, false, b).unwrap()),
                ..ViewerOptions::default()
            },
        );
        for title in [first, second] {
            let title: Vec<char> = title.chars().collect();
            let laid = screen.app.laid(0);
            let anchor = laid
                .text
                .windows(title.len())
                .position(|text| text == title.as_slice())
                .unwrap();
            screen.app.scroll_to_anchor(anchor);
            screen.app.scroll_by(2);
            assert!(screen.press(KeyCode::Char('m')).contains("bookmarked"));
        }
        drop(screen);

        let store = crate::progress::Store::open(&path).unwrap();
        let mut reopened = Screen::new(
            article(),
            90,
            12,
            ViewerOptions {
                bookmarks: store.load_bookmarks(key, false).unwrap(),
                ..ViewerOptions::default()
            },
        );
        let list = reopened.press(KeyCode::Char('\''));
        assert!(list.contains(first) && list.contains(second), "{list}");
        let frame = reopened.press(KeyCode::Enter);
        assert!(frame.lines().next().unwrap().contains(first), "{frame}");
        reopened.press(KeyCode::Char('\''));
        reopened.press(KeyCode::Char('j'));
        let frame = reopened.press(KeyCode::Enter);
        assert!(frame.lines().next().unwrap().contains(second), "{frame}");
    }

    #[test]
    fn text_bookmarks_survive_a_heading_switching_to_large_letters() {
        let text = format!(
            "# HHHHHHHHHH\n\nTarget.\n\nNext paragraph.\n\n{}",
            "More text.\n\n".repeat(20)
        );
        let url = "https://example.com/article".parse().unwrap();
        let article = || crate::markdown::from_url("Article".into(), &text, &url);
        // The reader reserves four terminal columns for its margins.
        for (before, after) in [(42, 44), (44, 42)] {
            let mut screen = Screen::new(article(), before, 12, ViewerOptions::default());
            let laid = screen.app.laid(0);
            assert_eq!(laid.big_headings.len(), usize::from(before == 44));
            let target: Vec<char> = "Target.".chars().collect();
            let offset = laid
                .text
                .windows(target.len())
                .position(|w| w == target)
                .unwrap();
            screen.app.scroll_to_anchor(offset);
            screen.press(KeyCode::Char('m'));
            assert_eq!(screen.app.bookmarks[0].label, "Target.");

            let mut reopened = Screen::new(
                article(),
                after,
                12,
                ViewerOptions {
                    bookmarks: screen.app.bookmarks,
                    ..ViewerOptions::default()
                },
            );
            reopened.press(KeyCode::Char('\''));
            let frame = reopened.press(KeyCode::Enter);
            assert!(frame.lines().next().unwrap().contains("Target."), "{frame}");
        }
    }

    #[test]
    fn a_heading_bookmark_can_be_toggled_after_it_becomes_large() {
        let text = "# HHHHHHHHHH\n\nTarget.\n\nNext paragraph.";
        let url = "https://example.com/article".parse().unwrap();
        let article = || crate::markdown::from_url("Article".into(), text, &url);

        let mut narrow = Screen::new(article(), 42, 12, ViewerOptions::default());
        narrow.press(KeyCode::Char('m'));
        assert_eq!(narrow.app.bookmarks[0].position, 0);

        let mut wide = Screen::new(
            article(),
            44,
            12,
            ViewerOptions {
                bookmarks: narrow.app.bookmarks,
                ..ViewerOptions::default()
            },
        );
        wide.press(KeyCode::Char('\''));
        assert!(wide.press(KeyCode::Enter).contains("bookmarked"));
        wide.press(KeyCode::Char('m'));
        assert!(wide.app.bookmarks.is_empty());

        wide.press(KeyCode::Char('m'));
        assert_eq!(wide.app.bookmarks[0].position, 0);
        assert_eq!(wide.app.bookmarks[0].label, "HHHHHHHHHH");
    }

    #[test]
    fn a_bookmark_is_removed_from_the_list_with_x() {
        let saved = Rc::new(RefCell::new(Vec::new()));
        let heard = saved.clone();
        let options = ViewerOptions {
            bookmarks: vec![
                Bookmark {
                    position: 0,
                    label: "Alpha".into(),
                },
                Bookmark {
                    position: 2,
                    label: "Charlie".into(),
                },
            ],
            on_bookmarks: Box::new(move |b| *heard.borrow_mut() = b.to_vec()),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&["Alpha", "Bravo", "Charlie"]), 120, 30, options);
        s.draw();
        s.press(KeyCode::Char('\''));
        s.press(KeyCode::Char('j'));
        let list = s.press(KeyCode::Char('x'));
        assert_eq!(
            *saved.borrow(),
            vec![Bookmark {
                position: 0,
                label: "Alpha".into()
            }]
        );
        assert!(!list.contains("Charlie"), "{list}");
    }

    fn picture_folder(names: &[&str], tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leaf-nav-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in names {
            RgbaImage::from_pixel(4, 4, image::Rgba([9, 9, 9, 255]))
                .save_with_format(dir.join(name), image::ImageFormat::Bmp)
                .unwrap();
        }
        dir.canonicalize().unwrap()
    }

    fn picture_screen(path: &Path) -> Screen {
        let options = ViewerOptions {
            source: Some(path.display().to_string()),
            picture_path: Some(path.to_path_buf()),
            ..ViewerOptions::default()
        };
        Screen::new(picture::open(path).unwrap(), 100, 30, options)
    }

    #[test]
    fn standalone_pictures_zoom_past_the_pane_and_pan_back_to_fit() {
        let dir = picture_folder(&["raster.bmp"], "zoom");
        let svg = dir.join("drawing.svg");
        std::fs::write(
            &svg,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 80"><rect width="160" height="80"/></svg>"#,
        )
        .unwrap();
        for path in [svg, dir.join("raster.bmp")] {
            let mut s = picture_screen(&path);
            let fit = s.app.laid(0).figures[0].clone();
            assert!(fit.cols <= s.app.column.width && fit.rows < s.app.view_height);
            s.press(KeyCode::Char('='));
            assert!(s.app.laid(0).figures[0].cols > fit.cols);
            for _ in 0..4 {
                s.tap(KeyCode::Char('+'));
            }
            s.draw();
            assert!(s.app.laid(0).figures[0].cols > s.app.column.width);
            let slice = s.app.protocols.keys().next().unwrap().clone();
            assert!(slice.left > 0 && slice.visible_cols < slice.cols);
            s.key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
            s.draw();
            assert!(s.app.protocols.keys().next().unwrap().left > slice.left);
            assert!(s.app.go.is_none());
            let top = s.app.prefix(0) + s.app.laid(0).figures[0].top;
            for _ in 0..=top {
                s.tap(KeyCode::Down);
            }
            s.draw();
            let scrolled = s.app.protocols.keys().next().unwrap().clone();
            assert!(scrolled.from > slice.from);
            let x = s.app.column.x + 20;
            s.mouse(MouseEventKind::Down(MouseButton::Left), x, 12);
            s.mouse(MouseEventKind::Drag(MouseButton::Left), x - 4, 8);
            s.mouse(MouseEventKind::Up(MouseButton::Left), x - 4, 8);
            let dragged = s.app.protocols.keys().next().unwrap();
            assert!(dragged.left > scrolled.left && dragged.from > scrolled.from);
            assert!(matches!(s.app.drag, Drag::Idle));
            s.press(KeyCode::Char('-'));
            assert!(s.app.laid(0).figures[0].cols < slice.cols);
            s.press(KeyCode::Char('0'));
            assert_eq!(s.app.laid(0).figures[0], fit);
            assert_eq!(s.app.offset, 0);
            assert_eq!(s.app.image_pan, 0);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn zooming_an_original_page_leaves_the_text_column_in_place() {
        struct OriginalPage;

        impl crate::doc::Source for OriginalPage {
            fn page(&self, _: usize) -> Rc<str> {
                "![](leaf-image:page)\n\nSpeaker notes".into()
            }
            fn image_size(&self, _: &str) -> Option<(u32, u32)> {
                Some((render::PAGE_PIXELS, 800))
            }
            fn decode(&self, _: &str, width: u32) -> Option<RgbaImage> {
                Some(RgbaImage::from_pixel(
                    width,
                    width / 2,
                    image::Rgba([0, 0, 255, 255]),
                ))
            }
            fn is_page(&self, _: &str) -> bool {
                true
            }
            fn look(&self) -> Option<crate::doc::Look> {
                Some(crate::doc::Look::Original)
            }
        }

        let mut s = Screen::new(
            Doc {
                source: Box::new(OriginalPage),
                ..book(&[""])
            },
            100,
            30,
            ViewerOptions::default(),
        );
        let column = s.app.column;
        let before = s.app.laid(0);
        s.press(KeyCode::Char('+'));
        let zoomed = s.app.laid(0);
        assert!(zoomed.figures[0].cols > column.width);
        assert_eq!(s.app.column, column);
        assert_eq!(zoomed.text, before.text);
        s.press(KeyCode::Down);
        s.press(KeyCode::Char('0'));
        assert_eq!(s.app.laid(0).figures, before.figures);
        assert_eq!(s.app.offset, 0);
    }

    #[test]
    fn terminal_font_zoom_magnifies_the_picture_in_the_same_pane() {
        let dir = picture_folder(&["picture.bmp"], "terminal-zoom");
        let mut s = picture_screen(&dir.join("picture.bmp"));
        s.app.kitty = Some(Kitty::default());
        let resize = |s: &mut Screen, columns, rows, cell_width, cell_height| {
            s.app.observe_image_window(WindowSize {
                columns,
                rows,
                width: columns * cell_width,
                height: rows * cell_height,
            });
            s.terminal.backend_mut().resize(columns, rows);
            s.draw();
            u32::from(s.app.laid(0).figures[0].cols) * u32::from(cell_width)
        };

        let fit = resize(&mut s, 100, 30, 20, 40);
        let enlarged = resize(&mut s, 90, 27, 22, 44);
        assert!(enlarged > fit * 105 / 100, "image width {fit} → {enlarged}");
        let reset = resize(&mut s, 100, 30, 20, 40);
        assert_eq!(reset, fit);
        let narrowed = resize(&mut s, 42, 30, 20, 40);
        assert!(narrowed < fit);
        assert_eq!(s.app.terminal_zoom, 1.0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scrolling_zooms_a_picture_and_resizing_keeps_the_picture_in_place() {
        let dir = picture_folder(&["picture.bmp"], "canvas-scroll");
        let mut s = picture_screen(&dir.join("picture.bmp"));
        let fit = s.app.laid(0).figures[0].cols;
        s.mouse(MouseEventKind::ScrollUp, 50, 10);
        assert!(s.app.laid(0).figures[0].cols > fit);
        s.mouse(MouseEventKind::ScrollDown, 50, 10);
        assert_eq!(s.app.laid(0).figures[0].cols, fit);
        for _ in 0..5 {
            s.tap(KeyCode::Char('+'));
        }
        s.draw();
        s.terminal.backend_mut().resize(100, 25);
        s.draw();
        assert_eq!(s.app.offset, 0);
        s.app.scroll_by(12);
        s.draw();
        let before = s.app.picture_position().unwrap();
        s.terminal.backend_mut().resize(100, 23);
        s.draw();
        let after = s.app.picture_position().unwrap();
        assert_eq!(
            after.offset - after.top,
            (before.offset - before.top) * usize::from(after.rows) / usize::from(before.rows)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_resize_frees_the_old_picture_upload_and_sends_a_new_one() {
        let dir = picture_folder(&["picture.bmp"], "canvas-resize-free");
        let mut app = App::new(
            picture::open(&dir.join("picture.bmp")).unwrap(),
            ViewerOptions::default(),
            Picker::halfblocks(),
        );
        app.kitty = Some(Kitty::default());
        let mut output = FrameOutput::default();
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 100, 30)),
        };
        let mut terminal =
            Terminal::with_options(CrosstermBackend::new(output.clone()), options).unwrap();
        let mut frame = |app: &mut App| {
            let mut bytes = Vec::new();
            app.present_frame(&mut terminal, &mut output, &mut bytes)
                .unwrap();
            String::from_utf8(bytes).unwrap()
        };
        frame(&mut app);
        let old = app.canvas.as_ref().unwrap().image.id;
        app.resized(100);
        let after = frame(&mut app);
        assert!(after.contains(&format!("a=d,d=I,i={old},")), "{after:?}");
        assert!(after.contains("a=t,"), "{after:?}");
        assert_ne!(app.canvas.as_ref().unwrap().image.id, old);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn resize_sends_the_clear_and_replacement_picture_in_one_update() {
        let dir = picture_folder(&["pixel.bmp"], "canvas-redraw");
        let path = dir.join("pixel.bmp");
        RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
            .save(&path)
            .unwrap();
        let mut app = App::new(
            picture::open(&path).unwrap(),
            ViewerOptions::default(),
            Picker::halfblocks(),
        );
        app.kitty = Some(Kitty::default());
        app.image_zoom = 5 * IMAGE_KEY_STEP;
        app.resized(100);
        let mut output = FrameOutput::default();
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 100, 30)),
        };
        let mut terminal =
            Terminal::with_options(CrosstermBackend::new(output.clone()), options).unwrap();
        let mut bytes = Vec::new();
        app.present_frame(&mut terminal, &mut output, &mut bytes)
            .unwrap();
        let frame = String::from_utf8(bytes).unwrap();
        assert!(frame.starts_with("\x1b[?2026h") && frame.ends_with("\x1b[?2026l"));
        let clear = frame.find("\x1b[2J").unwrap();
        let place = frame.find("\x1b_Ga=p").unwrap();
        assert!(clear < place);
        assert_eq!(app.placements[0].1.width, app.column.width);
        assert!(output.0.borrow().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn going_to_the_bottom_right_after_a_zoom_lands_on_the_new_bottom() {
        let dir = picture_folder(&["picture.bmp"], "canvas-last");
        let mut s = picture_screen(&dir.join("picture.bmp"));
        for _ in 0..5 {
            s.tap(KeyCode::Char('+'));
        }
        s.press(KeyCode::Char('G'));
        let bottom = s.app.offset;
        s.press(KeyCode::Char('+'));
        // Stand, one step larger, where the bottom was, so going back down a
        // step and to the bottom lands on the offset the zoom saved.
        s.app.offset = bottom;
        s.draw();
        assert!(s.app.offset < s.app.max_offset());
        // Both keys arrive before the next frame.
        s.tap(KeyCode::Char('-'));
        s.tap(KeyCode::Char('G'));
        s.draw();
        assert_eq!(s.app.offset, bottom);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn zooming_and_panning_a_picture_move_its_crop_without_sending_pixels_again() {
        let dir = picture_folder(&[], "canvas-crop");
        let path = dir.join("drawing.svg");
        std::fs::write(
            &path,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 80"><rect width="160" height="80"/></svg>"#,
        )
        .unwrap();
        let mut app = App::new(
            picture::open(&path).unwrap(),
            ViewerOptions::default(),
            Picker::halfblocks(),
        );
        app.kitty = Some(Kitty::default());
        let mut output = FrameOutput::default();
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 100, 30)),
        };
        let mut terminal =
            Terminal::with_options(CrosstermBackend::new(output.clone()), options).unwrap();
        let mut frame = |app: &mut App| {
            let mut bytes = Vec::new();
            app.present_frame(&mut terminal, &mut output, &mut bytes)
                .unwrap();
            String::from_utf8(bytes).unwrap()
        };
        let first = frame(&mut app);
        assert_eq!(first.matches("a=t,").count(), 1, "{first:?}");
        let fit = app.placements[0].0.crop.unwrap();
        // The smallest halving of the picture's width that covers the figure.
        let shown = u32::from(app.laid(0).figures[0].cols) * u32::from(app.image_cell().0);
        let canvas = app.canvas.as_ref().unwrap();
        assert_eq!((fit.width, fit.height), canvas.size);
        assert!(canvas.width >= shown && canvas.width / 2 < shown, "{shown}");

        app.zoom_image(1);
        let zoomed = frame(&mut app);
        assert!(!zoomed.contains("a=t,"), "{zoomed:?}");
        assert!(zoomed.contains("a=p,i=1,"), "{zoomed:?}");
        let crop = app.placements[0].0.crop.unwrap();
        assert!(crop.width < fit.width && crop.x > 0, "{crop:?}");

        app.pan_image(4);
        let panned = frame(&mut app);
        assert!(!panned.contains("a=t,"), "{panned:?}");
        assert!(app.placements[0].0.crop.unwrap().x > crop.x);

        for _ in 0..12 {
            app.zoom_image(1);
        }
        let sharper = frame(&mut app);
        assert_eq!(sharper.matches("a=t,").count(), 1, "{sharper:?}");
        assert!(sharper.contains("a=d,d=I,i=1"), "{sharper:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keys_on_a_picture_ask_for_its_neighbour_in_the_folder() {
        let dir = picture_folder(&["a.bmp", "b.bmp", "c.bmp"], "keys");
        let middle = dir.join("b.bmp");
        let go = |code: KeyCode| {
            let mut s = picture_screen(&middle);
            s.press(code);
            assert!(s.app.quit, "{code:?} should close the current picture");
            let Some(Go::Neighbour { path, step }) = s.app.go else {
                panic!("{code:?} should ask for a neighbouring picture");
            };
            assert_eq!(path, middle, "{code:?}");
            step
        };
        for code in [KeyCode::Right, KeyCode::Char('l'), KeyCode::Char('n')] {
            assert_eq!(go(code), 1, "{code:?}");
        }
        for code in [KeyCode::Left, KeyCode::Char('h'), KeyCode::Char('p')] {
            assert_eq!(go(code), -1, "{code:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_picture_shows_its_place_among_the_pictures_in_its_folder() {
        let dir = picture_folder(&["a.bmp", "b.bmp", "c.bmp"], "place");
        let mut s = picture_screen(&dir.join("b.bmp"));
        let frame = s.draw();
        assert!(frame.contains("2 / 3"), "{frame}");
        let help = s.press(KeyCode::Char('?'));
        assert!(help.contains("next picture in the folder"), "{help}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_lone_picture_does_not_navigate() {
        let dir = picture_folder(&["only.bmp"], "lone");
        let mut s = picture_screen(&dir.join("only.bmp"));
        s.press(KeyCode::Right);
        assert!(s.app.go.is_none() && !s.app.quit);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn holding_x_removes_only_one_bookmark() {
        let saved = Rc::new(RefCell::new(Vec::new()));
        let heard = saved.clone();
        let options = ViewerOptions {
            bookmarks: vec![
                Bookmark {
                    position: 0,
                    label: "Alpha".into(),
                },
                Bookmark {
                    position: 2,
                    label: "Charlie".into(),
                },
            ],
            on_bookmarks: Box::new(move |b| *heard.borrow_mut() = b.to_vec()),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&["Alpha", "Bravo", "Charlie"]), 120, 30, options);
        s.draw();
        s.press(KeyCode::Char('\''));
        s.press(KeyCode::Char('x'));
        s.key(KeyEvent {
            code: KeyCode::Char('x'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Repeat,
            state: KeyEventState::NONE,
        });
        assert_eq!(
            *saved.borrow(),
            vec![Bookmark {
                position: 2,
                label: "Charlie".into()
            }]
        );
    }

    #[test]
    fn the_key_list_shows_on_question_mark_and_closes_without_quitting() {
        let mut s = Screen::new(book(&["Alpha", "Bravo"]), 120, 30, ViewerOptions::default());
        assert!(!s.draw().contains("quit"));
        for close in [KeyCode::Esc, KeyCode::Char('?'), KeyCode::Char('q')] {
            let frame = s.press(KeyCode::Char('?'));
            assert!(
                frame.contains("Keys") && frame.contains("go to page") && frame.contains("quit"),
                "{frame}"
            );
            assert!(!s.press(close).contains("go to page"));
            assert!(!s.app.quit);
        }
    }

    #[test]
    fn a_rebound_key_acts_and_shows_in_the_key_list() {
        let config: crate::config::Config =
            toml::from_str("[keys.reader]\nquit = \"x\"\nhelp = \"f1\"").unwrap();
        let options = ViewerOptions {
            keys: config.keys,
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&["Alpha", "Bravo"]), 120, 30, options);
        assert!(!s.press(KeyCode::Char('?')).contains("Keys"));
        let frame = s.press(KeyCode::F(1));
        assert!(frame.contains("f1") && frame.contains("x"), "{frame}");
        s.press(KeyCode::Esc);
        s.press(KeyCode::Char('q'));
        assert!(!s.app.quit);
        s.press(KeyCode::Char('x'));
        assert!(s.app.quit);
    }

    #[test]
    fn go_to_page_takes_only_digits_within_the_book() {
        let mut s = Screen::new(
            book(&[
                "A1", "B2", "C3", "D4", "E5", "F6", "G7", "H8", "I9", "J10", "K11", "L12",
            ]),
            120,
            30,
            ViewerOptions::default(),
        );
        s.press(KeyCode::Char(':'));
        s.press(KeyCode::Char('1'));
        s.press(KeyCode::Char('3'));
        let frame = s.press(KeyCode::Char('2'));
        assert!(frame.contains("12▏ / 12"), "{frame}");
        let frame = s.press(KeyCode::Enter);
        assert!(
            frame.contains("L12") && frame.contains("12 / 12"),
            "{frame}"
        );
    }

    #[test]
    fn dragging_selects_text_copies_it_and_y_highlights_it() {
        let saved = Rc::new(RefCell::new(Vec::new()));
        let heard = saved.clone();
        let options = ViewerOptions {
            on_highlights: Box::new(move |h| *heard.borrow_mut() = h.to_vec()),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&["Some words to select here."]), 120, 30, options);
        let (x, y) = s.find("words");
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 5, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 5, y);
        assert_eq!(s.app.copy.as_deref(), Some("words"));
        s.press(KeyCode::Char('y'));
        assert_eq!(saved.borrow().len(), 1);
        assert_eq!(saved.borrow()[0].text, "words");
        let cell = &s.terminal.backend().buffer()[(x, y)];
        assert_eq!(cell.bg, Hue::Yellow.marker());
        // Selecting inside it and pressing y again clears it.
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 1, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 3, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 3, y);
        s.press(KeyCode::Char('y'));
        assert!(saved.borrow().is_empty());
    }

    #[test]
    fn a_number_key_paints_the_selection_and_recolors_a_highlight() {
        let saved = Rc::new(RefCell::new(Vec::new()));
        let heard = saved.clone();
        let options = ViewerOptions {
            on_highlights: Box::new(move |h| *heard.borrow_mut() = h.to_vec()),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&["Some words to select here."]), 120, 30, options);
        let (x, y) = s.find("words");
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 5, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 5, y);
        let frame = s.press(KeyCode::Char('3'));
        assert!(frame.contains("blue picked"));
        assert_eq!(s.terminal.backend().buffer()[(x, y)].bg, Hue::Blue.marker());
        // A selection inside it turns it pink, and new highlights stay pink.
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 1, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 2, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 2, y);
        s.press(KeyCode::Char('4'));
        assert_eq!(saved.borrow().len(), 1);
        assert_eq!(saved.borrow()[0].hue, Hue::Pink);
        assert_eq!(
            s.terminal.backend().buffer()[(x + 4, y)].bg,
            Hue::Pink.marker()
        );
        assert_eq!(s.app.hue, Hue::Pink);
    }

    /// A screen whose terminal takes kitty images, so ink can be drawn.
    fn inking(text: &str, options: ViewerOptions) -> Screen {
        let mut s = Screen::new(book(&[text]), 120, 30, options);
        s.app.kitty = Some(Kitty::default());
        s.draw();
        s
    }

    fn ink_on_screen(s: &Screen) -> Vec<Rect> {
        s.app
            .placements
            .iter()
            .filter(|(image, _)| image.layer == INK_LAYER)
            .map(|(_, rect)| *rect)
            .collect()
    }

    #[test]
    fn drawing_without_kitty_graphics_says_why_and_stays_selecting() {
        let mut s = Screen::new(book(&["Some words"]), 120, 30, ViewerOptions::default());
        let frame = s.press(KeyCode::Char('D'));
        assert!(frame.contains("drawing needs Kitty graphics"));
        assert_eq!(s.app.tool, Tool::Select);
    }

    #[test]
    fn saved_ink_without_kitty_graphics_says_it_is_hidden() {
        let options = ViewerOptions {
            strokes: vec![Stroke::begin(0, 0, Hue::Red, Point { x: 0.5, y: 0.5 })],
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&["Some words"]), 120, 30, options);
        assert!(s.draw().contains("drawings here need Kitty graphics"));
    }

    #[test]
    fn a_stroke_shows_while_drawn_is_saved_and_follows_its_word_when_text_reflows() {
        let saved = Rc::new(RefCell::new(Vec::new()));
        let heard = saved.clone();
        let options = ViewerOptions {
            on_strokes: Box::new(move |s| *heard.borrow_mut() = s.to_vec()),
            ..ViewerOptions::default()
        };
        let text = format!("{}target here.", "word ".repeat(12));
        let mut s = inking(&text, options);
        s.press(KeyCode::Char('D'));
        s.press(KeyCode::Char('3'));
        let (x, y) = s.find("target");
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 5, y);
        assert_eq!(ink_on_screen(&s).len(), 1, "ink shows before letting go");
        assert!(saved.borrow().is_empty());
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 5, y);
        assert_eq!(saved.borrow().len(), 1);
        assert_eq!(saved.borrow()[0].hue, Hue::Blue);
        assert_eq!(saved.borrow()[0].points.len(), 2);
        let ink = ink_on_screen(&s)[0];
        let from_word =
            |rect: Rect, (x, y): (u16, u16)| (rect.x as i32 - x as i32, rect.y as i32 - y as i32);
        let before = from_word(ink, (x, y));

        // A narrower window wraps the word onto the next line; the ink goes with it.
        s.terminal.backend_mut().resize(60, 30);
        let moved = s.find("target");
        assert_ne!(moved, (x, y));
        assert_eq!(from_word(ink_on_screen(&s)[0], moved), before);
        assert!(s.draw().contains("pen blue"));
    }

    #[test]
    fn ink_on_a_document_without_pages_scrolls_with_its_line() {
        let text: String = (1..=80).map(|i| format!("Line {i}\n\n")).collect();
        let saved = Rc::new(RefCell::new(Vec::new()));
        let heard = saved.clone();
        let options = ViewerOptions {
            on_strokes: Box::new(move |s| *heard.borrow_mut() = s.to_vec()),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(Doc::whole("Notes", text), 120, 30, options);
        s.app.kitty = Some(Kitty::default());
        s.press(KeyCode::Char('D'));
        let (x, y) = s.find("Line 9");
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 4, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 4, y);
        assert_eq!(saved.borrow()[0].page, 0);
        let before = ink_on_screen(&s)[0];
        s.press(KeyCode::Char('j'));
        s.press(KeyCode::Char('j'));
        let (mx, my) = s.find("Line 9");
        assert_eq!(my, y - 2);
        let after = ink_on_screen(&s)[0];
        assert_eq!((after.x, after.y), (before.x + mx - x, before.y - 2));
    }

    #[test]
    fn the_eraser_rubs_out_a_stroke_it_passes_over() {
        let saved = Rc::new(RefCell::new(vec![Stroke::begin(
            0,
            0,
            Hue::Red,
            Point { x: 0.5, y: 0.5 },
        )]));
        let heard = saved.clone();
        let options = ViewerOptions {
            strokes: saved.borrow().clone(),
            on_strokes: Box::new(move |s| *heard.borrow_mut() = s.to_vec()),
            ..ViewerOptions::default()
        };
        let mut s = inking("Some words", options);
        assert_eq!(ink_on_screen(&s).len(), 1, "saved ink comes back");
        let (x, y) = s.find("Some");
        s.press(KeyCode::Char('e'));
        // Passing by a cell away leaves it.
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 3, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 3, y);
        assert_eq!(saved.borrow().len(), 1);
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 3, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x, y);
        assert!(saved.borrow().is_empty());
        assert!(ink_on_screen(&s).is_empty());
    }

    #[test]
    fn a_box_drawn_by_hand_is_saved_as_a_rectangle() {
        let saved = Rc::new(RefCell::new(Vec::new()));
        let heard = saved.clone();
        let options = ViewerOptions {
            on_strokes: Box::new(move |s| *heard.borrow_mut() = s.to_vec()),
            ..ViewerOptions::default()
        };
        let mut s = inking(&"Some words to draw around. ".repeat(20), options);
        s.press(KeyCode::Char('d'));
        let (x, y) = s.find("Some");
        let mut path: Vec<(u16, u16)> = (0..=14).map(|i| (x + i, y)).collect();
        path.extend((1..=5).map(|i| (x + 14, y + i)));
        path.extend((0..14).rev().map(|i| (x + i, y + 5)));
        path.extend((1..5).rev().map(|i| (x, y + i)));
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        for &(px, py) in &path[1..] {
            s.mouse(MouseEventKind::Drag(MouseButton::Left), px, py);
        }
        s.mouse(MouseEventKind::Up(MouseButton::Left), x, y + 1);
        let strokes = saved.borrow();
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].trace, Trace::Shape);
        assert_eq!(strokes[0].points.len(), 5);
        assert_eq!(ink_on_screen(&s).len(), 1);
    }

    /// A screen with a level line of ink under the start of "Some words",
    /// six cells long, and the saved strokes as they're reported.
    fn with_a_line() -> (Screen, Rc<RefCell<Vec<Stroke>>>, (u16, u16)) {
        let line = Stroke {
            points: vec![Point { x: 0.5, y: 0.5 }, Point { x: 6.5, y: 0.5 }],
            trace: Trace::Shape,
            ..Stroke::begin(0, 0, Hue::Red, Point { x: 0.5, y: 0.5 })
        };
        let saved = Rc::new(RefCell::new(vec![line.clone()]));
        let heard = saved.clone();
        let options = ViewerOptions {
            strokes: vec![line],
            on_strokes: Box::new(move |s| *heard.borrow_mut() = s.to_vec()),
            ..ViewerOptions::default()
        };
        let text = "Some words here.\n\nAnother paragraph below it.\n\nAnd a third one.";
        let mut s = inking(text, options);
        let at = s.find("Some");
        (s, saved, at)
    }

    fn frames_on_screen(s: &Screen) -> usize {
        s.app
            .placements
            .iter()
            .filter(|(image, _)| image.layer == FRAME_LAYER)
            .count()
    }

    #[test]
    fn the_move_tool_picks_a_stroke_and_carries_it() {
        let (mut s, saved, (x, y)) = with_a_line();
        s.press(KeyCode::Char('v'));
        assert_eq!(s.app.tool, Tool::Move);
        // A click away from any ink picks nothing.
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 3, y + 4);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 3, y + 4);
        assert_eq!(frames_on_screen(&s), 0);
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 3, y);
        assert_eq!(frames_on_screen(&s), 1, "a picked stroke shows its frame");
        let before = ink_on_screen(&s)[0];
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 5, y + 2);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 5, y + 2);
        let after = ink_on_screen(&s)[0];
        assert_eq!((after.x, after.y), (before.x + 2, before.y + 2));
        assert_eq!(saved.borrow().len(), 1);
        // Carried onto another paragraph, it's pinned to the text there now.
        assert_ne!(saved.borrow()[0].anchor, 0);
        let extent = saved.borrow()[0].extent();
        assert_eq!(extent.width(), 6.0);
    }

    #[test]
    fn dragging_a_corner_handle_resizes_the_picked_stroke() {
        let (mut s, saved, (x, y)) = with_a_line();
        s.press(KeyCode::Char('v'));
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 3, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 3, y);
        // The bottom-right handle sits just past the line's right end.
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 6, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 12, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 12, y);
        let extent = saved.borrow()[0].extent();
        assert!(extent.width() > 10.0, "{extent:?}");
        assert_eq!(extent.height(), 0.0, "a level line stays level");
    }

    #[test]
    fn keys_nudge_resize_recolor_and_delete_the_picked_stroke() {
        let (mut s, saved, (x, y)) = with_a_line();
        s.press(KeyCode::Char('v'));
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 3, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 3, y);
        let before = ink_on_screen(&s)[0];
        s.press(KeyCode::Right);
        assert_eq!(ink_on_screen(&s)[0].x, before.x + 1);
        s.press(KeyCode::Char('+'));
        assert!((saved.borrow()[0].extent().width() - 6.0 * GROW).abs() < 0.01);
        s.press(KeyCode::Char('3'));
        assert_eq!(saved.borrow()[0].hue, Hue::Blue);
        // Esc lets go of the stroke but keeps the move tool.
        s.press(KeyCode::Esc);
        assert_eq!(frames_on_screen(&s), 0);
        assert_eq!(s.app.tool, Tool::Move);
        s.mouse(MouseEventKind::Down(MouseButton::Left), x + 4, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 4, y);
        s.press(KeyCode::Char('x'));
        assert!(saved.borrow().is_empty());
        assert!(ink_on_screen(&s).is_empty());
        assert!(!s.app.quit);
    }

    #[test]
    fn d_always_takes_the_pen_and_e_always_the_eraser() {
        let mut s = inking("Some words", ViewerOptions::default());
        for (key, tool) in [
            ('d', Tool::Pen),
            ('d', Tool::Pen),
            ('e', Tool::Eraser),
            ('E', Tool::Eraser),
            ('D', Tool::Pen),
        ] {
            s.press(KeyCode::Char(key));
            assert_eq!(s.app.tool, tool, "after {key}");
        }
    }

    #[test]
    fn the_outline_window_keys_survive_a_short_screen() {
        // A window pane over a 7-row terminal leaves no room for the panel's
        // own rows; the half-screen step must not underflow computing `rows`.
        let mut s = Screen::new(
            book(&["# One", "words", "# Two", "more"]),
            120,
            7,
            ViewerOptions::default(),
        );
        s.tap(KeyCode::Char('T'));
        assert!(s.app.outline.is_some());
        s.key(KeyEvent {
            code: KeyCode::Char('d'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
    }

    #[test]
    fn ctrl_d_scrolls_half_a_screen_instead_of_taking_the_pen() {
        let text: String = (1..=80).map(|i| format!("Line {i}\n\n")).collect();
        let mut s = Screen::new(Doc::whole("Notes", text), 120, 30, ViewerOptions::default());
        s.app.kitty = Some(Kitty::default());
        s.key(KeyEvent {
            code: KeyCode::Char('d'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
        assert!(s.app.offset > 0);
        assert_eq!(s.app.tool, Tool::Select);
    }

    #[test]
    fn bang_opens_the_mark_up_guide_and_closes_it() {
        let mut s = Screen::new(book(&["Some words"]), 120, 30, ViewerOptions::default());
        let frame = s.press(KeyCode::Char('!'));
        assert!(frame.contains("Mark up"));
        assert!(frame.contains("1 yellow"));
        assert!(frame.contains("drag anywhere to draw"));
        assert!(frame.contains("Drawing needs Kitty graphics"));
        assert!(!s.press(KeyCode::Char('!')).contains("Mark up"));
        assert!(!s.app.quit);
    }

    #[test]
    fn escape_puts_the_pen_down_before_quitting() {
        let mut s = inking("Some words", ViewerOptions::default());
        s.press(KeyCode::Char('D'));
        assert_eq!(s.app.tool, Tool::Pen);
        s.press(KeyCode::Esc);
        assert_eq!(s.app.tool, Tool::Select);
        assert!(!s.app.quit);
        s.press(KeyCode::Esc);
        assert!(s.app.quit);
    }

    #[test]
    fn escape_clears_a_selection_before_quitting() {
        let mut s = Screen::new(book(&["Some words"]), 120, 30, ViewerOptions::default());
        let (x, y) = s.find("words");
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 3, y);
        s.press(KeyCode::Esc);
        assert!(!s.app.quit && s.app.selection.is_none());
        s.press(KeyCode::Esc);
        assert!(s.app.quit);
    }

    fn search(s: &mut Screen, query: &str) -> String {
        s.press(KeyCode::Char('f'));
        for c in query.chars() {
            s.press(KeyCode::Char(c));
        }
        s.press(KeyCode::Enter)
    }

    #[test]
    fn search_reuses_matches_until_the_query_or_page_changes() {
        let mut s = Screen::new(
            book(&["Hello hello there"]),
            100,
            20,
            ViewerOptions::default(),
        );
        let query = Query::new("hello").unwrap();
        search(&mut s, "hello");
        let first = s.app.matches_for(0, &query);
        assert_eq!(*first, [(0, 5), (6, 11)]);
        s.press(KeyCode::Char('n'));
        assert!(Rc::ptr_eq(&first, &s.app.matches_for(0, &query)));
        s.app.laid.clear();
        s.draw();
        assert!(!Rc::ptr_eq(&first, &s.app.matches_for(0, &query)));
        search(&mut s, "there");
        assert_eq!(s.app.found_here().unwrap().start, 12);
        s.press(KeyCode::Esc);
        assert!(s.app.laid[&0].matches.is_none());
    }

    #[test]
    fn search_skips_absent_code_pages_but_finds_folded_text_and_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.log");
        let text = ("x".repeat(600) + "\r\n").repeat(2000) + "What’s\tNext\n";
        std::fs::write(&path, text).unwrap();
        let doc = crate::text::open(&path).unwrap();
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        search(&mut s, "what's next");
        s.app.advance_search(Duration::from_secs(1));
        let hit = s.app.found_here().unwrap();
        assert_eq!((hit.page, hit.start, hit.end), (2, 0, 14));
        assert!(!s.app.laid.contains_key(&1));
    }

    #[test]
    fn find_waits_for_new_page_offsets_after_an_in_place_edit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.log");
        let first = ("x".repeat(1100) + "\n").repeat(1000);
        std::fs::write(&path, format!("{first}needle\n")).unwrap();
        let options = ViewerOptions {
            watch: Some(Watch::live(path.clone())),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(crate::text::open(&path).unwrap(), 120, 30, options);
        for c in "fneedle".chars() {
            s.tap(KeyCode::Char(c));
        }
        std::fs::write(&path, format!("extra\n{first}needle\n")).unwrap();
        std::thread::sleep(crate::doc::LIVE_TICK);
        assert!(!s.app.reload());
        s.tap(KeyCode::Enter);
        s.app.advance_search(Duration::from_secs(1));
        assert!(!s.draw().contains("not found"));
        assert!(!s.app.seeking());
        assert!(s.app.reload());
        s.app.advance_search(Duration::from_secs(5));
        let hit = s.app.found_here().unwrap();
        assert_eq!((hit.page, hit.start, hit.end), (1, 1101, 1107));
    }

    #[test]
    fn an_interrupted_search_sleeps_until_the_file_returns_then_restarts_on_a_valid_page() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.log");
        let text = ("x".repeat(550) + "\n").repeat(2000) + "needle\n";
        std::fs::write(&path, text).unwrap();
        let options = ViewerOptions {
            watch: Some(Watch::live(path.clone())),
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(crate::text::open(&path).unwrap(), 120, 30, options);
        s.app.search = Some(Search {
            query: Query::new("needle").unwrap(),
            seek: Seek::Seeking {
                direction: Direction::Forward,
                from: TextPos { page: 1, offset: 0 },
                step: 0,
            },
        });
        s.app.advance_search(Duration::ZERO);
        assert!(matches!(
            s.app.search.as_ref().map(|s| s.seek),
            Some(Seek::Seeking { step: 1, .. })
        ));
        std::fs::write(&path, "").unwrap();
        std::fs::rename(&path, dir.path().join("previous.log")).unwrap();
        s.app.advance_search(Duration::from_secs(1));
        std::thread::sleep(crate::doc::LIVE_TICK);
        assert!(!s.app.reload());
        assert!(!s.app.seeking());
        assert!(s.draw().contains("waiting to search"));
        std::fs::write(&path, "new needle\n").unwrap();
        std::thread::sleep(crate::doc::LIVE_TICK);
        assert!(s.app.reload());
        assert!(matches!(
            s.app.search.as_ref().map(|s| s.seek),
            Some(Seek::Seeking {
                from: TextPos { page: 0, .. },
                step: 0,
                ..
            })
        ));
        s.app.advance_search(Duration::from_secs(1));
        assert_eq!(s.app.found_here().unwrap().start, 4);
    }

    #[test]
    fn hidden_urls_only_extend_matches_that_cross_them() {
        let mut laid = Laid::default();
        laid.text = "a123b45a67b".chars().collect();
        laid.hidden_link_urls = vec![1..4, 5..7, 8..10];
        let find = |word| page_matches(&Query::new(word).unwrap(), &laid);
        assert_eq!(find("a"), [(0, 1), (7, 8)]);
        assert_eq!(find("b"), [(4, 5), (10, 11)]);
        assert_eq!(find("ab"), [(0, 5), (7, 11)]);
    }

    #[test]
    fn find_turns_to_the_page_with_the_term_and_marks_it() {
        let mut s = Screen::new(
            book(&["Alpha text", "Bravo text", "Charlie text", "Delta text"]),
            120,
            30,
            ViewerOptions::default(),
        );
        let frame = search(&mut s, "charLIE");
        assert!(
            frame.contains("Charlie text") && frame.contains("3 / 4"),
            "{frame}"
        );
        assert!(frame.contains("\"charLIE\" n/N"), "{frame}");
        let (x, y) = s.find("Charlie");
        let buffer = s.terminal.backend().buffer();
        assert_eq!(buffer[(x, y)].bg, FOUND_HERE);
        assert_eq!(buffer[(x + 7, y)].bg, Color::Reset);
    }

    #[test]
    fn find_searches_the_label_and_visible_text_when_the_link_url_is_hidden() {
        let url = "https://x.dev/guide";
        let first = format!("Read [the guide]({url}) now.");
        let second = format!("The address is <{url}>.");
        let options = ViewerOptions {
            hide_link_urls: true,
            ..ViewerOptions::default()
        };
        let mut s = Screen::new(book(&[&first, &second]), 120, 30, options);

        assert!(search(&mut s, "guide now").contains("\"guide now\" n/N"));
        let (x, y) = s.find("guide now");
        let buffer = s.terminal.backend().buffer();
        assert_eq!(buffer[(x, y)].bg, FOUND_HERE);
        assert_eq!(buffer[(x + 8, y)].bg, FOUND_HERE);

        search(&mut s, url);
        assert_eq!(s.app.found_here().map(|m| m.page), Some(1));
        s.press(KeyCode::Char('N'));
        assert_eq!(s.app.found_here().map(|m| m.page), Some(1));

        let mut s = Screen::new(book(&[&first]), 120, 30, ViewerOptions::default());
        search(&mut s, url);
        assert_eq!(s.app.found_here().map(|m| m.page), Some(0));
    }

    #[test]
    fn a_match_far_down_a_page_is_scrolled_into_view() {
        let long: String = (1..=80)
            .map(|i| format!("Filler paragraph {i}.\n\n"))
            .collect::<String>()
            + "The needle is here.";
        let mut s = Screen::new(book(&[&long]), 120, 30, ViewerOptions::default());
        assert!(!s.draw().contains("needle"));
        assert!(search(&mut s, "needle").contains("The needle is here."));
    }

    #[test]
    fn n_and_shift_n_step_through_matches_wrapping_round() {
        let mut s = Screen::new(
            book(&["Alpha raft", "Bravo", "Raft one, raft two", "Delta"]),
            120,
            30,
            ViewerOptions::default(),
        );
        search(&mut s, "raft");
        let at = |s: &Screen| s.app.found_here().map(|m| (m.page, m.start));
        assert_eq!(at(&s), Some((0, 6)));
        s.press(KeyCode::Char('n'));
        assert_eq!(at(&s), Some((2, 0)));
        s.press(KeyCode::Char('n'));
        assert_eq!(at(&s), Some((2, 10)));
        s.press(KeyCode::Char('n'));
        assert_eq!(at(&s), Some((0, 6)));
        s.press(KeyCode::Char('N'));
        assert_eq!(at(&s), Some((2, 10)));
        assert!(s.draw().contains("3 / 4"));
    }

    #[test]
    fn a_term_nowhere_in_the_book_says_so_and_n_turns_pages_again() {
        let mut s = Screen::new(
            book(&["Alpha text", "Bravo text"]),
            120,
            30,
            ViewerOptions::default(),
        );
        let frame = search(&mut s, "zulu");
        assert!(
            frame.contains("1 / 2") && frame.contains("\"zulu\" not found"),
            "{frame}"
        );
        assert!(s.press(KeyCode::Char('n')).contains("Bravo text"));
    }

    #[test]
    fn escape_clears_a_search_before_quitting() {
        let mut s = Screen::new(book(&["Alpha text"]), 120, 30, ViewerOptions::default());
        search(&mut s, "alpha");
        let frame = s.press(KeyCode::Esc);
        assert!(!s.app.quit && !frame.contains("\"alpha\""), "{frame}");
        s.press(KeyCode::Esc);
        assert!(s.app.quit);
    }

    #[test]
    fn escape_in_the_find_box_closes_it_without_searching() {
        let mut s = Screen::new(
            book(&["Alpha text", "Bravo text"]),
            120,
            30,
            ViewerOptions::default(),
        );
        s.press(KeyCode::Char('f'));
        s.press(KeyCode::Char('b'));
        assert!(s.draw().contains("Find"));
        let frame = s.press(KeyCode::Esc);
        assert!(
            !frame.contains("Find") && frame.contains("Alpha text") && s.app.search.is_none(),
            "{frame}"
        );
    }

    #[test]
    fn asking_without_a_selection_says_to_select_first() {
        let mut s = Screen::new(book(&["Alpha text"]), 120, 30, ViewerOptions::default());
        let frame = s.press(KeyCode::Char('@'));
        assert!(frame.contains("select some text, then ask"), "{frame}");
    }

    fn docs_screen(page: docs::Page) -> Screen {
        Screen::new(
            page.doc,
            84,
            14,
            ViewerOptions {
                docs: Some(page.guide),
                ..Default::default()
            },
        )
    }

    #[test]
    fn protocol_relative_and_foreign_base_links_open_in_the_browser() {
        let mut s = docs_screen(docs::fixture(
            "https://example.org/guide/",
            article::Content::Html(
                r#"<base href="https://cdn.example.org/v2/"><main>
                <p><a href="//other.example/help">Help</a> or <a href="next.html">Next</a></p>
                </main>"#
                    .into(),
            ),
        ));
        let opened = Rc::new(RefCell::new(Vec::new()));
        let log = opened.clone();
        s.app.open_url = Box::new(move |url| {
            log.borrow_mut().push(url.to_owned());
            Ok(())
        });
        click_text(&mut s, "Help");
        click_text(&mut s, "Next");
        assert_eq!(
            *opened.borrow(),
            [
                "https://other.example/help",
                "https://cdn.example.org/v2/next.html"
            ]
        );
        assert!(s.app.pending_docs.is_none());
    }

    #[test]
    fn a_local_heading_overrides_the_saved_position_only_once_and_a_miss_keeps_it() {
        let text = format!(
            "{}Saved passage\n\n## Setup\n\nFirst\n\n## Setup\n\nSecond\n\n{}",
            "Before\n\n".repeat(20),
            "After\n\n".repeat(20)
        );
        let doc = || Doc::whole("Notes", text.clone());
        let mut original = Screen::new(doc(), 84, 14, ViewerOptions::default());
        let laid = original.app.laid(0);
        let saved = laid.text.iter().position(|&c| c == 'S').unwrap();
        let open = |slug: &str| {
            Screen::new(
                doc(),
                84,
                14,
                ViewerOptions {
                    start_anchor: Some(saved),
                    start_heading: Some(slug.into()),
                    ..Default::default()
                },
            )
        };
        for (slug, index) in [("setup", 0), ("setup-1", 1)] {
            let mut s = open(slug);
            assert_eq!(s.app.offset, s.app.prefix(0) + laid.headings[index].row);
            s.press(KeyCode::Char('g'));
            assert_eq!(s.app.offset, 0);
        }
        let frame = open("missing").draw();
        assert!(frame.trim_start().starts_with("Saved passage"), "{frame}");
        assert!(frame.contains("section missing not found"), "{frame}");
    }

    #[test]
    fn docs_jump_to_a_large_heading_even_when_it_has_no_selectable_text() {
        let html = format!(
            "<main><p>Before</p><h1 id='hi'>Hi</h1>{}</main>",
            "<p>After</p>".repeat(25)
        );
        let mut s = docs_screen(docs::fixture(
            "https://example.org/#hi",
            article::Content::Html(html),
        ));
        let laid = s.app.laid(0);
        assert_eq!(laid.big_headings.len(), 1);
        assert_eq!(s.app.offset, s.app.prefix(0) + laid.headings[0].row);
    }

    #[test]
    fn docs_jump_to_the_exact_markdown_heading_including_repeated_titles() {
        let text = format!(
            "## foo-bar\n\nFirst\n\n## foo_bar\n\nSecond\n\n## Setup\n\nThird\n\n## Setup\n\nFourth\n\n{}",
            "Later\n\n".repeat(20)
        );
        for (tag, expected) in [("foo_bar", "Second"), ("setup-1", "Fourth")] {
            let mut s = docs_screen(docs::fixture(
                &format!("https://example.org/guide.md#{tag}"),
                article::Content::Markdown(text.clone()),
            ));
            let frame = s.draw();
            assert_eq!(
                frame
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .nth(1),
                Some(expected),
                "{frame}"
            );
        }
    }

    #[test]
    fn indexed_multiline_and_image_headings_jump_to_the_rendered_rows() {
        let text = format!(
            "Set\nup\n---\n\nOne\n\n# ![Logo](x) Setup\n\nTwo\n\n## Setup\n\nThree\n\n{}",
            "Later\n\n".repeat(24)
        );
        let page = |url: &str| docs::fixture(url, article::Content::Markdown(text.clone()));
        let index = page("https://example.org/manual.md").guide.index;
        for (i, name, occurrence, tag) in [
            (0, "Set up", 0, "set-up"),
            (1, "Setup", 0, "setup"),
            (2, "Setup", 1, "setup-1"),
        ] {
            let entries = index.choices(name);
            let url = entries[occurrence].target.resolve().unwrap();
            assert_eq!(url.fragment(), Some(tag));
            let mut s = docs_screen(page(url.as_str()));
            let laid = s.app.laid(0);
            assert_eq!(laid.headings[i].title, name);
            assert_eq!(s.app.offset, s.app.prefix(0) + laid.headings[i].row);
        }
    }

    #[test]
    fn a_docs_reflow_after_handing_off_the_guide_keeps_the_old_text_offsets() {
        let mut s = docs_screen(docs::fixture(
            "https://example.org/guide",
            article::Content::Markdown(format!(
                "Read [this](other.html).\n\n{}",
                "More text.\n\n".repeat(30)
            )),
        ));
        s.press(KeyCode::PageDown);
        let before = s.app.laid(0);
        let anchor = s.app.top_anchor();
        let _guide = s.app.options.docs.take();
        s.app
            .fetched_tx
            .send(("image".into(), Some(RgbaImage::new(1, 1))))
            .unwrap();
        assert!(s.app.receive_layout_updates());
        s.draw();
        assert_eq!(s.app.laid(0).text, before.text);
        assert_eq!(s.app.top_anchor(), anchor);
    }

    #[test]
    fn a_docs_question_quotes_visible_text_and_the_requested_section_link() {
        let url = "https://neovim.io/doc/user/lua-guide/#lua-guide-mappings";
        let html = format!(
            r##"<main>{}<h2>Mappings<span class="help-heading-tags"><span id="lua-guide-mappings">tag</span></span></h2>
            <p>Use <a href="../lua/#vim.keymap.set()">vim.keymap.set()</a> here.</p>{}</main>"##,
            "<p>Before the section.</p>".repeat(25),
            "<p>Later.</p>".repeat(20)
        );
        let page = docs::fixture(url, article::Content::Html(html));
        let mut s = Screen::new(
            page.doc,
            88,
            18,
            ViewerOptions {
                docs: Some(page.guide),
                start_anchor: Some(1),
                ..Default::default()
            },
        );
        assert!(s.draw().trim_start().starts_with("Mappings"));
        let (x, y) = s.find("Use vim.keymap.set() here.");
        let end = x + "Use vim.keymap.set()".len() as u16;
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), end, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), end, y);
        let sent = Rc::new(RefCell::new(String::new()));
        let captured = sent.clone();
        s.app.ask = Some(Box::new(move |text| {
            *captured.borrow_mut() = text.into();
            Ok(Agent {
                pane: "test".into(),
                command: "agent".into(),
            })
        }));
        let preview = s.press(KeyCode::Char('@'));
        assert!(
            preview.contains(url) && preview.contains("Use vim.keymap.set()"),
            "{preview}"
        );
        let question = "Why would I use vim.keymap.set here?";
        for ch in question.chars() {
            s.tap(KeyCode::Char(ch));
        }
        s.press(KeyCode::Enter);
        let prompt = sent.borrow();
        assert!(
            prompt.contains(url) && prompt.trim_end().ends_with(question),
            "{prompt}"
        );
        assert!(
            prompt.contains("Selected:\n```\nUse vim.keymap.set()\n```"),
            "{prompt}"
        );
        assert!(!prompt.contains("../lua/"));
    }

    #[test]
    fn disabling_agents_keeps_topics_and_selection_help_but_hides_ask() {
        let page = docs::fixture(
            "https://example.org/help",
            article::Content::Markdown("Select this text.".into()),
        );
        let mut s = Screen::new(
            page.doc,
            120,
            40,
            ViewerOptions {
                docs: Some(page.guide),
                ..Default::default()
            },
        );
        assert!(s.draw().contains("@ ask"));
        assert!(s.press(KeyCode::Char('!')).contains("ask an open agent"));
        s.press(KeyCode::Esc);
        s.app.agents_enabled = false;
        let footer = s.app.footer();
        assert!(
            footer.contains("topics") && !footer.contains("ask"),
            "{footer}"
        );
        let guide = s.press(KeyCode::Char('!'));
        assert!(
            guide.contains("select text; it's copied as you let go"),
            "{guide}"
        );
        assert!(!guide.contains("ask an open agent"), "{guide}");
        s.press(KeyCode::Esc);
        let help = s.press(KeyCode::Char('?'));
        assert!(help.contains("select and copy text"), "{help}");
        assert!(!help.contains("ask an agent"), "{help}");
    }

    #[test]
    fn capital_f_searches_doc_topics_but_keeps_finding_page_text_elsewhere() {
        let html = "<nav><a href='/api'>API reference</a></nav><main><p>Local text.</p></main>";
        let page = docs::fixture(
            "https://example.org/docs",
            article::Content::Html(html.into()),
        );
        let mut s = Screen::new(
            page.doc,
            88,
            22,
            ViewerOptions {
                docs: Some(page.guide),
                ..Default::default()
            },
        );
        assert!(!s.draw().contains("API reference"));
        s.press(KeyCode::Char('F'));
        assert!(s.press(KeyCode::Char('a')).contains("API reference"));
        s.press(KeyCode::Esc);
        assert!(!s.app.quit);
        assert!(matches!(s.app.dialog, Dialog::None));
        assert!(s.press(KeyCode::Char('f')).contains("Find"));
        s.press(KeyCode::Esc);
        s.press(KeyCode::Char('F'));
        for ch in "Local text".chars() {
            s.tap(KeyCode::Char(ch));
        }
        assert!(s.press(KeyCode::Enter).contains("\"Local text\" n/N"));
        let mut normal = Screen::new(book(&["Hello"]), 80, 20, ViewerOptions::default());
        assert!(normal.press(KeyCode::Char('F')).contains("Find"));
    }

    #[test]
    fn a_failed_topic_load_leaves_the_manual_and_both_directions_of_history_alone() {
        let page = docs::fixture(
            "https://example.org/help",
            article::Content::Markdown("Still here.".into()),
        );
        let mut s = Screen::new(
            page.doc,
            90,
            14,
            ViewerOptions {
                docs: Some(page.guide),
                ..Default::default()
            },
        );
        let next = url::Url::parse("https://example.org/missing").unwrap();
        s.history
            .docs_forward
            .push_back((next.clone(), s.app.viewport()));
        let (tx, fetched) = mpsc::channel();
        s.app.pending_docs = Some(PendingDocs {
            fetched,
            direction: Some(Direction::Forward),
        });
        tx.send(Err(article::ArticleFailed::Http {
            url: next.to_string(),
            status: 404,
        }
        .into()))
            .unwrap();
        assert!(s.app.receive_docs(&mut s.history));
        let frame = s.draw();
        assert!(
            frame.contains("Still here.") && frame.contains("404"),
            "{frame}"
        );
        assert!(s.history.docs_back.is_empty() && s.history.docs_forward.len() == 1);
        assert!(!s.app.quit);
    }

    #[test]
    fn a_question_about_a_selection_is_pasted_to_the_agent() {
        let sent = Rc::new(RefCell::new(None));
        let mut s = Screen::new(book(&["Alpha text"]), 120, 30, ViewerOptions::default());
        s.app.selection = Some(Selection {
            anchor: TextPos { page: 0, offset: 0 },
            head: TextPos {
                page: 0,
                offset: 200,
            },
        });
        let captured = sent.clone();
        s.app.ask = Some(Box::new(move |text| {
            *captured.borrow_mut() = Some(text.to_owned());
            Ok(Agent {
                pane: "block:agent".into(),
                command: "claude".into(),
            })
        }));
        assert!(s.press(KeyCode::Char('@')).contains("Ask"));
        s.press(KeyCode::Char('w'));
        s.press(KeyCode::Char('h'));
        s.press(KeyCode::Char('y'));
        let frame = s.press(KeyCode::Enter);
        assert!(frame.contains("sent to claude"), "{frame}");
        let text = sent.borrow().clone().expect("sent");
        assert!(text.contains("From Book"), "{text}");
        assert!(text.contains("page 1"), "{text}");
        assert!(text.contains("Alpha"), "{text}");
        assert!(text.contains(">>"), "{text}");
        assert!(text.trim_end().ends_with("why"), "{text}");
    }

    #[test]
    fn asking_about_a_sentence_after_the_context_cap_sends_the_exact_selection() {
        let prefix = "Earlier text. ".repeat(40);
        let selected = "The selected sentence.";
        let paragraph = format!("{prefix}{selected} Following text.");
        let sent = Rc::new(RefCell::new(None));
        let mut s = Screen::new(
            Doc::whole("Notes", paragraph),
            120,
            30,
            ViewerOptions::default(),
        );
        let start = prefix.chars().count();
        s.app.selection = Some(Selection {
            anchor: TextPos {
                page: 0,
                offset: start,
            },
            head: TextPos {
                page: 0,
                offset: start + selected.chars().count(),
            },
        });
        let captured = sent.clone();
        s.app.ask = Some(Box::new(move |text| {
            *captured.borrow_mut() = Some(text.to_owned());
            Ok(Agent {
                pane: "block:agent".into(),
                command: "claude".into(),
            })
        }));
        let preview = s.press(KeyCode::Char('@'));
        assert!(preview.contains(selected), "{preview}");
        for c in "What does this sentence mean?".chars() {
            s.press(KeyCode::Char(c));
        }
        let frame = s.press(KeyCode::Enter);
        assert!(frame.contains("sent to claude"), "{frame}");
        let text = sent.borrow().clone().expect("sent");
        assert!(text.contains(selected), "{text}");
        assert!(
            text.contains(&format!("Selected:\n```\n{selected}\n```\n\nContext:\n")),
            "{text}"
        );
        assert!(text.contains("From Notes, line 1"), "{text}");
        assert!(
            text.trim_end().ends_with("What does this sentence mean?"),
            "{text}"
        );
    }

    #[test]
    fn centered_blocks_sit_in_the_middle_of_the_column() {
        let mut s = Screen::new(
            book(&["<div align=\"center\">\nSubmitted By\n</div>\n\nLeft text."]),
            120,
            30,
            ViewerOptions::default(),
        );
        let (centered, _) = s.find("Submitted By");
        let (left, _) = s.find("Left text.");
        assert_eq!(left, 22);
        assert_eq!(centered, 22 + (76 - 12) / 2);
    }

    #[test]
    fn a_document_without_pages_shows_scroll_percent() {
        let text: String = (1..=80).map(|i| format!("Line {i}\n\n")).collect();
        let mut s = Screen::new(
            Doc::whole("Article", text),
            80,
            20,
            ViewerOptions::default(),
        );
        assert!(s.draw().contains("0%"));
        let frame = s.press(KeyCode::Char('G'));
        assert!(
            frame.contains("100%") && frame.contains("Line 80"),
            "{frame}"
        );
    }

    fn aloud(options: ViewerOptions) -> ViewerOptions {
        ViewerOptions {
            speech: Backend::Silent(aloud::fake_synth()),
            ..options
        }
    }

    /// Lets the narrator take in speech until a word is being said, then
    /// plays `seconds` more of it.
    fn listen(s: &mut Screen, seconds: f32) -> String {
        for _ in 0..500 {
            s.app.narrate();
            if s.app.narrator.said().is_some() {
                break;
            }
            s.app.narrator.play_for(0.001);
            std::thread::sleep(Duration::from_millis(1));
        }
        s.app.narrator.play_for(seconds);
        s.app.narrate();
        s.draw()
    }

    /// The word marked as being read aloud.
    fn marked(s: &mut Screen) -> String {
        s.draw();
        let buffer = s.terminal.backend().buffer();
        (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .filter(|&(x, y)| buffer[(x, y)].modifier.contains(Modifier::REVERSED))
            .map(|(x, y)| buffer[(x, y)].symbol().to_owned())
            .collect()
    }

    #[test]
    fn a_reads_aloud_from_the_top_of_the_screen_marking_each_word() {
        let mut s = Screen::new(
            book(&["Alpha beta gamma. Delta epsilon."]),
            80,
            20,
            aloud(ViewerOptions::default()),
        );
        s.press(KeyCode::Char('a'));
        let frame = listen(&mut s, 0.0);
        assert_eq!(marked(&mut s), "Alpha");
        assert!(frame.contains("▶ EmmaMultilingual 1×"), "{frame}");
        listen(&mut s, 1.2);
        assert_eq!(marked(&mut s), "beta");
        // Paused, the word stays put however long goes by.
        let frame = s.press(KeyCode::Char('a'));
        assert!(frame.contains("❚❚"), "{frame}");
        listen(&mut s, 5.0);
        assert_eq!(marked(&mut s), "beta");
        s.press(KeyCode::Char('a'));
        listen(&mut s, 1.0);
        assert_eq!(marked(&mut s), "gamma");
    }

    #[test]
    fn configured_width_does_not_change_speech_sentence_policy() {
        let text = format!(
            "{}Visible {}.",
            "Earlier ".repeat(18),
            "later ".repeat(1000)
        );
        let mut s = Screen::new(
            Doc::whole("Notes", text),
            160,
            30,
            ViewerOptions {
                max_text_width: 150,
                ..ViewerOptions::default()
            },
        );
        s.press(KeyCode::Down);
        s.press(KeyCode::Down);
        let offset = s.app.top_anchor();
        assert!(offset > 76 && offset < 150);
        assert_eq!(s.app.screen_top(), Spot { page: 0, offset });
    }

    #[test]
    fn reading_aloud_starts_at_the_selection() {
        let mut s = Screen::new(
            book(&["Alpha beta gamma. Delta epsilon."]),
            80,
            20,
            aloud(ViewerOptions::default()),
        );
        let (x, y) = s.find("Delta");
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 4, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), x + 4, y);
        s.press(KeyCode::Char('a'));
        listen(&mut s, 0.0);
        assert_eq!(marked(&mut s), "Delta");
    }

    #[test]
    fn brackets_change_the_speed_and_it_is_kept() {
        let speeds = Rc::new(RefCell::new(Vec::new()));
        let heard = speeds.clone();
        let mut s = Screen::new(
            book(&["Alpha beta gamma delta epsilon zeta."]),
            80,
            20,
            aloud(ViewerOptions {
                on_speed: Box::new(move |speed| heard.borrow_mut().push(speed)),
                ..ViewerOptions::default()
            }),
        );
        s.press(KeyCode::Char('a'));
        listen(&mut s, 0.0);
        s.press(KeyCode::Char(']'));
        let frame = s.press(KeyCode::Char(']'));
        assert!(frame.contains("speed 1.5×"), "{frame}");
        // A second and a half of speech goes by in one second.
        listen(&mut s, 1.0);
        assert_eq!(marked(&mut s), "beta");
        listen(&mut s, 1.0);
        assert_eq!(marked(&mut s), "delta");
        s.press(KeyCode::Char('['));
        assert_eq!(*speeds.borrow(), vec![1.25, 1.5, 1.25]);
    }

    #[test]
    fn period_and_comma_skip_between_sentences() {
        let mut s = Screen::new(
            book(&["One two three. Four five six. Seven eight."]),
            80,
            20,
            aloud(ViewerOptions::default()),
        );
        s.press(KeyCode::Char('a'));
        listen(&mut s, 0.0);
        s.press(KeyCode::Char('.'));
        listen(&mut s, 0.0);
        assert_eq!(marked(&mut s), "Four");
        listen(&mut s, 2.2);
        assert_eq!(marked(&mut s), "six");
        // Well into a sentence, comma goes back to its start; at its start, to the one before.
        s.press(KeyCode::Char(','));
        listen(&mut s, 0.0);
        assert_eq!(marked(&mut s), "Four");
        s.press(KeyCode::Char(','));
        listen(&mut s, 0.0);
        assert_eq!(marked(&mut s), "One");
    }

    #[test]
    fn a_queued_rex_command_sees_the_restored_reading_position() {
        let mut app = App::new(
            Doc::whole("Notes", "A sentence.\n\n".repeat(50)),
            ViewerOptions {
                start_anchor: Some(150),
                ..Default::default()
            },
            Picker::halfblocks(),
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        let top = std::cell::Cell::new(0);
        app.event_loop(
            &mut ReaderHistory::default(),
            |app| {
                app.paint(&mut terminal).unwrap();
                top.set(app.screen_top().offset);
                Ok(())
            },
            || {
                assert!(top.get() > 0);
                Some(Ok(Command::Quit))
            },
        )
        .unwrap();
        assert!(app.quit);
    }

    #[test]
    fn a_voice_from_the_rex_palette_is_used_even_with_a_dialog_open() {
        let voices = Rc::new(RefCell::new(Vec::new()));
        let heard = voices.clone();
        let mut s = Screen::new(
            book(&["Alpha beta."]),
            90,
            30,
            aloud(ViewerOptions {
                on_voice: Box::new(move |voice: &str| heard.borrow_mut().push(voice.to_owned())),
                ..ViewerOptions::default()
            }),
        );
        let command = |s: &mut Screen, line: &str| {
            s.press(remote::WAKE);
            for c in line.chars() {
                s.press(KeyCode::Char(c));
            }
            s.press(KeyCode::Enter)
        };
        s.press(KeyCode::Char('f'));
        let frame = command(&mut s, "voice en-GB-RyanNeural");
        assert!(frame.contains("Ryan reads next"), "{frame}");
        assert_eq!(*voices.borrow(), vec!["en-GB-RyanNeural".to_owned()]);
        command(&mut s, "play");
        let frame = listen(&mut s, 0.0);
        assert!(frame.contains("▶ Ryan"), "{frame}");
    }

    #[test]
    fn the_voice_picker_filters_and_picks_a_voice() {
        let voices = Rc::new(RefCell::new(Vec::new()));
        let heard = voices.clone();
        let mut s = Screen::new(
            book(&["Alpha beta."]),
            90,
            30,
            aloud(ViewerOptions {
                on_voice: Box::new(move |voice: &str| heard.borrow_mut().push(voice.to_owned())),
                ..ViewerOptions::default()
            }),
        );
        let frame = s.press(KeyCode::Char('s'));
        assert!(
            frame.contains("Voice") && frame.contains("Sonia"),
            "{frame}"
        );
        for c in "kingdom".chars() {
            s.press(KeyCode::Char(c));
        }
        let frame = s.press(KeyCode::Down);
        assert!(
            frame.contains("2 of 14") && !frame.contains("Aria"),
            "{frame}"
        );
        let frame = s.press(KeyCode::Enter);
        assert!(frame.contains("Ryan reads next"), "{frame}");
        assert_eq!(*voices.borrow(), vec!["en-GB-RyanNeural".to_owned()]);
        s.press(KeyCode::Char('a'));
        let frame = listen(&mut s, 0.0);
        assert!(frame.contains("▶ Ryan"), "{frame}");
    }

    #[test]
    fn the_voice_search_edits_at_the_cursor_and_arrows_leave_the_picked_row() {
        let voices = Rc::new(RefCell::new(Vec::new()));
        let heard = voices.clone();
        let mut s = Screen::new(
            book(&["Alpha beta."]),
            90,
            30,
            aloud(ViewerOptions {
                on_voice: Box::new(move |voice: &str| heard.borrow_mut().push(voice.to_owned())),
                ..ViewerOptions::default()
            }),
        );
        s.press(KeyCode::Char('s'));
        for c in "kingdm".chars() {
            s.press(KeyCode::Char(c));
        }
        s.press(KeyCode::Left);
        let frame = s.press(KeyCode::Char('o'));
        assert!(frame.contains("search  kingdo▏m"), "{frame}");
        s.press(KeyCode::Down);
        let frame = s.press(KeyCode::Left);
        assert!(frame.contains("2 of 14"), "{frame}");
        s.press(KeyCode::Home);
        let frame = s.press(KeyCode::Delete);
        assert!(frame.contains("search  ▏ingdom"), "{frame}");
        s.press(KeyCode::End);
        s.press(KeyCode::Backspace);
        let frame = s.press(KeyCode::Char('o'));
        assert!(frame.contains("search  ingdoo▏"), "{frame}");
    }

    #[test]
    fn the_find_box_edits_at_the_cursor() {
        let mut s = Screen::new(
            book(&["Alpha text", "Bravo text"]),
            120,
            30,
            ViewerOptions::default(),
        );
        s.press(KeyCode::Char('f'));
        for c in "alha".chars() {
            s.press(KeyCode::Char(c));
        }
        s.press(KeyCode::Left);
        s.press(KeyCode::Left);
        let frame = s.press(KeyCode::Char('p'));
        assert!(frame.contains("alp▏ha"), "{frame}");
        s.press(KeyCode::Home);
        let frame = s.press(KeyCode::Char('x'));
        assert!(frame.contains("x▏alpha"), "{frame}");
        s.press(KeyCode::Delete);
        let frame = s.press(KeyCode::Delete);
        assert!(frame.contains("x▏pha"), "{frame}");
    }

    #[test]
    fn a_long_find_text_keeps_its_caret_on_the_panel() {
        let mut s = Screen::new(book(&["Alpha text"]), 100, 30, ViewerOptions::default());
        s.press(KeyCode::Char('f'));
        for _ in 0..150 {
            s.press(KeyCode::Char('a'));
        }
        let frame = s.draw();
        let line = frame.lines().find(|line| line.contains("aaaaaaaaaa"));
        assert!(line.is_some_and(|line| line.contains('▏')), "{frame}");
        for _ in 0..3 {
            s.press(KeyCode::Left);
        }
        let frame = s.draw();
        let line = frame.lines().find(|line| line.contains("aaaaaaaaaa"));
        assert!(line.is_some_and(|line| line.contains('▏')), "{frame}");
    }

    #[test]
    fn the_voice_list_shows_only_once_every_voice_is_there() {
        let mut s = Screen::new(
            book(&["Alpha beta."]),
            90,
            30,
            aloud(ViewerOptions::default()),
        );
        let list = s.app.narrator.fetching_voices();
        let frame = s.press(KeyCode::Char('s'));
        assert!(frame.contains("Loading voices…"), "{frame}");
        assert!(
            !frame.contains("Sonia") && !frame.contains("Emma"),
            "{frame}"
        );
        // The search takes typing while the list is on its way; enter waits for it.
        for c in "hindi fem".chars() {
            s.press(KeyCode::Char(c));
        }
        let frame = s.press(KeyCode::Enter);
        assert!(frame.contains("search  hindi fem"), "{frame}");
        let voice = |name: &str, locale: &str, language: &str, gender: &str| edge::Voice {
            name: name.to_owned(),
            locale: locale.to_owned(),
            language: language.to_owned(),
            gender: gender.to_owned(),
        };
        list.send(Ok(vec![
            voice(
                "en-US-AriaNeural",
                "en-US",
                "English (United States)",
                "Female",
            ),
            voice("hi-IN-SwaraNeural", "hi-IN", "Hindi (India)", "Female"),
            voice("hi-IN-MadhurNeural", "hi-IN", "Hindi (India)", "Male"),
        ]))
        .expect("the list is listened for");
        s.app.narrate();
        let frame = s.draw();
        assert!(
            frame.contains("1 of 3") && frame.contains("Swara"),
            "{frame}"
        );
        assert!(
            !frame.contains("Madhur") && !frame.contains("Aria"),
            "{frame}"
        );
        let frame = s.press(KeyCode::Enter);
        assert!(frame.contains("Swara reads next"), "{frame}");
        assert_eq!(s.app.narrator.voice(), "hi-IN-SwaraNeural");
    }

    #[test]
    fn a_voice_picked_while_reading_takes_over_from_the_word_being_read() {
        let mut s = Screen::new(
            book(&["Alpha beta gamma delta."]),
            90,
            30,
            aloud(ViewerOptions::default()),
        );
        s.press(KeyCode::Char('a'));
        listen(&mut s, 1.2);
        assert_eq!(marked(&mut s), "beta");
        s.press(KeyCode::Char('s'));
        for c in "sonia".chars() {
            s.press(KeyCode::Char(c));
        }
        s.press(KeyCode::Enter);
        let frame = listen(&mut s, 0.0);
        assert!(frame.contains("▶ Sonia"), "{frame}");
        assert_eq!(marked(&mut s), "beta");
        listen(&mut s, 1.1);
        assert_eq!(marked(&mut s), "gamma");
    }

    #[test]
    fn the_screen_follows_the_word_read_aloud() {
        let text: String = (1..=60)
            .map(|i| format!("Sentence number {i}.\n\n"))
            .collect();
        let mut s = Screen::new(
            Doc::whole("Article", text),
            60,
            12,
            aloud(ViewerOptions::default()),
        );
        s.press(KeyCode::Char('a'));
        listen(&mut s, 0.0);
        for _ in 0..20 {
            s.press(KeyCode::Char('.'));
            listen(&mut s, 0.0);
        }
        let frame = s.draw();
        assert!(frame.contains("Sentence number 21."), "{frame}");
        assert_eq!(marked(&mut s), "Sentence");
    }

    #[test]
    fn escape_stops_reading_aloud_before_quitting() {
        let mut s = Screen::new(
            book(&["Alpha beta."]),
            80,
            20,
            aloud(ViewerOptions::default()),
        );
        s.press(KeyCode::Char('a'));
        listen(&mut s, 0.0);
        s.press(KeyCode::Esc);
        assert!(!s.app.narrator.active() && !s.app.quit);
        assert_eq!(marked(&mut s), "");
        s.press(KeyCode::Esc);
        assert!(s.app.quit);
    }

    /// `count` short paragraphs, so a document is taller than the screen.
    fn filler(count: usize) -> String {
        (0..count).map(|n| format!("Filler {n}.\n\n")).collect()
    }

    /// The outline entry the panel marks as the one the text is under.
    fn picked(frame: &str) -> String {
        frame
            .lines()
            .find_map(|line| {
                // Up to the sidebar's edge, which is no part of an entry.
                let beside: String = line.chars().take_while(|&c| c != '│').collect();
                beside.split_once('›').map(|(_, entry)| {
                    entry
                        .trim()
                        .trim_start_matches(['▾', '▸'])
                        .trim()
                        .to_owned()
                })
            })
            .unwrap_or_default()
    }

    #[test]
    fn the_outline_beside_the_text_lists_the_page_s_headings() {
        let doc = Doc::whole("Doc", "# One\n\nShort.\n\n## Two\n\nShort too.");
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        let frame = s.press(KeyCode::Char('t'));
        assert_eq!(picked(&frame), "One");
        assert!(frame.contains("Two"), "{frame}");
        // The text keeps its own column to the right of it, and still shows.
        assert!(s.app.column.x >= OUTLINE_COLUMNS);
        assert!(frame.contains("Short too."), "{frame}");
    }

    #[test]
    fn dragging_the_outline_s_edge_resizes_it() {
        let text = format!("# One\n\n{}", filler(40));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        let frame = s.press(KeyCode::Char('t'));
        let edge = OUTLINE_COLUMNS - 1;
        // A faint line marks the edge to take hold of.
        let first = frame.lines().next().unwrap_or_default();
        assert_eq!(first.chars().nth(edge as usize), Some('│'), "{frame}");
        s.mouse(MouseEventKind::Down(MouseButton::Left), edge, 5);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), 50, 5);
        assert_eq!(s.app.beside, 51);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), 5, 6);
        assert_eq!(s.app.beside, 20, "no narrower than its least");
        s.mouse(MouseEventKind::Up(MouseButton::Left), 5, 6);
        // Let go, a drag elsewhere is the text's again and leaves the sidebar alone.
        s.mouse(MouseEventKind::Drag(MouseButton::Left), 60, 6);
        assert_eq!(s.app.beside, 20);
        assert!(s.app.selection.is_none());
    }

    #[test]
    fn angle_brackets_resize_the_outline_beside_the_text() {
        let doc = Doc::whole("Doc", "# One\n\nShort.\n\n## Two\n\nShort too.");
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        assert_eq!(s.app.beside, OUTLINE_COLUMNS);
        let width = s.app.width;
        s.press(KeyCode::Char('>'));
        assert_eq!(s.app.beside, OUTLINE_COLUMNS + 4);
        // The keys go to the sidebar, not to the reading column's width.
        assert_eq!(s.app.width, width);
        // It narrows no further than its least, and widens no further than the screen allows.
        for _ in 0..20 {
            s.press(KeyCode::Char('<'));
        }
        assert_eq!(s.app.beside, 20);
        for _ in 0..40 {
            s.press(KeyCode::Char('>'));
        }
        assert_eq!(s.app.beside, 80);
        s.terminal.backend_mut().resize(90, 30);
        s.draw();
        assert_eq!(s.app.beside, 90 - MIN_WIDTH - 4);
        // Closed and opened again, it keeps the width it was given.
        s.terminal.backend_mut().resize(120, 30);
        s.press(KeyCode::Char('t'));
        s.press(KeyCode::Char('t'));
        assert_eq!(s.app.beside, 80);
    }

    #[test]
    fn t_and_t_toggle_and_switch_the_outline_form() {
        let doc = Doc::whole("Doc", "# One\n\nShort.\n\n## Two\n\nShort too.");
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        assert_eq!(s.app.form(), Some(OutlineForm::Sidebar));
        // The same key closes it again.
        s.press(KeyCode::Char('t'));
        assert!(s.app.outline.is_none());
        // The other key opens the window; the first switches to the sidebar.
        s.press(KeyCode::Char('T'));
        assert_eq!(s.app.form(), Some(OutlineForm::Window));
        // A fold made in one form is kept in the other.
        s.press(KeyCode::Char('h'));
        assert_eq!(shown(&s), ["One"]);
        s.press(KeyCode::Char('t'));
        assert_eq!(s.app.form(), Some(OutlineForm::Sidebar));
        assert_eq!(shown(&s), ["One"]);
        s.press(KeyCode::Char('T'));
        assert_eq!(s.app.form(), Some(OutlineForm::Window));
        assert_eq!(shown(&s), ["One"]);
        s.press(KeyCode::Char('T'));
        assert!(s.app.outline.is_none());
    }

    #[test]
    fn a_window_over_the_text_takes_every_key() {
        let text = format!("# One\n\n{}## Two\n\n{}", filler(30), filler(30));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('T'));
        let before = s.app.offset;
        // Nothing reaches the text behind the window: it doesn't scroll, and
        // no other panel opens under it.
        for code in [KeyCode::PageDown, KeyCode::Char(' '), KeyCode::Char('?')] {
            s.press(code);
        }
        assert_eq!(s.app.offset, before);
        assert!(!matches!(s.app.dialog, Dialog::Help));
        assert_eq!(s.app.form(), Some(OutlineForm::Window));
        // `q` closes the window and leaves the reader open.
        s.press(KeyCode::Char('q'));
        assert_eq!(s.app.form(), None);
        assert!(!s.app.quit);
    }

    #[test]
    fn the_outline_mouse_stops_following_narration_only_when_the_text_moves() {
        let text = format!("# One\n\n{}## Two\n\n{}", filler(14), filler(20));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        s.app.follow = true;
        let click = MouseEventKind::Down(MouseButton::Left);
        assert_eq!(picked(&s.mouse(click, 3, 2)), "Two");
        assert!(!s.app.follow);
        s.app.follow = true;
        s.mouse(click, 3, 2);
        assert!(s.app.follow);
        assert_eq!(picked(&s.mouse(MouseEventKind::ScrollUp, 3, 2)), "One");
        assert!(!s.app.follow);
    }

    #[test]
    fn an_outline_move_puts_that_heading_at_the_top_of_the_text() {
        let text = format!(
            "# One\n\n{}## Two\n\n{}### Three\n\n{}",
            filler(14),
            filler(14),
            filler(14)
        );
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        let frame = s.press(KeyCode::Char('j'));
        assert_eq!(picked(&frame), "Two");
        let row = s.app.laid(0).heading(1).expect("Two is numbered").row;
        assert_eq!(s.app.offset, row + 1);
        assert!(s.text(OUTLINE_COLUMNS)[0].contains("Two"), "{frame}");
        // And back up to the first.
        let frame = s.press(KeyCode::Char('k'));
        assert_eq!(picked(&frame), "One");
        let one = s.app.laid(0).heading(0).expect("One is numbered").row;
        assert_eq!(s.app.offset, one + 1);
    }

    /// The entries the outline panel shows, in order.
    fn shown(s: &Screen) -> Vec<String> {
        let open = s.app.outline.as_ref().expect("an outline is open");
        open.tree
            .visible()
            .iter()
            .map(|&node| open.tree.nodes[node].label.clone())
            .collect()
    }

    #[test]
    fn the_outline_follows_the_text_as_it_scrolls() {
        let text = format!("# One\n\n{}## Two\n\n{}", filler(14), filler(20));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        assert_eq!(picked(&s.draw()), "One");
        // The wheel scrolls the text, and the panel says where it got to.
        let two = s.app.laid(0).heading(1).expect("Two is numbered").row;
        for _ in 0..20 {
            if s.app.offset > two {
                break;
            }
            s.mouse(MouseEventKind::ScrollDown, 100, 5);
        }
        assert_eq!(picked(&s.draw()), "Two");
        // And back up, within the first section again.
        s.app.scroll_by(-(two as isize));
        s.draw();
        assert_eq!(picked(&s.draw()), "One");
    }

    #[test]
    fn crossing_a_page_moves_the_outline_to_that_page_s_headings() {
        // The same headings on both pages: still another tree, its folds not carried over.
        let page = format!(
            "# First\n\n## Child\n\n{}\n\n## Third\n\n{}",
            filler(20),
            filler(5)
        );
        let mut s = Screen::new(
            book(&[page.as_str(), page.as_str()]),
            90,
            20,
            ViewerOptions::default(),
        );
        s.press(KeyCode::Char('t'));
        assert_eq!(picked(&s.draw()), "Child");
        assert_eq!(shown(&s), ["First", "Child", "Third"]);
        s.press(KeyCode::Char('h'));
        assert_eq!(shown(&s), ["First"]);
        for _ in 0..20 {
            if s.app.current > 0 {
                break;
            }
            s.app.scroll_by(10);
        }
        // Past the page's first heading, still above its last.
        s.app.scroll_by(10);
        assert_eq!(picked(&s.draw()), "Child");
        assert_eq!(shown(&s), ["First", "Child", "Third"]);
        // On the blank row just above Child the text is still under First.
        let child = s.app.laid(1).heading(1).expect("Child is numbered").row;
        let top = s.app.prefix(1) + child - 1;
        s.app.scroll_by(top as isize - s.app.offset as isize);
        assert_eq!(picked(&s.draw()), "First");
    }

    #[test]
    fn the_same_title_twice_keeps_its_own_place() {
        let text = format!("## Notes\n\n{}## Notes\n\n{}", filler(14), filler(20));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        s.press(KeyCode::Char('j'));
        let second = s.app.laid(0).heading(1).expect("the second Notes").row;
        assert_eq!(s.app.offset, second + 1);
        assert_eq!(picked(&s.draw()), "Notes");
        // The first is still its own entry, above this one.
        s.press(KeyCode::Char('k'));
        let first = s.app.laid(0).heading(0).expect("the first Notes").row;
        assert_eq!(s.app.offset, first + 1);
    }

    #[test]
    fn a_short_title_drawn_as_large_letters_is_gone_to() {
        let text = format!("# Hi\n\n{}# Ho\n\n{}", filler(14), filler(20));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        let frame = s.press(KeyCode::Char('j'));
        let ho = s.app.laid(0).heading(1).expect("Ho is numbered").row;
        assert_eq!(s.app.offset, ho + 1);
        // Large letters are not in the page text, so this is the drawn row.
        assert!(s.text(OUTLINE_COLUMNS)[0].contains('█'), "{frame}");
    }
    #[test]
    fn a_search_lists_its_matches_and_enter_goes_to_the_picked_one() {
        let text = format!(
            "# Alpha\n\n{}## Beta\n\n{}## Trot\n\n{}# Beta again\n\n{}",
            filler(10),
            filler(14),
            filler(10),
            filler(20)
        );
        let mut s = Screen::new(Doc::whole("Doc", text), 150, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        s.press(KeyCode::Char('/'));
        for c in "bet".chars() {
            s.press(KeyCode::Char(c));
        }
        // The matches, and the entry above the first, which holds it.
        assert_eq!(shown(&s), ["Alpha", "Beta", "Beta again"]);
        let frame = s.draw();
        assert_eq!(picked(&frame), "Beta");
        assert!(frame.contains("“bet▏” · 2 of 4"), "{frame}");
        // Backspace takes a letter off the filter while it is typed.
        s.press(KeyCode::Backspace);
        assert_eq!(s.app.outline.as_ref().unwrap().tree.filter.text(), "be");
        // Tab moves on to the next match; Enter puts the text there and ends the search.
        s.press(KeyCode::Tab);
        s.press(KeyCode::Enter);
        let again = s
            .app
            .laid(0)
            .heading(3)
            .expect("Beta again is numbered")
            .row;
        assert_eq!(s.app.offset, again + 1);
        assert_eq!(shown(&s), ["Alpha", "Beta", "Trot", "Beta again"]);
        assert_eq!(picked(&s.draw()), "Beta again");
        // Escape ends a search and leaves the text where it is.
        let before = s.app.offset;
        s.press(KeyCode::Char('/'));
        for c in "alp".chars() {
            s.press(KeyCode::Char(c));
        }
        assert_eq!(picked(&s.draw()), "Alpha");
        s.press(KeyCode::Esc);
        assert_eq!(s.app.offset, before);
        assert_eq!(s.app.outline.as_ref().unwrap().tree.filter.text(), "");
        // Escape then closes the outline.
        s.press(KeyCode::Esc);
        assert!(s.app.outline.is_none());
    }
    #[test]
    fn a_resize_keeps_the_outline_and_its_jump_follows_the_new_layout() {
        let text = format!("# One\n\n{}## Two\n\n{}", filler(14), filler(20));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        s.terminal.backend_mut().resize(100, 26);
        s.draw();
        let frame = s.press(KeyCode::Char('j'));
        let two = s.app.laid(0).heading(1).expect("Two is numbered").row;
        assert_eq!(s.app.offset, two + 1);
        assert!(s.app.column.width < 76, "the column was relaid out");
        assert!(s.text(OUTLINE_COLUMNS)[0].contains("Two"), "{frame}");
    }
    #[test]
    fn a_page_without_headings_says_there_is_nothing_to_outline() {
        let doc = Doc::whole("Doc", "Just words.");
        let mut s = Screen::new(doc, 120, 30, ViewerOptions::default());
        let frame = s.press(KeyCode::Char('t'));
        assert!(s.app.outline.is_none());
        assert!(frame.contains("this page has no headings"), "{frame}");
    }

    #[test]
    fn the_outline_window_jumps_and_esc_leaves_the_text_where_it_went() {
        let text = format!("# One\n\n{}## Two\n\n{}", filler(14), filler(20));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        let frame = s.press(KeyCode::Char('T'));
        assert!(frame.contains("Outline"), "{frame}");
        assert!(frame.contains("Two"), "{frame}");
        let frame = s.press(KeyCode::Char('j'));
        assert!(
            frame.lines().any(|line| line
                .split_once('›')
                .is_some_and(|(_, rest)| rest.contains("Two"))),
            "{frame}"
        );
        let two = s.app.laid(0).heading(1).expect("Two is numbered").row;
        assert_eq!(s.app.offset, two + 1);
        // The window is shut, and the text stays where the outline left it.
        let frame = s.press(KeyCode::Esc);
        assert!(s.app.outline.is_none());
        assert_eq!(s.app.offset, two + 1);
        assert!(s.text(0)[0].contains("Two"), "{frame}");
        assert!(!s.app.overlaying());
    }

    #[test]
    fn a_heading_near_the_end_of_a_paged_text_stays_marked_after_the_pull_back() {
        let text = format!(
            "# One\n\n{}\n\n## Near the end\n\nmore.\n\n## Last\n\nend.",
            filler(40)
        );
        let mut s = Screen::new(book(&[&text]), 150, 34, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        let frame = s.press(KeyCode::Char('j'));
        assert_eq!(picked(&frame), "Near the end", "{frame}");
    }

    #[test]
    fn a_screen_too_narrow_for_both_keeps_the_text() {
        let doc = Doc::whole("Doc", "# One\n\nwords");
        let mut s = Screen::new(doc, 40, 20, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        assert!(s.app.outline.is_none());
        assert_eq!(
            s.app.notice.as_deref(),
            Some("the screen is too narrow for the outline")
        );
        s.terminal.backend_mut().resize(60, 20);
        s.draw();
        s.press(KeyCode::Char('t'));
        assert!(s.app.outline.is_some());
        s.terminal.backend_mut().resize(40, 20);
        s.draw();
        assert!(s.app.outline.is_none());
    }

    #[test]
    fn a_resize_before_the_next_frame_is_seen_by_the_outline_key() {
        // The terminal narrows and `t` arrives in the same batch, before a draw.
        let doc = Doc::whole("Doc", "# One\n\nwords");
        let mut s = Screen::new(doc, 120, 20, ViewerOptions::default());
        s.draw();
        s.terminal.backend_mut().resize(40, 20);
        s.app.resized(40);
        s.tap(KeyCode::Char('t'));
        assert!(s.app.outline.is_none());
        assert_eq!(
            s.app.notice.as_deref(),
            Some("the screen is too narrow for the outline")
        );
        // And the other way: widened, then `t` before a draw.
        s.terminal.backend_mut().resize(120, 20);
        s.app.resized(120);
        s.tap(KeyCode::Char('t'));
        assert!(s.app.outline.is_some());
    }

    #[test]
    fn opening_the_sidebar_over_a_paged_text_keeps_the_place_read() {
        // 120 columns pages the text; the sidebar leaves too few, so it scrolls.
        let page = filler(60);
        let mut s = Screen::new(
            book(&[page.as_str(), page.as_str()]),
            120,
            30,
            ViewerOptions::default(),
        );
        s.draw();
        assert_eq!(s.app.mode, Mode::Paged);
        s.app.scroll_by(20);
        let top = |s: &mut Screen, skip: u16| {
            s.text(skip)
                .into_iter()
                .find(|line| line.contains("Filler"))
                .map(|line| line.trim().to_owned())
                .unwrap_or_default()
        };
        let before = top(&mut s, 0);
        assert_ne!(
            before, "Filler 0.",
            "the text was read past the page's start"
        );
        // Filler has no headings, so the book gets a bookmark to outline.
        s.app.doc.bookmarks = vec![crate::doc::Bookmark {
            title: "Start".into(),
            depth: 0,
            page: 0,
        }];
        s.press(KeyCode::Char('t'));
        assert_eq!(s.app.mode, Mode::Scroll);
        assert_eq!(top(&mut s, OUTLINE_COLUMNS), before);
    }

    #[test]
    fn jumping_to_the_last_heading_highlights_it_despite_clamp_end() {
        // The end of the document is short, so clamp_end pulls the view back
        // and the last heading does not land on the top row. It must still be
        // the highlighted entry, and a further j must not get stuck.
        let text = format!("# One\n\n{}## Last\n\nend.", filler(15));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        let frame = s.press(KeyCode::Char('G'));
        assert_eq!(picked(&frame), "Last", "{frame}");
        assert!(
            s.text(0).iter().any(|line| line.contains("Last")),
            "the last heading is on screen: {frame}"
        );
    }

    #[test]
    fn a_second_step_goes_on_from_the_one_the_first_reached() {
        // Two keys can arrive before a frame is drawn: the second one must move
        // on from where the first jumped to, not from the screen the first
        // frame still shows.
        let text = format!(
            "## One\n\n{}## Two\n\n{}## Three\n\n{}",
            filler(14),
            filler(14),
            filler(14)
        );
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        s.tap(KeyCode::Char('j'));
        s.tap(KeyCode::Char('j'));
        let frame = s.draw();
        assert_eq!(picked(&frame), "Three", "{frame}");
        assert!(
            s.text(OUTLINE_COLUMNS)
                .iter()
                .any(|line| line.contains("Three")),
            "the third heading is on screen: {frame}"
        );
    }

    #[test]
    fn a_move_past_the_last_heading_leaves_the_text_where_it_is() {
        let text = format!("## One\n\n{}## Two\n\n{}", filler(14), filler(60));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        s.press(KeyCode::Char('G'));
        assert_eq!(picked(&s.draw()), "Two");
        // Read on below the last heading: a step down has nowhere to go, and
        // must not pull the text back to the heading.
        let two = s.app.laid(0).heading(1).expect("Two is numbered").row;
        s.app.scroll_by((two + 5) as isize);
        let before = s.app.offset;
        assert!(before > two, "the text is read past the heading");
        s.press(KeyCode::Char('j'));
        assert_eq!(s.app.offset, before);
        assert_eq!(picked(&s.draw()), "Two");
    }

    #[test]
    fn folding_a_leaf_heading_folds_the_group_it_hangs_under() {
        // The cursor is on a child heading with nothing under it. `h` folds the
        // nearest ancestor that has children, the same as a file in a diff.
        let text = format!(
            "# One\n\n{}## Child\n\n{}## Other\n\n{}",
            filler(14),
            filler(14),
            filler(14)
        );
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        // Move off the root onto the child, which is the highlighted entry.
        s.press(KeyCode::Char('j'));
        assert_eq!(picked(&s.draw()), "Child");
        s.press(KeyCode::Char('h'));
        assert_eq!(shown(&s), ["One"], "the ancestor folded its children");
    }
    #[test]
    fn a_release_over_the_outline_ends_a_drag_begun_in_the_text() {
        let text = format!("# One\n\n{}", filler(30));
        let mut s = Screen::new(Doc::whole("Doc", text), 150, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        let (x, y) = s.find("Filler 3.");
        assert!(x > OUTLINE_COLUMNS, "the text is beside the outline");
        s.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        s.mouse(MouseEventKind::Drag(MouseButton::Left), x + 4, y);
        s.mouse(MouseEventKind::Up(MouseButton::Left), 10, y);
        assert!(
            matches!(s.app.drag, Drag::Idle),
            "the drag begun in the text never ended"
        );
    }
    /// A page of text taller than the screen, so a jump to it stays on it.
    fn tall(title: &str) -> String {
        format!("# {title}\n\n{}", filler(30))
    }

    #[test]
    fn a_documents_bookmarks_are_outlined_and_turn_to_their_pages() {
        let pages = [tall("First"), tall("Second"), tall("Third")];
        let mut s = Screen::new(
            bookmarked(
                &[pages[0].as_str(), pages[1].as_str(), pages[2].as_str()],
                &[("First", 0, 0), ("Nested", 1, 1), ("Third", 0, 2)],
            ),
            120,
            30,
            ViewerOptions::default(),
        );
        let frame = s.press(KeyCode::Char('t'));
        // The tree is the book's own, at its own depths, whatever the page shows.
        assert_eq!(shown(&s), ["First", "Nested", "Third"]);
        assert_eq!(picked(&frame), "First");
        let frame = s.press(KeyCode::Char('j'));
        assert_eq!(s.app.current, 1);
        assert_eq!(picked(&frame), "Nested");
        assert!(frame.contains("2 / 3"), "{frame}");
        let frame = s.press(KeyCode::Char('j'));
        assert_eq!(s.app.current, 2);
        assert_eq!(picked(&frame), "Third");
        // And back up.
        let frame = s.press(KeyCode::Char('k'));
        assert_eq!(s.app.current, 1);
        assert_eq!(picked(&frame), "Nested");
    }

    #[test]
    fn a_bookmark_outline_follows_the_page_being_read() {
        let pages = [tall("First"), tall("Second"), tall("Third")];
        let mut s = Screen::new(
            bookmarked(
                &[pages[0].as_str(), pages[1].as_str(), pages[2].as_str()],
                &[("First", 0, 0), ("Third", 0, 2)],
            ),
            120,
            30,
            ViewerOptions::default(),
        );
        s.press(KeyCode::Char('t'));
        assert_eq!(picked(&s.draw()), "First");
        s.app.go_to_page(2, false);
        assert_eq!(picked(&s.draw()), "Third");
        s.app.go_to_page(0, false);
        assert_eq!(picked(&s.draw()), "First");
    }

    #[test]
    fn bookmarks_sharing_a_page_are_walked_one_by_one() {
        // Three entries on one page: a second `j` must leave the entry the
        // first one landed on, not look the page up again and find the same.
        let pages = [tall("First")];
        let mut s = Screen::new(
            bookmarked(
                &[pages[0].as_str()],
                &[("Alpha", 0, 0), ("Beta", 0, 0), ("Gamma", 0, 0)],
            ),
            120,
            30,
            ViewerOptions::default(),
        );
        let frame = s.press(KeyCode::Char('t'));
        assert_eq!(picked(&frame), "Alpha", "{frame}");
        let frame = s.press(KeyCode::Char('j'));
        assert_eq!(picked(&frame), "Beta", "{frame}");
        let frame = s.press(KeyCode::Char('j'));
        assert_eq!(picked(&frame), "Gamma", "{frame}");
        let frame = s.press(KeyCode::Char('k'));
        assert_eq!(picked(&frame), "Beta", "{frame}");
    }
    #[test]
    fn a_click_on_the_sidebar_does_not_select_text() {
        let text = format!("# One\n\n{}", filler(10));
        let mut s = Screen::new(Doc::whole("Doc", text), 120, 30, ViewerOptions::default());
        s.press(KeyCode::Char('t'));
        assert!(s.app.selection.is_none());
        s.mouse(MouseEventKind::Down(MouseButton::Left), 5, 2);
        assert!(
            s.app.selection.is_none(),
            "the click was kept out of the text"
        );
        assert!(s.app.outline.is_some());
    }

    #[test]
    fn osc_color_replies_parse_in_any_digit_count() {
        assert_eq!(
            parse_color_reply("\x1b]10;rgb:ffff/8080/0000\x1b\\"),
            Some([255, 128, 0])
        );
        assert_eq!(
            parse_color_reply("\x1b]10;rgb:ff/00/80\x07"),
            Some([255, 0, 128])
        );
        assert_eq!(
            parse_color_reply("\x1b]11;rgba:ffff/ffff/ffff/ffff\x1b\\"),
            Some([255, 255, 255])
        );
        assert_eq!(parse_color_reply("garbage"), None);
    }

    /// Opens the Ask dialog on a passage and types `question`; `\n` is alt+enter.
    fn ask(screen: &mut Screen, question: &str) -> String {
        screen.app.dialog = Dialog::Ask {
            typed: TextBox::default(),
            passage: "Body text.".into(),
            context: String::new(),
        };
        for ch in question.chars() {
            let (code, modifiers) = match ch {
                '\n' => (KeyCode::Enter, KeyModifiers::ALT),
                c => (KeyCode::Char(c), KeyModifiers::NONE),
            };
            screen.key(KeyEvent {
                code,
                modifiers,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            });
        }
        screen.draw()
    }

    #[test]
    fn a_long_question_in_the_ask_dialog_wraps_and_shows_its_last_word() {
        let mut screen = Screen::new(book(&["Body text."]), 60, 20, ViewerOptions::default());
        let question = "why does this paragraph say the cache is cleared on every start \
                        when the code above keeps it between runs of the zebra";
        let shown = ask(&mut screen, question);
        assert!(shown.contains("why does"), "{shown}");
        assert!(shown.contains("zebra▏"), "{shown}");
    }

    #[test]
    fn a_one_line_question_wider_than_the_hint_stays_on_one_line() {
        let mut screen = Screen::new(book(&["Body text."]), 100, 20, ViewerOptions::default());
        let question = "aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj";
        let shown = ask(&mut screen, question);
        assert!(shown.contains(&format!("{question}▏")), "{shown}");
    }

    #[test]
    fn alt_enter_in_the_ask_dialog_starts_a_new_line() {
        let mut screen = Screen::new(book(&["Body text."]), 60, 20, ViewerOptions::default());
        let shown = ask(&mut screen, "first line\nsecond line");
        let first = shown.lines().position(|l| l.contains("first line"));
        let second = shown.lines().position(|l| l.contains("second line▏"));
        assert!(first.is_some() && second.is_some(), "{shown}");
        assert_eq!(second, first.map(|row| row + 1), "{shown}");
    }

    #[test]
    fn the_ask_dialog_edits_at_the_cursor_and_draws_the_cursor_there() {
        let mut screen = Screen::new(book(&["Body text."]), 60, 20, ViewerOptions::default());
        ask(&mut screen, "ac");
        let tap = |screen: &mut Screen, code, modifiers| {
            screen.key(KeyEvent {
                code,
                modifiers,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            });
        };
        tap(&mut screen, KeyCode::Left, KeyModifiers::NONE);
        tap(&mut screen, KeyCode::Char('b'), KeyModifiers::NONE);
        tap(&mut screen, KeyCode::End, KeyModifiers::NONE);
        tap(&mut screen, KeyCode::Enter, KeyModifiers::ALT);
        tap(&mut screen, KeyCode::Char('d'), KeyModifiers::NONE);
        tap(&mut screen, KeyCode::Char('e'), KeyModifiers::NONE);
        tap(&mut screen, KeyCode::Up, KeyModifiers::NONE);
        tap(&mut screen, KeyCode::Delete, KeyModifiers::NONE);
        let shown = screen.draw();
        assert!(shown.contains("ab▏"), "{shown}");
        let Dialog::Ask { typed, .. } = &screen.app.dialog else {
            panic!("expected the Ask dialog");
        };
        assert_eq!(typed.text(), "ab\nde");
    }

    #[test]
    fn the_ask_dialog_keeps_the_cursor_visible_when_the_question_is_taller_than_the_screen() {
        let mut screen = Screen::new(book(&["Body text."]), 60, 12, ViewerOptions::default());
        let question = "word ".repeat(80) + "zebra";
        let shown = ask(&mut screen, &question);
        assert!(shown.contains("zebra▏"), "{shown}");
        assert!(shown.contains("enter ask"), "{shown}");
    }

    #[test]
    fn a_typed_caret_character_does_not_hide_the_real_cursor() {
        let mut screen = Screen::new(book(&["Body text."]), 60, 12, ViewerOptions::default());
        let shown = ask(&mut screen, "▏\na\nb\nc\nd");
        assert!(shown.contains("d▏"), "{shown}");
    }

    #[test]
    fn the_wrapped_question_names_the_line_that_holds_a_character() {
        let text = "one two three";
        assert_eq!(wrap_question_at(text, 8, 0).1, 0);
        assert_eq!(wrap_question_at(text, 8, 9).1, 1, "three moved down");
        assert_eq!(wrap_question_at("ab\ncd", 20, 3).1, 1);
    }

    #[test]
    fn a_question_wraps_at_spaces_keeps_its_line_breaks_and_breaks_long_words() {
        assert_eq!(wrap_question("one two three", 8), ["one two ", "three"]);
        assert_eq!(wrap_question("one\ntwo", 20), ["one", "two"]);
        assert_eq!(wrap_question("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap_question("trailing ", 20), ["trailing "]);
        assert_eq!(wrap_question("one two", 3), ["one", "two"]);
        assert_eq!(wrap_question("", 20), [""]);
        assert_eq!(wrap_question("日本語の文", 4), ["日本", "語の", "文"]);
    }
}
