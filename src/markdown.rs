//! Markdown files and links, read as written. Images beside the file (or
//! relative to the link) show inline, along with Mermaid diagrams and TeX math.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

use base64::Engine;
use image::RgbaImage;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use regex::Regex;
use url::Url;

use crate::doc::{Doc, Source};
use crate::math::{self, Formula};
use crate::mermaid::{self, Diagram};
use crate::mono::Rgb;
use crate::render;

#[derive(Debug, thiserror::Error)]
pub enum MarkdownFailed {
    #[error(
        "macOS blocked access to {path} ({cause}). Allow your terminal in System Settings → Privacy & Security → Files & Folders, then restart it."
    )]
    Blocked { path: String, cause: std::io::Error },
    #[error("Could not read {path} ({cause}). Check that the path is right and the file exists.")]
    Read { path: String, cause: std::io::Error },
}

/// YAML (`---`) or TOML (`+++`) front matter: settings for site generators, not text to read.
static FRONT_MATTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:---\r?\n(?s:.*?)\r?\n(?:---|\.\.\.)|\+\+\+\r?\n(?s:.*?)\r?\n\+\+\+)[ \t]*(?:\r?\n|\z)").expect("pattern is valid")
});
static IMG_SRC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(<img\b[^>]*?\bsrc\s*=\s*)(["'])([^"']*)(["'])"#).expect("pattern is valid")
});

/// Where a document's relative image paths start from.
#[derive(Clone, Copy)]
enum Base<'a> {
    Dir(&'a Path),
    Url(&'a Url),
}

/// Whether `href` is relative to the document rather than a full address.
fn is_relative(href: &str) -> bool {
    !href.is_empty()
        && !href.contains("://")
        && !href.starts_with("data:")
        && !href.starts_with("mailto:")
        && !href.starts_with('#')
}

/// Where an embedded image's bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Image {
    /// A file beside the document.
    File(PathBuf),
    /// Bytes carried in the document itself, as a `data:` URI.
    Inline(Vec<u8>),
}

/// The bytes of a `data:image/…` URI, base64 or percent-encoded.
fn data_uri(href: &str) -> Option<Vec<u8>> {
    let rest = href.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let meta = meta.to_ascii_lowercase();
    if !meta.starts_with("image/") {
        return None;
    }
    if meta.ends_with(";base64") {
        let compact;
        let data = if data.contains(char::is_whitespace) {
            compact = data
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>();
            &compact
        } else {
            data
        };
        base64::engine::general_purpose::STANDARD.decode(data).ok()
    } else {
        Some(crate::article::percent_decode(data).into_bytes())
    }
}

/// Points relative images where the viewer finds them: files beside a local
/// document and `data:` images become embedded ids the source decodes, and
/// paths in a linked document become full URLs. Returns the markdown and each
/// id's image.
fn localize<'a>(markdown: &'a str, base: Base) -> (Cow<'a, str>, Vec<Image>) {
    if !markdown.contains("![") && !markdown.contains('<') {
        return (Cow::Borrowed(markdown), Vec::new());
    }
    let mut images: Vec<Image> = Vec::new();
    let mut id = |href: &str| {
        let image = match (data_uri(href), base) {
            (Some(bytes), _) => Image::Inline(bytes),
            (None, _) if !is_relative(href) => return None,
            (None, Base::Dir(dir)) => {
                let path = href
                    .split(['?', '#'])
                    .next()
                    .unwrap_or(href)
                    .replace("%20", " ");
                Image::File(dir.join(path))
            }
            (None, Base::Url(url)) => {
                return Some(
                    url.join(href)
                        .map(String::from)
                        .unwrap_or_else(|_| href.to_owned()),
                );
            }
        };
        images.push(image);
        Some(Doc::image_href(&(images.len() - 1).to_string()))
    };
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    for (event, range) in Parser::new_ext(markdown, render::MARKDOWN).into_offset_iter() {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => {
                if let Some(src) = id(&dest_url) {
                    edits.push((range, format!("![]({src})")));
                }
            }
            Event::Html(html) | Event::InlineHtml(html) if IMG_SRC.is_match(&html) => {
                let replaced = IMG_SRC.replace_all(&html, |c: &regex::Captures| {
                    let src = id(&c[3]).unwrap_or_else(|| c[3].to_owned());
                    format!("{}{}{src}{}", &c[1], &c[2], &c[4])
                });
                edits.push((range, replaced.into_owned()));
            }
            _ => {}
        }
    }
    (splice(markdown, edits), images)
}

