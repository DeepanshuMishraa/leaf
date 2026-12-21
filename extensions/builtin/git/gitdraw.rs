//! Layout for the Git workspace, after lazygit: a status box, then every
//! list stacked in its own panel on the left, the open one grown and the
//! others previewing their first rows, the patch in a box on the right,
//! and a footer that names the keys for what is selected. At small widths
//! the lists and the patch share the same space.

use ratatui::Frame;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};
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
/// Spans cut to `room` cells, the last one ending in an ellipsis.
fn fit(spans: Vec<Span<'static>>, room: usize) -> Vec<Span<'static>> {
    let mut used = 0;
    let mut fitted = Vec::new();
    for span in spans {
        let w = span.content.width();
        if used + w <= room {
            used += w;
            fitted.push(span);
        } else {
            let rest = clip(&span.content, room.saturating_sub(used));
            fitted.push(Span::styled(rest, span.style));
            break;
        }
    }
    fitted
}
/// `action key` pairs as lazygit writes them, `stage space │ commit c`,
/// dropped from the end when the row runs out of room.
fn hints(pairs: &[(String, &str)], room: usize) -> Vec<Span<'static>> {
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (key, action) in pairs {
        if key.is_empty() {
            continue;
        }
        let gap = if used > 1 { 3 } else { 0 };
        let size = gap + action.width() + 1 + key.width();
        if used + size > room {
            break;
        }
        used += size;
        if gap > 0 {
            spans.push(Span::styled(" │ ", fg(DIM)));
        }
        spans.push(Span::raw(format!("{action} ")));
        spans.push(Span::styled(key.clone(), strong(ACCENT)));
    }
    spans
}
/// A centered dialog in a rounded box. Returns the inner area, padded.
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
        .border_type(BorderType::Rounded)
        .border_style(fg(ACCENT))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            strong(ACCENT),
        )));
    let inner = block.inner(area);
    f.render_widget(block, area);
    Rect::new(
        inner.x + 2,
        inner.y + 1,
        inner.width.saturating_sub(4),
        inner.height.saturating_sub(1),
    )
}
fn editor(f: &mut Frame, area: Rect, input: &TextBox, active: bool, placeholder: &str) {
    if area.is_empty() {
        return;
    }
    if input.is_empty() {
        paint(f, row(area, 0), placeholder, fg(DIM));
        if active {
            f.set_cursor_position((area.x, area.y));
        }
        return;
    }
    let (lines, current) = input.wrap(usize::from(area.width.saturating_sub(1)));
    let chars: Vec<char> = input.text().chars().collect();
    let skip = (current + 1).saturating_sub(area.height as usize);
    for (n, &(start, end)) in lines
        .iter()
        .enumerate()
        .skip(skip)
        .take(area.height as usize)
    {
        let line: String = chars[start..end]
            .iter()
            .map(|c| if c.is_control() { ' ' } else { *c })
            .collect();
        // The first line is the subject Git and GitHub show.
        let style = if n == 0 { bold() } else { Style::default() };
        paint(f, row(area, (n - skip) as u16), line, style);
        if n == current && active {
            let before: String = chars[start..input.cursor().min(end)].iter().collect();
            let x = before.width().min(area.width.saturating_sub(1) as usize);
            f.set_cursor_position((area.x + x as u16, area.y + (n - skip) as u16));
        }
    }
}
/// Staged reads green and working edits red, as in lazygit, so the state
/// of each file shows before its name.
fn change_color(change: &crate::git::Change) -> Color {
    match change.side {
        Side::Index => ADDED,
        Side::Conflict => WARN,
        Side::Work | Side::New => REMOVED,
    }
}
fn section_name(item: &Item) -> &'static str {
    let side = |side| match side {
        Side::Conflict => "conflicts",
        Side::Work => "unstaged",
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
fn tab_title(tab: Tab) -> &'static str {
    match tab {
        Tab::Changes => "Changes",
        Tab::History => "History",
        Tab::Branches => "Branches",
        Tab::Trees => "Worktrees",
        Tab::Stashes => "Stashes",
        Tab::Groups => "Proposals",
        Tab::Since => "Since review",
        Tab::Reflog => "Reflog",
    }
}
/// The mark beside each section in the sidebar.
fn tab_icon(tab: Tab) -> &'static str {
    match tab {
        Tab::Changes => "±",
        Tab::History => "◷",
        Tab::Branches => "⎇",
        Tab::Trees => "⌂",
        Tab::Stashes => "≡",
        Tab::Groups => "◇",
        Tab::Since => "↻",
        Tab::Reflog => "↶",
    }
}
/// Author colors from the terminal's own palette, picked by name so each
/// author keeps one.
const AVATARS: [u8; 6] = [4, 5, 6, 2, 3, 1];
/// Git's relative date, `3 hours ago`, as a list shows it: `3h`. Text
/// it doesn't recognize stays as it is.
fn short_age(when: &str) -> String {
    let words: Vec<&str> = when.split_whitespace().collect();
    let (Some(n), Some(unit)) = (words.first(), words.get(1)) else {
        return when.to_owned();
    };
    let Ok(n) = n.trim_end_matches(',').parse::<u32>() else {
        return when.to_owned();
    };
    let unit = match unit.trim_end_matches(',').trim_end_matches('s') {
        "second" => return "now".into(),
        "minute" => "m",
        "hour" => "h",
        "day" => "d",
        "week" => "w",
        "month" => "mo",
        "year" => "y",
        _ => return when.to_owned(),
    };
    format!("{n}{unit}")
}
/// A path as a file manager shows it: the name, then its folder dimmed.
fn name_first(path: &str, style: Style) -> Vec<Span<'static>> {
    match path.rfind('/') {
        Some(at) if !path.contains(" → ") => vec![
            Span::styled(path[at + 1..].to_owned(), style),
            Span::styled(format!("  {}", &path[..at]), fg(DIM)),
        ],
        _ => vec![Span::styled(path.to_owned(), style)],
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
                    Some(Dialog::Confirm(Confirm::Force(_), text, offset)) => {
                        let pairs = [
                            (self.keys.first(A::ForceDelete), "force delete"),
                            ("esc".into(), "cancel"),
                        ];
                        self.draw_text(f, "branch not merged", text, *offset, &pairs)
                    }
                    Some(Dialog::Confirm(_, text, offset)) => {
                        let pairs = [("enter".into(), "confirm"), ("esc".into(), "cancel")];
                        self.draw_text(f, "confirm", text, *offset, &pairs)
                    }
                    Some(Dialog::Report(title, text, offset)) => {
                        let pairs = [("esc".into(), "close")];
                        self.draw_text(f, &title.to_lowercase(), text, *offset, &pairs)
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

    /// Lines for modes that change what keys do: an operation in progress,
    /// a bisect, a range, copied commits, a comparison or another branch's
    /// history. The last names the way out.
    fn banner(&self) -> Vec<(String, Color)> {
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
            parts.push((format!("{n} commits selected"), ACCENT));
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
        let escapes = self.anchor.is_some()
            || !self.copied.is_empty()
            || self.compare.is_some()
            || (self.rev.is_some() && self.tab == Tab::History);
        if escapes && let Some((text, _)) = parts.last_mut() {
            text.push_str(&format!(" · {} ends", k(A::Escape)));
        }
        parts
    }

    /// A button: its label, then its key, in the terminal's own colors.
    /// Returns the cells it took.
    fn button(&self, f: &mut Frame, x: u16, y: u16, label: &str, key: &str, style: Style) -> Rect {
        let text = format!("{label}  {key}");
        let rect = Rect::new(x, y, text.width() as u16, 1).intersection(f.area());
        f.render_widget(
            Line::from(vec![
                Span::styled(format!("{label}  "), style),
                Span::styled(key.to_owned(), strong(ACCENT)),
            ]),
            rect,
        );
        rect
    }

    /// The top row: where you are, what runs, and the sync buttons.
    fn toolbar(&mut self, f: &mut Frame, area: Rect) {
        let repo = self
            .repo
            .root
            .file_name()
            .map(|p| label(&p.to_string_lossy()))
            .unwrap_or_default();
        let mut left = vec![
            Span::styled("  ◆ ", fg(ADDED)),
            Span::styled(format!("{repo}  "), bold()),
        ];
        let mut ahead = 0;
        if let Some(status) = &self.status {
            left.push(Span::styled("⎇ ", fg(DIM)));
            left.push(Span::styled(label(&status.basis.name()), strong(ACCENT)));
            ahead = status.ahead;
            if status.upstream.is_some() {
                if status.ahead > 0 {
                    left.push(Span::styled(format!("  ↑{}", status.ahead), fg(ADDED)));
                }
                if status.behind > 0 {
                    left.push(Span::styled(format!("  ↓{}", status.behind), fg(WARN)));
                }
                if status.ahead == 0 && status.behind == 0 {
                    left.push(Span::styled("  up to date", fg(DIM)));
                }
            } else if status.basis.branch.is_some() {
                left.push(Span::styled("  not published", fg(DIM)));
            }
            if let Some(op) = status.basis.operation {
                left.push(Span::styled(
                    format!("  {} stopped", op.name()),
                    strong(WARN),
                ));
            }
        }
        if let Some((name, _)) = &self.task {
            let frame = (self.started.elapsed().as_millis() / 80) as usize % SPINNER.len();
            left.push(Span::styled(format!("    {} ", SPINNER[frame]), fg(ACCENT)));
            left.push(Span::styled(format!("{name}…"), fg(DIM)));
        }
        // Buttons from the right edge, dropped when the row is short.
        let k = |action| self.keys.first(action);
        let push = if ahead > 0 {
            format!("Push ↑{ahead}")
        } else {
            "Push".to_owned()
        };
        let buttons = [
            ("Fetch".to_owned(), k(A::Fetch), A::Fetch),
            ("Pull".to_owned(), k(A::Pull), A::Pull),
            (push, k(A::Push), A::Push),
        ];
        let sizes: Vec<u16> = buttons
            .iter()
            .map(|(l, key, _)| (l.width() + key.width() + 2) as u16)
            .collect();
        let total: u16 = sizes.iter().sum::<u16>() + 4 * (buttons.len() as u16 - 1) + 2;
        let room = area.width.saturating_sub(width(&left) as u16 + 2);
        let show = total <= room;
        f.render_widget(
            Line::from(fit(
                left,
                area.width
                    .saturating_sub(if show { total } else { 0 })
                    .into(),
            )),
            area,
        );
        if show {
            let mut x = area.right() - total;
            for ((label, key, action), size) in buttons.iter().zip(sizes) {
                let rect = self.button(f, x, area.y, label, key, Style::default());
                self.hit.buttons.push((rect, *action));
                x += size + 4;
            }
        }
    }

    /// The sections, in the order the sidebar lists them.
    fn sections(&self) -> Vec<Tab> {
        let mut tabs = vec![Tab::Changes, Tab::History];
        if self.session.round.is_some() || self.tab == Tab::Since {
            tabs.push(Tab::Since);
        }
        if self.tab == Tab::Groups {
            tabs.push(Tab::Groups);
        }
        if self.tab == Tab::Reflog {
            tabs.push(Tab::Reflog);
        }
        tabs.extend([Tab::Branches, Tab::Trees, Tab::Stashes]);
        tabs
    }

    /// How many items a section holds, as far as the workspace knows.
    fn count(&self, tab: Tab) -> Option<usize> {
        let n = match tab {
            Tab::Changes => self.status.as_ref()?.changes.len(),
            Tab::Since => self.revisions.as_ref().ok().copied()?,
            Tab::History | Tab::Reflog | Tab::Groups => return None,
            _ if tab == self.tab => self
                .items
                .iter()
                .filter(|i| {
                    matches!(
                        i,
                        Item::Branch { remote: false, .. } | Item::Tree(_) | Item::Stash { .. }
                    )
                })
                .count(),
            _ => self.glance.iter().find(|(t, _)| *t == tab)?.1.len(),
        };
        (n > 0).then_some(n)
    }

    /// A tinted column of sections, as a desktop app's sidebar.
    fn sidebar(&mut self, f: &mut Frame, area: Rect) {
        // A thin rule sets the sidebar apart; the background stays the
        // terminal's own.
        for y in area.y..area.bottom() {
            paint(f, Rect::new(area.right() - 1, y, 1, 1), "│", fg(DIM));
        }
        let tabs = self.sections();
        let mut y = area.y + 1;
        let mut group = "";
        for tab in tabs {
            let heading = if matches!(tab, Tab::Branches | Tab::Trees | Tab::Stashes) {
                "REFS"
            } else {
                "WORKSPACE"
            };
            if heading != group {
                if !group.is_empty() {
                    y += 1;
                }
                group = heading;
                paint(
                    f,
                    Rect::new(area.x + 3, y, area.width.saturating_sub(3), 1),
                    heading,
                    fg(DIM).add_modifier(Modifier::BOLD),
                );
                y += 1;
            }
            if y >= area.bottom() {
                break;
            }
            let open = tab == self.tab;
            let rect = Rect::new(area.x + 1, y, area.width.saturating_sub(3), 1);
            let mut spans = vec![
                Span::styled(if open { "▌ " } else { "  " }, fg(ACCENT)),
                Span::styled(
                    format!("{}  ", tab_icon(tab)),
                    fg(if open { ACCENT } else { DIM }),
                ),
                Span::styled(
                    tab_title(tab).to_owned(),
                    if open {
                        strong(ACCENT)
                    } else {
                        Style::default()
                    },
                ),
            ];
            let room = rect.width as usize;
            if let Some(n) = self.count(tab) {
                let color = if tab == Tab::Since { WARN } else { DIM };
                let n = n.to_string();
                let used = width(&spans);
                spans.push(Span::raw(
                    " ".repeat(room.saturating_sub(used + n.width() + 2)),
                ));
                spans.push(Span::styled(n, fg(color)));
            }
            f.render_widget(Line::from(fit(spans, room)), rect);
            self.hit.tabs.push((rect, tab));
            y += 1;
        }
        // An agent's handoff belongs to the worktree, so it can't be missed.
        if let Some(status) = &self.status
            && self.tab != Tab::Trees
        {
            let note = match &self.handoff {
                Ok(Some(handoff)) => Some((handoff.describe(&status.basis), DIM)),
                Ok(None) => None,
                Err(error) => Some((label(&error.to_string()), WARN)),
            };
            if let Some((text, color)) = note {
                let inner = area.width.saturating_sub(6).max(1);
                let chars: Vec<char> = text.chars().collect();
                let lines: Vec<String> = TextBox::with(&text)
                    .wrap(inner.into())
                    .0
                    .iter()
                    .take(6)
                    .map(|&(a, b)| chars[a..b].iter().collect())
                    .collect();
                let height = lines.len() as u16 + 3;
                if area.bottom() > y + height + 1 {
                    let card = Rect::new(
                        area.x + 1,
                        area.bottom() - height - 1,
                        area.width - 3,
                        height,
                    );
                    paint(
                        f,
                        Rect::new(card.x + 2, card.y + 1, card.width - 3, 1),
                        "◆ Agent handoff",
                        strong(ACCENT),
                    );
                    for (n, line) in lines.into_iter().enumerate() {
                        paint(
                            f,
                            Rect::new(card.x + 2, card.y + 2 + n as u16, card.width - 3, 1),
                            line,
                            fg(color),
                        );
                    }
                }
            }
        }
    }

    /// The sections as a row of tabs, for windows too narrow for a sidebar.
    fn segments(&mut self, f: &mut Frame, area: Rect) {
        let mut tabs: Vec<(Tab, String)> = self
            .sections()
            .into_iter()
            .map(|tab| {
                let mut text = format!("  {} {}", tab_icon(tab), tab_title(tab));
                if let Some(n) = self.count(tab) {
                    text.push_str(&format!(" {n}"));
                }
                text.push_str("  ");
                (tab, text)
            })
            .collect();
        // Drop sections from the end until the row fits; the open one stays.
        let size =
            |tabs: &[(Tab, String)]| -> usize { tabs.iter().map(|(_, t)| t.width() + 1).sum() };
        while size(&tabs) + 1 > area.width as usize {
            let Some(drop) = tabs.iter().rposition(|(tab, _)| *tab != self.tab) else {
                break;
            };
            tabs.remove(drop);
        }
        let mut x = area.x + 1;
        for (tab, text) in tabs {
            let w = (text.width() as u16).min(area.right().saturating_sub(x));
            let rect = Rect::new(x, area.y, w, 1);
            let open = tab == self.tab;
            paint(f, rect, text, if open { strong(ACCENT) } else { fg(DIM) });
            self.hit.tabs.push((rect, tab));
            x += w + 1;
        }
    }

    fn draw_main(&mut self, f: &mut Frame, area: Rect) {
        self.toolbar(f, row(area, 0));
        paint(f, row(area, 1), "─".repeat(area.width.into()), fg(DIM));
        let body = Rect::new(
            area.x,
            area.y + 2,
            area.width,
            area.height.saturating_sub(3),
        );
        let sidebar = if area.width >= 110 && self.sidebar {
            26
        } else {
            0
        };
        let mut content = Rect {
            x: body.x + sidebar,
            width: body.width - sidebar,
            ..body
        };
        if sidebar > 0 {
            self.sidebar(
                f,
                Rect {
                    width: sidebar,
                    ..body
                },
            );
        } else if area.width < 110 {
            self.segments(f, row(content, 1));
            content = below(content, 2);
        }
        let wide = content.width >= 70;
        let list = if wide {
            (content.width * 2 / 5).clamp(34, 70)
        } else if self.focus == Focus::List {
            content.width
        } else {
            0
        };
        if list > 0 {
            self.list_column(
                f,
                Rect {
                    width: list,
                    ..content
                },
            );
        }
        if list < content.width {
            let x = content.x + list;
            if wide {
                for y in content.y..content.bottom() {
                    paint(f, Rect::new(x, y, 1, 1), "│", fg(DIM));
                }
            }
            let gap = u16::from(wide);
            self.detail(
                f,
                Rect::new(
                    x + gap,
                    content.y,
                    content.width - list - gap,
                    content.height,
                ),
            );
        }
        self.footer(f, row(area, area.height - 1));
    }

    /// The open section: its title, any mode under way, the list, and for
    /// Changes the commit card.
    fn list_column(&mut self, f: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::List;
        let mut title = vec![
            Span::styled("  ", Style::default()),
            Span::styled(
                tab_title(self.tab).to_owned(),
                if focused { strong(ACCENT) } else { bold() },
            ),
        ];
        let sub = match self.tab {
            Tab::Changes => self.status.as_ref().map(|s| {
                let n = s.changes.len();
                if n == 1 {
                    "1 file".to_owned()
                } else {
                    format!("{n} files")
                }
            }),
            Tab::History => self.path.as_ref().map(|p| path_label(p)).or_else(|| {
                self.rev.as_ref().map(|r| {
                    label(
                        r.strip_prefix("refs/heads/")
                            .or_else(|| r.strip_prefix("refs/remotes/"))
                            .unwrap_or(r),
                    )
                })
            }),
            _ => None,
        };
        if let Some(sub) = sub {
            title.push(Span::styled(format!("   {sub}"), fg(DIM)));
        }
        if self.tab == Tab::History && (self.path.is_some() || self.rev.is_some()) {
            title.push(Span::styled(
                format!("   {} all commits", self.keys.first(A::Escape)),
                fg(DIM),
            ));
        }
        f.render_widget(Line::from(fit(title, area.width.into())), row(area, 1));
        let mut top = 3;
        for (text, color) in self.banner() {
            let line = vec![
                Span::styled("  ● ", fg(color)),
                Span::styled(text, Style::default()),
            ];
            f.render_widget(Line::from(fit(line, area.width.into())), row(area, top - 1));
            top += 1;
        }
        let mut list = below(area, top);
        if self.tab == Tab::Changes && list.height >= 12 {
            let card = Rect {
                y: list.bottom() - 5,
                height: 5,
                ..list
            };
            self.commit_card(f, card);
            list.height -= 6;
        }
        self.hit.list = list;
        self.outline(f, list);
    }

    /// What the next commit would say, and the button that makes it.
    fn commit_card(&mut self, f: &mut Frame, area: Rect) {
        let Some(status) = self.status.clone() else {
            return;
        };
        let card = Rect::new(
            area.x + 1,
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        paint(
            f,
            Rect {
                x: card.x + 1,
                width: card.width.saturating_sub(1),
                ..row(card, 0)
            },
            "─".repeat(card.width.saturating_sub(1).into()),
            fg(DIM),
        );
        let staged = status.staged().count();
        let draft = self
            .session
            .commit
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        let room = card.width.saturating_sub(4);
        let (text, style) = if draft.is_empty() {
            ("Summary of your change".to_owned(), fg(DIM))
        } else {
            (clip(&draft, room.into()), bold())
        };
        paint(f, Rect::new(card.x + 2, card.y + 1, room, 1), text, style);
        let branch = label(&status.basis.name());
        let (label_text, action, style) = if staged > 0 {
            let files = if staged == 1 { "file" } else { "files" };
            (
                format!("Commit {staged} {files} to {branch}"),
                A::Commit,
                bold(),
            )
        } else if !status.changes.is_empty() {
            (
                "Stage all to commit".to_owned(),
                A::StageAll,
                Style::default(),
            )
        } else {
            ("Nothing to commit".to_owned(), A::Commit, fg(DIM))
        };
        let key = self.keys.first(action);
        let max = room.saturating_sub(key.width() as u16 + 6) as usize;
        let rect = self.button(
            f,
            card.x + 2,
            card.y + 3,
            &clip(&label_text, max),
            &key,
            style,
        );
        self.hit.buttons.push((rect, action));
    }

    /// One item's row, after the selection mark and any graph.
    fn item_spans(&self, item: &Item, name_style: Style, selected: bool) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        let badge =
            |c: &crate::git::Change| Span::styled(format!("{}  ", c.code), strong(change_color(c)));
        match item {
            Item::File(c) if self.tree && !c.label().contains(" → ") => {
                spans.push(Span::raw("  ".repeat(depth(&c.path))));
                spans.push(badge(c));
                let name = c.path.file_name().map(|n| n.to_string_lossy());
                spans.push(Span::styled(
                    label(name.as_deref().unwrap_or_default()),
                    name_style,
                ));
            }
            Item::File(c) => {
                spans.push(badge(c));
                spans.extend(name_first(&c.label(), name_style));
            }
            Item::Dir { path, .. } => {
                spans.push(Span::raw("  ".repeat(depth(path))));
                let name = path.file_name().map(|n| n.to_string_lossy());
                spans.push(Span::styled("▾  ", fg(DIM)));
                spans.push(Span::styled(
                    format!("{}/", label(name.as_deref().unwrap_or_default())),
                    if selected { name_style } else { fg(DIM) },
                ));
            }
            Item::Tag { name, subject, .. } => {
                spans.push(Span::styled("◇  ", fg(WARN)));
                spans.push(Span::styled(name.clone(), name_style));
                spans.push(Span::styled(format!("   {subject}"), fg(DIM)));
            }
            Item::Submodule { path, oid, state } => {
                let (mark, color) = match state {
                    '-' => ("○  ", DIM),
                    '+' => ("◐  ", WARN),
                    'U' => ("!  ", REMOVED),
                    _ => ("●  ", ADDED),
                };
                spans.push(Span::styled(mark, fg(color)));
                spans.push(Span::styled(path_label(path), name_style));
                spans.push(Span::styled(
                    format!("   {}", crate::git::short(oid)),
                    fg(DIM),
                ));
            }
            Item::Remote { name, url } => {
                spans.push(Span::styled("☁  ", fg(DIM)));
                spans.push(Span::styled(name.clone(), name_style));
                spans.push(Span::styled(format!("   {url}"), fg(DIM)));
            }
            Item::Left(rest) => {
                spans.push(badge(&rest.change));
                spans.extend(name_first(&rest.change.label(), name_style));
            }
            Item::Revision(path) => spans.extend(name_first(&path_label(path), name_style)),
            Item::Commit { subject, refs, .. } => {
                for name in refs.iter().take(2) {
                    let (text, color) = if let Some(tag) = name.strip_prefix("tag: refs/tags/") {
                        (tag, WARN)
                    } else if let Some(remote) = name.strip_prefix("refs/remotes/") {
                        (remote, DIM)
                    } else if name.contains("@{") {
                        (name.as_str(), DIM)
                    } else {
                        (name.strip_prefix("refs/heads/").unwrap_or(name), ACCENT)
                    };
                    spans.push(Span::styled(text.to_owned(), fg(color)));
                    spans.push(Span::raw("  "));
                }
                spans.push(Span::styled(subject.clone(), name_style));
            }
            Item::Branch {
                name,
                remote,
                upstream,
                ..
            } => {
                let here = !*remote
                    && self.status.as_ref().and_then(|s| s.basis.branch.as_ref()) == Some(name);
                spans.push(Span::styled(
                    if *remote { "☁  " } else { "⎇  " },
                    fg(if here { ADDED } else { DIM }),
                ));
                spans.push(Span::styled(
                    name.clone(),
                    if *remote && !selected {
                        fg(DIM)
                    } else {
                        name_style
                    },
                ));
                if here {
                    spans.push(Span::styled("   current", fg(ADDED)));
                } else if !*remote && !upstream.is_empty() {
                    spans.push(Span::styled(format!("   {upstream}"), fg(DIM)));
                }
            }
            Item::Tree(tree) => {
                let here = tree.root == self.repo.root;
                spans.push(Span::styled("⌂  ", fg(if here { ADDED } else { DIM })));
                spans.push(Span::styled(item.name(), name_style));
                if let Some(dir) = tree.root.file_name() {
                    spans.push(Span::styled(
                        format!("   {}", label(&dir.to_string_lossy())),
                        fg(DIM),
                    ));
                }
            }
            Item::Stash { key, subject, .. } => {
                spans.push(Span::styled("≡  ", fg(DIM)));
                spans.push(Span::styled(subject.clone(), name_style));
                spans.push(Span::styled(format!("   {key}"), fg(DIM)));
            }
            Item::Group(_) => {
                spans.push(Span::styled("◇  ", fg(ACCENT)));
                spans.push(Span::styled(item.name(), name_style));
            }
        }
        spans
    }

    /// What sits at the right end of a row: when a commit was made and its
    /// ID, or a stash's age.
    fn item_trailer(item: &Item) -> Vec<Span<'static>> {
        match item {
            Item::Commit { oid, by, .. } => {
                let when = by.rsplit("  ·  ").next().unwrap_or(by);
                vec![
                    Span::styled(format!("{}  ", short_age(when)), fg(DIM)),
                    Span::styled(oid.get(..7).unwrap_or(oid).to_owned(), fg(WARN)),
                ]
            }
            _ => Vec::new(),
        }
    }

    fn outline(&mut self, f: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        if self.items.is_empty() {
            let message = self.body.error.clone().unwrap_or_else(|| {
                if self.reading.is_some() && self.status.is_none() {
                    String::new()
                } else {
                    match self.tab {
                        Tab::Changes => "Nothing to commit. The working tree is clean.",
                        Tab::History => "No commits yet.",
                        Tab::Branches => "No branches yet.",
                        Tab::Trees => "No linked worktrees.",
                        Tab::Stashes => "No stashes. Press Z to stash your changes.",
                        Tab::Groups => "No proposals. Ask an agent with : suggest.",
                        Tab::Since => "No edits since the review.",
                        Tab::Reflog => "No reflog yet.",
                    }
                    .to_owned()
                }
            });
            f.render_widget(
                Paragraph::new(message)
                    .wrap(Wrap { trim: false })
                    .style(fg(DIM)),
                Rect {
                    x: area.x + 2,
                    width: area.width.saturating_sub(4),
                    ..area
                },
            );
            return;
        }
        // The rows to draw: section headings with space above them, then
        // items. Headings only help a list with more than one kind of item.
        let sectioned = self
            .items
            .windows(2)
            .any(|pair| section_name(&pair[0]) != section_name(&pair[1]));
        let mut rows: Vec<Option<usize>> = Vec::new();
        let mut headings: Vec<(usize, &'static str, usize)> = Vec::new();
        let mut selected_row = 0;
        let mut section = "";
        for (index, item) in self.items.iter().enumerate() {
            if sectioned && section_name(item) != section {
                section = section_name(item);
                if !rows.is_empty() {
                    rows.push(None);
                }
                let count = self
                    .items
                    .iter()
                    .filter(|i| !matches!(i, Item::Dir { .. }) && section_name(i) == section)
                    .count();
                headings.push((rows.len(), section, count));
                rows.push(None);
            }
            if index == self.index {
                selected_row = rows.len();
            }
            rows.push(Some(index));
        }
        let height = area.height as usize;
        self.offset = self
            .offset
            .min(selected_row)
            .max((selected_row + 1).saturating_sub(height));
        // Keep the selected file's heading in view when it fits.
        if let Some(&(at, ..)) = headings.iter().rev().find(|(at, ..)| *at <= selected_row)
            && selected_row - at < height
        {
            self.offset = self.offset.min(at);
        }
        let focused = self.focus == Focus::List;
        let (focus_tint, cursor_tint) = self.pane.tints();
        let graph_cols = match &self.graph {
            Some(graph) if self.kitty.is_some() => graph.columns(),
            Some(graph) => graph.lanes as u16 * 2,
            None => 0,
        }
        .min(area.width / 4);
        let mut graph_rows = None;
        let mut graph_count = 0;
        let room = area.width.saturating_sub(4) as usize;
        let items = std::mem::take(&mut self.items);
        for (y, entry) in rows.iter().enumerate().skip(self.offset).take(height) {
            let y = (y - self.offset) as u16;
            let line_area = Rect::new(area.x + 2, area.y + y, area.width.saturating_sub(4), 1);
            let Some(index) = *entry else {
                let at = y as usize + self.offset;
                if let Some((_, name, count)) = headings.iter().find(|(row, ..)| *row == at) {
                    f.render_widget(
                        Line::from(vec![
                            Span::styled(name.to_uppercase(), fg(DIM).add_modifier(Modifier::BOLD)),
                            Span::styled(format!("  {count}"), fg(DIM)),
                        ]),
                        line_area,
                    );
                }
                continue;
            };
            let item = &items[index];
            let selected = index == self.index;
            let in_range = self.anchor.is_some_and(|anchor| {
                (anchor.min(self.index)..=anchor.max(self.index)).contains(&index)
            });
            if selected || in_range {
                let line = Rect::new(area.x, area.y + y, area.width, 1);
                let tint = if selected && focused {
                    focus_tint
                } else {
                    cursor_tint
                };
                f.buffer_mut().set_style(line, Style::default().bg(tint));
            }
            let name_style = if selected { bold() } else { Style::default() };
            let mut spans = Vec::new();
            if let (Item::Commit { by, .. }, true) =
                (item, self.tab == Tab::History || self.tab == Tab::Reflog)
            {
                if let Some(graph) = &self.graph
                    && graph_cols > 0
                {
                    if self.kitty.is_some() {
                        // The image is placed over these cells after the rows.
                        spans.push(Span::raw(" ".repeat(graph_cols.into())));
                    } else {
                        for (ch, color) in graph.text(index).into_iter().take(graph_cols.into()) {
                            let style = color.map_or(fg(DIM), |c| {
                                fg(Color::Indexed(
                                    gitgraph::INDEXED[c % gitgraph::INDEXED.len()],
                                ))
                            });
                            spans.push(Span::styled(ch.to_string(), style));
                        }
                    }
                    spans.push(Span::raw(" "));
                    graph_rows.get_or_insert((y, index));
                    graph_count += 1;
                }
                let author = by.split("  ·  ").next().unwrap_or(by);
                if !by.is_empty() && by.contains("  ·  ") {
                    spans.push(Self::avatar(author));
                }
            }
            spans.extend(self.item_spans(item, name_style, selected));
            let mut trailer = Self::item_trailer(item);
            if let Some(path) = item.path()
                && self
                    .session
                    .notes
                    .iter()
                    .any(|d| d.live.change.path == path)
            {
                trailer.push(Span::styled("  ●", fg(ACCENT)));
            }
            if let Item::File(c) = item
                && self.session.viewed.iter().any(|(seen, _)| seen == c)
            {
                trailer.push(Span::styled("  ✓", fg(ADDED)));
            }
            let tail = width(&trailer);
            // A long subject gives way to the trailer only when the row is wide.
            let keep_tail = tail > 0 && room >= 28 + tail;
            let limit = if keep_tail { room - tail - 2 } else { room };
            let mut fitted = fit(spans, limit);
            if keep_tail {
                let used = width(&fitted);
                fitted.push(Span::raw(" ".repeat(room.saturating_sub(used + tail))));
                fitted.extend(trailer);
            }
            f.render_widget(Line::from(fitted), line_area);
            self.hit.items.push((area.y + y, index));
        }
        self.items = items;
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
                    Rect::new(area.x + 2, area.y + top, graph_cols, graph_count as u16),
                ));
            }
        }
    }

    /// An author's initial in a color of their own, so a run of commits
    /// by one person reads at a glance.
    fn avatar(author: &str) -> Span<'static> {
        let initial = author
            .chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".into());
        let hash = author
            .bytes()
            .fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
        Span::styled(
            format!("{initial} "),
            strong(Color::Indexed(AVATARS[hash as usize % AVATARS.len()])),
        )
    }

    /// The patch side: a tinted header that says what the patch is, then
    /// the patch.
    fn detail(&mut self, f: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::Patch;
        let title_style = if focused { strong(ACCENT) } else { bold() };
        let mut left = vec![Span::raw("  ")];
        match self.current() {
            Some(Item::File(c)) => {
                left.extend(name_first(&c.label(), title_style));
                let state = match c.side {
                    Side::Conflict => {
                        format!("conflict · {}", self.conflict.title().to_lowercase())
                    }
                    Side::Work => "unstaged".into(),
                    Side::New => "new file".into(),
                    Side::Index => "staged".into(),
                };
                left.push(Span::styled(format!("   {state}"), fg(change_color(c))));
            }
            _ if !self.body.title.is_empty() => {
                left.push(Span::styled(self.body.title.clone(), title_style));
            }
            _ => {}
        }
        let mut right = Vec::new();
        if focused && let Some((i, n)) = self.pane.hunk() {
            right.push(Span::styled(format!("hunk {} of {n}   ", i + 1), fg(DIM)));
        }
        if let Some((plus, minus)) = self.body.stats {
            right.push(Span::styled(format!("+{plus}"), strong(ADDED)));
            right.push(Span::styled(format!("  −{minus}  "), strong(REMOVED)));
        }
        let room = (area.width as usize).saturating_sub(width(&right) + 1);
        let mut line = fit(left, room);
        line.push(Span::raw(" ".repeat(room.saturating_sub(width(&line)))));
        line.extend(right);
        f.render_widget(Line::from(line), row(area, 1));
        let body = Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(1),
            ..below(area, 4)
        };
        if let Some(error) = &self.body.error {
            f.render_widget(
                Paragraph::new(error.as_str())
                    .wrap(Wrap { trim: false })
                    .style(fg(WARN)),
                Rect {
                    x: body.x + 1,
                    width: body.width.saturating_sub(2),
                    ..body
                },
            );
        } else if self.body.stats.is_some() {
            let info = patch_heading(
                f,
                Rect {
                    x: body.x + 1,
                    width: body.width.saturating_sub(2),
                    ..body
                },
                &self.body.info,
                fg(DIM),
            );
            self.hit.patch = Rect {
                x: body.x,
                width: body.width,
                ..info
            };
            self.pane.draw(f, self.hit.patch);
        } else {
            f.render_widget(
                Paragraph::new(self.body.info.as_str())
                    .wrap(Wrap { trim: false })
                    .style(fg(DIM)),
                Rect {
                    x: body.x + 1,
                    width: body.width.saturating_sub(2),
                    ..body
                },
            );
        }
    }

    /// Key chips for what the selection can do, and the way to everything
    /// else at the right.
    fn footer(&mut self, f: &mut Frame, area: Rect) {
        let k = |action| self.keys.first(action);
        let in_patch = self.focus == Focus::Patch;
        let mut pairs: Vec<(String, String)> = Vec::new();
        let mut add = |key: String, what: &str| pairs.push((key, what.to_owned()));
        match self.current() {
            Some(Item::File(change)) if change.side == Side::Conflict => {
                add(k(A::Ours), "Keep ours");
                add(k(A::Theirs), "Keep theirs");
                if in_patch {
                    add(k(A::Both), "Keep both");
                }
                add(k(A::ConflictSide), "Compare");
                add(k(A::Edit), "Edit");
            }
            Some(Item::Dir { side, .. }) => {
                let staged = *side == Side::Index;
                add(k(A::Stage), if staged { "Unstage" } else { "Stage" });
                if !staged {
                    add(k(A::Discard), "Discard");
                }
                add(k(A::Tree), "Flat list");
            }
            Some(Item::File(change)) => {
                let staged = change.side == Side::Index;
                let verb = if staged { "Unstage" } else { "Stage" };
                let what = if !in_patch {
                    verb.to_owned()
                } else if self.pane.selecting() {
                    format!("{verb} lines")
                } else {
                    format!("{verb} hunk")
                };
                add(k(A::Stage), &what);
                if in_patch {
                    add(k(A::Select), "Select lines");
                } else {
                    add(k(A::Open), "Review");
                }
                if !staged {
                    add(k(A::Discard), "Discard");
                }
                add(k(A::Commit), "Commit");
                if !self.session.notes.is_empty() {
                    add(k(A::Send), "Send review");
                }
            }
            Some(Item::Tree(_)) => {
                add(k(A::Open), "Open");
                add(k(A::RemoveTree), "Remove");
            }
            Some(Item::Submodule { .. }) => {
                add(k(A::Open), "Open");
                add(k(A::UpdateSubmodule), "Update");
            }
            Some(Item::Revision(_) | Item::Left(_)) => add(k(A::Open), "Go to change"),
            Some(Item::Group(_)) => add(k(A::Stage), "Stage proposal"),
            Some(Item::Branch { remote, .. }) => {
                add(k(A::Switch), "Switch");
                add(k(A::NewBranch), "New branch");
                add(k(A::DeleteBranch), "Delete");
                if !*remote {
                    add(k(A::RenameBranch), "Rename");
                }
                add(k(A::BranchLog), "Commits");
            }
            Some(Item::Tag { .. }) => {
                add(k(A::Checkout), "Check out");
                add(k(A::PushTag), "Push");
                add(k(A::DeleteTag), "Delete");
            }
            Some(Item::Remote { .. }) => add(k(A::RemoveRemote), "Remove"),
            Some(Item::Stash { .. }) => {
                add(k(A::Apply), "Apply");
                add(k(A::Pop), "Pop");
                add(k(A::Drop), "Drop");
            }
            Some(Item::Commit { .. }) if self.anchor.is_some() => {
                add(k(A::Squash), "Squash");
                add(k(A::FixupCommit), "Fixup");
                add(k(A::DropCommit), "Drop");
                add(k(A::CopyCommits), "Copy");
                add(k(A::Escape), "Cancel");
            }
            Some(Item::Commit { .. }) if in_patch && self.fits(A::Uncommit) => {
                add(k(A::Uncommit), "Move out of commit");
                add(k(A::Select), "Select lines");
                add(k(A::Escape), "Back");
            }
            Some(Item::Commit { .. }) if self.fits(A::Reword) => {
                add(k(A::Reword), "Reword");
                add(k(A::Squash), "Squash");
                add(k(A::DropCommit), "Drop");
                add(k(A::Select), "Select range");
                if self
                    .status
                    .as_ref()
                    .is_some_and(|s| s.staged().next().is_some())
                {
                    add(k(A::AmendInto), "Amend staged");
                }
            }
            Some(Item::Commit { .. }) => {
                add(k(A::Checkout), "Check out");
                add(k(A::CopyCommits), "Copy");
                add(k(A::BranchFrom), "Branch");
            }
            None => {}
        }
        let notice = self
            .notice
            .as_ref()
            .map(|(text, _)| clip(&label(text), area.width as usize / 2));
        let help = k(A::Help);
        let right_width = help.width()
            + 2
            + " All actions ".width()
            + notice.as_ref().map_or(0, |n| n.width() + 3);
        let room = (area.width as usize).saturating_sub(right_width + 2);
        self.chips(f, row(area, 0), &pairs, room);
        let mut x = area.right().saturating_sub(right_width as u16 + 1);
        if let Some(notice) = notice {
            paint(
                f,
                Rect::new(x, area.y, notice.width() as u16 + 3, 1),
                format!("{notice}   "),
                fg(ACCENT),
            );
            x += notice.width() as u16 + 3;
        }
        self.chips(
            f,
            Rect::new(x, area.y, area.right() - x, 1),
            &[(help, "All actions".to_owned())],
            right_width,
        );
    }

    /// Keys, each followed by what it does.
    fn chips(&self, f: &mut Frame, area: Rect, pairs: &[(String, String)], room: usize) {
        let mut x = area.x + 2;
        let end = area.x + room.min(area.width as usize) as u16;
        for (key, what) in pairs {
            if key.is_empty() {
                continue;
            }
            let chip = key.width() as u16;
            let size = chip + 1 + what.width() as u16 + 4;
            if x + size - 4 > end {
                break;
            }
            let rect = Rect::new(x, area.y, chip, 1);
            paint(f, rect, key.clone(), strong(ACCENT));
            paint(
                f,
                Rect::new(x + chip + 1, area.y, what.width() as u16, 1),
                what.clone(),
                fg(DIM),
            );
            x += size;
        }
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
        // The top row says what this screen makes, where.
        let top = row(area, 0);
        let branch = label(&c.preview.status.basis.name());
        let mut head = vec![Span::styled("  ◆ ", fg(ADDED))];
        match c.preview.kind {
            Kind::Commit => head.push(Span::styled("New commit", bold())),
            Kind::Amend => head.push(Span::styled("Amend the last commit", strong(WARN))),
        }
        head.push(Span::styled("  on  ", fg(DIM)));
        head.push(Span::styled("⎇ ", fg(DIM)));
        head.push(Span::styled(branch, strong(ACCENT)));
        if c.preview.kind == Kind::Amend {
            head.push(Span::styled(
                "   rewrites history that may be published",
                fg(WARN),
            ));
        }
        f.render_widget(Line::from(fit(head, area.width.into())), top);
        let body = Rect::new(
            area.x,
            area.y + 1,
            area.width,
            area.height.saturating_sub(2),
        );
        let wide = area.width >= 80;
        let column = if wide {
            (area.width * 2 / 5).clamp(36, 72)
        } else {
            area.width
        };
        // The message comes first: it is what this screen is for.
        paint(
            f,
            Rect::new(body.x + 2, body.y + 1, column.saturating_sub(4), 1),
            "Message",
            if c.editing { strong(ACCENT) } else { bold() },
        );
        let message_height = (body.height / 3)
            .clamp(5, 10)
            .min(body.height.saturating_sub(3));
        let card = Rect::new(
            body.x + 1,
            body.y + 3,
            column.saturating_sub(2),
            message_height,
        );
        f.render_widget(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(fg(if c.editing { ACCENT } else { DIM })),
            card,
        );
        editor(
            f,
            Rect {
                x: card.x + 2,
                y: card.y + 1,
                width: card.width.saturating_sub(4),
                height: card.height.saturating_sub(2),
            },
            &c.input,
            c.editing,
            "Summary, then a blank line and details",
        );
        let files_top = card.bottom() + 1;
        let files = Rect::new(
            body.x + 2,
            files_top,
            column.saturating_sub(4),
            if wide {
                body.bottom().saturating_sub(files_top)
            } else {
                (c.preview.status.changes.len() as u16 + 4)
                    .min(body.bottom().saturating_sub(files_top) / 2)
            },
        );
        let mut lines = Vec::new();
        lines.push(Line::from(vec![
            Span::styled("STAGED", fg(DIM).add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {staged}"), fg(DIM)),
        ]));
        let room = files.width.saturating_sub(3) as usize;
        for change in c.preview.status.staged() {
            let mut spans = vec![Span::styled(format!("{}  ", change.code), strong(ADDED))];
            spans.extend(name_first(&change.label(), Style::default()));
            lines.push(Line::from(fit(spans, room)));
        }
        if left > 0 {
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::styled("LEFT OUT", fg(DIM).add_modifier(Modifier::BOLD)),
                Span::styled(format!("  {left}"), fg(DIM)),
            ]));
            for change in c
                .preview
                .status
                .changes
                .iter()
                .filter(|c| c.side != Side::Index)
            {
                lines.push(Line::from(fit(
                    vec![
                        Span::styled(format!("{}  ", change.code), fg(DIM)),
                        Span::styled(change.label(), fg(DIM)),
                    ],
                    room,
                )));
            }
        }
        for (y, line) in lines
            .into_iter()
            .skip(c.offset)
            .take(files.height.into())
            .enumerate()
        {
            f.render_widget(line, row(files, y as u16));
        }
        let patch = if wide {
            for y in body.y..body.bottom() {
                paint(f, Rect::new(body.x + column, y, 1, 1), "│", fg(DIM));
            }
            Rect::new(
                body.x + column + 1,
                body.y,
                body.width - column - 1,
                body.height,
            )
        } else {
            below(body, files.bottom() - body.y + 1)
        };
        if !patch.is_empty() {
            paint(
                f,
                Rect::new(patch.x + 2, patch.y + 1, patch.width.saturating_sub(4), 1),
                "What this commit holds",
                if c.editing { bold() } else { strong(ACCENT) },
            );
            self.pane.draw(
                f,
                Rect {
                    x: patch.x + 1,
                    width: patch.width.saturating_sub(1),
                    ..below(patch, 4)
                },
            );
        }
        let pairs: Vec<(String, String)> = if c.editing {
            vec![
                ("enter".into(), "Commit".into()),
                ("alt+enter".into(), "New line".into()),
                ("tab".into(), "Review patch".into()),
                ("esc".into(), "Keep draft".into()),
            ]
        } else {
            vec![
                ("enter".into(), "Commit".into()),
                ("tab".into(), "Edit message".into()),
                ("j k".into(), "Scroll".into()),
                ("[ ]".into(), "Files".into()),
                ("esc".into(), "Keep draft".into()),
            ]
        };
        let foot = row(area, area.height - 1);
        let notice = self.notice.as_ref().map(|(n, _)| label(n));
        let rw = notice.as_ref().map_or(0, |n| n.width() + 2);
        self.chips(f, foot, &pairs, (foot.width as usize).saturating_sub(rw));
        if let Some(notice) = notice {
            paint(
                f,
                Rect::new(foot.right().saturating_sub(rw as u16), foot.y, rw as u16, 1),
                notice,
                fg(WARN),
            );
        }
    }

    fn draw_text(
        &mut self,
        f: &mut Frame,
        title: &str,
        text: &str,
        start: usize,
        pairs: &[(String, &str)],
    ) {
        let wrap = f.area().width.saturating_sub(2).min(76).saturating_sub(6);
        let body = text.lines().map(label).collect::<Vec<_>>().join("\n");
        let rows = word_wrap(&body, wrap.into());
        let area = panel(f, title, 76, (rows.len().min(20) as u16 + 4).max(6));
        let height = area.height.saturating_sub(2);
        self.hit.scroll_end = rows.len().saturating_sub(height as usize);
        let lines = rows
            .into_iter()
            .skip(start.min(self.hit.scroll_end))
            .take(height.into())
            .map(Line::from)
            .collect::<Vec<_>>();
        f.render_widget(Paragraph::new(lines), Rect { height, ..area });
        let mut line = hints(pairs, area.width.into());
        if self.hit.scroll_end > 0 {
            line.push(Span::styled("↑↓ scroll", fg(DIM)));
        }
        f.render_widget(Line::from(line), row(area, area.height.saturating_sub(1)));
    }

    fn draw_search(&self, f: &mut Frame, search: &Search, menu: bool) {
        let title = if menu { "Actions" } else { "Find" };
        let area = if menu {
            panel(f, title, 78, 32)
        } else {
            panel(f, title, 72, 22)
        };
        let prompt = if search.query.is_empty() {
            Span::styled(
                if menu {
                    "type to search actions"
                } else {
                    "type to filter"
                },
                fg(DIM),
            )
        } else {
            Span::raw(label(&search.query.text()))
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
            // Headings sit between the actions; keep the chosen one in view.
            let mut lines = Vec::new();
            let mut chosen_row = 0;
            let mut heading = "";
            for (n, (entry, fits)) in self.menu(search).into_iter().enumerate() {
                let group = match entry {
                    Entry::Custom(_) => "Your commands",
                    Entry::Action(_) if !fits => "Not for this selection",
                    Entry::Action(action) if self.context(action) == Some(true) => {
                        "For this selection"
                    }
                    Entry::Action(action) => crate::gitkeys::GROUPS[action.group().0],
                };
                if group != heading {
                    heading = group;
                    if !lines.is_empty() {
                        lines.push(Line::default());
                    }
                    lines.push(Line::from(Span::styled(
                        format!(" {group}"),
                        fg(DIM).add_modifier(Modifier::BOLD),
                    )));
                }
                if n == search.selected {
                    chosen_row = lines.len();
                }
                lines.push(self.menu_line(entry, fits, n == search.selected));
            }
            let first = (chosen_row + 1).saturating_sub(room);
            lines.into_iter().skip(first).take(room).collect()
        } else {
            Vec::new()
        };
        let rows: Vec<Line> = if menu {
            rows
        } else {
            self.find(search)
                .into_iter()
                .enumerate()
                .skip(first)
                .take(room)
                .map(|(n, index)| {
                    let chosen = n == search.selected;
                    let line = Line::from(vec![
                        Span::raw(" "),
                        Span::styled(
                            self.items[index].name(),
                            if chosen { bold() } else { Style::default() },
                        ),
                    ]);
                    if chosen {
                        line.style(Style::default().bg(self.pane.tints().0))
                    } else {
                        line
                    }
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

    fn menu_line(&self, entry: Entry, fits: bool, chosen: bool) -> Line<'static> {
        let (key, text) = match entry {
            Entry::Action(action) => (self.keys.label(action), action.description().to_owned()),
            Entry::Custom(i) => (
                self.commands[i].key.clone().unwrap_or_default(),
                self.commands[i].name.clone(),
            ),
        };
        let style = match (chosen, fits) {
            (true, _) => bold(),
            (false, true) => Style::default(),
            (false, false) => fg(DIM),
        };
        let line = Line::from(vec![
            Span::raw("   "),
            Span::styled(
                format!("{key:11}"),
                if fits { strong(ACCENT) } else { fg(DIM) },
            ),
            Span::styled(text, style),
        ]);
        if chosen {
            line.style(Style::default().bg(self.pane.tints().0))
        } else {
            line
        }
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

/// Splits read-only text into rows of at most `width` columns. Rows break
/// at spaces, so words and the commands Git suggests stay whole, and a
/// wrapped row never starts with the space it broke at. Only a word wider
/// than a row breaks inside.
fn word_wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut row = String::new();
        let mut used = 0;
        let mut wrapped = false;
        for (at, word) in line.split(' ').enumerate() {
            let cells = word.width();
            if at > 0 {
                if used > 0 && used + 1 + cells > width {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                    wrapped = true;
                    if word.is_empty() {
                        continue;
                    }
                } else if !(wrapped && used == 0) {
                    row.push(' ');
                    used += 1;
                }
            }
            for ch in word.chars() {
                let cells = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if used > 0 && used + cells > width {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                    wrapped = true;
                }
                row.push(ch);
                used += cells;
            }
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_text_wraps_at_spaces_and_breaks_only_words_wider_than_a_row() {
        let text = "error: the branch 'prototype/console-screen-groups' is not fully merged\n  hint: run it";
        assert_eq!(
            word_wrap(text, 40),
            [
                "error: the branch",
                "'prototype/console-screen-groups' is not",
                "fully merged",
                "  hint: run it",
            ]
        );
        assert_eq!(word_wrap("one  two", 3), ["one", "two"]);
        assert_eq!(word_wrap("abcdefgh ij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(word_wrap("a\n\nb", 4), ["a", "", "b"]);
    }

    #[test]
    fn git_dates_shorten_to_a_number_and_a_unit() {
        assert_eq!(short_age("3 hours ago"), "3h");
        assert_eq!(short_age("1 year, 2 months ago"), "1y");
        assert_eq!(short_age("12 seconds ago"), "now");
        assert_eq!(short_age("5 weeks ago"), "5w");
        assert_eq!(short_age("yesterday"), "yesterday");
    }

    #[test]
    fn a_path_reads_name_first_with_its_folder_after() {
        let spans = name_first("src/git/view.rs", Style::default());
        assert_eq!(spans[0].content, "view.rs");
        assert_eq!(spans[1].content, "  src/git");
    }
}
