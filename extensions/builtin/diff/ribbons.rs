//! Ribbons for the split diff. A curved band joins the old and new lines of
//! each change across a gap between the two panes, the way IntelliJ draws a
//! diff. `[diff] ribbons` turns them on, in a terminal that draws Kitty
//! graphics.
//!
//! The diff view draws the text. This module finds the rows each ribbon
//! joins and keeps the images on screen in step with them. `ribbon_pixels`
//! draws a shape once. Scrolling then moves or crops the images the terminal
//! already holds.

use std::collections::HashMap;
use std::io;
use std::ops::Range;

use crossterm::terminal::WindowSize;
use ratatui::layout::Rect;
use ratatui_image::picker::{Picker, ProtocolType};

use super::ribbon_pixels::Sprite;
use super::{App, Layout, SplitRow};
use crate::difftint::RibbonColors;
use crate::kitty::{Crop, Image, Kitty};
use crate::mono::Rgb;

/// A narrower split keeps its divider. The gap would cost the code too much.
const MIN_COLUMNS: u16 = 96;

/// A strip image is at most this many rows tall, however long the change.
/// Strips are cut at fixed rows of the diff, not of the screen, so a scroll
/// finds the same ones again.
const ROWS: usize = 32;

/// How a line changed, which picks its color.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub(super) enum Change {
    Inserted,
    Deleted,
    Modified,
}

impl Change {
    pub(super) fn color(self, colors: RibbonColors) -> Rgb {
        match self {
            Self::Inserted => colors.inserted,
            Self::Deleted => colors.deleted,
            Self::Modified => colors.modified,
        }
    }
}

impl SplitRow {
    /// The change this line is part of. Every line of a replaced block is
    /// modified, the unpaired ones too, so one ribbon joins all its old
    /// lines to all its new ones.
    pub(super) fn edit(self) -> Option<Change> {
        if self.replacement {
            Some(Change::Modified)
        } else if self.left == self.right {
            None
        } else if self.left.is_none() {
            Some(Change::Inserted)
        } else {
            Some(Change::Deleted)
        }
    }
}

/// One ribbon. It joins rows `top[0]..bottom[0]` of the old pane to rows
/// `top[1]..bottom[1]` of the new one, counted from the top of the diff.
/// An insertion has no rows on the old side, and a deletion none on the new.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub(super) struct Link {
    pub edit: Change,
    pub top: [usize; 2],
    pub bottom: [usize; 2],
}

impl Link {
    fn start(&self) -> usize {
        self.top[0].min(self.top[1])
    }

    fn end(&self) -> usize {
        self.bottom[0].max(self.bottom[1])
    }

    /// The hairline on the side of an insertion or a deletion that has no
    /// rows: the side, the row it's drawn in, and whether it sits on that
    /// row's bottom edge instead of its top. It leans toward the rows on
    /// the other side, so the ribbon's level edge stays level.
    pub(super) fn rule(&self) -> Option<(usize, usize, bool)> {
        let side = match self.edit {
            Change::Inserted => 0,
            Change::Deleted => 1,
            Change::Modified => return None,
        };
        let other = 1 - side;
        let row = self.top[side];
        let up = row > self.top[other].midpoint(self.bottom[other]);
        Some((side, row - usize::from(up), up))
    }
}

impl App {
    /// Whether this frame draws ribbons: they were asked for, the terminal
    /// can draw them, and the split is wide enough to spare them a gap.
    pub(super) fn graphical(&self) -> bool {
        self.ribbons.is_some() && self.layout == Layout::Split && self.view.width >= MIN_COLUMNS
    }

    /// The columns `Layout::pane_widths` divides between the two panes.
    /// With ribbons, the rest of the view is the gap between them.
    pub(super) fn text_width(&self) -> u16 {
        let width = self.view.width;
        if !self.graphical() {
            return width;
        }
        let gap = (width / 20).clamp(6, 10);
        // Odd, so the two panes come out the same width.
        ((width - gap) & !1) + 1
    }

