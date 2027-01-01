//! Lays markdown out into rows of styled text for a given column width.
//!
//! Every piece of readable text is also appended to the page's plain text,
//! and each drawn segment records where its characters sit in it. Selection
//! and highlights work in those offsets, so they survive a change of width.

use std::ops::Range;
use std::sync::LazyLock;

use pulldown_cmark::{
    BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd,
};
use ratatui::style::{Color, Modifier, Style};
use regex::Regex;
use unicode_width::UnicodeWidthChar;

use crate::diffblock::DiffBlock;
use crate::difftint::Palette;
use crate::scheme::Colors;
use crate::syntax;
use crate::{font, math};

/// Rows held for a remote image whose size isn't known yet.
const REMOTE_IMAGE_ROWS: u16 = 12;

pub const DIM: Color = Color::Indexed(8);
pub const CODE: Color = Color::Indexed(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkdownColors {
    headings: [Color; 3],
    link: Option<Color>,
    diff: Palette,
    /// The colors it was made from, for what draws pictures of its own: diagrams.
    base: Colors,
}

impl MarkdownColors {
    /// The colors of the page it lays out, as the theme gave them.
    pub fn base(&self) -> Colors {
        self.base
    }

    pub fn uniform(colors: Colors) -> Self {
        Self {
            headings: [colors.heading_color(); 3],
            link: None,
            diff: Palette::of(colors),
            base: colors,
        }
    }

    pub fn colorful(colors: Colors) -> Self {
        Self {
            headings: [
                colors.readable(|t| t.magenta, Color::Magenta, Color::LightMagenta),
                colors.heading_color(),
                colors.readable(|t| t.green, Color::Green, Color::LightGreen),
            ],
            link: Some(if colors.light {
                Color::Cyan
            } else {
                Color::LightCyan
            }),
            diff: Palette::of(colors),
            base: colors,
        }
    }
}

/// A block of centered lines, as PDF pages mark title pages and captions.
static CENTERED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)^<div align="center">\n(.*?)\n</div>\s*$"#).expect("pattern is valid")
});
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(#{1,6}) (.+)$").expect("pattern is valid"));
static HTML_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"</?[A-Za-z][^>]*>").expect("pattern is valid"));
static LINE_BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^<br\s*/?>$").expect("pattern is valid"));
static HTML_IMAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^<img\b").expect("pattern is valid"));

/// The markdown leaf reads: CommonMark with GitHub's extensions (tables,
/// task lists, strikethrough, footnotes, alerts), definition lists and math.
pub const MARKDOWN: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_GFM)
    .union(Options::ENABLE_DEFINITION_LIST)
    .union(Options::ENABLE_MATH);

/// A run of same-styled text at column `x`. `offset` is where its first
/// character sits in the page text; decorations (list markers, borders,
/// large heading letters) have none and can't be selected.
#[derive(Debug, Clone, PartialEq)]
pub struct Seg {
    pub x: u16,
    pub text: String,
    pub style: Style,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row {
    pub segs: Vec<Seg>,
}

/// Space held for an image: `rows` rows from row `top`, `cols` wide at column `x`.
#[derive(Debug, Clone, PartialEq)]
pub struct Figure {
    pub href: String,
    pub link: Option<Link>,
    pub top: usize,
    pub x: u16,
    pub cols: u16,
    pub rows: u16,
}

/// Where a link in the text points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// A markdown link's destination, as written: a URL, a path or an `#anchor`.
    Url(String),
    /// A wikilink's target, such as `note` in `[[note|label]]` or `![[note]]`.
    Note(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    pub index: usize,
    pub level: u8,
    pub title: String,
    pub row: usize,
}

/// A decorative heading omitted from selectable text.
#[derive(Debug)]
pub(crate) struct BigHeading {
    pub text_offset: usize,
    pub text_len: usize,
    pub rows: std::ops::Range<usize>,
}

/// A page laid out at one width.
#[derive(Debug, Default)]
pub struct Laid {
    pub rows: Vec<Row>,
    /// Proportional text on a row. Its segments still carry logical offsets
    /// so the reader's anchors and search work the same in both layouts.
    pub font_rows: std::collections::HashMap<usize, crate::readertext::Line>,
    font_cell_width: u16,
    pub figures: Vec<Figure>,
    /// The page's readable text: each block's text followed by a newline.
    pub text: Vec<char>,
    /// Each link's span of the page text, in order.
    pub links: Vec<(std::ops::Range<usize>, Link)>,
    /// Hidden URL suffixes, in page text order.
    pub hidden_link_urls: Vec<std::ops::Range<usize>>,
    /// Numbered in the order they are drawn.
    pub headings: Vec<Heading>,
    pub(crate) markdown_headings: Vec<(Range<usize>, usize)>,
    pub(crate) big_headings: Vec<BigHeading>,
    /// The start of each rendered block in page text and in Markdown bytes.
    pub(crate) markdown_blocks: Vec<(usize, usize)>,
}

impl Laid {
    /// The link drawn at character `offset` of the page text.
    pub fn link_at(&self, offset: usize) -> Option<&Link> {
        self.links
            .iter()
            .find(|(span, _)| span.contains(&offset))
            .map(|(_, link)| link)
    }

    pub fn heading(&self, index: usize) -> Option<&Heading> {
        self.headings.iter().find(|heading| heading.index == index)
    }

    /// The row and column character `offset` of the page text is drawn at.
    /// An offset that isn't drawn (a block's closing newline) takes the next
    /// character drawn, or the end of the last; a page with no text puts it at the top left.
    pub fn locate(&self, offset: usize) -> (usize, u16) {
        let mut end = (0, 0);
        for (r, row) in self.rows.iter().enumerate() {
            for seg in &row.segs {
                let Some(start) = seg.offset else { continue };
                let mut x = seg.x;
                for (n, c) in seg.text.chars().enumerate() {
                    if start + n >= offset {
                        let x = self
                            .font_rows
                            .get(&r)
                            .and_then(|line| line.column_at(start + n, self.font_cell_width))
                            .unwrap_or(x);
                        return (r, x);
                    }
                    x += char_width(c);
                }
                end = (r, x);
            }
        }
        end
    }
}

/// Rough pixels per terminal column, so small images aren't blown up to full width.
const PIXELS_PER_COLUMN: u32 = 8;

/// A page image this many pixels wide fills the column; a narrower one (a
/// spreadsheet of a few columns) takes its share, so every page keeps one
/// scale and widening the column zooms them all alike.
pub const PAGE_PIXELS: u32 = 1600;

/// Terminal cell size for an image, given the column budget, the image's
/// pixel size, a cell's pixel size (for its shape) and the tallest a figure
/// may get.
pub fn image_cells(
    max_cols: u16,
    size: ImageSize,
    cell: (u16, u16),
    max_image_rows: u16,
) -> (u16, u16) {
    let (width, height) = (size.pixels.0.max(1), size.pixels.1.max(1));
    let (cell_w, cell_h) = (cell.0.max(1) as u32, cell.1.max(1) as u32);
    let max_cols = max_cols.max(1);
    let max_rows = max_image_rows.max(1);
    let (cols, tallest) = match size.kind {
        ImageKind::Figure => (
            (width.div_ceil(PIXELS_PER_COLUMN) as u16).clamp(1, max_cols),
            max_rows,
        ),
        ImageKind::Page => (
            ((max_cols as u32 * width.min(PAGE_PIXELS)).div_ceil(PAGE_PIXELS) as u16)
                .clamp(1, max_cols),
            u16::MAX,
        ),
        ImageKind::Zoomed(cols) => (cols, u16::MAX),
    };
    let rows =
        ((cols as f32 * cell_w as f32 * height as f32 / width as f32 / cell_h as f32).round()
            as u16)
            .clamp(1, tallest);
    (cols, rows)
}

// ---------------------------------------------------------------------------
// Markdown into a small tree.

#[derive(Debug, Clone)]
struct Run {
    text: String,
    style: Style,
    /// The link this text belongs to.
    link: Option<Link>,
    link_suffix: LinkSuffix,
    math: Option<String>,
}

type Inlines = Vec<Run>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkSuffix {
    None,
    AfterText,
    AfterImage,
}

#[derive(Debug, Clone)]
struct Image {
    href: String,
    link: Option<Link>,
}

#[derive(Debug, Clone, Default)]
struct ListItem {
    start: Option<usize>,
    blocks: Vec<Node>,
}

#[derive(Debug, Clone)]
enum Node {
    Paragraph(Inlines),
    Heading(u8, Inlines, Option<Range<usize>>),
    /// A block quote, or a GitHub alert (`> [!NOTE]`) when it has a kind.
    Quote(Option<BlockQuoteKind>, Vec<Node>),
    Code {
        lang: Option<String>,
        /// The language of the code in a `diff` block, when its fence names
        /// one, as ```` ```diff rust ```` does.
        diff_of: Option<String>,
        text: String,
        /// The first line's number, for a block that shows line numbers
        /// in a gutter instead of a rule (a whole file, see `text`).
        first_line: Option<usize>,
    },
    List {
        start: Option<u64>,
        items: Vec<ListItem>,
        tight: bool,
    },
    Table {
        head: Vec<Inlines>,
        rows: Vec<Vec<Inlines>>,
    },
    Figures(Vec<Image>),
    DisplayMath(Run),
    Centered(String),
    Footnote(String, Vec<Node>),
    /// Terms (bold paragraphs) and their definitions.
    Definitions(Vec<Node>),
    Definition(Vec<Node>),
    Rule,
}

/// Images in a paragraph of nothing else (but whitespace) show as figures.
const IMAGE_MARK: char = '\u{FFFC}';

struct Builder {
    /// Open containers, innermost last; each collects the blocks inside it.
    stack: Vec<Frame>,
    /// Inline styles in force.
    styles: Vec<Style>,
    inlines: Inlines,
    images: Vec<Image>,
    /// Open links and wikilink embeds, innermost last.
    links: Vec<Link>,
    code: Option<Fence>,
    html: Option<String>,
    table: Option<TableParts>,
    /// Whether HTML blocks are converted to markdown and read; off while reading a converted block.
    read_html: bool,
    in_heading: bool,
    event_start: usize,
    inline_start: Option<usize>,
    root_offsets: Vec<usize>,
}

/// A table being read: its head, the rows so far, and the cells of the row in progress.
#[derive(Default)]
struct TableParts {
    head: Vec<Inlines>,
    rows: Vec<Vec<Inlines>>,
    row: Vec<Inlines>,
}

enum Frame {
    Root(Vec<Node>),
    Quote(Option<BlockQuoteKind>, Vec<Node>),
    List {
        start: Option<u64>,
        items: Vec<ListItem>,
        tight: bool,
    },
    Item(ListItem),
    Footnote(String, Vec<Node>),
    Definitions(Vec<Node>),
    Definition(Vec<Node>),
}

impl Frame {
    fn blocks(&mut self) -> &mut Vec<Node> {
        match self {
            Frame::Root(b)
            | Frame::Quote(_, b)
            | Frame::Footnote(_, b)
            | Frame::Definitions(b)
            | Frame::Definition(b) => b,
            Frame::Item(item) => &mut item.blocks,
            Frame::List { items, .. } => {
                if items.is_empty() {
                    items.push(ListItem::default());
                }
                &mut items.last_mut().expect("an item exists").blocks
            }
        }
    }
}

impl Builder {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn push_style(&mut self, f: impl FnOnce(Style) -> Style) {
        self.styles.push(f(self.style()));
    }

    fn text(&mut self, text: &str) {
        self.inline_start.get_or_insert(self.event_start);
        let style = self.style();
        let link = self.links.last();
        match self.inlines.last_mut() {
            Some(run)
                if run.style == style
                    && run.link.as_ref() == link
                    && run.link_suffix == LinkSuffix::None
                    && run.math.is_none() =>
            {
                run.text.push_str(text);
            }
            _ => {
                if self.inlines.is_empty() {
                    self.inlines.reserve_exact(1);
                }
                self.inlines.push(Run {
                    text: text.to_owned(),
                    style,
                    link: link.cloned(),
                    link_suffix: LinkSuffix::None,
                    math: None,
                });
            }
        }
    }

    fn math(&mut self, source: String, tex: &str, display: bool) {
        let run = Run {
            text: source,
            style: self.style().fg(CODE),
            link: self.links.last().cloned(),
            link_suffix: LinkSuffix::None,
            math: Some(math::href(tex, display)),
        };
        if display && self.table.is_none() && !self.in_heading && self.links.is_empty() {
            self.flush_paragraph();
            self.emit(Node::DisplayMath(run));
        } else {
            self.inline_start.get_or_insert(self.event_start);
            self.inlines.push(run);
        }
    }

    fn emit(&mut self, node: Node) {
        self.emit_at(node, self.event_start);
    }

    fn emit_at(&mut self, node: Node, start: usize) {
        if self.stack.len() == 1 {
            self.root_offsets.push(start);
        }
        if let Some(frame) = self.stack.last_mut() {
            frame.blocks().push(node);
        }
    }

    fn image(&mut self, href: String, link: Option<Link>) {
        self.images.push(Image {
            href,
            link: link.or_else(|| self.links.last().cloned()),
        });
        self.text(&IMAGE_MARK.to_string());
    }

