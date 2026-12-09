//! The design canvas's panels, drawn as terminal text around the picture
//! of the canvas: a title row, a status row, and a panel above the status
//! row for the selected layer, its CSS, the keys, messages and the comment
//! box. They take the terminal's font and theme because the terminal draws
//! them, while WebKit draws only the designs (`browserview`).
//!
//! The canvas page (`src/design/canvas.html`) still decides what they say:
//! it sends its state as a `ui` message whenever that changes. The comment
//! box is the one part leaf runs itself, since the terminal takes the
//! typing. Saving or cancelling it goes back to the page as a reply.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use crossterm::event::{KeyEvent, KeyEventKind};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use serde::Deserialize;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::mono::Rgb;
use crate::render::DIM;
use crate::textbox::{Edit, TextBox};

/// Rows above and below the picture that always hold text.
pub const TOP: u16 = 1;
pub const BOTTOM: u16 = 1;

const ACCENT: Color = Color::Indexed(12);
/// How long a message stays, and an error message.
const TOAST: Duration = Duration::from_secs(4);
const TOAST_BAD: Duration = Duration::from_secs(9);
/// The most comment lines the box shows at once.
const BOX_LINES: usize = 6;

/// What the page shows, as it last said.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Ui {
    title: String,
    live: bool,
    /// Beside the title: "offline", "file missing", "Connecting…".
    state: String,
    zoom: u32,
    /// Comments not yet sent.
    open: usize,
    agent: Option<String>,
    card: Option<Card>,
    help: bool,
    banner: Option<Banner>,
    toast: Option<Toast>,
    compose: Option<Compose>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Card {
    title: String,
    size: String,
    path: String,
    rows: Vec<CardRow>,
    /// The CSS that applies, when the person asked for it with `i`.
    css: Option<Vec<CssLine>>,
    /// Comments already on this layer.
    notes: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
struct CardRow {
    k: String,
    v: String,
    token: Option<String>,
    /// A CSS color to show a swatch of.
    color: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
struct CssLine {
    text: String,
    /// A selector line, or a declaration another one beats.
    selector: bool,
    over: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Banner {
    text: String,
    warn: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Toast {
    /// New for each message, so the same words said twice show twice.
    id: u64,
    text: String,
    bad: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Compose {
    /// New each time the page opens the box.
    id: u64,
    /// What the comment is on, such as "On Bio · Take 1".
    on: String,
    text: String,
    /// Editing a saved comment, which an empty box deletes.
    existing: bool,
}

/// The terminal's own colors, for the canvas behind the designs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    pub background: Rgb,
    pub foreground: Rgb,
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// Not the panels' key: it goes to the page.
    Page,
    /// The panels took it.
    Taken,
    /// The panels took it and have this reply for the page.
    Reply(String),
}

#[derive(Debug, Default)]
pub struct Chrome {
    ui: Ui,
    /// The comment box, by the page's `compose.id`.
    editing: Option<(u64, TextBox)>,
    toast: Option<(Toast, Instant)>,
    seen_toast: Option<u64>,
    colors: Option<Colors>,
    /// The colors went to the page.
    themed: bool,
    /// Rows the panel covered when last drawn, to clear when it shrinks.
    covered: u16,
    changed: bool,
    /// Every row gets drawn next time, the picture's as blanks, so text
    /// left from an earlier size goes.
    full: bool,
}

impl Chrome {
    pub fn new(colors: Option<Colors>) -> Self {
        Chrome {
            colors,
            changed: true,
            ..Chrome::default()
        }
    }

    /// Takes a `ui` message from the page, `{"design":{"ui":{…}}}`. Returns
    /// `None` for any other request, which leaf answers as before. The
    /// `Some` holds a reply for the page, when there's one to send.
    pub fn take(&mut self, line: &str) -> Option<Option<String>> {
        #[derive(Deserialize)]
        struct Message {
            design: Inner,
        }
        #[derive(Deserialize)]
        struct Inner {
            ui: Ui,
        }
        // Cheap test first: most requests aren't this one.
        if !line.contains("\"ui\"") {
            return None;
        }
        let ui = serde_json::from_str::<Message>(line).ok()?.design.ui;
        self.show(ui);
        Some(self.theme())
    }

    /// The terminal's colors for the page, once, after it first speaks.
    fn theme(&mut self) -> Option<String> {
        if self.themed {
            return None;
        }
        self.themed = true;
        let colors = self.colors?;
        let hex = |[r, g, b]: Rgb| format!("#{r:02x}{g:02x}{b:02x}");
        Some(
            json!({"design": {"theme": {
                "background": hex(colors.background),
                "foreground": hex(colors.foreground),
            }}})
            .to_string(),
        )
    }

    fn show(&mut self, ui: Ui) {
        match (&ui.compose, &self.editing) {
            (Some(compose), Some((id, _))) if compose.id == *id => {}
            (Some(compose), _) => self.editing = Some((compose.id, TextBox::with(&compose.text))),
            (None, _) => self.editing = None,
        }
        if let Some(toast) = &ui.toast
            && self.seen_toast != Some(toast.id)
        {
            self.seen_toast = Some(toast.id);
            self.toast = (!toast.text.is_empty()).then(|| (toast.clone(), Instant::now()));
        }
        if ui != self.ui {
            self.ui = ui;
            self.changed = true;
        }
    }

    pub fn set_colors(&mut self, colors: Option<Colors>) {
        self.colors = colors;
    }

    /// Draw everything again, as after a resize.
    pub fn touch(&mut self) {
        self.changed = true;
        self.full = true;
    }

    /// Whether the comment box has the keys.
    pub fn typing(&self) -> bool {
        self.editing.is_some()
    }

    pub fn key(&mut self, key: &KeyEvent) -> Key {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return if self.typing() { Key::Taken } else { Key::Page };
        }
        let Some((_, text)) = self.editing.as_mut() else {
            return Key::Page;
        };
        self.changed = true;
        match text.key(key) {
            Edit::Typed => Key::Taken,
            Edit::Save => {
                // The page closes the box once it has kept the comment, or
                // leaves it open with a message when it can't.
                Key::Reply(json!({"design": {"note": {"text": text.text()}}}).to_string())
            }
            Edit::Cancel => {
                self.editing = None;
                Key::Reply(json!({"design": {"note": {"cancel": true}}}).to_string())
            }
        }
    }

    /// Pasted text, which the comment box takes while it's open.
    pub fn paste(&mut self, pasted: &str) -> bool {
        let Some((_, text)) = self.editing.as_mut() else {
            return false;
        };
        text.insert(pasted);
        self.changed = true;
        true
    }

    /// Whether the panels need drawing: they changed, or a message ran out.
    pub fn due(&mut self) -> bool {
        if let Some((toast, at)) = &self.toast {
            let shown = if toast.bad { TOAST_BAD } else { TOAST };
            if at.elapsed() >= shown {
                self.toast = None;
                self.changed = true;
            }
        }
        self.changed
    }

    /// Rows above the status row that the panel covers, which the picture
    /// leaves free.
    pub fn covers(&self, cols: u16, rows: u16) -> u16 {
        let lines = self.panel(cols);
        u16::try_from(lines.len())
            .unwrap_or(u16::MAX)
            .min(self.most_panel_rows(rows))
    }

    fn most_panel_rows(&self, rows: u16) -> u16 {
        // The picture keeps at least a few rows, and half the pane at most
        // goes to the panel.
        (rows.saturating_sub(TOP + BOTTOM) / 2).max(3)
    }

    /// Draws the title row, the status row and the panel. Rows the panel
    /// covered last time and doesn't now are cleared for the picture.
    pub fn draw(&mut self, out: &mut impl Write, cols: u16, rows: u16) -> io::Result<()> {
        if cols == 0 || rows < TOP + BOTTOM + 1 {
            return Ok(());
        }
        let area = Rect::new(0, 0, cols, rows);
        let mut buffer = Buffer::empty(area);
        self.title_row(cols)
            .render(Rect::new(0, 0, cols, 1), &mut buffer);
        self.status_row(cols)
            .render(Rect::new(0, rows - 1, cols, 1), &mut buffer);
        let panel = self.panel(cols);
        let height = self.covers(cols, rows);
        let top = rows - BOTTOM - height;
        // When the panel is cut short, its first lines go: they're the
        // heading, and the last ones hold the keys and the cursor.
        let skip = panel.len().saturating_sub(usize::from(height));
        Paragraph::new(panel.into_iter().skip(skip).collect::<Vec<_>>())
            .render(Rect::new(0, top, cols, height), &mut buffer);
        // Rows the panel let go of are blanked; the picture covers them
        // again on its next flush.
        let freed = self.covered.saturating_sub(height);
        self.covered = height;
        let drawn: Vec<u16> = if std::mem::take(&mut self.full) {
            (0..rows).collect()
        } else {
            let mut drawn = vec![0, rows - 1];
            drawn.extend(top.saturating_sub(freed)..rows - BOTTOM);
            drawn
        };
        let buffer = &buffer;
        let cells = drawn.iter().flat_map(|&y| {
            (0..cols).filter_map(move |x| buffer.cell((x, y)).map(|cell| (x, y, cell)))
        });
        let mut backend = CrosstermBackend::new(&mut *out);
        backend.draw(cells)?;
        Backend::flush(&mut backend)?;
        self.changed = false;
        Ok(())
    }

    /// The design's name on the left; on the right, how many comments wait
    /// to be sent, when some do.
    fn title_row(&self, cols: u16) -> Line<'static> {
        let ui = &self.ui;
        let dot = Style::new().fg(if ui.live { Color::Green } else { DIM });
        let title = if ui.title.is_empty() {
            "leaf design"
        } else {
            &ui.title
        };
        let mut left = vec![
            Span::styled(" ● ", dot),
            Span::styled(title.to_owned(), Style::new().add_modifier(Modifier::BOLD)),
        ];
        if !ui.state.is_empty() {
            left.push(Span::styled(
                format!("  {}", ui.state),
                Style::new().fg(DIM),
            ));
        }
        let right = if ui.open > 0 {
            vec![
                Span::styled(ui.open.to_string(), Style::new().fg(ACCENT)),
                Span::styled(" to send · S ", Style::new().fg(DIM)),
            ]
        } else {
            Vec::new()
        };
        spread(left, right, cols)
    }

    /// The keys for what's in front of the person, and the zoom.
    fn status_row(&self, cols: u16) -> Line<'static> {
        let hint = |text: &str| Span::styled(format!(" {text}"), Style::new().fg(DIM));
        let left = match &self.ui.banner {
            Some(banner) => Span::styled(
                format!(" {}", banner.text),
                Style::new().fg(if banner.warn {
                    Color::Yellow
                } else {
                    Color::Red
                }),
            ),
            None if self.typing() => {
                let existing = self.ui.compose.as_ref().is_some_and(|c| c.existing);
                hint(if existing {
                    "enter save · alt+enter new line · esc cancel · save it empty to delete"
                } else {
                    "enter save · alt+enter new line · esc cancel"
                })
            }
            None if self.ui.help => hint("any key closes"),
            None if self.ui.card.is_some() => hint("c comment · i css · y copy · esc up"),
            None => hint("click a layer · scroll to zoom · ? keys"),
        };
        let zoom = Span::styled(format!("{}% ", self.ui.zoom), Style::new().fg(DIM));
        spread(vec![left], vec![zoom], cols)
    }

    /// The panel's lines, top to bottom: a message, then the comment box,
    /// the keys or the selected layer.
    fn panel(&self, cols: u16) -> Vec<Line<'static>> {
        let width = usize::from(cols);
        let mut lines = Vec::new();
        if let Some((toast, _)) = &self.toast {
            let style = if toast.bad {
                Style::new().fg(Color::Red)
            } else {
                Style::new()
            };
            for line in textwrap(&toast.text, width.saturating_sub(2)) {
                lines.push(Line::from(Span::styled(format!(" {line}"), style)));
            }
        }
        if let (Some((_, text)), Some(compose)) = (&self.editing, &self.ui.compose) {
            lines.push(Line::from(Span::styled(
                format!(" {}", fit(&compose.on, width.saturating_sub(2))),
                Style::new().fg(DIM),
            )));
            lines.extend(box_lines(text, width.saturating_sub(4)));
        } else if self.ui.help {
            for (keys, what) in HELP {
                lines.push(Line::from(vec![
                    Span::raw(format!(" {keys:<10}")),
                    Span::styled(what.to_owned(), Style::new().fg(DIM)),
                ]));
            }
        } else if let Some(card) = &self.ui.card {
            lines.extend(card_lines(card, width));
        }
        lines
    }
}

