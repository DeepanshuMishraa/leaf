//! Any other text file: source code, config, logs, scripts. It is shown as
//! code, colored by the language its name points to (`syntax`), in pages of
//! `LINES` lines so a long log opens at once and each page is colored on its
//! own. A file that isn't text is refused, so leaf never shows binary noise.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::rc::Rc;

use flate2::Crc;
use image::RgbaImage;

use crate::doc::{Doc, Source};

/// Lines on a page.
const LINES: usize = 1000;
/// Bytes read to decide whether a file is text.
const SNIFF: usize = 8192;
const IN_MEMORY: u64 = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum TextFailed {
    #[error(
        "Could not read {path} because the operating system denied access ({cause}). Allow your terminal to read it in your system's privacy settings, then restart it."
    )]
    Blocked { path: String, cause: std::io::Error },
    #[error("Could not read {path} ({cause}). Check that the path is right and the file exists.")]
    Read { path: String, cause: std::io::Error },
    #[error(
        "Can't open {path}: it's a binary file, not text. leaf reads text files, PDF files (.pdf), EPUB books (.epub), markdown (.md), HTML pages (.html), Word documents (.docx), slide decks (.pptx), spreadsheets (.xlsx, .csv), pictures and web pages (http:// or https:// URLs). The file was not changed."
    )]
    Binary { path: String },
}

/// Whether `bytes`, the start of a file, look like text: no NUL bytes, and
/// UTF-8 apart from a character cut off at the end.
fn is_text(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(SNIFF)];
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none() && head.len() == SNIFF,
    }
}

/// Check the start before reading or indexing the rest of a large file.
fn read_head(file: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::with_capacity(SNIFF);
    file.take(SNIFF as u64).read_to_end(&mut bytes)?;
    Ok(is_text(&bytes).then_some(bytes))
}

