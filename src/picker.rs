//! `leaf open` with nothing named: browse for a document, the way Rex's
//! Go to Directory does. The field holds a path; what follows its last `/`
//! narrows that folder's folders and documents. Enter or tab on a folder goes
//! into it; enter on a document opens it. Documents read lately come first
//! while the field is untouched. A link typed out opens as it is.

use std::io;
use std::path::{Path, PathBuf};

use crossterm::event::{self, Event, KeyEventKind};

use std::collections::HashMap;

use crate::look::Look;
use crate::news::News;
use crate::popover::{self, Edit};
use crate::textbox::TextBox;
use crate::{Feature, builtin, doc, home};

const READABLE: [&str; 2] = ["pdf", "epub"];
/// Most recent documents listed.
const RECENT: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Folder(PathBuf),
    Document(PathBuf),
    /// Read before: a path or a link, and how far in.
    Recent {
        target: String,
        percent: usize,
    },
    Link(String),
}

pub fn available(state: &crate::extstore::State) -> bool {
    builtin::ALL
        .iter()
        .any(|&f| f.opens_files() && state.enabled(f))
}

fn readable(path: &Path, owner: Feature) -> bool {
    owner != Feature::Reader
        || path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| READABLE.iter().any(|r| e.eq_ignore_ascii_case(r)))
        || crate::markdown::is_markdown(path)
        || crate::html::is_html(path)
}

pub fn is_link(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || crate::docs::recent_url(text).is_some()
}

pub fn tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&home) => {
            format!("~{}", &path[home.len()..])
        }
        _ => path.to_owned(),
    }
}

pub(crate) fn expand(typed: &str) -> PathBuf {
    match typed.strip_prefix('~') {
        Some(rest) => PathBuf::from(format!(
            "{}{rest}",
            std::env::var("HOME").unwrap_or_default()
        )),
        None => PathBuf::from(typed),
    }
}

/// The folder a field names, and the text narrowing it.
pub fn split(typed: &str) -> (PathBuf, String) {
    match typed.rfind('/') {
        Some(at) => (expand(&typed[..=at]), typed[at + 1..].to_owned()),
        None => (PathBuf::from("."), typed.to_owned()),
    }
}

/// How well `name` answers `filter`: a start beats a middle beats letters in order.
fn score(name: &str, filter: &str) -> Option<u8> {
    if filter.is_empty() {
        return Some(0);
    }
    let (name, filter) = (name.to_lowercase(), filter.to_lowercase());
    if name.starts_with(&filter) {
        Some(0)
    } else if name.contains(&filter) {
        Some(1)
    } else {
        let mut letters = name.chars();
        filter.chars().all(|c| letters.any(|l| l == c)).then_some(2)
    }
}

/// The folders, then the documents, in `dir` that answer `filter`; hidden ones only when asked for.
pub fn children(dir: &Path, filter: &str) -> Vec<Entry> {
    children_for(dir, filter, |path, _| builtin::file(path), Feature::enabled)
}

fn children_for(
    dir: &Path,
    filter: &str,
    mut owner: impl FnMut(&Path, &std::fs::Metadata) -> Feature,
    enabled: impl Fn(Feature) -> bool,
) -> Vec<Entry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(bool, u8, String, Entry)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && !filter.starts_with('.') {
                return None;
            }
            let rank = score(&name, filter)?;
            let path = entry.path();
            // Follows links, so a linked folder is a folder.
            let meta = path.metadata().ok()?;
            let folder = meta.is_dir();
            if !folder {
                let feature = owner(&path, &meta);
                if !enabled(feature) || !readable(&path, feature) {
                    return None;
                }
            }
            let entry = if folder {
                Entry::Folder(path)
            } else {
                Entry::Document(path)
            };
            Some((!folder, rank, name.to_lowercase(), entry))
        })
        .collect();
    found.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    found.into_iter().map(|(_, _, _, entry)| entry).collect()
}

#[derive(Default)]
struct FileOwners {
    dir: PathBuf,
    files: HashMap<PathBuf, (doc::Stamp, Feature)>,
}

impl FileOwners {
    fn owner(&mut self, path: &Path, meta: &std::fs::Metadata) -> Feature {
        let Some(stamp) = doc::Stamp::from_metadata(meta) else {
            return builtin::file(path);
        };
        if let Some(&(old, feature)) = self.files.get(path)
            && old == stamp
        {
            return feature;
        }
        let feature = builtin::file(path);
        self.files.insert(path.into(), (stamp, feature));
        feature
    }
}

