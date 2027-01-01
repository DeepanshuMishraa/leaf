//! Diffs: a patch parsed into rows that can be drawn without laying out the
//! whole thing, plus the Git commands that produce patches.

use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use regex::Regex;

use crate::comment::{Anchor, Side};
use crate::github;

/// A patch larger than this is refused rather than held in memory.
const MAX_PATCH_BYTES: usize = 96 * 1024 * 1024;
/// An untracked file larger than this is named but not shown.
pub(crate) const MAX_UNTRACKED_BYTES: u64 = 2 * 1024 * 1024;
/// How a line naming a changed binary file starts in `sl diff`.
const SL_BINARY_MARKER: &str = "Binary file ";
/// Enough to tell text from binary.
const SNIFF_BYTES: usize = 8192;

static HUNK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@ ?(.*)$")
        .expect("the hunk header pattern is valid")
});

pub(crate) fn hunk_ranges(text: &str) -> Option<[(u32, u32); 2]> {
    let caps = HUNK.captures(text)?;
    let number = |index| {
        caps.get(index)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(1)
    };
    Some([(number(1), number(2)), (number(3), number(4))])
}

/// What a row of a diff is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The `diff --git` line, drawn as a file heading.
    File,
    /// An `@@ … @@` line.
    Hunk,
    /// A note such as a binary file or a mode change.
    Meta,
    /// A line present on both sides.
    Context,
    Added,
    Removed,
    /// `\ No newline at end of file`.
    NoNewline,
}

impl Kind {
    pub fn is_content(self) -> bool {
        matches!(self, Kind::Context | Kind::Added | Kind::Removed)
    }
}

/// One drawn row. Text lives in `Diff::patch` at `start..start + len`, so a
/// million-row diff costs 24 bytes a row on top of the patch itself.
#[derive(Debug, Clone, Copy)]
pub struct Row {
    pub start: u32,
    pub len: u32,
    pub old: u32,
    pub new: u32,
    pub file: u32,
    /// Index into the file's hunks; `u32::MAX` outside a hunk.
    pub hunk: u32,
    pub kind: Kind,
}

/// A hunk and the rows it covers. `first..end` is the content, exclusive of
/// the header row.
#[derive(Debug, Clone)]
pub struct Hunk {
    pub first: usize,
    pub end: usize,
    /// Unchanged lines between the previous hunk (or the file start) and this one.
    pub gap_before: u32,
}

/// A file in a patch. `old_path` is `None` for a new file and `new_path` is
/// `None` for a deleted one.
#[derive(Debug, Clone)]
pub struct File {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub header_row: usize,
    pub hunks: Vec<Hunk>,
    pub added: u32,
    pub removed: u32,
    pub binary: bool,
    /// A short note for the heading, such as `new file` or `mode changed`.
    pub note: Option<String>,
    /// The header's `index` and mode lines: what tells one revision of a
    /// binary or mode-only change from another, when there are no rows.
    pub identity: String,
}

impl File {
    /// The path to show: the new one when there is one.
    pub fn path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }

    pub fn display(&self) -> String {
        match (&self.old_path, &self.new_path) {
            (Some(old), Some(new)) if old != new => format!("{old} → {new}"),
            _ => self.path().to_owned(),
        }
    }
}

/// A patch, split into rows. Parsing is one pass and allocates only the patch,
/// one `Row` per line, and the path strings.
pub struct Diff {
    patch: String,
    patch_stamp: Option<crate::doc::Stamp>,
    rows: Vec<Row>,
    files: Vec<File>,
    max_line: u32,
}

impl Diff {
    fn read_patch(path: &Path, file: std::fs::File) -> std::io::Result<Self> {
        let stamp = || {
            if !cfg!(unix) {
                return None;
            }
            let meta = file.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            crate::doc::Stamp::from_metadata(&meta)
        };
        let before = stamp();
        let mut bytes = Vec::new();
        (&file).read_to_end(&mut bytes)?;
        let mut diff = Self::parse(patch_text(bytes));
        diff.patch_stamp =
            before.filter(|&at| stamp() == Some(at) && crate::doc::stamp(path) == Some(at));
        Ok(diff)
    }

    pub fn parse(patch: String) -> Self {
        let (rows, files, max_line) = Builder::new(&patch).parse();
        Diff {
            patch,
            patch_stamp: None,
            rows,
            files,
            max_line: max_line.max(1),
        }
    }

    pub fn same_content(&self, other: &Self) -> bool {
        self.patch == other.patch
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn files(&self) -> &[File] {
        &self.files
    }

    pub fn max_line(&self) -> u32 {
        self.max_line
    }

    pub fn file(&self, index: usize) -> Option<&File> {
        self.files.get(index)
    }

    /// One file's part of the patch, from its `diff --git` line.
    pub fn file_patch(&self, file: usize) -> Option<&str> {
        let start = self.rows.get(self.files.get(file)?.header_row)?.start as usize;
        let end = self
            .files
            .get(file + 1)
            .and_then(|next| self.rows.get(next.header_row))
            .map_or(self.patch.len(), |row| row.start as usize);
        self.patch.get(start..end)
    }

    pub fn file_index(&self, row: usize) -> Option<usize> {
        self.rows
            .get(row)
            .map(|row| row.file as usize)
            .filter(|&file| file < self.files.len())
    }

    /// The path a comment on `side` hangs off.
    pub fn path(&self, file: usize, side: Side) -> &str {
        let Some(file) = self.files.get(file) else {
            return "";
        };
        match side {
            Side::Old => file.old_path.as_deref().or(file.new_path.as_deref()),
            Side::New => file.new_path.as_deref().or(file.old_path.as_deref()),
        }
        .unwrap_or("")
    }

    /// The row's text without its line ending.
    pub fn row_text(&self, row: usize) -> &str {
        strip_eol(self.raw_row(row))
    }

    /// Exact bytes for patch identity and partial staging, including CRLF.
    pub(crate) fn raw_row(&self, row: usize) -> &str {
        let Some(row) = self.rows.get(row) else {
            return "";
        };
        self.patch
            .get(row.start as usize..(row.start + row.len) as usize)
            .unwrap_or("")
    }

    /// A content row's text without its `+`, `-` or space marker.
    pub fn content(&self, row: usize) -> &str {
        let text = self.row_text(row);
        text.get(1..).unwrap_or("")
    }

    pub fn first_content(&self, file: usize) -> Option<usize> {
        let file = self.files.get(file)?;
        file.hunks
            .first()
            .map(|hunk| hunk.first)
            .or(Some(file.header_row))
    }

    /// The row a line is at, when it's still in the diff. Unlike `row_for`,
    /// there's no fallback: a line that left the diff has no row.
    pub fn exact_row(&self, file: &str, side: Side, line: u32) -> Option<usize> {
        let index = self.files.iter().position(|f| match side {
            Side::Old => f.old_path.as_deref() == Some(file),
            Side::New => f.new_path.as_deref() == Some(file),
        })?;
        self.row_in(index, side, line)
    }

    fn row_in(&self, index: usize, side: Side, line: u32) -> Option<usize> {
        let f = &self.files[index];
        for hunk in &f.hunks {
            for row in hunk.first..hunk.end {
                let r = self.rows[row];
                let number = match side {
                    Side::Old => r.old,
                    Side::New => r.new,
                };
                if number == line {
                    return Some(row);
                }
            }
        }
        None
    }

    /// The row for a line on one side of a file. A line that left the diff
    /// lands on its file's first content row, and a path from another
    /// revision on a file with the same name.
    pub fn row_for(&self, file: &str, side: Side, line: u32) -> Option<usize> {
        let wanted = self.files.iter().position(|f| match side {
            Side::Old => f.old_path.as_deref() == Some(file),
            Side::New => f.new_path.as_deref() == Some(file),
        });
        if let Some(index) = wanted {
            return self
                .row_in(index, side, line)
                .or_else(|| self.first_content(index));
        }
        // A path may have come from another revision; land on a file with the
        // same tail rather than nowhere.
        self.files
            .iter()
            .position(|f| {
                f.path()
                    .rsplit('/')
                    .next()
                    .zip(file.rsplit('/').next())
                    .is_some_and(|(a, b)| a == b)
            })
            .and_then(|index| self.first_content(index))
    }

    /// The rows a comment on `start..=end` covers, clamped to one hunk, and
    /// the anchor GitHub would use.
    pub fn comment_range(&self, start: usize, end: usize) -> Option<(usize, usize, Anchor)> {
        let (start, end) = (start.min(end), start.max(end));
        let head = (start..=end)
            .rev()
            .find(|&row| self.rows.get(row).is_some_and(|r| r.kind.is_content()))?;
        let file_index = self.rows[head].file as usize;
        let hunk_index = self.rows[head].hunk as usize;
        let hunk = self.files.get(file_index)?.hunks.get(hunk_index)?;

        let low = start.max(hunk.first);
        let high = end.min(hunk.end.saturating_sub(1));
        if low > high {
            return None;
        }
        let first = (low..=high).find(|&row| self.rows[row].kind.is_content())?;
        let last = (low..=high)
            .rev()
            .find(|&row| self.rows[row].kind.is_content())?;

        let rows = &self.rows[first..=last];
        let side = if rows.iter().all(|row| row.kind == Kind::Removed) {
            Side::Old
        } else {
            Side::New
        };
        let numbers: Vec<u32> = rows
            .iter()
            .filter_map(|row| match side {
                Side::Old => (row.old > 0).then_some(row.old),
                Side::New => (row.new > 0).then_some(row.new),
            })
            .collect();
        let (&start_line, &end_line) = (numbers.first()?, numbers.last()?);

        Some((
            first,
            last,
            Anchor {
                file: self.path(file_index, side).to_owned(),
                side,
                start_line,
                end_line,
            },
        ))
    }

    /// The hunk header and up to `pad` lines on either side of `first..=last`,
    /// without leaving that hunk.
    pub fn neighborhood(&self, first: usize, last: usize, pad: usize) -> String {
        let (start, end) = self.neighborhood_bounds(first, last, pad);
        self.snippet(start, end)
    }

    fn neighborhood_bounds(&self, first: usize, last: usize, pad: usize) -> (usize, usize) {
        if self.rows.is_empty() {
            return (0, 0);
        }
        let last_row = self.rows.len() - 1;
        let first = first.min(last).min(last_row);
        let last = first.max(last).min(last_row);
        let Some(row) = self.rows.get(first) else {
            return (first, last);
        };
        if row.hunk == u32::MAX {
            return (first, last);
        }
        let Some(file) = self.files.get(row.file as usize) else {
            return (first, last);
        };
        let Some(hunk) = file.hunks.get(row.hunk as usize) else {
            return (first, last);
        };
        let header = hunk.first.saturating_sub(1);
        let from = first.saturating_sub(pad).max(hunk.first);
        let to = (last + pad).min(hunk.end.saturating_sub(1));
        (header.min(from), to.max(last).min(last_row))
    }

    /// The patch lines `first..=last`, without the final line ending.
    pub fn snippet(&self, first: usize, last: usize) -> String {
        let (first, last) = (first.min(last), first.max(last));
        let (Some(first), Some(last)) = (self.rows.get(first), self.rows.get(last)) else {
            return String::new();
        };
        let start = first.start as usize;
        let end = (last.start + last.len) as usize;
        self.patch
            .get(start..end)
            .unwrap_or("")
            .trim_end_matches(['\n', '\r'])
            .to_owned()
    }
}

/// Turns lines into rows in one pass, tracking the file and hunk each line
/// belongs to.
struct Builder<'a> {
    patch: &'a str,
    rows: Vec<Row>,
    files: Vec<File>,
    file: Option<usize>,
    hunk: Option<usize>,
    last_hunk: Option<usize>,
    /// End of the previous hunk on the new side, for counting skipped lines.
    last_new_end: Option<u32>,
    old_left: u32,
    new_left: u32,
    old_line: u32,
    new_line: u32,
    max_line: u32,
}

