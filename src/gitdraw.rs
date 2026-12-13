//! Layout for the Git workspace. It follows `leaf diff`: one quiet header,
//! the list beside the patch, and a footer that names only the keys that
//! act on what is selected. At small widths the list and the patch share
//! the same space, with the same selection as the wide layout.

use ratatui::Frame;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::gitgraph;
use crate::render::DIM;

const ACCENT: Color = Color::Indexed(12);
const ADDED: Color = Color::Indexed(2);
const REMOVED: Color = Color::Indexed(1);
const WARN: Color = Color::Indexed(3);
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn fg(color: Color) -> Style {
    Style::default().fg(color)
}
fn strong(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}
fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}
fn row(area: Rect, offset: u16) -> Rect {
    Rect::new(
        area.x,
        area.y.saturating_add(offset),
        area.width,
        u16::from(offset < area.height),
    )
}
fn below(area: Rect, lines: u16) -> Rect {
    Rect::new(
        area.x,
        area.y.saturating_add(lines),
        area.width,
        area.height.saturating_sub(lines),
    )
}
fn paint(f: &mut Frame, area: Rect, text: impl Into<String>, style: Style) {
    if !area.is_empty() {
        f.render_widget(Line::styled(text.into(), style), area);
    }
}
/// Cuts text to `width` cells, ending in an ellipsis when it was longer.
fn clip(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    if width > 0 {
        out.push('…');
    }
    out
}
fn width(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.width()).sum()
}
/// `key action` pairs as `leaf diff` writes them, dropped from the end
/// when the row runs out of room.
fn hints(pairs: &[(String, &str)], room: usize) -> Vec<Span<'static>> {
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (key, action) in pairs {
        if key.is_empty() {
            continue;
        }
        let size = key.width() + 1 + action.width() + 3;
        // The last pair needs no gap after it.
        if used + size - 3 > room {
            break;
        }
        used += size;
        spans.push(Span::styled(key.clone(), fg(ACCENT)));
        spans.push(Span::styled(format!(" {action}   "), fg(DIM)));
    }
    spans
}
/// A centered panel with a dim border and a lowercase title, as in
/// `leaf diff`. Returns the inner area, padded.
fn panel(f: &mut Frame, title: &str, width: u16, height: u16) -> Rect {
    let a = f.area();
    let w = width.min(a.width.saturating_sub(2));
    let h = height.min(a.height.saturating_sub(2));
    let area = Rect::new(
        a.x + a.width.saturating_sub(w) / 2,
        a.y + a.height.saturating_sub(h) / 2,
        w,
        h,
    );
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .border_style(fg(DIM))
        .title(Line::from(format!(" {title} ")).style(fg(DIM)));
    let inner = block.inner(area);
    f.render_widget(block, area);
    Rect::new(
        inner.x + 2,
        inner.y,
        inner.width.saturating_sub(4),
        inner.height,
    )
}
fn editor(f: &mut Frame, area: Rect, input: &TextBox, active: bool, placeholder: &str) {
    if area.is_empty() {
        return;
    }
    if input.chars().is_empty() {
        paint(f, row(area, 0), placeholder, fg(DIM));
        if active {
            f.set_cursor_position((area.x, area.y));
        }
        return;
    }
    let (lines, current) = input.wrap(usize::from(area.width.saturating_sub(1)));
    let skip = (current + 1).saturating_sub(area.height as usize);
    for (n, &(start, end)) in lines
        .iter()
        .enumerate()
        .skip(skip)
        .take(area.height as usize)
    {
        let line: String = input.chars()[start..end]
            .iter()
            .map(|c| if c.is_control() { ' ' } else { *c })
            .collect();
        // The first line is the subject Git and GitHub show.
        let style = if n == 0 { bold() } else { Style::default() };
        paint(f, row(area, (n - skip) as u16), line, style);
        if n == current && active {
            let before: String = input.chars()[start..input.cursor().min(end)]
                .iter()
                .collect();
            let x = before.width().min(area.width.saturating_sub(1) as usize);
            f.set_cursor_position((area.x + x as u16, area.y + (n - skip) as u16));
        }
    }
}
fn code_color(code: char) -> Color {
    match code {
        'A' | '?' => ADDED,
        'D' | 'U' => REMOVED,
        'R' | 'C' => ACCENT,
        _ => DIM,
    }
}
/// A path with its folder dimmed, so the file name reads first.
fn path_spans(path: &str, style: Style) -> Vec<Span<'static>> {
    match path.rfind('/') {
        Some(at) if !path.contains(" → ") => vec![
            Span::styled(path[..=at].to_owned(), fg(DIM)),
            Span::styled(path[at + 1..].to_owned(), style),
        ],
        _ => vec![Span::styled(path.to_owned(), style)],
    }
}
fn section_name(item: &Item) -> &'static str {
    let side = |side| match side {
        Side::Conflict => "conflicts",
        Side::Work => "changes",
        Side::New => "untracked",
        Side::Index => "staged",
    };
    match item {
        Item::File(c) => side(c.side),
        Item::Dir { side: s, .. } => side(*s),
        Item::Revision(_) => "edited since review",
        // Reflog rows carry their selector, such as HEAD@{2}, as a ref.
        Item::Commit { parents, refs, .. }
            if parents.is_empty() && refs.first().is_some_and(|r| r.contains("@{")) =>
        {
            "reflog"
        }
        Item::Commit { .. } => "history",
        Item::Tag { .. } => "tags",
        Item::Remote { .. } => "remotes",
        Item::Submodule { .. } => "submodules",
        Item::Branch { remote: true, .. } => "remote",
        Item::Branch { .. } => "local",
        Item::Tree(_) => "worktrees",
        Item::Stash { .. } => "stashes",
        Item::Group(_) => "proposed commits",
        Item::Left(_) => "not in a proposal",
    }
}
fn tab_name(tab: Tab) -> &'static str {
    match tab {
        Tab::Changes => "changes",
        Tab::History => "history",
        Tab::Branches => "branches",
        Tab::Trees => "worktrees",
        Tab::Stashes => "stashes",
        Tab::Groups => "proposals",
        Tab::Since => "since review",
        Tab::Reflog => "reflog",
    }
}

