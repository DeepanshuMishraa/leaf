//! Margin's plan screen: the plan split into numbered blocks, notes on each
//! block or on the whole plan, and a verdict that sends them all at once.

use std::collections::HashSet;
use std::io::{self, Write as _};
use std::process::Command;
use std::time::Duration;

use base64::Engine;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block as Frame_, BorderType, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::config::{KeysConfig, PlanConfig};
use crate::diffkeys::VerdictAction;
use crate::doc::{WATCH_TICK, Watch};
use crate::hue::Hue;
use crate::keymap::Keymap;
use crate::look::Look;
use crate::mermaid::{self, Diagram};
use crate::mono::Rgb;
use crate::planblocks::{self, Block};
use crate::plandiagrams::Diagrams;
use crate::plankeys::{PlanAction, PlanNotesAction, PlanQuitAction};
use crate::prmedia::Gallery;
use crate::render::{self, DIM, Figure, Laid};
use crate::review::{Notes, Outcome, PlanEdit, PlanNote, PlanTarget, Review, Verdict};
use crate::scheme::Colors;
use crate::textbox::{self, TextBox};
use crate::theme;
use crate::windowtitle::window_title;

/// Widest the plan's text gets.
const MAX_TEXT_WIDTH: u16 = 80;
/// Block numbers and the bar marking the block under the cursor.
const GUTTER: u16 = 6;
const WHEEL_STEP: usize = 3;
const EDGE_SCROLL_TICK: Duration = Duration::from_millis(80);
const ACCENT: Color = Color::Blue;
const SELECTION: Color = Color::Indexed(8);
/// Diagram colors on a light theme the terminal didn't describe.
const LIGHT_INK: Rgb = [31, 31, 31];
const LIGHT_PAPER: Rgb = [255, 255, 255];

/// Hears the unsent notes, as JSON, each time they change; `None` once the
/// review is sent and there's nothing left to keep.
pub type SaveDraft = Box<dyn FnMut(Option<&str>)>;

/// What is being reviewed.
pub struct Plan {
    /// Shown in the header and the review: the plan's path, usually.
    pub subject: String,
    pub source: String,
    pub watch: Option<Watch>,
    /// The plan's round, from the second submission on.
    pub round: Option<u32>,
    /// The plan as the round before submitted it, to show what changed.
    pub previous: Option<String>,
    /// Notes left last time and not sent, as `save` wrote them.
    pub draft: Option<String>,
    pub save: SaveDraft,
}

/// Where the cursor is: the row for notes on the whole plan, or a block
/// (0-based into the blocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Global,
    Block(usize),
}

/// What the composer is writing. `editing` names the note being rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Writing {
    Comment {
        target: PlanTarget,
        editing: Option<usize>,
    },
    Replace {
        target: PlanTarget,
        editing: Option<usize>,
    },
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Composer {
    writing: Writing,
    text: TextBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    None,
    Help,
    Verdict,
    Quit,
    /// Every note, with the one picked.
    Notes {
        selected: usize,
    },
}

/// One row of the notes list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listed {
    /// The note on the whole plan.
    Global,
    /// `notes[index]`.
    Note(usize),
}

/// `[plan] jump`: where `]`, `[`, `D` and the other block jumps leave the
/// block they land on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Jump {
    /// Scroll only as far as it takes to show the block's first line.
    #[default]
    Nearest,
    /// Scroll the block's first line to the top of the screen.
    Top,
}

/// One character position inside a laid-out block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TextPos {
    block: usize,
    offset: usize,
}

/// Text selected in the plan: character offsets normalized to `start..end`.
/// A single-block selection can attach a comment, removal or replacement;
/// dragging across blocks copies the whole span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Selection {
    start: TextPos,
    end: TextPos,
}

impl Selection {
    fn single(block: usize, start: usize, end: usize) -> Self {
        Self {
            start: TextPos {
                block,
                offset: start,
            },
            end: TextPos { block, offset: end },
        }
    }

    /// Inclusive range covering both endpoints of a drag.
    fn between(a: TextPos, b: TextPos) -> Self {
        if b >= a {
            Self {
                start: a,
                end: TextPos {
                    block: b.block,
                    offset: b.offset + 1,
                },
            }
        } else {
            Self {
                start: b,
                end: TextPos {
                    block: a.block,
                    offset: a.offset + 1,
                },
            }
        }
    }

    fn single_block(self) -> Option<(usize, usize, usize)> {
        (self.start.block == self.end.block).then_some((
            self.start.block,
            self.start.offset,
            self.end.offset,
        ))
    }

    fn range_in(self, block: usize, len: usize) -> Option<(usize, usize)> {
        if block < self.start.block || block > self.end.block {
            return None;
        }
        let from = if block == self.start.block {
            self.start.offset.min(len)
        } else {
            0
        };
        let to = if block == self.end.block {
            self.end.offset.min(len)
        } else {
            len
        };
        (from < to).then_some((from, to))
    }
}

/// One screen row of the plan, and what it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    GlobalTitle,
    /// Row `line` of the box holding the note on the whole plan: its top
    /// edge, then the note's lines, then its bottom edge.
    GlobalNote {
        line: usize,
    },
    Text {
        block: usize,
        row: usize,
    },
    Note {
        block: usize,
        note: usize,
    },
    Gap,
}

impl Row {
    fn focus(self) -> Option<Focus> {
        match self {
            Row::GlobalTitle | Row::GlobalNote { .. } => Some(Focus::Global),
            Row::Text { block, .. } | Row::Note { block, .. } => Some(Focus::Block(block)),
            Row::Gap => None,
        }
    }
}

fn hue_of(edit: &PlanEdit) -> Color {
    match edit {
        PlanEdit::Comment(_) => Hue::Yellow.marker(),
        PlanEdit::Remove => Hue::Red.marker(),
        PlanEdit::Replace(_) => Hue::Blue.marker(),
    }
}

/// A diagram's size for layout: as wide as `width` columns allow, up to the
/// most it's drawn sharp at, and as tall as that makes it. A diagram drawn
/// to fit a figure's height cap shrinks its labels past reading.
fn diagram_size(diagram: &Diagram, width: u16, cell: (u16, u16)) -> render::ImageSize {
    let sharpest = diagram.size.0 * mermaid::MAX_SCALE / u32::from(cell.0.max(1));
    let cols = u16::try_from(sharpest)
        .unwrap_or(u16::MAX)
        .clamp(1, width.max(1));
    render::ImageSize {
        pixels: diagram.size,
        kind: render::ImageKind::Zoomed(cols),
    }
}

/// The ink and paper diagrams are drawn in. The theme says whether the
/// background is light, and gives its color when it knows it; the colors the
/// terminal answered are used only when they agree, so a reply that never
/// came doesn't leave a light pane with diagrams drawn for a dark one.
fn diagram_colors(colors: Colors, (ink, paper): (Option<Rgb>, Option<Rgb>)) -> (Rgb, Rgb) {
    let light = colors.light;
    let paper = colors
        .theme
        .map(|theme| theme.background)
        .or(paper.filter(|paper| theme::is_light(*paper) == light))
        .unwrap_or(if light {
            LIGHT_PAPER
        } else {
            crate::viewer::FALLBACK_PAPER
        });
    let ink = ink
        .filter(|ink| theme::is_light(*ink) != light)
        .unwrap_or(if light {
            LIGHT_INK
        } else {
            crate::viewer::FALLBACK_INK
        });
    (ink, paper)
}

/// Where the `nth` diagram of block `block` is held in the gallery.
fn diagram_href(block: usize, nth: usize) -> String {
    format!("leaf-plan:diagram-{block}-{nth}")
}

/// Where each image in `markdown` points, as the parser reads it (with
/// entities decoded), so a name made up for a diagram can avoid them all.
fn image_destinations(markdown: &str) -> Vec<String> {
    use pulldown_cmark::{Event, Parser, Tag};
    Parser::new_ext(markdown, render::MARKDOWN)
        .filter_map(|event| match event {
            Event::Start(Tag::Image { dest_url, .. }) => Some(dest_url.into_string()),
            _ => None,
        })
        .collect()
}

/// A diagram drawn in a block in place of its fence.
#[derive(Debug, Clone, PartialEq)]
struct Drawn {
    /// Its first row among the block's rows, and how many it covers.
    top: usize,
    rows: u16,
    /// What's between the fences.
    source: String,
    /// The source's lines in the plan, 1-based and inclusive.
    lines: (usize, usize),
    /// Which of the block's ```mermaid fences it is, counting from 0.
    fence: usize,
}

struct App {
    subject: String,
    source: String,
    pending: Option<(String, Vec<Block>)>,
    round: Option<u32>,
    blocks: Vec<Block>,
    /// The blocks the round before had, when there was one: a block whose
    /// occurrence here is beyond the count before is new or rewritten.
    before: Option<std::collections::HashMap<String, usize>>,
    /// How many of the round before's blocks are gone.
    dropped_blocks: usize,
    /// Each block laid out at `laid_width` with `laid_heading_color`.
    laid: Vec<Laid>,
    laid_width: u16,
    laid_heading_color: Color,
    /// `diagram_generation` when `laid` was laid out.
    laid_diagram_generation: u64,
    diagrams: Diagrams,
    /// Draws diagrams over the text with Kitty graphics, when the terminal can.
    gallery: Gallery,
    /// Whether diagrams are drawn (`m` switches to their source, for line comments).
    show_diagrams: bool,
    /// Bumped when a drawing arrives or `show_diagrams` changes, so blocks are laid out again.
    diagram_generation: u64,
    /// The terminal's text and background colors, as it answered when asked.
    asked_colors: (Option<Rgb>, Option<Rgb>),
    /// The ink and paper `laid`'s diagrams were drawn in.
    laid_colors: (Rgb, Rgb),
    /// A diagram written out to open in the reader, once the screen is handed
    /// over: the file, alone in a folder of its own, since the reader steps
    /// through every picture in the folder of the one it opens.
    open_diagram: Option<(tempfile::TempDir, std::path::PathBuf)>,
    /// Widest a diagram may be drawn, in columns: the pane, less a margin.
    figure_width: u16,
    laid_figure_width: u16,
    /// The diagrams drawn in each block, as laid out.
    drawn: Vec<Vec<Drawn>>,
    /// The gallery names diagrams are held under, so those gone can be let go.
    held: HashSet<String>,
    /// `m` asked for diagrams still being drawn, so the toast follows up.
    waiting_for_diagrams: bool,
    look: Look,
    notes: Vec<PlanNote>,
    global: Option<String>,
    focus: Focus,
    /// The laid-out row of the focused block the cursor is on; unused on the
    /// global row.
    row: usize,
    /// In visual mode, the row of the focused block the selection started
    /// on. Moving extends `selection` from it, inside that block.
    visual: Option<usize>,
    scroll: usize,
    /// Keeps `scroll` tracking the cursor on draw; turned off while an edge
    /// drag scrolls the viewport past the cursor's own paragraph.
    follow_cursor: bool,
    /// Rows of plan on screen, as last drawn.
    view_height: usize,
    /// Top screen row of the plan body, as last drawn.
    body_y: u16,
    /// The plan's rows on screen, as last drawn, for clicks.
    shown: Vec<(u16, Row)>,
    composer: Option<Composer>,
    dialog: Dialog,
    toast: Option<String>,
    outcome: Option<Outcome>,
    selection: Option<Selection>,
    /// Where a mouse drag started: a block and an offset in its text.
    drag: Option<TextPos>,
    /// Pointer column and row while held above or below the body during a drag.
    drag_edge: Option<(u16, u16)>,
    /// Text to put on the system clipboard after the next draw.
    copy: Option<String>,
    /// The text column's left edge, as last drawn, for clicks.
    text_x: u16,
    save: SaveDraft,
    watch: Option<Watch>,
    /// The keys it answers to, as `[keys.plan]` and its neighbours set them.
    keys: KeysConfig,
    jump: Jump,
    /// `[plan] scrolloff`: rows kept below the cursor as it moves down.
    scrolloff: usize,
}

impl App {
    fn new(plan: Plan) -> Self {
        let blocks = planblocks::blocks(&plan.source);
        let focus = if blocks.is_empty() {
            Focus::Global
        } else {
            Focus::Block(0)
        };
        let look = Look::detect();
        let mut app = App {
            subject: plan.subject,
            source: plan.source,
            pending: None,
            round: plan.round,
            before: None,
            dropped_blocks: 0,
            blocks,
            laid: Vec::new(),
            laid_width: 0,
            laid_heading_color: look.colors().heading_color(),
            laid_diagram_generation: 0,
            diagrams: Diagrams::new(mermaid::render),
            gallery: Gallery::plain(),
            show_diagrams: true,
            diagram_generation: 0,
            asked_colors: (None, None),
            open_diagram: None,
            laid_colors: (crate::viewer::FALLBACK_INK, crate::viewer::FALLBACK_PAPER),
            figure_width: MAX_TEXT_WIDTH,
            laid_figure_width: 0,
            drawn: Vec::new(),
            held: HashSet::new(),
            waiting_for_diagrams: false,
            look,
            notes: Vec::new(),
            global: None,
            focus,
            row: 0,
            visual: None,
            scroll: 0,
            follow_cursor: true,
            view_height: 1,
            body_y: 2,
            shown: Vec::new(),
            composer: None,
            dialog: Dialog::None,
            toast: None,
            outcome: None,
            selection: None,
            drag: None,
            drag_edge: None,
            copy: None,
            text_x: 0,
            save: plan.save,
            watch: plan.watch,
            keys: KeysConfig::default(),
            jump: Jump::default(),
            scrolloff: 0,
        };
        if let Some(previous) = plan.previous.as_deref() {
            let mut before: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for block in planblocks::blocks(previous) {
                *before.entry(block.text).or_default() += 1;
            }
            app.dropped_blocks = before
                .iter()
                .map(|(text, count)| {
                    count.saturating_sub(app.blocks.iter().filter(|b| &b.text == text).count())
                })
                .sum();
            app.before = Some(before);
        }
        if let Some(draft) = plan.draft.as_deref() {
            app.restore(draft);
        }
        // Laid out now so the cursor can move by lines before the first draw.
        app.lay_out(MAX_TEXT_WIDTH);
        app
    }

    // Unsent notes, kept between runs. A note is tied to its block's text,
    // so one whose block was rewritten since is dropped rather than misplaced.

    fn draft_json(&self) -> Option<String> {
        if self.note_count() == 0 {
            return None;
        }
        let notes: Vec<serde_json::Value> = self
            .notes
            .iter()
            .map(|note| {
                let block = block_of(&note.target);
                let quote = match &note.target {
                    PlanTarget::Passage { quote, .. } => Some(quote.as_str()),
                    PlanTarget::Block { .. } => None,
                };
                let body = match &note.edit {
                    PlanEdit::Comment(body) | PlanEdit::Replace(body) => Some(body.as_str()),
                    PlanEdit::Remove => None,
                };
                serde_json::json!({
                    "block": self.blocks.get(block).map(|b| b.text.as_str()),
                    "index": block,
                    "kind": note.edit.kind(),
                    "quote": quote,
                    "body": body,
                })
            })
            .collect();
        Some(serde_json::json!({ "global": self.global, "notes": notes }).to_string())
    }

    fn restore(&mut self, draft: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(draft) else {
            return;
        };
        self.global = value["global"]
            .as_str()
            .map(str::to_owned)
            .filter(|g| !g.is_empty());
        let mut dropped = 0;
        for saved in value["notes"].as_array().into_iter().flatten() {
            let text = saved["block"].as_str().unwrap_or_default();
            let index = saved["index"].as_u64().map(|i| i as usize);
            // The same place first, then the same text anywhere.
            let block = index
                .filter(|i| self.blocks.get(*i).is_some_and(|b| b.text == text))
                .or_else(|| self.blocks.iter().position(|b| b.text == text));
            let body = saved["body"].as_str().map(str::to_owned);
            let edit = match (saved["kind"].as_str(), body) {
                (Some("comment"), Some(body)) => PlanEdit::Comment(body),
                (Some("replace"), Some(body)) => PlanEdit::Replace(body),
                (Some("remove"), _) => PlanEdit::Remove,
                _ => {
                    dropped += 1;
                    continue;
                }
            };
            let Some(block) = block else {
                dropped += 1;
                continue;
            };
            let target = match saved["quote"].as_str() {
                Some(quote) => self.passage_target(block, quote),
                None => self.block_target(block),
            };
            self.notes.push(PlanNote { target, edit });
        }
        let kept = self.note_count();
        self.toast = Some(match (kept, dropped) {
            (0, 0) => return,
            (kept, 0) => format!("{} from last time", plural(kept, "note")),
            (kept, dropped) => format!(
                "{} from last time; {} no longer match the plan and were dropped",
                plural(kept, "note"),
                dropped
            ),
        });
        // Save the trimmed set now, so a dropped note can't come back if the
        // plan later grows the text it was tied to again.
        if dropped > 0 {
            self.persist();
        }
    }

    fn reload(&mut self) {
        if self.outcome.is_some()
            || self.composer.is_some()
            || self.dialog != Dialog::None
            || self.selection.is_some()
            || self.visual.is_some()
            || self.drag.is_some()
        {
            return;
        }
        let source = self
            .watch
            .as_mut()
            .and_then(|watch| watch.read(crate::margin::read_plan));
        let changed = source.is_some();
        if let Some(source) = source {
            let blocks = planblocks::blocks(&source);
            self.pending = Some((source, blocks));
        }
        let Some((source, blocks)) = self.pending.take() else {
            return;
        };
        if blocks == self.blocks {
            self.source = source;
            return;
        }
        let blocked = self.notes.iter().any(|note| {
            self.blocks.get(block_of(&note.target)).is_none_or(|old| {
                self.blocks
                    .iter()
                    .filter(|block| block.text == old.text)
                    .count()
                    != 1
                    || blocks.iter().filter(|block| block.text == old.text).count() != 1
            })
        });
        if blocked {
            self.pending = Some((source, blocks));
            if changed {
                self.toast = Some(
                    "Plan changed; send or clear notes on rewritten or ambiguous blocks to refresh"
                        .into(),
                );
            }
            return;
        }
        self.source = source;
        let draft = self.draft_json();
        if let Focus::Block(at) = self.focus {
            self.focus = if blocks.is_empty() {
                Focus::Global
            } else {
                Focus::Block(
                    self.blocks
                        .get(at)
                        .and_then(|old| blocks.iter().position(|block| block.text == old.text))
                        .unwrap_or(at.min(blocks.len() - 1)),
                )
            };
        }
        self.blocks = blocks;
        self.notes.clear();
        self.global = None;
        if let Some(draft) = draft {
            let toast = self.toast.take();
            self.restore(&draft);
            self.toast = toast;
            self.persist();
        }
        self.dropped_blocks = self.before.as_ref().map_or(0, |before| {
            before
                .iter()
                .map(|(text, count)| {
                    count.saturating_sub(
                        self.blocks
                            .iter()
                            .filter(|block| &block.text == text)
                            .count(),
                    )
                })
                .sum()
        });
        self.laid.clear();
        self.lay_out(self.laid_width);
    }