/// The id of the `index`th diagram in a document.
const DIAGRAM: &str = "mermaid-";

thread_local! {
    /// Diagrams drawn for the last document, by source, so a reload only starts
    /// the JavaScript runtime for diagrams that changed.
    static DRAWN: RefCell<HashMap<String, Option<Diagram>>> = RefCell::default();
}

fn cached(
    sources: &[String],
    draw: impl FnOnce(&[String]) -> Vec<Option<Diagram>>,
) -> Vec<Option<Diagram>> {
    DRAWN.with_borrow_mut(|drawn| {
        let mut missing: Vec<String> = Vec::new();
        for source in sources {
            if !drawn.contains_key(source) && !missing.contains(source) {
                missing.push(source.clone());
            }
        }
        if !missing.is_empty() {
            let fresh = draw(&missing);
            drawn.extend(missing.into_iter().zip(fresh));
        }
        let found = sources
            .iter()
            .map(|source| drawn.get(source).cloned().flatten())
            .collect();
        drawn.retain(|source, _| sources.contains(source));
        found
    })
}

/// Replaces each ```mermaid block that can be drawn with a figure of the
/// drawing. Returns the markdown and the diagrams, by index.
fn diagrams(
    markdown: &str,
    draw: impl FnOnce(&[String]) -> Vec<Option<Diagram>>,
) -> (Cow<'_, str>, Vec<Diagram>) {
    if !markdown.contains("```") && !markdown.contains("~~~") {
        return (Cow::Borrowed(markdown), Vec::new());
    }
    let mut blocks: Vec<(Range<usize>, String)> = Vec::new();
    let mut open: Option<(Range<usize>, String)> = None;
    for (event, range) in Parser::new_ext(markdown, render::MARKDOWN).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info)))
                if info.split_whitespace().next() == Some("mermaid") =>
            {
                open = Some((range, String::new()))
            }
            Event::Text(text) => {
                if let Some((_, source)) = &mut open {
                    source.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => blocks.extend(open.take()),
            _ => {}
        }
    }
    if blocks.is_empty() {
        return (Cow::Borrowed(markdown), Vec::new());
    }
    let drawn = draw(
        &blocks
            .iter()
            .map(|(_, source)| source.clone())
            .collect::<Vec<_>>(),
    );
    let mut found = Vec::new();
    let mut edits = Vec::new();
    for ((range, _), diagram) in blocks.into_iter().zip(drawn) {
        let Some(diagram) = diagram else { continue };
        // A paragraph of its own, so it's a figure and not part of the text before or after.
        edits.push((
            range,
            format!(
                "\n![]({})\n",
                Doc::image_href(&format!("{DIAGRAM}{}", found.len()))
            ),
        ));
        found.push(diagram);
    }
    (splice(markdown, edits), found)
}

/// `markdown` with each range replaced by its text.
fn splice(markdown: &str, edits: Vec<(Range<usize>, String)>) -> Cow<'_, str> {
    if edits.is_empty() {
        return Cow::Borrowed(markdown);
    }
    let mut out = String::with_capacity(markdown.len());
    let mut at = 0;
    for (range, text) in edits {
        // Each image and HTML piece is its own span; none sits inside another.
        if range.start < at {
            continue;
        }
        out.push_str(&markdown[at..range.start]);
        out.push_str(&text);
        at = range.end;
    }
    out.push_str(&markdown[at..]);
    Cow::Owned(out)
}