const HELP: [(&str, &str); 12] = [
    ("drag", "pan"),
    ("scroll", "zoom, also + and -"),
    ("0 1 f", "fit all, actual size, fit the selection"),
    ("] [", "next or previous artboard"),
    ("click", "select a layer"),
    (
        "esc",
        "select its parent; enter its first child, tab the next",
    ),
    ("i", "its CSS"),
    ("y Y", "copy its HTML or selector"),
    ("c", "comment on it"),
    ("pin", "click a comment's pin to edit or delete it"),
    ("S", "send the comments to the agent"),
    ("q", "close"),
];

/// The selected layer: its name and size, then its properties on as few
/// lines as fit, each showing its token where it has one.
fn card_lines(card: &Card, width: usize) -> Vec<Line<'static>> {
    let mut head = vec![
        Span::styled(
            format!(" {}", card.title),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  {}", card.size), Style::new().fg(DIM)),
    ];
    if card.notes > 0 {
        let plural = if card.notes == 1 { "" } else { "s" };
        head.push(Span::styled(
            format!("  · {} comment{plural}", card.notes),
            Style::new().fg(DIM),
        ));
    }
    let mut lines = vec![Line::from(head)];
    let items: Vec<Vec<Span<'static>>> = card.rows.iter().map(property).collect();
    lines.extend(pack(items, width));
    for css in card.css.iter().flatten() {
        let style = if css.selector {
            Style::new().fg(DIM)
        } else if css.over {
            Style::new().fg(DIM).add_modifier(Modifier::CROSSED_OUT)
        } else {
            Style::new()
        };
        let indent = if css.selector { " " } else { "   " };
        lines.push(Line::from(Span::styled(
            format!("{indent}{}", fit(&css.text, width.saturating_sub(4))),
            style,
        )));
    }
    lines
}