struct Picker {
    start: String,
    typed: TextBox,
    selected: usize,
    recent: Vec<(String, usize)>,
    owners: FileOwners,
}

impl Picker {
    /// Recent documents while the field is as it started, then what's in the folder.
    fn entries(&mut self) -> Vec<(String, Vec<Entry>)> {
        self.entries_for(Feature::enabled)
    }

    fn entries_for(&mut self, enabled: impl Fn(Feature) -> bool) -> Vec<(String, Vec<Entry>)> {
        let field = self.typed.text();
        if is_link(&field) {
            if !enabled(builtin::target(field.trim())) {
                return Vec::new();
            }
            return vec![(String::new(), vec![Entry::Link(field.trim().to_owned())])];
        }
        let (dir, filter) = split(&field);
        if self.owners.dir != dir {
            self.owners.files.clear();
            self.owners.dir.clone_from(&dir);
        }
        let mut out = Vec::new();
        // Recent documents while the field is in the folder it started in,
        // narrowed by what's typed after it.
        if let Some(typed) = field
            .strip_prefix(&self.start)
            .filter(|typed| !typed.contains('/'))
        {
            let mut recent: Vec<(u8, Entry)> = self
                .recent
                .iter()
                .filter_map(|(target, percent)| {
                    let name = target.rsplit('/').next().unwrap_or(target);
                    let rank = score(name, typed)?;
                    let owner = if is_link(target) {
                        builtin::target(target)
                    } else {
                        let path = Path::new(target);
                        let meta = path.metadata().ok().filter(|m| m.is_file())?;
                        self.owners.owner(path, &meta)
                    };
                    if !enabled(owner) {
                        return None;
                    }
                    let entry = Entry::Recent {
                        target: target.clone(),
                        percent: *percent,
                    };
                    Some((rank, entry))
                })
                .collect();
            recent.sort_by_key(|(rank, _)| *rank);
            let recent: Vec<Entry> = recent.into_iter().map(|(_, e)| e).take(RECENT).collect();
            if !recent.is_empty() {
                out.push(("Recent".to_owned(), recent));
            }
        }
        let files = children_for(
            &dir,
            &filter,
            |path, meta| self.owners.owner(path, meta),
            enabled,
        );
        out.push(("In this folder".to_owned(), files));
        out
    }

    /// Enter: a document to read, or `None` after going into a folder.
    fn choose(&mut self, entry: Option<Entry>) -> Option<String> {
        match entry {
            Some(Entry::Folder(path)) => {
                self.typed = format!("{}/", path.display()).as_str().into();
                self.selected = 0;
                None
            }
            Some(Entry::Document(path)) => Some(path.display().to_string()),
            Some(Entry::Recent { target, .. }) => Some(target),
            Some(Entry::Link(url)) => Some(url),
            None => {
                let path = expand(self.typed.text().trim());
                path.is_file().then(|| path.display().to_string())
            }
        }
    }
}