    fn persist(&mut self) {
        let json = self.draft_json();
        (self.save)(json.as_deref());
    }

    fn lay_out(&mut self, width: u16) {
        let heading_color = self.look.colors().heading_color();
        let colors = diagram_colors(self.look.colors(), self.asked_colors);
        let drawing = self.show_diagrams && self.gallery.shows_media();
        let fences: Vec<_> = self
            .blocks
            .iter()
            .map(|block| planblocks::mermaid(&block.text))
            .collect();
        // The pane's width matters only to a diagram drawn wider than the text.
        let figure_width = if drawing && fences.iter().any(|f| !f.is_empty()) {
            self.figure_width
        } else {
            0
        };
        let same_layout = width == self.laid_width
            && self.laid.len() == self.blocks.len()
            && self.laid_diagram_generation == self.diagram_generation
            && self.laid_figure_width == figure_width;
        if same_layout && heading_color == self.laid_heading_color && colors == self.laid_colors {
            return;
        }
        self.laid_width = width;
        self.laid_heading_color = heading_color;
        self.laid_colors = colors;
        self.laid_diagram_generation = self.diagram_generation;
        self.laid_figure_width = figure_width;
        if drawing {
            let sources: Vec<String> = fences
                .iter()
                .flatten()
                .map(|fence| fence.source.clone())
                .collect();
            self.diagrams.want(&sources);
        }
        let cell = self.gallery.cell();
        let mut laid_blocks = Vec::with_capacity(self.blocks.len());
        let mut drawn_blocks = Vec::with_capacity(self.blocks.len());
        let mut drawn: Vec<(String, u16, Diagram)> = Vec::new();
        for (index, (block, fences)) in self.blocks.iter().zip(fences).enumerate() {
            // Each diagram drawn so far takes its fence's place as a figure,
            // under a name no image in the block's own text can have.
            let pictures = image_destinations(&block.text);
            let mut prefix = String::from("leaf-diagram-");
            while block.text.contains(&prefix) || pictures.iter().any(|dest| dest.contains(&prefix))
            {
                prefix.push('-');
            }
            let mut diagrams: Vec<(String, Diagram, planblocks::Mermaid, usize)> = Vec::new();
            let mut edits = Vec::new();
            for (nth, fence) in fences.into_iter().enumerate() {
                let Some(diagram) = self.diagrams.get(&fence.source).filter(|_| drawing) else {
                    continue;
                };
                let href = format!("{prefix}{nth}");
                // The figure keeps the fence's place in a list or a quote: its
                // lines carry what comes before the fence on its line, with a
                // list marker turned into spaces.
                let line_start = block.text[..fence.range.start]
                    .rfind('\n')
                    .map_or(0, |at| at + 1);
                let inside: String = block.text[line_start..fence.range.start]
                    .chars()
                    .map(|c| if c == '>' { '>' } else { ' ' })
                    .collect();
                edits.push((
                    fence.range.clone(),
                    format!("\n{inside}![]({href})\n{inside}\n"),
                ));
                diagrams.push((href, diagram.clone(), fence, nth));
            }
            let markdown = crate::markdown::splice(&block.text, edits);
            let image_size = |at: &str| {
                diagrams
                    .iter()
                    .find(|(href, ..)| href == at)
                    .map(|(_, diagram, ..)| diagram_size(diagram, figure_width, cell))
            };
            // Layout spaces blocks apart; here the gaps are drawn between
            // blocks instead, so each starts on its first line of text.
            let mut laid = render::layout_with_heading_color(
                markdown.as_ref(),
                width,
                cell,
                &image_size,
                heading_color,
            );
            let lead = laid.rows.iter().take_while(|r| r.segs.is_empty()).count();
            let lead = lead.min(laid.figures.iter().map(|f| f.top).min().unwrap_or(lead));
            laid.rows.drain(..lead);
            for figure in &mut laid.figures {
                figure.top -= lead;
            }
            // Trailing blank rows go, but not the rows a figure is drawn over.
            let held = laid
                .figures
                .iter()
                .map(|f| f.top + usize::from(f.rows))
                .max()
                .unwrap_or(0);
            while laid.rows.len() > held && laid.rows.last().is_some_and(|r| r.segs.is_empty()) {
                laid.rows.pop();
            }
            let mut in_block = Vec::new();
            for figure in &mut laid.figures {
                // Other pictures in the plan hold their rows, as they always have.
                let Some((_, diagram, fence, nth)) =
                    diagrams.iter().find(|(href, ..)| *href == figure.href)
                else {
                    continue;
                };
                figure.href = diagram_href(index, *nth);
                drawn.push((figure.href.clone(), figure.cols, diagram.clone()));
                in_block.push(Drawn {
                    top: figure.top,
                    rows: figure.rows.max(1),
                    source: fence.source.clone(),
                    lines: (
                        fence.lines.0 + block.lines.0 - 1,
                        fence.lines.1 + block.lines.0 - 1,
                    ),
                    fence: *nth,
                });
            }
            laid_blocks.push(laid);
            drawn_blocks.push(in_block);
        }
        self.laid = laid_blocks;
        self.drawn = drawn_blocks;
        let shown: HashSet<&str> = drawn.iter().map(|(href, ..)| href.as_str()).collect();
        for stale in self
            .held
            .iter()
            .filter(|href| !shown.contains(href.as_str()))
        {
            self.gallery.release(stale);
        }
        self.held = shown.into_iter().map(str::to_owned).collect();
        for (href, cols, diagram) in drawn {
            let width = u32::from(cols) * u32::from(cell.0);
            if let Some(pixels) = diagram.rasterize(width, colors.0, colors.1) {
                self.gallery.hold(&href, pixels);
            }
        }
        if same_layout {
            return;
        }
        // Rows move with the width, so the cursor goes to a row that exists
        // and a visual selection ends.
        if self.visual.take().is_some() {
            self.selection = None;
        }
        if let Focus::Block(block) = self.focus {
            let rows = self.text_rows(block);
            if !rows.contains(&self.row) {
                self.row = rows
                    .iter()
                    .rev()
                    .find(|row| **row <= self.row)
                    .or(rows.first())
                    .copied()
                    .unwrap_or(0);
            }
        }
    }

    /// The diagram drawn on row `row` of block `block`.
    fn drawn_at(&self, block: usize, row: usize) -> Option<&Drawn> {
        self.drawn
            .get(block)?
            .iter()
            .find(|drawn| (drawn.top..drawn.top + usize::from(drawn.rows)).contains(&row))
    }

    /// Block `block`'s lines as Markdown has them, top to bottom: the first
    /// and last row of each. A line wrapped onto several rows is still one
    /// line, so the cursor and line comments take it whole. A drawn diagram
    /// is one line too.
    fn text_lines(&self, block: usize) -> Vec<(usize, usize)> {
        let mut lines = self.written_lines(block);
        if let Some(drawn) = self.drawn.get(block).filter(|drawn| !drawn.is_empty()) {
            lines.extend(
                drawn
                    .iter()
                    .map(|drawn| (drawn.top, drawn.top + usize::from(drawn.rows) - 1)),
            );
            lines.sort_unstable();
        }
        lines
    }

    /// The lines of text in block `block`, as `text_lines` has them.
    fn written_lines(&self, block: usize) -> Vec<(usize, usize)> {
        let Some(laid) = self.laid.get(block) else {
            return Vec::new();
        };
        let mut lines: Vec<(usize, usize, usize)> = Vec::new();
        // Rows run through the text in order, so newlines are counted once.
        let (mut line, mut counted) = (0, 0);
        for (at, row) in laid.rows.iter().enumerate() {
            let Some(offset) = row.segs.iter().find_map(|seg| seg.offset) else {
                continue;
            };
            if let Some(passed) = laid.text.get(counted..offset) {
                line += passed.iter().filter(|c| **c == '\n').count();
                counted = offset;
            }
            match lines.last_mut() {
                Some((number, _, last)) if *number == line => *last = at,
                _ => lines.push((line, at, at)),
            }
        }
        lines
            .into_iter()
            .map(|(_, first, last)| (first, last))
            .collect()
    }

    /// The first row of each of block `block`'s lines: where the cursor can be.
    fn text_rows(&self, block: usize) -> Vec<usize> {
        self.text_lines(block)
            .into_iter()
            .map(|(first, _)| first)
            .collect()
    }

    /// The line holding row `row` of block `block`, as its first and last row.
    fn line_of(&self, block: usize, row: usize) -> (usize, usize) {
        self.text_lines(block)
            .into_iter()
            .find(|(first, last)| (*first..=*last).contains(&row))
            .unwrap_or((row, row))
    }

    /// Every row with text in the plan, as (block, row), top to bottom. A
    /// block with no text gets its first row, so the cursor can still land on it.
    fn lines(&self) -> Vec<(usize, usize)> {
        (0..self.blocks.len())
            .flat_map(|block| {
                let rows = self.text_rows(block);
                if rows.is_empty() {
                    vec![(block, 0)]
                } else {
                    rows.into_iter().map(|row| (block, row)).collect()
                }
            })
            .collect()
    }

    /// The character range of block `block`'s text drawn on rows `from`
    /// through `to`, either way round.
    fn row_span(&self, block: usize, from: usize, to: usize) -> Option<(usize, usize)> {
        let laid = self.laid.get(block)?;
        let (first, last) = (from.min(to), from.max(to));
        laid.rows
            .get(first..=last.min(laid.rows.len().checked_sub(1)?))?
            .iter()
            .flat_map(|row| &row.segs)
            .filter_map(|seg| {
                seg.offset
                    .map(|start| (start, start + seg.text.chars().count()))
            })
            .reduce(|(s1, e1), (s2, e2)| (s1.min(s2), e1.max(e2)))
    }

    /// Selects rows `from` through `to` of block `block`.
    fn select_rows(&mut self, block: usize, from: usize, to: usize) {
        let first = self.line_of(block, from.min(to)).0;
        let last = self.line_of(block, from.max(to)).1;
        self.selection = self
            .row_span(block, first, last)
            .map(|(start, end)| Selection::single(block, start, end));
    }

    /// `j`/`k`: the next or previous line, crossing into the next block or
    /// up to the global row. In visual mode the cursor stays in its block
    /// and the selection follows it.
    fn move_line(&mut self, by: isize) {
        if let (Some(anchor), Focus::Block(block)) = (self.visual, self.focus) {
            let rows = self.text_rows(block);
            if let Some(last) = rows.len().checked_sub(1) {
                let at = rows.iter().position(|row| *row >= self.row).unwrap_or(0);
                self.row = rows[at.saturating_add_signed(by).min(last)];
                self.select_rows(block, anchor, self.row);
            }
            self.follow();
            return;
        }
        let lines = self.lines();
        let here = match self.focus {
            Focus::Global => -1,
            Focus::Block(block) => lines
                .iter()
                .position(|line| *line >= (block, self.row))
                .unwrap_or(0) as isize,
        };
        let to = (here + by).clamp(-1, lines.len() as isize - 1);
        match usize::try_from(to).ok().and_then(|at| lines.get(at)) {
            Some((block, row)) => {
                self.focus = Focus::Block(*block);
                self.row = *row;
            }
            None => self.focus = Focus::Global,
        }
        self.follow();
    }

    /// `V`: starts selecting lines from the cursor's, or stops.
    fn toggle_visual(&mut self) {
        if self.visual.take().is_some() {
            self.selection = None;
            return;
        }
        let Focus::Block(block) = self.focus else {
            self.toast = Some("move to a block to select its lines".into());
            return;
        };
        self.visual = Some(self.row);
        self.select_rows(block, self.row, self.row);
    }

    /// Ends visual mode and lets go of the selection.
    fn clear_selection(&mut self) {
        self.visual = None;
        self.selection = None;
        self.drag_edge = None;
    }

    fn note_count(&self) -> usize {
        self.notes.len() + usize::from(self.global.is_some())
    }

    fn notes_on(&self, block: usize) -> impl Iterator<Item = (usize, &PlanNote)> {
        self.notes
            .iter()
            .enumerate()
            .filter(move |(_, note)| block_of(&note.target) == block)
    }

    /// Whether block `block` is new or rewritten since the round before.
    fn changed(&self, block: usize) -> bool {
        let Some(before) = self.before.as_ref() else {
            return false;
        };
        let text = &self.blocks[block].text;
        let seen = self.blocks[..=block]
            .iter()
            .filter(|other| &other.text == text)
            .count();
        seen > before.get(text).copied().unwrap_or(0)
    }

    fn changed_count(&self) -> usize {
        (0..self.blocks.len()).filter(|b| self.changed(*b)).count()
    }

    /// `D`: the next block that changed since the round before, coming round
    /// to the first after the last.
    fn next_change(&mut self) {
        if self.before.is_none() {
            self.toast = Some("this is the plan's first round, so nothing to compare".into());
            return;
        }
        let here = self.focus_index();
        let count = self.blocks.len();
        let found = (1..=count)
            .map(|step| ((here + step as isize).rem_euclid(count.max(1) as isize)) as usize)
            .find(|block| self.changed(*block));
        match found {
            Some(block) => self.set_focus_index(block as isize),
            None => self.toast = Some("no block changed since the last round".into()),
        }
    }

    /// Whether the whole block is marked for removal.
    fn removed(&self, block: usize) -> bool {
        self.notes_on(block).any(|(_, note)| {
            note.edit == PlanEdit::Remove && matches!(note.target, PlanTarget::Block { .. })
        })
    }

    /// The note on the whole plan, wrapped to fit inside its box.
    fn global_lines(&self) -> Option<Vec<String>> {
        let text = self.global.as_deref()?;
        Some(word_wrapped(
            text.trim_end(),
            usize::from(self.laid_width.saturating_sub(4)).max(1),
        ))
    }

    /// Every row of the plan, top to bottom.
    fn rows(&self) -> Vec<Row> {
        let mut rows = match self.global_lines() {
            Some(lines) => (0..lines.len() + 2)
                .map(|line| Row::GlobalNote { line })
                .collect(),
            None => vec![Row::GlobalTitle],
        };
        rows.push(Row::Gap);
        for (block, laid) in self.laid.iter().enumerate() {
            let count = laid.rows.len().max(1);
            let mut under: Vec<Vec<usize>> = vec![Vec::new(); count];
            let mut bottom = Vec::new();
            for (note, _) in self.notes_on(block) {
                match self.note_row(note).filter(|row| *row < count) {
                    Some(row) => under[row].push(note),
                    None => bottom.push(note),
                }
            }
            for (row, notes) in under.into_iter().enumerate() {
                rows.push(Row::Text { block, row });
                rows.extend(notes.into_iter().map(|note| Row::Note { block, note }));
            }
            rows.extend(bottom.into_iter().map(|note| Row::Note { block, note }));
            rows.push(Row::Gap);
        }
        rows
    }

    /// Where `quote` sits in block `block`'s laid-out text, as a character
    /// range: its first occurrence.
    fn passage_range(&self, block: usize, quote: &str) -> Option<(usize, usize)> {
        let quote: Vec<char> = quote.chars().collect();
        if quote.is_empty() {
            return None;
        }
        let start = self
            .laid
            .get(block)?
            .text
            .windows(quote.len())
            .position(|window| window == quote.as_slice())?;
        Some((start, start + quote.len()))
    }

    /// The row a passage note is drawn under: the one its passage ends on.
    /// `None` for a block note, or a passage that can't be found.
    fn note_row(&self, note: usize) -> Option<usize> {
        let note = self.notes.get(note)?;
        let PlanTarget::Passage { quote, .. } = &note.target else {
            return None;
        };
        let block = block_of(&note.target);
        let bottom = |drawn: &Drawn| drawn.top + usize::from(drawn.rows) - 1;
        // A passage of a drawn diagram's source hangs under that diagram,
        // found by its lines first, so the same text elsewhere can't take it.
        if let PlanTarget::Passage {
            lines: Some((first, last)),
            ..
        } = &note.target
            && let Some(drawn) = self
                .drawn
                .get(block)?
                .iter()
                .find(|drawn| drawn.lines.0 <= *first && *last <= drawn.lines.1)
        {
            return Some(bottom(drawn));
        }
        let Some((_, end)) = self.quote_range(block, &note.target) else {
            let quote = quote.trim();
            return self.drawn.get(block)?.iter().find_map(|drawn| {
                (!quote.is_empty() && drawn.source.contains(quote)).then(|| bottom(drawn))
            });
        };
        let last = end.checked_sub(1)?;
        self.laid.get(block)?.rows.iter().position(|row| {
            row.segs.iter().any(|seg| {
                seg.offset
                    .is_some_and(|start| start <= last && last < start + seg.text.chars().count())
            })
        })
    }

    /// The column row `row` of block `block`'s text starts at, past any
    /// list marker.
    fn text_indent(&self, block: usize, row: usize) -> u16 {
        self.laid
            .get(block)
            .and_then(|laid| laid.rows.get(row))
            .and_then(|row| row.segs.iter().find(|seg| seg.offset.is_some()))
            .map_or(0, |seg| seg.x)
    }

    fn focus_rows(&self, rows: &[Row]) -> (usize, usize) {
        let first = rows.iter().position(|row| row.focus() == Some(self.focus));
        let last = rows.iter().rposition(|row| row.focus() == Some(self.focus));
        (first.unwrap_or(0), last.unwrap_or(0))
    }

    /// Scrolls so the cursor's line (or the global row) is on screen, with
    /// `scrolloff` rows below it while there are rows left to show.
    fn follow(&mut self) {
        self.follow_cursor = true;
        let rows = self.rows();
        let (first, last) = match self.focus {
            Focus::Block(block) => {
                let (top, bottom) = self.line_of(block, self.row);
                let at = |row: usize| {
                    rows.iter()
                        .position(|shown| *shown == Row::Text { block, row })
                        .unwrap_or(0)
                };
                (at(top), at(bottom))
            }
            Focus::Global => self.focus_rows(&rows),
        };
        let height = self.view_height.max(1);
        // Never so much margin that the cursor can't stay on screen.
        let below = self.scrolloff.min(height.saturating_sub(1) / 2);
        let max = rows.len().saturating_sub(height);
        if first < self.scroll {
            self.scroll = first;
        } else if last + below >= self.scroll + height {
            let wanted = (last + 1 + below).saturating_sub(height).min(max);
            self.scroll = wanted.max(self.scroll).min(first);
        }
    }