fn read_text(mut file: impl Read) -> io::Result<Option<Vec<u8>>> {
    let Some(mut bytes) = read_head(&mut file)? else {
        return Ok(None);
    };
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// The fence language for a file, from its extension or its whole name.
/// `None` leaves the language to be guessed from the code.
fn language(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let by_name = match name.as_str() {
        "makefile" | "gnumakefile" => Some("makefile"),
        "dockerfile" | "containerfile" => Some("dockerfile"),
        "cmakelists.txt" => Some("cmake"),
        "gemfile" | "rakefile" | "podfile" | "vagrantfile" | "brewfile" => Some("ruby"),
        ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zprofile" | ".zshenv" => {
            Some("bash")
        }
        "cargo.lock" | "pipfile" => Some("toml"),
        _ => None,
    };
    if let Some(lang) = by_name {
        return Some(lang.to_owned());
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    crate::syntax::knows(&ext).then_some(ext)
}

/// A fence of backticks longer than any run of them in `text`, so the text
/// can't close it early.
fn fence(text: &str) -> String {
    if !text.contains('`') {
        return "```".to_owned();
    }
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

enum Text {
    Pages(Vec<Rc<str>>),
    Indexed {
        file: File,
        index: PageIndex,
        lang: Option<String>,
    },
}

impl Text {
    fn read(mut file: File, lang: Option<&str>) -> io::Result<Option<Self>> {
        if let Ok(meta) = file.metadata()
            && meta.is_file()
            && meta.len() > IN_MEMORY
            && file.stream_position().is_ok()
        {
            let Some(head) = read_head(&mut file)? else {
                return Ok(None);
            };
            let index = PageIndex::read(head.as_slice().chain(&file).take(meta.len()))?;
            return Ok(Some(Self::Indexed {
                file,
                index,
                lang: lang.map(str::to_owned),
            }));
        }
        Ok(
            read_text(file)?
                .map(|bytes| Self::Pages(pages(&String::from_utf8_lossy(&bytes), lang))),
        )
    }

    fn len(&self) -> usize {
        match self {
            Self::Pages(pages) => pages.len(),
            Self::Indexed { index, .. } => index.checksums.len(),
        }
    }
}

struct PageIndex {
    offsets: Vec<u64>,
    checksums: Vec<u32>,
    stale: Cell<bool>,
}

impl PageIndex {
    /// Each page starts just after a whole line. The last offset is the end of the file.
    fn read(mut reader: impl Read) -> io::Result<Self> {
        let mut offsets = vec![0];
        let mut checksums = Vec::new();
        let mut crc = Crc::new();
        let mut buffer = vec![0; 256 * 1024];
        let mut total = 0;
        let mut lines = 0;
        loop {
            let n = match reader.read(&mut buffer) {
                Ok(0) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            let mut start = 0;
            for at in memchr::memchr_iter(b'\n', &buffer[..n]) {
                lines += 1;
                if lines == LINES {
                    crc.update(&buffer[start..=at]);
                    checksums.push(crc.sum());
                    crc.reset();
                    start = at + 1;
                    offsets.push(total + start as u64);
                    lines = 0;
                }
            }
            crc.update(&buffer[start..n]);
            total += n as u64;
        }
        if total == 0 || offsets.last() != Some(&total) {
            offsets.push(total);
            checksums.push(crc.sum());
        }
        Ok(Self {
            offsets,
            checksums,
            stale: Cell::new(false),
        })
    }

    fn page(&self, mut file: &File, page: usize) -> io::Result<Vec<u8>> {
        let start = self.offsets[page];
        let len = self.offsets[page + 1] - start;
        let mut bytes = vec![0; len as usize];
        file.seek(SeekFrom::Start(start))
            .and_then(|_| file.read_exact(&mut bytes))
            .inspect_err(|_| self.stale.set(true))?;
        let mut crc = Crc::new();
        crc.update(&bytes);
        if crc.sum() != self.checksums[page] {
            self.stale.set(true);
            return Err(io::Error::other("the file changed"));
        }
        Ok(bytes)
    }
}

impl Source for Text {
    fn page(&self, page: usize) -> Rc<str> {
        if page >= self.len() {
            return "".into();
        }
        match self {
            Self::Pages(pages) => pages[page].clone(),
            Self::Indexed { file, index, lang } => match index.page(file, page) {
                Ok(bytes) => code_page(&String::from_utf8_lossy(&bytes), page, lang.as_deref()),
                Err(error) => format!("Page {} could not be read ({error}).", page + 1).into(),
            },
        }
    }

    fn may_contain(&self, page: usize, query: &crate::find::Query) -> bool {
        match self {
            Self::Pages(pages) => pages
                .get(page)
                .is_none_or(|p| query.may_match(p.as_bytes())),
            Self::Indexed { file, index, .. } if page < self.len() => index
                .page(file, page)
                .map_or(true, |bytes| query.may_match(&bytes)),
            _ => true,
        }
    }

    fn stale(&self) -> bool {
        matches!(self, Self::Indexed { index, .. } if index.stale.get())
    }

    fn image_size(&self, _id: &str) -> Option<(u32, u32)> {
        None
    }
    fn decode(&self, _id: &str, _width: u32) -> Option<RgbaImage> {
        None
    }
}

/// The pages of `text`, each a code block in `lang`.
fn pages(text: &str, lang: Option<&str>) -> Vec<Rc<str>> {
    let mut pages = Vec::new();
    let mut start = 0;
    for end in memchr::memchr_iter(b'\n', text.as_bytes())
        .skip(LINES - 1)
        .step_by(LINES)
    {
        pages.push(code_page(&text[start..=end], pages.len(), lang));
        start = end + 1;
    }
    if start < text.len() || pages.is_empty() {
        pages.push(code_page(&text[start..], pages.len(), lang));
    }
    pages
}

fn code_page(text: &str, page: usize, lang: Option<&str>) -> Rc<str> {
    let normalized;
    let text = if text.contains('\r') {
        normalized = text.replace("\r\n", "\n");
        &normalized
    } else {
        text
    };
    let code = text.strip_suffix('\n').unwrap_or(text);
    let fence = fence(code);
    let line = page * LINES + 1;
    let space = if lang.is_some() { " " } else { "" };
    let lang = lang.unwrap_or_default();
    format!("{fence}{lang}{space}line={line}\n{code}\n{fence}\n").into()
}

pub fn open(path: &Path) -> Result<Doc, TextFailed> {
    open_as(path, language(path).as_deref())
}

/// `open`, coloring the code as `language` rather than the language the
/// file's name points to.
pub fn open_as(path: &Path, language: Option<&str>) -> Result<Doc, TextFailed> {
    let shown = || path.display().to_string();
    let text = File::open(path)
        .and_then(|file| Text::read(file, language))
        .map_err(|cause| {
            if cause.kind() == std::io::ErrorKind::PermissionDenied {
                TextFailed::Blocked {
                    path: shown(),
                    cause,
                }
            } else {
                TextFailed::Read {
                    path: shown(),
                    cause,
                }
            }
        })?;
    let Some(text) = text else {
        return Err(TextFailed::Binary { path: shown() });
    };
    let title = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Doc {
        title,
        page_count: (text.len() > 1).then_some(text.len()),
        bookmarks: Vec::new(),
        source: Box::new(text),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nul_bytes_and_broken_utf8_mean_binary() {
        assert!(is_text(b"fn main() {}\n"));
        assert!(is_text("héllo".as_bytes()));
        assert!(!is_text(b"\x7fELF\x02\x01\x00\x00"));
        assert!(!is_text(b"\xff\xfe\xfd text"));
    }

    #[test]
    fn a_character_cut_at_the_sniff_limit_is_still_text() {
        let mut bytes = vec![b'a'; SNIFF - 1];
        bytes.extend_from_slice("é".as_bytes());
        assert!(is_text(&bytes));
    }

    #[test]
    fn a_binary_file_is_refused_after_reading_only_its_start() {
        struct Endless;
        impl std::io::Read for Endless {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                panic!("read past the sniffed start of a binary file");
            }
        }
        let start = std::io::Cursor::new(vec![0u8; SNIFF]);
        assert!(
            read_text(std::io::Read::chain(start, Endless))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_text_file_is_read_past_its_start() {
        let text = "a".repeat(SNIFF * 2);
        let bytes = read_text(text.as_bytes()).unwrap();
        assert_eq!(bytes.as_deref(), Some(text.as_bytes()));
    }

    #[test]
    fn indexed_files_match_in_memory_pages_across_buffer_and_line_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.rs");
        let mut bytes = "fn café() {}\r\n".repeat(LINES - 1).into_bytes();
        bytes.extend(std::iter::repeat_n(b'x', IN_MEMORY as usize));
        bytes.extend_from_slice(b"```\r\n\tlet name = 1;\r\n\xff\n");
        bytes.extend_from_slice("last\n".repeat(LINES - 2).as_bytes());
        std::fs::write(&path, &bytes).unwrap();
        let expected = pages(&String::from_utf8_lossy(&bytes), Some("rs"));
        let doc = open(&path).unwrap();
        assert_eq!(doc.page_count, Some(2));
        assert!(doc.source.page(2).is_empty());
        for index in [1, 0, 1] {
            assert_eq!(doc.source.page(index), expected[index]);
        }
        assert!(
            doc.source
                .page(0)
                .starts_with("````rs line=1\nfn café() {}\n")
        );
        assert!(
            doc.source
                .page(1)
                .starts_with("```rs line=1001\n\tlet name = 1;\n�\n")
        );
    }

    #[test]
    fn the_page_index_has_one_end_offset_even_at_a_full_page() {
        for (input, expected) in [
            (String::new(), vec![0, 0]),
            ("\n".repeat(LINES), vec![0, LINES as u64]),
            (
                "\n".repeat(LINES) + "z",
                vec![0, LINES as u64, LINES as u64 + 1],
            ),
            (
                "\n".repeat(LINES + 1),
                vec![0, LINES as u64, LINES as u64 + 1],
            ),
        ] {
            let index = PageIndex::read(input.as_bytes()).unwrap();
            assert_eq!(index.offsets, expected);
            assert_eq!(index.checksums.len() + 1, index.offsets.len());
        }
    }

    #[test]
    fn an_indexed_page_rejects_a_same_length_rewrite_even_with_the_old_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.log");
        let first = ("x".repeat(1100) + "\n").repeat(LINES);
        std::fs::write(&path, format!("{first}old\n")).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let doc = open(&path).unwrap();
        std::fs::write(&path, format!("{first}new\n")).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(!doc.source.stale());
        assert!(!doc.source.page(1).contains("new"));
        assert!(doc.source.stale());
        assert!(open(&path).unwrap().source.page(1).contains("new"));
    }

    #[test]
    fn an_indexed_file_keeps_its_open_handle_when_a_save_replaces_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.log");
        let text = ("x".repeat(1200) + "\n").repeat(LINES) + "end";
        std::fs::write(&path, text).unwrap();
        let doc = open(&path).unwrap();
        std::fs::rename(&path, dir.path().join("previous.log")).unwrap();
        std::fs::write(&path, "new").unwrap();
        assert_eq!(&*doc.source.page(1), "```line=1001\nend\n```\n");
        assert_eq!(
            &*open(&path).unwrap().source.page(0),
            "```line=1\nnew\n```\n"
        );
    }

    #[test]
    fn the_language_comes_from_the_extension_or_the_whole_name() {
        assert_eq!(language(Path::new("a/b.py")).as_deref(), Some("py"));
        assert_eq!(language(Path::new("run.BAT")).as_deref(), Some("bat"));
        assert_eq!(
            language(Path::new("x/Makefile")).as_deref(),
            Some("makefile")
        );
        assert_eq!(
            language(Path::new("Dockerfile")).as_deref(),
            Some("dockerfile")
        );
        assert_eq!(language(Path::new("notes.unknownext")), None);
        assert_eq!(language(Path::new("LICENSE")), None);
    }

    #[test]
    fn backticks_in_the_text_get_a_longer_fence() {
        assert_eq!(fence("plain"), "```");
        assert_eq!(fence("a ```b``` c"), "````");
    }

    #[test]
    fn long_files_split_into_pages_of_whole_lines() {
        let text: String = (0..LINES + 5).map(|i| format!("line {i}\n")).collect();
        let pages = pages(&text, Some("rust"));
        assert_eq!(pages.len(), 2);
        assert!(pages[0].starts_with("```rust line=1\nline 0\n"));
        assert!(pages[0].ends_with(&format!("line {}\n```\n", LINES - 1)));
        assert!(pages[1].starts_with(&format!("```rust line={}\nline {LINES}\n", LINES + 1)));
        assert!(super::pages("x", None)[0].starts_with("```line=1\n"));
    }

    #[test]
    fn opening_a_script_shows_it_as_code_and_binary_files_are_refused() {
        let dir = std::env::temp_dir().join(format!("leaf-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("go.bat");
        std::fs::write(&script, "@echo off\r\necho hi\r\n").unwrap();
        let doc = open(&script).unwrap();
        assert_eq!(doc.title, "go.bat");
        assert_eq!(
            &*doc.source.page(0),
            "```bat line=1\n@echo off\necho hi\n```\n"
        );

        let blob = dir.join("blob.bin");
        std::fs::write(&blob, [0u8, 1, 2, 3]).unwrap();
        assert!(matches!(open(&blob), Err(TextFailed::Binary { .. })));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