/// One property as `name value`: a swatch for a color, and the token in
/// place of the value when one sets it.
fn property(row: &CardRow) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(
        format!("{} ", row.k.to_lowercase()),
        Style::new().fg(DIM),
    )];
    if let Some([r, g, b]) = row.color.as_deref().and_then(css_rgb) {
        spans.push(Span::styled("■ ", Style::new().fg(Color::Rgb(r, g, b))));
    }
    spans.push(match &row.token {
        Some(token) => Span::styled(format!("--{token}"), Style::new().fg(ACCENT)),
        None => Span::raw(fit(&row.v, 40)),
    });
    spans
}

/// `items` side by side, three spaces apart, starting a new line when the
/// next one doesn't fit in `width`.
fn pack(items: Vec<Vec<Span<'static>>>, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut line: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for item in items {
        let size: usize = item.iter().map(|span| span.content.width()).sum();
        if !line.is_empty() && used + 3 + size > width {
            lines.push(Line::from(std::mem::take(&mut line)));
            used = 0;
        }
        let gap = if line.is_empty() { " " } else { "   " };
        used += gap.width() + size;
        line.push(Span::raw(gap));
        line.extend(item);
    }
    if !line.is_empty() {
        lines.push(Line::from(line));
    }
    lines
}

/// `left` and `right` on one line of `cols`, with the space between.
fn spread(mut left: Vec<Span<'static>>, right: Vec<Span<'static>>, cols: u16) -> Line<'static> {
    let width =
        |spans: &[Span<'static>]| -> usize { spans.iter().map(|s| s.content.width()).sum() };
    let room = usize::from(cols).saturating_sub(width(&right) + 1);
    if width(&left) > room {
        let text: String = left.iter().map(|s| s.content.as_ref()).collect();
        let style = left.last().map_or(Style::new(), |s| s.style);
        left = vec![Span::styled(fit(&text, room), style)];
    }
    let gap = room.saturating_sub(width(&left)) + 1;
    left.push(Span::raw(" ".repeat(gap)));
    left.extend(right);
    Line::from(left)
}