    fn focus_index(&self) -> isize {
        match self.focus {
            Focus::Global => -1,
            Focus::Block(block) => block as isize,
        }
    }

    fn set_focus_index(&mut self, index: isize) {
        let last = self.blocks.len() as isize - 1;
        let index = index.clamp(-1, last);
        self.focus = if index < 0 {
            Focus::Global
        } else {
            Focus::Block(index as usize)
        };
        self.row = match self.focus {
            Focus::Block(block) => self.text_rows(block).first().copied().unwrap_or(0),
            Focus::Global => 0,
        };
        self.follow();
        if let (Jump::Top, Focus::Block(block)) = (self.jump, self.focus) {
            let start = Row::Text {
                block,
                row: self.line_of(block, self.row).0,
            };
            let rows = self.rows();
            // Near the end there's too little left to fill the screen, so the
            // block shows lower down instead of over blank rows.
            let max = rows.len().saturating_sub(self.view_height.max(1));
            if let Some(at) = rows.iter().position(|row| *row == start) {
                self.scroll = at.min(max);
            }
        }
    }

    fn step(&mut self, by: isize) {
        self.set_focus_index(self.focus_index() + by);
    }

    /// The next (or previous) block with notes.
    fn step_noted(&mut self, forward: bool) {
        let here = self.focus_index();
        let noted = |block: usize| self.notes_on(block).next().is_some();
        let found = if forward {
            (0..self.blocks.len()).find(|b| *b as isize > here && noted(*b))
        } else {
            (0..self.blocks.len())
                .rev()
                .find(|b| (*b as isize) < here && noted(*b))
        };
        match found {
            Some(block) => self.set_focus_index(block as isize),
            None => self.toast = Some("no more blocks with notes that way".into()),
        }
    }

    fn scroll_by(&mut self, rows: isize) {
        self.follow_cursor = true;
        let total = self.rows().len();
        let max = total.saturating_sub(self.view_height.max(1));
        self.scroll = self.scroll.saturating_add_signed(rows).min(max);
        // The cursor goes to the first line on screen.
        let found = self
            .rows()
            .into_iter()
            .skip(self.scroll)
            .find(|row| match row {
                Row::Text { block, row } => self.text_rows(*block).contains(row),
                Row::GlobalTitle | Row::GlobalNote { line: 0 } => true,
                _ => false,
            });
        match found {
            Some(Row::Text { block, row }) => {
                self.focus = Focus::Block(block);
                self.row = row;
            }
            Some(_) => self.focus = Focus::Global,
            None => {}
        }
    }

    /// Scrolls the viewport during an edge drag without moving the cursor or
    /// letting `follow()` snap back to the top of a tall paragraph.
    fn drag_scroll_by(&mut self, rows: isize) {
        let total = self.rows().len();
        let max = total.saturating_sub(self.view_height.max(1));
        self.scroll = self.scroll.saturating_add_signed(rows).min(max);
        self.follow_cursor = false;
    }

    /// The selection, or else the block under the cursor, as a note target.
    fn target_here(&self) -> Option<PlanTarget> {
        if let Some(selection) = self.selection
            && let Some((block, _, _)) = selection.single_block()
        {
            let quote = self.selected_text(selection);
            if !quote.trim().is_empty() {
                return Some(self.passage_target(block, &quote));
            }
        }
        match self.focus {
            Focus::Block(block) => Some(self.block_target(block)),
            Focus::Global => None,
        }
    }

    fn multi_block_note_toast(&mut self) -> bool {
        if self.selection.is_some_and(|s| s.single_block().is_none()) {
            self.toast = Some(format!(
                "notes attach to one block; select inside one block, or press {} for a global note",
                self.keys.plan.first(PlanAction::GlobalNote)
            ));
            return true;
        }
        false
    }

    /// The selection, or else the line under the cursor, as a note target.
    fn line_target(&self) -> Option<PlanTarget> {
        if self.selection.is_some() {
            return self.target_here();
        }
        let Focus::Block(block) = self.focus else {
            return None;
        };
        if let Some(drawn) = self.drawn_at(block, self.row) {
            return Some(PlanTarget::Passage {
                quote: drawn.source.trim().to_owned(),
                block: self.blocks[block].index,
                lines: Some(drawn.lines),
            });
        }
        let line = self
            .row_span(block, self.row, self.line_of(block, self.row).1)
            .map(|(start, end)| self.selected_text(Selection::single(block, start, end)))
            .filter(|text| !text.trim().is_empty());
        Some(match line {
            Some(line) => self.passage_target(block, &line),
            None => self.block_target(block),
        })
    }

    /// `c`: a comment on the selection or the cursor's line.
    fn compose_comment(&mut self) {
        if self.multi_block_note_toast() {
            return;
        }
        let Some(target) = self.line_target() else {
            return self.compose_global();
        };
        self.compose_comment_on(target);
    }

    /// `B`: a comment on the whole block under the cursor.
    fn compose_block_comment(&mut self) {
        match self.focus {
            Focus::Block(block) => self.compose_comment_on(self.block_target(block)),
            Focus::Global => self.compose_global(),
        }
    }

    fn compose_comment_on(&mut self, target: PlanTarget) {
        self.clear_selection();
        self.composer = Some(Composer {
            writing: Writing::Comment {
                target,
                editing: None,
            },
            text: TextBox::default(),
        });
    }

    fn compose_replace(&mut self) {
        if self.multi_block_note_toast() {
            return;
        }
        let Some(target) = self.target_here() else {
            self.toast = Some("move to a block, or select a passage, to replace it".into());
            return;
        };
        self.clear_selection();
        // An earlier replacement of the same thing is edited, not doubled.
        let editing = self
            .notes
            .iter()
            .position(|note| note.target == target && matches!(note.edit, PlanEdit::Replace(_)));
        let text = match editing.map(|at| &self.notes[at].edit) {
            Some(PlanEdit::Replace(with)) => with.clone(),
            _ => target_text(&target).to_owned(),
        };
        self.composer = Some(Composer {
            writing: Writing::Replace { target, editing },
            text: TextBox::with(&text),
        });
    }

    fn compose_global(&mut self) {
        self.composer = Some(Composer {
            writing: Writing::Global,
            text: TextBox::with(&self.global.clone().unwrap_or_default()),
        });
    }

    /// Opens note `index` in the composer to rewrite it.
    fn edit_note(&mut self, index: usize) {
        let Some(note) = self.notes.get(index) else {
            return;
        };
        let target = note.target.clone();
        let (writing, text) = match &note.edit {
            PlanEdit::Comment(body) => (
                Writing::Comment {
                    target,
                    editing: Some(index),
                },
                body.clone(),
            ),
            PlanEdit::Replace(with) => (
                Writing::Replace {
                    target,
                    editing: Some(index),
                },
                with.clone(),
            ),
            PlanEdit::Remove => {
                self.toast = Some(format!(
                    "a removal has no text to edit; {} deletes it",
                    self.keys.plan_notes.first(PlanNotesAction::Delete)
                ));
                return;
            }
        };
        self.dialog = Dialog::None;
        self.composer = Some(Composer {
            writing,
            text: TextBox::with(&text),
        });
    }

    fn block_target(&self, block: usize) -> PlanTarget {
        let b = &self.blocks[block];
        PlanTarget::Block {
            index: b.index,
            heading: b.heading.clone(),
            lines: b.lines,
            text: b.text.clone(),
        }
    }

    /// A passage of block `block`, with the source lines it spans when found.
    fn passage_target(&self, block: usize, quote: &str) -> PlanTarget {
        let b = &self.blocks[block];
        let lines = planblocks::locate(&b.text, quote)
            .map(|(first, last)| (first + b.lines.0 - 1, last + b.lines.0 - 1));
        PlanTarget::Passage {
            quote: quote.trim().to_owned(),
            block: b.index,
            lines,
        }
    }

    fn selected_text(&self, selection: Selection) -> String {
        let last = selection.end.block.min(self.laid.len().saturating_sub(1));
        if selection.start.block > last || self.laid.is_empty() {
            return String::new();
        }
        let mut parts = Vec::new();
        for block in selection.start.block..=last {
            let text = &self.laid[block].text;
            let Some((from, to)) = selection.range_in(block, text.len()) else {
                continue;
            };
            let slice: String = text[from..to].iter().collect();
            let slice = slice.trim_end_matches('\n');
            if !slice.is_empty() {
                parts.push(slice.to_owned());
            }
        }
        parts.join("\n\n")
    }

    fn save_composer(&mut self) {
        let Some(composer) = self.composer.take() else {
            return;
        };
        let text = composer.text.text().trim().to_owned();
        match composer.writing {
            Writing::Global => {
                self.global = (!text.is_empty()).then_some(text);
                self.toast = Some(if self.global.is_some() {
                    "global note saved".into()
                } else {
                    "global note cleared".into()
                });
            }
            Writing::Comment { editing, .. } if text.is_empty() => {
                if let Some(at) = editing {
                    self.notes.remove(at);
                    self.toast = Some("comment deleted".into());
                } else {
                    self.toast = Some("empty comment discarded".into());
                }
            }
            Writing::Comment {
                editing: Some(at), ..
            } => {
                if let Some(note) = self.notes.get_mut(at) {
                    note.edit = PlanEdit::Comment(text);
                }
                self.toast = Some("comment updated".into());
            }
            Writing::Comment {
                target,
                editing: None,
            } => {
                self.toast = Some(format!("comment on {} saved", target_label(&target)));
                self.notes.push(PlanNote {
                    target,
                    edit: PlanEdit::Comment(text),
                });
            }
            Writing::Replace { target, editing } => {
                if let Some(at) = editing {
                    self.notes.remove(at);
                }
                if text.is_empty() || text == target_text(&target).trim() {
                    self.toast = Some("unchanged, so nothing to replace".into());
                } else {
                    // A replaced block isn't also removed.
                    self.notes
                        .retain(|note| !(note.target == target && note.edit == PlanEdit::Remove));
                    self.toast = Some(format!("replacement for {} saved", target_label(&target)));
                    self.notes.push(PlanNote {
                        target,
                        edit: PlanEdit::Replace(text),
                    });
                }
            }
        }
        self.persist();
        self.follow();
    }

    /// `x`: removes the selected passage, or marks (and unmarks) the block.
    fn remove_here(&mut self) {
        if self.multi_block_note_toast() {
            return;
        }
        self.visual = None;
        if let Some(selection) = self.selection.take()
            && let Some((block, _, _)) = selection.single_block()
        {
            let quote = self.selected_text(selection);
            if !quote.trim().is_empty() {
                let target = self.passage_target(block, &quote);
                if !self
                    .notes
                    .iter()
                    .any(|note| note.target == target && note.edit == PlanEdit::Remove)
                {
                    self.notes.push(PlanNote {
                        target: target.clone(),
                        edit: PlanEdit::Remove,
                    });
                }
                self.toast = Some(format!("{} marked for removal", target_label(&target)));
                self.persist();
                return;
            }
        }
        match self.focus {
            Focus::Block(block) => self.toggle_remove(block),
            Focus::Global => self.toast = Some("move to a block to mark it for removal".into()),
        }
    }

    fn delete_note(&mut self, index: usize) {
        if index < self.notes.len() {
            self.notes.remove(index);
            self.toast = Some("note deleted".into());
            self.persist();
        }
    }

    /// Notes in the order the list shows them: the whole-plan note first, then
    /// by block, then as written.
    fn listed(&self) -> Vec<Listed> {
        let mut order: Vec<usize> = (0..self.notes.len()).collect();
        order.sort_by_key(|at| block_of(&self.notes[*at].target));
        self.global
            .is_some()
            .then_some(Listed::Global)
            .into_iter()
            .chain(order.into_iter().map(Listed::Note))
            .collect()
    }

    fn toggle_remove(&mut self, block: usize) {
        let target = self.block_target(block);
        if self.removed(block) {
            self.notes
                .retain(|note| !(note.target == target && note.edit == PlanEdit::Remove));
            self.toast = Some(format!("block {} kept", block + 1));
        } else {
            // A removed block isn't also replaced.
            self.notes.retain(|note| {
                !(note.target == target && matches!(note.edit, PlanEdit::Replace(_)))
            });
            self.notes.push(PlanNote {
                target,
                edit: PlanEdit::Remove,
            });
            self.toast = Some(format!("block {} marked for removal", block + 1));
        }
        self.persist();
    }

    fn clear_block(&mut self, block: usize) {
        let before = self.notes.len();
        self.notes.retain(|note| block_of(&note.target) != block);
        let cleared = before - self.notes.len();
        self.persist();
        self.toast = Some(match cleared {
            0 => "no notes on this block".into(),
            1 => "1 note cleared".into(),
            n => format!("{n} notes cleared"),
        });
    }

    fn review(&self) -> Review {
        let mut notes = self.notes.clone();
        notes.sort_by_key(|note| block_of(&note.target));
        Review {
            subject: self.subject.clone(),
            round: self.round,
            global: self.global.clone(),
            notes: Notes::Plan(notes),
        }
    }

    fn send(&mut self, asked: Verdict) {
        let review = self.review();
        if asked == Verdict::RequestChanges && !review.has_notes() {
            self.dialog = Dialog::None;
            self.toast = Some("add a note first, so the agent knows what to change".into());
            return;
        }
        let verdict = review.verdict(asked);
        self.outcome = Some(Outcome::Sent {
            verdict,
            text: review.render(asked),
        });
        (self.save)(None);
    }

    fn notes_key(&mut self, key: KeyEvent, selected: usize) {
        let listed = self.listed();
        let picked = listed.get(selected).copied();
        let Some(action) = self.keys.plan_notes.actions(&key).first().copied() else {
            return;
        };
        match action {
            PlanNotesAction::Close => self.dialog = Dialog::None,
            PlanNotesAction::Down => {
                let selected = (selected + 1).min(listed.len().saturating_sub(1));
                self.dialog = Dialog::Notes { selected };
            }
            PlanNotesAction::Up => {
                self.dialog = Dialog::Notes {
                    selected: selected.saturating_sub(1),
                };
            }
            PlanNotesAction::Open => match picked {
                Some(Listed::Note(at)) => {
                    let block = block_of(&self.notes[at].target);
                    self.dialog = Dialog::None;
                    self.set_focus_index(block as isize);
                }
                Some(Listed::Global) => {
                    self.dialog = Dialog::None;
                    self.set_focus_index(-1);
                }
                None => {}
            },
            PlanNotesAction::Edit => match picked {
                Some(Listed::Note(at)) => self.edit_note(at),
                Some(Listed::Global) => {
                    self.dialog = Dialog::None;
                    self.compose_global();
                }
                None => {}
            },
            PlanNotesAction::Delete => {
                if let Some(picked) = picked {
                    match picked {
                        Listed::Note(at) => self.delete_note(at),
                        Listed::Global => {
                            self.global = None;
                            self.toast = Some("global note cleared".into());
                            self.persist();
                        }
                    }
                    let left = self.note_count();
                    self.dialog = if left == 0 {
                        Dialog::None
                    } else {
                        Dialog::Notes {
                            selected: selected.min(left - 1),
                        }
                    };
                }
            }
        }
    }

    fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if self.composer.is_some() {
            return self.composer_key(key);
        }
        match self.dialog {
            Dialog::Help => {
                self.dialog = Dialog::None;
                return;
            }
            Dialog::Verdict => {
                match self.keys.verdict.actions(&key).first() {
                    Some(VerdictAction::Approve) => self.send(Verdict::Approve),
                    Some(VerdictAction::ApproveWithNotes) => self.send(Verdict::ApproveWithNotes),
                    Some(VerdictAction::RequestChanges) => self.send(Verdict::RequestChanges),
                    Some(VerdictAction::Cancel) => self.dialog = Dialog::None,
                    None => {}
                }
                return;
            }
            Dialog::Quit => {
                match self.keys.plan_quit.actions(&key).first() {
                    Some(PlanQuitAction::Quit) => self.outcome = Some(Outcome::Closed),
                    Some(PlanQuitAction::SendReview) => self.dialog = Dialog::Verdict,
                    None => self.dialog = Dialog::None,
                }
                return;
            }
            Dialog::Notes { selected } => return self.notes_key(key, selected),
            Dialog::None => {}
        }
        self.toast = None;
        let Some(action) = self.keys.plan.actions(&key).first().copied() else {
            return;
        };
        let block = match self.focus {
            Focus::Block(block) => Some(block),
            Focus::Global => None,
        };
        // Moving by lines extends a visual selection and lets go of any other;
        // jumping lets go of both.
        use PlanAction as A;
        let moves_line = matches!(
            action,
            A::Down | A::Up | A::HalfScreenDown | A::HalfScreenUp
        );
        let jumps = matches!(
            action,
            A::NextNoted
                | A::PreviousNoted
                | A::First
                | A::Last
                | A::NextBlock
                | A::PreviousBlock
                | A::NextChange
        );
        if jumps || (moves_line && self.visual.is_none()) {
            self.clear_selection();
        }
        let half = (self.view_height / 2).max(1) as isize;
        match action {
            A::Escape if self.selection.is_some() || self.visual.is_some() => {
                self.clear_selection()
            }
            A::QuitNow => self.outcome = Some(Outcome::Closed),
            A::Down => self.move_line(1),
            A::Up => self.move_line(-1),
            A::NextBlock => self.step(1),
            A::PreviousBlock => self.step(-1),
            A::NextNoted => self.step_noted(true),
            A::PreviousNoted => self.step_noted(false),
            A::HalfScreenDown => self.move_line(half),
            A::HalfScreenUp => self.move_line(-half),
            A::Select => self.toggle_visual(),
            A::BlockComment => self.compose_block_comment(),
            A::ScreenDown => self.scroll_by(self.view_height.saturating_sub(2) as isize),
            A::ScreenUp => self.scroll_by(-(self.view_height.saturating_sub(2) as isize)),
            A::First => self.set_focus_index(-1),
            A::Last => self.set_focus_index(self.blocks.len() as isize),
            A::Comment => self.compose_comment(),
            A::GlobalNote => self.compose_global(),
            A::Remove => self.remove_here(),
            A::Replace => self.compose_replace(),
            A::Clear => match block {
                Some(block) => self.clear_block(block),
                None => {
                    self.global = None;
                    self.toast = Some("global note cleared".into());
                    self.persist();
                }
            },
            A::NextChange => {
                self.selection = None;
                self.next_change()
            }
            A::Diagrams => self.toggle_diagrams(),
            A::OpenDiagram => self.open_diagram(),
            A::Notes => {
                if self.note_count() == 0 {
                    self.toast = Some("no notes yet".into());
                } else {
                    self.dialog = Dialog::Notes { selected: 0 };
                }
            }
            A::SendReview => self.dialog = Dialog::Verdict,
            A::Help => self.dialog = Dialog::Help,
            A::Quit | A::Escape => {
                if self.note_count() > 0 {
                    self.dialog = Dialog::Quit;
                } else {
                    self.outcome = Some(Outcome::Closed);
                }
            }
        }
    }

    /// `m`: draws the plan's diagrams, or shows their source so single lines
    /// take comments. The cursor stays on the diagram it's on.
    fn toggle_diagrams(&mut self) {
        if !self
            .blocks
            .iter()
            .any(|block| !planblocks::mermaid(&block.text).is_empty())
        {
            self.toast = Some("This plan has no diagrams.".into());
            return;
        }
        if !self.gallery.shows_media() {
            self.toast =
                Some("This terminal can't draw pictures, so diagrams show as source.".into());
            return;
        }
        // Which of the block's fences the cursor is on, drawn or as source.
        let here = match self.focus {
            Focus::Block(block) => match self.drawn_at(block, self.row) {
                Some(drawn) => Some(drawn.fence),
                None => {
                    let (first, last) = self.line_of(block, self.row);
                    self.row_span(block, first, last).and_then(|(start, _)| {
                        self.source_ranges(block).iter().position(|range| {
                            range.is_some_and(|(from, to)| from <= start && start < to)
                        })
                    })
                }
            },
            Focus::Global => None,
        };
        self.show_diagrams = !self.show_diagrams;
        self.diagram_generation += 1;
        self.clear_selection();
        self.lay_out(self.laid_width);
        if let (Some(fence), Focus::Block(block)) = (here, self.focus) {
            let row = if self.show_diagrams {
                self.drawn
                    .get(block)
                    .and_then(|drawn| drawn.iter().find(|drawn| drawn.fence == fence))
                    .map(|drawn| drawn.top)
            } else {
                self.source_ranges(block)
                    .get(fence)
                    .copied()
                    .flatten()
                    .and_then(|(start, _)| self.row_of_offset(block, start))
            };
            if let Some(row) = row {
                self.row = self.line_of(block, row).0;
            }
            self.follow_cursor = true;
            self.follow();
        }
        self.toast = Some(self.diagrams_toast());
        self.waiting_for_diagrams = self.show_diagrams && self.diagrams.is_drawing();
    }

    /// What `m` did: whether diagrams show as source, are drawn, are still
    /// drawing, or couldn't be drawn.
    fn diagrams_toast(&self) -> String {
        let key = self.keys.plan.first(PlanAction::Diagrams);
        if !self.show_diagrams {
            format!("Diagrams as source. {key} draws them.")
        } else if self.drawn.iter().any(|drawn| !drawn.is_empty()) {
            format!("Diagrams drawn. {key} shows their source, to comment on lines.")
        } else if self.diagrams.is_drawing() {
            "Drawing the diagrams…".to_owned()
        } else {
            "The diagrams couldn't be drawn, so they show as source. leaf draws them with `bun` or `node`, and Mermaid it can read.".to_owned()
        }
    }

    /// Where each of block `block`'s ```mermaid fences shows its source in
    /// the laid-out text, in order; `None` for one drawn as a diagram. A
    /// fence is looked for after the one before, so two alike stay apart.
    fn source_ranges(&self, block: usize) -> Vec<Option<(usize, usize)>> {
        let Some(laid) = self.laid.get(block) else {
            return Vec::new();
        };
        let mut from = 0;
        planblocks::mermaid(&self.blocks[block].text)
            .iter()
            .map(|fence| {
                // Not before the top-level block or list item the fence is
                // in, so a code block earlier with the same text can't match.
                // Drawn diagrams move the text, so then only order counts.
                if self.drawn.get(block).is_none_or(|drawn| drawn.is_empty()) {
                    let enclosing = laid
                        .markdown_blocks
                        .iter()
                        .filter(|(_, byte)| *byte <= fence.range.start)
                        .map(|(start, _)| *start)
                        .max()
                        .unwrap_or(0);
                    from = from.max(enclosing);
                }
                let source: Vec<char> = fence.source.trim_end().chars().collect();
                if source.is_empty() {
                    return None;
                }
                let start = from
                    + laid
                        .text
                        .get(from..)?
                        .windows(source.len())
                        .position(|window| window == source.as_slice())?;
                from = start + source.len();
                Some((start, from))
            })
            .collect()
    }

    /// The row of block `block` that draws character `offset` of its text.
    fn row_of_offset(&self, block: usize, offset: usize) -> Option<usize> {
        self.laid.get(block)?.rows.iter().position(|row| {
            row.segs.iter().any(|seg| {
                seg.offset.is_some_and(|start| {
                    start <= offset && offset < start + seg.text.chars().count()
                })
            })
        })
    }

    /// Follows the pane's cell size, so diagrams are drawn as sharp as its cells.
    fn observe_window(&mut self) {
        if let Ok(window) = crossterm::terminal::window_size()
            && self.gallery.observe(&window)
        {
            self.diagram_generation += 1;
        }
    }

    /// `o`: writes the focused block's first diagram out, in the plan's
    /// colors, for the event loop to open in the reader.
    fn open_diagram(&mut self) {
        let Focus::Block(block) = self.focus else {
            self.toast = Some("Move to a block with a diagram first.".into());
            return;
        };
        // The diagram under the cursor, or else the block's first.
        let nth = self
            .drawn_at(block, self.row)
            .map_or(0, |drawn| drawn.fence);
        let fences = planblocks::mermaid(&self.blocks[block].text);
        let Some(source) = fences.get(nth).or(fences.first()).map(|f| &f.source) else {
            self.toast = Some("This block has no diagram.".into());
            return;
        };
        let Some(diagram) = self.diagrams.get(source) else {
            self.toast = Some(
                "This diagram isn't drawn: it's still drawing, or bun or node can't read it."
                    .into(),
            );
            return;
        };
        let (ink, paper) = self.laid_colors;
        let written = tempfile::Builder::new()
            .prefix("leaf-plan-diagram-")
            .tempdir()
            .and_then(|folder| {
                let path = folder.path().join("diagram.svg");
                std::fs::write(&path, diagram.themed_svg(ink, paper))?;
                Ok((folder, path))
            });
        match written {
            Ok(written) => self.open_diagram = Some(written),
            Err(e) => self.toast = Some(format!("The diagram couldn't be written out: {e}.")),
        }
    }

    /// Takes in diagrams drawn since the last call.
    fn receive_diagrams(&mut self) {
        if self.diagrams.receive() {
            self.diagram_generation += 1;
            // `m` said they were drawing; say how that went.
            if self.waiting_for_diagrams {
                self.waiting_for_diagrams = false;
                self.lay_out(self.laid_width);
                self.toast = Some(self.diagrams_toast());
            }
        }
    }

    fn composer_key(&mut self, key: KeyEvent) {
        let Some(composer) = self.composer.as_mut() else {
            return;
        };
        let ctrl_enter =
            key.code == KeyCode::Enter && key.modifiers.contains(KeyModifiers::CONTROL);
        let edit = if ctrl_enter {
            textbox::Edit::Save
        } else {
            composer.text.key(&key)
        };
        match edit {
            textbox::Edit::Typed => {}
            textbox::Edit::Save => self.save_composer(),
            textbox::Edit::Cancel => {
                self.composer = None;
                self.toast = Some("discarded".into());
            }
        }
    }

    fn paste(&mut self, text: &str) {
        if let Some(composer) = self.composer.as_mut() {
            composer.text.insert(text);
        }
    }

    fn mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::ScrollDown => self.scroll_by(WHEEL_STEP as isize),
            MouseEventKind::ScrollUp => self.scroll_by(-(WHEEL_STEP as isize)),
            MouseEventKind::Up(MouseButton::Left)
                if self.composer.is_some() || self.dialog != Dialog::None =>
            {
                self.drag = None;
                self.drag_edge = None;
            }
            _ if self.composer.is_some() || self.dialog != Dialog::None => {}
            MouseEventKind::Down(MouseButton::Left) => {
                self.clear_selection();
                self.drag = None;
                self.drag_edge = None;
                self.follow_cursor = true;
                let Some(row) = self.row_at(mouse.row) else {
                    return;
                };
                if let Some(focus) = row.focus() {
                    self.focus = focus;
                }
                if let Row::Note { block, note } = row {
                    self.row = self
                        .note_row(note)
                        .map(|row| self.line_of(block, row).0)
                        .or_else(|| self.text_rows(block).first().copied())
                        .unwrap_or(0);
                }
                if let Row::Text { block, row } = row {
                    self.row = self.line_of(block, row).0;
                    self.drag = self
                        .offset_at(block, row, mouse.column)
                        .map(|offset| TextPos { block, offset });
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.step_drag(mouse.column, mouse.row);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.drag_edge = None;
                if self.drag.take().is_none() {
                    return;
                }
                if let Some(selection) = self.selection {
                    let text = self.selected_text(selection);
                    if text.trim().is_empty() {
                        self.selection = None;
                    } else {
                        let chars = text.chars().count();
                        self.copy = Some(text);
                        self.toast = Some(if selection.single_block().is_some() {
                            let keys = &self.keys.plan;
                            format!(
                                "copied · {} comment · {} remove · {} replace",
                                keys.first(PlanAction::Comment),
                                keys.first(PlanAction::Remove),
                                keys.first(PlanAction::Replace),
                            )
                        } else {
                            match chars {
                                1 => "copied 1 character".to_owned(),
                                n => format!("copied {n} characters"),
                            }
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn active_edge_drag(&self) -> bool {
        self.drag_edge.is_some() && self.composer.is_none() && self.dialog == Dialog::None
    }

    fn tick_edge_drag(&mut self) {
        if self.composer.is_some() || self.dialog != Dialog::None {
            self.drag = None;
            self.drag_edge = None;
            return;
        }
        if let Some((column, row)) = self.drag_edge {
            self.step_drag(column, row);
        }
    }

    fn step_drag(&mut self, column: u16, row: u16) {
        let Some(from) = self.drag else {
            return;
        };
        let top = self.body_y;
        let height = self.view_height.max(1) as u16;
        let bottom = top.saturating_add(height);
        let edge = if row < top {
            self.drag_scroll_by(-1);
            Some(-1)
        } else if row >= bottom {
            self.drag_scroll_by(1);
            Some(1)
        } else {
            None
        };
        self.drag_edge = edge.map(|_| (column, row));
        let all = self.rows();
        let visible_start = self.scroll.min(all.len());
        let visible_end = (visible_start + self.view_height.max(1)).min(all.len());
        let visible = &all[visible_start..visible_end];
        let to = match edge {
            Some(-1) => visible.iter().find_map(|r| match *r {
                Row::Text { block, row } => self
                    .offset_at(block, row, column)
                    .map(|offset| TextPos { block, offset }),
                _ => None,
            }),
            Some(1) => visible.iter().rev().find_map(|r| match *r {
                Row::Text { block, row } => self
                    .offset_at(block, row, column)
                    .map(|offset| TextPos { block, offset }),
                _ => None,
            }),
            _ => {
                let idx = usize::from(row.saturating_sub(top));
                match visible.get(idx).copied() {
                    Some(Row::Text { block, row }) => self
                        .offset_at(block, row, column)
                        .map(|offset| TextPos { block, offset }),
                    _ => {
                        let all_idx = (visible_start + idx).min(all.len());
                        let above = all[..all_idx].iter().rev().find_map(|r| match *r {
                            Row::Text { block, row } => self.row_end_pos(block, row),
                            _ => None,
                        });
                        let below = all[all_idx..].iter().find_map(|r| match *r {
                            Row::Text { block, row } => self.row_start_pos(block, row),
                            _ => None,
                        });
                        if above.is_some_and(|pos| pos >= from) {
                            above
                        } else if below.is_some_and(|pos| pos <= from) {
                            below
                        } else {
                            above.or(below)
                        }
                    }
                }
            }
        };
        if let Some(to) = to {
            self.selection = Some(Selection::between(from, to));
        }
    }

    fn row_start_pos(&self, block: usize, row: usize) -> Option<TextPos> {
        let line = self.laid.get(block)?.rows.get(row)?;
        line.segs
            .iter()
            .find_map(|seg| seg.offset.filter(|_| !seg.text.is_empty()))
            .map(|offset| TextPos { block, offset })
    }

    fn row_end_pos(&self, block: usize, row: usize) -> Option<TextPos> {
        let line = self.laid.get(block)?.rows.get(row)?;
        line.segs.iter().rev().find_map(|seg| {
            let start = seg.offset?;
            let count = seg.text.chars().count();
            (count > 0).then_some(TextPos {
                block,
                offset: start + count - 1,
            })
        })
    }

    fn row_at(&self, y: u16) -> Option<Row> {
        self.shown
            .iter()
            .find(|(at, _)| *at == y)
            .map(|(_, row)| *row)
    }

    /// The character of block `block`'s text drawn at screen column `x` on
    /// its row `row`: the nearest one when `x` is past either end.
    fn offset_at(&self, block: usize, row: usize, x: u16) -> Option<usize> {
        let line = self.laid.get(block)?.rows.get(row)?;
        let x = x.saturating_sub(self.text_x);
        let mut nearest = None;
        for seg in &line.segs {
            let Some(start) = seg.offset else { continue };
            let mut col = seg.x;
            for (n, c) in seg.text.chars().enumerate() {
                let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16;
                if x < col + w.max(1) {
                    return Some(nearest.filter(|_| x < seg.x).unwrap_or(start + n));
                }
                col += w;
                nearest = Some(start + n);
            }
        }
        nearest
    }

    /// Ranges of block `block`'s text to mark: passages with notes, in their
    /// note's color.
    fn passage_marks(&self, block: usize) -> Vec<(usize, usize, Color)> {
        self.notes_on(block)
            .filter_map(|(_, note)| {
                let (start, end) = self.quote_range(block, &note.target)?;
                Some((start, end, hue_of(&note.edit)))
            })
            .collect()
    }

    /// Where a passage note's quote sits in block `block`'s laid-out text.
    /// One on a diagram's source shown as text is looked for in the fence
    /// its lines are in, so a note on the second of two alike diagrams
    /// stays with it; anything else is its first occurrence.
    fn quote_range(&self, block: usize, target: &PlanTarget) -> Option<(usize, usize)> {
        let PlanTarget::Passage { quote, lines, .. } = target else {
            return None;
        };
        if let Some((first, last)) = *lines {
            let offset = self.blocks.get(block)?.lines.0 - 1;
            let fences = planblocks::mermaid(&self.blocks[block].text);
            let wanted: Vec<char> = quote.chars().collect();
            for (fence, range) in fences.iter().zip(self.source_ranges(block)) {
                let (a, b) = (fence.lines.0 + offset, fence.lines.1 + offset);
                let (Some((from, to)), true) = (range, a <= first && last <= b) else {
                    continue;
                };
                if wanted.is_empty() {
                    break;
                }
                let found = self.laid[block].text[from..to]
                    .windows(wanted.len())
                    .position(|window| window == wanted.as_slice());
                if let Some(at) = found {
                    return Some((from + at, from + at + wanted.len()));
                }
            }
        }
        self.passage_range(block, quote)
    }

    // Drawing

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        if area.height < 4 || area.width < 20 {
            f.render_widget(Paragraph::new("leaf: window too small"), area);
            return;
        }
        let composer_height = self.composer.as_ref().map_or(0, |c| {
            let width = area.width.saturating_sub(4).max(1) as usize;
            (wrapped(&c.text.text(), width).len() as u16 + 2)
                .clamp(3, (area.height / 2).max(3))
                .min(area.height.saturating_sub(3).max(1))
        });
        let header = Rect { height: 1, ..area };
        let footer = Rect {
            y: area.bottom() - 1,
            height: 1,
            ..area
        };
        let body = Rect {
            y: area.y + 2,
            height: area.height.saturating_sub(3 + composer_height),
            ..area
        };
        let column_width = area.width.saturating_sub(GUTTER + 2).min(MAX_TEXT_WIDTH);
        let left = area.x + area.width.saturating_sub(column_width + GUTTER) / 2;
        self.figure_width = area.width.saturating_sub(4);
        self.lay_out(column_width);
        self.view_height = body.height as usize;
        self.body_y = body.y;
        if self.follow_cursor {
            self.follow();
        } else {
            let max = self.rows().len().saturating_sub(self.view_height.max(1));
            self.scroll = self.scroll.min(max);
        }
        self.draw_header(f, header);
        self.draw_body(f, body, left, column_width);
        if composer_height > 0 {
            let at = Rect {
                y: footer.y - composer_height,
                height: composer_height,
                ..area
            };
            self.draw_composer(f, at);
            self.gallery.uncover(at);
        }
        self.draw_footer(f, footer);
        // Kitty images sit above the text, so any under a dialog would hide it.
        if self.dialog != Dialog::None {
            self.gallery.uncover(area);
        }
        match self.dialog {
            Dialog::None => {}
            Dialog::Help => draw_help(f, area, &self.keys.plan),
            Dialog::Verdict => self.draw_verdict(f, area),
            Dialog::Quit => self.draw_quit(f, area),
            Dialog::Notes { selected } => self.draw_notes(f, area, selected),
        }
    }

    fn draw_notes(&self, f: &mut Frame, area: Rect, selected: usize) {
        let mut lines = vec![
            Line::from(Span::styled(
                format!("Notes ({})", self.note_count()),
                Style::default().add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
        ];
        let width = area.width.saturating_sub(8).min(76) as usize;
        for (row, listed) in self.listed().into_iter().enumerate() {
            let marker = if row == selected { "›" } else { " " };
            let (text, hue) = match listed {
                Listed::Global => (
                    format!(
                        "{marker} Whole plan · {}",
                        one_line(self.global.as_deref().unwrap_or_default())
                    ),
                    Hue::Yellow.marker(),
                ),
                Listed::Note(at) => {
                    let note = &self.notes[at];
                    (
                        format!(
                            "{marker} {} · {}",
                            target_label(&note.target),
                            note_summary(note)
                        ),
                        hue_of(&note.edit),
                    )
                }
            };
            let mut style = Style::default().fg(hue);
            if row == selected {
                style = style.add_modifier(Modifier::BOLD | Modifier::REVERSED);
            }
            lines.push(Line::from(Span::styled(clip(&text, width), style)));
        }
        lines.push(Line::from(""));
        let keys = &self.keys.plan_notes;
        lines.push(Line::from(Span::styled(
            format!(
                "{} go to · {} edit · {} delete · {} close",
                keys.first(PlanNotesAction::Open),
                keys.first(PlanNotesAction::Edit),
                keys.first(PlanNotesAction::Delete),
                keys.first(PlanNotesAction::Close),
            ),
            Style::default().fg(DIM),
        )));
        popup(f, area, lines, width as u16 + 4);
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let round = self
            .round
            .filter(|round| *round > 1)
            .map(|round| format!(" · round {round}"))
            .unwrap_or_default();
        let left = format!(" Review plan · {}{round}", self.subject);
        let right = if self.before.is_some() {
            let changed = self.changed_count();
            let gone = match self.dropped_blocks {
                0 => String::new(),
                n => format!(" · {n} gone"),
            };
            format!(
                "{changed} changed{gone} · {} next change ",
                self.keys.plan.first(PlanAction::NextChange)
            )
        } else {
            format!("{} blocks ", self.blocks.len())
        };
        let pad = (area.width as usize).saturating_sub(left.width() + right.width());
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(left, Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(" ".repeat(pad)),
                Span::styled(right, Style::default().fg(DIM)),
            ])),
            area,
        );
    }

    fn draw_body(&mut self, f: &mut Frame, area: Rect, left: u16, width: u16) {
        let rows = self.rows();
        self.shown.clear();
        let text_x = left + GUTTER;
        self.text_x = text_x;
        let cursor_line = match self.focus {
            Focus::Block(block) => self.line_of(block, self.row),
            Focus::Global => (0, 0),
        };
        // A block with notes on all of it gets a bar in the first one's color
        // down its side, which its notes close off at the bottom.
        let block_notes: Vec<Vec<usize>> = (0..self.blocks.len())
            .map(|block| {
                self.notes_on(block)
                    .filter(|(_, note)| matches!(note.target, PlanTarget::Block { .. }))
                    .map(|(index, _)| index)
                    .collect()
            })
            .collect();
        let bar_hue = |block: usize| {
            block_notes[block]
                .first()
                .map(|note| hue_of(&self.notes[*note].edit))
        };
        // Diagrams are drawn on a clear background, so the gutter's bars would
        // show through one wide enough to cover them.
        let bar_x = left + GUTTER - 2;
        // The left edge of the figure drawn over the gutter on this row, if one is.
        let under_figure = |block: usize, row: usize| {
            self.laid[block].figures.iter().find_map(|figure| {
                let x = area.x + area.width.saturating_sub(figure.cols) / 2;
                ((figure.top..figure.top + usize::from(figure.rows)).contains(&row)
                    && (x..x + figure.cols).contains(&bar_x))
                .then_some(x)
            })
        };
        for (y, row) in (area.y..area.bottom()).zip(rows.iter().skip(self.scroll)) {
            self.shown.push((y, *row));
            let covered = match *row {
                Row::Text { block, row } => under_figure(block, row),
                _ => None,
            };
            let focused = row.focus() == Some(self.focus);
            // The cursor's line gets the full bar; the rest of its block a thin one.
            let cursor = match (*row, self.focus) {
                (Row::Text { row, .. }, Focus::Block(_)) => {
                    focused && (cursor_line.0..=cursor_line.1).contains(&row)
                }
                (_, Focus::Global) => focused,
                _ => false,
            };
            let (row_block, on_block) = match *row {
                Row::Text { block, .. } => (Some(block), false),
                Row::Note { block, note } => (Some(block), block_notes[block].contains(&note)),
                _ => (None, false),
            };
            let buf = f.buffer_mut();
            if let Some(x) = covered {
                // The diagram is drawn over this row's gutter, so the cursor
                // goes just left of it, where there's room.
                if cursor && x > area.x {
                    buf.set_string(x - 1, y, "▌", Style::default().fg(ACCENT));
                }
            } else if cursor {
                buf.set_string(left + GUTTER - 2, y, "▌", Style::default().fg(ACCENT));
            } else if let Some(hue) = row_block.and_then(bar_hue) {
                let joint = match *row {
                    Row::Note { block, note } if on_block => {
                        if block_notes[block].last() == Some(&note) {
                            "╰─"
                        } else {
                            "├─"
                        }
                    }
                    _ => "┃",
                };
                buf.set_string(left + GUTTER - 2, y, joint, Style::default().fg(hue));
            } else if focused {
                buf.set_string(left + GUTTER - 2, y, "▏", Style::default().fg(ACCENT));
            }
            match *row {
                Row::GlobalTitle => {
                    let style = if focused {
                        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(DIM)
                    };
                    buf.set_string(text_x, y, "Whole plan", style);
                    if self.global.is_none() && focused {
                        buf.set_string(
                            text_x + 11,
                            y,
                            format!(
                                "· {} adds a note on all of it",
                                self.keys.plan.first(PlanAction::Comment)
                            ),
                            Style::default().fg(DIM),
                        );
                    }
                }
                Row::GlobalNote { line } => {
                    let lines = self.global_lines().unwrap_or_default();
                    let edge = Style::default().fg(Hue::Purple.marker());
                    let inner = usize::from(width.saturating_sub(2));
                    let right = text_x + width.saturating_sub(1);
                    let buf = f.buffer_mut();
                    if line == 0 {
                        let title = " Whole plan · comment ";
                        let fill = inner.saturating_sub(title.chars().count() + 1);
                        buf.set_string(
                            text_x,
                            y,
                            clip(&format!("╭─{title}{}╮", "─".repeat(fill)), width as usize),
                            edge,
                        );
                    } else if line > lines.len() {
                        buf.set_string(text_x, y, format!("╰{}╯", "─".repeat(inner)), edge);
                    } else {
                        buf.set_string(text_x, y, "│", edge);
                        buf.set_string(
                            text_x + 2,
                            y,
                            clip(&lines[line - 1], inner.saturating_sub(2)),
                            Style::default(),
                        );
                        buf.set_string(right, y, "│", edge);
                    }
                }
                Row::Text { block, row } => {
                    if row == 0 {
                        let number = format!("{:>3}", block + 1);
                        let style = if focused {
                            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(DIM)
                        };
                        buf.set_string(left, y, number, style);
                        if self.changed(block) {
                            buf.set_string(
                                left + 3,
                                y,
                                "+",
                                Style::default().fg(Hue::Green.marker()),
                            );
                        }
                    }
                    let crossed = self.removed(block);
                    let marks = self.passage_marks(block);
                    let selected = self
                        .selection
                        .and_then(|s| s.range_in(block, self.laid[block].text.len()));
                    let buf = f.buffer_mut();
                    if let Some(line) = self.laid[block].rows.get(row) {
                        for seg in &line.segs {
                            let mut x = text_x + seg.x;
                            for (n, c) in seg.text.chars().enumerate() {
                                let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                                if x + w as u16 > text_x + width {
                                    break;
                                }
                                let mut style = seg.style;
                                if crossed {
                                    style = style.add_modifier(Modifier::CROSSED_OUT).fg(DIM);
                                }
                                if let Some(offset) = seg.offset.map(|o| o + n) {
                                    if let Some((_, _, hue)) =
                                        marks.iter().find(|(s, e, _)| *s <= offset && offset < *e)
                                    {
                                        style = style.fg(*hue).add_modifier(Modifier::UNDERLINED);
                                    }
                                    if selected.is_some_and(|(s, e)| s <= offset && offset < e) {
                                        style = style.bg(SELECTION);
                                    }
                                }
                                buf.set_string(x, y, c.to_string(), style);
                                x += w as u16;
                            }
                        }
                    }
                }
                Row::Note { block, note } => {
                    // A passage note hangs under the row its passage ends on;
                    // a block note, or one whose passage is gone, sits below.
                    let (indent, mark) = match self.note_row(note) {
                        Some(row) => (self.text_indent(block, row).min(width), "└ "),
                        None if on_block => (1.min(width), ""),
                        None => (0, "● "),
                    };
                    let note = &self.notes[note];
                    // The kind in the note's color, what it says in the text's.
                    let (label, body) = note_parts(note);
                    let room = usize::from(width - indent);
                    let head = clip(&format!("{mark}{label}  "), room);
                    let used = unicode_width::UnicodeWidthStr::width(head.as_str());
                    buf.set_string(
                        text_x + indent,
                        y,
                        &head,
                        Style::default().fg(hue_of(&note.edit)),
                    );
                    buf.set_string(
                        text_x + indent + used as u16,
                        y,
                        clip(&body, room.saturating_sub(used)),
                        Style::default(),
                    );
                }
                Row::Gap => {}
            }
        }
        // A figure's rows hold no text, so no note comes between them: it
        // sits from wherever its first row falls among the plan's rows.
        // Diagrams may be wider than the text, so they center on the pane.
        let body = area;
        for (block, laid) in self.laid.iter().enumerate() {
            for figure in &laid.figures {
                let top = rows
                    .iter()
                    .position(|row| matches!(*row, Row::Text { block: b, row } if b == block && row == figure.top))
                    .expect("a figure's first row is among the plan's rows");
                let placed = Figure {
                    top,
                    x: area.width.saturating_sub(figure.cols) / 2,
                    ..figure.clone()
                };
                self.gallery.place(&placed, body, self.scroll);
            }
        }
    }

    fn draw_composer(&self, f: &mut Frame, area: Rect) {
        let Some(composer) = &self.composer else {
            return;
        };
        let title = match &composer.writing {
            Writing::Comment { target, .. } => format!(" Comment on {} ", target_label(target)),
            Writing::Replace { target, .. } => format!(" Replace {} ", target_label(target)),
            Writing::Global => " Global note ".to_owned(),
        };
        let frame = Frame_::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .title(title);
        let inner = frame.inner(area);
        f.render_widget(Clear, area);
        f.render_widget(frame, area);
        // One cell short of the width, so a cursor at the end of a full line fits.
        let width = (inner.width as usize).saturating_sub(1).max(1);
        f.render_widget(
            Paragraph::new(composer.text.lines(width, inner.height as usize)),
            inner,
        );
    }

    /// Whether the cursor is on a drawn diagram, when the focused block has
    /// a diagram the terminal can draw.
    fn diagram_here(&self) -> Option<bool> {
        let Focus::Block(block) = self.focus else {
            return None;
        };
        if !self.gallery.shows_media() || planblocks::mermaid(&self.blocks[block].text).is_empty() {
            return None;
        }
        Some(self.drawn_at(block, self.row).is_some())
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let width = area.width as usize;
        let count = self.note_count();
        let right = match count {
            0 => String::new(),
            n => format!("{} ", plural(n, "note")),
        };
        let room = width.saturating_sub(right.width() + 1);
        let mut spans = match &self.toast {
            Some(toast) => vec![Span::styled(
                clip(&format!(" {toast}"), room),
                Style::default().fg(DIM),
            )],
            None => {
                // The comment box's keys are the editor's own; the rest are
                // the plan's, as `[keys.plan]` binds them.
                let key = |action| self.keys.plan.first(action);
                let keys: Vec<(String, &str)> = if self.composer.is_some() {
                    vec![
                        ("enter".to_owned(), "save"),
                        (crate::keyboard::newline().to_owned(), "new line"),
                        ("esc".to_owned(), "cancel"),
                    ]
                } else if self.selection.is_some_and(|s| s.single_block().is_some()) {
                    vec![
                        (key(PlanAction::Comment), "comment"),
                        (key(PlanAction::Remove), "remove"),
                        (key(PlanAction::Replace), "replace"),
                        (key(PlanAction::Escape), "clear"),
                    ]
                } else if self.selection.is_some() {
                    vec![(key(PlanAction::Escape), "clear")]
                } else if let Some(on_diagram) = self.diagram_here() {
                    let mut keys = if on_diagram {
                        vec![
                            (key(PlanAction::Comment), "comment diagram"),
                            (key(PlanAction::OpenDiagram), "zoom"),
                        ]
                    } else {
                        vec![
                            (key(PlanAction::Comment), "comment line"),
                            (key(PlanAction::Select), "select lines"),
                        ]
                    };
                    let diagrams = if self.show_diagrams {
                        "show source"
                    } else {
                        "draw diagrams"
                    };
                    keys.extend([
                        (key(PlanAction::Diagrams), diagrams),
                        (key(PlanAction::BlockComment), "comment block"),
                        (key(PlanAction::SendReview), "send"),
                        (key(PlanAction::Notes), "notes"),
                        (key(PlanAction::Help), "keys"),
                    ]);
                    keys
                } else {
                    vec![
                        (key(PlanAction::Comment), "comment line"),
                        (key(PlanAction::Select), "select lines"),
                        (key(PlanAction::BlockComment), "comment block"),
                        (key(PlanAction::SendReview), "send"),
                        (key(PlanAction::GlobalNote), "whole plan"),
                        (key(PlanAction::Notes), "notes"),
                        (key(PlanAction::Help), "keys"),
                    ]
                };
                hints(&keys, room)
            }
        };
        let used: usize = spans.iter().map(|span| span.content.width()).sum();
        spans.push(Span::raw(
            " ".repeat(width.saturating_sub(used + right.width())),
        ));
        spans.push(Span::styled(right, Style::default().fg(ACCENT)));
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn draw_verdict(&self, f: &mut Frame, area: Rect) {
        let count = self.note_count();
        let title = match count {
            0 => "Send review".to_owned(),
            n => format!("Send review · {}", plural(n, "note")),
        };
        let keys = &self.keys.verdict;
        let key = |action| {
            Span::styled(
                format!("  {}  ", keys.first(action)),
                Style::default().fg(ACCENT),
            )
        };
        let changes = if count == 0 {
            Line::from(vec![
                Span::styled(
                    format!("  {}  ", keys.first(VerdictAction::RequestChanges)),
                    Style::default().fg(DIM),
                ),
                Span::styled(
                    "Request changes (add a note first)",
                    Style::default().fg(DIM),
                ),
            ])
        } else {
            Line::from(vec![
                key(VerdictAction::RequestChanges),
                Span::raw("Request changes"),
            ])
        };
        let approve = if count == 0 {
            "Approve"
        } else {
            "Approve, with these notes"
        };
        let lines = vec![
            Line::from(Span::styled(
                title,
                Style::default().add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(vec![key(VerdictAction::Approve), Span::raw(approve)]),
            changes,
            Line::from(""),
            Line::from(Span::styled(
                format!("  {}  keep reviewing", keys.first(VerdictAction::Cancel)),
                Style::default().fg(DIM),
            )),
        ];
        popup(f, area, lines, 42);
    }

    fn draw_quit(&self, f: &mut Frame, area: Rect) {
        let keys = &self.keys.plan_quit;
        let key = |action| {
            Span::styled(
                format!("  {}  ", keys.first(action)),
                Style::default().fg(ACCENT),
            )
        };
        let lines = vec![
            Line::from(Span::styled(
                format!("{} not sent", plural(self.note_count(), "note")),
                Style::default().add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(vec![
                key(PlanQuitAction::SendReview),
                Span::raw("Send the review"),
            ]),
            Line::from(vec![
                key(PlanQuitAction::Quit),
                Span::raw("Quit; they're kept for next time"),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                "  esc  keep reviewing",
                Style::default().fg(DIM),
            )),
        ];
        popup(f, area, lines, 42);
    }
}

/// The text a note's target covers: the whole block, or the passage.
fn target_text(target: &PlanTarget) -> &str {
    match target {
        PlanTarget::Block { text, .. } => text,
        PlanTarget::Passage { quote, .. } => quote,
    }
}

fn target_label(target: &PlanTarget) -> String {
    match target {
        PlanTarget::Block { index, .. } => format!("block {index}"),
        PlanTarget::Passage {
            block,
            lines: Some((first, last)),
            ..
        } if first == last => format!("line {first} in block {block}"),
        PlanTarget::Passage {
            block,
            lines: Some((first, last)),
            ..
        } => format!("lines {first}-{last} in block {block}"),
        PlanTarget::Passage { block, .. } => format!("a passage in block {block}"),
    }
}

/// One line about a note: what it asks, and its text's first line.
fn note_summary(note: &PlanNote) -> String {
    let (label, body) = note_parts(note);
    format!("{label}  {body}")
}

/// What kind of note `note` is, and its text's first line.
fn note_parts(note: &PlanNote) -> (&'static str, String) {
    let (label, body) = match &note.edit {
        PlanEdit::Comment(body) => ("comment", body.as_str()),
        PlanEdit::Remove => match &note.target {
            PlanTarget::Block { .. } => ("remove", "this block"),
            PlanTarget::Passage { quote, .. } => ("remove", quote.as_str()),
        },
        PlanEdit::Replace(with) => ("replace", with.as_str()),
    };
    (label, one_line(body))
}

/// A note's first line for a one-line list row, with `…` when there's more.
fn one_line(body: &str) -> String {
    let first = body.lines().next().unwrap_or("");
    let more = if body.lines().nth(1).is_some() {
        " …"
    } else {
        ""
    };
    format!("{first}{more}")
}

/// Key hints, `key action` apart, as many as fit `room` columns.
fn hints(keys: &[(String, &str)], room: usize) -> Vec<Span<'static>> {
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    // An action left with no key has nothing to show.
    for (key, action) in keys.iter().filter(|(key, _)| !key.is_empty()) {
        let width = key.width() + 1 + action.width() + 3;
        if used + width > room {
            break;
        }
        used += width;
        spans.push(Span::styled(key.clone(), Style::default().fg(ACCENT)));
        spans.push(Span::styled(
            format!(" {action}   "),
            Style::default().fg(DIM),
        ));
    }
    spans
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        format!("1 {word}")
    } else {
        format!("{count} {word}s")
    }
}

fn block_of(target: &PlanTarget) -> usize {
    match target {
        PlanTarget::Block { index, .. } => index.saturating_sub(1),
        PlanTarget::Passage { block, .. } => block.saturating_sub(1),
    }
}

fn clip(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > width {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

/// `text` broken into lines no wider than `width`, keeping its own line breaks.
/// `text` broken between words into lines no wider than `width`; a word
/// longer than that is broken where it must be.
fn word_wrapped(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        let mut current = String::new();
        let mut used = 0;
        for word in line.split_whitespace() {
            let w = unicode_width::UnicodeWidthStr::width(word);
            if used > 0 && used + 1 + w > width {
                out.push(std::mem::take(&mut current));
                used = 0;
            }
            if used > 0 {
                current.push(' ');
                used += 1;
            }
            for piece in wrapped(word, width) {
                if used > 0 && used + unicode_width::UnicodeWidthStr::width(piece.as_str()) > width
                {
                    out.push(std::mem::take(&mut current));
                    used = 0;
                }
                used += unicode_width::UnicodeWidthStr::width(piece.as_str());
                current.push_str(&piece);
            }
        }
        out.push(current);
    }
    out
}

fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        let mut current = String::new();
        let mut used = 0;
        for c in line.chars() {
            let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if used + w > width {
                out.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(c);
            used += w;
        }
        out.push(current);
    }
    out
}

fn popup(f: &mut Frame, area: Rect, lines: Vec<Line>, width: u16) {
    let width = width.min(area.width.saturating_sub(2));
    let height = (lines.len() as u16 + 2).min(area.height);
    let at = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    f.render_widget(Clear, at);
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Frame_::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(ACCENT)),
        ),
        at,
    );
}

/// The keys as `[keys.plan]` binds them, so a rebound key shows here too.
fn draw_help(f: &mut Frame, area: Rect, keymap: &Keymap<PlanAction>) {
    use PlanAction as A;
    let keys = |actions: &[PlanAction]| keymap.labels(actions);
    let rows = [
        (keys(&[A::Down, A::Up]), "next or previous line".to_owned()),
        (
            keys(&[A::NextBlock, A::PreviousBlock]),
            "next or previous block".to_owned(),
        ),
        (
            keys(&[A::NextNoted, A::PreviousNoted]),
            "next or previous block with notes".to_owned(),
        ),
        (
            keys(&[A::First, A::Last]),
            "global note, last block".to_owned(),
        ),
        (
            keys(&[A::HalfScreenDown, A::HalfScreenUp]),
            "half a screen down or up".to_owned(),
        ),
        (
            keys(&[A::ScreenDown, A::ScreenUp]),
            "a screen down or up".to_owned(),
        ),
        (
            keys(&[A::Select]),
            format!(
                "select lines; {} extend, {} clears",
                keymap.pair(A::Down, A::Up),
                keymap.first(A::Escape)
            ),
        ),
        (
            keys(&[A::Comment]),
            "comment on the line or the selection".to_owned(),
        ),
        (
            keys(&[A::BlockComment]),
            "comment on the whole block".to_owned(),
        ),
        (
            keys(&[A::Remove]),
            "remove the selection, or mark the block (again: keep it)".to_owned(),
        ),
        (
            keys(&[A::Replace]),
            "replace the selection or the block with your text".to_owned(),
        ),
        (
            keys(&[A::GlobalNote]),
            "global note on the whole plan".to_owned(),
        ),
        (keys(&[A::Clear]), "clear the block's notes".to_owned()),
        (
            keys(&[A::Notes]),
            "notes on blocks: go to, edit or delete one".to_owned(),
        ),
        (
            keys(&[A::NextChange]),
            "next block that changed since the last round (+)".to_owned(),
        ),
        (
            keys(&[A::Diagrams]),
            "show diagrams drawn or as source, to comment on their lines".to_owned(),
        ),
        (
            keys(&[A::OpenDiagram]),
            "open the block's diagram in the reader, to zoom and pan (q comes back)".to_owned(),
        ),
        (
            "drag".to_owned(),
            format!(
                "select and copy text; inside one block, {}, {} and {} act on it",
                keymap.first(A::Comment),
                keymap.first(A::Remove),
                keymap.first(A::Replace)
            ),
        ),
        (
            keys(&[A::SendReview]),
            "send the review with a verdict".to_owned(),
        ),
        (keys(&[A::Quit, A::QuitNow]), "quit".to_owned()),
    ];
    let column = rows
        .iter()
        .map(|(keys, _)| keys.width())
        .max()
        .unwrap_or(0)
        .max(10);
    let lines: Vec<Line> = rows
        .into_iter()
        // An action left with no key has nothing to show.
        .filter(|(keys, _)| !keys.is_empty())
        .map(|(keys, what)| {
            Line::from(vec![
                Span::styled(
                    format!("{}  ", crate::keymap::pad_start(&keys, column)),
                    Style::default().fg(ACCENT),
                ),
                Span::raw(what),
            ])
        })
        .collect();
    popup(f, area, lines, 60);
}

/// Opens the plan for review and says how it was left.
pub fn run(plan: Plan, keys: KeysConfig, settings: PlanConfig) -> io::Result<(Outcome, String)> {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture);
        previous(info);
    }));
    let mut terminal = ratatui::init();
    let title = format!("Review {}", plan.subject);
    let setup = execute!(
        io::stdout(),
        EnableMouseCapture,
        crossterm::event::EnableBracketedPaste,
        window_title(&title)
    )
    .and_then(|()| crate::keyboard::enhance());
    let mut app = App::new(plan);
    // Asked once the terminal is in raw mode, so the replies aren't echoed.
    app.gallery = Gallery::detect();
    app.observe_window();
    // Only a plan with diagrams to draw needs the colors: a key pressed
    // while the terminal is asked could be read as its answer.
    let has_diagrams = app
        .blocks
        .iter()
        .any(|block| !planblocks::mermaid(&block.text).is_empty());
    if app.gallery.shows_media() && has_diagrams {
        app.asked_colors = (
            crate::viewer::query_color(10),
            crate::viewer::query_color(11),
        );
    }
    app.diagram_generation += 1;
    app.keys = keys;
    app.jump = settings.jump;
    app.scrolloff = settings.scrolloff;
    let result = setup.and_then(|_| event_loop(&mut app, &mut terminal));
    let _ = app.gallery.clear();
    crate::keyboard::restore();
    let _ = execute!(
        io::stdout(),
        DisableMouseCapture,
        crossterm::event::DisableBracketedPaste
    );
    ratatui::restore();
    result.map(|()| (app.outcome.unwrap_or(Outcome::Closed), app.source))
}