    /// The ribbons that cross screen rows `visible`. Each joins the lines
    /// that one run of rows, all changed the same way, has on either side.
    /// A side with no lines in the run is a point at the run's top.
    fn links(&self, visible: Range<usize>) -> Vec<Link> {
        let lines = self.split.lines();
        let edit = |index: usize| lines.get(index).and_then(|row| row.edit());
        // The run at the top of the screen can start far above it.
        let mut first = self.logical_line(visible.start);
        while first > 0 && edit(first).is_some() && edit(first - 1) == edit(first) {
            first -= 1;
        }
        let mut links = Vec::new();
        while first < lines.len() && self.screen_line(first) < visible.end {
            let Some(kind) = edit(first) else {
                first += 1;
                continue;
            };
            let end = (first..lines.len())
                .find(|&at| edit(at) != Some(kind))
                .unwrap_or(lines.len());
            let run = &lines[first..end];
            let rows = |has: fn(&SplitRow) -> bool| match run.iter().position(has) {
                Some(from) => {
                    let to = run.iter().rposition(has).unwrap_or(from);
                    (
                        self.screen_line(first + from),
                        self.screen_line(first + to + 1),
                    )
                }
                None => {
                    let top = self.screen_line(first);
                    (top, top)
                }
            };
            let old = rows(|row| !row.left.is_none());
            let new = rows(|row| !row.right.is_none());
            links.push(Link {
                edit: kind,
                top: [old.0, new.0],
                bottom: [old.1, new.1],
            });
            first = end;
        }
        links
    }

    /// Puts this frame's ribbons on screen, once its text is drawn.
    pub(super) fn present_ribbons(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        if !self.graphical() || self.overview.is_some() {
            return match &mut self.ribbons {
                Some(ribbons) => ribbons.hide(out),
                None => Ok(()),
            };
        }
        // The pinned file name takes the first row, as in `draw_rows`.
        let pin = u16::from(self.pinned_header().is_some());
        let view = Rect {
            y: self.view.y + pin,
            height: self.view.height.saturating_sub(pin),
            ..self.view
        };
        let scroll = self.scroll;
        let links = self.links(scroll..scroll + usize::from(view.height));
        let (pane, _) = self.layout.pane_widths(self.text_width());
        let colors = self.palette.ribbons;
        match &mut self.ribbons {
            Some(ribbons) => ribbons.present(out, view, pane, scroll, &links, colors),
            None => Ok(()),
        }
    }
}

/// The ribbon images in the terminal.
pub(super) struct Ribbons {
    /// A cell's size in pixels.
    cell: (u16, u16),
    /// The colors the held images were drawn in.
    colors: Option<RibbonColors>,
    terminal: Kitty,
    /// Each image the terminal holds, and whether this frame showed it.
    images: HashMap<Sprite, (Image, bool)>,
    /// The windows drawn over the diff in this frame. No ribbon shows
    /// through them.
    pub(super) covered: Vec<Rect>,
}

impl Ribbons {
    /// Asks the terminal whether it draws Kitty graphics and how big a
    /// cell is. `None` when it doesn't, so the diff keeps its divider.
    pub(super) fn probe() -> Option<Self> {
        let picker = Picker::from_query_stdio().ok()?;
        if picker.tmux_detected() || picker.protocol_type() != ProtocolType::Kitty {
            return None;
        }
        let font = picker.font_size();
        Some(Self::new(font.width, font.height))
    }

    /// A cell's size bounds every image, so a terminal that reports a wild
    /// one can't ask for gigabytes of pixels.
    pub(super) fn new(width: u16, height: u16) -> Self {
        Self {
            cell: (width.clamp(1, 48), height.clamp(1, 96)),
            colors: None,
            terminal: Kitty::default(),
            images: HashMap::new(),
            covered: Vec::new(),
        }
    }

    /// Call before the frame that follows a resize. Ratatui clears the
    /// screen for it, and a terminal can free its images with the screen
    /// (Rex does). Let go of them all first: the frame uploads the ones it
    /// shows, at the new cell size when that changed too.
    pub(super) fn resize(
        &mut self,
        size: Option<WindowSize>,
        out: &mut impl io::Write,
    ) -> io::Result<()> {
        if let Some(size) = size
            && let Some(width) = size.width.checked_div(size.columns)
            && let Some(height) = size.height.checked_div(size.rows)
            && width > 0
            && height > 0
        {
            self.cell = (width.min(48), height.min(96));
        }
        self.hide(out)
    }

    /// Takes every ribbon off the screen and out of the terminal.
    pub(super) fn hide(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        self.forget();
        self.terminal.flush(out, &[])
    }

    fn forget(&mut self) {
        for (_, (image, _)) in self.images.drain() {
            self.terminal.free(image);
        }
    }