/// The comment box's text, with the cursor drawn as a reversed cell.
fn box_lines(text: &TextBox, width: usize) -> Vec<Line<'static>> {
    let (wrapped, cursor_line) = text.wrap(width);
    let first = (cursor_line + 1).saturating_sub(BOX_LINES);
    let chars = text.chars();
    wrapped
        .iter()
        .enumerate()
        .skip(first)
        .take(BOX_LINES)
        .map(|(_, &(start, end))| {
            let mut spans = vec![Span::styled(" ▎ ", Style::new().fg(ACCENT))];
            for (at, ch) in chars[start..end].iter().enumerate() {
                let style = if start + at == text.cursor() {
                    Style::new().add_modifier(Modifier::REVERSED)
                } else {
                    Style::new()
                };
                spans.push(Span::styled(ch.to_string(), style));
            }
            if text.cursor() == end {
                spans.push(Span::styled(
                    " ",
                    Style::new().add_modifier(Modifier::REVERSED),
                ));
            }
            Line::from(spans)
        })
        .collect()
}

/// `text` on one line of at most `width` columns, cut with … at the end.
fn fit(text: &str, width: usize) -> String {
    let text = text.replace(['\n', '\t'], " ");
    if text.width() <= width {
        return text;
    }
    let mut out = String::new();
    for ch in text.chars() {
        if out.width() + ch.to_string().width() + 1 > width {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// `text` broken into lines of at most `width` columns, at spaces where it
/// can be.
fn textwrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let gap = usize::from(!line.is_empty());
            if line.width() + gap + word.width() > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
            while line.width() > width {
                let cut: String = fit(&line, width + 1).trim_end_matches('…').to_owned();
                let rest = line[cut.len()..].to_owned();
                lines.push(cut);
                line = rest;
            }
        }
        lines.push(line);
    }
    lines
}