/// Hands the screen to the reader on the diagram at `path`, then takes it back.
fn read_diagram(
    app: &mut App,
    terminal: &mut ratatui::DefaultTerminal,
    path: &std::path::Path,
) -> io::Result<()> {
    app.gallery.clear()?;
    crate::keyboard::restore();
    execute!(
        io::stdout(),
        DisableMouseCapture,
        crossterm::event::DisableBracketedPaste
    )?;
    ratatui::try_restore()?;
    let opened =
        crate::executable().and_then(|leaf| Command::new(leaf).arg("open").arg(path).status());
    *terminal = ratatui::try_init()?;
    execute!(
        io::stdout(),
        EnableMouseCapture,
        crossterm::event::EnableBracketedPaste
    )?;
    crate::keyboard::enhance()?;
    terminal.clear()?;
    app.gallery.reset();
    app.observe_window();
    app.diagram_generation += 1;
    app.toast = match opened {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!("The reader stopped ({status}).")),
        Err(e) => Some(format!("The reader couldn't start: {e}.")),
    };
    Ok(())
}

fn copy_to_clipboard(text: &str) {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = io::stdout();
    // A terminal that refuses the clipboard write only loses the copy.
    let _ = write!(out, "\x1b]52;c;{encoded}\x07").and_then(|_| out.flush());
}