impl<'a> Builder<'a> {
    fn new(patch: &'a str) -> Self {
        Builder {
            patch,
            rows: Vec::new(),
            files: Vec::new(),
            file: None,
            hunk: None,
            last_hunk: None,
            last_new_end: None,
            old_left: 0,
            new_left: 0,
            old_line: 0,
            new_line: 0,
            max_line: 0,
        }
    }

    fn parse(mut self) -> (Vec<Row>, Vec<File>, u32) {
        let patch = self.patch;
        let mut offset = 0;
        for raw in patch.split_inclusive('\n') {
            let start = offset;
            let len = raw.len();
            offset += len;
            self.line(strip_eol(raw), start, len);
        }
        (self.rows, self.files, self.max_line)
    }

    fn line(&mut self, text: &str, start: usize, len: usize) {
        if text.is_empty() {
            return;
        }
        if text.starts_with('\\') {
            self.no_newline(start, len);
            return;
        }
        if self.old_left > 0 || self.new_left > 0 {
            if self.content(text, start, len) {
                return;
            }
            self.hunk = None;
        }

        if let Some(rest) = text.strip_prefix("diff --git ") {
            let (old, new) = git_header_paths(rest);
            self.begin_file(start, len, old, new);
        } else if text.starts_with("@@ ") {
            self.begin_hunk(text, start, len);
        } else if let Some(rest) = text.strip_prefix("--- ") {
            let path = marker_path(rest);
            match self.file {
                Some(file) => self.files[file].old_path = path,
                None => self.begin_file(start, len, path, None),
            }
        } else if let Some(rest) = text.strip_prefix("+++ ") {
            let path = marker_path(rest);
            match self.file {
                Some(file) => self.files[file].new_path = path,
                None => self.begin_file(start, len, None, path),
            }
        } else if let Some(rest) = text
            .strip_prefix("rename from ")
            .or_else(|| text.strip_prefix("copy from "))
        {
            self.set_old_path(strip_ab(rest));
        } else if let Some(rest) = text
            .strip_prefix("rename to ")
            .or_else(|| text.strip_prefix("copy to "))
        {
            self.set_new_path(strip_ab(rest));
        } else if text.starts_with("new file mode ") {
            self.note("new file");
        } else if text.starts_with("deleted file mode ") {
            self.note("deleted");
        } else if text.starts_with("old mode ") || text.starts_with("new mode ") {
            self.note("mode changed");
            self.identity(text);
        } else if text.starts_with(SL_BINARY_MARKER)
            || text.starts_with("Binary files ")
            || text.starts_with("GIT binary patch")
        {
            if let Some(file) = self.file {
                self.files[file].binary = true;
                self.files[file].note = Some("binary file, not shown".to_owned());
            }
            self.meta(start, len);
        } else if text.starts_with("leaf: ") {
            self.meta(start, len);
        } else if text.starts_with("index ") {
            // Plumbing that adds nothing for a reader, but tells revisions
            // apart.
            self.identity(text);
        } else if text.starts_with("similarity index ") || text.starts_with("dissimilarity index ")
        {
            // Plumbing that adds nothing for a reader.
        }
    }

    fn identity(&mut self, text: &str) {
        if let Some(file) = self.file {
            let identity = &mut self.files[file].identity;
            identity.push_str(text);
            identity.push('\n');
        }
    }

    fn begin_file(&mut self, start: usize, len: usize, old: Option<String>, new: Option<String>) {
        let index = self.files.len();
        self.files.push(File {
            old_path: old,
            new_path: new,
            header_row: self.rows.len(),
            hunks: Vec::new(),
            added: 0,
            removed: 0,
            binary: false,
            note: None,
            identity: String::new(),
        });
        self.rows.push(Row {
            start: start as u32,
            len: len as u32,
            old: 0,
            new: 0,
            file: index as u32,
            hunk: u32::MAX,
            kind: Kind::File,
        });
        self.file = Some(index);
        self.hunk = None;
        self.last_hunk = None;
        self.last_new_end = None;
        self.old_left = 0;
        self.new_left = 0;
        self.old_line = 0;
        self.new_line = 0;
    }

    fn begin_hunk(&mut self, text: &str, start: usize, len: usize) {
        let Some(file) = self.file else {
            return;
        };
        let Some([(old_start, old_count), (new_start, new_count)]) = hunk_ranges(text) else {
            return;
        };

        let hunk = self.files[file].hunks.len();
        let header_row = self.rows.len();
        let gap_before = self.last_new_end.map_or_else(
            || new_start.saturating_sub(1),
            |end| new_start.saturating_sub(end),
        );
        self.rows.push(Row {
            start: start as u32,
            len: len as u32,
            old: 0,
            new: 0,
            file: file as u32,
            hunk: hunk as u32,
            kind: Kind::Hunk,
        });
        self.files[file].hunks.push(Hunk {
            first: header_row + 1,
            end: header_row + 1,
            gap_before,
        });
        self.hunk = Some(hunk);
        self.last_hunk = Some(hunk);
        self.last_new_end = Some(new_start + new_count);
        self.old_left = old_count;
        self.new_left = new_count;
        self.old_line = old_start;
        self.new_line = new_start;
    }

    /// A `+`, `-` or context line; false when `text` isn't one.
    fn content(&mut self, text: &str, start: usize, len: usize) -> bool {
        let Some(marker) = text.as_bytes().first().copied() else {
            return false;
        };
        if !matches!(marker, b' ' | b'+' | b'-') {
            return false;
        }
        let (Some(file), Some(hunk)) = (self.file, self.hunk) else {
            return false;
        };
        let old = if marker == b'+' { 0 } else { self.old_line };
        let new = if marker == b'-' { 0 } else { self.new_line };
        let kind = match marker {
            b'+' => Kind::Added,
            b'-' => Kind::Removed,
            _ => Kind::Context,
        };
        self.rows.push(Row {
            start: start as u32,
            len: len as u32,
            old,
            new,
            file: file as u32,
            hunk: hunk as u32,
            kind,
        });
        if marker != b'+' {
            self.old_line += 1;
            self.old_left = self.old_left.saturating_sub(1);
        }
        if marker != b'-' {
            self.new_line += 1;
            self.new_left = self.new_left.saturating_sub(1);
        }
        self.max_line = self.max_line.max(old).max(new);
        self.files[file].hunks[hunk].end = self.rows.len();
        match kind {
            Kind::Added => self.files[file].added += 1,
            Kind::Removed => self.files[file].removed += 1,
            _ => {}
        }
        if self.old_left == 0 && self.new_left == 0 {
            self.hunk = None;
        }
        true
    }

    fn no_newline(&mut self, start: usize, len: usize) {
        let (Some(file), Some(hunk)) = (self.file, self.last_hunk) else {
            return;
        };
        self.rows.push(Row {
            start: start as u32,
            len: len as u32,
            old: 0,
            new: 0,
            file: file as u32,
            hunk: hunk as u32,
            kind: Kind::NoNewline,
        });
    }

    fn meta(&mut self, start: usize, len: usize) {
        let Some(file) = self.file else {
            return;
        };
        self.rows.push(Row {
            start: start as u32,
            len: len as u32,
            old: 0,
            new: 0,
            file: file as u32,
            hunk: self.last_hunk.map_or(u32::MAX, |hunk| hunk as u32),
            kind: Kind::Meta,
        });
    }

    fn note(&mut self, text: &str) {
        if let Some(file) = self.file {
            self.files[file].note = Some(text.to_owned());
        }
    }

    fn set_old_path(&mut self, path: String) {
        if let Some(file) = self.file {
            self.files[file].old_path = Some(path);
        }
    }

    fn set_new_path(&mut self, path: String) {
        if let Some(file) = self.file {
            self.files[file].new_path = Some(path);
        }
    }
}

fn patch_text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn strip_eol(text: &str) -> &str {
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.strip_suffix('\r').unwrap_or(text)
}

/// `a/old b/new`, quoted when a path needs it.
fn git_header_paths(rest: &str) -> (Option<String>, Option<String>) {
    if rest.starts_with('"') {
        let Some((old, used)) = unquote(rest) else {
            return (None, None);
        };
        let tail = rest[used..].trim_start();
        let new = if tail.starts_with('"') {
            unquote(tail).map(|(path, _)| path)
        } else {
            Some(tail.to_owned())
        };
        return (clean_path(&old), new.and_then(|path| clean_path(&path)));
    }
    if let Some(at) = rest.find(" b/") {
        return (clean_path(&rest[..at]), clean_path(&rest[at + 1..]));
    }
    match rest.split_once(' ') {
        Some((old, new)) => (clean_path(old), clean_path(new)),
        None => (clean_path(rest), None),
    }
}

/// The path after `--- ` or `+++ `, dropping a timestamp and `/dev/null`.
fn marker_path(rest: &str) -> Option<String> {
    let rest = if rest.starts_with('"') {
        unquote(rest).map(|(path, _)| path)?
    } else {
        rest.split('\t').next().unwrap_or(rest).to_owned()
    };
    clean_path(&rest)
}

fn clean_path(path: &str) -> Option<String> {
    let path = path.trim_end();
    if path.is_empty() || path == "/dev/null" {
        return None;
    }
    Some(strip_ab(path))
}

fn strip_ab(path: &str) -> String {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .to_owned()
}

/// Reads a Git C-quoted string, returning the text and the bytes it used.
fn unquote(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), i + 1)),
            b'\\' => {
                i += 1;
                let byte = *bytes.get(i)?;
                match byte {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'v' => out.push(0x0b),
                    b'\\' | b'"' => out.push(byte),
                    b'0'..=b'7' => {
                        let mut value = (byte - b'0') as u32;
                        let mut used = 1;
                        while used < 3 {
                            let Some(&next) = bytes.get(i + 1) else {
                                break;
                            };
                            if !(b'0'..=b'7').contains(&next) {
                                break;
                            }
                            value = value * 8 + (next - b'0') as u32;
                            i += 1;
                            used += 1;
                        }
                        out.push(value as u8);
                    }
                    other => out.push(other),
                }
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    None
}