/// The color in a computed CSS color, `rgb(…)` or `rgba(…)`, when it's
/// opaque enough to show.
fn css_rgb(color: &str) -> Option<Rgb> {
    let inner = color
        .trim()
        .strip_prefix("rgba(")
        .or_else(|| color.trim().strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<f32> = inner
        .split([',', ' ', '/'])
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    if parts.len() < 3 || parts.get(3).is_some_and(|alpha| *alpha < 0.05) {
        return None;
    }
    let channel = |value: f32| value.round().clamp(0.0, 255.0) as u8;
    Some([channel(parts[0]), channel(parts[1]), channel(parts[2])])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    fn ui(chrome: &mut Chrome, ui: serde_json::Value) -> Option<Option<String>> {
        chrome.take(&json!({"design": {"ui": ui}}).to_string())
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn other_requests_are_left_for_leaf_to_answer() {
        let mut chrome = Chrome::new(None);
        assert_eq!(chrome.take(r#"{"design":{"load":{"since":null}}}"#), None);
        assert_eq!(ui(&mut chrome, json!({"title": "Cards"})), Some(None));
    }

    #[test]
    fn the_terminal_colors_go_to_the_page_once_it_first_speaks() {
        let mut chrome = Chrome::new(Some(Colors {
            background: [16, 16, 18],
            foreground: [240, 240, 240],
        }));
        let reply = ui(&mut chrome, json!({})).flatten().expect("a theme");
        assert!(reply.contains("#101012") && reply.contains("#f0f0f0"));
        assert_eq!(ui(&mut chrome, json!({})), Some(None));
    }

    #[test]
    fn the_comment_box_takes_the_keys_and_saves_its_text_to_the_page() {
        let mut chrome = Chrome::new(None);
        assert_eq!(chrome.key(&press(KeyCode::Char('c'))), Key::Page);
        ui(
            &mut chrome,
            json!({"compose": {"id": 1, "on": "On Bio", "text": ""}}),
        );
        assert!(chrome.typing());
        assert_eq!(chrome.key(&press(KeyCode::Char('h'))), Key::Taken);
        assert!(chrome.paste("i there"));
        let Key::Reply(reply) = chrome.key(&press(KeyCode::Enter)) else {
            panic!("enter saves");
        };
        assert_eq!(reply, r#"{"design":{"note":{"text":"hi there"}}}"#);
        // The page saying the same box is open keeps what was typed.
        ui(
            &mut chrome,
            json!({"compose": {"id": 1, "on": "On Bio", "text": ""}}),
        );
        assert_eq!(
            chrome.editing.as_ref().map(|(_, t)| t.text()),
            Some("hi there".into())
        );
        ui(&mut chrome, json!({}));
        assert!(!chrome.typing());
    }

    #[test]
    fn esc_closes_the_comment_box_and_tells_the_page() {
        let mut chrome = Chrome::new(None);
        ui(
            &mut chrome,
            json!({"compose": {"id": 2, "on": "On Bio", "text": "old"}}),
        );
        assert_eq!(
            chrome.key(&press(KeyCode::Esc)),
            Key::Reply(r#"{"design":{"note":{"cancel":true}}}"#.into())
        );
        assert!(!chrome.typing());
    }

    #[test]
    fn the_panel_grows_with_what_it_shows_and_keeps_half_the_pane_for_the_picture() {
        let mut chrome = Chrome::new(None);
        assert_eq!(chrome.covers(80, 40), 0);
        ui(
            &mut chrome,
            json!({"card": {"title": "Bio", "size": "312×63", "path": "p.bio",
            "rows": [{"k": "Font", "v": "Inter 14/21 400"}]}}),
        );
        assert_eq!(chrome.covers(80, 40), 2);
        let css: Vec<_> = (0..60)
            .map(|n| json!({"text": format!("a{n}: b;")}))
            .collect();
        ui(&mut chrome, json!({"card": {"title": "Bio", "css": css}}));
        assert_eq!(chrome.covers(80, 40), 19);
    }

    #[test]
    fn a_message_shows_once_per_id_and_goes_after_a_while() {
        let mut chrome = Chrome::new(None);
        ui(&mut chrome, json!({"toast": {"id": 1, "text": "Saved"}}));
        assert!(chrome.toast.is_some());
        chrome.toast = None;
        ui(&mut chrome, json!({"toast": {"id": 1, "text": "Saved"}}));
        assert!(chrome.toast.is_none());
        ui(&mut chrome, json!({"toast": {"id": 2, "text": "Saved"}}));
        let Some((_, at)) = chrome.toast.as_mut() else {
            panic!("a new id shows again");
        };
        *at -= TOAST;
        assert!(chrome.due());
        assert!(chrome.toast.is_none());
    }

    #[test]
    fn panels_are_drawn_as_terminal_text_with_the_title_and_zoom() {
        let mut chrome = Chrome::new(None);
        ui(
            &mut chrome,
            json!({"title": "Profile cards", "live": true, "zoom": 93, "open": 2, "agent": "claude"}),
        );
        let mut out = Vec::new();
        chrome.draw(&mut out, 100, 20).expect("draws");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("Profile cards"));
        assert!(text.contains("93%"));
        assert!(text.contains(" to send · S"));
        assert!(!chrome.due());
    }

    #[test]
    fn css_colors_become_swatches_and_clear_ones_none() {
        assert_eq!(css_rgb("rgb(58, 58, 64)"), Some([58, 58, 64]));
        assert_eq!(css_rgb("rgba(10, 20, 30, 0.5)"), Some([10, 20, 30]));
        assert_eq!(css_rgb("rgba(0, 0, 0, 0)"), None);
        assert_eq!(css_rgb("red"), None);
    }

    #[test]
    fn long_text_is_cut_to_fit_and_wrapped_at_spaces() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(textwrap("one two three", 7), ["one two", "three"]);
    }
}