    /// Ends the inline text gathered so far as a paragraph (or figures).
    fn flush_paragraph(&mut self) {
        let start = self.inline_start.take().unwrap_or(self.event_start);
        let inlines = std::mem::take(&mut self.inlines);
        let images = std::mem::take(&mut self.images);
        let only_images = !images.is_empty()
            && inlines.iter().all(|run| {
                run.link_suffix == LinkSuffix::AfterImage
                    || run
                        .text
                        .chars()
                        .all(|c| c == IMAGE_MARK || c.is_whitespace())
            });
        if only_images {
            self.emit_at(Node::Figures(images), start);
        } else if inlines.iter().any(|r| !r.text.trim().is_empty()) {
            let inlines = if images.is_empty() {
                inlines
            } else {
                inlines
                    .into_iter()
                    .map(|r| Run {
                        text: r.text.replace(IMAGE_MARK, ""),
                        ..r
                    })
                    .collect()
            };
            self.emit_at(Node::Paragraph(inlines), start);
        }
    }
}

/// An open code block: what its fence asks for, and its text so far.
#[derive(Default)]
struct Fence {
    lang: Option<String>,
    diff_of: Option<String>,
    first_line: Option<usize>,
    text: String,
}

impl Fence {
    fn open(info: &str) -> Self {
        Fence {
            lang: fence_lang(info),
            diff_of: fence_diff_of(info),
            first_line: fence_first_line(info),
            text: String::new(),
        }
    }
}

/// The fence's language, when it names one. An unknown name is kept so a
/// guess doesn't replace it. PDF and EPUB fences have no language.
fn fence_lang(info: &str) -> Option<String> {
    let name = info
        .split(|c: char| c.is_whitespace() || c == ',')
        .find(|part| !part.is_empty() && !part.starts_with("line="))?;
    Some(name.to_owned())
}

/// The language of the code in a diff: `rust` in ```` ```diff rust ````.
fn fence_diff_of(info: &str) -> Option<String> {
    let mut words = info.split_whitespace();
    (words.next()? == "diff")
        .then(|| words.next().map(str::to_owned))
        .flatten()
}

/// The first line number a fence asks for with `line=N`, as in
/// ```` ```rust line=1001 ````. Such a block shows numbers in a gutter.
fn fence_first_line(info: &str) -> Option<usize> {
    info.split_whitespace()
        .find_map(|part| part.strip_prefix("line="))
        .and_then(|n| n.parse().ok())
}

pub(crate) fn code_style(kind: syntax::Kind) -> Style {
    match kind {
        syntax::Kind::Plain => Style::default(),
        syntax::Kind::Comment => Style::default().fg(DIM).add_modifier(Modifier::ITALIC),
        syntax::Kind::Keyword => Style::default()
            .fg(Color::Indexed(5))
            .add_modifier(Modifier::BOLD),
        syntax::Kind::String | syntax::Kind::Added => Style::default().fg(Color::Indexed(2)),
        syntax::Kind::Number | syntax::Kind::Type | syntax::Kind::Attribute => {
            Style::default().fg(Color::Indexed(6))
        }
        syntax::Kind::Special => Style::default()
            .fg(Color::Indexed(6))
            .add_modifier(Modifier::ITALIC),
        syntax::Kind::Function => Style::default().fg(Color::Indexed(4)),
        syntax::Kind::Constant => Style::default().fg(Color::Indexed(3)),
        syntax::Kind::Tag => Style::default().fg(Color::Indexed(5)),
        syntax::Kind::Punct => Style::default().fg(DIM),
        syntax::Kind::Removed => Style::default().fg(Color::Indexed(1)),
    }
}

fn parse(
    markdown: &str,
    read_html: bool,
    link_urls: LinkUrls,
) -> impl Iterator<Item = Node> + use<> {
    parse_with_offsets(markdown, read_html, link_urls).map(|(node, _)| node)
}

fn parse_with_offsets(
    markdown: &str,
    read_html: bool,
    link_urls: LinkUrls,
) -> impl Iterator<Item = (Node, usize)> + use<> {
    let mut b = Builder {
        stack: vec![Frame::Root(Vec::new())],
        styles: Vec::new(),
        inlines: Vec::new(),
        images: Vec::new(),
        links: Vec::new(),
        code: None,
        html: None,
        table: None,
        read_html,
        in_heading: false,
        event_start: 0,
        inline_start: None,
        root_offsets: Vec::new(),
    };
    let mut image_depth = 0usize;
    let mut image_kinds = Vec::new();
    // Keep wikilink embeds out of the image loader, which uses MARKDOWN.
    let mut events = Parser::new_ext(markdown, MARKDOWN.union(Options::ENABLE_WIKILINKS))
        .into_offset_iter()
        .peekable();
    while let Some((event, span)) = events.next() {
        b.event_start = span.start;
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    b.flush_paragraph();
                    b.inline_start = Some(span.start);
                }
                Tag::Heading { .. } => {
                    b.flush_paragraph();
                    b.in_heading = true;
                }
                Tag::BlockQuote(kind) => {
                    b.flush_paragraph();
                    b.stack.push(Frame::Quote(kind, Vec::new()));
                }
                Tag::FootnoteDefinition(label) => {
                    b.flush_paragraph();
                    b.stack.push(Frame::Footnote(label.to_string(), Vec::new()));
                }
                Tag::DefinitionList => {
                    b.flush_paragraph();
                    b.stack.push(Frame::Definitions(Vec::new()));
                }
                Tag::DefinitionListTitle => b.flush_paragraph(),
                Tag::DefinitionListDefinition => {
                    b.flush_paragraph();
                    b.stack.push(Frame::Definition(Vec::new()));
                }
                Tag::CodeBlock(kind) => {
                    b.flush_paragraph();
                    b.code = Some(match kind {
                        CodeBlockKind::Fenced(info) => Fence::open(&info),
                        CodeBlockKind::Indented => Fence::default(),
                    });
                }
                Tag::HtmlBlock => {
                    b.flush_paragraph();
                    b.html = Some(String::new());
                }
                Tag::List(start) => {
                    b.flush_paragraph();
                    b.stack.push(Frame::List {
                        start,
                        items: Vec::new(),
                        tight: true,
                    });
                }
                Tag::Item => {
                    b.flush_paragraph();
                    b.stack.push(Frame::Item(ListItem {
                        // Converted HTML does not have list offsets in the original Markdown.
                        start: read_html.then_some(span.start),
                        blocks: Vec::new(),
                    }));
                }
                Tag::Table(_) => {
                    b.flush_paragraph();
                    b.table = Some(TableParts::default());
                }
                Tag::TableHead | Tag::TableRow => {}
                Tag::TableCell => {
                    b.inlines.clear();
                    b.inline_start = None;
                }
                Tag::Emphasis => b.push_style(|s| s.add_modifier(Modifier::ITALIC)),
                Tag::Strong => b.push_style(|s| s.add_modifier(Modifier::BOLD)),
                Tag::Strikethrough => {
                    b.push_style(|s| s.add_modifier(Modifier::DIM | Modifier::CROSSED_OUT))
                }
                Tag::Link {
                    link_type,
                    dest_url,
                    ..
                } => {
                    b.links.push(match link_type {
                        LinkType::WikiLink { .. } => Link::Note(dest_url.to_string()),
                        _ => Link::Url(dest_url.to_string()),
                    });
                    b.push_style(|s| s.add_modifier(Modifier::UNDERLINED));
                }
                Tag::Image {
                    link_type,
                    dest_url,
                    ..
                } => {
                    image_kinds.push(link_type);
                    if matches!(link_type, LinkType::WikiLink { .. }) {
                        b.links.push(Link::Note(dest_url.to_string()));
                        b.push_style(|s| s.add_modifier(Modifier::UNDERLINED));
                    } else {
                        image_depth += 1;
                        b.image(dest_url.to_string(), None);
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    // In a loose list, items hold paragraphs.
                    if let Some(Frame::Item(_)) = b.stack.last()
                        && let Some(Frame::List { tight, .. }) = b.stack.iter_mut().rev().nth(1)
                    {
                        *tight = false;
                    }
                    b.flush_paragraph();
                }
                TagEnd::Heading(level) => {
                    b.in_heading = false;
                    let depth = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        HeadingLevel::H4 => 4,
                        HeadingLevel::H5 => 5,
                        HeadingLevel::H6 => 6,
                    };
                    let inlines = std::mem::take(&mut b.inlines);
                    b.inline_start = None;
                    b.images.clear();
                    b.emit(Node::Heading(depth, inlines, read_html.then_some(span)));
                }
                TagEnd::BlockQuote(_) => {
                    b.flush_paragraph();
                    if let Some(Frame::Quote(kind, blocks)) = b.stack.pop() {
                        b.emit(Node::Quote(kind, blocks));
                    }
                }
                TagEnd::FootnoteDefinition => {
                    b.flush_paragraph();
                    if let Some(Frame::Footnote(label, blocks)) = b.stack.pop() {
                        b.emit(Node::Footnote(label, blocks));
                    }
                }
                TagEnd::DefinitionList => {
                    b.flush_paragraph();
                    if let Some(Frame::Definitions(blocks)) = b.stack.pop() {
                        b.emit(Node::Definitions(blocks));
                    }
                }
                TagEnd::DefinitionListTitle => {
                    for run in &mut b.inlines {
                        run.style = run.style.add_modifier(Modifier::BOLD);
                    }
                    b.flush_paragraph();
                }
                TagEnd::DefinitionListDefinition => {
                    b.flush_paragraph();
                    if let Some(Frame::Definition(blocks)) = b.stack.pop() {
                        b.emit(Node::Definition(blocks));
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some(Fence {
                        lang,
                        diff_of,
                        first_line,
                        mut text,
                    }) = b.code.take()
                    {
                        if text.ends_with('\n') {
                            text.pop();
                        }
                        if text.contains('\t') {
                            text = text.replace('\t', "    ");
                        }
                        b.emit(Node::Code {
                            lang,
                            diff_of,
                            text,
                            first_line,
                        });
                    }
                }
                TagEnd::HtmlBlock => {
                    let Some(html) = b.html.take() else { continue };
                    match CENTERED.captures(&html).and_then(|c| c.get(1)) {
                        Some(inner) if !HTML_TAG.is_match(inner.as_str()) => {
                            b.emit(Node::Centered(inner.as_str().to_owned()))
                        }
                        // Other HTML (a README's centered logo, <details>) is read as the markdown it stands for.
                        _ if b.read_html => {
                            for node in htmd::convert(&html)
                                .map(|md| parse(&md, false, link_urls).collect::<Vec<_>>())
                                .unwrap_or_default()
                            {
                                b.emit(node);
                            }
                        }
                        _ => {}
                    }
                }
                TagEnd::List(_) => {
                    b.flush_paragraph();
                    if let Some(Frame::List {
                        start,
                        items,
                        tight,
                    }) = b.stack.pop()
                    {
                        b.emit(Node::List {
                            start,
                            items,
                            tight,
                        });
                    }
                }
                TagEnd::Item => {
                    b.flush_paragraph();
                    if let Some(Frame::Item(blocks)) = b.stack.pop()
                        && let Some(Frame::List { items, .. }) = b.stack.last_mut()
                    {
                        items.push(blocks);
                    }
                }
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut b.inlines);
                    b.inline_start = None;
                    if let Some(table) = b.table.as_mut() {
                        table.row.push(cell);
                    }
                }
                TagEnd::TableHead => {
                    if let Some(table) = b.table.as_mut() {
                        table.head = std::mem::take(&mut table.row);
                    }
                }
                TagEnd::TableRow => {
                    if let Some(table) = b.table.as_mut() {
                        table.rows.push(std::mem::take(&mut table.row));
                    }
                }
                TagEnd::Table => {
                    if let Some(TableParts { head, rows, .. }) = b.table.take() {
                        b.emit(Node::Table { head, rows });
                    }
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                    b.styles.pop();
                }
                TagEnd::Link => {
                    b.styles.pop();
                    // The URL shown after the label is part of the link, so it's clickable too.
                    let last = b.inlines.last();
                    let label = last.map_or("", |run| run.text.as_str());
                    if let Some(Link::Url(url)) = b.links.last()
                        && !url.starts_with('#')
                        && !label.ends_with(url)
                    {
                        let label_runs = b.inlines.iter().rev().take_while(|run| {
                            run.link.as_ref() == b.links.last()
                                && run.link_suffix == LinkSuffix::None
                        });
                        let mut suffix = LinkSuffix::None;
                        for run in label_runs {
                            if run
                                .text
                                .chars()
                                .any(|c| !c.is_whitespace() && c != IMAGE_MARK)
                            {
                                suffix = LinkSuffix::AfterText;
                                break;
                            }
                            if run.text.contains(IMAGE_MARK) {
                                suffix = LinkSuffix::AfterImage;
                            }
                        }
                        if link_urls != LinkUrls::LabelsOnly || suffix != LinkSuffix::AfterText {
                            b.inlines.push(Run {
                                text: format!(" ({url})"),
                                style: b.style().fg(DIM).remove_modifier(Modifier::UNDERLINED),
                                link: Some(Link::Url(url.clone())),
                                link_suffix: suffix,
                                math: None,
                            });
                        }
                    }
                    b.links.pop();
                }
                TagEnd::Image => match image_kinds.pop() {
                    Some(LinkType::WikiLink { .. }) => {
                        b.styles.pop();
                        b.links.pop();
                    }
                    _ => image_depth = image_depth.saturating_sub(1),
                },
                _ => {}
            },
            Event::Text(text) => {
                if let Some(code) = b.code.as_mut() {
                    code.text.push_str(&text);
                } else if image_depth == 0 {
                    b.text(&text);
                }
            }
            Event::Code(code) => {
                b.push_style(|s| s.fg(CODE));
                b.text(&code);
                b.styles.pop();
            }
            Event::Html(html) => {
                if let Some(block) = b.html.as_mut() {
                    block.push_str(&html);
                }
            }
            Event::InlineHtml(html) => {
                if LINE_BREAK.is_match(&html) {
                    b.text("\n");
                } else if b.read_html && image_depth == 0 {
                    // CommonMark emits each tag in <a><img></a> separately.
                    // Convert them together so the image keeps its link.
                    let mut html = html.into_string();
                    let mut has_image = HTML_IMAGE.is_match(&html);
                    while matches!(events.peek(), Some((Event::InlineHtml(tag), _)) if !LINE_BREAK.is_match(tag))
                    {
                        let Some((Event::InlineHtml(tag), _)) = events.next() else {
                            break;
                        };
                        has_image |= HTML_IMAGE.is_match(&tag);
                        html.push_str(&tag);
                    }
                    if has_image && let Ok(markdown) = htmd::convert(&html) {
                        for node in parse(&markdown, false, link_urls) {
                            if let Node::Figures(images) = node {
                                for image in images {
                                    b.image(image.href, image.link);
                                }
                            }
                        }
                    }
                }
            }
            Event::FootnoteReference(label) => {
                b.push_style(|s| s.fg(DIM));
                b.text(&format!("[{label}]"));
                b.styles.pop();
            }
            Event::InlineMath(tex) if image_depth == 0 => {
                // GitHub also accepts $`...`$ for inline math.
                let inner = tex
                    .strip_prefix('`')
                    .and_then(|tex| tex.strip_suffix('`'))
                    .unwrap_or(&tex);
                b.math(format!("${tex}$"), inner, false);
            }
            Event::DisplayMath(tex) if image_depth == 0 => {
                b.math(format!("$${tex}$$"), &tex, true);
            }
            Event::InlineMath(_) | Event::DisplayMath(_) => {}
            Event::SoftBreak => b.text(" "),
            Event::HardBreak => b.text("\n"),
            Event::Rule => {
                b.flush_paragraph();
                b.emit(Node::Rule);
            }
            Event::TaskListMarker(done) => b.text(if done { "[x] " } else { "[ ] " }),
        }
    }
    b.flush_paragraph();
    let blocks = match b.stack.into_iter().next() {
        Some(Frame::Root(blocks)) => blocks,
        _ => Vec::new(),
    };
    blocks.into_iter().zip(b.root_offsets)
}