#[derive(Debug, thiserror::Error)]
pub enum DiffFailed {
    #[error(
        "Git isn't installed, so there is no diff to show. Install Git (https://git-scm.com/downloads), then run `leaf diff` again."
    )]
    GitMissing,
    #[error(
        "Jujutsu (`jj`) isn't installed, so there is no diff to show. Install Jujutsu (https://jj-vcs.github.io/jj/), then run `leaf diff` again."
    )]
    JjMissing,
    #[error(
        "Sapling (`sl`) isn't installed, so there is no diff to show. Install Sapling (https://sapling-scm.com/), then run `leaf diff` again."
    )]
    SlMissing,
    #[error(
        "{path} isn't inside a Git, Jujutsu or Sapling repository, so there is no diff to show. `leaf diff` compares files tracked by Git, Jujutsu or Sapling; run it inside a repository, or pass a path that is."
    )]
    NotRepo { path: PathBuf },
    #[error("{0} has no staging area. Run `leaf diff` to view working-copy changes.")]
    NoStaging(&'static str),
    #[error("`{command}` failed: {cause}")]
    Git { command: String, cause: String },
    #[error(
        "The diff is larger than {limit} MB, so leaf stopped loading it. Narrow it with a path or a revision range, then try again."
    )]
    TooLarge { limit: usize },
    #[error(
        "Could not read {path} ({cause}). Check that the file exists and is readable, then try again."
    )]
    Read { path: PathBuf, cause: String },
    #[error(
        "No base branch to compare with: this repository has no known main branch. Pass `leaf diff --base <ref>` naming what to compare against."
    )]
    NoBase,
    #[error(transparent)]
    Github(#[from] github::GithubFailed),
}

/// Which version-control backend backs a [`Repo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoKind {
    Git,
    Jj,
    Sl,
}

impl RepoKind {
    fn name(self) -> &'static str {
        match self {
            RepoKind::Git => "Git",
            RepoKind::Jj => "Jujutsu",
            RepoKind::Sl => "Sapling",
        }
    }
}

/// A Git, Jujutsu or Sapling repository, found from any path inside it.
#[derive(Debug, Clone)]
pub struct Repo {
    pub root: PathBuf,
    pub kind: RepoKind,
}

fn nearest_marker(start: &Path) -> Option<(RepoKind, PathBuf)> {
    let resolved = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_owned());
    for dir in resolved.ancestors() {
        if dir.join(".jj").is_dir() {
            return Some((RepoKind::Jj, dir.to_owned()));
        }
        if dir.join(".sl").is_dir() {
            return Some((RepoKind::Sl, dir.to_owned()));
        }
        let git = dir.join(".git");
        if git.is_dir() || git.is_file() {
            return Some((RepoKind::Git, dir.to_owned()));
        }
    }
    None
}

fn jj_fileset_path(path: &str) -> String {
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    format!("root:\"{escaped}\"")
}

fn sl_path_pattern(path: &str) -> String {
    format!("path:{path}")
}

impl Repo {
    /// The repository holding `start`, which may be a file or a directory.
    pub fn discover(start: &Path) -> Result<Self, DiffFailed> {
        let start = if start.is_file() {
            start
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
        } else {
            start
        };
        match nearest_marker(start) {
            Some((RepoKind::Jj, marker)) => Self::discover_jj(start, &marker),
            Some((RepoKind::Sl, marker)) => Self::discover_sl(&marker),
            _ => Self::discover_git(start),
        }
    }