struct MarkdownSource {
    text: Rc<str>,
    images: Vec<Image>,
    diagrams: Vec<Diagram>,
    formulas: RefCell<HashMap<String, Option<Formula>>>,
    /// Pixel sizes read from file headers, asked for on every layout.
    sizes: RefCell<HashMap<usize, Option<(u32, u32)>>>,
}

impl MarkdownSource {
    fn image(&self, id: &str) -> Option<(usize, &Image)> {
        let index: usize = id.parse().ok()?;
        Some((index, self.images.get(index)?))
    }

    fn diagram(&self, id: &str) -> Option<&Diagram> {
        self.diagrams
            .get(id.strip_prefix(DIAGRAM)?.parse::<usize>().ok()?)
    }

    fn with_formula<T>(&self, id: &str, f: impl FnOnce(&Formula) -> T) -> Option<T> {
        let (tex, display) = math::source(id)?;
        let mut formulas = self.formulas.borrow_mut();
        if !formulas.contains_key(id) {
            formulas.insert(id.to_owned(), Formula::new(tex, display));
        }
        formulas.get(id)?.as_ref().map(f)
    }
}

impl Source for MarkdownSource {
    fn page(&self, _index: usize) -> Rc<str> {
        self.text.clone()
    }

    // An image that's missing or in a format leaf can't decode is left out;
    // the text around it still shows.
    fn image_size(&self, id: &str) -> Option<(u32, u32)> {
        if let Some(diagram) = self.diagram(id) {
            return Some(diagram.size);
        }
        if math::source(id).is_some() {
            return self.with_formula(id, Formula::size);
        }
        let (index, image) = self.image(id)?;
        *self
            .sizes
            .borrow_mut()
            .entry(index)
            .or_insert_with(|| match image {
                Image::File(path) => image::image_dimensions(path)
                    .ok()
                    .or_else(|| svg_size(&std::fs::read(path).ok()?)),
                Image::Inline(bytes) => image::ImageReader::new(std::io::Cursor::new(bytes))
                    .with_guessed_format()
                    .ok()
                    .and_then(|reader| reader.into_dimensions().ok())
                    .or_else(|| svg_size(bytes)),
            })
    }

    fn decode(&self, id: &str, width: u32) -> Option<RgbaImage> {
        let width = width.max(1);
        let bytes: Cow<'_, [u8]> = match self.image(id)?.1 {
            Image::File(path) => Cow::Owned(std::fs::read(path).ok()?),
            Image::Inline(bytes) => Cow::Borrowed(bytes),
        };
        if let Ok(image) = image::load_from_memory(&bytes) {
            let image = if image.width() > width {
                image.resize(width, u32::MAX, image::imageops::FilterType::Triangle)
            } else {
                image
            };
            return Some(image.into_rgba8());
        }
        // An SVG is drawn at its own size or the width shown, whichever is
        // smaller, so it stays sharp rather than being shrunk from a raster.
        let tree = crate::prmedia::svg(&bytes)?;
        crate::prmedia::draw_svg(&tree, width.min(tree.size().width().ceil() as u32))
    }

    fn is_themed_image(&self, id: &str) -> bool {
        self.diagram(id).is_some() || math::source(id).is_some()
    }

    fn draw(&self, id: &str, width: u32, ink: Rgb, paper: Rgb) -> Option<RgbaImage> {
        if let Some(diagram) = self.diagram(id) {
            return diagram.rasterize(width, ink, paper);
        }
        self.with_formula(id, |formula| formula.rasterize(width, ink))?
    }
}

/// MDX is Markdown with JSX mixed in. Most MDX files are plain Markdown with
/// front matter, so they read as Markdown. JSX is read as HTML: a component's
/// tags are hidden and the text inside shows unformatted, and `import` and
/// `export` lines show as a paragraph.
const EXTENSIONS: [&str; 3] = ["md", "markdown", "mdx"];

pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

