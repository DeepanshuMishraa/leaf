//! A database browser with a shared spreadsheet grid and a SQL drawer.
//! The terminal keeps taking input while the database reads on a worker thread.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Widget};

use super::*;
use crate::database::{self, SQL_BYTES, Snapshot, Stamp, Table, View};
use crate::dbkeys::{DbAction as A, DbInputAction as Input};
use crate::sqlcomplete::Completion;
use crate::windowtitle::window_title;

const POLL: Duration = Duration::from_millis(80);
const SIDEBAR_BREAKPOINT: u16 = 72;
const SQLITE_INTERVAL: Duration = Duration::from_millis(750);
const POSTGRES_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum Failed {
    #[error("Could not open {path} as SQLite ({cause}).", path = .path.display())]
    Open {
        path: PathBuf,
        cause: database::Failed,
    },
    #[error("{0}")]
    Database(#[from] database::Failed),
    #[error("The terminal failed ({0}).")]
    Terminal(#[from] io::Error),
}

pub enum Source {
    Sqlite(PathBuf),
    Postgres(Box<crate::pg::Target>),
}

type Reply = Result<Snapshot, database::Failed>;

struct Request {
    view: View,
    refresh: bool,
    done: Sender<Reply>,
}

struct Worker {
    send: Sender<Request>,
    path: Option<PathBuf>,
}

impl Worker {
    fn start(source: Source) -> Result<(Self, String), database::Failed> {
        let (send, receive) = mpsc::channel::<Request>();
        let (path, title) = match &source {
            Source::Sqlite(path) => (
                Some(path.clone()),
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
            ),
            Source::Postgres(target) => (None, target.title()),
        };
        std::thread::Builder::new()
            .name("leaf-database".into())
            .spawn(move || match source {
                Source::Sqlite(path) => {
                    for job in receive {
                        let _ = job.done.send(database::load(&path, job.view));
                    }
                }
                Source::Postgres(target) => match crate::pg::Session::new(*target) {
                    Ok(mut session) => {
                        for job in receive {
                            let _ = job.done.send(session.load(job.view, job.refresh));
                        }
                    }
                    Err(error) => {
                        if let Ok(job) = receive.recv() {
                            let _ = job.done.send(Err(error));
                        }
                    }
                },
            })
            .map_err(database::Failed::Worker)?;
        Ok((Self { send, path }, title))
    }

    fn stamp(&self) -> Option<Stamp> {
        self.path.as_deref().map(Stamp::read)
    }

    fn interval(&self) -> Duration {
        if self.path.is_some() {
            SQLITE_INTERVAL
        } else {
            POSTGRES_INTERVAL
        }
    }

    fn request(&self, view: View, refresh: bool) -> Receiver<Reply> {
        let (done, receive) = mpsc::channel();
        let _ = self.send.send(Request {
            view,
            refresh,
            done,
        });
        receive
    }

    fn error(&self, cause: database::Failed) -> Failed {
        match &self.path {
            Some(path) => Failed::Open {
                path: path.clone(),
                cause,
            },
            None => Failed::Database(cause),
        }
    }
}

#[derive(Default)]
struct Editor {
    text: String,
    cursor: usize,
    open: bool,
    completion: Option<Completion>,
}

impl Editor {
    /// Replaces the word before the cursor with the highlighted suggestion.
    fn complete(&mut self) {
        let Some(completion) = self.completion.take() else {
            return;
        };
        if let Some(item) = completion.current() {
            self.text.drain(completion.start..self.cursor);
            self.cursor = completion.start;
            self.insert(&item.text);
        }
    }

    fn insert(&mut self, text: &str) {
        let room = SQL_BYTES.saturating_sub(self.text.len());
        let end = text.floor_char_boundary(room.min(text.len()));
        self.text.insert_str(self.cursor, &text[..end]);
        self.cursor += end;
    }

    fn control(&mut self, action: Input) {
        let previous = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(self.cursor, |(i, _)| i);
        let next = self.cursor
            + self.text[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        let start = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i);
        match action {
            Input::Left => self.cursor = previous,
            Input::Right => self.cursor = next,
            Input::Home => self.cursor = start,
            Input::End => self.cursor = end,
            Input::Up if start > 0 => {
                let previous_line = &self.text[..start - 1];
                let start = previous_line.rfind('\n').map_or(0, |i| i + 1);
                self.cursor = start;
            }
            Input::Down if end < self.text.len() => self.cursor = end + 1,
            Input::Backspace => {
                self.text.drain(previous..self.cursor);
                self.cursor = previous;
            }
            Input::Delete => {
                self.text.drain(self.cursor..next);
            }
            Input::Accept => self.insert("\n"),
            Input::Indent => self.insert("  "),
            _ => {}
        }
    }

    /// Draws the draft and returns the cursor's cell.
    fn draw(&self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        let before = &self.text[..self.cursor];
        let after = &self.text[self.cursor..];
        let row = before.bytes().filter(|&byte| byte == b'\n').count();
        let height = usize::from(area.height);
        let start = row.saturating_sub(height.saturating_sub(1));
        let mut at = None;
        for (i, text) in self.text.split('\n').enumerate().skip(start).take(height) {
            let y = area.y + (i - start) as u16;
            let width = usize::from(area.width.saturating_sub(2));
            if i != row {
                buf.set_string(area.x + 2, y, fit(&one_line(text), width), Style::default());
                continue;
            }
            let prefix = before.rsplit('\n').next().unwrap_or_default();
            let suffix = after.split('\n').next().unwrap_or_default();
            let display = |text: &str| {
                text.chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect::<String>()
            };
            let prefix = display(prefix);
            let clipped = prefix.width() >= width;
            let keep = width.saturating_sub(1 + usize::from(clipped));
            let (mut left, mut used) = (prefix.len(), 0);
            for (index, c) in prefix.char_indices().rev() {
                let next = used + c.width().unwrap_or(0);
                if next > keep {
                    break;
                }
                used = next;
                left = index;
            }
            let start = if clipped { "…" } else { "" };
            at = Some((area.x + 2 + (start.width() + used) as u16, y));
            let room = width.saturating_sub(start.width() + used + 1);
            let suffix = if room > 0 {
                fit(&display(suffix), room)
            } else {
                String::new()
            };
            buf.set_string(
                area.x + 2,
                y,
                format!("{start}{}▏{suffix}", &prefix[left..]),
                Style::default(),
            );
        }
        at
    }
}

#[derive(Clone, Copy)]
enum Load {
    Navigate,
    Query,
    Refresh,
}

struct Pending {
    done: Receiver<Reply>,
    kind: Load,
    stamp: Option<Stamp>,
}

struct Browser {
    worker: Worker,
    stamp: Option<Stamp>,
    check_at: Instant,
    live: bool,
    tables: Vec<Table>,
    selected: Option<String>,
    view: View,
    more: bool,
    elapsed: Duration,
    grid: App,
    column_widths: HashMap<usize, u16>,
    /// Column names by table key, read from each table's grid header, for SQL completion.
    columns: HashMap<String, Vec<String>>,
    editor: Editor,
    keys: Keymap<A>,
    input: Keymap<Input>,
    sidebar: bool,
    focus: bool,
    table_hits: Vec<(u16, usize)>,
    table_cursor: usize,
    table_top: usize,
    side: Rect,
    body: Rect,
    sidebar_button: Rect,
    sql_button: Rect,
    narrow: bool,
    notice: Option<String>,
    pending: Option<Pending>,
    queued: Option<(View, Load)>,
    help: bool,
    help_top: u16,
}

impl Browser {
    fn new(
        worker: Worker,
        title: String,
        stamp: Option<Stamp>,
        snapshot: Snapshot,
        keys: Keymap<A>,
        input: Keymap<Input>,
        colors: Colors,
    ) -> Self {
        let mut app = Self {
            live: worker.path.is_some(),
            check_at: Instant::now() + worker.interval(),
            worker,
            stamp,
            tables: Vec::new(),
            selected: None,
            view: View::rows(None),
            more: false,
            elapsed: Duration::ZERO,
            grid: App::new(title, Vec::new(), Keymap::default(), colors),
            column_widths: HashMap::new(),
            columns: HashMap::new(),
            editor: Editor::default(),
            keys,
            input,
            sidebar: true,
            focus: false,
            table_hits: Vec::new(),
            table_cursor: 0,
            table_top: 0,
            side: Rect::ZERO,
            body: Rect::ZERO,
            sidebar_button: Rect::ZERO,
            sql_button: Rect::ZERO,
            narrow: false,
            notice: None,
            pending: None,
            queued: None,
            help: false,
            help_top: 0,
        };
        app.apply(snapshot, Load::Navigate);
        app
    }

    fn apply(&mut self, snapshot: Snapshot, kind: Load) {
        self.tables = snapshot.tables;
        if let Some(table) = snapshot.view.table() {
            let changed = self.selected.as_deref() != Some(table);
            self.selected = Some(table.to_owned());
            if changed {
                let index = self.table_index();
                self.reveal_table(index);
            }
        } else if !self
            .tables
            .iter()
            .any(|table| self.selected.as_deref() == Some(table.key().as_str()))
        {
            self.selected = self.tables.first().map(Table::key);
        }
        match snapshot.grid {
            Ok(result) => {
                self.notice = None;
                self.grid.notice = None;
                if matches!(kind, Load::Query)
                    && matches!(&snapshot.view, View::Sql(sql) if *sql == self.editor.text)
                {
                    self.editor.open = false;
                }
                let same_view = snapshot.view == self.view;
                let old = self.grid.tabs.pop();
                self.more = false;
                if let Some(result) = result {
                    if let View::Rows {
                        table: Some(table), ..
                    } = &snapshot.view
                        && let Some(header) = result.sheet.rows.first()
                    {
                        self.columns.insert(table.clone(), header.clone());
                    }
                    self.more = result.more;
                    self.elapsed = result.elapsed;
                    let mut tab = Tab::new(result.sheet);
                    tab.database = true;
                    if let Some(old) =
                        old.filter(|old| same_view && old.sheet.rows[0] == tab.sheet.rows[0])
                    {
                        for (&col, &width) in &self.column_widths {
                            tab.widths[col] = width;
                        }
                        tab.go(old.cursor, false);
                        tab.anchor = old.anchor.filter(|pos| pos.row < tab.lines());
                        tab.left = old.left;
                        tab.top = old.top;
                        tab.follow = old.follow;
                    } else {
                        self.column_widths.clear();
                        if tab.lines() > 1 {
                            tab.go(Pos { row: 1, col: 0 }, false);
                        }
                    }
                    self.grid.tabs.push(tab);
                }
                self.view = snapshot.view;
            }
            Err(error) => {
                self.notice = Some(error.to_string());
                if matches!(kind, Load::Navigate) {
                    self.view = snapshot.view;
                    self.grid.tabs.clear();
                    self.more = false;
                }
            }
        }
    }

    fn load(&mut self, view: View, kind: Load) {
        // Keep only the latest request while SQLite finishes the current read.
        if self.pending.is_some() {
            self.queued = Some((view, kind));
            return;
        }
        let stamp = self.worker.stamp();
        let done = self.worker.request(view, matches!(kind, Load::Refresh));
        self.pending = Some(Pending { done, kind, stamp });
        self.notice = None;
    }

    fn tick(&mut self) -> bool {
        if let Some(pending) = &self.pending {
            let reply = pending.done.try_recv();
            if matches!(reply, Err(TryRecvError::Empty)) {
                return false;
            }
            let Some(Pending { kind, stamp, .. }) = self.pending.take() else {
                return false;
            };
            let retry = match &reply {
                Ok(Ok(snapshot)) => snapshot
                    .grid
                    .as_ref()
                    .err()
                    .is_some_and(database::Failed::busy),
                Ok(Err(error)) => error.busy(),
                Err(_) => false,
            };
            if !retry {
                self.stamp = stamp;
            }
            match reply {
                Ok(Ok(snapshot)) => self.apply(snapshot, kind),
                Ok(Err(error)) => self.notice = Some(error.to_string()),
                Err(_) => self.notice = Some("The database worker stopped.".into()),
            }
            if let Some((view, kind)) = self.queued.take() {
                self.load(view, kind);
            }
            return true;
        }
        if self.live && Instant::now() >= self.check_at {
            self.check_at = Instant::now() + self.worker.interval();
            if self.worker.path.is_none() || self.worker.stamp() != self.stamp {
                self.load(self.view.clone(), Load::Refresh);
                return true;
            }
        }
        false
    }

    fn table_index(&self) -> usize {
        self.tables
            .iter()
            .position(|table| self.selected.as_deref() == Some(table.key().as_str()))
            .unwrap_or(0)
    }

    fn select_table(&mut self, index: usize) {
        if let Some(table) = self.tables.get(index) {
            self.table_cursor = index;
            self.load(View::rows(Some(table.key())), Load::Navigate);
        }
    }

    fn back(&mut self) -> bool {
        self.editor.completion = None;
        if self.editor.open {
            self.editor.open = false;
        } else if self.focus {
            self.focus = false;
        } else if !matches!(self.view, View::Rows { .. }) {
            self.load(View::rows(self.selected.clone()), Load::Navigate);
        } else {
            return false;
        }
        true
    }

    fn open_sql(&mut self, fresh: bool) {
        if fresh || self.editor.text.is_empty() {
            self.editor.text = self.tables.get(self.table_index()).map_or_else(
                || "SELECT ".into(),
                |table| format!("SELECT *\nFROM {}", table.reference()),
            );
            self.editor.cursor = self.editor.text.len();
        }
        self.editor.completion = None;
        self.editor.open = true;
        self.focus = false;
    }

    fn toggle_sidebar(&mut self) {
        if self.narrow {
            self.focus_sidebar(!self.focus);
        } else {
            self.sidebar = !self.sidebar;
            if !self.sidebar {
                self.focus = false;
            }
        }
    }

    fn focus_sidebar(&mut self, open: bool) {
        self.focus = open;
        if open {
            self.editor.open = false;
            self.grid.prompt = None;
            self.sidebar = true;
            self.table_cursor = self.table_index();
            self.reveal_table(self.table_cursor);
        }
    }

    fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if self.help {
            let last = (A::TABLE.len() + Input::TABLE.len() + 1) as u16;
            match self.keys.actions(&key).first() {
                Some(A::Down) => self.help_top = (self.help_top + 1).min(last),
                Some(A::Up) => self.help_top = self.help_top.saturating_sub(1),
                Some(A::ScreenDown) => self.help_top = (self.help_top + 8).min(last),
                Some(A::ScreenUp) => self.help_top = self.help_top.saturating_sub(8),
                _ => self.help = false,
            }
            return;
        }
        if self.editor.open {
            let actions = self.keys.actions_while_typing(&key);
            let input = self.input.actions_while_typing(&key);
            if let Some(completion) = &mut self.editor.completion {
                if actions.contains(&A::Back) {
                    self.editor.completion = None;
                    return;
                }
                match input.first() {
                    Some(Input::Up) => return completion.step(false),
                    Some(Input::Down) => return completion.step(true),
                    Some(Input::Accept | Input::Indent) => return self.editor.complete(),
                    _ => {}
                }
            }
            // Typing and deleting refresh the suggestions. Anything else closes them.
            let mut suggest = false;
            if let Some(action) = actions
                .into_iter()
                .find(|a| matches!(a, A::Back | A::Run | A::ClearSql | A::InsertColumn))
            {
                match action {
                    A::Back => {
                        self.back();
                    }
                    A::Run => self.load(View::Sql(self.editor.text.clone()), Load::Query),
                    A::ClearSql => {
                        self.editor.text.clear();
                        self.editor.cursor = 0;
                    }
                    A::InsertColumn => {
                        if let Some(tab) = self.grid.tabs.first() {
                            let col = tab.cell(Pos {
                                row: 0,
                                col: tab.cursor.col,
                            });
                            self.editor.insert(&database::identifier(col));
                        }
                    }
                    _ => {}
                }
            } else if let Some(action) = input.first().copied() {
                if action == Input::Quit {
                    self.grid.quit = true;
                } else {
                    self.editor.control(action);
                    suggest = matches!(action, Input::Backspace | Input::Delete);
                }
            } else if let Some(c) = typed(key) {
                self.editor.insert(c.encode_utf8(&mut [0; 4]));
                suggest = true;
            }
            self.editor.completion = if suggest && self.editor.open {
                Completion::suggest(
                    &self.editor.text,
                    self.editor.cursor,
                    &self.tables,
                    &self.columns,
                )
            } else {
                None
            };
            return;
        }
        if self.grid.prompt.is_some() {
            if self.keys.actions_while_typing(&key).contains(&A::Back) {
                self.grid.prompt = None;
            } else {
                match self.input.actions_while_typing(&key).first() {
                    Some(Input::Quit) => self.grid.quit = true,
                    Some(Input::Accept) => {
                        if let Some(prompt) = self.grid.prompt.take() {
                            self.grid.submit(prompt);
                        }
                    }
                    Some(
                        action @ (Input::Backspace
                        | Input::Delete
                        | Input::Left
                        | Input::Right
                        | Input::Home
                        | Input::End),
                    ) => {
                        if let Some(prompt) = &mut self.grid.prompt {
                            let text = prompt.text();
                            // `left` and `right` reach these held with `ctrl`,
                            // `alt` or `cmd` too, which move by a word or to
                            // an end instead.
                            let held =
                                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER;
                            if matches!(key.code, KeyCode::Left | KeyCode::Right)
                                && key.modifiers.intersects(held)
                            {
                                text.line_key(&key);
                                return;
                            }
                            match action {
                                Input::Backspace => text.backspace(),
                                Input::Delete => text.delete(),
                                Input::Left => text.left(),
                                Input::Right => text.right(),
                                Input::Home => text.jump_start(),
                                _ => text.jump_end(),
                            }
                        }
                    }
                    None => {
                        if let Some(prompt) = &mut self.grid.prompt {
                            if let Some(c) = typed(key) {
                                prompt.text().insert(c.encode_utf8(&mut [0; 4]));
                            } else if key.modifiers.contains(KeyModifiers::CONTROL) {
                                // `ctrl+a`, `ctrl+e`, `ctrl+u` and `ctrl+w`.
                                prompt.text().line_key(&key);
                            }
                        }
                    }
                    _ => {}
                }
            }
            return;
        }

        self.grid.notice = None;
        for action in self.keys.actions(&key) {
            match action {
                A::Quit => self.grid.quit = true,
                A::Help => {
                    self.help = true;
                    self.help_top = 0;
                }
                A::Back if self.back() => {}
                A::Tables => self.toggle_sidebar(),
                A::FocusTables => self.focus_sidebar(!self.focus),
                A::Previous => self.select_table(self.table_index().saturating_sub(1)),
                A::Next => self.select_table(
                    (self.table_index() + 1).min(self.tables.len().saturating_sub(1)),
                ),
                A::Schema => {
                    if let Some(name) = &self.selected {
                        self.focus = false;
                        let view = if matches!(self.view, View::Columns(_)) {
                            View::rows(Some(name.clone()))
                        } else {
                            View::Columns(name.clone())
                        };
                        self.load(view, Load::Navigate);
                    }
                }
                A::Sql => self.open_sql(false),
                A::NewSql => self.open_sql(true),
                A::PreviousPage | A::NextPage => {
                    if let View::Rows { table, page } = &self.view {
                        let next = match action {
                            A::PreviousPage if *page > 0 => page - 1,
                            A::NextPage if self.more => page + 1,
                            _ => return,
                        };
                        self.load(
                            View::Rows {
                                table: table.clone(),
                                page: next,
                            },
                            Load::Navigate,
                        );
                    }
                }
                A::Refresh => self.load(self.view.clone(), Load::Refresh),
                A::Live => {
                    self.live = !self.live;
                    self.check_at = Instant::now();
                    self.grid.notice = Some(
                        if self.live {
                            "Live refresh on"
                        } else {
                            "Live refresh paused"
                        }
                        .into(),
                    );
                }
                other if self.focus => {
                    if !self.table_key(other) {
                        continue;
                    }
                }
                A::NextMatch | A::PreviousMatch if self.grid.found.is_none() => {
                    self.grid.notice = Some("Search the current batch first.".into());
                }
                other => {
                    if !other.grid().is_some_and(|action| self.grid.act(action)) {
                        continue;
                    }
                    if matches!(other, A::Wider | A::Narrower)
                        && let Some(tab) = self.grid.tabs.first()
                        && let Some(&width) = tab.widths.get(tab.cursor.col)
                    {
                        self.column_widths.insert(tab.cursor.col, width);
                    }
                }
            }
            return;
        }
    }

    fn table_key(&mut self, action: A) -> bool {
        let last = self.tables.len().saturating_sub(1);
        let current = self.table_cursor.min(last);
        let step = self.side.height.saturating_sub(4).max(1) as usize;
        self.table_cursor = match action {
            A::Up => current.saturating_sub(1),
            A::Down => (current + 1).min(last),
            A::Top => 0,
            A::Bottom => last,
            A::ScreenUp => current.saturating_sub(step),
            A::ScreenDown => (current + step).min(last),
            A::OpenTable => {
                self.select_table(current);
                self.focus = false;
                return true;
            }
            _ => return false,
        };
        self.reveal_table(self.table_cursor);
        true
    }

    fn reveal_table(&mut self, index: usize) {
        let rows = usize::from(self.side.height.saturating_sub(4)).max(1);
        self.table_top = self.table_top.clamp(index.saturating_sub(rows - 1), index);
    }

    fn mouse(&mut self, mouse: MouseEvent) {
        let at = (mouse.column, mouse.row);
        if self.help {
            if matches!(mouse.kind, MouseEventKind::Up(_)) {
                self.grid.dragging = false;
                self.grid.dragged = false;
            }
            return;
        }
        if self.grid.dragging && matches!(mouse.kind, MouseEventKind::Up(_)) {
            self.grid.mouse(mouse);
            return;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            if self.sidebar_button.contains(at.into()) {
                self.toggle_sidebar();
                return;
            }
            if self.sql_button.contains(at.into()) {
                self.open_sql(false);
                return;
            }
        }
        if self.side.contains(at.into()) {
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    let rows = usize::from(self.side.height.saturating_sub(4));
                    self.table_top =
                        (self.table_top + 3).min(self.tables.len().saturating_sub(rows));
                }
                MouseEventKind::ScrollUp => self.table_top = self.table_top.saturating_sub(3),
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some((_, index)) =
                        self.table_hits.iter().find(|(row, _)| *row == mouse.row)
                    {
                        self.editor.open = false;
                        self.focus = false;
                        self.select_table(*index);
                    }
                }
                _ => {}
            }
            return;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) && self.body.contains(at.into()) {
            self.focus = false;
        }
        if self.body.contains(at.into()) && !self.editor.open {
            self.grid.mouse(mouse);
        }
    }

    fn draw(&mut self, area: Rect, buf: &mut Buffer) {
        self.side = Rect::ZERO;
        self.body = Rect::ZERO;
        self.sidebar_button = Rect::ZERO;
        self.sql_button = Rect::ZERO;
        self.table_hits.clear();
        self.grid.geometry = Geometry::default();
        self.narrow = area.width < SIDEBAR_BREAKPOINT;
        if area.width < 24 || area.height < 8 {
            self.label(area, buf, "Enlarge the pane to see the database.", fg_dim());
            return;
        }

        if self.narrow && self.focus {
            self.side = Rect {
                height: area.height - 1,
                ..area
            };
            self.draw_tables(buf, false);
            self.draw_sidebar_button(area, buf, "Close");
            let open = self.hint(A::OpenTable, "Open");
            self.label(
                Rect::new(area.x, area.bottom() - 1, area.width, 1),
                buf,
                &open,
                fg_dim(),
            );
            if self.help {
                self.draw_help(area, buf);
            }
            return;
        }

        let split = self.sidebar && !self.narrow;
        let side_width = if split { (area.width / 3).min(28) } else { 0 };
        let width = area.width - side_width;
        let x = area.x + side_width;
        let footer = Rect::new(x, area.bottom() - 1, width, 1);
        let drawer_height = if self.editor.open {
            (area.height / 3).clamp(3, 8)
        } else {
            0
        };
        let drawer = Rect::new(x, footer.y - drawer_height, width, drawer_height);
        self.body = Rect::new(x, area.y + 1, width, drawer.y - area.y - 1);

        if split {
            self.side = Rect::new(area.x, area.y, side_width, area.height);
            self.draw_tables(buf, true);
        }

        let label = || {
            self.tables
                .get(self.table_index())
                .map_or_else(|| self.grid.title.clone(), Table::label)
        };
        let heading = match &self.view {
            View::Rows { .. } => label(),
            View::Columns(_) => format!("{} / Columns", label()),
            View::Sql(_) => "Query results".into(),
        };
        let header = Rect::new(x, area.y, width, 1);
        self.draw_sidebar_button(header, buf, if split { "Hide sidebar" } else { "Tables" });
        let title = Rect {
            width: self.sidebar_button.x - x,
            ..header
        };
        self.label(
            title,
            buf,
            &heading,
            Style::default().add_modifier(Modifier::BOLD),
        );

        self.grid.geometry.status_y = self.body.bottom();
        if let Some(tab) = self.grid.tabs.first_mut().filter(|_| self.body.height >= 4) {
            draw_grid(
                tab,
                &self.grid.colors,
                self.body,
                buf,
                &mut self.grid.geometry,
            );
        }
        if self.editor.open {
            rule(buf, x, drawer.y, width, "─");
            buf.set_string(x + 2, drawer.y, " SQL ", fg_dim());
            let editor_area = Rect::new(x + 1, drawer.y + 1, width - 2, drawer_height - 1);
            if let Some(at) = self.editor.draw(editor_area, buf) {
                let bounds = Rect::new(x, area.y + 1, width, footer.y - area.y - 1);
                self.draw_completion(at, bounds, buf);
            }
        }
        self.draw_footer(footer, buf);
        if self.help {
            self.draw_help(area, buf);
        }
    }

    /// Draws the suggestion list under the word at the cursor `at`, or over it
    /// when the drawer has no room below, inside `bounds`.
    fn draw_completion(&self, at: (u16, u16), bounds: Rect, buf: &mut Buffer) {
        const ROWS: usize = 8;
        let Some(completion) = &self.editor.completion else {
            return;
        };
        let kind_width = "keyword".len();
        let label_width = completion
            .items
            .iter()
            .map(|item| item.label.width())
            .max()
            .unwrap_or(0);
        let width = (label_width + kind_width + 4).min(usize::from(bounds.width)) as u16;
        let rows = completion.items.len().min(ROWS);
        let word = self.editor.text[completion.start..self.editor.cursor].width() as u16;
        let x =
            at.0.saturating_sub(word + 1)
                .clamp(bounds.x, bounds.right().saturating_sub(width));
        let y = if at.1 + rows as u16 >= bounds.bottom() {
            at.1.saturating_sub(rows as u16).max(bounds.y)
        } else {
            at.1 + 1
        };
        let rows = rows.min(usize::from(bounds.bottom().saturating_sub(y)));
        if rows == 0 || width < 4 {
            return;
        }
        let top = completion.selected.saturating_sub(rows - 1);
        let popup = Rect::new(x, y, width, rows as u16);
        Clear.render(popup, buf);
        for (row, (index, item)) in completion
            .items
            .iter()
            .enumerate()
            .skip(top)
            .take(rows)
            .enumerate()
        {
            let line = Rect::new(x, y + row as u16, width, 1);
            let selected = index == completion.selected;
            // Without a theme the selection style is an underline, which reads as a link here.
            let tint = self.grid.colors.selection;
            let base = if selected {
                self.grid.colors.cursor
            } else if tint.add_modifier.contains(Modifier::UNDERLINED) {
                Style::default()
            } else {
                tint
            };
            buf.set_style(line, base);
            let room = usize::from(width).saturating_sub(kind_width + 3);
            buf.set_string(x + 1, line.y, fit(&one_line(&item.label), room), base);
            let kind = if selected { base } else { base.patch(fg_dim()) };
            buf.set_string(
                line.right() - kind_width as u16 - 1,
                line.y,
                format!("{:>kind_width$}", item.kind.label()),
                kind,
            );
        }
    }

    fn hint(&self, action: A, label: &str) -> String {
        let key = self.keys.first(action);
        if key.is_empty() {
            label.to_owned()
        } else {
            format!("{key} {label}")
        }
    }

    fn draw_sidebar_button(&mut self, header: Rect, buf: &mut Buffer, label: &str) {
        let text = self.hint(A::Tables, label);
        let width = (text.width() as u16 + 2).min(header.width / 2 + 1);
        self.sidebar_button = Rect::new(header.right() - width, header.y, width, 1);
        self.label(self.sidebar_button, buf, &text, fg_dim());
    }

    fn draw_footer(&mut self, footer: Rect, buf: &mut Buffer) {
        let (status, alert) = if let Some(prompt) = &mut self.grid.prompt {
            let (before, after) = prompt
                .text()
                .shown(usize::from(footer.width).saturating_sub(10));
            (format!("Find  {before}▏{after}"), false)
        } else if self.pending.is_some() {
            ("Reading…".into(), false)
        } else if let Some(notice) = &self.notice {
            (notice.clone(), true)
        } else if let Some(notice) = &self.grid.notice {
            (notice.clone(), false)
        } else {
            (self.summary(), false)
        };
        let (first, second) = if self.editor.open {
            (self.hint(A::Run, "Run"), self.hint(A::Back, "Close"))
        } else if self.grid.prompt.is_some() {
            let accept = self.input.first(Input::Accept);
            let search = if accept.is_empty() {
                "Search".into()
            } else {
                format!("{accept} Search")
            };
            (search, self.hint(A::Back, "Close"))
        } else {
            (self.hint(A::Sql, "SQL"), self.hint(A::Help, "Keys"))
        };
        let controls = format!("{first}  {second}");
        let show_controls =
            !alert && usize::from(footer.width) >= status.width() + controls.width() + 4;
        let status_area = if show_controls {
            let x = footer.right() - controls.width() as u16 - 1;
            buf.set_string(x, footer.y, &controls, fg_dim());
            if !self.editor.open && self.grid.prompt.is_none() {
                self.sql_button = Rect::new(x, footer.y, first.width() as u16, 1);
            }
            Rect {
                width: x - footer.x,
                ..footer
            }
        } else {
            footer
        };
        self.label(
            status_area,
            buf,
            &status,
            if alert {
                self.grid.colors.accent
            } else {
                fg_dim()
            },
        );
    }

    fn draw_tables(&mut self, buf: &mut Buffer, separator: bool) {
        let side = self.side;
        if separator {
            for y in side.top()..side.bottom() {
                buf.set_string(side.right() - 1, y, "│", fg_dim());
            }
        }
        let width = side.width - u16::from(separator);
        self.label(
            Rect::new(side.x, side.y, width, 1),
            buf,
            &self.grid.title,
            fg_dim(),
        );
        if self.tables.is_empty() {
            self.label(
                Rect::new(side.x, side.y + 2, width, 1),
                buf,
                "No tables or views",
                fg_dim(),
            );
            return;
        }

        let mut y = side.y + 2;
        let visible = usize::from(side.height.saturating_sub(4));
        let offset = self
            .table_top
            .min(self.tables.len().saturating_sub(visible));
        let mut group = None;
        for (index, table) in self.tables.iter().enumerate().skip(offset) {
            if group != Some(table.view) {
                if y + 1 >= side.bottom() {
                    break;
                }
                let heading = if table.view { "Views" } else { "Tables" };
                self.label(Rect::new(side.x, y, width, 1), buf, heading, fg_dim());
                group = Some(table.view);
                y += 1;
            }
            if y >= side.bottom() {
                break;
            }
            let selected = self.selected.as_deref() == Some(table.key().as_str());
            let focused =
                self.focus && index == self.table_cursor.min(self.tables.len().saturating_sub(1));
            let style = if focused {
                self.grid.colors.cursor
            } else if selected {
                self.grid.colors.accent
            } else {
                Style::default()
            };
            let name = fit(&one_line(&table.label()), usize::from(width - 3));
            buf.set_string(side.x + 2, y, name, style);
            self.table_hits.push((y, index));
            y += 1;
        }
    }

    fn summary(&self) -> String {
        let Some(tab) = self.grid.tabs.first() else {
            return "No tables or views yet.".into();
        };
        let rows = tab.lines().saturating_sub(1);
        let offset = tab.sheet.origin.0;
        let (from, to) = tab.selection();
        let selected = if from != to {
            format!(
                "  ·  {} cells selected",
                (to.row - from.row + 1) * (to.col - from.col + 1)
            )
        } else {
            String::new()
        };
        if matches!(self.view, View::Sql(_)) {
            let extra = if self.more { "+" } else { "" };
            let noun = if rows == 1 { "row" } else { "rows" };
            return format!(
                "{rows}{extra} {noun}  ·  {:.0} ms{selected}",
                self.elapsed.as_secs_f64() * 1000.0
            );
        }
        if rows == 0 {
            return "No rows".into();
        }
        let previous = if offset > 0 {
            format!("  {} previous", self.keys.first(A::PreviousPage))
        } else {
            String::new()
        };
        let next = if self.more {
            format!("  {} next", self.keys.first(A::NextPage))
        } else {
            String::new()
        };
        format!(
            "Rows {}–{}{previous}{next}{selected}",
            offset + 1,
            offset + rows
        )
    }

    fn label(&self, area: Rect, buf: &mut Buffer, text: &str, style: Style) {
        if area.width > 2 {
            buf.set_string(
                area.x + 1,
                area.y,
                fit(&one_line(text), usize::from(area.width - 2)),
                style,
            );
        }
    }

    fn draw_help(&self, area: Rect, buf: &mut Buffer) {
        Clear.render(area, buf);
        self.label(
            area,
            buf,
            "Keyboard shortcuts",
            Style::default().add_modifier(Modifier::BOLD),
        );
        let mut lines = binding_lines(&self.keys);
        lines.push(Line::default());
        lines.push(Line::styled("While typing", fg_dim()));
        lines.extend(binding_lines(&self.input));
        let body = Rect::new(area.x + 1, area.y + 2, area.width - 2, area.height - 3);
        let last = (lines.len() as u16).saturating_sub(body.height);
        Paragraph::new(lines)
            .scroll((self.help_top.min(last), 0))
            .render(body, buf);
        let footer = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        let hint = format!(
            "{} / {} Scroll   {}",
            self.keys.first(A::Up),
            self.keys.first(A::Down),
            self.hint(A::Help, "Close")
        );
        self.label(footer, buf, &hint, fg_dim());
    }
}

