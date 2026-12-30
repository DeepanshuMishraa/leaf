//! The rows of a split diff drawn with ribbons. An aligned split pads the
//! shorter side of a change with blank rows. Here each pane keeps its own
//! lines together and a ribbon joins the two, as IntelliJ lays a diff out.
//! The panes come level again at every heading, at the context that ends a
//! hunk, and after a change that leaves them more than a few rows apart.
//!
//! The diff view asks this module where a line is in a pane and which line
//! a pane shows on a row. `ribbons` draws the links.

use std::ops::Range;

use ratatui::text::Line;

use super::ribbons::Link;
use super::{App, Side, Split, WrapLayout};

/// A pane runs at most this many rows ahead of the other past a change.
/// After a longer one the shorter pane gets blank rows, so the next lines
/// sit side by side however long the change was.
const MAX_STAGGER: usize = 8;

/// The rows each pane shows each line of the split on, and the ribbons
/// between them.
pub(super) struct RibbonLayout {
    /// Each line's rows in the old pane and in the new one, none where the
    /// pane has no text for it. 32 bits a row keep a line in 16 bytes.
    rows: Vec<[Range<u32>; 2]>,
    /// One ribbon for each run of lines changed the same way, in order.
    pub(super) links: Vec<Link>,
    /// The rows of the taller pane.
    height: usize,
}

fn other(side: Side) -> Side {
    match side {
        Side::Old => Side::New,
        Side::New => Side::Old,
    }
}

impl RibbonLayout {
    pub(super) fn new(split: &Split, wrap: Option<&WrapLayout>) -> Self {
        let lines = split.lines();
        let stored = |row: usize| u32::try_from(row).unwrap_or(u32::MAX);
        let mut rows = Vec::with_capacity(lines.len());
        let mut links: Vec<Link> = Vec::new();
        // The next free row of each pane.
        let mut next = [0usize; 2];
        // A heading spans both panes. It ends a block of the lines above it.
        for block in lines.split_inclusive(|line| !line.is_content()) {
            let after_edits = block
                .iter()
                .rposition(|line| line.edit().is_some())
                .map_or(0, |last| last + 1);
            let mut previous = None;
            for (offset, line) in block.iter().enumerate() {
                let edit = line.edit();
                let far = previous.is_some()
                    && previous != edit
                    && next[0].abs_diff(next[1]) > MAX_STAGGER;
                if offset == after_edits || !line.is_content() || far {
                    next = [next[0].max(next[1]); 2];
                }
                let top = next;
                for (pane, (slot, side)) in [(line.left, Side::Old), (line.right, Side::New)]
                    .into_iter()
                    .enumerate()
                {
                    if !line.is_content() || !slot.is_none() {
                        let breaks =
                            wrap.map_or(0, |wrap| wrap.break_range(rows.len(), side).len());
                        next[pane] += 1 + breaks;
                    }
                }
                rows.push([
                    stored(top[0])..stored(next[0]),
                    stored(top[1])..stored(next[1]),
                ]);
                match (edit, links.last_mut()) {
                    (Some(_), Some(link)) if previous == edit => link.bottom = next,
                    (Some(edit), _) => links.push(Link {
                        edit,
                        top,
                        bottom: next,
                    }),
                    (None, _) => {}
                }
                previous = edit;
            }
        }
        Self {
            rows,
            links,
            height: next[0].max(next[1]),
        }
    }

    fn rows(&self, line: usize, side: Side) -> Option<Range<usize>> {
        let rows = &self.rows.get(line)?[side as usize];
        Some(rows.start as usize..rows.end as usize)
    }

    /// The pane `line` is in: `side`, unless only the other has text for it.
    pub(super) fn pane(&self, line: usize, side: Side) -> Side {
        match self.rows(line, side) {
            Some(rows) if rows.is_empty() => other(side),
            _ => side,
        }
    }

    /// The rows `line` takes in pane `side`, or in the other pane when
    /// only that one has text for it. Past the last line, the row after
    /// the diff.
    pub(super) fn span(&self, line: usize, side: Side) -> Range<usize> {
        self.rows(line, self.pane(line, side))
            .unwrap_or(self.height..self.height)
    }