    /// The image for `sprite`, drawn and uploaded the first time.
    fn image(&mut self, sprite: Sprite, cols: u16, rows: u16) -> Option<Image> {
        if let Some((image, shown)) = self.images.get_mut(&sprite) {
            *shown = true;
            return Some(*image);
        }
        let pixels = sprite.render(self.cell, self.colors?);
        let image = self.terminal.upload(&pixels, cols, rows, 0)?;
        self.images.insert(sprite, (image, true));
        Some(image)
    }

    /// Makes the ribbons that cross `view` the images on screen. `view`
    /// shows the diff from row `scroll` down, in two panes `pane` wide with
    /// the gap between them. `links` are in order from the top.
    fn present(
        &mut self,
        out: &mut impl io::Write,
        view: Rect,
        pane: u16,
        scroll: usize,
        links: &[Link],
        colors: RibbonColors,
    ) -> io::Result<()> {
        if self.colors != Some(colors) {
            // The theme changed, and every image with it.
            self.forget();
            self.colors = Some(colors);
        }
        let mut wanted = Vec::new();
        let end = scroll + usize::from(view.height);
        let cols = view.width - 2 * pane;
        for tile in (scroll / ROWS * ROWS..end).step_by(ROWS) {
            let below = tile + ROWS;
            let mut next = links.partition_point(|link| link.end() <= tile);
            while next < links.len() && links[next].start() < below {
                // Ribbons that overlap go into one image, where an edge
                // two of them share is covered by both and leaves no seam.
                let first = next;
                let origin = links[first].start();
                let top = tile.max(origin);
                let mut bottom = links[first].end();
                next += 1;
                while next < links.len() && links[next].start() < bottom.min(below) {
                    bottom = bottom.max(links[next].end());
                    next += 1;
                }
                let bottom = bottom.min(below);
                if bottom <= scroll || top >= end {
                    continue;
                }
                let group = &links[first..next];
                for link in group {
                    if let Some((side, row, up)) = link.rule()
                        && (top.max(scroll)..bottom.min(end)).contains(&row)
                    {
                        let x = if side == 0 {
                            view.x
                        } else {
                            view.right() - pane
                        };
                        let rect = Rect::new(x, view.y + (row - scroll) as u16, pane, 1);
                        let rule = Sprite::Rule {
                            edit: link.edit,
                            up,
                        };
                        if !self.covered.iter().any(|window| window.intersects(rect))
                            && let Some(image) = self.image(rule, pane, 1)
                        {
                            wanted.push((image, rect));
                        }
                    }
                }
                let rows = (bottom - top) as u16;
                let strip = Sprite::Strip {
                    cols,
                    rows,
                    skip: top - origin,
                    links: group
                        .iter()
                        .map(|link| Link {
                            edit: link.edit,
                            top: link.top.map(|row| row - origin),
                            bottom: link.bottom.map(|row| row - origin),
                        })
                        .collect(),
                };
                let Some(image) = self.image(strip, cols, rows) else {
                    continue;
                };
                let shown = top.max(scroll);
                let rect = Rect::new(
                    view.x + pane,
                    view.y + (shown - scroll) as u16,
                    cols,
                    (bottom.min(end) - shown) as u16,
                );
                self.place(&mut wanted, image, rect, (shown - top) as u16);
            }
        }
        self.images.retain(|_, (image, shown)| {
            if std::mem::take(shown) {
                true
            } else {
                self.terminal.free(*image);
                false
            }
        });
        self.terminal.flush(out, &wanted)
    }

