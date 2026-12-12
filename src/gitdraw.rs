//! Layout for the Git workspace. At small widths the file list and diff
//! share the same space. Both use the same selection as the wide layout.

use ratatui::Frame;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::render::DIM;

const BLUE: Color = Color::Indexed(12);
const GREEN: Color = Color::Indexed(2);
const RED: Color = Color::Indexed(1);
const YELLOW: Color = Color::Indexed(3);

fn fg(color: Color) -> Style {
    Style::default().fg(color)
}
fn strong(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}
fn row(area: Rect, offset: u16) -> Rect {
    Rect::new(
        area.x,
        area.y.saturating_add(offset),
        area.width,
        u16::from(offset < area.height),
    )
}
fn inset(area: Rect, x: u16, y: u16) -> Rect {
    Rect::new(
        area.x.saturating_add(x),
        area.y.saturating_add(y),
        area.width.saturating_sub(x * 2),
        area.height.saturating_sub(y * 2),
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
fn marked(active: bool, focused: bool) -> Style {
    if active {
        if focused {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            strong(BLUE)
        }
    } else {
        Style::default()
    }
}
fn paint(f: &mut Frame, area: Rect, text: impl Into<String>, style: Style) {
    if !area.is_empty() {
        f.render_widget(Line::styled(text.into(), style), area);
    }
}
fn popup(f: &mut Frame, title: &str, width: u16, height: u16) -> Rect {
    let a = f.area();
    let w = width.min(a.width.saturating_sub(2));
    let h = height.min(a.height.saturating_sub(2));
    let area = Rect::new(a.x + (a.width - w) / 2, a.y + (a.height - h) / 2, w, h);
    f.render_widget(Clear, area);
    f.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_style(fg(BLUE))
            .title(Span::styled(format!(" {title} "), strong(BLUE))),
        area,
    );
    inset(area, 2, 1)
}
fn editor(f: &mut Frame, area: Rect, input: &TextBox, active: bool) {
    if area.is_empty() {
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
        paint(f, row(area, (n - skip) as u16), line, Style::default());
        if n == current && active {
            let before: String = input.chars()[start..input.cursor().min(end)]
                .iter()
                .collect();
            let x = before.width().min(area.width.saturating_sub(1) as usize);
            f.set_cursor_position((area.x + x as u16, area.y + (n - skip) as u16));
        }
    }
}
fn side_color(side: Side) -> Color {
    match side {
        Side::Conflict => RED,
        Side::Work => YELLOW,
        Side::Index => GREEN,
        Side::New => BLUE,
    }
}

impl Workspace {
    pub(super) fn draw(&mut self, f: &mut Frame) {
        self.hit = Hit::default();
        let area = f.area();
        if area.width < 24 || area.height < 7 {
            paint(f, row(area, 0), " Enlarge to 24 × 7", fg(YELLOW));
            return;
        }
        let dialog = self.dialog.take();
        match &dialog {
            Some(Dialog::Commit(c)) => self.draw_commit(f, area, c),
            Some(Dialog::Actual(message)) => {
                let h = area.height.min(4);
                f.render_widget(
                    Paragraph::new(message.as_str())
                        .style(strong(YELLOW))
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
                paint(
                    f,
                    row(area, area.height - 1),
                    " Esc  close and refresh",
                    fg(BLUE),
                );
            }
            _ => {
                self.draw_main(f, area);
                match &dialog {
                    Some(Dialog::Menu(search)) => self.draw_search(f, search, true),
                    Some(Dialog::Find(search)) => self.draw_search(f, search, false),
                    Some(Dialog::Prompt(purpose, input)) => {
                        let title = match purpose {
                            Input::Git(A::Stash) => "Stash message  ·  optional".into(),
                            Input::Git(A::NewTree) => "New worktree  ·  branch name".into(),
                            Input::Git(_) => "New branch".into(),
                            Input::To(_) => "Agent pane  ·  blank uses default".into(),
                            Input::Comment(_, target) => {
                                format!("Comment  ·  {}", target_name(target))
                            }
                            Input::Ask(_, target) => format!("Ask  ·  {}", target_name(target)),
                        };
                        let area = popup(f, &title, 80, 9);
                        let height = area.height.saturating_sub(1);
                        editor(f, Rect { height, ..area }, input, true);
                        let verb = if matches!(purpose, Input::Comment(..)) {
                            "save draft"
                        } else {
                            "continue"
                        };
                        paint(
                            f,
                            row(area, height),
                            format!("Enter {verb}   Ctrl+J newline   Esc cancel"),
                            fg(DIM),
                        );
                    }
                    Some(Dialog::Confirm(_, text, offset)) => {
                        self.draw_text(f, "Confirm", text, *offset, true)
                    }
                    Some(Dialog::Report(title, text, offset)) => {
                        self.draw_text(f, title, text, *offset, false)
                    }
                    _ => {}
                }
            }
        }
        self.dialog = dialog;
    }

    fn draw_main(&mut self, f: &mut Frame, area: Rect) {
        let repo = self
            .repo
            .root
            .file_name()
            .map(|p| label(&p.to_string_lossy()))
            .unwrap_or_default();
        let mut header = vec![
            Span::styled(" leaf git  ", strong(GREEN)),
            Span::styled(format!("{repo}  "), strong(Color::Reset)),
        ];
        if let Some(status) = &self.status {
            if let Some(op) = status.basis.operation {
                header.push(Span::styled(
                    format!("{} in progress   ", op.name()),
                    strong(YELLOW),
                ));
            }
            header.push(Span::styled(label(&status.basis.name()), strong(BLUE)));
            if let Some(remote) = &status.upstream {
                header.push(Span::styled(
                    format!(
                        "  →  {}   ↑{} ↓{}",
                        label(remote),
                        status.ahead,
                        status.behind
                    ),
                    fg(DIM),
                ));
            }
            let staged = status.staged().count();
            header.push(Span::styled(format!("    {staged} staged"), fg(GREEN)));
            if !self.session.notes.is_empty() {
                header.push(Span::styled(
                    format!("   Notes  {}", self.session.notes.len()),
                    fg(BLUE),
                ));
            }
            if self.tab != Tab::Trees {
                match &self.handoff {
                    Ok(Some(handoff)) => paint(
                        f,
                        row(area, 2),
                        format!(" {}", handoff.describe(&status.basis)),
                        fg(DIM),
                    ),
                    Ok(None) => {}
                    Err(error) => paint(
                        f,
                        row(area, 2),
                        format!(" {}", label(&error.to_string())),
                        fg(YELLOW),
                    ),
                }
            }
        }
        f.render_widget(Line::from(header), row(area, 0));
        let mut x = area.x + 1;
        let compact = area.width < 92;
        for (tab, action, abbr) in [
            (Tab::Changes, A::Changes, "Changes"),
            (Tab::History, A::History, "Log"),
            (Tab::Branches, A::Branches, "Refs"),
            (Tab::Trees, A::Trees, "Trees"),
            (Tab::Stashes, A::Stashes, "Stash"),
            (Tab::Groups, A::Groups, "Groups"),
            (Tab::Since, A::Since, "Review"),
        ] {
            if tab == Tab::Since && self.session.round.is_none() {
                continue;
            }
            if area.width < 54 && self.tab != tab {
                continue;
            }
            let title = if compact { abbr } else { tab.name() };
            let name = if tab == Tab::Since {
                match self.revisions {
                    Ok(n) => format!("{title} {n}"),
                    Err(_) => "Full review needed".into(),
                }
            } else {
                title.into()
            };
            let text = format!(
                "{} {name}{}",
                self.keys.first(action),
                if compact { " " } else { "   " }
            );
            let rect = Rect::new(
                x,
                area.y + 1,
                (text.width() as u16).min(area.right().saturating_sub(x)),
                1,
            );
            let color = if self.tab == tab {
                strong(BLUE).add_modifier(Modifier::UNDERLINED)
            } else if tab == Tab::Since && matches!(self.revisions,Ok(n) if n>0) {
                strong(YELLOW)
            } else {
                fg(DIM)
            };
            paint(f, rect, text, color);
            self.hit.tabs.push((rect, tab));
            x = rect.right();
        }
        let body = Rect {
            height: area.height - 4,
            ..below(area, 3)
        };
        let wide = area.width >= 76;
        let list = if wide {
            (area.width / 3).clamp(24, 44)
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
            let area = Rect::new(body.x + list, body.y, area.width - list, body.height);
            if wide {
                f.render_widget(
                    Block::default()
                        .borders(Borders::LEFT)
                        .border_style(fg(DIM)),
                    area,
                );
            }
            let panel = inset(area, u16::from(wide), 0);
            self.detail(f, panel);
        }
        self.footer(f, row(area, area.height - 1));
    }

    fn outline(&mut self, f: &mut Frame, area: Rect) {
        if self.items.is_empty() {
            let message = self.body.error.as_deref().unwrap_or_else(|| {
                if self.reading.is_some() {
                    "Loading…"
                } else {
                    self.tab.empty()
                }
            });
            f.render_widget(
                Paragraph::new(format!(" {message}"))
                    .wrap(Wrap { trim: false })
                    .style(fg(DIM)),
                area,
            );
            if self.tab == Tab::Changes && self.body.error.is_none() && self.status.is_some() {
                paint(
                    f,
                    row(area, 2),
                    format!(" {}  Browse history", self.keys.first(A::History)),
                    fg(BLUE),
                );
                if area.width == f.area().width {
                    f.render_widget(
                        Paragraph::new(self.body.info.as_str()).style(fg(DIM)),
                        below(area, 4),
                    );
                }
            }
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
                .filter(|pair| pair[0].section() != pair[1].section())
                .count();
            if self.index - self.offset + 1 + group_count <= height {
                break;
            }
            self.offset += 1;
        }
        let mut y = 0;
        let mut section = "";
        for (index, item) in self.items.iter().enumerate().skip(self.offset) {
            if y >= area.height {
                break;
            }
            if item.section() != section {
                section = item.section();
                let color = match item {
                    Item::File(c) => side_color(c.side),
                    _ => BLUE,
                };
                let count = self.items.iter().filter(|i| i.section() == section).count();
                paint(
                    f,
                    row(area, y),
                    format!(" {section}  {count}"),
                    strong(color),
                );
                y += 1;
                if y >= area.height {
                    break;
                }
            }
            let selected = index == self.index;
            let here = match item {
                Item::Tree(t) => t.root == self.repo.root,
                Item::Branch { name, remote, .. } => {
                    !*remote
                        && self.status.as_ref().and_then(|s| s.basis.branch.as_ref()) == Some(name)
                }
                _ => false,
            };
            let indicator = if selected {
                "›"
            } else if here {
                "●"
            } else {
                " "
            };
            let mut prefix = match item {
                Item::File(c) => format!("{} ", c.code),
                Item::Left(rest) => format!("{} ", rest.change.code),
                Item::Commit { oid, .. } => format!("{} ", crate::git::short(oid)),
                _ => String::new(),
            };
            if let Some(path) = item.path()
                && self
                    .session
                    .notes
                    .iter()
                    .any(|d| d.live.change.path == path)
            {
                prefix.push_str("● ");
            }
            if let Item::File(c) = item
                && self.session.viewed.iter().any(|(seen, _)| seen == c)
            {
                prefix.push_str("✓ ");
            }
            let text = format!("{indicator} {prefix}{}", item.name());
            paint(
                f,
                row(area, y),
                text,
                marked(selected, self.focus == Focus::List),
            );
            self.hit.items.push((area.y + y, index));
            y += 1;
        }
    }

    fn detail(&mut self, f: &mut Frame, area: Rect) {
        let style = if self.focus == Focus::Patch {
            strong(BLUE)
        } else {
            strong(Color::Reset)
        };
        // The patch already has a pinned file heading with its own totals.
        if self.body.stats.is_some() && self.current().is_some_and(|item| item.path().is_some()) {
            self.hit.patch = patch_heading(f, area, &self.body.info, style);
            self.pane.draw(f, self.hit.patch);
            return;
        }
        let mut heading = vec![];
        if let Some((plus, minus)) = self.body.stats {
            heading.push(Span::styled(format!("+{plus} "), fg(GREEN)));
            heading.push(Span::styled(format!("−{minus}  "), fg(RED)));
        }
        let title = if self.body.title.is_empty() && self.body.error.is_none() {
            "Loading…"
        } else {
            &self.body.title
        };
        heading.push(Span::styled(title.to_owned(), style));
        f.render_widget(Line::from(heading), row(area, 0));
        if let Some(error) = &self.body.error {
            f.render_widget(
                Paragraph::new(error.as_str())
                    .wrap(Wrap { trim: false })
                    .style(fg(YELLOW)),
                below(area, 1),
            );
        } else if self.body.stats.is_some() {
            self.hit.patch = patch_heading(f, below(area, 1), &self.body.info, fg(DIM));
            self.pane.draw(f, self.hit.patch);
        } else {
            f.render_widget(
                Paragraph::new(self.body.info.as_str())
                    .wrap(Wrap { trim: false })
                    .style(fg(DIM)),
                below(area, 1),
            );
        }
    }

    fn footer(&self, f: &mut Frame, area: Rect) {
        if let Some((name, _)) = &self.task {
            paint(f, area, format!(" {name}…"), fg(YELLOW));
            return;
        }
        if let Some((text, _)) = &self.notice {
            paint(f, area, format!(" {}", label(text)), strong(BLUE));
            return;
        }
        let mut words = vec![Span::raw(" ")];
        let mut room = area.width.saturating_sub(1) as usize;
        let mut hint = |action, text: &str| {
            let key = self.keys.first(action);
            let size = key.width() + 1 + text.width();
            if !key.is_empty() && size <= room {
                words.push(Span::styled(key, strong(BLUE)));
                words.push(Span::styled(format!(" {text}  "), fg(DIM)));
                room = room.saturating_sub(size + 2);
            }
        };
        match self.current() {
            Some(Item::File(change)) if change.side == Side::Conflict => {
                hint(A::ConflictSide, "compare sides");
                hint(A::Edit, "edit");
                hint(A::Actions, "resolve");
            }
            Some(Item::File(change)) => {
                let verb = if change.side == Side::Index {
                    "unstage"
                } else {
                    "stage"
                };
                let noun = if self.focus == Focus::List {
                    "file".into()
                } else if self.pane.selecting() {
                    "lines".into()
                } else if let Some((i, n)) = self.pane.hunk() {
                    format!("hunk {}/{n}", i + 1)
                } else {
                    "hunk".into()
                };
                hint(A::Stage, &format!("{verb} {noun}"));
                hint(A::Commit, "commit");
                if self.focus == Focus::Patch {
                    hint(A::Select, "select");
                } else {
                    hint(A::Open, "inspect");
                }
                hint(A::Comment, "comment");
                if !self.session.notes.is_empty() {
                    hint(A::Send, "send");
                }
            }
            Some(Item::Tree(_)) => hint(A::Open, "open worktree"),
            Some(Item::Revision(_) | Item::Left(_)) => hint(A::Open, "live change"),
            Some(Item::Group(_)) => hint(A::Stage, "stage proposal"),
            _ => {
                hint(A::ToggleFocus, "focus");
                hint(A::Search, "find");
            }
        }
        hint(A::Actions, "actions");
        hint(A::Help, "keys");
        hint(A::Quit, "quit");
        f.render_widget(Line::from(words), area);
    }

    fn draw_commit(&mut self, f: &mut Frame, area: Rect, c: &Composer) {
        let staged = c.preview.status.staged().count();
        let left = c.preview.status.changes.len() - staged;
        let name = match c.preview.kind {
            Kind::Commit => "Commit locally",
            Kind::Amend => "Amend last commit · rewrites history",
        };
        paint(
            f,
            row(area, 0),
            format!(
                " {name}   ·   {}   ·   {staged} staged   ·   {left} left out",
                label(&c.preview.status.basis.name())
            ),
            strong(GREEN),
        );
        let height = (area.height / 5).clamp(2, 6);
        let top = Rect::new(
            area.x + 1,
            area.y + 1,
            area.width - 2,
            area.height - height - 3,
        );
        let wide = area.width >= 76;
        let mut patch = top;
        if wide || c.editing {
            let list = if wide {
                let width = (area.width / 3).min(42);
                patch = Rect::new(top.x + width, top.y, top.width - width, top.height);
                Rect { width, ..top }
            } else {
                let count = c.preview.status.changes.len().min(4) as u16;
                let height = count.min(top.height / 2);
                patch = below(top, height);
                Rect { height, ..top }
            };
            let changes = c.preview.status.staged().chain(
                c.preview
                    .status
                    .changes
                    .iter()
                    .filter(|c| c.side != Side::Index),
            );
            for (i, change) in changes
                .skip(c.offset)
                .take(list.height as usize)
                .enumerate()
            {
                let included = change.side == Side::Index;
                let marker = if included { "in " } else { "out" };
                let color = if included { GREEN } else { DIM };
                paint(
                    f,
                    row(list, i as u16),
                    format!("{marker}  {}", change.label()),
                    fg(color),
                );
            }
        }
        self.pane.draw(f, patch);
        let start = area.height - height - 2;
        paint(
            f,
            row(area, start),
            " Commit message",
            if c.editing { strong(BLUE) } else { fg(DIM) },
        );
        editor(
            f,
            Rect::new(area.x + 1, area.y + start + 1, area.width - 2, height),
            &c.input,
            c.editing,
        );
        let key = self.keys.first(A::Commit);
        let tip = if let Some((notice, _)) = &self.notice {
            notice.clone()
        } else if c.editing {
            format!(" {key} confirm   Tab inspect patch   Enter newline   Esc keep draft")
        } else {
            format!(" {key} confirm   Tab edit message   j/k scroll   [ ] files   Esc back")
        };
        paint(f, row(area, area.height - 1), tip, strong(BLUE));
    }

    fn draw_text(&mut self, f: &mut Frame, title: &str, text: &str, start: usize, confirm: bool) {
        let width = f.area().width.saturating_sub(2).min(90).saturating_sub(4);
        let body = text.lines().map(label).collect::<Vec<_>>().join("\n");
        let content = TextBox::with(&body);
        let (rows, _) = content.wrap(width.into());
        let area = popup(f, title, 90, (rows.len().min(21) as u16 + 5).max(7));
        let height = area.height.saturating_sub(1);
        self.hit.scroll_end = rows.len().saturating_sub(height as usize);
        let lines = rows
            .iter()
            .skip(start.min(self.hit.scroll_end))
            .take(height.into())
            .map(|&(from, to)| Line::from(content.chars()[from..to].iter().collect::<String>()))
            .collect::<Vec<_>>();
        f.render_widget(Paragraph::new(lines), Rect { height, ..area });
        let hint = if confirm {
            "y confirm   n/Esc cancel   ↑↓ scroll"
        } else {
            "Esc close   ↑↓ scroll"
        };
        paint(
            f,
            row(area, height),
            hint,
            strong(if confirm { YELLOW } else { BLUE }),
        );
    }

    fn draw_search(&self, f: &mut Frame, search: &Search, menu: bool) {
        let title = if menu { "Actions and keys" } else { "Find" };
        let area = popup(f, title, 82, 24);
        paint(
            f,
            row(area, 0),
            format!("› {}▏", label(&search.query)),
            strong(BLUE),
        );
        let room = area.height.saturating_sub(3) as usize;
        let first = (search.selected + 1).saturating_sub(room);
        let labels: Vec<_> = if menu {
            self.menu(search)
                .into_iter()
                .skip(first)
                .take(room)
                .map(|action| format!("{:13} {}", self.keys.label(action), action.description()))
                .collect()
        } else {
            self.find(search)
                .into_iter()
                .skip(first)
                .take(room)
                .map(|index| self.items[index].name())
                .collect()
        };
        for (n, title) in labels.iter().enumerate() {
            paint(
                f,
                row(area, n as u16 + 2),
                title,
                marked(first + n == search.selected, true),
            );
        }
        if labels.is_empty() {
            paint(f, row(area, 2), "No matches", fg(DIM));
        }
        paint(
            f,
            row(area, area.height.saturating_sub(1)),
            "Type to filter   ↑↓ choose   Enter open   Esc cancel",
            fg(DIM),
        );
    }
}

/// Long review notes and worktree handoffs can use a few lines without
/// pushing the selected patch out of a short terminal.
fn patch_heading(f: &mut Frame, area: Rect, text: &str, style: Style) -> Rect {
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