/// How deep a path sits in the folder tree.
fn depth(path: &std::path::Path) -> usize {
    path.components().count().saturating_sub(1)
}

impl Workspace {
    pub(super) fn draw(&mut self, f: &mut Frame) {
        self.hit = Hit::default();
        self.placements.clear();
        let area = f.area();
        if area.width < 24 || area.height < 7 {
            paint(f, row(area, 0), " make the window larger", fg(WARN));
            return;
        }
        let dialog = self.dialog.take();
        match &dialog {
            Some(Dialog::Commit(c)) => self.draw_commit(f, area, c),
            Some(Dialog::Actual(message)) => {
                let h = area.height.min(4);
                f.render_widget(
                    Paragraph::new(format!(" {message}"))
                        .style(fg(WARN))
                        .wrap(Wrap { trim: false }),
                    Rect { height: h, ..area },
                );
                self.pane.draw(
                    f,
                    Rect {
                        height: area.height - h - 1,
                        ..below(area, h)
                    },
                );
                let line = hints(&[("esc".into(), "close")], area.width.into());
                f.render_widget(Line::from(line), row(area, area.height - 1));
            }
            _ => {
                self.draw_main(f, area);
                match &dialog {
                    Some(Dialog::Menu(search)) => self.draw_search(f, search, true),
                    Some(Dialog::Find(search)) => self.draw_search(f, search, false),
                    Some(Dialog::Prompt(purpose, input)) => self.draw_prompt(f, purpose, input),
                    Some(Dialog::Confirm(_, text, offset)) => {
                        self.draw_text(f, "confirm", text, *offset, true)
                    }
                    Some(Dialog::Report(title, text, offset)) => {
                        self.draw_text(f, &title.to_lowercase(), text, *offset, false)
                    }
                    Some(Dialog::Blame(blame)) => self.draw_blame(f, blame),
                    _ => {}
                }
            }
        }
        // An image would cover a panel drawn in cells.
        if dialog.is_some() {
            self.placements.clear();
        }
        self.dialog = dialog;
    }

    fn draw_prompt(&self, f: &mut Frame, purpose: &Input, input: &TextBox) {
        let (title, placeholder) = match purpose {
            Input::Git(A::Stash) => ("stash".to_owned(), "message, optional"),
            Input::Git(A::Reword) => ("reword".to_owned(), "commit message"),
            Input::Git(A::Tag) => ("tag".to_owned(), "tag name, like v1.2.0"),
            Input::Git(A::RenameBranch) => ("rename branch".to_owned(), "new branch name"),
            Input::Git(A::AddRemote) => (
                "add remote".to_owned(),
                "name and URL, like origin git@github.com:you/repo.git",
            ),
            Input::Git(A::NewTree) => {
                ("new worktree".to_owned(), "branch name, like feature/retry")
            }
            Input::Git(_) => ("new branch".to_owned(), "branch name, like feature/retry"),
            Input::To(_) => ("send to".to_owned(), "agent pane, or empty for the default"),
            Input::Comment(_, target) => (format!("comment · {}", target_name(target)), "comment"),
            Input::Ask(_, target) => (format!("ask · {}", target_name(target)), "question"),
        };
        let area = panel(f, &title, 72, 8);
        let height = area.height.saturating_sub(2);
        editor(f, Rect { height, ..area }, input, true, placeholder);
        let verb = if matches!(purpose, Input::Comment(..)) {
            "save"
        } else {
            "continue"
        };
        let line = hints(
            &[
                ("enter".into(), verb),
                ("alt+enter".into(), "new line"),
                ("esc".into(), "cancel"),
            ],
            area.width.into(),
        );
        f.render_widget(Line::from(line), row(area, area.height.saturating_sub(1)));
    }