/// Shows the home screen until a document is chosen, or `None` when it's closed.
pub fn pick(
    root: &Path,
    recent: Vec<(String, usize)>,
    usage: HashMap<String, u64>,
) -> io::Result<Option<String>> {
    let start = format!("{}/", root.display().to_string().trim_end_matches('/'));
    let mut picker = Picker {
        typed: start.as_str().into(),
        start,
        selected: 0,
        recent,
        owners: FileOwners::default(),
    };
    let mut terminal = ratatui::init();
    let _ = crossterm::execute!(io::stdout(), crate::windowtitle::window_title("leaf"));
    // Asked once the terminal is raw.
    let mut look = Look::detect();
    let name = home::first_name();
    let mut news = News::unseen(look.store().as_deref());
    let result = (|| loop {
        let entries = picker.entries();
        let rows: usize = entries.iter().map(|(_, list)| list.len()).sum();
        picker.selected = picker.selected.min(rows.saturating_sub(1));
        let ink = look.ink();
        terminal.draw(|f| {
            home::draw(
                f,
                &home::View {
                    name: &name,
                    usage: &usage,
                    typed: &picker.typed,
                    here: root,
                    entries: &entries,
                    selected: picker.selected,
                },
            );
            if let Some(news) = &mut news {
                news.draw(f, ink);
            }
        })?;
        // Wakes to follow the theme and the UI setting.
        if !event::poll(look.due())? {
            look.refresh(true);
            continue;
        }
        let key = match event::read()? {
            Event::Key(key) if News::key(&mut news, key) => continue,
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            _ => continue,
        };
        let picked = entries
            .iter()
            .flat_map(|(_, list)| list)
            .nth(picker.selected)
            .cloned();
        match popover::edit(
            key.code,
            key.modifiers,
            &mut picker.typed,
            &mut picker.selected,
            rows,
        ) {
            Edit::Quit => return Ok(None),
            Edit::Choose => {
                if let Some(target) = picker.choose(picked) {
                    return Ok(Some(target));
                }
            }
            Edit::Complete => {
                if let Some(Entry::Folder(_)) = picked {
                    picker.choose(picked);
                }
            }
            Edit::Typed | Edit::Moved | Edit::Nothing => {}
        }
    })();
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leaf-picker-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("books")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("notes.md"), "# A").unwrap();
        std::fs::write(dir.join("bookmarks.pdf"), "").unwrap();
        std::fs::write(dir.join("build.rs"), "").unwrap();
        dir
    }

    fn names(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                Entry::Folder(p) | Entry::Document(p) => {
                    p.file_name().unwrap().to_string_lossy().into_owned()
                }
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn folders_come_first_then_documents_and_the_rest_is_left_out() {
        let dir = tree("children");
        assert_eq!(
            names(&children(&dir, "")),
            ["books", "bookmarks.pdf", "notes.md"]
        );
        assert_eq!(names(&children(&dir, "boo")), ["books", "bookmarks.pdf"]);
        assert_eq!(names(&children(&dir, "nts")), ["notes.md"]);
        assert_eq!(names(&children(&dir, ".g")), [".git"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sqlite_only_lists_a_misnamed_database_until_its_header_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        let start = format!("{}/", dir.path().display());
        let mut picker = Picker {
            typed: start.as_str().into(),
            start,
            selected: 0,
            recent: vec![(path.display().to_string(), 50)],
            owners: FileOwners::default(),
        };
        let sqlite_only = |feature| feature == Feature::Sqlite;
        std::fs::write(&path, b"SQLite format 3\0").unwrap();
        let entries = picker.entries_for(sqlite_only);
        assert_eq!(names(&entries[1].1), ["book.pdf"]);
        assert_eq!(picker.entries_for(sqlite_only), entries);
        assert_eq!(picker.owners.files.len(), 1);
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        let chosen = picker.choose(entries[1].1.first().cloned()).unwrap();
        assert_eq!(builtin::target(&chosen), Feature::Reader);
        assert_eq!(
            picker.entries_for(sqlite_only),
            [("In this folder".into(), vec![])]
        );
    }

    #[test]
    fn enter_goes_into_folders_and_opens_documents() {
        let dir = tree("enter");
        let start = format!("{}/", dir.display());
        let mut picker = Picker {
            typed: start.as_str().into(),
            start,
            selected: 0,
            owners: FileOwners::default(),
            recent: vec![
                (dir.join("notes.md").display().to_string(), 40),
                ("/gone.pdf".into(), 3),
            ],
        };
        let entries = picker.entries();
        assert_eq!(entries[0].0, "Recent");
        assert_eq!(
            entries[0].1.len(),
            1,
            "a recent file that's gone is left out"
        );
        assert_eq!(picker.choose(Some(Entry::Folder(dir.join("books")))), None);
        assert_eq!(
            picker.typed.text(),
            format!("{}/", dir.join("books").display())
        );
        assert_eq!(
            picker.entries().len(),
            1,
            "recent only shows where it started"
        );
        picker.typed = "https://example.com/post".into();
        let entries = picker.entries();
        assert_eq!(
            picker.choose(entries[0].1.first().cloned()).as_deref(),
            Some("https://example.com/post")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_field_splits_into_a_folder_and_a_filter() {
        assert_eq!(split("/a/b/c"), (PathBuf::from("/a/b/"), "c".to_owned()));
        assert_eq!(split("/a/"), (PathBuf::from("/a/"), String::new()));
    }
}
