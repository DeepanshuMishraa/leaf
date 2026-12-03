//! The format a file is read in when `--type` names one, as in
//! `leaf --type md NOTES`. Without `--type`, `crate::load_file` picks the
//! reader from the file's extension. A file opened with a `Format` keeps it
//! when it reloads (`doc::Watch::read_as`).
//!
//! Only formats read from text can be named. PDF, EPUB, office files and
//! pictures are told apart by their extension inside their own readers, so
//! naming one gets a message to rename the file instead.

use std::path::Path;

use crate::doc::Doc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    Markdown,
    Rst,
    Html,
    /// Plain text shown as code, colored as `language` when there is one.
    Text {
        language: Option<String>,
    },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FormatFailed {
    #[error(
        "`--type {name}` isn't a format leaf reads. Name md, rst, html, txt or a language such as py or rs, as in `leaf --type md NOTES`."
    )]
    Unknown { name: String },
    #[error(
        "`--type {name}` doesn't work, because leaf tells {what} apart by their extension. Rename the file to end in .{name}, then open it. The file was not changed."
    )]
    ByExtension { name: String, what: &'static str },
}

impl Format {
    /// The format `name` stands for: an extension leaf reads, with or
    /// without its dot, or a language name.
    pub fn parse(name: &str) -> Result<Format, FormatFailed> {
        let name = name.trim_start_matches('.').to_ascii_lowercase();
        let as_file = Path::new("file").with_extension(&name);
        match name.as_str() {
            _ if crate::markdown::is_markdown(&as_file) => Ok(Format::Markdown),
            "rst" | "rest" => Ok(Format::Rst),
            "html" | "htm" | "xhtml" | "xht" => Ok(Format::Html),
            "txt" | "text" | "plain" => Ok(Format::Text { language: None }),
            "pdf" | "epub" => Err(FormatFailed::ByExtension {
                name,
                what: "PDF files and EPUB books",
            }),
            _ if crate::office::Kind::of(&as_file).is_some() => Err(FormatFailed::ByExtension {
                name,
                what: "Word documents, slide decks and spreadsheets",
            }),
            _ if crate::picture::is_picture(&as_file) => Err(FormatFailed::ByExtension {
                name,
                what: "pictures",
            }),
            _ if crate::model::recognizes(&as_file) => Err(FormatFailed::ByExtension {
                name,
                what: "3D models",
            }),
            _ if crate::syntax::knows(&name) => Ok(Format::Text {
                language: Some(name),
            }),
            _ => Err(FormatFailed::Unknown { name }),
        }
    }

    /// Reads the file at `path` in this format, whatever its name.
    pub fn open(&self, path: &Path) -> Result<Doc, String> {
        match self {
            Format::Markdown => crate::markdown::open(path).map_err(|e| e.to_string()),
            Format::Rst => crate::rst::open(path).map_err(|e| e.to_string()),
            Format::Html => crate::html::open(path).map_err(|e| e.to_string()),
            Format::Text { language } => {
                crate::text::open_as(path, language.as_deref()).map_err(|e| e.to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_with_or_without_a_dot_name_the_text_formats() {
        assert_eq!(Format::parse("md"), Ok(Format::Markdown));
        assert_eq!(Format::parse(".MD"), Ok(Format::Markdown));
        assert_eq!(Format::parse("markdown"), Ok(Format::Markdown));
        assert_eq!(Format::parse("mdx"), Ok(Format::Markdown));
        assert_eq!(Format::parse("rst"), Ok(Format::Rst));
        assert_eq!(Format::parse("htm"), Ok(Format::Html));
        assert_eq!(Format::parse("txt"), Ok(Format::Text { language: None }));
    }

    #[test]
    fn a_language_name_reads_the_file_as_code_in_that_language() {
        assert_eq!(
            Format::parse("py"),
            Ok(Format::Text {
                language: Some("py".into())
            })
        );
    }

    #[test]
    fn formats_told_apart_by_extension_ask_for_a_rename() {
        for name in ["pdf", "epub", "docx", "csv", "png"] {
            assert!(
                matches!(Format::parse(name), Err(FormatFailed::ByExtension { .. })),
                "{name}"
            );
        }
    }

    #[test]
    fn an_unknown_name_says_which_formats_to_use() {
        let failed = Format::parse("nope").unwrap_err();
        assert_eq!(
            failed,
            FormatFailed::Unknown {
                name: "nope".into()
            }
        );
        assert!(failed.to_string().contains("md, rst, html, txt"));
    }

    #[test]
    fn a_file_without_an_extension_reads_as_the_format_named() {
        let dir = std::env::temp_dir().join(format!("leaf-format-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("NOTES");
        std::fs::write(&path, "# Title\n\nSome **bold** text.\n").unwrap();

        let page = Format::Markdown.open(&path).unwrap().source.page(0);
        assert!(
            !page.starts_with("```"),
            "read as markdown, not code: {page}"
        );
        let page = crate::load_file(&path).unwrap().source.page(0);
        assert!(page.starts_with("```"), "without --type it is code: {page}");

        std::fs::remove_dir_all(dir).unwrap();
    }
}