    fn discover_jj(start: &Path, workspace_root: &Path) -> Result<Self, DiffFailed> {
        match Command::new("jj")
            .arg("--repository")
            .arg(workspace_root)
            .arg("root")
            .output()
        {
            Ok(output) if output.status.success() => {
                let root = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                let root = std::fs::canonicalize(&root).unwrap_or_else(|_| PathBuf::from(root));
                Ok(Repo {
                    root,
                    kind: RepoKind::Jj,
                })
            }
            Ok(_) => Self::discover_git(start),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Fall back to Git if this is a colocated repo; otherwise report JjMissing.
                if let Ok(git_repo) = Self::discover_git(start) {
                    return Ok(git_repo);
                }
                Err(DiffFailed::JjMissing)
            }
            Err(e) => Err(DiffFailed::Git {
                command: "jj root".to_owned(),
                cause: e.to_string(),
            }),
        }
    }

    /// Sapling reads an enclosing Git repository when it can't read the nearer
    /// `.sl`, so only a root that is `workspace_root` counts.
    fn discover_sl(workspace_root: &Path) -> Result<Self, DiffFailed> {
        let workspace_root = &std::fs::canonicalize(workspace_root.join("."))
            .unwrap_or_else(|_| workspace_root.to_owned());
        let failed = |cause: String| DiffFailed::Git {
            command: format!("sl --cwd {} root", workspace_root.display()),
            cause,
        };
        let error = match Command::new("sl")
            .arg("--cwd")
            .arg(workspace_root)
            .arg("root")
            .output()
        {
            Ok(output) if output.status.success() => {
                let root = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                let root = std::fs::canonicalize(&root).unwrap_or_else(|_| PathBuf::from(root));
                if root == *workspace_root {
                    return Ok(Repo {
                        root,
                        kind: RepoKind::Sl,
                    });
                }
                failed(format!(
                    "Sapling can't read the .sl directory there and found {} instead",
                    root.display()
                ))
            }
            Ok(output) => {
                let cause = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                failed(if cause.is_empty() {
                    format!("exited with {}", output.status)
                } else {
                    cause
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => DiffFailed::SlMissing,
            Err(e) => return Err(failed(e.to_string())),
        };
        Self::git_at(workspace_root).ok_or(error)
    }

    /// The Git repository whose root is exactly `root`. One that only encloses
    /// `root` is a different checkout, so it can't stand in for this one.
    fn git_at(root: &Path) -> Option<Self> {
        Self::discover_git(root)
            .ok()
            .filter(|repo| repo.root == root)
    }

    fn discover_git(start: &Path) -> Result<Self, DiffFailed> {
        let output = Command::new("git")
            .arg("-C")
            .arg(start)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => DiffFailed::GitMissing,
                _ => DiffFailed::Git {
                    command: "git rev-parse --show-toplevel".to_owned(),
                    cause: e.to_string(),
                },
            })?;
        if !output.status.success() {
            return Err(DiffFailed::NotRepo {
                path: start.to_owned(),
            });
        }
        let root = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let root = std::fs::canonicalize(&root).unwrap_or_else(|_| PathBuf::from(root));
        Ok(Repo {
            root,
            kind: RepoKind::Git,
        })
    }

    pub fn name(&self) -> String {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.display().to_string())
    }

    pub fn branch(&self) -> Option<String> {
        match self.kind {
            RepoKind::Git => {
                let branch = self.git_text(&["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
                let branch = branch.trim();
                (branch != "HEAD" && !branch.is_empty()).then(|| branch.to_owned())
            }
            RepoKind::Jj => {
                let label = self
                    .jj_text(&[
                        "log",
                        "--no-graph",
                        "-r",
                        "@",
                        "-T",
                        "if(bookmarks, bookmarks.join(\", \"), change_id.shortest(8))",
                    ])
                    .ok()?;
                let label = label.trim();
                (!label.is_empty()).then(|| label.to_owned())
            }
            RepoKind::Sl => {
                let bookmarks = self
                    .sl_text(&["log", "-r", ".", "-T", "{bookmarks}"])
                    .ok()?;
                let bookmarks = bookmarks.trim();
                if !bookmarks.is_empty() {
                    return Some(bookmarks.to_owned());
                }
                let node = self
                    .sl_text(&["log", "-r", ".", "-T", "{node|short}"])
                    .ok()?;
                let node = node.trim();
                (!node.is_empty()).then(|| node.to_owned())
            }
        }
    }

    pub fn has_head(&self) -> bool {
        match self.kind {
            RepoKind::Git => self
                .git_text(&["rev-parse", "--verify", "--quiet", "HEAD"])
                .is_ok(),
            RepoKind::Jj | RepoKind::Sl => true,
        }
    }

    /// Whether `spec` names a branch, bookmark, commit, or revset here.
    pub fn has_rev(&self, spec: &str) -> bool {
        if spec.is_empty() {
            return false;
        }
        match self.kind {
            RepoKind::Git => self
                .git_text(&[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{spec}^{{commit}}"),
                ])
                .is_ok(),
            RepoKind::Jj => self
                .jj_text(&[
                    "log",
                    "--no-graph",
                    "-r",
                    spec,
                    "-T",
                    "commit_id",
                    "--limit",
                    "1",
                ])
                .is_ok_and(|out| !out.trim().is_empty()),
            RepoKind::Sl => self
                .sl_text(&["log", "-r", spec, "-l", "1", "-T", "{node}\n"])
                .is_ok_and(|out| !out.trim().is_empty()),
        }
    }

    /// The branch this one is normally compared with.
    pub fn base(&self) -> Option<String> {
        match self.kind {
            RepoKind::Git => {
                if let Ok(base) = self.git_text(&[
                    "symbolic-ref",
                    "--quiet",
                    "--short",
                    "refs/remotes/origin/HEAD",
                ]) {
                    let base = base.trim();
                    if !base.is_empty() {
                        return Some(base.to_owned());
                    }
                }
                ["origin/main", "origin/master", "main", "master"]
                    .into_iter()
                    .find(|base| {
                        self.git_text(&[
                            "rev-parse",
                            "--verify",
                            "--quiet",
                            &format!("{base}^{{commit}}"),
                        ])
                        .is_ok()
                    })
                    .map(str::to_owned)
            }
            RepoKind::Jj => {
                for candidate in [
                    "main@origin",
                    "master@origin",
                    "trunk@origin",
                    "main",
                    "master",
                ] {
                    if self.has_rev(candidate) {
                        return Some(candidate.to_owned());
                    }
                }
                self.has_rev("trunk() ~ root()")
                    .then(|| "trunk()".to_owned())
            }
            RepoKind::Sl => [
                "remote/main",
                "remote/master",
                "main",
                "master",
                "remote/trunk",
                "trunk",
            ]
            .into_iter()
            .find(|base| self.has_rev(base))
            .map(str::to_owned),
        }
    }

    pub fn working_patch(&self, paths: &[String]) -> Result<String, DiffFailed> {
        match self.kind {
            RepoKind::Git => {
                let mut patch = if self.has_head() {
                    self.diff(&["diff", "HEAD"], paths)?
                } else {
                    self.diff(&["diff", "--cached"], paths)?
                };
                patch.push_str(&self.untracked_patch(paths)?);
                Ok(patch)
            }
            RepoKind::Jj => self.jj_diff(&[], paths),
            RepoKind::Sl => self.sl_working_patch(".", paths),
        }
    }

    fn unstaged_patch(&self, paths: &[String]) -> Result<String, DiffFailed> {
        if self.kind != RepoKind::Git {
            return Err(DiffFailed::NoStaging(self.kind.name()));
        }
        // `--ours` keeps normal files comparing against the index, while
        // comparing unmerged paths against stage 2 as two-way `diff --git`
        // hunks instead of combined `diff --cc` output.
        let mut patch = self.diff(&["diff", "--ours"], paths)?;
        let without_ours = self.unmerged_without_ours(paths)?;
        if !without_ours.is_empty() {
            if self.has_head() {
                patch.push_str(&self.diff(&["diff", "HEAD"], &without_ours)?);
            } else {
                for path in &without_ours {
                    if std::fs::symlink_metadata(self.root.join(path)).is_ok() {
                        synth_untracked(&self.root, path, &mut patch);
                    }
                }
            }
        }
        patch.push_str(&self.untracked_patch(paths)?);
        Ok(patch)
    }

    pub fn staged_patch(&self, paths: &[String]) -> Result<String, DiffFailed> {
        match self.kind {
            RepoKind::Git => {
                if self.has_head() {
                    self.diff(&["diff", "--cached", "HEAD"], paths)
                } else {
                    self.diff(&["diff", "--cached"], paths)
                }
            }
            RepoKind::Jj | RepoKind::Sl => Err(DiffFailed::NoStaging(self.kind.name())),
        }
    }

    pub fn range_patch(&self, spec: &str, paths: &[String]) -> Result<String, DiffFailed> {
        match self.kind {
            RepoKind::Git => self.diff(&["diff", spec], paths),
            RepoKind::Jj => self.jj_diff(&["-r", spec], paths),
            RepoKind::Sl => {
                let mut patch = self.sl_diff(&["-r", spec], paths)?;
                // One revision is compared with the working copy. More than one
                // is compared first to last, and the working copy has no part.
                if patch.contains(SL_BINARY_MARKER) && self.sl_names_one_rev(spec)? {
                    patch = self.stamp_sl_binaries(&patch);
                }
                patch.push_str(&self.sl_status_patch(spec, paths, false)?);
                Ok(patch)
            }
        }
    }

    /// Changes between the merge base and the working tree, including untracked files.
    pub fn branch_patch(
        &self,
        base: Option<&str>,
        paths: &[String],
    ) -> Result<(String, String), DiffFailed> {
        let base = match base {
            Some(base) => base.to_owned(),
            None => self.base().ok_or(DiffFailed::NoBase)?,
        };
        match self.kind {
            RepoKind::Git => {
                if self
                    .git_text(&[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("{base}^{{commit}}"),
                    ])
                    .is_err()
                {
                    return Err(DiffFailed::Git {
                        command: format!("git rev-parse {base}"),
                        cause: format!("{base} is not a branch or commit in this repository"),
                    });
                }
                let merge_base =
                    self.git_text(&["merge-base", &base, "HEAD"])
                        .map_err(|_| DiffFailed::Git {
                            command: format!("git merge-base {base} HEAD"),
                            cause: format!("this branch and {base} have no common ancestor"),
                        })?;
                let mut patch = self.diff(&["diff", merge_base.trim()], paths)?;
                patch.push_str(&self.untracked_patch(paths)?);
                Ok((patch, base))
            }
            RepoKind::Jj => {
                if !self.has_rev(&base) {
                    return Err(DiffFailed::Git {
                        command: format!("jj log -r {base}"),
                        cause: format!(
                            "{base} is not a bookmark, commit, or revset in this repository"
                        ),
                    });
                }
                // Criss-cross merges can yield several fork points. Use the latest committer timestamp.
                let from = format!("latest(fork_point(({base}) | @))");
                let patch = self.jj_diff(&["--from", &from, "--to", "@"], paths)?;
                Ok((patch, base))
            }
            RepoKind::Sl => {
                if !self.has_rev(&base) {
                    return Err(DiffFailed::Git {
                        command: format!("sl log -r {base}"),
                        cause: format!(
                            "{base} is not a bookmark, commit, or revset in this repository"
                        ),
                    });
                }
                let from = format!("ancestor(({base}), .)");
                if !self.has_rev(&from) {
                    return Err(DiffFailed::Git {
                        command: format!("sl log -r {from}"),
                        cause: format!("this checkout and {base} have no common ancestor"),
                    });
                }
                let patch = self.sl_working_patch(&from, paths)?;
                Ok((patch, base))
            }
        }
    }

    fn jj_diff(&self, extra: &[&str], paths: &[String]) -> Result<String, DiffFailed> {
        let mut args = vec![
            "diff".to_owned(),
            "--git".to_owned(),
            "--config=diff.git.show-path-prefix=true".to_owned(),
            "--color=never".to_owned(),
        ];
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        if !paths.is_empty() {
            args.push("--".to_owned());
            args.extend(paths.iter().map(|path| jj_fileset_path(path)));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.jj_text(&refs)
    }

    fn jj_text(&self, args: &[&str]) -> Result<String, DiffFailed> {
        let command = format!("jj --repository {} {}", self.root.display(), args.join(" "));
        let child = Command::new("jj")
            .current_dir(&self.root)
            .arg("--repository")
            .arg(&self.root)
            .args(args)
            .env("PAGER", "cat")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => DiffFailed::JjMissing,
                _ => DiffFailed::Git {
                    command: command.clone(),
                    cause: e.to_string(),
                },
            })?;
        Self::collect_child(child, command).map(patch_text)
    }

    fn sl_diff(&self, extra: &[&str], paths: &[String]) -> Result<String, DiffFailed> {
        let mut args = vec![
            "diff".to_owned(),
            "--git".to_owned(),
            "--nodates".to_owned(),
            "--config".to_owned(),
            "diff.nobinary=True".to_owned(),
        ];
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        if !paths.is_empty() {
            args.push("--".to_owned());
            args.extend(paths.iter().map(|path| sl_path_pattern(path)));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.sl_text(&refs)
    }

    /// Changes between `baseline` and the working copy, including untracked files.
    fn sl_working_patch(&self, baseline: &str, paths: &[String]) -> Result<String, DiffFailed> {
        let mut patch = self.stamp_sl_binaries(&self.sl_diff(&["-r", baseline], paths)?);
        patch.push_str(&self.sl_status_patch(baseline, paths, true)?);
        Ok(patch)
    }

    fn sl_names_one_rev(&self, spec: &str) -> Result<bool, DiffFailed> {
        let revs = self.sl_text(&["log", "-r", spec, "-l", "2", "-T", "{node}\n"])?;
        Ok(revs.lines().count() == 1)
    }

    /// Sapling prints the same marker for every version of a binary file, so
    /// leaf stamps the working copy's content, and a viewed mark then lapses
    /// when the file changes.
    fn stamp_sl_binaries(&self, patch: &str) -> String {
        let mut out = String::with_capacity(patch.len());
        for line in patch.split_inclusive('\n') {
            if let Some(path) = line
                .strip_prefix(SL_BINARY_MARKER)
                .and_then(|rest| rest.trim_end().strip_suffix(" has changed"))
                && let Some(stamp) = content_stamp(&self.root.join(path))
            {
                let _ = writeln!(out, "index 0000000..{stamp}");
            }
            out.push_str(line);
        }
        out
    }

    fn sl_text(&self, args: &[&str]) -> Result<String, DiffFailed> {
        self.sl_bytes(args).map(patch_text)
    }

    fn sl_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("sl");
        command
            .current_dir(&self.root)
            .arg("--cwd")
            .arg(&self.root)
            .env("HGPLAIN", "1")
            .env("PAGER", "cat")
            .args(args)
            .stdin(Stdio::null());
        command
    }

    fn sl_bytes(&self, args: &[&str]) -> Result<Vec<u8>, DiffFailed> {
        let command = format!("sl --cwd {} {}", self.root.display(), args.join(" "));
        let child = self
            .sl_command(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => DiffFailed::SlMissing,
                _ => DiffFailed::Git {
                    command: command.clone(),
                    cause: e.to_string(),
                },
            })?;
        Self::collect_child(child, command)
    }

    fn diff(&self, base: &[&str], paths: &[String]) -> Result<String, DiffFailed> {
        // Filters come from filesystem paths and may contain Git pattern characters.
        let mut args = vec!["--literal-pathspecs".to_owned()];
        args.extend(base.iter().map(|arg| (*arg).to_owned()));
        args.extend(
            [
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--find-renames",
                "--src-prefix=a/",
                "--dst-prefix=b/",
            ]
            .map(str::to_owned),
        );
        if !paths.is_empty() {
            args.push("--".to_owned());
            args.extend(paths.iter().cloned());
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.git_text(&refs)
    }

    /// Unmerged paths that have no stage-2 ("ours") index entry, such as a
    /// modify/delete conflict where ours deleted the file. `git diff --ours`
    /// prints only `* Unmerged path` for these without a patch body.
    fn unmerged_without_ours(&self, paths: &[String]) -> Result<Vec<String>, DiffFailed> {
        let mut args = vec!["--literal-pathspecs", "ls-files", "--unmerged", "-z", "--"];
        args.extend(paths.iter().map(String::as_str));
        let list = self.git_bytes(&args)?;
        let mut has_ours = std::collections::BTreeMap::<String, bool>::new();
        for entry in list.split(|byte| *byte == 0) {
            let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let meta = &entry[..tab];
            let path = String::from_utf8_lossy(&entry[tab + 1..]).into_owned();
            let entry_ours = has_ours.entry(path).or_insert(false);
            if meta.ends_with(b" 2") {
                *entry_ours = true;
            }
        }
        Ok(has_ours
            .into_iter()
            .filter_map(|(path, ours)| (!ours).then_some(path))
            .collect())
    }

    /// Text for files Git doesn't track yet, made into new-file patches.
    fn untracked_patch(&self, paths: &[String]) -> Result<String, DiffFailed> {
        let mut args = vec![
            "--literal-pathspecs",
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
        ];
        args.extend(paths.iter().map(String::as_str));
        let list = self.git_bytes(&args)?;
        let mut patch = String::new();
        for raw in list.split(|byte| *byte == 0) {
            if raw.is_empty() {
                continue;
            }
            let path = String::from_utf8_lossy(raw);
            synth_untracked(&self.root, &path, &mut patch);
        }
        Ok(patch)
    }

    /// Sapling's `sl diff` omits untracked files and files deleted outside
    /// `sl`; `sl status` names both. When `spec` compares two commits, `sl
    /// status` names no deleted files, because the working copy has no part.
    fn sl_status_patch(
        &self,
        spec: &str,
        paths: &[String],
        include_untracked: bool,
    ) -> Result<String, DiffFailed> {
        // Paths come out relative to the root because `sl` runs there. With most
        // revisions, `--root-relative` refuses a path filter.
        let mut args = vec![
            "status".to_owned(),
            "--rev".to_owned(),
            spec.to_owned(),
            "--deleted".to_owned(),
            "--no-status".to_owned(),
            "--print0".to_owned(),
        ];
        if include_untracked {
            args.push("--unknown".to_owned());
        }
        if !paths.is_empty() {
            args.push("--".to_owned());
            args.extend(paths.iter().map(|path| sl_path_pattern(path)));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let list = self.sl_bytes(&refs)?;
        let mut patch = String::new();
        for raw in list.split(|byte| *byte == 0) {
            if raw.is_empty() {
                continue;
            }
            let path = String::from_utf8_lossy(raw);
            if std::fs::symlink_metadata(self.root.join(&*path)).is_ok() {
                if include_untracked {
                    synth_untracked(&self.root, &path, &mut patch);
                }
            } else {
                self.sl_deleted_file(spec, &path, &mut patch)?;
            }
        }
        Ok(patch)
    }

    /// Adds the removal of `path` as it was in `baseline`. A file that isn't in
    /// `baseline` was added and removed since, so it has no net change.
    fn sl_deleted_file(
        &self,
        baseline: &str,
        path: &str,
        patch: &mut String,
    ) -> Result<(), DiffFailed> {
        let pattern = sl_path_pattern(path);
        match self.sl_bytes(&["cat", "-r", baseline, "--", &pattern]) {
            Ok(bytes) => synth_deleted(path, &bytes, patch),
            Err(DiffFailed::Git { .. }) if !self.sl_has_file(baseline, path)? => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Whether `path` is in `rev`. `sl files` exits with 1 when nothing matches
    /// and with another code when it fails.
    fn sl_has_file(&self, rev: &str, path: &str) -> Result<bool, DiffFailed> {
        let pattern = sl_path_pattern(path);
        let args = ["files", "-r", rev, "--", &pattern];
        let failed = |cause: String| DiffFailed::Git {
            command: format!("sl --cwd {} {}", self.root.display(), args.join(" ")),
            cause,
        };
        let output = self
            .sl_command(&args)
            .output()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => DiffFailed::SlMissing,
                _ => failed(e.to_string()),
            })?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failed(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            )),
        }
    }

    fn git_text(&self, args: &[&str]) -> Result<String, DiffFailed> {
        self.git_bytes(args).map(patch_text)
    }

    fn git_bytes(&self, args: &[&str]) -> Result<Vec<u8>, DiffFailed> {
        let command = format!("git -C {} {}", self.root.display(), args.join(" "));
        let child = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .env("GIT_PAGER", "cat")
            .env("PAGER", "cat")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => DiffFailed::GitMissing,
                _ => DiffFailed::Git {
                    command: command.clone(),
                    cause: e.to_string(),
                },
            })?;
        Self::collect_child(child, command)
    }

    pub(crate) fn collect_child(
        mut child: std::process::Child,
        command: String,
    ) -> Result<Vec<u8>, DiffFailed> {
        let mut stderr = child.stderr.take();
        let errors = std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(stderr) = stderr.as_mut() {
                let mut bytes = Vec::new();
                let _ = stderr.take(64 * 1024).read_to_end(&mut bytes);
                text = String::from_utf8_lossy(&bytes).trim().to_owned();
            }
            text
        });

        let mut stdout = child.stdout.take();
        let mut bytes = Vec::new();
        let too_large = match stdout.as_mut() {
            Some(stdout) => stdout
                .take(MAX_PATCH_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| DiffFailed::Git {
                    command: command.clone(),
                    cause: e.to_string(),
                })?,
            None => 0,
        } > MAX_PATCH_BYTES;
        if too_large {
            let _ = child.kill();
        }
        let status = child.wait().map_err(|e| DiffFailed::Git {
            command: command.clone(),
            cause: e.to_string(),
        })?;
        let cause = errors.join().unwrap_or_default();
        if too_large {
            return Err(DiffFailed::TooLarge {
                limit: MAX_PATCH_BYTES / (1024 * 1024),
            });
        }
        if !status.success() {
            return Err(DiffFailed::Git {
                command,
                cause: if cause.is_empty() {
                    format!("exited with {status}")
                } else {
                    cause
                },
            });
        }
        Ok(bytes)
    }
}