pub fn open(path: &Path) -> Result<Doc, MarkdownFailed> {
    let bytes = std::fs::read(path).map_err(|cause| {
        let path = path.display().to_string();
        if cause.kind() == std::io::ErrorKind::PermissionDenied {
            MarkdownFailed::Blocked { path, cause }
        } else {
            MarkdownFailed::Read { path, cause }
        }
    })?;
    let title = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(document(
        title,
        &String::from_utf8_lossy(&bytes),
        Base::Dir(path.parent().unwrap_or(Path::new("."))),
    ))
}

/// The pixel size an SVG declares, or `None` when `bytes` aren't one.
fn svg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let size = crate::prmedia::svg(bytes)?.size();
    Some((size.width().ceil() as u32, size.height().ceil() as u32))
}

/// A document converted to markdown from a local file (an HTML page, say),
/// with its images found beside `path`.
pub fn from_converted(title: String, text: &str, path: &Path) -> Doc {
    document(
        title,
        text,
        Base::Dir(path.parent().unwrap_or(Path::new("."))),
    )
}

/// A markdown document downloaded from `url`.
pub fn from_url(title: String, text: &str, url: &Url) -> Doc {
    document(title, text, Base::Url(url))
}

fn document(title: String, text: &str, base: Base) -> Doc {
    let text = if text.starts_with("---") || text.starts_with("+++") {
        FRONT_MATTER.replace(text, "")
    } else {
        Cow::Borrowed(text)
    };
    let normalized = math::normalize(&text);
    let (markdown, images) = localize(&normalized, base);
    let (markdown, diagrams) = diagrams(&markdown, |sources| cached(sources, mermaid::render));
    Doc {
        title,
        page_count: None,
        bookmarks: Vec::new(),
        source: Box::new(MarkdownSource {
            text: markdown.as_ref().into(),
            images,
            diagrams,
            formulas: RefCell::default(),
            sizes: RefCell::default(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_without_image_or_diagram_edits_stays_borrowed() {
        for md in [
            "# Prose\n\nOne paragraph.",
            "```rust\nfn main() {}\n```",
            "![](https://example.com/logo.png)",
        ] {
            let (text, images) = localize(md, Base::Dir(Path::new(".")));
            assert!(images.is_empty());
            assert!(matches!(text, Cow::Borrowed(_)));
            let (text, _) = diagrams(&text, |_| panic!("no diagram"));
            assert!(matches!(text, Cow::Borrowed(_)));
        }
    }

    #[test]
    fn mdx_files_are_read_as_markdown() {
        for name in ["notes.md", "NOTES.Markdown", "about.mdx", "Post.MDX"] {
            assert!(is_markdown(Path::new(name)), "{name}");
        }
        for name in ["notes.txt", "mdx", "notes.md.bak"] {
            assert!(!is_markdown(Path::new(name)), "{name}");
        }
    }

    fn math_layout(doc: &Doc, width: u16) -> render::Laid {
        let sizes = |href: &str| match Doc::image_ref(href) {
            crate::doc::ImageRef::Embedded(id) => doc.source.image_size(id).map(Into::into),
            _ => None,
        };
        render::layout_with_heading_color(
            &doc.source.page(0),
            width,
            (8, 16),
            &sizes,
            ratatui::style::Color::White,
        )
    }

    #[test]
    fn every_math_example_draws_through_the_markdown_reader() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/math.md");
        let doc = open(&path).expect("sample document");
        let laid = math_layout(&doc, 72);
        assert_eq!(laid.figures.len(), 9);
        for (index, figure) in laid.figures.iter().enumerate() {
            let crate::doc::ImageRef::Embedded(id) = Doc::image_ref(&figure.href) else {
                panic!("math is embedded");
            };
            let (_, display) = math::source(id).expect("math figure");
            assert_eq!(display, index >= 3);
            if display {
                assert_eq!(figure.x, (72 - figure.cols) / 2);
            }
            let image = doc
                .source
                .draw(id, 8 * u32::from(figure.cols), [235; 3], [0; 3])
                .expect("typed equation draws");
            assert!(image.pixels().any(|pixel| pixel.0[3] != 0));
        }
    }

    #[test]
    fn inline_math_stays_together_when_wrapping_in_prose_and_tables() {
        let doc = from_converted(
            "Math".into(),
            r"Before $\frac{a+b+c}{d+e+f}$ after.

| Formula | Value |
| --- | --- |
| \(\frac{1}{2}\) | One half |",
            Path::new("math.md"),
        );
        let wide = math_layout(&doc, 64);
        let narrow = math_layout(&doc, 14);
        assert_eq!(wide.figures.len(), 2);
        assert_eq!(narrow.figures.len(), 2);
        assert_eq!(wide.text, narrow.text);
        for figure in &narrow.figures {
            assert!(figure.x + figure.cols <= 14);
        }
        let figure = &wide.figures[0];
        let after = wide.rows[figure.top..figure.top + usize::from(figure.rows)]
            .iter()
            .flat_map(|row| &row.segs)
            .find(|seg| seg.text.contains("after"))
            .expect("prose stays beside the formula");
        assert!(after.x >= figure.x + figure.cols);
    }

    #[test]
    fn code_and_unrecognized_tex_stay_readable() {
        let md = r"`$x$` and $\leafUnknown$.

```text
\[x\]
```

```latex
\definitelyUnknown{x}
```";
        let doc = from_converted("Math".into(), md, Path::new("math.md"));
        let laid = math_layout(&doc, 72);
        assert!(laid.figures.is_empty());
        let text: String = laid.text.into_iter().collect();
        assert!(text.contains(r"$x$ and $\leafUnknown$."));
        assert!(text.contains(r"\[x\]"));
        assert!(text.contains(r"\definitelyUnknown{x}"));
    }

    #[test]
    fn local_images_become_embedded_and_web_images_stay() {
        let md = "![logo](<img/a b.png> \"t\") ![](https://x.org/b.png)\n\n<p align=\"center\"><img width=\"9\" src=\"c.png\"></p>\n";
        let (out, files) = localize(md, Base::Dir(Path::new("/docs")));
        assert_eq!(
            out,
            "![](leaf-image:0) ![](https://x.org/b.png)\n\n<p align=\"center\"><img width=\"9\" src=\"leaf-image:1\"></p>\n"
        );
        assert_eq!(
            files,
            vec![
                Image::File(PathBuf::from("/docs/img/a b.png")),
                Image::File(PathBuf::from("/docs/c.png"))
            ]
        );
    }

    #[test]
    fn local_hrefs_drop_queries_and_decode_spaces() {
        let (_, files) = localize("![](my%20pic.png?raw=true)", Base::Dir(Path::new("/d")));
        assert_eq!(files, vec![Image::File(PathBuf::from("/d/my pic.png"))]);
    }

    #[test]
    fn data_uri_images_are_carried_in_the_document() {
        let url = Url::parse("https://x.org/a.md").expect("valid url");
        let md = "![](data:image/png;base64,aGk=) <img src=\"data:image/svg+xml,%3Csvg%3E\">";
        let (out, images) = localize(md, Base::Url(&url));
        assert_eq!(out, "![](leaf-image:0) <img src=\"leaf-image:1\">");
        assert_eq!(
            images,
            vec![
                Image::Inline(b"hi".to_vec()),
                Image::Inline(b"<svg>".to_vec())
            ]
        );
        assert_eq!(data_uri("data:text/plain,hi"), None);
    }

    #[test]
    fn images_in_a_linked_document_resolve_against_its_url() {
        let url = Url::parse("https://raw.githubusercontent.com/o/r/main/docs/README.md")
            .expect("valid url");
        let (out, files) = localize("![](img/a.png) <img src=\"../b.png\">", Base::Url(&url));
        assert_eq!(
            out,
            "![](https://raw.githubusercontent.com/o/r/main/docs/img/a.png) <img src=\"https://raw.githubusercontent.com/o/r/main/b.png\">"
        );
        assert!(files.is_empty());
    }

    #[test]
    fn mermaid_blocks_that_draw_become_figures() {
        let md = "Text\n```mermaid\ngraph LR\n  A-->B\n```\nMore text\n\n```mermaid\nnot a diagram\n```\n\n```rust\nfn main() {}\n```\n";
        let mut asked = Vec::new();
        let (out, found) = diagrams(md, |sources| {
            asked = sources.to_vec();
            vec![Diagram::new(r#"<svg width="10" height="5"></svg>"#), None]
        });
        assert_eq!(asked, vec!["graph LR\n  A-->B\n", "not a diagram\n"]);
        assert_eq!(
            out,
            "Text\n\n![](leaf-image:mermaid-0)\n\nMore text\n\n```mermaid\nnot a diagram\n```\n\n```rust\nfn main() {}\n```\n"
        );
        assert_eq!(found.len(), 1);
    }

    /// Runs `examples/mermaid.md` through the real runtime and rasterizer.
    /// Skipped when neither bun nor node is installed.
    #[test]
    fn unchanged_diagrams_are_not_drawn_again() {
        let svg = r#"<svg width="10" height="5"></svg>"#;
        let mut asked: Vec<Vec<String>> = Vec::new();
        let mut draw = |sources: &[String]| {
            asked.push(sources.to_vec());
            sources.iter().map(|_| Diagram::new(svg)).collect()
        };
        let first = cached(&["a".into(), "b".into()], &mut draw);
        let second = cached(&["a".into(), "c".into(), "a".into()], &mut draw);
        let third = cached(&["a".into(), "c".into()], &mut draw);
        assert_eq!(asked, vec![vec!["a", "b"], vec!["c"]]);
        assert!(
            first
                .iter()
                .chain(&second)
                .chain(&third)
                .all(Option::is_some)
        );
        assert_eq!(second.len(), 3);
    }

    #[test]
    fn sample_diagrams_draw_and_rasterize() {
        let runtime = ["bun", "node"].iter().any(|r| {
            std::process::Command::new(r)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        });
        if !runtime {
            eprintln!("skipped: no bun or node on PATH");
            return;
        }
        let md = include_str!("../examples/mermaid.md");
        let (out, found) = diagrams(md, mermaid::render);
        // 10 mermaid blocks; only the invalid one stays as code.
        assert_eq!(found.len(), 9, "markdown after drawing:\n{out}");
        assert!(out.contains("```mermaid\nthis is not a diagram at all\n```"));
        assert!(out.contains("```rust\nfn main() {"));
        assert!(
            out.contains("\n\nThis line must still show"),
            "text after a diagram merged into it:\n{out}"
        );
        let (ink, paper) = ([230, 230, 230], [20, 20, 20]);
        for (i, diagram) in found.iter().enumerate() {
            assert!(
                diagram.size.0 > 0 && diagram.size.1 > 0,
                "diagram {i} has no size"
            );
            let image = diagram
                .rasterize(800, ink, paper)
                .unwrap_or_else(|| panic!("diagram {i} did not rasterize"));
            assert!(image.width() <= 800);
            let inked = image.pixels().filter(|p| p[3] > 128 && p[0] > 180).count();
            assert!(
                inked > 50,
                "diagram {i} has almost no ink-colored pixels ({inked})"
            );
        }
    }

    #[test]
    fn front_matter_is_not_shown() {
        assert_eq!(FRONT_MATTER.replace("---\ntitle: x\n---\n# Hi", ""), "# Hi");
        assert_eq!(
            FRONT_MATTER.replace("+++\ntitle = 1\n+++\nBody", ""),
            "Body"
        );
        assert_eq!(
            FRONT_MATTER.replace("Text\n\n---\nmore\n---\n", ""),
            "Text\n\n---\nmore\n---\n"
        );
    }
}