    /// The rows lines `first..=last` take, in whichever pane they reach
    /// further.
    pub(super) fn extent(&self, first: usize, last: usize) -> Range<usize> {
        let lines = self.rows.get(first..=last).unwrap_or_default();
        let (mut start, mut end) = (self.height, 0);
        for pane in 0..2 {
            let mut taken = lines.iter().map(|line| &line[pane]);
            if let Some(rows) = taken.clone().find(|rows| !rows.is_empty()) {
                start = start.min(rows.start as usize);
            }
            if let Some(rows) = taken.rfind(|rows| !rows.is_empty()) {
                end = end.max(rows.end as usize);
            }
        }
        start..end.max(start)
    }

    /// The line pane `side` shows on row `screen`, if it shows one there.
    pub(super) fn lookup(&self, screen: usize, side: Side) -> Option<usize> {
        let pane = side as usize;
        let line = self
            .rows
            .partition_point(|rows| rows[pane].end as usize <= screen);
        (self.rows.get(line)?[pane].start as usize <= screen).then_some(line)
    }

    /// The line on row `screen` and the pane it is in: `preferred`, when
    /// that pane shows a line there. Past the diff, the count of lines.
    pub(super) fn at(&self, screen: usize, preferred: Side) -> (usize, Side) {
        [preferred, other(preferred)]
            .into_iter()
            .find_map(|side| Some((self.lookup(screen, side)?, side)))
            .unwrap_or((self.rows.len(), preferred))
    }
}

impl App {
    /// The text of screen rows `visible`: the old pane, the gap the ribbons
    /// are drawn in, then the new pane. Each pane draws the lines it has on
    /// those rows. A heading's row is left for `draw_rows`.
    pub(super) fn draw_columns(&mut self, visible: Range<usize>) -> Vec<Line<'static>> {
        let (pane, _) = self.layout.pane_widths(self.text_width());
        let gap = " ".repeat(usize::from(self.view.width.saturating_sub(2 * pane)));
        let mut drawn = vec![Line::default(); visible.len()];
        for side in [Side::Old, Side::New] {
            let mut screen = visible.start;
            while screen < visible.end {
                let first = screen - visible.start;
                let found = self.stagger.as_ref().and_then(|layout| {
                    let line = layout.lookup(screen, side)?;
                    Some((line, layout.span(line, side)))
                });
                let Some((line, rows)) = found else {
                    drawn[first].push_span(" ".repeat(usize::from(pane)));
                    screen += 1;
                    continue;
                };
                let part = screen - rows.start;
                screen = rows.end.min(visible.end);
                if self.split.lines()[line].is_content() {
                    let state = self.line_state(line, Some(side));
                    let lines = &mut drawn[first..screen - visible.start];
                    self.draw_side(lines, line, part, side, pane, state);
                }
            }
            if side == Side::Old {
                for line in &mut drawn {
                    line.push_span(gap.clone());
                }
            }
        }
        drawn
    }
}

#[cfg(test)]
mod tests {
    use super::super::ribbons::Change::{self, *};
    use super::super::ribbons::Ribbons;
    use super::super::tests::{draw, loaded, press, type_text, wheel};
    use super::super::{Layout, Options, WHEEL_ROWS};
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn with_ribbons(patch: &str) -> App {
        let mut app = App::new(loaded(patch), Options::default());
        app.ribbons = Some(Ribbons::new(10, 20));
        app.news = None;
        app
    }

    /// One line, then `added` new lines, `middle` unchanged ones, `removed`
    /// old lines and `tail` unchanged ones, all in one hunk.
    fn staggered(added: usize, middle: usize, removed: usize, tail: usize) -> App {
        let old = 1 + middle + removed + tail;
        let new = 1 + middle + added + tail;
        let mut patch = format!("diff --git a/a b/a\n@@ -1,{old} +1,{new} @@\n start\n");
        for (line, count) in [
            ("+added", added),
            (" ctx", middle),
            ("-old", removed),
            (" tail", tail),
        ] {
            for n in 1..=count {
                patch.push_str(&format!("{line}{n}\n"));
            }
        }
        with_ribbons(&patch)
    }