/// Adds a deleted-file patch for `path`, using its bytes in the baseline.
fn synth_deleted(path: &str, bytes: &[u8], patch: &mut String) {
    let old = quote_path(&format!("a/{path}"));
    let new = quote_path(&format!("b/{path}"));
    let _ = writeln!(patch, "diff --git {old} {new}");
    let _ = writeln!(patch, "deleted file mode 100644");
    if bytes.len() as u64 > MAX_UNTRACKED_BYTES {
        let _ = writeln!(
            patch,
            "leaf: {} MB file, too large to show",
            bytes.len() / (1024 * 1024)
        );
        return;
    }
    if bytes.iter().take(SNIFF_BYTES).any(|byte| *byte == 0) {
        let _ = writeln!(patch, "Binary files {old} and /dev/null differ");
        return;
    }
    let _ = writeln!(patch, "--- {old}");
    let _ = writeln!(patch, "+++ /dev/null");
    let text = String::from_utf8_lossy(bytes);
    if text.is_empty() {
        return;
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let _ = writeln!(patch, "@@ -1,{} +0,0 @@", lines.len());
    for line in &lines {
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let _ = writeln!(patch, "-{line}");
    }
    if !text.ends_with('\n') {
        let _ = writeln!(patch, "\\ No newline at end of file");
    }
}

/// Adds a new-file patch for `path`, which Git doesn't track yet.
fn synth_untracked(root: &Path, path: &str, patch: &mut String) {
    let full = root.join(path);
    let Ok(metadata) = std::fs::symlink_metadata(&full) else {
        return;
    };
    let old = quote_path(&format!("a/{path}"));
    let new = quote_path(&format!("b/{path}"));
    // Git sees the link target as the file's content. Reading the target file
    // could bring in unrelated contents from outside the working tree.
    if metadata.is_symlink() {
        if let Ok(target) = std::fs::read_link(&full) {
            let _ = writeln!(patch, "diff --git {old} {new}");
            let _ = writeln!(patch, "new file mode 120000");
            synth_added_lines(&target.to_string_lossy(), patch);
        }
        return;
    }
    if !metadata.is_file() {
        return;
    }
    let _ = writeln!(patch, "diff --git {old} {new}");
    let _ = writeln!(patch, "new file mode 100644");
    // Git leaves untracked files unhashed, so leaf stamps a binary or
    // too-large one itself, and a viewed mark then lapses when it changes:
    // by its content, or for a file too large to read, its size and time.
    if metadata.len() > MAX_UNTRACKED_BYTES {
        let _ = writeln!(patch, "index 0000000..{}", large_file_stamp(&metadata));
        let _ = writeln!(
            patch,
            "leaf: {} MB file, too large to show",
            metadata.len() / (1024 * 1024)
        );
        return;
    }
    let Ok(bytes) = std::fs::read(&full) else {
        return;
    };
    if bytes.iter().take(SNIFF_BYTES).any(|byte| *byte == 0) {
        let _ = writeln!(
            patch,
            "index 0000000..{:016x}",
            crate::plugin::fnv1a_bytes(&bytes)
        );
        let _ = writeln!(patch, "Binary files {old} and {new} differ");
        return;
    }
    synth_added_lines(&String::from_utf8_lossy(&bytes), patch);
}

/// Tells versions of the file at `full` apart: by its content, or for a file
/// too large to read, its size and time.
fn content_stamp(full: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(full).ok()?;
    if !metadata.is_file() {
        return None;
    }
    if metadata.len() > MAX_UNTRACKED_BYTES {
        return Some(large_file_stamp(&metadata));
    }
    let bytes = std::fs::read(full).ok()?;
    Some(format!("{:016x}", crate::plugin::fnv1a_bytes(&bytes)))
}

fn large_file_stamp(metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_nanos());
    format!("{:x}-{modified:x}", metadata.len())
}

fn synth_added_lines(text: &str, patch: &mut String) {
    if text.is_empty() {
        return;
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let _ = writeln!(patch, "@@ -0,0 +1,{} @@", lines.len());
    for line in &lines {
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let _ = writeln!(patch, "+{line}");
    }
    if !text.ends_with('\n') {
        let _ = writeln!(patch, "\\ No newline at end of file");
    }
}

/// Quotes a path the way Git does when it contains awkward bytes.
pub(crate) fn quote_path(path: &str) -> String {
    if !path
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\\' || c.is_whitespace())
    {
        return path.to_owned();
    }
    let mut out = String::from("\"");
    for &byte in path.as_bytes() {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            b'\r' => out.push_str("\\r"),
            0x20..=0x7e => out.push(byte as char),
            _ => {
                let _ = write!(out, "\\{byte:03o}");
            }
        }
    }
    out.push('"');
    out
}

/// Where a diff comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// The working tree against the last commit, including untracked files.
    Working,
    /// The working tree against the index, including untracked files.
    Unstaged,
    /// The index against the last commit.
    Staged,
    /// The working tree against this branch's merge base.
    Branch { base: Option<String> },
    /// Any revision or range Git understands.
    Range { spec: String },
    /// A `.diff` or `.patch` file.
    Patch { path: PathBuf },
    /// A GitHub pull request, commit or compare page.
    Github { url: String },
}

impl Origin {
    pub fn label(&self) -> String {
        match self {
            Origin::Working => "uncommitted changes".to_owned(),
            Origin::Unstaged => "unstaged changes".to_owned(),
            Origin::Staged => "staged changes".to_owned(),
            Origin::Branch { base: Some(base) } => format!("branch vs {base}"),
            Origin::Branch { base: None } => "branch changes".to_owned(),
            Origin::Range { spec } => spec.clone(),
            Origin::Patch { path } => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            Origin::Github { url } => github::Resource::parse_url(url)
                .map(|resource| resource.label())
                .unwrap_or_else(|| url.clone()),
        }
    }
}

/// A diff to open, and the repository and paths it applies to.
#[derive(Debug, Clone)]
pub struct Request {
    pub origin: Origin,
    pub repo: Option<Repo>,
    pub paths: Vec<String>,
}

impl Request {
    pub fn refresh_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(if matches!(self.origin, Origin::Github { .. }) {
            10
        } else {
            1
        })
    }

    pub fn label(&self) -> String {
        self.origin.label()
    }

    /// The same local changes seen the other way: branch, or working tree.
    pub fn other_side(&self) -> Option<Request> {
        let origin = match &self.origin {
            Origin::Working | Origin::Unstaged | Origin::Staged => Origin::Branch { base: None },
            Origin::Branch { .. } => Origin::Working,
            _ => return None,
        };
        Some(Request {
            origin,
            repo: self.repo.clone(),
            paths: self.paths.clone(),
        })
    }

    /// A GitHub patch already fetched, ready to show; keeping the patch lets
    /// it be shown again without asking GitHub.
    pub fn github(&self, patch: String, resource: github::Resource) -> Loaded {
        let label = resource.label();
        Loaded {
            diff: Diff::parse(patch),
            title: format!("leaf diff · {label}"),
            key: format!("diff:{}:{}", resource.forge.name(), resource.key()),
            label,
            request: self.clone(),
            github: Some(resource),
            branch: None,
        }
    }

    pub fn load(&self) -> Result<Loaded, DiffFailed> {
        match &self.origin {
            Origin::Github { url } => {
                let fetched = github::fetch(url)?;
                Ok(self.github(fetched.patch, fetched.resource))
            }
            Origin::Patch { path } => {
                let diff = std::fs::File::open(path)
                    .and_then(|file| Diff::read_patch(path, file))
                    .map_err(|e| DiffFailed::Read {
                        path: path.clone(),
                        cause: e.to_string(),
                    })?;
                let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                let label = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                Ok(Loaded {
                    diff,
                    title: format!("leaf diff · {label}"),
                    key: format!("diff:patch:{}", canonical.display()),
                    label,
                    request: self.clone(),
                    github: None,
                    branch: None,
                })
            }
            local => {
                let repo = self.repo.as_ref().ok_or_else(|| DiffFailed::NotRepo {
                    path: std::env::current_dir().unwrap_or_default(),
                })?;
                let (patch, label, key) = match local {
                    Origin::Working => (
                        repo.working_patch(&self.paths)?,
                        "uncommitted changes".to_owned(),
                        "working".to_owned(),
                    ),
                    Origin::Unstaged => (
                        repo.unstaged_patch(&self.paths)?,
                        local.label(),
                        "unstaged".to_owned(),
                    ),
                    Origin::Staged => (
                        repo.staged_patch(&self.paths)?,
                        "staged changes".to_owned(),
                        "staged".to_owned(),
                    ),
                    Origin::Branch { base } => {
                        let (patch, resolved) = repo.branch_patch(base.as_deref(), &self.paths)?;
                        (
                            patch,
                            format!("branch vs {resolved}"),
                            format!("branch:{resolved}"),
                        )
                    }
                    Origin::Range { spec } => (
                        repo.range_patch(spec, &self.paths)?,
                        spec.clone(),
                        format!("range:{spec}"),
                    ),
                    Origin::Github { .. } | Origin::Patch { .. } => unreachable!(),
                };
                Ok(Loaded {
                    diff: Diff::parse(patch),
                    title: format!("leaf diff · {}", repo.name()),
                    key: format!("diff:git:{}:{key}", repo.root.display()),
                    label,
                    request: self.clone(),
                    github: None,
                    branch: repo.branch(),
                })
            }
        }
    }
}