fn binding_lines<A: Action>(keys: &Keymap<A>) -> Vec<Line<'static>> {
    A::TABLE
        .iter()
        .zip(A::ABOUT)
        .map(|((_, action, _), about)| {
            let keys = keys.label(*action);
            let label = if keys.is_empty() { "Unbound" } else { &keys };
            Line::from(vec![
                Span::styled(format!("{label:<15} "), fg_dim()),
                Span::raw(*about),
            ])
        })
        .collect()
}

fn typed(key: KeyEvent) -> Option<char> {
    match key.code {
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) =>
        {
            Some(c)
        }
        _ => None,
    }
}

fn fg_dim() -> Style {
    Style::default().fg(DIM)
}

fn rule(buf: &mut Buffer, x: u16, y: u16, width: u16, symbol: &str) {
    for col in x..x + width {
        buf.set_string(col, y, symbol, fg_dim());
    }
}

pub fn run(source: Source, keys: Keymap<A>, input: Keymap<Input>) -> Result<(), Failed> {
    let (worker, title) = Worker::start(source)?;
    let stamp = worker.stamp();
    let snapshot = worker
        .request(View::rows(None), true)
        .recv()
        .map_err(|_| database::Failed::Worker(io::Error::other("no database reply")))?
        .map_err(|cause| worker.error(cause))?;
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        previous(info);
    }));
    let mut terminal = ratatui::init();
    let mut app = Browser::new(
        worker,
        title,
        stamp,
        snapshot,
        keys,
        input,
        Colors::of(Theme::query()),
    );
    let result = execute!(
        io::stdout(),
        EnableMouseCapture,
        EnableBracketedPaste,
        window_title(one_line(&app.grid.title))
    )
    .and_then(|()| event_loop(&mut app, &mut terminal));
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    Ok(result?)
}