    /// One line for a mode that changes what keys do: an operation in
    /// progress, a bisect, a range, copied commits, a comparison or another
    /// branch's history. Each names the way out.
    fn banner(&self) -> Vec<Span<'static>> {
        let k = |action| self.keys.first(action);
        let mut parts: Vec<(String, Color)> = Vec::new();
        if let Some(op) = self.status.as_ref().and_then(|s| s.basis.operation) {
            parts.push((
                format!(
                    "{} stopped · resolve, stage, then {} continue or abort",
                    op.name(),
                    k(A::Actions)
                ),
                WARN,
            ));
        }
        if self.repo.dir.join("BISECT_LOG").exists() {
            parts.push((
                format!(
                    "bisecting · select a commit, {} bisect good or bad",
                    k(A::Actions)
                ),
                WARN,
            ));
        }
        if let Some(anchor) = self.anchor {
            let n = anchor.abs_diff(self.index) + 1;
            parts.push((
                format!(
                    "{n} selected · {} squash · {} fixup · {} drop · {} copy",
                    k(A::Squash),
                    k(A::FixupCommit),
                    k(A::DropCommit),
                    k(A::CopyCommits)
                ),
                ACCENT,
            ));
        }
        if !self.copied.is_empty() {
            let n = self.copied.len();
            parts.push((
                format!(
                    "{n} copied · {} pastes onto the current branch in History",
                    k(A::PasteCommits)
                ),
                ACCENT,
            ));
        }
        if let Some((name, _)) = &self.compare {
            parts.push((
                format!(
                    "comparing against {} · select another to see the difference",
                    label(name)
                ),
                ACCENT,
            ));
        }
        if let Some(rev) = &self.rev
            && self.tab == Tab::History
        {
            let name = rev
                .strip_prefix("refs/heads/")
                .or_else(|| rev.strip_prefix("refs/remotes/"))
                .unwrap_or(rev);
            parts.push((
                format!("{} · {} copies commits", label(name), k(A::CopyCommits)),
                ACCENT,
            ));
        }
        if parts.is_empty() {
            return Vec::new();
        }
        let escapes = self.anchor.is_some()
            || !self.copied.is_empty()
            || self.compare.is_some()
            || (self.rev.is_some() && self.tab == Tab::History);
        let mut spans = vec![Span::raw(" ")];
        for (text, color) in parts {
            spans.push(Span::styled("● ", fg(color)));
            spans.push(Span::styled(format!("{text}   "), fg(DIM)));
        }
        if escapes {
            spans.push(Span::styled(format!("{} ends", k(A::Escape)), fg(DIM)));
        }
        spans
    }

    fn draw_header(&mut self, f: &mut Frame, area: Rect) {
        let repo = self
            .repo
            .root
            .file_name()
            .map(|p| label(&p.to_string_lossy()))
            .unwrap_or_default();
        let mut left = vec![Span::styled(format!(" {repo}  "), fg(DIM))];
        if let Some(status) = &self.status {
            left.push(Span::styled(label(&status.basis.name()), strong(ACCENT)));
            if status.upstream.is_some() {
                let mut sync = String::new();
                if status.ahead > 0 {
                    sync.push_str(&format!(" ↑{}", status.ahead));
                }
                if status.behind > 0 {
                    sync.push_str(&format!(" ↓{}", status.behind));
                }
                if sync.is_empty() {
                    sync.push_str(" ✓");
                }
                left.push(Span::styled(sync, fg(DIM)));
            } else if status.basis.branch.is_some() {
                left.push(Span::styled(" not pushed", fg(DIM)));
            }
            if status.basis.operation.is_some() {
                left.push(Span::styled("  stopped", strong(WARN)));
            }
        }
        f.render_widget(Line::from(left.clone()), row(area, 0));
        // Tabs on the right. The inactive ones go first when space is short.
        let used = width(&left) as u16 + 2;
        let tabs: Vec<_> = [
            Tab::Changes,
            Tab::History,
            Tab::Branches,
            Tab::Trees,
            Tab::Stashes,
            Tab::Groups,
            Tab::Since,
            Tab::Reflog,
        ]
        .into_iter()
        .filter(|tab| *tab != Tab::Since || self.session.round.is_some())
        // The reflog is a place to recover from; it shows only while open.
        .filter(|tab| *tab != Tab::Reflog || self.tab == Tab::Reflog)
        .map(|tab| {
            let name = if tab == Tab::Since {
                match self.revisions {
                    Ok(n) => format!("{} {n}", tab_name(tab)),
                    Err(_) => "review again".into(),
                }
            } else {
                tab_name(tab).to_owned()
            };
            (tab, name)
        })
        .collect();
        let mut shown: Vec<_> = tabs.iter().collect();
        let size = |list: &[&(Tab, String)]| -> u16 {
            list.iter().map(|(_, n)| n.width() as u16 + 2).sum::<u16>() + 1
        };
        while size(&shown) + used > area.width && shown.len() > 1 {
            let drop = shown
                .iter()
                .rposition(|(tab, _)| *tab != self.tab)
                .unwrap_or(0);
            shown.remove(drop);
        }
        let mut x = area.right().saturating_sub(size(&shown));
        for (tab, name) in shown {
            let style = if *tab == self.tab {
                strong(ACCENT)
            } else if *tab == Tab::Since && matches!(self.revisions, Ok(n) if n > 0) {
                fg(WARN)
            } else {
                fg(DIM)
            };
            let rect = Rect::new(
                x,
                area.y,
                (name.width() as u16 + 2).min(area.right() - x),
                1,
            );
            paint(f, rect, format!("{name}  "), style);
            self.hit.tabs.push((rect, *tab));
            x = rect.right();
        }
    }

    fn draw_main(&mut self, f: &mut Frame, area: Rect) {
        self.draw_header(f, area);
        let mut top = 1;
        // An agent's handoff belongs to the worktree, so it sits above both
        // panes where it can't be missed.
        if self.tab != Tab::Trees
            && let Some(status) = &self.status
        {
            let line = match &self.handoff {
                Ok(Some(handoff)) => Some((handoff.describe(&status.basis), DIM)),
                Ok(None) => None,
                Err(error) => Some((label(&error.to_string()), WARN)),
            };
            if let Some((text, color)) = line {
                let room = area.width.saturating_sub(10) as usize;
                f.render_widget(
                    Line::from(vec![
                        Span::styled(" ◆ agent  ", fg(ACCENT)),
                        Span::styled(clip(&text, room), fg(color)),
                    ]),
                    row(area, 1),
                );
                top = 2;
            }
        }
        let banner = self.banner();
        if !banner.is_empty() {
            f.render_widget(Line::from(banner), row(area, top));
            top += 1;
        }
        if area.height >= 18 {
            top += 1;
        }
        let body = Rect::new(
            area.x,
            area.y + top,
            area.width,
            area.height.saturating_sub(top + 1),
        );
        let wide = area.width >= 80;
        let list = if wide && matches!(self.tab, Tab::History | Tab::Reflog) {
            // Subjects need the room; the diff still fits beside them.
            (area.width * 9 / 20).clamp(40, 90)
        } else if wide {
            (area.width * 3 / 10).clamp(28, 48)
        } else if self.focus == Focus::List {
            area.width
        } else {
            0
        };
        if list > 0 {
            self.hit.list = Rect {
                width: list,
                ..body
            };
            self.outline(f, self.hit.list);
        }
        if list < area.width {
            let gap = u16::from(wide) * 2;
            if wide {
                for y in 0..body.height {
                    paint(f, Rect::new(body.x + list, body.y + y, 1, 1), "│", fg(DIM));
                }
            }
            let panel = Rect::new(
                body.x + list + gap,
                body.y,
                area.width - list - gap,
                body.height,
            );
            self.detail(f, panel);
        }
        self.footer(f, row(area, area.height - 1));
    }

    /// The bottom of the Changes list: the draft or what `c` would commit.
    fn commit_bar(&self, f: &mut Frame, area: Rect) {
        let rule = "─".repeat(area.width.saturating_sub(2) as usize);
        paint(f, row(area, 0), format!(" {rule}"), fg(DIM));
        let Some(status) = &self.status else { return };
        let staged = status.staged().count();
        let draft = self.session.commit.lines().next().unwrap_or("").trim();
        let room = area.width.saturating_sub(5) as usize;
        let (key, text, style) = if !draft.is_empty() {
            (A::Commit, clip(draft, room), Style::default())
        } else if staged > 0 {
            let files = if staged == 1 { "file" } else { "files" };
            (A::Commit, format!("commit {staged} {files}"), fg(DIM))
        } else if !status.changes.is_empty() {
            (A::StageAll, "stage everything".into(), fg(DIM))
        } else {
            return;
        };
        f.render_widget(
            Line::from(vec![
                Span::styled(format!(" {} ", self.keys.first(key)), fg(ACCENT)),
                Span::styled(format!(" {text}"), style),
            ]),
            row(area, 1),
        );
    }

    fn outline(&mut self, f: &mut Frame, mut area: Rect) {
        if self.tab == Tab::Changes && area.height > 6 {
            let bar = Rect {
                y: area.bottom() - 2,
                height: 2,
                ..area
            };
            self.commit_bar(f, bar);
            area.height -= 3;
        }
        if self.items.is_empty() {
            let message = self.body.error.as_deref().unwrap_or_else(|| {
                if self.reading.is_some() && self.status.is_none() {
                    ""
                } else {
                    match self.tab {
                        Tab::Changes => "nothing to commit",
                        Tab::History => "no commits yet",
                        Tab::Branches => "no branches yet",
                        Tab::Trees => "no linked worktrees",
                        Tab::Stashes => "no stashes",
                        Tab::Groups => "no proposals · ask an agent with : suggest",
                        Tab::Since => "no edits since the review",
                        Tab::Reflog => "no reflog yet",
                    }
                }
            });
            f.render_widget(
                Paragraph::new(format!(" {message}"))
                    .wrap(Wrap { trim: false })
                    .style(fg(DIM)),
                area,
            );
            return;
        }
        let height = area.height as usize;
        self.offset = self
            .offset
            .min(self.index)
            .max((self.index + 1).saturating_sub(height.saturating_sub(1)));
        while self.offset < self.index {
            let group_count = 1 + self.items[self.offset..=self.index]
                .windows(2)
                .filter(|pair| section_name(&pair[0]) != section_name(&pair[1]))
                .count();
            if self.index - self.offset + 1 + group_count <= height {
                break;
            }
            self.offset += 1;
        }
        let focused = self.focus == Focus::List;
        let graph_cols = match &self.graph {
            Some(graph) if self.kitty.is_some() => graph.columns(),
            Some(graph) => graph.lanes as u16 * 2,
            None => 0,
        }
        .min(area.width / 3);
        let mut graph_rows = None;
        let mut graph_count = 0;
        let room = area.width as usize;
        let mut y = 0;
        let mut section = "";
        for (index, item) in self.items.iter().enumerate().skip(self.offset) {
            if y >= area.height {
                break;
            }
            if section_name(item) != section {
                section = section_name(item);
                let count = self
                    .items
                    .iter()
                    .filter(|i| !matches!(i, Item::Dir { .. }) && section_name(i) == section)
                    .count();
                let mut head = vec![
                    Span::styled(format!(" {section} "), fg(DIM).add_modifier(Modifier::BOLD)),
                    Span::styled(count.to_string(), fg(DIM)),
                ];
                if section == "history"
                    && let Some(path) = &self.path
                {
                    head.push(Span::styled(format!("  {}", path_label(path)), fg(ACCENT)));
                    head.push(Span::styled(
                        format!("  {} all", self.keys.first(A::Escape)),
                        fg(DIM),
                    ));
                }
                f.render_widget(Line::from(head), row(area, y));
                y += 1;
                if y >= area.height {
                    break;
                }
            }
            let selected = index == self.index;
            let name_style = match (selected, focused) {
                (true, true) => strong(ACCENT),
                (true, false) => bold(),
                _ => Style::default(),
            };
            let in_range = self.anchor.is_some_and(|anchor| {
                (anchor.min(self.index)..=anchor.max(self.index)).contains(&index)
            });
            let mut spans = vec![Span::styled(
                if selected {
                    " ▸ "
                } else if in_range {
                    " ┃ "
                } else {
                    "   "
                },
                fg(ACCENT),
            )];
            let mut marks = String::new();
            if let Some(path) = item.path()
                && self
                    .session
                    .notes
                    .iter()
                    .any(|d| d.live.change.path == path)
            {
                marks.push_str(" ●");
            }
            if let Item::File(c) = item
                && self.session.viewed.iter().any(|(seen, _)| seen == c)
            {
                marks.push_str(" ✓");
            }
            match item {
                Item::File(c) if self.tree && !c.label().contains(" → ") => {
                    spans.push(Span::raw("  ".repeat(depth(&c.path))));
                    spans.push(Span::styled(format!("{} ", c.code), fg(code_color(c.code))));
                    let name = c.path.file_name().map(|n| n.to_string_lossy());
                    spans.push(Span::styled(
                        label(name.as_deref().unwrap_or_default()),
                        name_style,
                    ));
                }
                Item::File(c) => {
                    spans.push(Span::styled(format!("{} ", c.code), fg(code_color(c.code))));
                    spans.extend(path_spans(&c.label(), name_style));
                }
                Item::Dir { path, .. } => {
                    spans.push(Span::raw("  ".repeat(depth(path))));
                    let name = path.file_name().map(|n| n.to_string_lossy());
                    spans.push(Span::styled("▾ ", fg(DIM)));
                    spans.push(Span::styled(
                        format!("{}/", label(name.as_deref().unwrap_or_default())),
                        if selected { name_style } else { fg(DIM) },
                    ));
                }
                Item::Tag { name, subject, .. } => {
                    spans.push(Span::styled(name.clone(), name_style));
                    spans.push(Span::styled(format!("  {subject}"), fg(DIM)));
                }
                Item::Submodule { path, oid, state } => {
                    let (mark, color) = match state {
                        '-' => ("○ ", DIM),
                        '+' => ("◐ ", WARN),
                        'U' => ("! ", REMOVED),
                        _ => ("● ", ADDED),
                    };
                    spans.push(Span::styled(mark, fg(color)));
                    spans.push(Span::styled(path_label(path), name_style));
                    spans.push(Span::styled(
                        format!("  {}", crate::git::short(oid)),
                        fg(DIM),
                    ));
                }
                Item::Remote { name, url } => {
                    spans.push(Span::styled(name.clone(), name_style));
                    spans.push(Span::styled(format!("  {url}"), fg(DIM)));
                }
                Item::Left(rest) => {
                    let c = &rest.change;
                    spans.push(Span::styled(format!("{} ", c.code), fg(code_color(c.code))));
                    spans.extend(path_spans(&c.label(), name_style));
                }
                Item::Revision(path) => spans.extend(path_spans(&path_label(path), name_style)),
                Item::Commit {
                    oid, subject, refs, ..
                } => {
                    if let Some(graph) = &self.graph
                        && graph_cols > 0
                    {
                        if self.kitty.is_some() {
                            // The image is placed over these cells after the frame.
                            spans.push(Span::raw(" ".repeat(graph_cols.into())));
                        } else {
                            for (ch, color) in graph.text(index).into_iter().take(graph_cols.into())
                            {
                                let style = color.map_or(fg(DIM), |c| {
                                    fg(Color::Indexed(
                                        gitgraph::INDEXED[c % gitgraph::INDEXED.len()],
                                    ))
                                });
                                spans.push(Span::styled(ch.to_string(), style));
                            }
                        }
                        graph_rows.get_or_insert((y, index));
                        graph_count += 1;
                    }
                    spans.push(Span::styled(
                        format!(" {} ", oid.get(..7).unwrap_or(oid)),
                        fg(DIM),
                    ));
                    for name in refs.iter().take(3) {
                        let (text, style) = if let Some(tag) = name.strip_prefix("tag: refs/tags/")
                        {
                            (tag, fg(WARN))
                        } else if let Some(remote) = name.strip_prefix("refs/remotes/") {
                            (remote, fg(DIM))
                        } else if name.contains("@{") {
                            (name.as_str(), fg(DIM))
                        } else {
                            (
                                name.strip_prefix("refs/heads/").unwrap_or(name),
                                strong(ACCENT),
                            )
                        };
                        spans.push(Span::styled(format!("{text} "), style));
                    }
                    spans.push(Span::styled(subject.clone(), name_style));
                }
                Item::Branch { name, remote, .. } => {
                    let here = !*remote
                        && self.status.as_ref().and_then(|s| s.basis.branch.as_ref()) == Some(name);
                    spans.push(Span::styled(if here { "● " } else { "  " }, fg(ACCENT)));
                    spans.push(Span::styled(
                        name.clone(),
                        if *remote && !selected {
                            fg(DIM)
                        } else {
                            name_style
                        },
                    ));
                }
                Item::Tree(tree) => {
                    let here = tree.root == self.repo.root;
                    spans.push(Span::styled(if here { "● " } else { "  " }, fg(ACCENT)));
                    spans.push(Span::styled(item.name(), name_style));
                    if let Some(dir) = tree.root.file_name() {
                        spans.push(Span::styled(
                            format!("  {}", label(&dir.to_string_lossy())),
                            fg(DIM),
                        ));
                    }
                }
                Item::Stash { key, subject, .. } => {
                    spans.push(Span::styled(format!("{key} "), fg(DIM)));
                    spans.push(Span::styled(subject.clone(), name_style));
                }
                Item::Group(_) => spans.push(Span::styled(item.name(), name_style)),
            }
            // Clip the row, keeping the marks at the right edge.
            let mut used = 0;
            let limit = room.saturating_sub(marks.width() + 1);
            let mut fitted = Vec::new();
            for span in spans {
                let w = span.content.width();
                if used + w <= limit {
                    used += w;
                    fitted.push(span);
                } else {
                    let rest = clip(&span.content, limit.saturating_sub(used));
                    used += rest.width();
                    fitted.push(Span::styled(rest, span.style));
                    break;
                }
            }
            if !marks.is_empty() {
                fitted.push(Span::raw(" ".repeat(limit.saturating_sub(used))));
                fitted.push(Span::styled(marks, fg(ACCENT)));
            }
            f.render_widget(Line::from(fitted), row(area, y));
            self.hit.items.push((area.y + y, index));
            y += 1;
        }
        if let (Some((top, first)), Some(graph)) = (graph_rows, &self.graph)
            && let Some(kitty) = &mut self.kitty
        {
            let key = GraphKey {
                first,
                count: graph_count,
                cols: graph_cols,
                generation: self.graph_version,
            };
            let image = match self.graph_image {
                Some((shown, image)) if shown == key => Some(image),
                _ => {
                    let pixels = graph.image(first, graph_count, graph_cols, self.cell);
                    let image = kitty.upload(&pixels, graph_cols, graph_count as u16, 0);
                    if let Some((_, old)) = self.graph_image.take() {
                        kitty.free(old);
                    }
                    if let Some(image) = image {
                        self.graph_image = Some((key, image));
                    }
                    image
                }
            };
            if let Some(image) = image {
                self.placements.push((
                    image,
                    Rect::new(area.x + 3, area.y + top, graph_cols, graph_count as u16),
                ));
            }
        }
    }

    fn detail(&mut self, f: &mut Frame, area: Rect) {
        let info_style = fg(DIM);
        // The patch already has a pinned file heading with its own totals.
        if self.body.stats.is_some() && self.current().is_some_and(|item| item.path().is_some()) {
            self.hit.patch = patch_heading(f, area, &self.body.info, info_style);
            self.pane.draw(f, self.hit.patch);
            return;
        }
        if self.body.title.is_empty() && self.body.error.is_none() {
            return;
        }
        let mut heading = vec![Span::styled(self.body.title.clone(), bold())];
        if let Some((plus, minus)) = self.body.stats {
            heading.push(Span::styled(format!("  +{plus}"), fg(ADDED)));
            heading.push(Span::styled(format!(" −{minus}"), fg(REMOVED)));
        }
        f.render_widget(Line::from(heading), row(area, 0));
        if let Some(error) = &self.body.error {
            f.render_widget(
                Paragraph::new(error.as_str())
                    .wrap(Wrap { trim: false })
                    .style(fg(WARN)),
                below(area, 2),
            );
        } else if self.body.stats.is_some() {
            self.hit.patch = patch_heading(f, below(area, 1), &self.body.info, info_style);
            self.pane.draw(f, self.hit.patch);
        } else {
            f.render_widget(
                Paragraph::new(self.body.info.as_str())
                    .wrap(Wrap { trim: false })
                    .style(info_style),
                below(area, 2),
            );
        }
    }

    fn footer(&self, f: &mut Frame, area: Rect) {
        // The right side: a running task, the last result, or the totals.
        let right = if let Some((name, _)) = &self.task {
            let frame = (self.started.elapsed().as_millis() / 80) as usize % SPINNER.len();
            vec![
                Span::styled(SPINNER[frame], fg(ACCENT)),
                Span::styled(format!(" {name}… "), fg(DIM)),
            ]
        } else if let Some((text, _)) = &self.notice {
            vec![Span::styled(
                format!("{} ", clip(&label(text), area.width as usize / 2)),
                fg(ACCENT),
            )]
        } else if let Some((plus, minus)) = self.body.stats {
            vec![
                Span::styled(format!("+{plus}"), fg(ADDED)),
                Span::styled(format!(" −{minus} "), fg(REMOVED)),
            ]
        } else {
            vec![]
        };
        let k = |action| self.keys.first(action);
        let in_patch = self.focus == Focus::Patch;
        let mut pairs: Vec<(String, &str)> = Vec::new();
        let hunk;
        match self.current() {
            Some(Item::File(change)) if change.side == Side::Conflict => {
                pairs.push((k(A::Ours), "ours"));
                pairs.push((k(A::Theirs), "theirs"));
                if in_patch {
                    pairs.push((k(A::Both), "both"));
                }
                pairs.push((k(A::ConflictSide), "compare"));
                pairs.push((k(A::Edit), "edit"));
            }
            Some(Item::Dir { side, .. }) => {
                let staged = *side == Side::Index;
                pairs.push((k(A::Stage), if staged { "unstage" } else { "stage" }));
                if !staged {
                    pairs.push((k(A::Discard), "discard"));
                }
                pairs.push((k(A::Tree), "flat list"));
            }
            Some(Item::File(change)) => {
                let staged = change.side == Side::Index;
                let verb = if staged { "unstage" } else { "stage" };
                hunk = if !in_patch {
                    verb.to_owned()
                } else if self.pane.selecting() {
                    format!("{verb} lines")
                } else if let Some((i, n)) = self.pane.hunk() {
                    format!("{verb} hunk {}/{n}", i + 1)
                } else {
                    format!("{verb} hunk")
                };
                pairs.push((k(A::Stage), &hunk));
                if in_patch {
                    pairs.push((k(A::Select), "select"));
                } else {
                    pairs.push((k(A::Open), "review"));
                }
                if !staged {
                    pairs.push((k(A::Discard), "discard"));
                }
                pairs.push((k(A::Commit), "commit"));
                if !self.session.notes.is_empty() {
                    pairs.push((k(A::Send), "send review"));
                }
            }
            Some(Item::Tree(_)) => {
                pairs.push((k(A::Open), "open"));
                pairs.push((k(A::RemoveTree), "remove"));
            }
            Some(Item::Submodule { .. }) => {
                pairs.push((k(A::Open), "open"));
                pairs.push((k(A::UpdateSubmodule), "update"));
            }
            Some(Item::Revision(_) | Item::Left(_)) => pairs.push((k(A::Open), "go to change")),
            Some(Item::Group(_)) => pairs.push((k(A::Stage), "stage proposal")),
            Some(Item::Branch { remote, .. }) => {
                pairs.push((k(A::Switch), "switch"));
                pairs.push((k(A::DeleteBranch), "delete"));
                if !*remote {
                    pairs.push((k(A::RenameBranch), "rename"));
                }
                pairs.push((k(A::Upstream), "track"));
                pairs.push((k(A::BranchLog), "commits"));
                pairs.push((k(A::Actions), "merge · rebase"));
            }
            Some(Item::Tag { .. }) => {
                pairs.push((k(A::Checkout), "check out"));
                pairs.push((k(A::PushTag), "push"));
                pairs.push((k(A::DeleteTag), "delete"));
            }
            Some(Item::Remote { .. }) => {
                pairs.push((k(A::RemoveRemote), "remove"));
                pairs.push((k(A::Actions), "add remote"));
            }
            Some(Item::Stash { .. }) => {
                pairs.push((k(A::Apply), "apply"));
                pairs.push((k(A::Pop), "pop"));
                pairs.push((k(A::Drop), "drop"));
            }
            Some(Item::Commit { .. }) if self.anchor.is_some() => {
                pairs.push((k(A::Squash), "squash"));
                pairs.push((k(A::FixupCommit), "fixup"));
                pairs.push((k(A::DropCommit), "drop"));
                pairs.push((k(A::CopyCommits), "copy"));
                pairs.push((k(A::Escape), "cancel"));
            }
            Some(Item::Commit { .. }) if in_patch && self.fits(A::Uncommit) => {
                pairs.push((k(A::Uncommit), "move out of commit"));
                pairs.push((k(A::Select), "select lines"));
                pairs.push((k(A::Escape), "back"));
            }
            Some(Item::Commit { .. }) if self.fits(A::Reword) => {
                pairs.push((k(A::Open), "diff"));
                pairs.push((k(A::Reword), "reword"));
                pairs.push((k(A::Squash), "squash"));
                pairs.push((k(A::DropCommit), "drop"));
                pairs.push((k(A::Select), "range"));
                if self
                    .status
                    .as_ref()
                    .is_some_and(|s| s.staged().next().is_some())
                {
                    pairs.push((k(A::AmendInto), "amend staged into it"));
                }
            }
            Some(Item::Commit { .. }) => {
                pairs.push((k(A::Open), "diff"));
                pairs.push((k(A::Checkout), "check out"));
                pairs.push((k(A::CopyCommits), "copy"));
                pairs.push((k(A::BranchFrom), "branch"));
            }
            None => {
                if self.tab == Tab::Changes {
                    pairs.push((k(A::Pull), "pull"));
                    pairs.push((k(A::Push), "push"));
                }
            }
        }
        if !matches!(
            self.current(),
            Some(Item::Branch { .. } | Item::Remote { .. })
        ) {
            pairs.push((k(A::Actions), "actions"));
        }
        pairs.push((k(A::Help), "keys"));
        let room = (area.width as usize).saturating_sub(width(&right) + 1);
        let mut line = hints(&pairs, room);
        let pad = (area.width as usize).saturating_sub(width(&line) + width(&right));
        line.push(Span::raw(" ".repeat(pad)));
        line.extend(right);
        f.render_widget(Line::from(line), area);
    }

    fn draw_blame(&self, f: &mut Frame, blame: &Blame) {
        let a = f.area();
        let title = format!("blame · {}", path_label(&blame.path));
        let area = panel(
            f,
            &title,
            a.width.saturating_sub(4),
            a.height.saturating_sub(2),
        );
        let height = area.height.saturating_sub(2) as usize;
        let first = blame
            .selected
            .saturating_sub(height / 2)
            .min(blame.lines.len().saturating_sub(height));
        let number = blame.lines.len().to_string().len();
        for (y, (index, line)) in blame
            .lines
            .iter()
            .enumerate()
            .skip(first)
            .take(height)
            .enumerate()
        {
            let selected = index == blame.selected;
            // A run of lines from one commit names it once.
            let repeat = index > first && blame.lines[index - 1].oid == line.oid;
            let (oid, who) = if repeat && !selected {
                (String::new(), String::new())
            } else {
                (
                    line.oid.get(..7).unwrap_or(&line.oid).to_owned(),
                    clip(&line.who, 14),
                )
            };
            let spans = vec![
                Span::styled(if selected { "▸ " } else { "  " }, fg(ACCENT)),
                Span::styled(format!("{oid:7} "), fg(if selected { ACCENT } else { DIM })),
                Span::styled(format!("{who:14} "), fg(DIM)),
                Span::styled(format!("{:>number$}  ", index + 1), fg(DIM)),
                Span::styled(
                    line.text.clone(),
                    if selected { bold() } else { Style::default() },
                ),
            ];
            f.render_widget(Line::from(spans), row(area, y as u16));
        }
        let line = hints(
            &[("enter".into(), "show commit"), ("esc".into(), "close")],
            area.width.into(),
        );
        f.render_widget(Line::from(line), row(area, area.height.saturating_sub(1)));
    }

    fn draw_commit(&mut self, f: &mut Frame, area: Rect, c: &Composer) {
        let staged = c.preview.status.staged().count();
        let left = c.preview.status.changes.len() - staged;
        let mut head = vec![];
        match c.preview.kind {
            Kind::Commit => head.push(Span::styled(" commit", strong(ACCENT))),
            Kind::Amend => head.push(Span::styled(" amend", strong(WARN))),
        }
        head.push(Span::styled(
            format!(" on {}", label(&c.preview.status.basis.name())),
            fg(DIM),
        ));
        if c.preview.kind == Kind::Amend {
            head.push(Span::styled("  · rewrites the last commit", fg(WARN)));
        }
        f.render_widget(Line::from(head), row(area, 0));
        let body = Rect::new(
            area.x,
            area.y + 2,
            area.width,
            area.height.saturating_sub(3),
        );
        let wide = area.width >= 80;
        let column = if wide {
            (area.width * 3 / 10).clamp(30, 52)
        } else {
            area.width
        };
        // The message comes first: it is what this screen is for.
        let message_height = (body.height / 3).clamp(3, 8).min(body.height);
        let label_style = if c.editing { strong(ACCENT) } else { fg(DIM) };
        paint(f, row(body, 0), " message", label_style);
        let message = Rect::new(
            body.x + 1,
            body.y + 1,
            column.saturating_sub(2),
            message_height.saturating_sub(1),
        );
        editor(
            f,
            message,
            &c.input,
            c.editing,
            "summary, then a blank line and details",
        );
        let files_top = message_height + 1;
        let files = Rect::new(
            body.x,
            body.y + files_top,
            column,
            if wide {
                body.height.saturating_sub(files_top)
            } else {
                (c.preview.status.changes.len() as u16 + 2)
                    .min(body.height.saturating_sub(files_top) / 2)
            },
        );
        let changes = c.preview.status.staged().chain(
            c.preview
                .status
                .changes
                .iter()
                .filter(|c| c.side != Side::Index),
        );
        let mut y = 0;
        let mut last = None;
        for change in changes.skip(c.offset) {
            if y >= files.height {
                break;
            }
            let included = change.side == Side::Index;
            if last != Some(included) {
                let (name, count) = if included {
                    ("staged", staged)
                } else {
                    ("left out", left)
                };
                if last.is_some() {
                    y += 1;
                }
                last = Some(included);
                if y >= files.height {
                    break;
                }
                f.render_widget(
                    Line::from(vec![
                        Span::styled(format!(" {name} "), fg(DIM).add_modifier(Modifier::BOLD)),
                        Span::styled(count.to_string(), fg(DIM)),
                    ]),
                    row(files, y),
                );
                y += 1;
                if y >= files.height {
                    break;
                }
            }
            let mut spans = vec![Span::styled(
                format!("   {} ", change.code),
                fg(if included {
                    code_color(change.code)
                } else {
                    DIM
                }),
            )];
            let room = files.width.saturating_sub(6) as usize;
            if included {
                spans.extend(path_spans(&clip(&change.label(), room), Style::default()));
            } else {
                spans.push(Span::styled(clip(&change.label(), room), fg(DIM)));
            }
            f.render_widget(Line::from(spans), row(files, y));
            y += 1;
        }
        let patch = if wide {
            for y in 0..body.height {
                paint(
                    f,
                    Rect::new(body.x + column, body.y + y, 1, 1),
                    "│",
                    fg(DIM),
                );
            }
            Rect::new(
                body.x + column + 2,
                body.y,
                area.width - column - 2,
                body.height,
            )
        } else {
            below(body, files.bottom() - body.y + 1)
        };
        self.pane.draw(f, patch);
        let hint_row = row(area, area.height - 1);
        let right = self
            .notice
            .as_ref()
            .map(|(notice, _)| Span::styled(format!("{notice} "), fg(WARN)));
        let pairs: Vec<(String, &str)> = if c.editing {
            vec![
                ("enter".into(), "commit"),
                ("alt+enter".into(), "new line"),
                ("tab".into(), "review patch"),
                ("esc".into(), "keep draft"),
            ]
        } else {
            vec![
                ("enter".into(), "commit"),
                ("tab".into(), "edit message"),
                ("j k".into(), "scroll"),
                ("[ ]".into(), "files"),
                ("esc".into(), "keep draft"),
            ]
        };
        let rw = right.as_ref().map_or(0, |s| s.content.width());
        let mut line = hints(&pairs, (area.width as usize).saturating_sub(rw));
        if let Some(right) = right {
            let pad = (area.width as usize).saturating_sub(width(&line) + rw);
            line.push(Span::raw(" ".repeat(pad)));
            line.push(right);
        }
        f.render_widget(Line::from(line), hint_row);
    }

    fn draw_text(&mut self, f: &mut Frame, title: &str, text: &str, start: usize, confirm: bool) {
        let wrap = f.area().width.saturating_sub(2).min(76).saturating_sub(6);
        let body = text.lines().map(label).collect::<Vec<_>>().join("\n");
        let content = TextBox::with(&body);
        let (rows, _) = content.wrap(wrap.into());
        let area = panel(f, title, 76, (rows.len().min(20) as u16 + 4).max(6));
        let height = area.height.saturating_sub(2);
        self.hit.scroll_end = rows.len().saturating_sub(height as usize);
        let lines = rows
            .iter()
            .skip(start.min(self.hit.scroll_end))
            .take(height.into())
            .map(|&(from, to)| Line::from(content.chars()[from..to].iter().collect::<String>()))
            .collect::<Vec<_>>();
        f.render_widget(Paragraph::new(lines), Rect { height, ..area });
        let pairs: Vec<(String, &str)> = if confirm {
            vec![("enter".into(), "confirm"), ("esc".into(), "cancel")]
        } else {
            vec![("esc".into(), "close")]
        };
        let mut line = hints(&pairs, area.width.into());
        if self.hit.scroll_end > 0 {
            line.push(Span::styled("↑↓ scroll", fg(DIM)));
        }
        f.render_widget(Line::from(line), row(area, area.height.saturating_sub(1)));
    }

    fn draw_search(&self, f: &mut Frame, search: &Search, menu: bool) {
        let title = if menu { "actions" } else { "find" };
        let area = panel(f, title, 72, 22);
        let prompt = if search.query.is_empty() {
            Span::styled(
                if menu {
                    "what fits the selection comes first · type to find any action"
                } else {
                    "type to filter"
                },
                fg(DIM),
            )
        } else {
            Span::raw(label(&search.query))
        };
        f.render_widget(
            Line::from(vec![
                Span::styled("/ ", fg(ACCENT)),
                prompt,
                Span::styled("▏", fg(ACCENT)),
            ]),
            row(area, 0),
        );
        let room = area.height.saturating_sub(3) as usize;
        let first = (search.selected + 1).saturating_sub(room);
        let rows: Vec<Line> = if menu {
            self.menu(search)
                .into_iter()
                .enumerate()
                .skip(first)
                .take(room)
                .map(|(n, (entry, fits))| {
                    let chosen = n == search.selected;
                    let (key, text) = match entry {
                        Entry::Action(action) => {
                            (self.keys.label(action), action.description().to_owned())
                        }
                        Entry::Custom(i) => (
                            self.commands[i].key.clone().unwrap_or_default(),
                            format!("{}  ·  yours", self.commands[i].name),
                        ),
                    };
                    let style = match (chosen, fits) {
                        (true, _) => strong(ACCENT),
                        (false, true) => Style::default(),
                        (false, false) => fg(DIM),
                    };
                    Line::from(vec![
                        Span::styled(if chosen { "▸ " } else { "  " }, fg(ACCENT)),
                        Span::styled(format!("{key:11}"), fg(if fits { ACCENT } else { DIM })),
                        Span::styled(text, style),
                    ])
                })
                .collect()
        } else {
            self.find(search)
                .into_iter()
                .enumerate()
                .skip(first)
                .take(room)
                .map(|(n, index)| {
                    let chosen = n == search.selected;
                    Line::from(vec![
                        Span::styled(if chosen { "▸ " } else { "  " }, fg(ACCENT)),
                        Span::styled(
                            self.items[index].name(),
                            if chosen {
                                strong(ACCENT)
                            } else {
                                Style::default()
                            },
                        ),
                    ])
                })
                .collect()
        };
        if rows.is_empty() {
            paint(f, row(area, 2), "  no match", fg(DIM));
        }
        for (n, line) in rows.into_iter().enumerate() {
            f.render_widget(line, row(area, n as u16 + 2));
        }
        let line = hints(
            &[
                ("↑↓".into(), "move"),
                ("enter".into(), if menu { "run" } else { "open" }),
                ("esc".into(), "close"),
            ],
            area.width.into(),
        );
        f.render_widget(Line::from(line), row(area, area.height.saturating_sub(1)));
    }
}

/// Long review notes and worktree handoffs can use a few lines without
/// pushing the selected patch out of a short terminal.
fn patch_heading(f: &mut Frame, area: Rect, text: &str, style: Style) -> Rect {
    if text.is_empty() {
        return area;
    }
    let width = usize::from(area.width.saturating_sub(3).max(1));
    let lines: usize = text
        .lines()
        .map(|line| line.width().div_ceil(width).max(1))
        .sum();
    let height = (lines.min(4) as u16).min(area.height.saturating_sub(1));
    f.render_widget(
        Paragraph::new(text).style(style).wrap(Wrap { trim: false }),
        Rect { height, ..area },
    );
    below(area, height)
}