/// A patch ready to show, with where it came from and what it belongs to.
pub struct Loaded {
    pub diff: Diff,
    pub title: String,
    /// The key saved comments hang off.
    pub key: String,
    pub label: String,
    pub request: Request,
    pub github: Option<github::Resource>,
    pub branch: Option<String>,
}

impl Loaded {
    pub fn patch_unchanged(&self) -> bool {
        matches!(&self.request.origin, Origin::Patch { path }
            if self.diff.patch_stamp.is_some() && self.diff.patch_stamp == crate::doc::stamp(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    #[cfg(unix)]
    fn a_patch_read_through_a_retargeted_symlink_cannot_suppress_the_next_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.patch");
        let b = dir.path().join("b.patch");
        let path = dir.path().join("current.patch");
        std::fs::write(&a, "+aaa\n").unwrap();
        std::fs::write(&b, "+bbb\n").unwrap();
        std::os::unix::fs::symlink(&a, &path).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&b, &path).unwrap();
        let first = Diff::read_patch(&path, file).unwrap();
        assert_eq!(first.patch, "+aaa\n");
        assert_eq!(first.patch_stamp, None);
        let next = Diff::read_patch(&path, std::fs::File::open(&path).unwrap()).unwrap();
        assert_eq!(next.patch, "+bbb\n");
        assert!(next.patch_stamp.is_some());
        assert_eq!(next.patch_stamp, crate::doc::stamp(&b));
    }

    struct TempRepo(Repo);

    impl TempRepo {
        fn new() -> Self {
            // Two tests can read the same time, so it can't tell them apart.
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "leaf-branch-diff-{}-{stamp}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).unwrap();
            let temp = Self(Repo {
                root,
                kind: RepoKind::Git,
            });
            temp.0.git_text(&["init", "-q"]).unwrap();
            temp
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.root);
        }
    }

    const SIMPLE: &str = "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -10,3 +10,4 @@ fn main() {
 let a = 1;
-let b = 2;
+let b = 3;
+let c = 4;
 }