fn event_loop(app: &mut Browser, terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    let mut draw = true;
    while !app.grid.quit {
        draw |= app.tick();
        if draw {
            terminal.draw(|frame| app.draw(frame.area(), frame.buffer_mut()))?;
            copy_selection(&mut app.grid);
            draw = false;
        }
        if !event::poll(POLL)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) => app.key(key),
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Moved => continue,
            Event::Mouse(mouse) => app.mouse(mouse),
            Event::Paste(text) if app.editor.open => {
                app.editor.completion = None;
                app.editor
                    .insert(&text.replace("\r\n", "\n").replace('\r', "\n"));
            }
            _ => {}
        }
        draw = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser() -> Browser {
        let (send, _) = mpsc::channel();
        Browser::new(
            Worker {
                path: Some(PathBuf::from("example.db")),
                send,
            },
            "example.db".into(),
            None,
            Snapshot {
                tables: vec![Table {
                    schema: None,
                    name: "sales".into(),
                    view: false,
                }],
                view: View::rows(Some("sales".into())),
                grid: Ok(Some(database::ResultGrid {
                    sheet: Sheet {
                        name: String::new(),
                        origin: (0, 0),
                        rows: vec![vec!["subtotal".into()], vec!["1250".into()]],
                        formulas: Default::default(),
                    },
                    more: false,
                    elapsed: Duration::ZERO,
                })),
            },
            Keymap::default(),
            Keymap::default(),
            Colors::of(None),
        )
    }

    #[test]
    fn the_grid_uses_sql_column_names_and_the_drawer_opens_with_a_query() {
        let mut app = browser();
        let area = Rect::new(0, 0, 90, 20);
        let mut buf = Buffer::empty(area);
        app.draw(area, &mut buf);
        let visible = |buf: &Buffer| {
            buf.content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let grid = visible(&buf);
        assert!(grid.contains("subtotal"));
        assert!(grid.contains("1250"));
        assert!(!grid.contains("SELECT"));
        app.key(KeyEvent::from(KeyCode::Char('x')));
        assert_eq!(app.editor.text, "SELECT *\nFROM \"sales\"");
        app.draw(area, &mut buf);
        assert!(visible(&buf).contains("SELECT *"));
        app.key(KeyEvent::from(KeyCode::Esc));
        assert!(!app.editor.open);
    }

    #[test]
    fn the_find_prompt_edits_at_the_cursor() {
        let mut app = browser();
        let tap = |app: &mut Browser, code: KeyCode, modifiers: KeyModifiers| {
            app.key(KeyEvent::new(code, modifiers));
        };
        let none = KeyModifiers::NONE;
        app.key(KeyEvent::from(KeyCode::Char('/')));
        for c in "sles".chars() {
            app.key(KeyEvent::from(KeyCode::Char(c)));
        }
        tap(&mut app, KeyCode::Left, none);
        tap(&mut app, KeyCode::Left, none);
        app.key(KeyEvent::from(KeyCode::Char('a')));
        let text = |app: &mut Browser| app.grid.prompt.as_mut().unwrap().text().with_caret('|');
        assert_eq!(text(&mut app), "sla|es");
        tap(&mut app, KeyCode::Home, none);
        tap(&mut app, KeyCode::Delete, none);
        assert_eq!(text(&mut app), "|laes");
        tap(&mut app, KeyCode::End, none);
        tap(&mut app, KeyCode::Right, none);
        tap(&mut app, KeyCode::Backspace, none);
        assert_eq!(text(&mut app), "lae|");
        tap(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        tap(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
        tap(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(text(&mut app), "|");
        for c in "xy".chars() {
            app.key(KeyEvent::from(KeyCode::Char(c)));
        }
        tap(&mut app, KeyCode::Left, none);
        tap(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(text(&mut app), "|y");
    }

    #[test]
    fn ctrl_and_alt_arrows_in_the_find_prompt_move_by_word() {
        let mut app = browser();
        app.key(KeyEvent::from(KeyCode::Char('/')));
        for c in "one two".chars() {
            app.key(KeyEvent::from(KeyCode::Char(c)));
        }
        let text = |app: &mut Browser| app.grid.prompt.as_mut().unwrap().text().with_caret('|');
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(text(&mut app), "one |two");
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        assert_eq!(text(&mut app), "|one two");
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(text(&mut app), "one| two");
        app.key(KeyEvent::from(KeyCode::Left));
        assert_eq!(
            text(&mut app),
            "on|e two",
            "a plain arrow moves one character"
        );
    }

    #[test]
    fn layout_aliases_leave_database_text_as_typed() {
        let mut app = browser();
        let config: crate::config::Config = toml::from_str(
            "[keys.layout]\n\"Жфп\" = \"jxr\"\n[keys.db_input]\nbackspace = \"j\"\n[keys.db]\nback = \"x\"",
        )
        .unwrap();
        app.keys = config.keys.db;
        app.input = config.keys.db_input;
        let capital = KeyEvent::new(KeyCode::Char('Ж'), KeyModifiers::SHIFT);
        let aliased_back = KeyEvent::from(KeyCode::Char('ф'));
        let direct_backspace = KeyEvent::from(KeyCode::Char('j'));

        app.key(KeyEvent::from(KeyCode::Char('/')));
        app.key(capital);
        app.key(aliased_back);
        assert_eq!(app.grid.prompt.as_mut().unwrap().text().text(), "Жф");
        app.key(direct_backspace);
        assert_eq!(app.grid.prompt.as_mut().unwrap().text().text(), "Ж");
        app.key(KeyEvent::from(KeyCode::Char('x')));
        assert!(app.grid.prompt.is_none());

        app.key(KeyEvent::from(KeyCode::Char('X')));
        assert!(app.editor.open);
        app.editor.text.clear();
        app.editor.cursor = 0;
        app.key(capital);
        app.key(aliased_back);
        assert_eq!(app.editor.text, "Жф");
        app.key(direct_backspace);
        assert_eq!(app.editor.text, "Ж");
        app.key(KeyEvent::new(KeyCode::Char('п'), KeyModifiers::CONTROL));
        assert!(app.pending.is_some());
    }

    #[test]
    fn the_table_list_gets_the_whole_pane_when_a_sidebar_would_clip_it() {
        let mut app = browser();
        let area = Rect::new(0, 0, 34, 14);
        let mut buf = Buffer::empty(area);
        app.draw(area, &mut buf);
        assert_eq!(app.side, Rect::ZERO);
        assert!(
            buf.content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
                .contains("t Tables")
        );
        app.key(KeyEvent::from(KeyCode::Char('t')));
        app.draw(area, &mut Buffer::empty(area));
        assert_eq!(app.side.width, 34);
        assert_eq!(app.body, Rect::ZERO);
    }

    #[test]
    fn the_sidebar_labels_views_and_collapses_without_moving_the_selection() {
        let mut app = browser();
        app.tables.push(Table {
            schema: None,
            name: "daily_totals".into(),
            view: true,
        });
        let area = Rect::new(0, 0, 90, 20);
        let mut buf = Buffer::empty(area);
        app.draw(area, &mut buf);
        let text = (0..6)
            .map(|y| (0..27).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>();
        assert_eq!(text[2].trim(), "Tables");
        assert_eq!(text[3].trim(), "sales");
        assert_eq!(text[4].trim(), "Views");
        assert_eq!(text[5].trim(), "daily_totals");

        let x = app.sidebar_button.x;
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x + 1,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        app.draw(area, &mut Buffer::empty(area));
        assert_eq!(app.side, Rect::ZERO);
        assert_eq!(app.body.width, area.width);
        assert_eq!(app.view.table(), Some("sales"));
        app.key(KeyEvent::from(KeyCode::Char('t')));
        app.draw(area, &mut Buffer::empty(area));
        assert!(app.side.width > 0);
        assert!(!app.focus);
    }

    #[test]
    fn rebound_sidebar_grid_and_text_keys_work_in_their_contexts() {
        let config: crate::config::KeysConfig = toml::from_str(
            r#"
            [db]
            tables = "f2"
            focus_tables = "f3"
            down = "d"
            find = "z"
            back = "f4"
            [db_input]
            accept = "f7"
            backspace = "f8"
        "#,
        )
        .unwrap();
        let mut app = browser();
        app.keys = config.db;
        app.input = config.db_input;
        app.tables.push(Table {
            schema: None,
            name: "other".into(),
            view: false,
        });
        let area = Rect::new(0, 0, 90, 20);
        app.draw(area, &mut Buffer::empty(area));
        app.key(KeyEvent::from(KeyCode::Char('t')));
        assert!(app.sidebar);
        app.key(KeyEvent::from(KeyCode::F(2)));
        assert!(!app.sidebar);
        app.key(KeyEvent::from(KeyCode::F(3)));
        assert!(app.focus);
        app.key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.table_cursor, 0);
        app.key(KeyEvent::from(KeyCode::Char('d')));
        assert_eq!(app.table_cursor, 1);
        app.key(KeyEvent::from(KeyCode::F(4)));
        assert!(!app.focus);
        app.key(KeyEvent::from(KeyCode::Char('z')));
        assert!(app.grid.prompt.is_some());
        app.key(KeyEvent::from(KeyCode::Char('1')));
        app.key(KeyEvent::from(KeyCode::F(7)));
        assert_eq!(app.grid.found.as_deref(), Some("1"));
        app.key(KeyEvent::from(KeyCode::Char('x')));
        let before = app.editor.text.clone();
        app.key(KeyEvent::from(KeyCode::Backspace));
        assert_eq!(app.editor.text, before);
        app.key(KeyEvent::from(KeyCode::F(8)));
        assert_eq!(app.editor.text.len(), before.len() - 1);
    }

    #[test]
    fn a_wide_projection_scrolls_to_its_last_column() {
        let mut app = browser();
        let mut tab = Tab::new(Sheet {
            name: String::new(),
            origin: (0, 0),
            rows: vec![
                (0..1800)
                    .map(|i| format!("{i:04}{}", "x".repeat(40)))
                    .collect(),
            ],
            formulas: Default::default(),
        });
        tab.database = true;
        app.grid.tabs = vec![tab];
        app.grid.act(SheetAction::RowEnd);
        let area = Rect::new(0, 0, 90, 20);
        app.draw(area, &mut Buffer::empty(area));
        assert!(
            app.grid
                .geometry
                .columns
                .iter()
                .any(|&(_, _, col)| col == 1799)
        );
    }

    #[test]
    fn typing_in_the_drawer_suggests_tables_and_columns_and_tab_inserts_one() {
        let mut app = browser();
        app.open_sql(true);
        app.editor.text.clear();
        app.editor.cursor = 0;
        for c in "select * from sa".chars() {
            app.key(KeyEvent::from(KeyCode::Char(c)));
        }
        let area = Rect::new(0, 0, 90, 20);
        let mut buf = Buffer::empty(area);
        app.draw(area, &mut buf);
        let screen: String = buf.content.iter().map(|cell| cell.symbol()).collect();
        assert!(screen.contains("sales") && screen.contains("table"));
        app.key(KeyEvent::from(KeyCode::Tab));
        assert_eq!(app.editor.text, "select * from sales");
        assert!(app.editor.completion.is_none());

        for c in " where sub".chars() {
            app.key(KeyEvent::from(KeyCode::Char(c)));
        }
        app.key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.editor.text, "select * from sales where subtotal");

        app.key(KeyEvent::from(KeyCode::Char(' ')));
        app.key(KeyEvent::from(KeyCode::Char('l')));
        assert!(app.editor.completion.is_some());
        app.key(KeyEvent::from(KeyCode::Esc));
        assert!(app.editor.completion.is_none());
        assert!(app.editor.open);
        app.key(KeyEvent::from(KeyCode::Enter));
        assert!(app.editor.text.ends_with(" l\n"));
    }

    #[test]
    fn a_failed_query_keeps_the_draft_and_current_grid() {
        let mut app = browser();
        app.open_sql(false);
        let draft = app.editor.text.clone();
        app.apply(
            Snapshot {
                tables: app.tables.clone(),
                view: View::Sql(draft.clone()),
                grid: Err(database::Failed::NoRows),
            },
            Load::Query,
        );
        assert!(app.editor.open);
        assert_eq!(app.editor.text, draft);
        assert_eq!(app.view.table(), Some("sales"));
        assert!(app.notice.is_some());
    }

    #[test]
    fn releasing_a_grid_drag_over_the_sidebar_copies_and_clears_drag_state() {
        let mut app = browser();
        let area = Rect::new(0, 0, 100, 16);
        let mut buf = Buffer::empty(area);
        app.draw(area, &mut buf);
        let first_col = app.grid.geometry.columns[0].0 + 1;
        let first_row = app.grid.geometry.body_y;
        let side_x = app.side.x + 1;
        let side_y = app.side.y + 2;
        let send = |app: &mut Browser, kind: MouseEventKind, column: u16, row: u16| {
            app.mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            });
        };
        send(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            first_col,
            first_row,
        );
        send(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            first_col + 1,
            first_row,
        );
        // Release over the sidebar, outside the grid body.
        send(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            side_x,
            side_y,
        );
        assert!(!app.grid.dragging);
        assert!(!app.grid.dragged);
        assert_eq!(app.grid.copy.as_deref(), Some("1250"));
        // A later bare press on the sidebar + release in the grid does not copy.
        app.grid.copy = None;
        send(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            side_x,
            side_y,
        );
        send(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            first_col,
            first_row,
        );
        assert_eq!(app.grid.copy, None);
    }
}