    fn link(edit: Change, top: [usize; 2], bottom: [usize; 2]) -> Link {
        Link { edit, top, bottom }
    }

    fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
        app.mouse(MouseEvent {
            column,
            row,
            kind,
            modifiers: KeyModifiers::NONE,
        });
    }

    #[test]
    fn each_pane_keeps_its_lines_together_and_a_ribbon_joins_each_run_of_edits() {
        // The blank new line goes above the pair, as the split view shows it.
        let mut app = with_ribbons(
            "diff --git a/a.rs b/a.rs\n@@ -1,6 +1,8 @@\n one\n+two\n+three\n four\n-five\n six\n-    let total = sum(items);\n+\n+    let total = sum(items) + tax;\n end\n",
        );
        let text = draw(&mut app, 120, 20);
        let layout = app.stagger.as_ref().unwrap();
        assert_eq!(
            layout.links,
            [
                link(Inserted, [3, 3], [3, 5]),
                link(Deleted, [4, 6], [5, 6]),
                link(Modified, [6, 7], [7, 9]),
            ]
        );
        // `four` is two rows lower in the new pane, and `six` one.
        assert_eq!(layout.span(5, Side::Old), 3..4);
        assert_eq!(layout.span(5, Side::New), 5..6);
        assert_eq!(layout.span(7, Side::Old), 5..6);
        assert_eq!(layout.span(7, Side::New), 6..7);
        // An added line is in the new pane only, wherever it is asked for.
        assert_eq!(layout.span(3, Side::Old), 3..4);
        assert_eq!(layout.pane(3, Side::Old), Side::New);
        assert_eq!(layout.lookup(3, Side::Old), Some(5));
        assert_eq!(layout.lookup(3, Side::New), Some(3));
        assert_eq!(layout.at(4, Side::Old), (6, Side::Old));
        // `end` closes the hunk, level in both panes, with nothing past it.
        assert_eq!(layout.span(10, Side::Old), 9..10);
        assert_eq!(layout.span(10, Side::New), 9..10);
        assert_eq!(layout.lookup(8, Side::Old), None);
        assert_eq!(layout.at(8, Side::Old), (9, Side::New));
        assert_eq!(layout.at(10, Side::Old), (11, Side::Old));
        assert_eq!(layout.span(11, Side::New), 10..10);
        assert_eq!(layout.extent(3, 7), 3..7);
        assert_eq!(layout.extent(8, 9), 6..9);
        assert_eq!(app.screen_len(), 10);
        // The frame shows them so: `four` beside `two`, `five` beside `three`.
        let rows: Vec<&str> = text.lines().collect();
        assert!(
            rows[3].contains("four") && rows[3].contains("two"),
            "{text}"
        );
        assert!(rows[4].contains("five") && rows[4].contains("three"));
        assert!(rows[9].matches("end").count() == 2 && !rows[8].contains("total = sum(items);"));
    }

    #[test]
    fn a_wrapped_line_takes_its_rows_in_its_own_pane_only() {
        let mut app = with_ribbons(&format!(
            "diff --git a/long.rs b/long.rs\n@@ -1,2 +1,2 @@\n-{}xyz\n+new\n end\n",
            "m".repeat(100)
        ));
        app.wrap = true;
        // 45 columns a pane, 40 of them code: the old line takes three rows.
        let text = draw(&mut app, 96, 12);
        let y = text.lines().position(|line| line.contains("xyz")).unwrap();
        let layout = app.stagger.as_ref().unwrap();
        assert_eq!(layout.links, [link(Modified, [2, 2], [5, 3])]);
        assert_eq!(layout.lookup(y, Side::Old), Some(2));
        assert_eq!(layout.lookup(y - 2, Side::Old), Some(2));
        assert_eq!(layout.lookup(y, Side::New), None);
        assert_eq!(layout.lookup(y + 1, Side::New), Some(3));
        assert_eq!(layout.lookup(y + 1, Side::Old), Some(3));
        // On a screen too short for it, its last rows and the file's name.
        app.go_edge(true);
        let small = draw(&mut app, 96, 5);
        let name = small.lines().next().unwrap();
        assert!(
            name.split_whitespace().any(|word| word == "long.rs"),
            "{small}"
        );
        assert!(small.contains("end"));
    }

    #[test]
    fn a_change_longer_than_the_stagger_is_followed_by_level_lines() {
        for count in [5, 8, 9, 30, 400] {
            let patch = format!(
                "diff --git a/a b/a\n@@ -1,5 +1,{} @@\n start\n{} one\n two\n three\n-before\n+after\n",
                count + 5,
                "+added\n".repeat(count)
            );
            let mut app = with_ribbons(&patch);
            draw(&mut app, 120, 32);
            press(&mut app, KeyCode::Char('/'));
            type_text(&mut app, "after");
            press(&mut app, KeyCode::Enter);
            let text = draw(&mut app, 120, 32);
            let row = |word: &str| {
                text.lines()
                    .take(30)
                    .position(|line| line.contains(word))
                    .unwrap()
            };
            assert_eq!(
                row("after").abs_diff(row("before")),
                if count <= MAX_STAGGER { count } else { 0 },
                "{count} added lines"
            );
        }
    }

    #[test]
    fn a_hunk_ends_level_and_leaves_no_blank_rows_at_the_bottom() {
        let patch = format!(
            "diff --git a/a b/a\n@@ -1,41 +1,41 @@\n{}{} mid1\n mid2\n{} last\n",
            " context\n".repeat(30),
            "+added\n".repeat(8),
            "-removed\n".repeat(8)
        );
        for wrap in [false, true] {
            let mut app = with_ribbons(&patch);
            app.wrap = wrap;
            draw(&mut app, 120, 18);
            app.go_edge(true);
            let text = draw(&mut app, 120, 18);
            assert!(text.lines().nth(15).unwrap().contains("last"), "{text}");
            assert_eq!(app.scroll + app.screen_room(app.scroll), app.screen_len());
            assert_eq!(app.screen_len(), 43);
        }
    }

    #[test]
    fn scrolling_moves_both_panes_by_the_same_rows() {
        let mut app = staggered(3, 10, 1, 20);
        let mut last: Option<[usize; 2]> = None;
        for _ in 0..6 {
            let text = draw(&mut app, 120, 18);
            let rows = [0, 1].map(|pane| {
                text.lines()
                    .position(|line| {
                        let shown: String = line.chars().skip(pane * 60).take(60).collect();
                        shown.contains("ctx5")
                    })
                    .unwrap()
            });
            assert_eq!(rows[0] + 3, rows[1]);
            if let Some(before) = last {
                assert_eq!(before[0] - rows[0], before[1] - rows[1]);
            }
            last = Some(rows);
            app.scroll_vertical(true, 1);
        }
    }

    #[test]
    fn the_cursor_and_the_wheel_move_the_view_a_row_at_a_time() {
        let mut app = staggered(8, 3, 8, 60);
        draw(&mut app, 120, 18);
        for _ in 0..30 {
            let before = app.scroll;
            app.move_cursor(true);
            draw(&mut app, 120, 18);
            if before > 0 {
                assert!(
                    app.scroll.abs_diff(before) <= 1,
                    "{before} -> {}",
                    app.scroll
                );
            }
        }
        app.go_edge(false);
        let text = draw(&mut app, 120, 19);
        let y = text
            .lines()
            .position(|line| line.contains("tail1"))
            .unwrap();
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            100,
            y as u16,
        );
        draw(&mut app, 120, 19);
        let before = app.scroll;
        wheel(&mut app, MouseEventKind::ScrollDown);
        draw(&mut app, 120, 19);
        assert_eq!(app.scroll, before + WHEEL_ROWS);
    }

    #[test]
    fn moving_through_long_additions_and_deletions_never_turns_the_view_back() {
        for count in [40, 3000] {
            for middle in [0, 3] {
                let mut app = staggered(count, middle, count, 60);
                draw(&mut app, 120, 18);
                for forward in [true, false] {
                    while let Some(next) = app.split.next_content(app.cursor, forward) {
                        let before = app.scroll;
                        app.move_cursor(forward);
                        assert_eq!(app.cursor, next);
                        if forward {
                            assert!(app.scroll >= before);
                        } else {
                            assert!(app.scroll <= before);
                        }
                        // At the file's start its headings come back together.
                        if before != 0 && app.scroll != 0 {
                            assert!(
                                app.scroll.abs_diff(before) <= 1,
                                "{before} -> {}",
                                app.scroll
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_cursor_stays_in_its_pane_through_a_change_paired_partway_down() {
        // Two old lines become forty and pair with the thirty-first and the
        // thirty-second, thirty rows below them in the other pane.
        let mut patch = String::from("diff --git a/a b/a\n@@ -1,13 +1,51 @@\n");
        for n in 0..6 {
            patch.push_str(&format!(" before{n}\n"));
        }
        for n in 0..2 {
            patch.push_str(&format!("-the very same words number {n}\n"));
        }
        for n in 0..40 {
            match n {
                30 | 31 => {
                    patch.push_str(&format!("+the very same words number {} changed\n", n - 30))
                }
                _ => patch.push_str(&format!("+other{n}\n")),
            }
        }
        for n in 0..5 {
            patch.push_str(&format!(" after{n}\n"));
        }
        let mut app = with_ribbons(&patch);
        let text = draw(&mut app, 120, 18);
        let layout = app.stagger.as_ref().unwrap();
        assert_eq!(layout.span(38, Side::Old), 8..9);
        assert_eq!(layout.span(38, Side::New), 38..39);
        // A click in the old pane puts the cursor there.
        let y = text
            .lines()
            .position(|line| line.contains("before5"))
            .unwrap() as u16;
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 8, y);
        assert_eq!((app.cursor, app.cursor_side), (7, Side::Old));
        for forward in [true, false] {
            while let Some(next) = app.split.next_content(app.cursor, forward) {
                let before = app.scroll;
                app.move_cursor(forward);
                draw(&mut app, 120, 18);
                assert_eq!(app.cursor, next);
                // The new pane has every line of the change. Going back to
                // the old one for the two it shares would turn the view.
                if (8..48).contains(&next) {
                    assert_eq!(app.cursor_side, Side::New);
                }
                if forward {
                    assert!(app.scroll >= before, "{before} -> {}", app.scroll);
                } else {
                    assert!(app.scroll <= before, "{before} -> {}", app.scroll);
                }
            }
        }
    }

    #[test]
    fn paging_goes_by_screen_rows_in_both_directions() {
        let mut app = staggered(10, 3, 10, 60);
        app.wrap = true;
        draw(&mut app, 120, 18);
        app.page(true, false);
        draw(&mut app, 120, 18);
        assert_eq!(app.scroll, 15);
        app.page(true, true);
        draw(&mut app, 120, 18);
        assert_eq!(app.scroll, 22);
        app.page(false, true);
        assert_eq!(app.scroll, 15);
        app.go_edge(true);
        let text = draw(&mut app, 120, 18);
        assert!(text.lines().nth(15).unwrap().contains("tail60"), "{text}");
    }

    #[test]
    fn going_to_the_end_shows_the_bottom_of_a_tall_replacement() {
        let mut app = with_ribbons(&format!(
            "diff --git a/a b/a\n@@ -1 +1 @@\n-{}end\n+short\n",
            "a".repeat(1000)
        ));
        app.wrap = true;
        draw(&mut app, 120, 10);
        app.go_edge(true);
        assert_eq!(app.cursor_side, Side::Old);
        assert!(draw(&mut app, 120, 10).contains("end"));
        assert_eq!(app.scroll, app.max_scroll());
    }

    #[test]
    fn a_click_lands_on_the_line_its_own_pane_shows_there() {
        let mut app = staggered(4, 3, 1, 60);
        let text = draw(&mut app, 120, 18);
        let y = text.lines().position(|line| line.contains("ctx1")).unwrap() as u16;
        // `ctx1` in the old pane has `added1` beside it.
        assert!(text.lines().nth(y.into()).unwrap().contains("added1"));
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, y);
        assert_eq!((app.cursor, app.cursor_side), (7, Side::Old));
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 8, y);
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 100, y);
        assert_eq!((app.cursor, app.cursor_side), (3, Side::New));
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 100, y);
        // A wheel event read before the next frame scrolls the same layout.
        let clicked = |redraw: bool| {
            let mut app = staggered(4, 3, 1, 60);
            draw(&mut app, 120, 18);
            wheel(&mut app, MouseEventKind::ScrollDown);
            if redraw {
                draw(&mut app, 120, 18);
            }
            mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 100, 8);
            app.cursor
        };
        assert_eq!(clicked(false), clicked(true));
    }

    #[test]
    fn a_drag_copies_and_tints_the_lines_of_the_pane_it_started_in() {
        let mut app = staggered(5, 3, 5, 20);
        draw(&mut app, 120, 20);
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, 2);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 8, 4);
        for released in [false, true] {
            if released {
                mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 8, 4);
            }
            let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            let buffer = terminal.backend().buffer();
            for y in 2..14 {
                assert_eq!(buffer[(8, y)].bg == app.palette.focus, (2..=4).contains(&y));
                assert_ne!(buffer[(100, y)].bg, app.palette.focus);
            }
        }
        assert_eq!(app.copy.as_deref(), Some("start\nctx1\nctx2"));
        // A selection made with the keys is on both panes again.
        press(&mut app, KeyCode::Char('v'));
        assert_eq!(app.selection_side, None);
    }

    #[test]
    fn a_drag_at_the_edge_scrolls_past_the_blank_rows_of_its_pane() {
        // Twenty added lines, then level lines: the old pane is blank
        // beside the added ones, for more rows than the view has.
        let mut app = staggered(20, 3, 0, 30);
        let text = draw(&mut app, 120, 12);
        let y = text
            .lines()
            .position(|line| line.contains("start"))
            .unwrap() as u16;
        let bottom = app.view.y + app.view.height - 1;
        let layout = app.stagger.as_ref().unwrap();
        assert_eq!(layout.lookup(usize::from(bottom), Side::Old), None);
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, y);
        let mut scrolls = Vec::new();
        for _ in 0..24 {
            mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 8, bottom);
            draw(&mut app, 120, 12);
            scrolls.push(app.scroll);
        }
        // A row for each event, also while the pane is blank under it.
        assert_eq!(scrolls, (1..=24).collect::<Vec<_>>());
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 8, bottom);
        let copied = app.copy.as_deref().unwrap_or_default();
        assert!(
            copied.starts_with("start\nctx1\nctx2\nctx3\ntail1"),
            "{copied}"
        );
        // A drag off the diff still leaves the view alone.
        let mut app = staggered(20, 3, 0, 30);
        draw(&mut app, 120, 12);
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, y);
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            8,
            bottom + 1,
        );
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn the_layout_follows_the_width_the_wrap_and_the_split() {
        let mut app = staggered(3, 2, 2, 30);
        draw(&mut app, 120, 12);
        // Three added lines beside the two unchanged and one removed.
        assert_eq!(app.screen_len(), 38);
        app.scroll_vertical(true, 10);
        // The row under the file's name.
        let top = |app: &mut App| draw(app, 120, 12).lines().nth(1).unwrap().to_owned();
        let before = top(&mut app);
        assert_eq!(before.matches("tail3").count(), 2, "{before}");
        // Too narrow for ribbons: the aligned rows, from the same line down.
        let narrow = draw(&mut app, 95, 12);
        assert!(app.stagger.is_none());
        assert_eq!(app.screen_len(), 40);
        assert!(narrow.lines().nth(1).unwrap().contains("tail3"), "{narrow}");
        assert_eq!(top(&mut app), before);
        // Wrapping lays the same rows out when no line is long enough to.
        app.toggle_wrap();
        assert_eq!(top(&mut app), before);
        assert_eq!(app.screen_len(), 38);
        // Inline has one pane, and folding leaves one heading.
        press(&mut app, KeyCode::Char('i'));
        draw(&mut app, 120, 12);
        assert!(app.stagger.is_none() && app.layout == Layout::Inline);
        press(&mut app, KeyCode::Char('i'));
        press(&mut app, KeyCode::Char('h'));
        draw(&mut app, 120, 12);
        assert_eq!(app.screen_len(), 1);
        assert!(
            app.stagger
                .as_ref()
                .is_some_and(|layout| layout.links.is_empty())
        );
    }
}