/// Image destinations present in the source, before translated Markdown is read.
pub(crate) fn image_destinations(markdown: &str) -> std::collections::HashSet<String> {
    fn walk(node: Node, destinations: &mut std::collections::HashSet<String>) {
        match node {
            Node::Figures(images) => {
                destinations.extend(images.into_iter().map(|image| image.href))
            }
            Node::Quote(_, children)
            | Node::Footnote(_, children)
            | Node::Definitions(children)
            | Node::Definition(children) => {
                for child in children {
                    walk(child, destinations);
                }
            }
            Node::List { items, .. } => {
                for item in items {
                    for child in item.blocks {
                        walk(child, destinations);
                    }
                }
            }
            _ => {}
        }
    }
    let mut destinations = std::collections::HashSet::new();
    for node in parse(markdown, true, LinkUrls::Show) {
        walk(node, &mut destinations);
    }
    destinations
}

// ---------------------------------------------------------------------------
// Layout.

/// What an image is, which decides how tall it may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    /// A figure among text, capped so it never fills several screens.
    Figure,
    /// A whole page (an office document drawn as designed), as tall as its
    /// width makes it, so widening the column zooms it.
    Page,
    /// A picture or page with an explicit width, possibly wider than the column.
    Zoomed(u16),
}

/// An image's size in pixels, and what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSize {
    pub pixels: (u32, u32),
    pub kind: ImageKind,
}

impl From<(u32, u32)> for ImageSize {
    fn from(pixels: (u32, u32)) -> Self {
        ImageSize {
            pixels,
            kind: ImageKind::Figure,
        }
    }
}

/// Sizes of images, when known.
pub type ImageSizes<'a> = &'a dyn Fn(&str) -> Option<ImageSize>;

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
}

#[derive(Clone, Copy, PartialEq)]
enum Wrap {
    Word,
    Char,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LinkUrls {
    Show,
    Hide,
    LabelsOnly,
}

struct Ctx<'a> {
    laid: Laid,
    image_sizes: ImageSizes<'a>,
    colors: MarkdownColors,
    link_urls: LinkUrls,
    /// A terminal cell's size in pixels.
    cell: (u16, u16),
    family: Option<&'a str>,
    /// Tallest an inline figure or equation gets, in rows.
    max_image_rows: u16,
    quote_depth: usize,
    /// The reader font's size on the grid, measured on first use. `None`
    /// inside means the font is proportional and the terminal draws the grid.
    grid_size: Option<Option<f32>>,
}

/// A unit that can wrap as text or as one indivisible equation.
enum Cell<'a> {
    Text(char, Style, Option<usize>),
    Math(InlineMath<'a>),
}

struct InlineMath<'a> {
    href: &'a str,
    link: Option<&'a Link>,
    offset: usize,
    cols: u16,
    rows: u16,
}

trait Wrappable {
    fn cols(&self, width: u16) -> u16;
    fn is(&self, ch: char) -> bool;
}

impl Wrappable for char {
    fn cols(&self, _: u16) -> u16 {
        char_width(*self)
    }

    fn is(&self, ch: char) -> bool {
        *self == ch
    }
}

impl Wrappable for Cell<'_> {
    fn cols(&self, width: u16) -> u16 {
        match self {
            Self::Text(c, ..) => char_width(*c),
            Self::Math(math) => math.cols.min(width),
        }
    }

    fn is(&self, ch: char) -> bool {
        matches!(self, Self::Text(c, ..) if *c == ch)
    }
}

impl InlineMath<'_> {
    fn rows(&self, width: u16) -> u16 {
        (u32::from(self.rows) * u32::from(self.cols.min(width))).div_ceil(u32::from(self.cols))
            as u16
    }
}