fn event_loop(app: &mut App, terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    loop {
        app.reload();
        app.receive_diagrams();
        app.gallery.begin();
        terminal.draw(|f| app.draw(f))?;
        app.gallery.flush()?;
        if let Some(text) = app.copy.take() {
            copy_to_clipboard(&text);
        }
        if app.outcome.is_some() {
            return Ok(());
        }
        let wait = if app.active_edge_drag() {
            EDGE_SCROLL_TICK
        } else {
            WATCH_TICK
        };
        let ready = event::poll(wait)?;
        app.look.refresh(!ready);
        if !ready {
            app.tick_edge_drag();
            continue;
        }
        match event::read()? {
            Event::Key(key) => {
                app.key(key);
                if let Some((_folder, path)) = app.open_diagram.take() {
                    read_diagram(app, terminal, &path)?;
                }
            }
            Event::Mouse(mouse) => app.mouse(mouse),
            Event::Paste(text) => app.paste(&text),
            // The redraw after a resize clears the screen, and the images with it.
            Event::Resize(..) => {
                app.gallery.reset();
                app.observe_window();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::cell::RefCell;
    use std::rc::Rc;

    const PLAN: &str = "# Auth

Move sessions to tokens.

## Steps

- Add the tokens table
- Backfill it

## Schema

```sql
create table tokens (id int);
```
";

    fn app() -> App {
        App::new(Plan {
            subject: "plan.md".into(),
            source: PLAN.into(),
            watch: None,
            round: None,
            previous: None,
            draft: None,
            save: Box::new(|_| {}),
        })
    }

    /// An app whose saved drafts land in the returned cell.
    fn saving(source: &str, draft: Option<String>) -> (App, Rc<RefCell<Option<String>>>) {
        let saved = Rc::new(RefCell::new(None));
        let sink = saved.clone();
        let app = App::new(Plan {
            subject: "plan.md".into(),
            source: source.into(),
            watch: None,
            round: None,
            previous: None,
            draft,
            save: Box::new(move |json| *sink.borrow_mut() = json.map(str::to_owned)),
        });
        (app, saved)
    }

    fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
        app.mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    /// The screen position of the first character of `needle`.
    fn find(screen: &str, needle: &str) -> (u16, u16) {
        for (y, line) in screen.lines().enumerate() {
            if let Some(at) = line.find(needle) {
                return (line[..at].chars().count() as u16, y as u16);
            }
        }
        panic!("{needle:?} isn't on screen:\n{screen}");
    }

    #[test]
    fn a_dragged_passage_gets_its_own_note_with_its_source_line() {
        let mut app = app();
        let screen = draw(&mut app, 90, 30);
        let (x, y) = find(&screen, "sessions");
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 7, y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 7, y);
        assert_eq!(
            app.selection.map(|s| app.selected_text(s)),
            Some("sessions".to_owned())
        );
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Which sessions?");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.selection, None);
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('c'));
        assert!(
            sent(&app).contains("## 1. Block 1, line 3: comment\n> sessions\n\nWhich sessions?\n"),
            "{}",
            sent(&app)
        );
    }

    #[test]
    fn x_on_a_selection_removes_only_that_passage() {
        let mut app = app();
        let screen = draw(&mut app, 90, 30);
        let (x, y) = find(&screen, "Backfill");
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 7, y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 7, y);
        press(&mut app, KeyCode::Char('x'));
        assert!(!app.removed(1));
        assert_eq!(app.notes.len(), 1);
        assert!(matches!(
            &app.notes[0].target,
            PlanTarget::Passage { quote, block: 2, lines: Some((8, 8)) } if quote == "Backfill"
        ));
    }

    const DIAGRAM_PLAN: &str = "# Flow

How a request moves.

```mermaid
graph LR
  A-->B
```
";

    fn wide_boxes(sources: &[String]) -> Vec<Option<Diagram>> {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><rect width="400" height="200" fill="red"/></svg>"#;
        sources.iter().map(|_| Diagram::new(svg)).collect()
    }

    /// An app over `DIAGRAM_PLAN` in a terminal that draws pictures, its diagram drawn.
    fn drawn_app() -> App {
        let (mut app, _) = saving(DIAGRAM_PLAN, None);
        app.gallery = Gallery::drawing();
        app.diagrams = Diagrams::new(wide_boxes);
        app.diagram_generation += 1;
        app.lay_out(MAX_TEXT_WIDTH);
        app.diagrams.settle();
        app.diagram_generation += 1;
        app.lay_out(MAX_TEXT_WIDTH);
        app
    }

    #[test]
    fn a_drawn_diagram_leaves_the_text_around_it_commentable_and_m_brings_back_its_lines() {
        let mut app = drawn_app();
        assert_eq!(app.laid[0].figures.len(), 1);
        assert_eq!(
            app.gallery.shown(&diagram_href(0, 0)),
            crate::prmedia::Shown::Image
        );
        let screen = draw(&mut app, 100, 40);
        assert!(!screen.contains("A-->B"), "{screen}");
        assert!(screen.contains("How a request moves."), "{screen}");
        // The block's bar stops where the diagram, wider than the text, covers it.
        let figure = &app.laid[0].figures[0];
        let covered: Vec<u16> = app
            .shown
            .iter()
            .filter(|(_, row)| {
                matches!(*row, Row::Text { block: 0, row }
                    if (figure.top..figure.top + usize::from(figure.rows)).contains(&row))
            })
            .map(|(y, _)| *y)
            .collect();
        assert!(!covered.is_empty());
        let lines: Vec<&str> = screen.lines().collect();
        assert!(
            covered
                .iter()
                .all(|y| !lines[usize::from(*y)].contains(['▏', '▌'])),
            "{screen}"
        );
        // The cursor starts on the paragraph; the big heading holds no line.
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Say who sends it");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            &app.notes[0].target,
            PlanTarget::Passage { quote, block: 1, .. } if quote.contains("How a request moves.")
        ));

        press(&mut app, KeyCode::Char('m'));
        let screen = draw(&mut app, 100, 40);
        assert!(screen.contains("A-->B"), "{screen}");
        assert!(app.laid[0].figures.is_empty());
        for _ in 0..10 {
            let here = app.line_target().expect("the cursor is on a block");
            if target_text(&here).contains("A-->B") {
                break;
            }
            press(&mut app, KeyCode::Char('j'));
        }
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Name the edge");
        press(&mut app, KeyCode::Enter);
        assert!(app.notes.iter().any(|note| matches!(
            &note.target,
            PlanTarget::Passage { quote, block: 1, .. } if quote.contains("A-->B")
        )));
    }

    const AROUND_PLAN: &str = "# Flow

How a request goes.

```mermaid
sequenceDiagram
  A->>B: request
  B-->>A: response
```

Then it ends.
";

    const TWIN_PLAN: &str = "# Flow

```mermaid
graph LR
  A-->B
```