    /// Places the rows of a strip that fall in `rect`, from row `offset` of
    /// the image down, leaving out the rows a window covers.
    fn place(&self, wanted: &mut Vec<(Image, Rect)>, image: Image, rect: Rect, offset: u16) {
        let covered = |y| {
            let row = Rect::new(rect.x, y, rect.width, 1);
            self.covered.iter().any(|window| window.intersects(row))
        };
        let mut y = rect.y;
        while y < rect.bottom() {
            if covered(y) {
                y += 1;
                continue;
            }
            let first = y;
            while y < rect.bottom() && !covered(y) {
                y += 1;
            }
            let mut part = image;
            if y - first != image.rows {
                let height = u32::from(self.cell.1);
                part.crop = Some(Crop {
                    x: 0,
                    y: u32::from(offset + first - rect.y) * height,
                    width: u32::from(rect.width) * u32::from(self.cell.0),
                    height: u32::from(y - first) * height,
                });
            }
            wanted.push((part, Rect::new(rect.x, first, rect.width, y - first)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{draw, loaded, press, wheel};
    use super::super::{Options, Side};
    use super::*;
    use crate::difftint::Palette;
    use crate::scheme::Colors;
    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    fn with_ribbons(patch: &str) -> App {
        let mut app = App::new(loaded(patch), Options::default());
        app.ribbons = Some(Ribbons::new(10, 20));
        app.news = None;
        app
    }

    /// One line, eight added, three unchanged, eight removed, then sixty.
    fn two_edits() -> App {
        let mut patch = String::from("diff --git a/a b/a\n@@ -1,72 +1,72 @@\n start\n");
        for (line, count) in [("+added", 8), (" ctx", 3), ("-old", 8), (" tail", 60)] {
            for n in 1..=count {
                patch.push_str(&format!("{line}{n}\n"));
            }
        }
        with_ribbons(&patch)
    }

    /// The image commands a frame sends.
    fn frame(app: &mut App) -> String {
        draw(app, 120, 18);
        let mut sent = Vec::new();
        app.present_ribbons(&mut sent).unwrap();
        String::from_utf8(sent).unwrap()
    }

    fn colors() -> RibbonColors {
        Palette::of(Colors::DARK).ribbons
    }

    #[test]
    fn a_replaced_block_is_modified_on_every_line_and_the_rest_is_added_or_removed() {
        use Change::*;
        let app = with_ribbons(
            "diff --git a/a b/a\n@@ -1,7 +1,8 @@\n-old\n+first\n+second\n x\n-before\n-after\n+new\n y\n-gone\n+kept\n z\n+more\n",
        );
        let edits: Vec<_> = app.split.lines().iter().map(|row| row.edit()).collect();
        assert_eq!(
            edits,
            [
                None,
                None,
                Some(Modified),
                Some(Modified),
                None,
                Some(Modified),
                Some(Modified),
                None,
                Some(Modified),
                None,
                Some(Inserted)
            ]
        );
        let gone = with_ribbons("diff --git a/a b/a\n@@ -1,2 +1 @@\n x\n-gone\n");
        assert_eq!(gone.split.lines()[3].edit(), Some(Deleted));
    }

    #[test]
    fn each_run_of_edits_gets_one_ribbon_between_the_rows_of_its_lines() {
        // The blank new line goes above the pair, as the split view shows it.
        let mut app = with_ribbons(
            "diff --git a/a.rs b/a.rs\n@@ -1,6 +1,8 @@\n one\n+two\n+three\n four\n-five\n six\n-    let total = sum(items);\n+\n+    let total = sum(items) + tax;\n end\n",
        );
        draw(&mut app, 120, 20);
        use Change::*;
        let all = [
            Link {
                edit: Inserted,
                top: [3, 3],
                bottom: [3, 5],
            },
            Link {
                edit: Deleted,
                top: [6, 6],
                bottom: [7, 6],
            },
            Link {
                edit: Modified,
                top: [9, 8],
                bottom: [10, 10],
            },
        ];
        assert_eq!(app.links(0..18), all);
        // Only the ribbons on screen, whole even when they start above it.
        assert_eq!(app.links(4..7), all[..2]);
        assert_eq!(app.links(7..8), []);
        assert_eq!(app.links(9..40), all[2..]);
        assert_eq!(app.links(11..40), []);
    }

    #[test]
    fn a_wrapped_line_takes_its_ribbon_down_all_of_its_rows() {
        let mut app = with_ribbons(&format!(
            "diff --git a/a b/a\n@@ -1,3 +1,3 @@\n one\n+{}\n two\n-three\n",
            "w".repeat(100)
        ));
        app.wrap = true;
        // 45 columns a pane, 40 of them code: the line takes three rows.
        draw(&mut app, 96, 20);
        assert_eq!(
            app.links(0..18),
            [
                Link {
                    edit: Change::Inserted,
                    top: [3, 3],
                    bottom: [3, 6],
                },
                Link {
                    edit: Change::Deleted,
                    top: [7, 7],
                    bottom: [8, 7],
                }
            ]
        );
    }

    #[test]
    fn ribbons_put_the_numbers_in_the_middle_and_keep_a_drag_on_its_side() {
        let mut app = with_ribbons(
            "diff --git a/a b/a\n@@ -1,5 +1,5 @@\n start\n+new\n context\n-old\n more\n end\n",
        );
        let output = draw(&mut app, 120, 14);
        let rows: Vec<Vec<char>> = output.lines().map(|line| line.chars().collect()).collect();
        let at = output
            .lines()
            .position(|line| line.contains("new"))
            .unwrap();
        let text = |row: usize, columns: Range<usize>| -> String {
            rows[row][columns.start..columns.end.min(rows[row].len())]
                .iter()
                .collect()
        };
        assert!(!output.contains('│'));
        // Two panes of 57 columns with six between them. The old number
        // ends its pane and the new one starts the other.
        assert_eq!(text(at, 0..63).trim(), "");
        assert_eq!(text(at, 63..120).trim(), "2 new");
        assert_eq!(text(at + 1, 0..53).trim(), "context");
        assert_eq!(text(at + 1, 53..57), "  2 ");
        assert_eq!(text(at + 1, 57..63), "      ");
        assert_eq!(text(at + 1, 63..120), "   3 context");
        for (column, expected) in [(8, "context"), (107, "new\ncontext")] {
            let mut mouse = |kind, y| {
                app.mouse(MouseEvent {
                    column,
                    row: y,
                    kind,
                    modifiers: KeyModifiers::NONE,
                })
            };
            mouse(MouseEventKind::Down(MouseButton::Left), at as u16);
            mouse(MouseEventKind::Drag(MouseButton::Left), at as u16 + 1);
            mouse(MouseEventKind::Up(MouseButton::Left), at as u16 + 1);
            assert_eq!(app.copy.as_deref(), Some(expected));
        }
        assert_eq!(app.drag_side(56), Some(Side::Old));
        assert_eq!(app.drag_side(57), Some(Side::New));
        // Too narrow, or inline: the regular look.
        assert!(draw(&mut app, 95, 14).contains('│'));
        assert!(!app.graphical());
        draw(&mut app, 120, 14);
        assert!(app.graphical());
        press(&mut app, KeyCode::Char('i'));
        assert!(draw(&mut app, 120, 14).contains("context") && !app.graphical());
    }

    #[test]
    fn the_cursor_shows_on_changed_and_unchanged_lines_beside_ribbons() {
        let mut app = two_edits();
        let paint = |app: &mut App| {
            let mut terminal = Terminal::new(TestBackend::new(120, 18)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            terminal.backend().buffer().clone()
        };
        let rgb = |[r, g, b]: Rgb| Color::Rgb(r, g, b);
        let before = paint(&mut app);
        let ribbons = app.palette.ribbons;
        // On `start`: a gray wash across both panes, not the blue of an edit.
        assert_eq!(before[(20, 2)].bg, rgb(ribbons.cursor));
        assert_eq!(before[(100, 2)].bg, rgb(ribbons.cursor));
        assert_eq!(before[(100, 3)].bg, rgb(ribbons.inserted));
        assert_eq!(before[(63, 3)].symbol(), " ");
        app.move_cursor(true);
        let after = paint(&mut app);
        assert_eq!(after[(20, 2)].bg, Color::Reset);
        // On the added line: its green, shaded, and the mark beside the gap.
        assert_ne!(after[(100, 3)].bg, before[(100, 3)].bg);
        assert_ne!(after[(100, 3)].bg, rgb(ribbons.cursor));
        assert_eq!(after[(63, 3)].symbol(), "▌");
        // The numbers keep the ribbon's own color, so it runs on unbroken.
        assert_eq!(after[(65, 3)].bg, rgb(ribbons.inserted));
    }

    #[test]
    fn scrolling_moves_the_images_the_terminal_holds_and_sends_no_pixels() {
        let mut app = two_edits();
        let first = frame(&mut app);
        // Two strips and the hairline of each: a pixel wide, a cell tall.
        assert_eq!(first.matches("a=t,").count(), 4);
        assert_eq!(first.matches("s=1,v=20,").count(), 2);
        assert_eq!(first.matches("a=p,").count(), 4);
        assert!(frame(&mut app).is_empty());
        // The search prompt is in the footer, off the diff.
        press(&mut app, KeyCode::Char('/'));
        assert!(frame(&mut app).is_empty());
        press(&mut app, KeyCode::Esc);
        wheel(&mut app, MouseEventKind::ScrollDown);
        let moved = frame(&mut app);
        assert!(moved.contains("a=p,") && !moved.contains("a=t,"));
        wheel(&mut app, MouseEventKind::ScrollDown);
        let cropped = frame(&mut app);
        // Three rows of the first strip are now above the screen.
        assert!(cropped.contains(",y=60,") && !cropped.contains("a=t,"));
        press(&mut app, KeyCode::Char('i'));
        let inline = frame(&mut app);
        assert!(inline.contains("a=d,") && !inline.contains("a=p,"));
        assert!(frame(&mut app).is_empty());
    }

    #[test]
    fn a_window_over_the_diff_hides_the_ribbons_under_it() {
        let mut ribbons = Ribbons::new(10, 20);
        let links = [
            Link {
                edit: Change::Modified,
                top: [2, 2],
                bottom: [10, 10],
            },
            Link {
                edit: Change::Inserted,
                top: [12, 12],
                bottom: [12, 14],
            },
        ];
        let draw = |ribbons: &mut Ribbons| {
            let mut sent = Vec::new();
            ribbons
                .present(&mut sent, Rect::new(0, 0, 120, 18), 57, 0, &links, colors())
                .unwrap();
            String::from_utf8(sent).unwrap()
        };
        let open = draw(&mut ribbons);
        assert_eq!(open.matches("a=p,").count(), 3);
        assert!(open.contains("\x1b[3;58H\x1b_Ga=p,i=1,c=6,r=8,"));
        // A window over rows 4 to 6 and 12: the strip shows above and below
        // it, each part cut from the same image, and the hairline is gone.
        ribbons.covered = vec![Rect::new(20, 4, 80, 3), Rect::new(0, 12, 30, 1)];
        let under = draw(&mut ribbons);
        assert!(!under.contains("a=t,"));
        assert!(under.contains("\x1b[3;58H\x1b_Ga=p,i=1,c=6,r=2,x=0,y=0,w=60,h=40,"));
        assert!(under.contains("\x1b[8;58H\x1b_Ga=p,i=1,c=6,r=3,x=0,y=100,w=60,h=60,"));
        assert_eq!(under.matches("a=p,").count(), 3);
        assert!(!under.contains("\x1b[13;1H"));
        ribbons.covered.clear();
        let closed = draw(&mut ribbons);
        assert!(closed.contains("\x1b[3;58H\x1b_Ga=p,i=1,c=6,r=8,"));
        assert!(closed.contains("\x1b[13;1H"));
    }

    #[test]
    fn a_resize_lets_go_of_every_image_and_the_next_frame_uploads_what_it_shows() {
        let mut ribbons = Ribbons::new(14, 35);
        let links = [Link {
            edit: Change::Inserted,
            top: [2, 2],
            bottom: [2, 4],
        }];
        let draw = |ribbons: &mut Ribbons, height| {
            let mut sent = Vec::new();
            ribbons
                .present(
                    &mut sent,
                    Rect::new(0, 0, 120, height),
                    57,
                    0,
                    &links,
                    colors(),
                )
                .unwrap();
            String::from_utf8(sent).unwrap()
        };
        let first = draw(&mut ribbons, 18);
        assert_eq!(first.matches("a=t,").count(), 2);
        assert!(first.contains("s=84,v=70,"));
        assert!(draw(&mut ribbons, 18).is_empty());
        // Taller at the same cell size, a size the terminal won't report,
        // then a larger font.
        for (size, strip) in [
            (Some((1680, 840)), "s=84,v=70,"),
            (None, "s=84,v=70,"),
            (Some((2400, 960)), "s=120,v=80,"),
        ] {
            let held: Vec<_> = ribbons.images.values().map(|(image, _)| image.id).collect();
            let size = size.map(|(width, height)| WindowSize {
                columns: 120,
                rows: 24,
                width,
                height,
            });
            let mut sent = Vec::new();
            ribbons.resize(size, &mut sent).unwrap();
            let freed = String::from_utf8(sent).unwrap();
            assert_eq!(freed.matches("a=d,d=I,").count(), held.len());
            assert!(ribbons.images.is_empty());
            let fresh = draw(&mut ribbons, 24);
            assert!(!fresh.contains("a=d,"));
            assert_eq!(fresh.matches("a=t,").count(), 2);
            assert_eq!(fresh.matches("a=p,").count(), 2);
            assert!(fresh.contains(strip), "{fresh:?}");
            assert!(
                held.iter()
                    .all(|id| !fresh.contains(&format!("a=p,i={id},")))
            );
            assert!(draw(&mut ribbons, 24).is_empty());
        }
    }
}