impl Ctx<'_> {
    fn blank(&mut self) {
        self.laid.rows.push(Row::default());
    }

    /// Adds readable text to the page text; returns where it starts.
    fn record(&mut self, text: &str) -> usize {
        let start = self.laid.text.len();
        self.laid.text.reserve(text.chars().count() + 1);
        self.laid.text.extend(text.chars());
        self.laid.text.push('\n');
        start
    }

    /// Characters of inline runs, recorded in the page text.
    /// Same as `record` on the runs' joined text, without joining it.
    fn cells<'a>(&mut self, runs: &'a [Run]) -> Vec<Cell<'a>> {
        let bytes: usize = runs.iter().map(|r| r.text.len()).sum();
        let mut cells = Vec::with_capacity(bytes);
        self.laid.text.reserve(bytes + 1);
        for run in runs {
            let start = self.laid.text.len();
            let mut style = run.style;
            if let Some(color) = self.colors.link
                && run.link.is_some()
                && style.add_modifier.contains(Modifier::UNDERLINED)
            {
                style = style.fg(color);
            }
            // Keep saved reading positions, highlights and ink at the same offsets.
            self.laid.text.extend(run.text.chars());
            let end = self.laid.text.len();
            if let Some(href) = &run.math
                && let Some(size) = (self.image_sizes)(href)
            {
                let (cols, rows) = self.math_cells(u16::MAX, size);
                cells.push(Cell::Math(InlineMath {
                    href,
                    link: run.link.as_ref(),
                    offset: start,
                    cols,
                    rows,
                }));
            } else if self.link_urls == LinkUrls::Show || run.link_suffix != LinkSuffix::AfterText {
                cells.extend(
                    run.text
                        .chars()
                        .enumerate()
                        .map(|(i, c)| Cell::Text(c, style, Some(start + i))),
                );
            } else {
                self.laid.hidden_link_urls.push(start..end);
            }
            if let Some(link) = &run.link
                && start < end
            {
                // A link split across styles (`[**a** b](x)`) is one span.
                match self.laid.links.last_mut() {
                    Some((span, last)) if span.end == start && last == link => span.end = end,
                    _ => self.laid.links.push((start..end, link.clone())),
                }
            }
        }
        self.laid.text.push('\n');
        cells
    }

    // Equations have a fixed em size relative to terminal text. Adjust for
    // cells' aspect ratio and round up so tall glyphs have room on their line.
    fn math_cells(&self, width: u16, size: ImageSize) -> (u16, u16) {
        let (w, h) = size.pixels;
        let natural = w.div_ceil(PIXELS_PER_COLUMN).clamp(1, u16::MAX as u32) as u16;
        let cols = natural.min(width.max(1));
        let height = h as f64 * f64::from(cols) / f64::from(natural);
        let row_height = f64::from(PIXELS_PER_COLUMN) * f64::from(self.cell.1.max(1))
            / f64::from(self.cell.0.max(1));
        let rows = ((height / row_height).ceil() as u16).clamp(1, self.max_image_rows.max(1));
        (cols, rows)
    }

    /// Lays out `runs` in rows `width` wide from column `x`.
    fn flow_runs(&mut self, runs: &[Run], x: u16, width: u16, align: Align, wrap: Wrap) {
        if let [run] = runs
            && self.family.is_none()
            && run.math.is_none()
            && run.link.is_none()
            && run.link_suffix == LinkSuffix::None
        {
            let start = self.record(&run.text);
            let text = &self.laid.text[start..self.laid.text.len() - 1];
            for range in wrap_ranges(text, width, wrap) {
                let offset = start + range.start;
                let line = &text[range];
                let x = match align {
                    Align::Left => x,
                    Align::Center => x + width.saturating_sub(cells_width(line, width)) / 2,
                };
                self.laid.rows.push(if line.is_empty() {
                    Row::default()
                } else {
                    Row {
                        segs: vec![Seg {
                            x,
                            text: line.iter().collect(),
                            style: run.style,
                            offset: Some(offset),
                        }],
                    }
                });
            }
            return;
        }
        let has_math = runs.iter().any(|run| run.math.is_some());
        let cells = self.cells(runs);
        self.flow(&cells, x, width, align, wrap, !has_math);
    }

    /// Lays out cells in rows `width` wide from column `x`.
    fn flow(
        &mut self,
        cells: &[Cell<'_>],
        x: u16,
        width: u16,
        align: Align,
        wrap: Wrap,
        allow_font: bool,
    ) {
        if allow_font
            && self.family.is_some()
            && cells.iter().all(|cell| matches!(cell, Cell::Text(..)))
        {
            self.font_flow(cells, x, width, align);
            return;
        }
        for line in wrap_cells(cells, width, wrap) {
            let x = match align {
                Align::Left => x,
                Align::Center => x + width.saturating_sub(cells_width(line, width)) / 2,
            };
            let height = line_height(line, width);
            let segs = self.line(line, x, width, height);
            self.laid
                .rows
                .resize_with(self.laid.rows.len() + height as usize, Row::default);
            let row = self.laid.rows.len() - height.div_ceil(2) as usize;
            self.laid.rows[row] = Row { segs };
        }
    }

    fn font_flow(&mut self, cells: &[Cell<'_>], x: u16, width: u16, align: Align) {
        let Some(family) = self.family else { return };
        let mut text = String::new();
        let mut sources = Vec::with_capacity(cells.len());
        let mut spans: Vec<crate::readertext::Span> = Vec::new();
        for cell in cells {
            let Cell::Text(character, style, offset) = *cell else {
                unreachable!("text flow")
            };
            let start = text.len();
            text.push(character);
            sources.push((start, offset));
            push_span(&mut spans, start..text.len(), self.quoted(style));
        }
        let px = |cols: u16| f32::from(cols) * f32::from(self.cell.0);
        let lines = crate::readertext::layout(
            family,
            &text,
            &spans,
            &sources,
            px(x)..px(x) + px(width),
            self.cell.1,
            matches!(align, Align::Center),
        );
        for line in lines {
            let start = sources.partition_point(|&(byte, _)| byte < line.bytes.start);
            let end = sources.partition_point(|&(byte, _)| byte < line.bytes.end);
            let segs = segs(&cells[start..end], x);
            self.laid.font_rows.insert(self.laid.rows.len(), line);
            self.laid.rows.push(Row { segs });
        }
    }

    /// How a quote restyles its text. `quote` restyles the rows' segments once
    /// its children are laid out, which is too late for text already shaped
    /// in the reader font.
    fn quoted(&self, mut style: Style) -> Style {
        if self.quote_depth != 0 {
            if self.colors.link.is_none_or(|color| style.fg != Some(color)) {
                style = style.fg(DIM);
            }
            style = style.add_modifier(Modifier::ITALIC);
        }
        style
    }

    /// Sets rows `from..` in the reader font with each character in its own
    /// cell, so code and tables keep their columns. A proportional font,
    /// spread one letter to a cell, reads as letter-spaced, so those rows
    /// stay in the terminal font.
    fn grid_rows(&mut self, from: usize) {
        let Some(family) = self.family else { return };
        let Some(size) = *self
            .grid_size
            .get_or_insert_with(|| crate::readertext::grid_size(family, self.cell))
        else {
            return;
        };
        for index in from..self.laid.rows.len() {
            let row = &self.laid.rows[index];
            let Some(left) = row.segs.iter().map(|seg| seg.x).min() else {
                continue;
            };
            let mut text = String::new();
            let mut slots = Vec::new();
            let mut spans = Vec::new();
            for seg in &row.segs {
                let style = self.quoted(seg.style);
                let mut col = seg.x;
                for (i, c) in seg.text.chars().enumerate() {
                    let start = text.len();
                    text.push(c);
                    let cells = char_width(c);
                    slots.push(crate::readertext::Slot {
                        byte: start,
                        col,
                        cells,
                        source: seg.offset.map(|offset| offset + i),
                    });
                    col += cells;
                    push_span(&mut spans, start..text.len(), style);
                }
            }
            if text.trim().is_empty() {
                continue;
            }
            let line =
                crate::readertext::grid(family, &text, &spans, &slots, left, self.cell, size);
            self.laid.font_rows.insert(index, line);
        }
    }

    /// Places math beside the line's text, centered within its row budget.
    fn line(&mut self, cells: &[Cell<'_>], x: u16, width: u16, height: u16) -> Vec<Seg> {
        let mut col = x;
        let mut start = 0;
        let mut output = Vec::new();
        for (i, cell) in cells.iter().enumerate() {
            let Cell::Math(math) = cell else { continue };
            let text = &cells[start..i];
            output.extend(segs(text, col));
            col += cells_width(text, width);
            let cols = cell.cols(width);
            let rows = math.rows(width);
            self.laid.figures.push(Figure {
                href: math.href.to_owned(),
                link: math.link.cloned(),
                top: self.laid.rows.len() + ((height - rows) / 2) as usize,
                x: col,
                cols,
                rows,
            });
            output.push(Seg {
                x: col,
                text: " ".to_owned(),
                style: Style::default(),
                offset: Some(math.offset),
            });
            col += cols;
            start = i + 1;
        }
        output.extend(segs(&cells[start..], col));
        output
    }

    fn display_math(&mut self, href: &str, source: &str, x: u16, width: u16) -> bool {
        let Some(size) = (self.image_sizes)(href) else {
            return false;
        };
        let (cols, rows) = self.math_cells(width, size);
        self.record(source);
        self.laid.figures.push(Figure {
            href: href.to_owned(),
            link: None,
            top: self.laid.rows.len(),
            x: x + width.saturating_sub(cols) / 2,
            cols,
            rows,
        });
        self.laid
            .rows
            .resize_with(self.laid.rows.len() + rows as usize, Row::default);
        true
    }

    fn heading(&mut self, depth: u8, runs: &[Run], x: u16, width: u16, align: Align) {
        let text: String = runs.iter().map(|r| r.text.as_str()).collect();
        let accent = Style::default().fg(self.colors.headings[usize::from(depth.min(3) - 1)]);
        // Numbered as they are drawn, here and nowhere else.
        self.laid.headings.push(Heading {
            index: self.laid.headings.len(),
            level: depth,
            title: text.replace(IMAGE_MARK, "").trim().to_owned(),
            row: self.laid.rows.len(),
        });
        // The terminal has one font size, so rank comes from size where it fits
        // (large letters for a short title), then weight and space. Links
        // stay in regular text so their underline and label are readable.
        // Custom reader fonts draw headings with the same proportional layout at
        // every width, so their source offsets never shift across this threshold.
        let was_big = self.family.is_none()
            && depth == 1
            && !runs
                .iter()
                .any(|r| r.math.is_some() || r.style.add_modifier.contains(Modifier::UNDERLINED))
            && font::width(&text) <= width as usize;
        let start_row = self.laid.rows.len();
        let style = if depth <= 3 {
            accent.add_modifier(Modifier::BOLD)
        } else {
            accent.add_modifier(Modifier::BOLD | Modifier::ITALIC)
        };
        if was_big && font::covers(&text) {
            let w = font::width(&text) as u16;
            let x = if align == Align::Center {
                x + (width - w) / 2
            } else {
                x
            };
            for row in font::render(&text) {
                self.laid.rows.push(Row {
                    segs: vec![Seg {
                        x,
                        text: row,
                        style: accent,
                        offset: None,
                    }],
                });
            }
        } else if was_big {
            // Draw the title in regular letters while preserving its
            // historical omission from selectable text.
            let cells: Vec<_> = runs
                .iter()
                .flat_map(|run| {
                    run.text
                        .chars()
                        .filter(|&c| c != IMAGE_MARK)
                        .map(|c| Cell::Text(c, style.patch(run.style), None))
                })
                .collect();
            self.flow(&cells, x, width, align, Wrap::Word, false);
        } else {
            let runs: Vec<Run> = runs
                .iter()
                .map(|r| Run {
                    style: style.patch(r.style),
                    // Preserve the old offsets of image markers as spaces.
                    text: r.text.replace(IMAGE_MARK, " "),
                    ..r.clone()
                })
                .collect();
            self.flow_runs(&runs, x, width, align, Wrap::Word);
        }
        if was_big {
            self.laid.big_headings.push(BigHeading {
                text_offset: self.laid.text.len(),
                text_len: text.chars().count() + 1,
                rows: start_row..self.laid.rows.len(),
            });
        }
    }

    fn figures(&mut self, images: &[Image], x: u16, width: u16) {
        let mut line = Vec::new();
        let mut used: u16 = 0;
        for image in images {
            let (cols, rows) = match (self.image_sizes)(&image.href) {
                Some(size) => image_cells(width, size, self.cell, self.max_image_rows),
                None if image.href.starts_with("http") => (width, REMOTE_IMAGE_ROWS),
                None => continue,
            };
            let gap = u16::from(!line.is_empty());
            if used.saturating_add(gap).saturating_add(cols) > width || image.link.is_none() {
                self.figure_line(&mut line, x, width, used);
                used = 0;
            }
            let left = used + u16::from(!line.is_empty());
            line.push(Figure {
                href: image.href.clone(),
                link: image.link.clone(),
                top: self.laid.rows.len(),
                x: left,
                cols,
                rows,
            });
            used = left + cols;
            if image.link.is_none() || cols > width {
                self.figure_line(&mut line, x, width, used);
                used = 0;
            }
        }
        self.figure_line(&mut line, x, width, used);
    }

    fn figure_line(&mut self, line: &mut Vec<Figure>, x: u16, width: u16, used: u16) {
        let left = x + width.saturating_sub(used) / 2;
        let mut rows = 0;
        for mut figure in line.drain(..) {
            figure.x += left;
            rows = rows.max(figure.rows);
            self.laid.figures.push(figure);
        }
        for _ in 0..rows {
            self.blank();
        }
    }

    /// A centered block: each line a heading or a line of text.
    fn centered(&mut self, content: &str, x: u16, width: u16) {
        for line in content.lines() {
            if let Some(m) = HEADING.captures(line) {
                let depth = m[1].len() as u8;
                self.blank();
                self.heading(
                    depth,
                    &[Run {
                        text: m[2].to_owned(),
                        style: Style::default(),
                        link: None,
                        link_suffix: LinkSuffix::None,
                        math: None,
                    }],
                    x,
                    width,
                    Align::Center,
                );
                self.blank();
                continue;
            }
            let (text, style) = match line.strip_prefix('*').and_then(|l| l.strip_suffix('*')) {
                Some(inner) if !inner.is_empty() => (
                    inner.replace("\\*", "*"),
                    Style::default().add_modifier(Modifier::ITALIC),
                ),
                _ => (line.replace("\\*", "*"), Style::default()),
            };
            let text = match text.strip_prefix("- ") {
                Some(rest) => format!("• {rest}"),
                None => text,
            };
            let run = Run {
                text,
                style,
                link: None,
                link_suffix: LinkSuffix::None,
                math: None,
            };
            self.flow_runs(
                std::slice::from_ref(&run),
                x,
                width,
                Align::Center,
                Wrap::Word,
            );
        }
    }

    /// Whole files get line numbers, fenced blocks a rule. Wrap the recorded
    /// text directly: a single line of minified code can be several megabytes.
    /// `diff` has the colors of a diff whose code's language is known.
    fn code(
        &mut self,
        code: &str,
        lang: Option<&str>,
        diff: Option<&DiffBlock>,
        first: Option<usize>,
        x: u16,
        width: u16,
    ) {
        let numbers = first.and_then(|first| {
            let last = first.checked_add(memchr::memchr_iter(b'\n', code.as_bytes()).count())?;
            let digits = last.to_string().len() as u16;
            (digits + 3 < width).then_some((first, digits))
        });
        let gutter = numbers.map_or(2, |(_, digits)| digits + 3);
        let room = width.saturating_sub(gutter).max(1);
        let first_row = self.laid.rows.len();
        let start = self.record(code);
        let text = &self.laid.text[start..self.laid.text.len() - 1];
        let kinds = match diff {
            Some(_) => Vec::new(),
            None => syntax::kinds(code, lang),
        };
        let mut offset = 0;
        for (n, line) in text.split(|&c| c == '\n').enumerate() {
            for (row, range) in wrap_ranges(line, room, Wrap::Char).into_iter().enumerate() {
                let part = &line[range];
                let label = match numbers {
                    Some((first, digits)) if row == 0 => {
                        Some(format!("{:>w$}", first + n, w = digits as usize))
                    }
                    Some(_) => None,
                    None => Some("┃".into()),
                };
                let mut segs = Vec::with_capacity(
                    usize::from(label.is_some()) + usize::from(!part.is_empty()),
                );
                if let Some(label) = label {
                    segs.push(Seg {
                        x,
                        text: label,
                        style: Style::default().fg(DIM),
                        offset: None,
                    });
                }
                let mut col = x + gutter;
                let mut rest = part;
                while !rest.is_empty() {
                    let style = |i| match diff {
                        Some(diff) => diff.styles.get(i).copied().unwrap_or_default(),
                        None => code_style(kinds.get(i).copied().unwrap_or(syntax::Kind::Plain)),
                    };
                    let current = style(offset);
                    let len = if diff.is_none() && kinds.is_empty() {
                        rest.len()
                    } else {
                        (1..rest.len())
                            .find(|&i| style(offset + i) != current)
                            .unwrap_or(rest.len())
                    };
                    let (run, tail) = rest.split_at(len);
                    segs.push(Seg {
                        x: col,
                        text: run.iter().collect(),
                        style: current,
                        offset: Some(start + offset),
                    });
                    col += cells_width(run, room);
                    offset += len;
                    rest = tail;
                }
                let edge = x + gutter + room;
                if let Some(fill) = diff.and_then(|diff| diff.fills[n])
                    && col < edge
                {
                    segs.push(Seg {
                        x: col,
                        text: " ".repeat(usize::from(edge - col)),
                        style: Style::default().bg(fill),
                        offset: None,
                    });
                }
                self.laid.rows.push(Row { segs });
            }
            offset += 1;
        }
        self.grid_rows(first_row);
    }

    fn record_markdown_block(&mut self, index: usize, start: usize, byte: usize) {
        let blocks = &mut self.laid.markdown_blocks;
        // An item may start directly with a nested item. The innermost
        // position describes the text at that offset more precisely.
        if self.laid.text.len() > start
            && blocks.get(index).is_none_or(|&(first, _)| first > start)
            && blocks[..index]
                .last()
                .is_none_or(|&(_, previous)| previous != byte)
        {
            blocks.insert(index, (start, byte));
        }
    }

    fn list(&mut self, start: Option<u64>, items: &[ListItem], tight: bool, x: u16, width: u16) {
        let markers: Vec<String> = (0..items.len())
            .map(|i| match start {
                Some(n) => format!("{}.", n + i as u64),
                None => "-".to_owned(),
            })
            .collect();
        let marker_width = markers.iter().map(|m| m.chars().count()).max().unwrap_or(1) as u16;
        for (i, (item, marker)) in items.iter().zip(&markers).enumerate() {
            if i > 0 && !tight {
                self.blank();
            }
            let before = self.laid.text.len();
            let index = self.laid.markdown_blocks.len();
            self.hanging(marker, marker_width, &item.blocks, x, width, !tight);
            if let Some(byte) = item.start {
                self.record_markdown_block(index, before, byte);
            }
        }
    }

    /// Blocks hung beside a dim marker `marker_width` wide, as a list item or footnote.
    fn hanging(
        &mut self,
        marker: &str,
        marker_width: u16,
        blocks: &[Node],
        x: u16,
        width: u16,
        spaced: bool,
    ) {
        let first = self.laid.rows.len();
        self.children(
            blocks,
            x + marker_width + 1,
            width.saturating_sub(marker_width + 1).max(1),
            spaced,
        );
        if self.laid.rows.len() == first {
            self.blank();
        }
        let marker = Seg {
            x,
            text: marker.to_owned(),
            style: Style::default().fg(DIM),
            offset: None,
        };
        self.laid.rows[first].segs.insert(0, marker);
    }

    /// A quote is muted and italic beside a dim bar. An alert keeps its text
    /// plain under its kind, beside a bar in the text color.
    fn quote(&mut self, kind: Option<BlockQuoteKind>, blocks: &[Node], x: u16, width: u16) {
        let first = self.laid.rows.len();
        if let Some(kind) = kind {
            let label = match kind {
                BlockQuoteKind::Note => "Note",
                BlockQuoteKind::Tip => "Tip",
                BlockQuoteKind::Important => "Important",
                BlockQuoteKind::Warning => "Warning",
                BlockQuoteKind::Caution => "Caution",
            };
            let style = Style::default().add_modifier(Modifier::BOLD);
            self.laid.rows.push(Row {
                segs: vec![Seg {
                    x: x + 2,
                    text: label.into(),
                    style,
                    offset: None,
                }],
            });
        }
        let body = self.laid.rows.len();
        self.quote_depth += usize::from(kind.is_none());
        self.children(blocks, x + 2, width.saturating_sub(2).max(1), true);
        self.quote_depth -= usize::from(kind.is_none());
        if kind.is_none() {
            for row in &mut self.laid.rows[body..] {
                for seg in &mut row.segs {
                    // Colored link labels stay colored; everything else is muted.
                    if self
                        .colors
                        .link
                        .is_none_or(|link| seg.style.fg != Some(link))
                    {
                        seg.style = seg.style.fg(DIM);
                    }
                    seg.style = seg.style.add_modifier(Modifier::ITALIC);
                }
            }
        }
        let bar = if kind.is_some() {
            Style::default()
        } else {
            Style::default().fg(DIM)
        };
        for row in &mut self.laid.rows[first..] {
            row.segs.insert(
                0,
                Seg {
                    x,
                    text: "│".into(),
                    style: bar,
                    offset: None,
                },
            );
        }
    }

    fn table(&mut self, head: &[Inlines], body: &[Vec<Inlines>], x: u16, width: u16) {
        let columns = head.len().max(body.iter().map(Vec::len).max().unwrap_or(0));
        if columns == 0 {
            return;
        }
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let head: Vec<Inlines> = head
            .iter()
            .map(|runs| {
                runs.iter()
                    .map(|run| Run {
                        style: run.style.patch(bold),
                        ..run.clone()
                    })
                    .collect()
            })
            .collect();
        let rows = std::iter::once(head.as_slice()).chain(body.iter().map(Vec::as_slice));
        // Cell characters, recorded in the page text row by row.
        let cells: Vec<Vec<Vec<Cell<'_>>>> = rows
            .map(|row| {
                (0..columns)
                    .map(|c| self.cells(row.get(c).map(Vec::as_slice).unwrap_or_default()))
                    .collect()
            })
            .collect();
        let natural = |c: usize| {
            cells
                .iter()
                .map(|row| line_width(&row[c]))
                .max()
                .unwrap_or(0)
                .max(1)
        };
        let mut widths: Vec<u16> = (0..columns).map(natural).collect();
        let available = width.saturating_sub(columns as u16 + 1).max(columns as u16);
        while widths.iter().sum::<u16>() > available {
            let Some((widest, _)) = widths.iter().enumerate().max_by_key(|(_, w)| **w) else {
                break;
            };
            if widths[widest] <= 1 {
                break;
            }
            widths[widest] -= 1;
        }
        let border = Style::default().fg(DIM);
        let rule = |left: &str, mid: &str, right: &str| {
            let parts: Vec<String> = widths.iter().map(|w| "─".repeat(*w as usize)).collect();
            Row {
                segs: vec![Seg {
                    x,
                    text: format!("{left}{}{right}", parts.join(mid)),
                    style: border,
                    offset: None,
                }],
            }
        };
        let first_row = self.laid.rows.len();
        // Math in a cell is an image beside the text; such tables stay in the
        // terminal font.
        let gridded = cells
            .iter()
            .flatten()
            .flatten()
            .all(|cell| matches!(cell, Cell::Text(..)));
        self.laid.rows.push(rule("┌", "┬", "┐"));
        for (r, row) in cells.iter().enumerate() {
            if r > 0 {
                self.laid.rows.push(rule("├", "┼", "┤"));
            }
            let wrapped: Vec<Vec<&[Cell]>> = row
                .iter()
                .zip(&widths)
                .map(|(cell, w)| wrap_cells(cell, *w, Wrap::Word))
                .collect();
            let lines = wrapped.iter().map(Vec::len).max().unwrap_or(1);
            for line in 0..lines {
                let height = wrapped
                    .iter()
                    .zip(&widths)
                    .filter_map(|(cell, &w)| cell.get(line).map(|part| line_height(part, w)))
                    .max()
                    .unwrap_or(1);
                let mut text = Vec::new();
                let mut border_segs = Vec::new();
                let mut cx = x;
                for (c, &w) in widths.iter().enumerate() {
                    border_segs.push(Seg {
                        x: cx,
                        text: "│".into(),
                        style: border,
                        offset: None,
                    });
                    if let Some(part) = wrapped[c].get(line) {
                        text.extend(self.line(part, cx + 1, w, height));
                    }
                    cx += w + 1;
                }
                border_segs.push(Seg {
                    x: cx,
                    text: "│".into(),
                    style: border,
                    offset: None,
                });
                for row in 0..height {
                    let mut segs = border_segs.clone();
                    if row == height / 2 {
                        segs.append(&mut text);
                        segs.sort_by_key(|seg| seg.x);
                    }
                    self.laid.rows.push(Row { segs });
                }
            }
        }
        self.laid.rows.push(rule("└", "┴", "┘"));
        if gridded {
            self.grid_rows(first_row);
        }
    }

    fn block(&mut self, node: &Node, x: u16, width: u16) {
        match node {
            Node::Paragraph(runs) => {
                self.flow_runs(runs, x, width, Align::Left, Wrap::Word);
            }
            Node::Heading(depth, runs, span) => {
                if let Some(span) = span {
                    self.laid
                        .markdown_headings
                        .push((span.clone(), self.laid.headings.len()));
                }
                self.heading(*depth, runs, x, width, Align::Left);
            }
            Node::Quote(kind, blocks) => self.quote(*kind, blocks, x, width),
            Node::Code {
                lang,
                diff_of,
                text,
                first_line,
            } => {
                let math_fence = first_line.is_none()
                    && lang.as_deref().is_some_and(|lang| {
                        ["math", "tex", "latex", "katex"]
                            .iter()
                            .any(|alias| lang.eq_ignore_ascii_case(alias))
                    });
                if !math_fence || !self.display_math(&math::href(text, true), text, x, width) {
                    let diff = diff_of
                        .as_deref()
                        .and_then(|lang| DiffBlock::new(text, lang, self.colors.diff));
                    self.code(text, lang.as_deref(), diff.as_ref(), *first_line, x, width);
                }
            }
            Node::List {
                start,
                items,
                tight,
            } => self.list(*start, items, *tight, x, width),
            Node::Table { head, rows } => self.table(head, rows, x, width),
            Node::Figures(hrefs) => self.figures(hrefs, x, width),
            Node::DisplayMath(run) => {
                if let Some(href) = &run.math
                    && self.display_math(href, &run.text, x, width)
                {
                    return;
                }
                self.flow_runs(std::slice::from_ref(run), x, width, Align::Left, Wrap::Word);
            }
            Node::Centered(content) => {
                let lines: Vec<&str> = content.lines().collect();
                match lines.as_slice() {
                    // A lone heading keeps a heading's spacing.
                    [only] if HEADING.is_match(only) => {
                        let m = HEADING.captures(only).expect("matched");
                        self.heading(
                            m[1].len() as u8,
                            &[Run {
                                text: m[2].to_owned(),
                                style: Style::default(),
                                link: None,
                                link_suffix: LinkSuffix::None,
                                math: None,
                            }],
                            x,
                            width,
                            Align::Center,
                        );
                    }
                    _ => self.centered(content, x, width),
                }
            }
            Node::Footnote(label, blocks) => {
                let marker = format!("[{label}]");
                let marker_width = marker.chars().map(char_width).sum();
                self.hanging(&marker, marker_width, blocks, x, width, true);
            }
            Node::Definitions(blocks) => self.children(blocks, x, width, false),
            Node::Definition(blocks) => {
                self.children(blocks, x + 4, width.saturating_sub(4).max(1), true)
            }
            Node::Rule => {
                self.laid.rows.push(Row {
                    segs: vec![Seg {
                        x,
                        text: "─".repeat(width as usize),
                        style: Style::default().fg(DIM),
                        offset: None,
                    }],
                });
            }
        }
    }

    /// Blocks inside a list item or quote, a blank row apart when `spaced`.
    fn children(&mut self, blocks: &[Node], x: u16, width: u16, spaced: bool) {
        for (i, node) in blocks.iter().enumerate() {
            if i > 0 && spaced {
                self.blank();
            }
            self.block(node, x, width);
        }
    }
}

/// Whether a top-level block has a blank row above as well as below.
fn spaced_above(node: &Node) -> bool {
    match node {
        Node::Heading(..) | Node::Figures(_) => true,
        Node::Centered(content) => {
            let lines: Vec<&str> = content.lines().collect();
            matches!(lines.as_slice(), [only] if HEADING.is_match(only))
        }
        _ => false,
    }
}

fn char_width(c: char) -> u16 {
    // Printable ASCII, nearly every character laid out, is one column.
    if matches!(c, ' '..='~') {
        1
    } else if c == '\n' {
        0
    } else {
        c.width().unwrap_or(0) as u16
    }
}

fn cells_width(cells: &[impl Wrappable], width: u16) -> u16 {
    cells
        .iter()
        .fold(0u16, |total, cell| total.saturating_add(cell.cols(width)))
}

fn line_height(cells: &[Cell<'_>], width: u16) -> u16 {
    cells
        .iter()
        .filter_map(|cell| match cell {
            Cell::Math(math) => Some(math.rows(width)),
            Cell::Text(..) => None,
        })
        .max()
        .unwrap_or(1)
}

fn line_width(cells: &[Cell<'_>]) -> u16 {
    cells
        .split(|c| c.is('\n'))
        .map(|line| cells_width(line, u16::MAX))
        .max()
        .unwrap_or(0)
}

/// Breaks cells into lines at most `width` wide: at spaces for `Word`
/// (breaking a word only when it alone is too wide), anywhere for `Char`.
/// Newlines always break. Spaces at a break are dropped.
///
/// Each line is a run of consecutive cells (a break only ever drops the
/// spaces at its own edge), so lines borrow from `cells` rather than copy them.
fn wrap_cells<'a, 'b>(cells: &'b [Cell<'a>], width: u16, wrap: Wrap) -> Vec<&'b [Cell<'a>]> {
    wrap_ranges(cells, width, wrap)
        .into_iter()
        .map(|range| &cells[range])
        .collect()
}

fn wrap_ranges(cells: &[impl Wrappable], width: u16, wrap: Wrap) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut base = 0;
    for hard in cells.split(|c| c.is('\n')) {
        // The line in progress is `hard[start..end]`, `used` columns wide.
        let mut start = 0;
        let mut end = 0;
        let mut used: u16 = 0;
        match wrap {
            Wrap::Char => {
                for (i, cell) in hard.iter().enumerate() {
                    let w = cell.cols(width);
                    if w > width.saturating_sub(used) && end > start {
                        lines.push(base + start..base + end);
                        start = i;
                        used = 0;
                    }
                    end = i + 1;
                    used += w;
                }
            }
            Wrap::Word => {
                // Each word with the spaces before it.
                let mut i = 0;
                while i < hard.len() {
                    let space_start = i;
                    while i < hard.len() && hard[i].is(' ') {
                        i += 1;
                    }
                    let word_start = i;
                    while i < hard.len() && !hard[i].is(' ') {
                        i += 1;
                    }
                    let (space, word) = (&hard[space_start..word_start], &hard[word_start..i]);
                    let space_w = cells_width(space, width);
                    let word_w = cells_width(word, width);
                    if end > start
                        && u32::from(used) + u32::from(space_w) + u32::from(word_w)
                            > u32::from(width)
                    {
                        lines.push(base + start..base + end);
                        start = word_start;
                        end = word_start;
                        used = 0;
                    } else if end > start {
                        end = word_start;
                        used += space_w;
                    } else {
                        // Spaces opening a line are dropped.
                        start = word_start;
                        end = word_start;
                    }
                    if word_w > width {
                        for (offset, cell) in word.iter().enumerate() {
                            let j = word_start + offset;
                            let w = cell.cols(width);
                            if w > width.saturating_sub(used) && end > start {
                                lines.push(base + start..base + end);
                                start = j;
                                used = 0;
                            }
                            end = j + 1;
                            used += w;
                        }
                    } else {
                        end = i;
                        used += word_w;
                    }
                }
            }
        }
        lines.push(base + start..base + end);
        base += hard.len() + 1;
    }
    lines
}

/// Groups a line's cells into same-styled segments starting at column `x`.
/// A segment runs while the style holds and the page-text offsets stay
/// consecutive (or absent).
/// Adds `bytes` to the last span when the style matches, or starts a new one.
fn push_span(spans: &mut Vec<crate::readertext::Span>, bytes: Range<usize>, style: Style) {
    match spans.last_mut() {
        Some(span) if span.style == style => span.bytes.end = bytes.end,
        _ => spans.push(crate::readertext::Span { bytes, style }),
    }
}

fn segs(line: &[Cell<'_>], x: u16) -> Vec<Seg> {
    let mut out: Vec<Seg> = Vec::new();
    let mut col = x;
    let mut i = 0;
    while i < line.len() {
        let Cell::Text(_, style, offset) = line[i] else {
            unreachable!("text segment")
        };
        let mut j = i + 1;
        while j < line.len() {
            let Cell::Text(_, s, o) = line[j] else {
                unreachable!("text segment")
            };
            let Cell::Text(_, _, previous) = line[j - 1] else {
                unreachable!("text segment")
            };
            let continues = match previous {
                Some(prev) => s == style && o == Some(prev + 1),
                None => s == style && o.is_none(),
            };
            if !continues {
                break;
            }
            j += 1;
        }
        let seg_x = col;
        let mut text = String::with_capacity(j - i);
        for cell in &line[i..j] {
            let Cell::Text(c, ..) = *cell else {
                unreachable!("text segment")
            };
            text.push(c);
            col += char_width(c);
        }
        out.push(Seg {
            x: seg_x,
            text,
            style,
            offset,
        });
        i = j;
    }
    out
}

/// Lays a page out `width` columns wide in `colors`, with its link URLs shown.
/// Each block has a blank row below it; headings and figures have one above too.
pub fn layout(
    markdown: &str,
    width: u16,
    cell: (u16, u16),
    image_sizes: ImageSizes,
    colors: MarkdownColors,
) -> Laid {
    layout_with_colors(markdown, width, cell, image_sizes, colors, LinkUrls::Show)
}

/// Lays out a page with the reader's Markdown colors and link URL visibility.
pub fn layout_with_colors(
    markdown: &str,
    width: u16,
    cell: (u16, u16),
    image_sizes: ImageSizes,
    colors: MarkdownColors,
    link_urls: LinkUrls,
) -> Laid {
    layout_reader(
        markdown,
        width,
        cell,
        image_sizes,
        colors,
        link_urls,
        None,
        crate::config::DEFAULT_MAX_IMAGE_ROWS,
    )
}

/// Lays out a reader page. `max_image_rows` caps how tall an inline figure or equation gets.
#[allow(clippy::too_many_arguments)]
pub fn layout_reader(
    markdown: &str,
    width: u16,
    cell: (u16, u16),
    image_sizes: ImageSizes,
    colors: MarkdownColors,
    link_urls: LinkUrls,
    family: Option<&str>,
    max_image_rows: u16,
) -> Laid {
    let mut ctx = Ctx {
        laid: Laid {
            font_cell_width: cell.0,
            ..Laid::default()
        },
        image_sizes,
        colors,
        link_urls,
        cell,
        family,
        max_image_rows,
        quote_depth: 0,
        grid_size: None,
    };
    for (node, byte) in parse_with_offsets(markdown, true, link_urls) {
        let start = ctx.laid.text.len();
        let index = ctx.laid.markdown_blocks.len();
        if spaced_above(&node) {
            ctx.blank();
        }
        ctx.block(&node, 0, width);
        ctx.record_markdown_block(index, start, byte);
        ctx.blank();
    }
    ctx.laid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(markdown: &str, width: u16, cell: (u16, u16), image_sizes: ImageSizes) -> Laid {
        super::layout(
            markdown,
            width,
            cell,
            image_sizes,
            MarkdownColors::uniform(Colors::DARK),
        )
    }

    fn no_images(_: &str) -> Option<ImageSize> {
        None
    }

    #[test]
    fn readme_badges_are_figures_with_their_own_links() {
        let markdown = include_str!("../README.md");
        let laid = layout(markdown, 80, (8, 16), &|_| Some((120, 28).into()));
        let badges: Vec<_> = laid
            .figures
            .iter()
            .filter(|figure| figure.href.starts_with("https://img.shields.io/"))
            .collect();
        assert_eq!(badges.len(), 4, "{:?}", laid.figures);
        let (neon, badges) = badges.split_first().unwrap();
        assert_eq!(neon.link, Some(Link::Url("https://neon.com".into())));
        assert_eq!(neon.x, (80 - 15) / 2);
        assert!(neon.top + (neon.rows as usize) < badges[0].top);
        for (badge, url) in badges.iter().zip([
            "https://leaf.dipxsy.app/sponsor",
            "https://leaf.dipxsy.app",
            "https://x.com/dipxsyy",
        ]) {
            assert_eq!(badge.link, Some(Link::Url(url.into())));
            assert_eq!(badge.top, badges[0].top);
        }
        assert_eq!(badges[0].x, (80 - (3 * 15 + 2)) / 2);

        let narrow = layout(markdown, 32, (8, 16), &|_| Some((120, 28).into()));
        let badges: Vec<_> = narrow
            .figures
            .iter()
            .filter(|figure| figure.href.starts_with("https://img.shields.io/"))
            .collect();
        assert_eq!(badges.len(), 4);
        let badges = &badges[1..];
        assert_eq!(badges[0].top, badges[1].top);
        assert_eq!(badges[2].top, badges[0].top + badges[0].rows as usize);
    }

    /// The page as plain rows of text, trailing spaces trimmed.
    fn draw(markdown: &str, width: u16) -> Vec<String> {
        let laid = layout(markdown, width, (8, 16), &no_images);
        laid.rows
            .iter()
            .map(|row| {
                let mut line: Vec<char> = Vec::new();
                for seg in &row.segs {
                    let mut col = seg.x as usize;
                    for c in seg.text.chars() {
                        while line.len() <= col {
                            line.push(' ');
                        }
                        line[col] = c;
                        col += char_width(c).max(1) as usize;
                    }
                }
                line.iter().collect::<String>().trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn locate_finds_a_character_at_any_width() {
        let text = "one two three four";
        let three = text.find("three").unwrap();
        assert_eq!(layout(text, 9, (8, 16), &no_images).locate(three), (1, 0));
        assert_eq!(layout(text, 40, (8, 16), &no_images).locate(three), (0, 8));
        // Past the last character: just after it.
        assert_eq!(layout(text, 40, (8, 16), &no_images).locate(999), (0, 18));
        assert_eq!(layout("", 40, (8, 16), &no_images).locate(5), (0, 0));
    }

    #[test]
    fn paragraphs_wrap_at_words_with_a_blank_row_below() {
        assert_eq!(
            draw("one two three four", 9),
            vec!["one two", "three", "four", ""]
        );
    }

    #[test]
    fn headings_have_space_above_and_large_letters_when_short() {
        let rows = draw("# Hi\n\nText", 40);
        assert_eq!(rows[0], "");
        assert_eq!(rows[1], "█ █ █");
        assert_eq!(rows[4], "Text");
        assert_eq!(draw("## Sub", 40), vec!["", "Sub", ""]);
    }

    #[test]
    fn headings_take_their_color_from_light_and_dark_schemes() {
        use crate::theme::Theme;

        for (light, background, blue, accent, fallback) in [
            (
                true,
                [250; 3],
                [24, 62, 133],
                Color::Rgb(24, 62, 133),
                Color::Blue,
            ),
            (
                false,
                [16; 3],
                [0, 0, 238],
                Color::Rgb(102, 102, 245),
                Color::LightBlue,
            ),
        ] {
            let theme = Theme {
                background,
                blue,
                red: [160, 35, 55],
                green: [35, 146, 77],
                accent: [100, 70, 140],
                magenta: [100, 70, 140],
                ansi: [None; 16],
            };
            for (theme, expected) in [(Some(theme), accent), (None, fallback)] {
                let colors = Colors { theme, light };
                let md = "# Hi\n## H2\n### H3\n#### H4\n##### H5\n###### H6\n\nBody";
                let laid =
                    super::layout(md, 40, (8, 16), &no_images, MarkdownColors::uniform(colors));
                let mut segs = laid.rows.iter().flat_map(|row| &row.segs);
                for heading in segs.by_ref().take(7) {
                    assert_eq!(heading.style.fg, Some(expected));
                }
                let body = segs.next().expect("body follows the headings");
                assert_eq!(body.text, "Body");
                assert_eq!(body.style.fg, None);

                let wrapped = super::layout(
                    "# Long title",
                    5,
                    (8, 16),
                    &no_images,
                    MarkdownColors::uniform(colors),
                );
                let title = &wrapped.rows[1].segs[0];
                assert_eq!(title.text, "Long");
                assert_eq!(title.style.fg, Some(expected));
                assert!(title.style.add_modifier.contains(Modifier::BOLD));
            }
        }
    }

    #[test]
    fn colorful_headings_take_readable_palette_colors() {
        let theme = crate::theme::Theme {
            background: [250; 3],
            blue: [24, 62, 133],
            red: [160, 35, 55],
            green: [35, 146, 77],
            accent: [100, 70, 140],
            magenta: [120, 40, 140],
            ansi: [None; 16],
        };
        for (colors, expected) in [
            (
                Colors::DARK,
                [Color::LightMagenta, Color::LightBlue, Color::LightGreen],
            ),
            (
                Colors {
                    theme: None,
                    light: true,
                },
                [Color::Magenta, Color::Blue, Color::Green],
            ),
            (
                Colors {
                    theme: Some(theme),
                    light: true,
                },
                [
                    Color::Rgb(120, 40, 140),
                    Color::Rgb(24, 62, 133),
                    Color::Rgb(35, 146, 77),
                ],
            ),
        ] {
            let laid = layout_with_colors(
                "## One\n\n### Two\n\n#### Three",
                40,
                (8, 16),
                &no_images,
                MarkdownColors::colorful(colors),
                LinkUrls::Show,
            );
            let fg: Vec<_> = laid
                .rows
                .iter()
                .flat_map(|row| &row.segs)
                .map(|seg| seg.style.fg)
                .collect();
            assert_eq!(fg, [expected[1], expected[2], expected[2]].map(Some));
            assert_eq!(MarkdownColors::colorful(colors).headings, expected);
        }
    }

    /// The style of the first character of `text`, on the row that holds it.
    fn style_of(laid: &Laid, text: &str) -> Style {
        for row in &laid.rows {
            let whole: String = row.segs.iter().map(|seg| seg.text.as_str()).collect();
            let Some(at) = whole.find(text) else { continue };
            let mut end = 0;
            for seg in &row.segs {
                end += seg.text.len();
                if at < end {
                    return seg.style;
                }
            }
        }
        panic!("{text:?} isn't drawn");
    }

    #[test]
    fn a_diff_block_that_names_a_language_colors_its_code_over_the_line_tints() {
        let tints = Palette::of(Colors::DARK);
        let laid = layout(
            "```diff rust\n@@ -1,3 +1,3 @@ fn a() {\n let x = 1;\n-return old_name;\n+return new_name;\n```",
            60,
            (8, 16),
            &no_images,
        );
        let keyword = code_style(syntax::Kind::Keyword);
        assert_eq!(style_of(&laid, "let"), keyword);
        assert_eq!(style_of(&laid, "return old"), keyword.bg(tints.removed));
        assert_eq!(style_of(&laid, "return new"), keyword.bg(tints.added));
        // The words that changed stand out from the rest of their line.
        assert_eq!(style_of(&laid, "old_name").bg, Some(tints.removed_word));
        assert_eq!(style_of(&laid, "new_name").bg, Some(tints.added_word));
        assert_eq!(style_of(&laid, "-return").fg, Some(Color::Indexed(1)));
        assert_eq!(style_of(&laid, "+return").fg, Some(Color::Indexed(2)));
        assert_eq!(style_of(&laid, "@@ -1,3").fg, Some(DIM));
        assert_eq!(style_of(&laid, "@@ -1,3").bg, None);
        assert_eq!(
            laid.text.iter().collect::<String>().trim_end(),
            "@@ -1,3 +1,3 @@ fn a() {\n let x = 1;\n-return old_name;\n+return new_name;"
        );
    }

    #[test]
    fn a_diff_blocks_tint_reaches_the_edge_on_every_row_a_line_wraps_to() {
        let tints = Palette::of(Colors::DARK);
        let laid = layout(
            "```diff rust\n+let abc = 12345;\n x\n```",
            12,
            (8, 16),
            &no_images,
        );
        let ends = |row: &Row| {
            let last = row.segs.last().expect("a drawn row");
            (last.x + last.text.chars().count() as u16, last.style.bg)
        };
        assert_eq!(ends(&laid.rows[0]), (12, Some(tints.added)));
        assert_eq!(ends(&laid.rows[1]), (12, Some(tints.added)));
        assert_eq!(ends(&laid.rows[2]).1, None);
        // What fills the row isn't part of the text, so it's never copied.
        assert!(
            laid.rows[1]
                .segs
                .last()
                .is_some_and(|seg| seg.offset.is_none())
        );
    }

    #[test]
    fn file_headers_in_a_diff_block_are_not_changes() {
        let laid = layout(
            "```diff rust\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,1 @@\n--- gone\n kept\n```",
            60,
            (8, 16),
            &no_images,
        );
        assert_eq!(style_of(&laid, "--- a/src").bg, None);
        assert_eq!(style_of(&laid, "+++ b/src").bg, None);
        let removed = Palette::of(Colors::DARK).removed;
        assert_eq!(style_of(&laid, "--- gone").bg, Some(removed));
    }

    #[test]
    fn changes_that_look_like_file_headers_keep_their_tints_inside_a_hunk() {
        let laid = layout(
            "```diff js\n@@ -1,2 +1,2 @@\n kept\n--- x;\n+++ x;\n--- a/y.js\n+++ b/y.js\n@@ -2 +2 @@\n--- y;\n+++ y;\n```",
            60,
            (8, 16),
            &no_images,
        );
        let tints = Palette::of(Colors::DARK);
        assert_eq!(style_of(&laid, "--- x;").bg, Some(tints.removed));
        assert_eq!(style_of(&laid, "+++ x;").bg, Some(tints.added));
        assert_eq!(style_of(&laid, "--- a/y.js").bg, None);
        assert_eq!(style_of(&laid, "+++ b/y.js").bg, None);
        assert_eq!(style_of(&laid, "--- y;").bg, Some(tints.removed));
        assert_eq!(style_of(&laid, "+++ y;").bg, Some(tints.added));
    }

    #[test]
    fn each_side_of_a_hunk_closes_its_own_comment() {
        let laid = layout(
            "```diff rust\n@@ -1,4 +1,4 @@\n /* café\n-old */\n+new */\n let x = 1;\n-return x;\n+return x + 1;\n```",
            60,
            (8, 16),
            &no_images,
        );
        for word in ["old", "new"] {
            let style = style_of(&laid, word);
            assert!(style.add_modifier.contains(Modifier::ITALIC), "{word}");
        }
        let keyword = code_style(syntax::Kind::Keyword);
        assert_eq!(style_of(&laid, "let"), keyword);
        assert_eq!(style_of(&laid, "return x;").fg, keyword.fg);
        assert_eq!(style_of(&laid, "return x +").fg, keyword.fg);
    }

    #[test]
    fn the_highlighting_limit_applies_to_the_whole_diff_block() {
        let hunk = format!("@@ -0,0 +1 @@\n+{}\n", "é".repeat(50_000));
        let tints = Palette::of(Colors::DARK);
        assert!(DiffBlock::new(&hunk.repeat(2), "rust", tints).is_none());
    }

    #[test]
    fn a_comment_left_open_in_one_hunk_does_not_color_the_next() {
        let laid = layout(
            "```diff rust\n@@ -1,1 +1,1 @@\n /* open\n@@ -9,1 +9,1 @@\n return 1;\n```",
            60,
            (8, 16),
            &no_images,
        );
        assert_eq!(style_of(&laid, "open"), code_style(syntax::Kind::Comment));
        assert_eq!(style_of(&laid, "return"), code_style(syntax::Kind::Keyword));
    }

    #[test]
    fn a_binary_files_line_in_a_diff_block_is_a_header() {
        let laid = layout(
            "```diff rust\nBinary files a/x and b/x differ\n+let a = 1;\n```",
            60,
            (8, 16),
            &no_images,
        );
        assert_eq!(style_of(&laid, "Binary"), Style::default().fg(DIM));
    }

    #[test]
    fn a_diff_block_without_a_known_language_keeps_the_diff_colors() {
        for fence in ["diff", "diff title=example", "diff line=3"] {
            let md = format!("```{fence}\n+let a = 1;\n-let b = 2;\n```");
            let laid = layout(&md, 40, (8, 16), &no_images);
            assert_eq!(
                style_of(&laid, "let a").fg,
                Some(Color::Indexed(2)),
                "{fence}"
            );
            assert_eq!(
                style_of(&laid, "let b").fg,
                Some(Color::Indexed(1)),
                "{fence}"
            );
            assert_eq!(style_of(&laid, "let a").bg, None, "{fence}");
        }
    }

    #[test]
    fn lists_hang_their_text_and_number_from_the_start() {
        assert_eq!(
            draw("3. alpha beta\n4. gamma", 10),
            vec!["3. alpha", "   beta", "4. gamma", ""]
        );
        assert_eq!(draw("- a\n- b", 10), vec!["- a", "- b", ""]);
    }

    #[test]
    fn tables_draw_borders_and_wrap_cells() {
        let rows = draw("| A | B |\n| --- | --- |\n| x | long words here |", 16);
        assert_eq!(rows[0], "┌─┬────────────┐");
        assert_eq!(rows[1], "│A│B           │");
        assert_eq!(rows[3], "│x│long words  │");
        assert_eq!(rows[4], "│ │here        │");
    }

    #[test]
    fn code_keeps_lines_beside_a_rule() {
        assert_eq!(
            draw("```\na = 1\n  b\n```", 20),
            vec!["┃ a = 1", "┃   b", ""]
        );
    }

    #[test]
    fn whole_files_number_their_lines_without_a_rule() {
        assert_eq!(
            draw("```py line=9\na = 1\n\nb = 2\n```", 20),
            vec![" 9   a = 1", "10", "11   b = 2", ""]
        );
    }

    #[test]
    fn a_wrapped_numbered_line_leaves_the_gutter_blank() {
        assert_eq!(
            draw("```line=1\nabcdefghij\n```", 9),
            vec!["1   abcde", "    fghij", ""]
        );
    }

    #[test]
    fn plain_paragraphs_keep_source_positions_across_dropped_spaces_and_hard_breaks() {
        let laid = layout("café   tea  \n水 and more", 5, (8, 16), &no_images);
        let source = laid.text.iter().collect::<String>();
        assert_eq!(source, "café   tea\n水 and more\n");
        let segments: Vec<_> = laid
            .rows
            .iter()
            .flat_map(|row| &row.segs)
            .map(|s| (s.text.as_str(), s.offset))
            .collect();
        assert_eq!(
            segments,
            [
                ("café", Some(0)),
                ("tea", Some(7)),
                ("水", Some(11)),
                ("and", Some(13)),
                ("more", Some(17))
            ]
        );
    }

    #[test]
    fn wrapped_code_keeps_character_offsets_after_wide_glyphs_and_blank_lines() {
        let code = "let 名 = \"🌱\";\n\nfn f() {}";
        let md = format!("```rs line=43\n{code}\n```");
        let laid = layout(&md, 11, (8, 16), &no_images);
        assert_eq!(laid.text.iter().collect::<String>(), format!("{code}\n"));
        let mut offsets = Vec::new();
        for seg in laid.rows.iter().flat_map(|row| &row.segs) {
            if let Some(offset) = seg.offset {
                for (i, ch) in seg.text.chars().enumerate() {
                    assert_eq!(laid.text[offset + i], ch);
                    offsets.push(offset + i);
                }
            }
        }
        let drawn: Vec<_> = code
            .chars()
            .enumerate()
            .filter_map(|(i, c)| (c != '\n').then_some(i))
            .collect();
        assert_eq!(offsets, drawn);
    }

    #[test]
    fn line_numbers_past_the_largest_number_show_the_code_unnumbered() {
        let max = usize::MAX;
        assert_eq!(
            draw(&format!("```line={max}\na\nb\n```"), 20),
            vec!["┃ a", "┃ b", ""]
        );
    }

    #[test]
    fn a_gutter_that_leaves_no_room_for_code_is_dropped() {
        assert_eq!(draw("```line=1\nx\n```", 4), vec!["┃ x", ""]);
    }

    #[test]
    fn tabs_in_code_keep_their_indentation() {
        assert_eq!(
            draw("```\n\tif x {\n\t\ty();\n\t}\n```", 30),
            vec!["┃     if x {", "┃         y();", "┃     }", ""]
        );
        let laid = layout("```\n\ta\n```", 40, (8, 16), &no_images);
        let text: String = laid.text.iter().collect();
        assert_eq!(text, "    a\n");
    }

    fn seg_style(markdown: &str, needle: &str) -> Option<Style> {
        layout(markdown, 80, (8, 16), &no_images)
            .rows
            .iter()
            .flat_map(|row| &row.segs)
            .find(|seg| seg.text.contains(needle))
            .map(|seg| seg.style)
    }

    #[test]
    fn code_is_colored_from_its_fence_or_from_the_source_when_a_pdf_left_it_bare() {
        let keyword = code_style(syntax::Kind::Keyword);
        assert_eq!(seg_style("```rust\nfn main() {}\n```", "fn"), Some(keyword));
        assert_eq!(
            seg_style("```\na = 1\n  b\n```", "a = 1"),
            Some(Style::default())
        );
        assert_eq!(
            seg_style(
                "```\nfor (var i = 0; i < n; i++) {\n    if (x) {\n        go()\n    }\n}\n```",
                "var"
            ),
            Some(keyword)
        );
        let laid = layout("```rust\nfn x\n```", 40, (8, 16), &no_images);
        let text: String = laid.text.iter().collect();
        assert_eq!(text, "fn x\n");
        let seg = laid
            .rows
            .iter()
            .flat_map(|row| &row.segs)
            .find(|seg| seg.text.contains("fn"))
            .unwrap();
        let start = seg.offset.expect("code can be selected");
        assert_eq!(
            laid.text[start..start + seg.text.chars().count()]
                .iter()
                .collect::<String>(),
            seg.text
        );
    }

    #[test]
    fn centered_blocks_center_each_line() {
        let rows = draw("<div align=\"center\">\nab\n*cap*\n</div>", 10);
        assert_eq!(rows, vec!["    ab", "   cap", ""]);
    }

    #[test]
    fn citations_keep_their_brackets_and_links_show_their_url() {
        assert_eq!(
            draw("See [1] and [x](https://e.com).", 60)[0],
            "See [1] and x (https://e.com)."
        );
    }

    #[test]
    fn html_blocks_keep_the_outer_link_policy_for_copied_text() {
        let content =
            r#"<div><p>Read <a href="https://example.org/guide">guide</a> now.</p></div>"#;
        let colors = MarkdownColors::colorful(Colors::DARK);
        let render = |policy| layout_with_colors(content, 80, (8, 16), &no_images, colors, policy);
        let docs = render(LinkUrls::LabelsOnly);
        assert_eq!(
            docs.text.iter().collect::<String>().trim(),
            "Read guide now."
        );
        assert_eq!(
            docs.link_at(5),
            Some(&Link::Url("https://example.org/guide".into()))
        );
        let ordinary = render(LinkUrls::Show);
        assert_eq!(
            ordinary.text.iter().collect::<String>().trim(),
            "Read guide (https://example.org/guide) now."
        );
        assert_eq!(ordinary.text, render(LinkUrls::Hide).text);
    }

    #[test]
    fn hiding_link_urls_preserves_text_offsets_and_url_only_links() {
        let markdown = "[**guide**](../guide.md) then <https://x.dev> or [](../index.md).";
        let colors = MarkdownColors::colorful(Colors::DARK);
        let shown = layout_with_colors(markdown, 80, (8, 16), &no_images, colors, LinkUrls::Show);
        let hidden = layout_with_colors(markdown, 80, (8, 16), &no_images, colors, LinkUrls::Hide);
        let row = &hidden.rows[0];
        let visible: String = row.segs.iter().map(|seg| seg.text.as_str()).collect();
        assert_eq!(visible, "guide then https://x.dev or  (../index.md).");
        assert_eq!(row.segs[0].style.fg, Some(Color::LightCyan));
        assert_eq!(hidden.text, shown.text);
        assert_eq!(hidden.links, shown.links);
        assert_eq!(hidden.link_at(0), Some(&Link::Url("../guide.md".into())));
        let after = row
            .segs
            .iter()
            .find(|seg| seg.text.contains("then"))
            .unwrap();
        assert_eq!(after.offset, Some("guide (../guide.md)".len()));
    }

    #[test]
    fn wikilinks_and_embeds_show_their_labels_as_underlined_text() {
        let input = "[[target]] ![[embed]] ![[asset|caption]] end\n\n# [[path/target|alias]]";
        let doc = crate::markdown::from_converted(
            "Notes".into(),
            input,
            std::path::Path::new("/docs/notes.md"),
        );
        let laid = layout(&doc.source.page(0), 80, (8, 16), &no_images);
        assert_eq!(
            laid.text.iter().collect::<String>(),
            "target embed caption end\nalias\n"
        );
        let underlined: Vec<_> = laid
            .rows
            .iter()
            .flat_map(|row| &row.segs)
            .filter(|seg| seg.style.add_modifier.contains(Modifier::UNDERLINED))
            .map(|seg| seg.text.as_str())
            .collect();
        assert_eq!(underlined, ["target", "embed", "caption", "alias"]);
        assert!(laid.figures.is_empty());
    }

    #[test]
    fn links_know_where_they_point_and_what_text_they_cover() {
        let laid = layout(
            "See [the **docs**](https://x.dev) and [[notes/plan|the plan]], ![[sketch]] or [top](#top).",
            80,
            (8, 16),
            &no_images,
        );
        let text: String = laid.text.iter().collect();
        let spans: Vec<(&str, &Link)> = laid
            .links
            .iter()
            .map(|(span, link)| {
                let start = text.char_indices().nth(span.start).map_or(0, |(i, _)| i);
                let end = text
                    .char_indices()
                    .nth(span.end)
                    .map_or(text.len(), |(i, _)| i);
                (&text[start..end], link)
            })
            .collect();
        assert_eq!(
            spans,
            [
                (
                    "the docs (https://x.dev)",
                    &Link::Url("https://x.dev".into())
                ),
                ("the plan", &Link::Note("notes/plan".into())),
                ("sketch", &Link::Note("sketch".into())),
                ("top", &Link::Url("#top".into())),
            ]
        );
        let plain = text.find("See").expect("plain text");
        assert_eq!(laid.link_at(plain), None);
        let at = text[..text.find("plan").expect("label")].chars().count();
        assert_eq!(laid.link_at(at), Some(&Link::Note("notes/plan".into())));
    }

    #[test]
    fn page_text_offsets_point_at_the_drawn_characters() {
        let laid = layout("Hello world\n\nNext", 6, (8, 16), &no_images);
        let text: String = laid.text.iter().collect();
        assert_eq!(text, "Hello world\nNext\n");
        let world = &laid.rows[1].segs[0];
        assert_eq!((world.text.as_str(), world.offset), ("world", Some(6)));
    }

    #[test]
    fn footnotes_keep_their_label_in_text_and_hang_beside_it() {
        assert_eq!(
            draw("Fact[^1].\n\n[^1]: Source here.", 40),
            vec!["Fact[1].", "", "[1] Source here.", ""]
        );
    }

    #[test]
    fn alerts_show_their_kind_and_quotes_a_bar() {
        assert_eq!(
            draw("> [!WARNING]\n> Hot.", 20),
            vec!["│ Warning", "│ Hot.", ""]
        );
        assert_eq!(draw("> said", 20), vec!["│ said", ""]);
    }

    #[test]
    fn definitions_sit_under_their_term() {
        assert_eq!(draw("Term\n: Meaning", 20), vec!["Term", "    Meaning", ""]);
    }

    #[test]
    fn math_keeps_its_source_and_br_breaks_the_line() {
        assert_eq!(
            draw("Area $a^2$ here<br>next", 40),
            vec!["Area $a^2$ here", "next", ""]
        );
    }

    #[test]
    fn html_blocks_are_read_as_markdown() {
        assert_eq!(
            draw(
                "<details>\n<summary>More</summary>\n<p>Hidden <b>text</b></p>\n</details>",
                40
            )[..2],
            ["More", ""]
        );
        let sizes = |_: &str| Some(ImageSize::from((160, 80)));
        let laid = layout(
            "<p align=\"center\"><img src=\"leaf-image:0\"></p>",
            40,
            (8, 16),
            &sizes,
        );
        assert_eq!(laid.figures.len(), 1);
    }

    #[test]
    fn images_alone_in_a_paragraph_hold_space_as_figures() {
        let sizes = |_: &str| Some(ImageSize::from((160, 80)));
        let laid = layout("![](leaf-image:a)", 76, (8, 16), &sizes);
        assert_eq!(
            laid.figures,
            vec![Figure {
                href: "leaf-image:a".into(),
                link: None,
                top: 1,
                x: 28,
                cols: 20,
                rows: 5
            }]
        );
        assert_eq!(laid.rows.len(), 1 + 5 + 1);
    }

    #[test]
    fn a_linked_image_among_text_keeps_its_destination_as_text() {
        let url = "https://example.com";
        let markdown = format!("See [![badge](badge.png)]({url}) for more.");
        let laid = layout(&markdown, 80, (8, 16), &no_images);
        let text: String = laid.text.iter().collect();
        let offset = text.find(url).unwrap();
        assert!(laid.figures.is_empty());
        assert_eq!(laid.link_at(offset), Some(&Link::Url(url.into())));
    }

    #[test]
    fn pages_fill_the_column_uncapped_and_narrow_pages_take_their_share() {
        let page = |pixels| ImageSize {
            pixels,
            kind: ImageKind::Page,
        };
        let cap = crate::config::DEFAULT_MAX_IMAGE_ROWS;
        // A portrait page is as tall as its width makes it, past a figure's cap.
        let (cols, rows) = image_cells(
            76,
            page((PAGE_PIXELS, PAGE_PIXELS * 1294 / 1000)),
            (8, 16),
            cap,
        );
        assert_eq!(cols, 76);
        assert!(rows > cap, "{rows}");
        // Widening the column zooms it.
        assert_eq!(
            image_cells(152, page((PAGE_PIXELS, PAGE_PIXELS)), (8, 16), cap).0,
            152
        );
        // Half a page wide takes half the column.
        assert_eq!(
            image_cells(76, page((PAGE_PIXELS / 2, 100)), (8, 16), cap).0,
            38
        );
        // A figure keeps its cap.
        let figure = ImageSize::from((PAGE_PIXELS, PAGE_PIXELS * 2));
        assert_eq!(image_cells(76, figure, (8, 16), cap).1, cap);
    }

    #[test]
    fn max_image_rows_caps_figures_and_not_pages() {
        let figure = ImageSize::from((160, 2000));
        for (cap, expected) in [(0, 1), (5, 5), (28, 28), (80, 80)] {
            assert_eq!(image_cells(76, figure, (8, 16), cap), (20, expected));
        }
        let page = ImageSize {
            pixels: (PAGE_PIXELS, PAGE_PIXELS),
            kind: ImageKind::Page,
        };
        let capped = image_cells(76, page, (8, 16), 1);
        assert!(capped.1 > 28, "{}", capped.1);
        assert_eq!(capped, image_cells(76, page, (8, 16), 28));
    }

    #[test]
    fn display_math_stops_at_max_image_rows() {
        let sizes = |_: &str| Some(ImageSize::from((80, 4000)));
        let lay_out = |max_image_rows| {
            layout_reader(
                "$$x$$",
                76,
                (8, 16),
                &sizes,
                MarkdownColors::uniform(Colors::DARK),
                LinkUrls::Show,
                None,
                max_image_rows,
            )
        };
        assert_eq!(
            lay_out(crate::config::DEFAULT_MAX_IMAGE_ROWS).figures[0].rows,
            28
        );
        assert_eq!(lay_out(100).figures[0].rows, 100);
    }

    fn plain_cells(text: &str) -> Vec<Cell<'static>> {
        text.chars()
            .enumerate()
            .map(|(i, c)| Cell::Text(c, Style::default(), Some(i)))
            .collect()
    }

    fn wrapped(text: &str, width: u16, wrap: Wrap) -> Vec<String> {
        wrap_cells(&plain_cells(text), width, wrap)
            .iter()
            .map(|line| {
                line.iter()
                    .map(|c| match c {
                        Cell::Text(ch, ..) => *ch,
                        Cell::Math(_) => unreachable!("plain text"),
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn word_wrap_drops_spaces_at_breaks_and_keeps_them_between_words() {
        assert_eq!(
            wrapped("  one  two three", 8, Wrap::Word),
            vec!["one  two", "three"]
        );
        // Spaces that end a line still fit on it; ones that don't open an empty line.
        assert_eq!(wrapped("one ", 4, Wrap::Word), vec!["one "]);
        assert_eq!(wrapped("one  ", 4, Wrap::Word), vec!["one", ""]);
        assert_eq!(wrapped("a\n\nb", 9, Wrap::Word), vec!["a", "", "b"]);
    }

    #[test]
    fn word_wrap_breaks_only_a_word_too_wide_for_a_line() {
        assert_eq!(
            wrapped("to abcdefghij ok", 4, Wrap::Word),
            vec!["to", "abcd", "efgh", "ij", "ok"]
        );
        // Wide characters take two columns.
        assert_eq!(wrapped("漢字 漢字", 5, Wrap::Word), vec!["漢字", "漢字"]);
        assert_eq!(wrapped("漢字漢", 5, Wrap::Word), vec!["漢字", "漢"]);
    }

    #[test]
    fn char_wrap_breaks_anywhere_and_keeps_every_character() {
        assert_eq!(wrapped("ab cd ef", 3, Wrap::Char), vec!["ab ", "cd ", "ef"]);
        assert_eq!(wrapped("", 3, Wrap::Char), vec![""]);
    }

    #[test]
    fn wrapped_lines_keep_their_cells_offsets() {
        let cells = plain_cells("one two three");
        let lines = wrap_cells(&cells, 7, Wrap::Word);
        let starts: Vec<Option<usize>> = lines
            .iter()
            .map(|l| match l[0] {
                Cell::Text(_, _, offset) => offset,
                Cell::Math(_) => unreachable!("plain text"),
            })
            .collect();
        assert_eq!(starts, vec![Some(0), Some(8)]);
    }

    #[test]
    fn segments_split_on_style_offset_gaps_and_decorations() {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let line: Vec<Cell> = vec![
            Cell::Text('a', Style::default(), Some(0)),
            Cell::Text('b', Style::default(), Some(1)),
            Cell::Text('c', bold, Some(2)),
            Cell::Text('d', bold, Some(5)),
            Cell::Text('漢', bold, Some(6)),
            Cell::Text('-', bold, None),
            Cell::Text('-', bold, None),
            Cell::Text('e', bold, Some(7)),
        ];
        let got: Vec<(u16, String, Option<usize>)> = segs(&line, 3)
            .into_iter()
            .map(|s| (s.x, s.text, s.offset))
            .collect();
        assert_eq!(
            got,
            vec![
                (3, "ab".into(), Some(0)),
                (5, "c".into(), Some(2)),
                (6, "d漢".into(), Some(5)),
                (9, "--".into(), None),
                (11, "e".into(), Some(7)),
            ]
        );
        assert_eq!(segs(&[], 0), vec![]);
    }

    #[test]
    fn an_image_inside_text_leaves_no_mark_in_the_page_text() {
        let laid = layout("see ![a](x.png) here", 40, (8, 16), &no_images);
        let text: String = laid.text.iter().collect();
        assert_eq!(text, "see  here\n");
        assert!(laid.figures.is_empty());
    }

    #[test]
    fn headings_are_numbered_in_the_order_they_are_drawn() {
        let laid = layout(
            "# One\n\n> ## In a quote\n\n- ### In a list\n\n<div align=\"center\">\n#### Centered\n</div>",
            40,
            (8, 16),
            &no_images,
        );
        let told: Vec<(usize, u8, &str)> = laid
            .headings
            .iter()
            .map(|heading| (heading.index, heading.level, heading.title.as_str()))
            .collect();
        assert_eq!(
            told,
            [
                (0, 1, "One"),
                (1, 2, "In a quote"),
                (2, 3, "In a list"),
                (3, 4, "Centered"),
            ]
        );
    }

    #[test]
    fn a_heading_with_an_image_in_it_is_named_by_its_words_alone() {
        let laid = layout(
            "# ![icon](icon.png) Title\n\nwords",
            40,
            (8, 16),
            &no_images,
        );
        assert_eq!(laid.headings[0].title, "Title");
    }

    #[test]
    fn buffered_text_has_its_own_markdown_position_around_display_math() {
        let source = "Before $$x$$ after";
        let laid = layout(source, 60, (8, 16), &|_| None);
        let starts: Vec<_> = laid.markdown_blocks.iter().map(|&(_, byte)| byte).collect();
        assert_eq!(starts.len(), 3, "{starts:?}");
        assert_eq!(starts[0], 0);
        assert!(source[starts[1]..].starts_with("$$x$$"));
        assert_eq!(source[starts[2]..].trim(), "after");
    }

    #[test]
    fn a_title_the_big_letters_cant_spell_is_drawn_as_text() {
        let rows = draw("# 示範 Demo\n\nAfter", 40);
        // The test grid pads each wide character with a blank cell.
        assert!(
            rows.iter()
                .any(|row| row.contains('示') && row.contains("Demo")),
            "{rows:?}"
        );
    }

    #[test]
    fn short_fallback_headings_preserve_existing_text_offsets() {
        for heading in ["示範", "Straße", "![icon](icon.png) Title"] {
            let markdown = format!("# {heading}\n\nAfter");
            let laid = layout(&markdown, 60, (8, 16), &|_| None);
            assert_eq!(laid.text.iter().collect::<String>(), "After\n");
            assert!(
                laid.rows
                    .iter()
                    .flat_map(|row| &row.segs)
                    .all(|seg| !seg.text.contains(IMAGE_MARK))
            );
            assert!(laid.locate(0).0 > laid.headings[0].row);
        }
    }

    #[test]
    fn a_heading_is_recorded_at_the_row_it_starts_on() {
        // A short title is drawn as big letters, which the page text leaves out.
        let laid = layout("# Hi\n\nAfter", 40, (8, 16), &no_images);
        let hi = laid.heading(0).expect("the heading is numbered");
        assert_eq!((hi.level, hi.title.as_str(), hi.row), (1, "Hi", 1));
        assert_eq!(draw("# Hi\n\nAfter", 40)[hi.row], "█ █ █");
        // A long one is an ordinary row of text.
        let laid = layout(
            "## A long enough title to wrap\n\nAfter",
            40,
            (8, 16),
            &no_images,
        );
        let sub = laid.heading(0).expect("the heading is numbered");
        assert_eq!(sub.title, "A long enough title to wrap");
        assert!(draw("## A long enough title to wrap\n\nAfter", 40)[sub.row].starts_with("A long"));
        assert_eq!(laid.heading(1), None);
    }

    #[test]
    fn proportional_h1_keeps_the_same_offsets_across_widths() {
        let md = "# ABCDEFG\n\nBody text continues.";
        let narrow = layout_reader(
            md,
            20,
            (8, 16),
            &no_images,
            MarkdownColors::uniform(Colors::DARK),
            LinkUrls::Show,
            Some("Georgia"),
            crate::config::DEFAULT_MAX_IMAGE_ROWS,
        );
        let wide = layout_reader(
            md,
            76,
            (8, 16),
            &no_images,
            MarkdownColors::uniform(Colors::DARK),
            LinkUrls::Show,
            Some("Georgia"),
            crate::config::DEFAULT_MAX_IMAGE_ROWS,
        );
        assert_eq!(narrow.text, wide.text);
        assert_eq!(
            narrow.text.iter().collect::<String>(),
            "ABCDEFG\nBody text continues.\n"
        );
    }

    #[test]
    fn oversized_inline_math_fallback_stays_on_the_terminal_path() {
        let big_tex = "x".repeat(16_385);
        let md = format!("Before ${big_tex}$ after\n\nPlain text");
        let laid = layout_reader(
            &md,
            80,
            (8, 16),
            &no_images,
            MarkdownColors::uniform(Colors::DARK),
            LinkUrls::Show,
            Some("Georgia"),
            crate::config::DEFAULT_MAX_IMAGE_ROWS,
        );
        let math_row = laid
            .rows
            .iter()
            .position(|row| row.segs.iter().any(|seg| seg.text.contains("Before")))
            .expect("inline math fallback row");
        assert!(!laid.font_rows.contains_key(&math_row));
        let plain_row = laid
            .rows
            .iter()
            .position(|row| row.segs.iter().any(|seg| seg.text.contains("Plain")))
            .expect("plain paragraph row");
        assert!(laid.font_rows.contains_key(&plain_row));
    }

    #[test]
    fn code_and_tables_use_a_monospaced_reader_font_in_their_terminal_columns() {
        let Some(mono) = ["Menlo", "DejaVu Sans Mono", "Liberation Mono"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let md = "```\nleaf open notes.md   # read\nleaf                 # pick\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |";
        let reader = |family| {
            layout_reader(
                md,
                60,
                (8, 16),
                &no_images,
                MarkdownColors::uniform(Colors::DARK),
                LinkUrls::Show,
                family,
                crate::config::DEFAULT_MAX_IMAGE_ROWS,
            )
        };
        let terminal = reader(None);
        let font = reader(Some(mono));
        assert_eq!(font.text, terminal.text);
        let text: String = font.text.iter().collect();
        for (n, _) in text.match_indices('#').chain(text.match_indices('2')) {
            let (row, col) = terminal.locate(n);
            assert_eq!(font.locate(n), (row, col), "offset {n} stays in its column");
            assert!(
                font.font_rows.contains_key(&row),
                "row {row} uses the reader font"
            );
        }
        // The code's rule stays out of the text but is drawn with it.
        let first = &font.font_rows[&0];
        assert_eq!(first.left, 0.0);
        assert!(first.clusters.first().is_some_and(|c| c.source.is_none()));
    }

    #[test]
    fn code_and_tables_stay_in_the_terminal_font_when_the_reader_font_is_proportional() {
        let Some(serif) = ["Georgia", "DejaVu Serif", "Liberation Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let md = "Some prose.\n\n```\nleaf open notes.md\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |";
        let laid = layout_reader(
            md,
            60,
            (8, 16),
            &no_images,
            MarkdownColors::uniform(Colors::DARK),
            LinkUrls::Show,
            Some(serif),
            crate::config::DEFAULT_MAX_IMAGE_ROWS,
        );
        let text: String = laid.text.iter().collect();
        let row_of = |needle: &str| laid.locate(text.find(needle).expect("in the text")).0;
        assert!(laid.font_rows.contains_key(&row_of("prose")));
        assert!(!laid.font_rows.contains_key(&row_of("notes.md")));
        assert!(!laid.font_rows.contains_key(&row_of("2")));
    }
}