diff --git a/README.md b/README.md
--- a/README.md
+++ b/README.md
@@ -1 +1 @@
-Hello
+Hello, world
";

    #[test]
    fn unstaged_shows_edits_since_staging_and_untracked_files() {
        let temp = TempRepo::new();
        let repo = &temp.0;
        let file = repo.root.join("file.txt");
        std::fs::write(&file, "staged\n").unwrap();
        repo.git_text(&["add", "file.txt"]).unwrap();
        let (request, _) =
            crate::diff_request(&["--unstaged".into(), repo.root.display().to_string()]).unwrap();
        assert!(request.load().unwrap().diff.files().is_empty());

        std::fs::write(file, "edited\n").unwrap();
        std::fs::write(repo.root.join("new.txt"), "new\n").unwrap();
        let diff = request.load().unwrap().diff;
        assert!(diff.patch.contains("-staged\n+edited\n"));
        assert!(diff.exact_row("new.txt", Side::New, 1).is_some());
    }

    #[test]
    fn unstaged_shows_two_way_hunks_for_unmerged_conflicts() {
        let temp = TempRepo::new();
        let repo = &temp.0;
        let write = |name, text: &str| std::fs::write(repo.root.join(name), text).unwrap();
        let commit = |msg: &str| {
            repo.git_text(&[
                "-c",
                "user.name=Leaf",
                "-c",
                "user.email=leaf@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                msg,
            ])
            .unwrap();
        };

        write("conflict.txt", "line1\nbase\n");
        write("modify_delete.txt", "base\n");
        write("normal.txt", "base\n");
        repo.git_text(&["add", "."]).unwrap();
        commit("Base");

        repo.git_text(&["checkout", "-qb", "side"]).unwrap();
        write("conflict.txt", "line1\nside\n");
        write("modify_delete.txt", "base\nside\n");
        repo.git_text(&["add", "."]).unwrap();
        commit("Side");

        repo.git_text(&["checkout", "-q", "-"]).unwrap();
        write("conflict.txt", "line1\nmain\n");
        repo.git_text(&["add", "conflict.txt"]).unwrap();
        repo.git_text(&["rm", "-q", "modify_delete.txt"]).unwrap();
        commit("Main");

        let merge = repo.git_text(&["merge", "side"]);
        assert!(merge.is_err());

        write("normal.txt", "staged\n");
        repo.git_text(&["add", "normal.txt"]).unwrap();
        write("normal.txt", "working\n");

        let (request, _) =
            crate::diff_request(&["--unstaged".into(), repo.root.display().to_string()]).unwrap();
        let diff = request.load().unwrap().diff;

        let settings = repo.git_text(&["config", "--list"]).unwrap_or_default();
        let conflict = std::fs::read_to_string(repo.root.join("conflict.txt")).unwrap_or_default();
        let why = format!(
            "merge: {:?}\nconflict.txt: {conflict:?}\nconfig:\n{settings}\npatch:\n{}",
            merge.as_ref().err().map(ToString::to_string),
            diff.patch
        );
        assert!(!diff.patch.contains("diff --cc "), "{why}");
        assert!(!diff.patch.contains("@@@ "), "{why}");
        assert!(diff.exact_row("conflict.txt", Side::New, 2).is_some(), "{why}");
        assert!(diff.patch.contains("+<<<<<<< HEAD\n"), "{why}");
        assert!(diff.exact_row("modify_delete.txt", Side::New, 2).is_some(), "{why}");
        assert!(diff.patch.contains("-staged\n+working\n"), "{why}");
    }

    #[test]
    fn branch_diff_reloads_external_replacements_and_new_files() {
        let temp = TempRepo::new();
        let repo = &temp.0;
        let write = |name, text: &str| std::fs::write(repo.root.join(name), text).unwrap();
        write(".gitignore", "*.tmp\n");
        write("tracked.txt", "before\n");
        repo.git_text(&["add", "."]).unwrap();
        repo.git_text(&[
            "-c",
            "user.name=Leaf",
            "-c",
            "user.email=leaf@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Base",
        ])
        .unwrap();
        let request = Request {
            origin: Origin::Branch {
                base: Some("HEAD".to_owned()),
            },
            repo: Some(repo.clone()),
            paths: Vec::new(),
        };
        assert!(request.load().unwrap().diff.files().is_empty());

        write("replacement.tmp", "after\n");
        std::fs::rename(
            repo.root.join("replacement.tmp"),
            repo.root.join("tracked.txt"),
        )
        .unwrap();
        write("new.txt", "new file\n");
        write("ignored.tmp", "ignored file\n");

        let loaded = request.load().unwrap();
        let diff = &loaded.diff;
        assert_eq!(diff.files().len(), 2);
        for (path, content) in [("tracked.txt", "after"), ("new.txt", "new file")] {
            let row = diff.exact_row(path, Side::New, 1).unwrap();
            assert_eq!(diff.content(row), content);
        }
        let filtered = Request {
            paths: vec!["new.txt".to_owned()],
            ..request.clone()
        };
        let filtered = filtered.load().unwrap();
        assert_eq!(filtered.diff.files().len(), 1);
        assert_eq!(filtered.diff.files()[0].path(), "new.txt");

        repo.git_text(&["add", "new.txt"]).unwrap();
        let staged = request.load().unwrap();
        assert_eq!(staged.diff.files().len(), 2);
        assert!(staged.diff.exact_row("new.txt", Side::New, 1).is_some());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("tracked.txt", repo.root.join("link")).unwrap();
            let diff = request.load().unwrap().diff;
            let row = diff.exact_row("link", Side::New, 1).unwrap();
            assert_eq!(diff.content(row), "tracked.txt");
        }
    }

    #[test]
    fn diff_filters_match_literal_paths_and_recurse_into_directories() {
        let temp = TempRepo::new();
        let repo = &temp.0;
        for dir in ["[ab]/sub", "a/sub"] {
            std::fs::create_dir_all(repo.root.join(dir)).unwrap();
            std::fs::write(repo.root.join(dir).join("file.txt"), "content\n").unwrap();
        }
        let paths = |dir: &str| vec![dir.to_owned()];
        let filtered = || {
            for path in ["[ab]", "[ab]/sub/file.txt"] {
                let diff = Diff::parse(repo.working_patch(&paths(path)).unwrap());
                assert_eq!(diff.files().len(), 1);
                assert_eq!(diff.files()[0].path(), "[ab]/sub/file.txt");
            }
        };
        filtered();
        repo.git_text(&["add", "."]).unwrap();
        filtered();
    }

    #[test]
    fn parses_files_hunks_and_line_numbers() {
        let diff = Diff::parse(SIMPLE.to_owned());
        assert_eq!(diff.files().len(), 2);
        assert_eq!(diff.files()[0].path(), "src/main.rs");
        assert_eq!(diff.files()[0].added, 2);
        assert_eq!(diff.files()[0].removed, 1);
        assert_eq!(diff.files()[0].hunks.len(), 1);

        let rows = diff.rows();
        assert_eq!(rows[0].kind, Kind::File);
        assert_eq!(rows[1].kind, Kind::Hunk);
        assert_eq!((rows[2].old, rows[2].new), (10, 10));
        assert_eq!(rows[3].kind, Kind::Removed);
        assert_eq!((rows[3].old, rows[3].new), (11, 0));
        assert_eq!(rows[4].kind, Kind::Added);
        assert_eq!((rows[4].old, rows[4].new), (0, 11));
        assert_eq!((rows[5].old, rows[5].new), (0, 12));
        assert_eq!((rows[6].old, rows[6].new), (12, 13));
        assert_eq!(diff.row_text(3), "-let b = 2;");
        assert_eq!(diff.content(5), "let c = 4;");
        assert_eq!(diff.max_line(), 13);
    }

    #[test]
    fn a_selection_becomes_a_github_anchor_and_a_snippet() {
        let diff = Diff::parse(SIMPLE.to_owned());
        let (first, last, anchor) = diff.comment_range(3, 4).expect("a range");
        assert_eq!((first, last), (3, 4));
        assert_eq!(anchor.file, "src/main.rs");
        assert_eq!(anchor.side, Side::New);
        assert_eq!((anchor.start_line, anchor.end_line), (11, 11));
        assert_eq!(diff.snippet(first, last), "-let b = 2;\n+let b = 3;");

        let (_, _, anchor) = diff.comment_range(3, 3).expect("one removed line");
        assert_eq!(anchor.side, Side::Old);
        assert_eq!((anchor.start_line, anchor.end_line), (11, 11));

        let (_, _, anchor) = diff.comment_range(2, 6).expect("a block");
        assert_eq!((anchor.start_line, anchor.end_line), (10, 13));
    }

    #[test]
    fn a_selection_that_crosses_hunks_keeps_the_last_one() {
        let patch = "\
diff --git a/a b/a
--- a/a
+++ b/a
@@ -1,2 +1,2 @@
-one
+ONE
 two
@@ -10,2 +10,2 @@
-three
+THREE
 four
";
        let diff = Diff::parse(patch.to_owned());
        let (first, last, anchor) = diff.comment_range(2, 8).expect("a range");
        assert_eq!(diff.row_text(first), "-three");
        assert_eq!(diff.row_text(last), " four");
        assert_eq!((anchor.start_line, anchor.end_line), (10, 11));
        let hunks = &diff.files()[0].hunks;
        assert_eq!(hunks[0].gap_before, 0);
        assert_eq!(hunks[1].gap_before, 7);
    }

    #[test]
    fn renames_binaries_and_missing_newlines_parse() {
        let patch = "\
diff --git a/old.txt b/new.txt
similarity index 100%
rename from old.txt
rename to new.txt
diff --git a/logo.png b/logo.png
new file mode 100644
Binary files /dev/null and b/logo.png differ
diff --git a/x.txt b/x.txt
--- a/x.txt
+++ b/x.txt
@@ -1,2 +1,2 @@
 a
-b
\\ No newline at end of file
+c
\\ No newline at end of file
";
        let diff = Diff::parse(patch.to_owned());
        assert_eq!(diff.files()[0].old_path.as_deref(), Some("old.txt"));
        assert_eq!(diff.files()[0].new_path.as_deref(), Some("new.txt"));
        assert_eq!(diff.files()[0].display(), "old.txt → new.txt");
        assert!(diff.files()[1].binary);
        assert_eq!(
            diff.files()[1].note.as_deref(),
            Some("binary file, not shown")
        );
        let kinds: Vec<Kind> = diff.rows().iter().map(|row| row.kind).collect();
        assert_eq!(kinds.iter().filter(|k| **k == Kind::NoNewline).count(), 2);
    }

    #[test]
    fn quoted_paths_round_trip() {
        let patch = "\
diff --git \"a/a b.txt\" \"b/a b.txt\"
new file mode 100644
--- /dev/null
+++ \"b/a b.txt\"
@@ -0,0 +1 @@
+hi
";
        let diff = Diff::parse(patch.to_owned());
        assert_eq!(diff.files()[0].old_path, None);
        assert_eq!(diff.files()[0].new_path.as_deref(), Some("a b.txt"));
        assert_eq!(diff.files()[0].added, 1);
        let quoted = quote_path("a/a b.txt");
        assert_eq!(quoted, "\"a/a b.txt\"");
        assert_eq!(
            unquote(&quoted).map(|(path, _)| path).as_deref(),
            Some("a/a b.txt")
        );
    }

    #[test]
    fn a_file_header_without_a_diff_line_still_opens() {
        let patch = "--- a/notes.md\n+++ b/notes.md\n@@ -1 +1 @@\n-a\n+b\n";
        let diff = Diff::parse(patch.to_owned());
        assert_eq!(diff.files().len(), 1);
        assert_eq!(diff.files()[0].path(), "notes.md");
        assert_eq!(diff.files()[0].added, 1);
        assert_eq!(diff.files()[0].removed, 1);
    }

    #[test]
    fn finding_a_line_after_a_reload_falls_back_to_the_file() {
        let diff = Diff::parse(SIMPLE.to_owned());
        assert_eq!(diff.row_for("src/main.rs", Side::New, 12), Some(5));
        assert_eq!(diff.row_for("src/main.rs", Side::New, 999), Some(2));
        assert_eq!(diff.row_for("other/main.rs", Side::New, 12), Some(2));
        assert_eq!(diff.row_for("nowhere.txt", Side::New, 12), None);
    }

    #[test]
    fn a_sapling_binary_file_marker_parses_as_binary() {
        let patch = "diff --git a/data.bin b/data.bin\nBinary file data.bin has changed\n";
        let diff = Diff::parse(patch.to_owned());
        assert_eq!(diff.files().len(), 1);
        assert_eq!(diff.files()[0].path(), "data.bin");
        assert!(diff.files()[0].binary);
        assert_eq!(
            diff.files()[0].note.as_deref(),
            Some("binary file, not shown")
        );
    }

    #[test]
    fn jj_fileset_paths_escape_quotes_and_backslashes() {
        assert_eq!(jj_fileset_path("src/main.rs"), "root:\"src/main.rs\"");
        assert_eq!(
            jj_fileset_path("dir/a \"b\"\\c.txt"),
            "root:\"dir/a \\\"b\\\"\\\\c.txt\""
        );
    }

    #[test]
    fn sapling_paths_stay_literal_patterns() {
        assert_eq!(sl_path_pattern("[ab]/a.txt"), "path:[ab]/a.txt");
    }

    fn jj_test_repo(colocation: &str) -> Option<(tempfile::TempDir, Repo)> {
        if Command::new("jj")
            .arg("--version")
            .output()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let status = Command::new("jj")
            .args(["git", "init", colocation])
            .arg(dir.path())
            .status()
            .unwrap();
        assert!(status.success());

        let repo = Repo::discover(dir.path()).unwrap();
        assert_eq!(repo.kind, RepoKind::Jj);
        repo.jj_text(&["config", "set", "--repo", "user.name", "Leaf"])
            .unwrap();
        repo.jj_text(&["config", "set", "--repo", "user.email", "leaf@example.com"])
            .unwrap();
        Some((dir, repo))
    }

    #[test]
    fn jj_discovery_uses_the_workspace_root_unless_git_is_closer() {
        for colocation in ["--no-colocate", "--colocate"] {
            let Some((dir, workspace)) = jj_test_repo(colocation) else {
                return;
            };
            let nested = dir.path().join("nested");
            let file = nested.join("file.txt");
            std::fs::create_dir(&nested).unwrap();
            std::fs::write(&file, "hello\n").unwrap();

            for start in [&nested, &file] {
                let found = Repo::discover(start).unwrap();
                assert_eq!(found.kind, RepoKind::Jj);
                assert_eq!(found.root, workspace.root);
            }

            let status = Command::new("git")
                .args(["init", "--quiet"])
                .arg(&nested)
                .status()
                .unwrap();
            assert!(status.success());
            let found = Repo::discover(&file).unwrap();
            assert_eq!(found.kind, RepoKind::Git);
            assert_eq!(found.root, nested.canonicalize().unwrap());
        }
    }

    #[test]
    fn jj_repo_supports_working_range_branch_and_path_diffs() {
        let Some((_dir, repo)) = jj_test_repo("--no-colocate") else {
            return;
        };
        assert!(repo.branch().is_some());
        repo.jj_text(&[
            "config",
            "set",
            "--repo",
            "diff.git.show-path-prefix",
            "false",
        ])
        .unwrap();
        std::fs::create_dir(repo.root.join("a")).unwrap();
        let tracked = repo.root.join("a/tracked.txt");
        std::fs::write(&tracked, "before\n").unwrap();
        repo.jj_text(&["commit", "-m", "init"]).unwrap();
        repo.jj_text(&["bookmark", "create", "main", "-r", "@-"])
            .unwrap();

        // Working-copy edits + newly created file.
        std::fs::write(&tracked, "after\n").unwrap();
        std::fs::write(repo.root.join("added.txt"), "hello\n").unwrap();

        let working = Diff::parse(repo.working_patch(&[]).unwrap());
        assert_eq!(working.files().len(), 2);

        // Path filtering (both file and directory).
        for path in ["a", "a/tracked.txt"] {
            let filtered = Diff::parse(repo.working_patch(&[path.to_owned()]).unwrap());
            assert_eq!(filtered.files().len(), 1);
            assert_eq!(filtered.files()[0].path(), "a/tracked.txt");
        }

        // Revision diff (`@-`) and rev resolution (`has_rev`).
        assert!(repo.has_rev("@-"));
        assert!(!repo.has_rev("no-such-bookmark-xyz"));
        let parent = Diff::parse(repo.range_patch("@-", &[]).unwrap());
        assert_eq!(parent.files().len(), 1);
        assert_eq!(parent.files()[0].path(), "a/tracked.txt");

        // Branch diff against `main` bookmark.
        let (branch_raw, base) = repo.branch_patch(None, &[]).unwrap();
        assert_eq!(base, "main");
        let branch = Diff::parse(branch_raw);
        assert_eq!(branch.files().len(), 2);

        // Staging area is explicitly unsupported in Jujutsu.
        assert!(matches!(
            repo.staged_patch(&[]),
            Err(DiffFailed::NoStaging("Jujutsu"))
        ));
    }

    fn sl_test_repo() -> Option<(tempfile::TempDir, Repo)> {
        if Command::new("sl")
            .arg("--version")
            .output()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let status = Command::new("sl")
            .current_dir(dir.path())
            .arg("init")
            .status()
            .unwrap();
        assert!(status.success());

        let repo = Repo::discover(dir.path()).unwrap();
        assert_eq!(repo.kind, RepoKind::Sl);
        {
            use std::io::Write as _;
            let mut config = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(repo.root.join(".sl/config"))
                .unwrap();
            writeln!(config, "[ui]\nusername = Leaf <leaf@example.com>").unwrap();
        }
        Some((dir, repo))
    }

    #[test]
    fn sl_discovery_uses_the_checkout_root_unless_git_is_closer() {
        let Some((dir, workspace)) = sl_test_repo() else {
            return;
        };
        let nested = dir.path().join("nested");
        let file = nested.join("file.txt");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(&file, "hello\n").unwrap();

        for start in [&nested, &file] {
            let found = Repo::discover(start).unwrap();
            assert_eq!(found.kind, RepoKind::Sl);
            assert_eq!(found.root, workspace.root);
        }

        let status = Command::new("git")
            .args(["init", "--quiet"])
            .arg(&nested)
            .status()
            .unwrap();
        assert!(status.success());
        let found = Repo::discover(&file).unwrap();
        assert_eq!(found.kind, RepoKind::Git);
        assert_eq!(found.root, nested.canonicalize().unwrap());
    }

    #[test]
    fn sl_repo_supports_working_range_branch_and_path_diffs() {
        let Some((_dir, repo)) = sl_test_repo() else {
            return;
        };
        std::fs::create_dir(repo.root.join("a")).unwrap();
        let tracked = repo.root.join("a/tracked.txt");
        std::fs::write(&tracked, "before\n").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "init"]).unwrap();
        repo.sl_text(&["bookmark", "--inactive", "main"]).unwrap();
        assert!(repo.branch().is_some());

        std::fs::write(&tracked, "after\n").unwrap();
        std::fs::write(repo.root.join("added.txt"), "hello\n").unwrap();
        std::fs::write(repo.root.join("a/new.txt"), "new\n").unwrap();

        let working = Diff::parse(repo.working_patch(&[]).unwrap());
        assert_eq!(working.files().len(), 3);

        for (path, expected) in [
            ("a", vec!["a/new.txt", "a/tracked.txt"]),
            ("a/tracked.txt", vec!["a/tracked.txt"]),
        ] {
            let filtered = Diff::parse(repo.working_patch(&[path.to_owned()]).unwrap());
            let mut paths: Vec<_> = filtered.files().iter().map(|file| file.path()).collect();
            paths.sort();
            assert_eq!(paths, expected);
        }

        assert!(repo.has_rev("."));
        assert!(!repo.has_rev("no-such-bookmark-xyz"));
        let current = Diff::parse(repo.range_patch(".", &[]).unwrap());
        assert_eq!(current.files().len(), 1);
        assert_eq!(current.files()[0].path(), "a/tracked.txt");

        let (branch_raw, base) = repo.branch_patch(None, &[]).unwrap();
        assert_eq!(base, "main");
        let branch = Diff::parse(branch_raw);
        assert_eq!(branch.files().len(), 3);

        assert!(matches!(
            repo.staged_patch(&[]),
            Err(DiffFailed::NoStaging("Sapling"))
        ));

        std::fs::write(repo.root.join("data.bin"), b"\0old").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "second"]).unwrap();
        std::fs::write(repo.root.join("data.bin"), b"\0new").unwrap();
        let binary = Diff::parse(repo.range_patch(".", &[]).unwrap());
        assert_eq!(binary.files().len(), 1);
        assert_eq!(binary.files()[0].path(), "data.bin");
        assert!(binary.files()[0].binary);
    }

    #[test]
    fn a_sapling_checkout_never_falls_back_to_an_enclosing_git_repository() {
        let dir = tempfile::tempdir().unwrap();
        let git_init = |path: &Path| {
            let status = Command::new("git")
                .args(["init", "--quiet"])
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git_init(dir.path());
        // Sapling can't read a checkout with an unknown requirement.
        let checkout = dir.path().join("checkout");
        std::fs::create_dir_all(checkout.join(".sl")).unwrap();
        std::fs::write(checkout.join(".sl/requires"), "leaf-test-unknown\n").unwrap();
        assert!(matches!(
            Repo::discover(&checkout),
            Err(DiffFailed::SlMissing | DiffFailed::Git { .. })
        ));

        git_init(&checkout);
        let found = Repo::discover(&checkout).unwrap();
        assert_eq!(found.kind, RepoKind::Git);
        assert_eq!(found.root, checkout.canonicalize().unwrap());
    }

    #[test]
    fn sl_deletions_outside_sl_stay_out_of_ranges_between_commits() {
        let Some((_dir, repo)) = sl_test_repo() else {
            return;
        };
        let kept = repo.root.join("kept.txt");
        std::fs::write(&kept, "kept\n").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "first"]).unwrap();
        std::fs::write(repo.root.join("second.txt"), "second\n").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "second"]).unwrap();
        std::fs::remove_file(&kept).unwrap();

        for spec in ["desc(first):desc(second)", "desc(first)::desc(second)"] {
            let range = Diff::parse(repo.range_patch(spec, &[]).unwrap());
            let paths: Vec<_> = range.files().iter().map(|file| file.path()).collect();
            assert_eq!(paths, ["second.txt"], "{spec}");
        }
    }

    #[test]
    fn sl_deletions_outside_sl_show_the_content_of_the_comparison_baseline() {
        let Some((_dir, repo)) = sl_test_repo() else {
            return;
        };
        let changed = repo.root.join("changed.txt");
        let later = repo.root.join("later.txt");
        std::fs::write(&changed, "old\n").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "first"]).unwrap();
        repo.sl_text(&["bookmark", "--inactive", "main"]).unwrap();
        std::fs::write(&changed, "new\n").unwrap();
        std::fs::write(&later, "later\n").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "second"]).unwrap();
        std::fs::remove_file(&changed).unwrap();
        std::fs::remove_file(&later).unwrap();

        let (branch, _) = repo.branch_patch(None, &[]).unwrap();
        for patch in [branch, repo.range_patch("main", &[]).unwrap()] {
            assert!(patch.contains("\n-old\n"), "{patch}");
            assert!(!patch.contains("-new"), "{patch}");
            assert!(!patch.contains("later.txt"), "{patch}");
        }
        let working = repo.working_patch(&[]).unwrap();
        assert!(working.contains("\n-new\n"), "{working}");
        assert!(working.contains("\n-later\n"), "{working}");
    }

    #[test]
    fn sl_reports_a_deleted_file_it_cannot_read() {
        let Some((_dir, repo)) = sl_test_repo() else {
            return;
        };
        std::fs::write(repo.root.join("tracked.txt"), "one\n").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "init"]).unwrap();
        let mut patch = String::new();
        assert!(matches!(
            repo.sl_deleted_file("no-such-rev", "tracked.txt", &mut patch),
            Err(DiffFailed::Git { .. })
        ));
        repo.sl_deleted_file(".", "absent.txt", &mut patch).unwrap();
        assert!(patch.is_empty());
    }

    #[test]
    fn sl_binary_files_change_identity_with_their_content() {
        let Some((_dir, repo)) = sl_test_repo() else {
            return;
        };
        let binary = repo.root.join("my data.bin");
        std::fs::write(&binary, b"\0old").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "init"]).unwrap();
        repo.sl_text(&["bookmark", "--inactive", "main"]).unwrap();
        let identities = || {
            [
                repo.working_patch(&[]).unwrap(),
                repo.range_patch(".", &[]).unwrap(),
                repo.branch_patch(None, &[]).unwrap().0,
            ]
            .map(|patch| Diff::parse(patch).files()[0].identity.clone())
        };
        std::fs::write(&binary, b"\0one").unwrap();
        let one = identities();
        assert_eq!(one, identities());
        std::fs::write(&binary, b"\0two").unwrap();
        for (before, after) in one.iter().zip(identities()) {
            assert_ne!(*before, after);
        }
    }

    #[test]
    fn sl_shows_untracked_files_before_the_first_commit() {
        let Some((_dir, repo)) = sl_test_repo() else {
            return;
        };
        std::fs::write(repo.root.join("new.txt"), "new\n").unwrap();
        let working = Diff::parse(repo.working_patch(&[]).unwrap());
        assert_eq!(working.files().len(), 1);
        assert_eq!(working.files()[0].path(), "new.txt");
    }

    #[test]
    fn sl_includes_files_deleted_outside_sl_in_working_and_range_diffs() {
        let Some((_dir, repo)) = sl_test_repo() else {
            return;
        };
        let tracked = repo.root.join("tracked.txt");
        std::fs::write(&tracked, "one\ntwo\n").unwrap();
        repo.sl_text(&["commit", "-A", "-m", "init"]).unwrap();
        repo.sl_text(&["bookmark", "--inactive", "main"]).unwrap();

        std::fs::remove_file(&tracked).unwrap();
        let working = Diff::parse(repo.working_patch(&[]).unwrap());
        assert_eq!(working.files().len(), 1);
        assert_eq!(working.files()[0].path(), "tracked.txt");
        assert_eq!(working.files()[0].removed, 2);
        assert_eq!(working.files()[0].note.as_deref(), Some("deleted"));

        let range = Diff::parse(repo.range_patch(".", &[]).unwrap());
        assert_eq!(range.files().len(), 1);
        assert_eq!(range.files()[0].path(), "tracked.txt");
        assert_eq!(range.files()[0].removed, 2);

        std::fs::write(repo.root.join("new.txt"), "new\n").unwrap();
        let range = Diff::parse(repo.range_patch(".", &[]).unwrap());
        assert_eq!(range.files().len(), 1);
        let working = Diff::parse(repo.working_patch(&[]).unwrap());
        assert_eq!(working.files().len(), 2);

        std::fs::write(repo.root.join("temp.txt"), "temp\n").unwrap();
        repo.sl_text(&["add", "temp.txt"]).unwrap();
        std::fs::remove_file(repo.root.join("temp.txt")).unwrap();
        let temp = Diff::parse(repo.working_patch(&["temp.txt".to_owned()]).unwrap());
        assert!(temp.files().is_empty());
    }

    #[test]
    fn jj_branch_diff_accepts_multiple_merge_bases() {
        let Some((_dir, repo)) = jj_test_repo("--no-colocate") else {
            return;
        };
        for side in ["left", "right"] {
            repo.jj_text(&["new", "root()", "-m", side]).unwrap();
            std::fs::write(repo.root.join(side), format!("{side}\n")).unwrap();
            repo.jj_text(&["bookmark", "create", side, "-r", "@"])
                .unwrap();
        }
        repo.jj_text(&["new", "left", "right", "-m", "base"])
            .unwrap();
        repo.jj_text(&["bookmark", "create", "base", "-r", "@"])
            .unwrap();
        repo.jj_text(&["new", "right", "left", "-m", "working"])
            .unwrap();
        std::fs::write(repo.root.join("working.txt"), "working\n").unwrap();

        let ancestors = repo
            .jj_text(&[
                "log",
                "--no-graph",
                "-r",
                "fork_point(base | @)",
                "-T",
                "commit_id ++ \"\\n\"",
            ])
            .unwrap();
        assert_eq!(ancestors.lines().count(), 2);

        let (patch, base) = repo.branch_patch(Some("base"), &[]).unwrap();
        assert_eq!(base, "base");
        let diff = Diff::parse(patch);
        let paths: Vec<_> = diff.files().iter().map(|file| file.path()).collect();
        assert!(paths == ["left", "working.txt"] || paths == ["right", "working.txt"]);
    }

    #[test]
    fn sl_filters_changes_since_another_commit_by_path() {
        let Some((_dir, repo)) = sl_test_repo() else {
            return;
        };
        for name in ["tracked.txt", "deleted.txt"] {
            std::fs::write(repo.root.join(name), "one\n").unwrap();
        }
        repo.sl_text(&["commit", "-A", "-m", "init"]).unwrap();
        repo.sl_text(&["bookmark", "--inactive", "main"]).unwrap();
        std::fs::write(repo.root.join("tracked.txt"), "two\n").unwrap();
        std::fs::remove_file(repo.root.join("deleted.txt")).unwrap();
        std::fs::create_dir(repo.root.join("sub")).unwrap();
        std::fs::write(repo.root.join("sub/new.txt"), "new\n").unwrap();

        for (path, expected) in [
            ("tracked.txt", "tracked.txt"),
            ("deleted.txt", "deleted.txt"),
            ("sub", "sub/new.txt"),
        ] {
            let (patch, _) = repo.branch_patch(None, &[path.to_owned()]).unwrap();
            let diff = Diff::parse(patch);
            let paths: Vec<_> = diff.files().iter().map(|file| file.path()).collect();
            assert_eq!(paths, [expected]);
        }
        let range = repo
            .range_patch("main", &["tracked.txt".to_owned()])
            .unwrap();
        assert_eq!(Diff::parse(range).files().len(), 1);
    }
}