```mermaid
graph LR
  A-->B
```
";

    /// Draws every diagram as a 320 by 160 picture, except one that says
    /// `broken`, which can't be drawn, or `unreadable`, which resvg can't read.
    fn some_boxes(sources: &[String]) -> Vec<Option<Diagram>> {
        sources
            .iter()
            .map(|source| {
                if source.contains("unreadable") {
                    return Diagram::new(r#"<svg width="320" height="160"><g></svg>"#);
                }
                (!source.contains("broken")).then(|| {
                    Diagram::new(
                        r#"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="160"></svg>"#,
                    )
                    .expect("an svg with a size")
                })
            })
            .collect()
    }

    /// An app over `source` in a terminal that draws pictures, its diagrams drawn.
    fn drawing_app(source: &str) -> App {
        let (mut app, _) = saving(source, None);
        app.gallery = Gallery::drawing();
        app.diagrams = Diagrams::new(some_boxes);
        app.diagram_generation += 1;
        app.lay_out(MAX_TEXT_WIDTH);
        app.diagrams.settle();
        app.diagram_generation += 1;
        app.lay_out(MAX_TEXT_WIDTH);
        app
    }

    fn laid_text(app: &App, block: usize) -> String {
        app.laid[block].text.iter().collect()
    }

    #[test]
    fn a_drawn_diagram_is_one_line_and_c_comments_on_its_source() {
        let mut app = drawing_app(AROUND_PLAN);
        assert_eq!(app.drawn[0].len(), 1);
        assert_eq!(app.drawn[0][0].lines, (6, 8));
        // The paragraph, the diagram, the closing line; a big heading isn't a line.
        assert_eq!(app.text_lines(0).len(), 3);
        press(&mut app, KeyCode::Char('j'));
        assert!(app.drawn_at(0, app.row).is_some());
        let screen = draw(&mut app, 90, 40);
        assert!(!screen.contains("sequenceDiagram"), "{screen}");
        assert!(screen.contains("c comment diagram"), "{screen}");
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Add a timeout");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.notes[0].target,
            PlanTarget::Passage {
                quote: "sequenceDiagram\n  A->>B: request\n  B-->>A: response".into(),
                block: 1,
                lines: Some((6, 8)),
            }
        );
        let drawn = &app.drawn[0][0];
        assert_eq!(
            app.note_row(0),
            Some(drawn.top + usize::from(drawn.rows) - 1)
        );
    }

    #[test]
    fn m_shows_the_source_with_the_cursor_on_it_and_draws_it_again() {
        let mut app = drawing_app(AROUND_PLAN);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('m'));
        assert!(app.drawn[0].is_empty());
        assert!(app.held.is_empty());
        let (start, _) = app.source_ranges(0)[0].expect("the source shows");
        assert_eq!(app.row_of_offset(0, start), Some(app.row));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Sign it");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.notes[0].target,
            PlanTarget::Passage {
                quote: "A->>B: request".into(),
                block: 1,
                lines: Some((7, 7)),
            }
        );
        press(&mut app, KeyCode::Char('m'));
        assert!(app.drawn_at(0, app.row).is_some());
        // The line's note hangs under the diagram it's in.
        let drawn = &app.drawn[0][0];
        assert_eq!(
            app.note_row(0),
            Some(drawn.top + usize::from(drawn.rows) - 1)
        );
    }

    #[test]
    fn a_note_on_the_second_of_two_alike_diagrams_stays_with_it() {
        let mut app = drawing_app(TWIN_PLAN);
        assert_eq!(app.drawn[0].len(), 2);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.drawn_at(0, app.row).map(|d| d.fence), Some(1));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Second one");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.notes[0].target,
            PlanTarget::Passage {
                lines: Some((9, 10)),
                ..
            }
        ));
        let second = &app.drawn[0][1];
        assert_eq!(
            app.note_row(0),
            Some(second.top + usize::from(second.rows) - 1)
        );
    }

    #[test]
    fn m_keeps_the_cursor_on_the_second_of_two_alike_diagrams() {
        let mut app = drawing_app(TWIN_PLAN);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('m'));
        let second = app.source_ranges(0)[1].expect("the second fence shows as source");
        assert_eq!(app.row_of_offset(0, second.0), Some(app.row));
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(app.drawn_at(0, app.row).map(|d| d.fence), Some(1));
    }

    #[test]
    fn m_finds_a_diagram_source_and_not_an_earlier_code_block_alike() {
        let plan = "# Flow\n\n```text\ngraph LR\n  A-->B\n```\n\nThen:\n\n```mermaid\ngraph LR\n  A-->B\n```\n";
        let mut app = drawing_app(plan);
        app.row = app.drawn[0][0].top;
        press(&mut app, KeyCode::Char('m'));
        let text: String = laid_text(&app, 0);
        let mermaid = text.rfind("graph LR").expect("the source shows");
        assert_eq!(
            app.source_ranges(0)[0].map(|(start, _)| start),
            Some(text[..mermaid].chars().count())
        );
        assert_eq!(
            app.row_of_offset(0, text[..mermaid].chars().count()),
            Some(app.row)
        );
    }

    #[test]
    fn a_diagram_in_a_list_item_or_a_quote_stays_inside_it() {
        let in_list = "- Step one\n\n  ```mermaid\n  graph LR\n  ```\n\n  More about the step.\n";
        let in_quote = "> ```mermaid\n> graph LR\n> ```\n>\n> After it.\n";
        for (plan, after) in [(in_list, "More about the step."), (in_quote, "After it.")] {
            let app = drawing_app(plan);
            assert_eq!(app.laid[0].figures.len(), 1, "{plan}");
            let row = app.laid[0]
                .rows
                .iter()
                .find(|row| row.segs.iter().any(|seg| seg.text.contains(after)))
                .expect("the text after the diagram shows");
            // Not a code block, which draws a bar down its side.
            assert!(!row.segs.iter().any(|seg| seg.text.contains('┃')), "{plan}");
            let seg = row
                .segs
                .iter()
                .find(|seg| seg.text.contains(after))
                .unwrap();
            assert!(seg.x > 0, "{plan}: still indented inside its container");
        }
    }

    #[test]
    fn a_picture_in_a_plan_is_left_alone() {
        let plan = "# Plan\n\n![Mockup](https://example.com/mockup.png)\n\nText.\n";
        let app = drawing_app(plan);
        assert!(app.drawn[0].is_empty());
        let app = drawing_app(&format!("{plan}\n```mermaid\ngraph LR\n```\n"));
        assert_eq!(app.drawn[0].len(), 1);
    }

    #[test]
    fn a_note_on_the_second_alike_diagram_stays_with_its_source() {
        let mut app = drawing_app(TWIN_PLAN);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Second one");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('m'));
        let (_, end) = app.source_ranges(0)[1].expect("the second fence shows as source");
        assert_eq!(app.note_row(0), app.row_of_offset(0, end - 1));
        let marks = app.passage_marks(0);
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].1, end);
    }

    #[test]
    fn m_says_when_diagrams_could_not_be_drawn() {
        let mut app = drawing_app(&AROUND_PLAN.replace("sequenceDiagram", "broken"));
        press(&mut app, KeyCode::Char('m'));
        press(&mut app, KeyCode::Char('m'));
        let toast = app.toast.clone().unwrap_or_default();
        assert!(
            toast.starts_with("The diagrams couldn't be drawn"),
            "{toast}"
        );
        let mut app = drawing_app(AROUND_PLAN);
        press(&mut app, KeyCode::Char('m'));
        press(&mut app, KeyCode::Char('m'));
        assert!(app.toast.unwrap_or_default().starts_with("Diagrams drawn."));
    }

    #[test]
    fn the_cursor_shows_beside_a_diagram_that_covers_the_gutter() {
        let mut app = drawn_app();
        press(&mut app, KeyCode::Char('j'));
        assert!(app.drawn_at(0, app.row).is_some());
        let screen = draw(&mut app, 100, 60);
        assert!(screen.lines().any(|line| line.contains('▌')), "{screen}");
    }

    #[test]
    fn an_image_named_like_a_diagram_keeps_its_place() {
        for name in ["leaf-diagram-0", "leaf&#45;diagram-0"] {
            let app = drawing_app(&AROUND_PLAN.replace(
                "How a request goes.",
                &format!("How a request goes.\n\n![]({name})"),
            ));
            let drawn = &app.drawn[0][0];
            let figure = app.laid[0]
                .figures
                .iter()
                .find(|figure| figure.href == diagram_href(0, 0))
                .expect("the diagram is laid out");
            assert_eq!(figure.top, drawn.top, "{name}");
            assert_eq!(
                app.laid[0]
                    .figures
                    .iter()
                    .filter(|figure| figure.href == diagram_href(0, 0))
                    .count(),
                1,
                "{name}"
            );
        }
    }

    #[test]
    fn a_diagram_that_cant_be_drawn_or_read_stays_as_source() {
        for word in ["broken", "unreadable"] {
            let app = drawing_app(&AROUND_PLAN.replace("sequenceDiagram", word));
            assert!(app.drawn[0].is_empty());
            assert!(laid_text(&app, 0).contains(word));
        }
    }

    #[test]
    fn a_diagram_is_drawn_again_for_the_cell_size_the_pane_settles_on() {
        let mut app = drawn_app();
        let href = diagram_href(0, 0);
        let cols = u32::from(app.laid[0].figures[0].cols);
        // Drawn for the placeholder 8×16 cell a new split reports at first.
        assert_eq!(app.gallery.size(&href).map(|(w, _)| w), Some(cols * 8));
        let settled = crossterm::terminal::WindowSize {
            columns: 100,
            rows: 40,
            width: 100 * 20,
            height: 40 * 40,
        };
        assert!(app.gallery.observe(&settled));
        app.diagram_generation += 1;
        app.lay_out(MAX_TEXT_WIDTH);
        let cols = u32::from(app.laid[0].figures[0].cols);
        assert_eq!(app.gallery.size(&href).map(|(w, _)| w), Some(cols * 20));
        assert!(
            !app.gallery.observe(&settled),
            "the same size changes nothing"
        );
    }

    #[test]
    fn diagrams_on_a_light_theme_are_dark_on_light_whatever_the_terminal_answered() {
        let light = Colors {
            theme: None,
            light: true,
        };
        // No reply, and a reply for a dark theme, both give way to the theme.
        assert_eq!(
            diagram_colors(light, (None, None)),
            (LIGHT_INK, LIGHT_PAPER)
        );
        assert_eq!(
            diagram_colors(
                light,
                (
                    Some(crate::viewer::FALLBACK_INK),
                    Some(crate::viewer::FALLBACK_PAPER)
                )
            ),
            (LIGHT_INK, LIGHT_PAPER)
        );
        let answered = ([40, 40, 60], [250, 248, 240]);
        assert_eq!(
            diagram_colors(light, (Some(answered.0), Some(answered.1))),
            answered
        );
    }

    #[test]
    fn a_diagram_takes_the_pane_width_up_to_its_sharpest() {
        let wide = wide_boxes(&["graph LR".to_owned()])
            .remove(0)
            .expect("draws");
        // 400 px drawn at most 4 times over, in 8 px cells: 200 columns.
        assert_eq!(
            diagram_size(&wide, 170, (8, 16)).kind,
            render::ImageKind::Zoomed(170)
        );
        assert_eq!(
            diagram_size(&wide, 300, (8, 16)).kind,
            render::ImageKind::Zoomed(200)
        );
    }

    #[test]
    fn o_writes_the_blocks_diagram_out_in_the_plans_colors_to_open() {
        let mut app = drawn_app();
        press(&mut app, KeyCode::Char('o'));
        let (folder, path) = app.open_diagram.take().expect("a diagram to open");
        let svg = std::fs::read_to_string(&path).expect("written");
        // Alone in its folder, so the reader has no other pictures to step to.
        assert_eq!(std::fs::read_dir(folder.path()).expect("listed").count(), 1);
        assert!(svg.starts_with("<svg"), "{svg}");
        assert!(svg.contains("fill=\"red\""), "{svg}");
        assert!(!svg.contains("var(--pele"), "colors are resolved: {svg}");
    }

    #[test]
    fn o_on_a_block_without_a_diagram_says_so() {
        let mut app = app();
        press(&mut app, KeyCode::Char('o'));
        assert!(app.open_diagram.is_none());
        assert_eq!(app.toast.as_deref(), Some("This block has no diagram."));
    }

    #[test]
    fn a_terminal_without_pictures_keeps_diagrams_as_source_and_says_so() {
        let (mut app, _) = saving(DIAGRAM_PLAN, None);
        let screen = draw(&mut app, 100, 40);
        assert!(screen.contains("A-->B"), "{screen}");
        press(&mut app, KeyCode::Char('m'));
        assert!(
            app.toast
                .as_deref()
                .is_some_and(|t| t.contains("can't draw pictures")),
            "{:?}",
            app.toast
        );
    }

    #[test]
    fn m_on_a_plan_without_diagrams_says_there_are_none() {
        let mut app = app();
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(app.toast.as_deref(), Some("This plan has no diagrams."));
    }

    #[test]
    fn c_comments_on_the_cursor_line() {
        let mut app = app();
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.focus, Focus::Block(1));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "Use a migration");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            &app.notes[0].target,
            PlanTarget::Passage { quote, block: 2, lines: Some((7, 7)) }
                if quote.contains("Add the tokens table")
        ));
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('c'));
        let text = sent(&app);
        assert!(text.contains("Block 2, line 7: comment"), "{text}");
        assert!(text.contains("Use a migration"), "{text}");
    }

    #[test]
    fn v_selects_lines_inside_the_block_and_c_comments_on_them() {
        let mut app = app();
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char('V'));
        assert!(app.visual.is_some());
        for _ in 0..5 {
            press(&mut app, KeyCode::Char('j'));
        }
        // The selection stops at the block's last line.
        assert_eq!(app.focus, Focus::Block(1));
        let screen = draw(&mut app, 90, 30);
        assert!(screen.contains("c comment"), "{screen}");
        press(&mut app, KeyCode::Char('c'));
        assert!(app.composer.as_ref().is_some_and(|c| matches!(
            &c.writing,
            Writing::Comment {
                target: PlanTarget::Passage {
                    lines: Some((5, 8)),
                    ..
                },
                ..
            }
        )));
        type_text(&mut app, "split these");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.visual, None);
        assert_eq!(app.selection, None);
        assert!(matches!(
            &app.notes[0].target,
            PlanTarget::Passage {
                block: 2,
                lines: Some((5, 8)),
                ..
            }
        ));
    }

    #[test]
    fn esc_leaves_visual_mode() {
        let mut app = app();
        press(&mut app, KeyCode::Char('V'));
        press(&mut app, KeyCode::Char('j'));
        assert!(app.selection.is_some());
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.visual, None);
        assert_eq!(app.selection, None);
        assert_eq!(app.outcome, None);
    }

    #[test]
    fn the_notes_list_holds_the_whole_plan_note_too() {
        let mut app = app();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "whole plan");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('L'));
        assert_eq!(app.dialog, Dialog::Notes { selected: 0 });
        let screen = draw(&mut app, 90, 30);
        assert!(screen.contains("Whole plan · whole plan"), "{screen}");
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(
            app.composer.as_ref().map(|c| c.text.text()).as_deref(),
            Some("whole plan")
        );
        assert_eq!(app.dialog, Dialog::None, "the editor replaces the list");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('L'));
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.global, None);
        assert_eq!(app.dialog, Dialog::None);
    }

    #[test]
    fn a_composer_fits_a_short_terminal() {
        for height in [3, 4, 5] {
            let mut app = app();
            press(&mut app, KeyCode::Char('c'));
            type_text(
                &mut app,
                "a note long enough to wrap onto more than one row here",
            );
            draw(&mut app, 40, height);
        }
    }

    #[test]
    fn a_repeated_block_that_gains_or_loses_a_copy_is_marked() {
        let once = "# Plan\n\nIntro.\n\n## Step\n\nDo it.\n";
        let twice = "# Plan\n\nIntro.\n\n## Step\n\nDo it.\n\n## Step\n\nDo it.\n";
        let round = |previous: &str, source: &str| {
            App::new(Plan {
                subject: "plan.md".into(),
                source: source.into(),
                watch: None,
                round: Some(2),
                previous: Some(previous.into()),
                draft: None,
                save: Box::new(|_| {}),
            })
        };
        let gained = round(once, twice);
        let marked: Vec<usize> = (0..gained.blocks.len())
            .filter(|b| gained.changed(*b))
            .collect();
        assert_eq!(marked, [2]);
        let lost = round(twice, once);
        assert_eq!(lost.changed_count(), 0);
        assert_eq!(lost.dropped_blocks, 1);
    }

    #[test]
    fn ctrl_w_deletes_the_word_before_the_cursor_in_a_comment() {
        let mut app = app();
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "keep this word  ");
        app.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(
            app.composer.as_ref().map(|c| c.text.text()).as_deref(),
            Some("keep this ")
        );
        app.paste("wide\u{3000}gap");
        app.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(
            app.composer.as_ref().map(|c| c.text.text()).as_deref(),
            Some("keep this wide\u{3000}"),
            "a wide space is kept whole"
        );
    }

    #[test]
    fn a_comment_is_edited_at_the_cursor() {
        let mut app = app();
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "ac");
        press(&mut app, KeyCode::Left);
        type_text(&mut app, "b");
        assert_eq!(
            app.composer.as_ref().map(|c| c.text.text()).as_deref(),
            Some("abc")
        );
        press(&mut app, KeyCode::End);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        type_text(&mut app, "def");
        press(&mut app, KeyCode::Up);
        app.paste("X\r");
        assert_eq!(
            app.composer.as_ref().map(|c| c.text.text()).as_deref(),
            Some("abcX\ndef")
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(
            app.composer.as_ref().map(|c| c.text.text()).as_deref(),
            Some("abcXef")
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.notes[0].edit, PlanEdit::Comment("abcXef".into()));
    }

    #[test]
    fn ctrl_enter_saves_a_comment() {
        let mut app = app();
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "hi");
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        assert!(app.composer.is_none());
        assert_eq!(app.notes[0].edit, PlanEdit::Comment("hi".into()));
    }

    #[test]
    fn the_composer_draws_its_cursor_where_it_is() {
        let mut app = app();
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "abc");
        press(&mut app, KeyCode::Left);
        let mut terminal = Terminal::new(TestBackend::new(90, 30)).expect("test terminal");
        terminal.draw(|f| app.draw(f)).expect("draws");
        let buffer = terminal.backend().buffer();
        let reversed: Vec<&str> = buffer
            .content()
            .iter()
            .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
            .map(|cell| cell.symbol())
            .collect();
        assert_eq!(reversed, ["c"]);
    }

    #[test]
    fn the_notes_list_edits_and_deletes_notes() {
        let mut app = app();
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "first");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Char('L'));
        assert_eq!(app.dialog, Dialog::Notes { selected: 0 });
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(
            app.composer.as_ref().map(|c| c.text.text()).as_deref(),
            Some("first")
        );
        type_text(&mut app, " and better");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.notes[0].edit,
            PlanEdit::Comment("first and better".into())
        );
        assert_eq!(app.notes.len(), 2);
        press(&mut app, KeyCode::Char('L'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.dialog, Dialog::Notes { selected: 0 });
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.dialog, Dialog::None);
    }

    #[test]
    fn unsent_notes_are_saved_and_come_back() {
        let (mut first, saved) = saving(PLAN, None);
        press(&mut first, KeyCode::Char('C'));
        type_text(&mut first, "whole plan");
        press(&mut first, KeyCode::Enter);
        press(&mut first, KeyCode::Char('j'));
        press(&mut first, KeyCode::Char('c'));
        type_text(&mut first, "on block 2");
        press(&mut first, KeyCode::Enter);
        let draft = saved.borrow().clone();
        assert!(draft.is_some());
        let (second, _) = saving(PLAN, draft);
        assert_eq!(second.global.as_deref(), Some("whole plan"));
        assert_eq!(second.notes, first.notes);
        assert_eq!(second.toast.as_deref(), Some("2 notes from last time"));
    }

    #[test]
    fn a_note_whose_block_changed_is_dropped_and_sending_clears_the_draft() {
        let (mut first, saved) = saving(PLAN, None);
        // On block 1's first line; ] then goes to block 2, the one rewritten
        // below.
        press(&mut first, KeyCode::Char('c'));
        type_text(&mut first, "keep");
        press(&mut first, KeyCode::Enter);
        press(&mut first, KeyCode::Char(']'));
        assert_eq!(first.focus, Focus::Block(1));
        press(&mut first, KeyCode::Char('x'));
        let draft = saved.borrow().clone();
        let changed = PLAN.replace("- Backfill it", "- Backfill it in batches");
        let (mut second, saved) = saving(&changed, draft);
        assert_eq!(second.notes.len(), 1);
        assert!(
            second
                .toast
                .as_deref()
                .is_some_and(|t| t.contains("1 no longer match")),
            "{:?}",
            second.toast
        );
        press(&mut second, KeyCode::Char('S'));
        press(&mut second, KeyCode::Char('c'));
        assert_eq!(*saved.borrow(), None);
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// A plan of twelve sections, longer than a short screen.
    fn long_app() -> App {
        let source = (1..=12)
            .map(|n| format!("## Step {n}\n\nDo thing {n}."))
            .collect::<Vec<_>>()
            .join("\n\n");
        App::new(Plan {
            subject: "plan.md".into(),
            source,
            watch: None,
            round: None,
            previous: None,
            draft: None,
            save: Box::new(|_| {}),
        })
    }

    /// The row on the top line of the screen, and where the cursor's block starts.
    fn top_and_block_start(app: &App) -> (Row, Row) {
        let Focus::Block(block) = app.focus else {
            panic!("the cursor should be on a block");
        };
        let rows = app.rows();
        let start = Row::Text {
            block,
            row: app.line_of(block, app.row).0,
        };
        (rows[app.scroll], start)
    }

    #[test]
    fn jump_top_puts_the_next_block_on_the_top_line() {
        let mut app = long_app();
        app.jump = Jump::Top;
        draw(&mut app, 90, 8);
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char(']'));
        let (top, start) = top_and_block_start(&app);
        assert_eq!(top, start);
        press(&mut app, KeyCode::Char('['));
        let (top, start) = top_and_block_start(&app);
        assert_eq!(top, start);
    }

    #[test]
    fn scrolloff_keeps_rows_below_the_cursor_but_not_above() {
        let mut app = long_app();
        app.scrolloff = 2;
        draw(&mut app, 90, 10);
        let height = app.view_height;
        for _ in 0..12 {
            press(&mut app, KeyCode::Char('j'));
            let rows = app.rows();
            let Focus::Block(block) = app.focus else {
                panic!("the cursor should be on a block");
            };
            let at = rows
                .iter()
                .position(|row| {
                    *row == Row::Text {
                        block,
                        row: app.row,
                    }
                })
                .unwrap();
            assert!(
                at + 2 < app.scroll + height,
                "cursor {at} too low on {}",
                app.scroll
            );
        }
        // Moving back up scrolls only once the cursor reaches the top line.
        let scroll = app.scroll;
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.scroll, scroll);
    }

    #[test]
    fn jump_nearest_scrolls_the_least() {
        let mut app = long_app();
        draw(&mut app, 90, 8);
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char(']'));
        let (top, start) = top_and_block_start(&app);
        assert_ne!(top, start);
    }

    #[test]
    fn a_rebound_key_acts_and_the_old_one_lets_go() {
        let mut app = app();
        let config: crate::config::Config = toml::from_str("[keys.plan]\nhelp = \"f1\"").unwrap();
        app.keys = config.keys;
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.dialog, Dialog::None);
        press(&mut app, KeyCode::F(1));
        assert_eq!(app.dialog, Dialog::Help);
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn draw(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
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

    fn sent(app: &App) -> &str {
        match &app.outcome {
            Some(Outcome::Sent { text, .. }) => text,
            other => panic!("expected a sent review, got {other:?}"),
        }
    }

    #[test]
    fn headings_follow_the_theme_at_the_same_plan_width() {
        let mut app = app();
        let mut terminal = Terminal::new(TestBackend::new(90, 30)).expect("test terminal");
        let position = find(&draw(&mut app, 90, 30), "Steps");
        press(&mut app, KeyCode::Char('V'));
        let visual = app.visual.expect("started a visual selection");

        for (colors, expected) in crate::scheme::HEADING_COLOR_CASES {
            app.look.set_test_colors(colors);
            terminal.draw(|f| app.draw(f)).expect("draws");
            assert_eq!(terminal.backend().buffer()[position].fg, expected);
            assert_eq!(app.visual, Some(visual));
        }
    }

    #[test]
    fn the_plan_shows_numbered_blocks_and_a_global_row() {
        let mut app = app();
        let screen = draw(&mut app, 90, 30);
        assert!(screen.contains("Review plan · plan.md"), "{screen}");
        assert!(screen.contains("Whole plan"), "{screen}");
        for number in ["  1", "  2", "  3"] {
            assert!(
                screen
                    .lines()
                    .any(|l| l.trim_start().starts_with(number.trim()))
            );
        }
        assert!(screen.contains("Move sessions to tokens."));
        assert!(screen.contains("3 blocks"));
    }

    #[test]
    fn a_comment_on_a_block_is_sent_with_the_verdict() {
        let mut app = app();
        draw(&mut app, 90, 30);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.focus, Focus::Block(1));
        press(&mut app, KeyCode::Char('B'));
        type_text(&mut app, "Use a migration");
        press(&mut app, KeyCode::Enter);
        let screen = draw(&mut app, 90, 30);
        assert!(screen.contains("╰─ comment  Use a migration"), "{screen}");
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('c'));
        let text = sent(&app);
        assert!(
            text.starts_with("# Review of plan.md: changes requested"),
            "{text}"
        );
        assert!(
            text.contains("## 1. Block 2, \"Auth > Steps\" (lines 5-8): comment\n> ## Steps\n"),
            "{text}"
        );
        assert!(text.contains("\nUse a migration\n"), "{text}");
    }

    #[test]
    fn approving_with_notes_and_without() {
        let mut app = app();
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(
            app.outcome,
            Some(Outcome::Sent {
                verdict: Verdict::Approve,
                text: "# Review of plan.md: approved\n\nApproved. Go ahead.\n".into()
            })
        );
        let mut app = super::tests::app();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "Log it");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('a'));
        assert!(matches!(
            app.outcome,
            Some(Outcome::Sent {
                verdict: Verdict::ApproveWithNotes,
                ..
            })
        ));
        assert!(sent(&app).contains("Global: Log it"));
    }

    #[test]
    fn requesting_changes_needs_a_note() {
        let mut app = app();
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('c'));
        assert_eq!(app.outcome, None);
        assert_eq!(app.dialog, Dialog::None);
        assert!(
            app.toast
                .as_deref()
                .is_some_and(|t| t.contains("add a note"))
        );
    }

    #[test]
    fn x_marks_a_block_for_removal_and_again_keeps_it() {
        let mut app = app();
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.focus, Focus::Block(2));
        press(&mut app, KeyCode::Char('x'));
        assert!(app.removed(2));
        press(&mut app, KeyCode::Char('x'));
        assert!(!app.removed(2));
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('c'));
        assert!(
            sent(&app).contains("(lines 10-14): remove"),
            "{}",
            sent(&app)
        );
    }

    #[test]
    fn replace_starts_from_the_block_and_unchanged_text_saves_nothing() {
        let mut app = app();
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(
            app.composer.as_ref().map(|c| c.text.text()).as_deref(),
            Some("# Auth\n\nMove sessions to tokens.")
        );
        press(&mut app, KeyCode::Enter);
        assert!(app.notes.is_empty());
        press(&mut app, KeyCode::Char('r'));
        if let Some(composer) = app.composer.as_mut() {
            composer.text = TextBox::with("# Auth\n\nMove sessions to signed tokens.");
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.notes.len(), 1);
        assert!(matches!(app.notes[0].edit, PlanEdit::Replace(_)));
    }

    #[test]
    fn quitting_with_unsent_notes_asks_first() {
        let mut app = app();
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "hm");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('q'));
        assert_eq!(app.dialog, Dialog::Quit);
        assert_eq!(app.outcome, None);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.dialog, Dialog::None);
        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(app.outcome, Some(Outcome::Closed));
        let mut empty = super::tests::app();
        press(&mut empty, KeyCode::Char('q'));
        assert_eq!(empty.outcome, Some(Outcome::Closed));
    }

    #[test]
    fn notes_are_sent_in_block_order_whatever_order_they_were_written() {
        let mut app = app();
        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "last");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('g'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "first");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('c'));
        let text = sent(&app);
        let first = text.find("first").unwrap_or(usize::MAX);
        let last = text.find("last").unwrap_or(0);
        assert!(first < last, "{text}");
    }

    #[test]
    fn a_later_round_marks_what_changed_and_d_steps_through_it() {
        let previous =
            PLAN.replace("- Backfill it", "- Backfill everything") + "\n---\n\nA gone paragraph.\n";
        let mut app = App::new(Plan {
            subject: "plan.md".into(),
            source: PLAN.into(),
            watch: None,
            round: Some(2),
            previous: Some(previous),
            draft: None,
            save: Box::new(|_| {}),
        });
        assert!(!app.changed(0));
        assert!(app.changed(1));
        assert!(!app.changed(2));
        assert_eq!(app.changed_count(), 1);
        assert_eq!(app.dropped_blocks, 2);
        let screen = draw(&mut app, 90, 30);
        assert!(
            screen.contains("Review plan · plan.md · round 2"),
            "{screen}"
        );
        assert!(
            screen.contains("1 changed · 2 gone · D next change"),
            "{screen}"
        );
        assert!(screen.contains("  2+"), "{screen}");
        press(&mut app, KeyCode::Char('D'));
        assert_eq!(app.focus, Focus::Block(1));
        press(&mut app, KeyCode::Char('D'));
        assert_eq!(app.focus, Focus::Block(1));
    }

    #[test]
    fn d_on_a_first_round_says_there_is_nothing_to_compare() {
        let mut app = app();
        press(&mut app, KeyCode::Char('D'));
        assert!(
            app.toast
                .as_deref()
                .is_some_and(|t| t.contains("first round"))
        );
    }

    #[test]
    fn a_live_plan_preserves_notes_and_waits_for_the_composer() {
        let path = std::env::temp_dir().join(format!("leaf-plan-live-{}.md", std::process::id()));
        std::fs::write(&path, PLAN).unwrap();
        let mut app = app();
        app.watch = Some(Watch::new(path.clone()));
        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('B'));
        type_text(&mut app, "Keep this schema");
        press(&mut app, KeyCode::Enter);
        let noted = app.blocks[2].text.clone();
        press(&mut app, KeyCode::Char('C'));
        type_text(&mut app, "Still writing");
        std::fs::write(&path, format!("# Before\n\nNew section.\n\n{PLAN}")).unwrap();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        assert_eq!(app.blocks.len(), 3);
        assert_eq!(app.composer.as_ref().unwrap().text.text(), "Still writing");
        press(&mut app, KeyCode::Enter);
        app.reload();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        assert_eq!(app.blocks.len(), 4);
        assert_eq!(app.focus, Focus::Block(3));
        assert_eq!(app.global.as_deref(), Some("Still writing"));
        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.blocks[block_of(&app.notes[0].target)].text, noted);
        assert!(
            matches!(&app.notes[0].edit, PlanEdit::Comment(text) if text == "Keep this schema")
        );
        std::fs::write(
            &path,
            format!(
                "# Before\n\nNew section.\n\n{}",
                PLAN.replace("tokens", "accounts")
            ),
        )
        .unwrap();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        assert_eq!(
            app.notes.len(),
            1,
            "rewritten blocks cannot discard saved notes"
        );
        assert_eq!(
            app.blocks[3].text, noted,
            "keep the reviewed snapshot until its notes are resolved"
        );
        press(&mut app, KeyCode::Char('X'));
        std::thread::sleep(WATCH_TICK);
        app.reload();
        assert!(app.blocks[3].text.contains("accounts"));
        std::fs::write(&path, "").unwrap();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        assert_eq!(app.blocks.len(), 4);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn review_fix_live_reorder_persists_moved_note_through_blocked_update() {
        let source = "# A\n\nAlpha.\n\n# B\n\nBeta.\n";
        // Keep this rewrite a different length so the watcher notices it even
        // on filesystems whose modification timestamps have coarse precision.
        let reordered = "# B\n\nBeta.\n\n# A\n\nAlpha.\n\n";
        let ambiguous = "# A\n\nAlpha.\n\n# A\n\nAlpha.\n";
        let path = std::env::temp_dir().join(format!(
            "leaf-plan-review-fix-draft-{}.md",
            std::process::id()
        ));
        std::fs::write(&path, source).unwrap();
        let (mut app, saved) = saving(source, None);
        app.watch = Some(Watch::new(path.clone()));
        press(&mut app, KeyCode::Char('B'));
        type_text(&mut app, "Only this A");
        press(&mut app, KeyCode::Enter);
        std::fs::write(&path, reordered).unwrap();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        assert_eq!(app.source, reordered);
        assert_eq!(block_of(&app.notes[0].target), 1);
        let refreshed: serde_json::Value =
            serde_json::from_str(saved.borrow().as_deref().unwrap()).unwrap();
        std::fs::write(&path, ambiguous).unwrap();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        assert!(app.pending.is_some());
        assert_eq!(app.source, reordered);
        assert_eq!(block_of(&app.notes[0].target), 1);
        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(app.outcome, Some(Outcome::Closed));
        let (reopened, _) = saving(ambiguous, saved.borrow().clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(reopened.notes.len(), 1);
        assert_eq!(
            reopened.notes[0].edit,
            PlanEdit::Comment("Only this A".into())
        );
        assert_eq!(
            (
                refreshed["notes"][0]["index"].as_u64(),
                block_of(&reopened.notes[0].target)
            ),
            (Some(1), 1),
            "the refreshed draft and reopened note must retain the moved A's index"
        );
    }

    #[test]
    fn review_fix_live_restore_preserves_existing_toast() {
        let path = std::env::temp_dir().join(format!(
            "leaf-plan-review-fix-toast-{}.md",
            std::process::id()
        ));
        std::fs::write(&path, PLAN).unwrap();
        let (mut app, _) = saving(PLAN, None);
        app.watch = Some(Watch::new(path.clone()));
        press(&mut app, KeyCode::Char('B'));
        type_text(&mut app, "Keep this note");
        press(&mut app, KeyCode::Enter);
        let toast = app.toast.clone();
        assert!(toast.is_some());
        std::fs::write(&path, format!("# Before\n\nNew section.\n\n{PLAN}")).unwrap();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::fs::remove_file(path).unwrap();
        assert_eq!(app.blocks.len(), 4);
        assert_eq!(app.notes.len(), 1);
        assert_eq!(block_of(&app.notes[0].target), 1);
        assert_eq!(
            app.notes[0].edit,
            PlanEdit::Comment("Keep this note".into())
        );
        assert_eq!(app.toast, toast);
    }

    #[test]
    fn review_fix_live_restore_does_not_create_startup_toast() {
        let path = std::env::temp_dir().join(format!(
            "leaf-plan-review-fix-no-toast-{}.md",
            std::process::id()
        ));
        std::fs::write(&path, PLAN).unwrap();
        let (mut app, _) = saving(PLAN, None);
        app.watch = Some(Watch::new(path.clone()));
        press(&mut app, KeyCode::Char('B'));
        type_text(&mut app, "Keep this note");
        press(&mut app, KeyCode::Enter);
        app.toast = None;
        std::fs::write(&path, format!("# Before\n\nNew section.\n\n{PLAN}")).unwrap();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::fs::remove_file(path).unwrap();
        assert_eq!(app.blocks.len(), 4);
        assert_eq!(app.notes.len(), 1);
        assert_eq!(block_of(&app.notes[0].target), 1);
        assert_eq!(
            app.notes[0].edit,
            PlanEdit::Comment("Keep this note".into())
        );
        assert_eq!(app.toast, None);
    }

    #[test]
    fn a_rewritten_duplicate_cannot_take_another_blocks_notes() {
        let source = "# Plan\n\nIntro.\n\n## Same\n\nDo it.\n\n## Same\n\nDo it.\n";
        let path =
            std::env::temp_dir().join(format!("leaf-plan-duplicate-{}.md", std::process::id()));
        std::fs::write(&path, source).unwrap();
        let (mut app, _) = saving(source, None);
        app.watch = Some(Watch::new(path.clone()));
        app.focus = Focus::Block(1);
        press(&mut app, KeyCode::Char('B'));
        type_text(&mut app, "Only this occurrence");
        press(&mut app, KeyCode::Enter);
        std::fs::write(&path, source.replacen("Do it.", "Changed.", 1)).unwrap();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        std::thread::sleep(WATCH_TICK);
        app.reload();
        assert!(app.blocks[1].text.contains("Do it."));
        assert_eq!(block_of(&app.notes[0].target), 1);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn j_and_k_stop_at_the_ends() {
        let mut app = app();
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.focus, Focus::Global);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.focus, Focus::Global);
        for _ in 0..20 {
            press(&mut app, KeyCode::Char('j'));
        }
        assert_eq!(app.focus, Focus::Block(2));
        let last = app.row;
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.row, last);
    }

    #[test]
    fn dragging_a_passage_copies_it_to_the_clipboard() {
        let mut app = app();
        let screen = draw(&mut app, 90, 30);
        let (x, y) = find(&screen, "sessions");
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 7, y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 7, y);
        assert_eq!(app.copy.as_deref(), Some("sessions"));
        assert!(
            app.toast
                .as_deref()
                .is_some_and(|toast| toast.starts_with("copied")),
            "{:?}",
            app.toast
        );
    }

    #[test]
    fn a_bare_click_does_not_copy_to_the_clipboard() {
        let mut app = app();
        let screen = draw(&mut app, 90, 30);
        let (x, y) = find(&screen, "sessions");
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.copy, None);
        assert_eq!(app.selection, None);
    }

    #[test]
    fn dragging_across_blocks_copies_all_selected_paragraphs_and_guards_notes() {
        let mut app = app();
        let screen = draw(&mut app, 90, 30);
        let (x1, y1) = find(&screen, "sessions");
        let (x2, y2) = find(&screen, "tokens table");
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x1, y1);
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            x2 + 5,
            y2,
        );
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x2 + 5, y2);
        let copied = app.copy.as_deref().expect("copied across blocks");
        assert!(copied.starts_with("sessions to tokens."), "{copied:?}");
        assert!(copied.contains("\n\n"), "{copied:?}");
        assert!(copied.ends_with("tokens"), "{copied:?}");
        assert!(
            app.toast
                .as_deref()
                .is_some_and(|toast| toast.starts_with("copied")),
            "{:?}",
            app.toast
        );
        // Notes attach to one block, so `c` tells the person rather than
        // dropping the selection or attaching to the wrong block.
        press(&mut app, KeyCode::Char('c'));
        assert!(app.composer.is_none());
        assert!(
            app.toast
                .as_deref()
                .is_some_and(|toast| toast.contains("one block")),
            "{:?}",
            app.toast
        );
    }

    #[test]
    fn dragging_onto_a_gap_extends_to_the_text_boundary_in_the_drag_direction() {
        let mut app = app();
        let screen = draw(&mut app, 90, 30);
        let (x, y) = find(&screen, "Steps");
        let gap_y = app
            .shown
            .iter()
            .find_map(|&(row_y, row)| (row_y > y && row == Row::Gap).then_some(row_y))
            .expect("gap below the second block");
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x, gap_y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, gap_y);
        let copied = app.copy.as_deref().expect("copied through list");
        assert!(
            copied.contains("Backfill it"),
            "gap drag omitted the lines above the gap: {copied:?}"
        );
    }

    #[test]
    fn a_release_without_an_active_drag_does_not_copy_a_retained_selection() {
        let mut app = app();
        let screen = draw(&mut app, 90, 30);
        let (x, y) = find(&screen, "sessions");
        press(&mut app, KeyCode::Char('V'));
        assert!(app.selection.is_some());
        // Help ignores the press, then closes before the release.
        press(&mut app, KeyCode::Char('?'));
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        press(&mut app, KeyCode::Esc);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.copy, None);
    }

    #[test]
    fn edge_drag_scrolls_past_a_tall_final_paragraph_and_uses_updated_rows() {
        let long = (0..18)
            .map(|n| format!("word{n:02} filler text"))
            .collect::<Vec<_>>()
            .join(" ");
        let source = format!("# Tail\n\n{long} FINALMARKER.\n");
        let mut app = App::new(Plan {
            subject: "tall.md".into(),
            source,
            watch: None,
            round: None,
            previous: None,
            draft: None,
            save: Box::new(|_| {}),
        });
        let screen = draw(&mut app, 50, 10);
        let (x, y) = find(&screen, "word00");
        let below_body = app.body_y + app.view_height as u16;
        let before_scroll = app.scroll;
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            49,
            below_body,
        );
        assert!(app.scroll > before_scroll, "edge drag scrolled down");
        let after_first_step = app.scroll;
        let revealed_text = app
            .selection
            .map(|s| app.selected_text(s))
            .unwrap_or_default();
        // Drawing does not snap `scroll` back to the start of the tall paragraph.
        let drawn = draw(&mut app, 50, 10);
        assert_eq!(
            app.scroll, after_first_step,
            "draw's follow() must not undo edge-drag scrolling"
        );
        let bottom_row_text = drawn.lines().nth(usize::from(below_body - 1)).unwrap_or("");
        let last_word = bottom_row_text.split_whitespace().last().unwrap_or("");
        assert!(
            revealed_text.contains(last_word),
            "post-scroll endpoint {revealed_text:?} should include newly revealed {last_word:?}"
        );
        // Holding at the edge continues scrolling on timer ticks without new Drag events.
        for _ in 0..30 {
            app.tick_edge_drag();
            draw(&mut app, 50, 10);
        }
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            49,
            below_body,
        );
        assert_eq!(app.drag_edge, None);
        let copied = app.copy.as_deref().expect("copied tall paragraph");
        assert!(
            copied.contains("FINALMARKER"),
            "edge drag should reach the end of the tall paragraph: {copied:?}"
        );
        // Widening the pane after an edge drag clamps `scroll` so the body stays visible.
        let wide = draw(&mut app, 120, 30);
        assert!(
            wide.contains("FINALMARKER"),
            "widening after an edge drag left the viewport past the end:\n{wide}"
        );
        // Opening a modal mid-edge-drag stops timer-driven scrolling behind it.
        let narrow = draw(&mut app, 50, 10);
        let (x, y) = find(&narrow, "word00");
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            49,
            below_body,
        );
        let scroll_before_help = app.scroll;
        let selection_before_help = app.selection;
        press(&mut app, KeyCode::Char('?'));
        assert!(!app.active_edge_drag());
        app.tick_edge_drag();
        assert_eq!(app.scroll, scroll_before_help);
        assert_eq!(app.selection, selection_before_help);
        assert_eq!(app.drag, None);
        assert_eq!(app.drag_edge, None);
    }
}
