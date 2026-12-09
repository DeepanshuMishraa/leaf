//! A `.leaf` design: one HTML file that holds every artboard of a design.
//!
//! The file is plain HTML, so an agent writes it with its own tools:
//!
//! - `<style data-leaf-tokens>` in the head holds the design tokens as CSS
//!   custom properties on `:root`.
//! - Any other `<style>` or `<link rel="stylesheet">` in the head is shared
//!   by every artboard.
//! - Each `<leaf-artboard id width [height] [name] [group] [x y]>` in the
//!   body is one artboard. Its own `<style>` applies only inside it.
//!
//! Scripts are never run. The canvas (`designview`, `src/design/canvas.html`)
//! draws each artboard in its own shadow root, so styles stay apart. This
//! module reads the file for the command line: `leaf design check`, `tree`
//! and `new`, and the size of an artboard for `shot`.

use std::fmt::Write as _;
use std::path::Path;

use dom_query::{Document, NodeRef};

/// Widest or tallest an artboard may be, in CSS pixels.
const MAX_SIZE: u32 = 20_000;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DesignFailed {
    #[error(
        "couldn't read {path} ({cause}). Check the path, or run `leaf design new {path}` to start one"
    )]
    Read { path: String, cause: String },
    #[error(
        "{path} has no artboards. Add one as `<leaf-artboard id=\"home\" width=\"1440\">…</leaf-artboard>` in the body"
    )]
    NoArtboards { path: String },
    #[error("artboard {index} has no id. Give it one, such as `<leaf-artboard id=\"home\" …>`")]
    MissingId { index: usize },
    #[error("the artboard id \"{id}\" can only use letters, digits, `-` and `_`")]
    BadId { id: String },
    #[error("two artboards have the id \"{id}\". Each id has to be different")]
    DuplicateId { id: String },
    #[error("artboard \"{id}\" needs a `width`, in CSS pixels, such as `width=\"1440\"`")]
    MissingWidth { id: String },
    #[error(
        "artboard \"{id}\" has {attribute}=\"{value}\"; use a whole number of pixels from 1 to {MAX_SIZE}"
    )]
    BadSize {
        id: String,
        attribute: &'static str,
        value: String,
    },
    #[error(
        "artboard \"{id}\" has {attribute}=\"{value}\"; use a number of pixels, such as `{attribute}=\"0\"`"
    )]
    BadPosition {
        id: String,
        attribute: &'static str,
        value: String,
    },
}

/// One design token: a custom property from `<style data-leaf-tokens>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Without the leading `--`.
    pub name: String,
    pub value: String,
}

/// One artboard, as the file declares it.
#[derive(Debug, Clone, PartialEq)]
pub struct Artboard {
    pub id: String,
    pub name: String,
    pub group: Option<String>,
    pub width: u32,
    /// `None` grows with the content.
    pub height: Option<u32>,
    /// Where it sits on the canvas, when the file says. Without it the canvas
    /// lays artboards out in rows, one row per group.
    pub at: Option<(f64, f64)>,
}

/// One layer in an artboard's outline (`leaf design tree`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    pub depth: usize,
    /// `tag#id.class`, as a selector would name it.
    pub label: String,
    /// The `data-name` the file gives it.
    pub name: Option<String>,
    /// The first words of its own text.
    pub text: Option<String>,
}

/// A design as read from its file.
#[derive(Debug, Clone, PartialEq)]
pub struct Design {
    pub title: String,
    pub tokens: Vec<Token>,
    pub artboards: Vec<Artboard>,
    /// Things leaf leaves out or can't use, said plainly. They don't stop
    /// the design from opening.
    pub warnings: Vec<String>,
}

impl Design {
    pub fn read(path: &Path) -> Result<Self, DesignFailed> {
        let source = std::fs::read_to_string(path).map_err(|cause| DesignFailed::Read {
            path: path.display().to_string(),
            cause: cause.to_string(),
        })?;
        Self::parse(&source, &path.display().to_string())
    }

    /// Reads a design from its source. `path` only names it in errors.
    pub fn parse(source: &str, path: &str) -> Result<Self, DesignFailed> {
        let document = Document::from(source);
        let title = document.select("head > title").text().trim().to_owned();
        let mut tokens = Vec::new();
        for style in document.select("style[data-leaf-tokens]").nodes() {
            tokens.extend(tokens_in(&style.text()));
        }
        let mut warnings = Vec::new();
        let scripts = document.select("script").length();
        if scripts > 0 {
            warnings.push(format!(
                "{scripts} script{} left out: designs are HTML and CSS only",
                plural(scripts)
            ));
        }
        let mut artboards: Vec<Artboard> = Vec::new();
        for (index, node) in document.select("leaf-artboard").nodes().iter().enumerate() {
            let artboard = artboard(node, index + 1)?;
            if artboards.iter().any(|a| a.id == artboard.id) {
                return Err(DesignFailed::DuplicateId { id: artboard.id });
            }
            artboards.push(artboard);
        }
        if artboards.is_empty() {
            return Err(DesignFailed::NoArtboards { path: path.into() });
        }
        let undefined = undefined_tokens(source, &tokens);
        if !undefined.is_empty() {
            warnings.push(format!(
                "used but not defined in <style data-leaf-tokens>: {}",
                undefined
                    .iter()
                    .map(|name| format!("--{name}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        Ok(Design {
            title,
            tokens,
            artboards,
            warnings,
        })
    }

    pub fn artboard(&self, id: &str) -> Option<&Artboard> {
        self.artboards.iter().find(|a| a.id == id)
    }

    /// A short summary for `leaf design check`.
    pub fn summary(&self) -> String {
        let mut out = String::new();
        let title = if self.title.is_empty() {
            "Untitled design"
        } else {
            &self.title
        };
        let _ = writeln!(
            out,
            "{title}: {} artboard{}, {} token{}",
            self.artboards.len(),
            plural(self.artboards.len()),
            self.tokens.len(),
            plural(self.tokens.len())
        );
        for artboard in &self.artboards {
            let height = artboard
                .height
                .map_or_else(|| "auto".to_owned(), |h| h.to_string());
            let group = artboard
                .group
                .as_deref()
                .map(|g| format!("  [{g}]"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  {}  \"{}\"  {}×{height}{group}",
                artboard.id, artboard.name, artboard.width
            );
        }
        out
    }
}

/// The layers of artboard `id` in `source`, outermost first.
pub fn outline(source: &str, id: &str) -> Option<Vec<Layer>> {
    let document = Document::from(source);
    let node = *document
        .select("leaf-artboard")
        .nodes()
        .iter()
        .find(|node| node.attr("id").is_some_and(|value| value.trim() == id))?;
    let mut layers = Vec::new();
    for child in node.element_children() {
        collect(&child, 0, &mut layers);
    }
    Some(layers)
}

/// `layers` as text, one line each, indented by depth.
pub fn render_outline(layers: &[Layer]) -> String {
    let mut out = String::new();
    for layer in layers {
        let _ = write!(out, "{}{}", "  ".repeat(layer.depth), layer.label);
        if let Some(name) = &layer.name {
            let _ = write!(out, "  \"{name}\"");
        }
        if let Some(text) = &layer.text {
            let _ = write!(out, "  · {text}");
        }
        out.push('\n');
    }
    out
}

fn collect(node: &NodeRef, depth: usize, layers: &mut Vec<Layer>) {
    let tag = node.node_name().map(|t| t.to_string()).unwrap_or_default();
    if matches!(tag.as_str(), "style" | "script" | "template") {
        return;
    }
    let mut label = tag;
    if let Some(id) = node.id_attr().filter(|id| !id.trim().is_empty()) {
        let _ = write!(label, "#{}", id.trim());
    }
    if let Some(class) = node.class() {
        for class in class.split_whitespace() {
            let _ = write!(label, ".{class}");
        }
    }
    let text = words(&node.immediate_text(), 40);
    layers.push(Layer {
        depth,
        label,
        name: node
            .attr("data-name")
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty()),
        text: (!text.is_empty()).then_some(text),
    });
    // SVG insides are drawing, not layers anyone comments on one by one.
    if node.node_name().is_some_and(|t| &*t == "svg") {
        return;
    }
    for child in node.element_children() {
        collect(&child, depth + 1, layers);
    }
}

/// The text with runs of white space made one space, cut to `limit` characters.
fn words(text: &str, limit: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= limit {
        return joined;
    }
    let mut cut: String = joined.chars().take(limit - 1).collect();
    cut.push('…');
    cut
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn artboard(node: &NodeRef, index: usize) -> Result<Artboard, DesignFailed> {
    let attr = |name: &str| {
        node.attr(name)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let id = attr("id").ok_or(DesignFailed::MissingId { index })?;
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(DesignFailed::BadId { id });
    }
    let size = |attribute: &'static str, value: String| {
        value
            .strip_suffix("px")
            .unwrap_or(&value)
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=MAX_SIZE).contains(n))
            .ok_or_else(|| DesignFailed::BadSize {
                id: id.clone(),
                attribute,
                value,
            })
    };
    let width = size(
        "width",
        attr("width").ok_or_else(|| DesignFailed::MissingWidth { id: id.clone() })?,
    )?;
    let height = attr("height")
        .filter(|h| h != "auto")
        .map(|h| size("height", h))
        .transpose()?;
    let position = |attribute: &'static str| {
        attr(attribute)
            .map(|value| {
                value
                    .strip_suffix("px")
                    .unwrap_or(&value)
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| DesignFailed::BadPosition {
                        id: id.clone(),
                        attribute,
                        value: value.clone(),
                    })
            })
            .transpose()
    };
    let at = match (position("x")?, position("y")?) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    Ok(Artboard {
        name: attr("name").unwrap_or_else(|| id.clone()),
        group: attr("group"),
        id,
        width,
        height,
        at,
    })
}

/// Custom properties declared in a block of CSS, in order. A later
/// declaration of the same name replaces the earlier one in place.
fn tokens_in(css: &str) -> Vec<Token> {
    let without_comments = strip_comments(css);
    let mut tokens: Vec<Token> = Vec::new();
    for declaration in without_comments.split([';', '{', '}']) {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let Some(name) = name.trim().strip_prefix("--") else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let token = Token {
            name: name.to_owned(),
            value: value.trim().to_owned(),
        };
        match tokens.iter_mut().find(|t| t.name == token.name) {
            Some(existing) => *existing = token,
            None => tokens.push(token),
        }
    }
    tokens
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        rest = rest[start + 2..]
            .find("*/")
            .map_or("", |end| &rest[start + 2 + end + 2..]);
    }
    out.push_str(rest);
    out
}

/// Names used as `var(--name)` with no token and no other declaration in
/// the file, sorted. A `var()` with a fallback counts as defined.
fn undefined_tokens(source: &str, tokens: &[Token]) -> Vec<String> {
    let mut declared: Vec<String> = tokens.iter().map(|t| t.name.clone()).collect();
    declared.extend(tokens_in(source).into_iter().map(|t| t.name));
    let mut missing = Vec::new();
    let mut rest = source;
    while let Some(start) = rest.find("var(--") {
        rest = &rest[start + 6..];
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(rest.len());
        let name = &rest[..end];
        let fallback = rest[end..].trim_start().starts_with(',');
        if !name.is_empty()
            && !fallback
            && !declared.iter().any(|d| d == name)
            && !missing.iter().any(|m| m == name)
        {
            missing.push(name.to_owned());
        }
        rest = &rest[end..];
    }
    missing.sort();
    missing
}

/// The file `leaf design new` writes: tokens, a shared button style, and
/// two takes on a landing page's first screen, one per group.
pub fn starter(title: &str) -> String {
    let title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{title}</title>
<style data-leaf-tokens>
  :root {{
    --bg: #0c0c0d;
    --surface: #161618;
    --fg: #f2f2f0;
    --muted: #8a8a86;
    --accent: #c8f560;
    --radius: 14px;
    --space: 8px;
    --font: -apple-system, "SF Pro Text", "Helvetica Neue", sans-serif;
  }}
</style>
<style>
  * {{ box-sizing: border-box; margin: 0; }}
  :root {{ font-family: var(--font); color: var(--fg); background: var(--bg); }}
  .button {{
    display: inline-flex; align-items: center; gap: var(--space);
    padding: calc(var(--space) * 1.5) calc(var(--space) * 3);
    border-radius: 999px; font-weight: 600; font-size: 15px;
    background: var(--accent); color: var(--bg);
  }}
  .button.ghost {{ background: transparent; color: var(--fg); box-shadow: inset 0 0 0 1px #ffffff26; }}
</style>
</head>
<body>

<leaf-artboard id="hero-a" name="Hero, centered" group="Take 1" width="1280" height="760">
  <style>
    .page {{ height: 100%; display: flex; flex-direction: column; }}
    nav {{ display: flex; justify-content: space-between; align-items: center; padding: 28px 48px; }}
    .logo {{ font-weight: 700; letter-spacing: -0.02em; }}
    .hero {{ flex: 1; display: grid; place-content: center; text-align: center; gap: 24px; padding: 0 48px; }}
    h1 {{ font-size: 72px; line-height: 1; letter-spacing: -0.04em; max-width: 14ch; margin: 0 auto; }}
    .lede {{ color: var(--muted); font-size: 19px; max-width: 46ch; margin: 0 auto; line-height: 1.5; }}
    .actions {{ display: flex; gap: 12px; justify-content: center; }}
  </style>
  <div class="page">
    <nav data-name="Nav">
      <span class="logo" data-name="Logo">Northwind</span>
      <a class="button ghost" data-name="Sign in">Sign in</a>
    </nav>
    <section class="hero" data-name="Hero">
      <h1 data-name="Headline">Plan the week in one place</h1>
      <p class="lede" data-name="Lede">Northwind keeps your tasks, notes and calendar together, so the plan you make on Monday still holds on Friday.</p>
      <div class="actions" data-name="Actions">
        <a class="button" data-name="Primary action">Start free</a>
        <a class="button ghost" data-name="Secondary action">See how it works</a>
      </div>
    </section>
  </div>
</leaf-artboard>

<leaf-artboard id="hero-b" name="Hero, split" group="Take 2" width="1280" height="760">
  <style>
    .page {{ height: 100%; display: grid; grid-template-columns: 1fr 1fr; }}
    .copy {{ display: flex; flex-direction: column; justify-content: center; gap: 28px; padding: 64px; }}
    h1 {{ font-size: 64px; line-height: 1.02; letter-spacing: -0.035em; }}
    .lede {{ color: var(--muted); font-size: 18px; line-height: 1.55; max-width: 40ch; }}
    .visual {{ margin: 24px; border-radius: calc(var(--radius) * 2); background: var(--surface);
      display: grid; place-items: center; }}
    .card {{ width: 70%; padding: 24px; border-radius: var(--radius); background: var(--bg);
      display: grid; gap: 12px; }}
    .row {{ height: 12px; border-radius: 6px; background: #ffffff14; }}
    .row.short {{ width: 60%; }}
    .row.accent {{ background: var(--accent); width: 40%; }}
  </style>
  <div class="page">
    <section class="copy" data-name="Copy">
      <h1 data-name="Headline">Plan the week in one place</h1>
      <p class="lede" data-name="Lede">Tasks, notes and your calendar, side by side.</p>
      <div data-name="Actions"><a class="button" data-name="Primary action">Start free</a></div>
    </section>
    <div class="visual" data-name="Visual">
      <div class="card" data-name="Preview card">
        <div class="row accent"></div>
        <div class="row"></div>
        <div class="row short"></div>
      </div>
    </div>
  </div>
</leaf-artboard>

</body>
</html>
"##
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn design(body: &str) -> Result<Design, DesignFailed> {
        Design::parse(
            &format!(
                "<!doctype html><html><head><title>T</title><style data-leaf-tokens>:root {{ --bg: #000; /* note */ --fg: #fff; }}</style></head><body>{body}</body></html>"
            ),
            "x.leaf",
        )
    }

    #[test]
    fn the_starter_design_reads_back_with_its_tokens_and_both_takes() {
        let design = Design::parse(&starter("Landing"), "landing.leaf").expect("parses");
        assert_eq!(design.title, "Landing");
        assert_eq!(design.artboards.len(), 2);
        assert_eq!(design.artboards[0].group.as_deref(), Some("Take 1"));
        assert_eq!(design.artboards[1].height, Some(760));
        assert!(design.tokens.iter().any(|t| t.name == "accent"));
        assert!(design.warnings.is_empty(), "{:?}", design.warnings);
    }

    #[test]
    fn artboards_keep_their_order_name_group_size_and_place() {
        let design = design(
            r#"<leaf-artboard id="a" width="390" height="844" name="Phone" group="One" x="10" y="-20.5"></leaf-artboard>
               <leaf-artboard id="b" width="1440px"></leaf-artboard>"#,
        )
        .expect("parses");
        let a = &design.artboards[0];
        assert_eq!(
            (a.id.as_str(), a.name.as_str(), a.width, a.height),
            ("a", "Phone", 390, Some(844))
        );
        assert_eq!(a.group.as_deref(), Some("One"));
        assert_eq!(a.at, Some((10.0, -20.5)));
        let b = &design.artboards[1];
        assert_eq!(
            (b.name.as_str(), b.width, b.height, b.at),
            ("b", 1440, None, None)
        );
    }

    #[test]
    fn tokens_come_from_the_tokens_style_without_comments() {
        let design =
            design(r#"<leaf-artboard id="a" width="10"></leaf-artboard>"#).expect("parses");
        assert_eq!(
            design.tokens,
            vec![
                Token {
                    name: "bg".into(),
                    value: "#000".into()
                },
                Token {
                    name: "fg".into(),
                    value: "#fff".into()
                }
            ]
        );
    }

    #[test]
    fn a_broken_artboard_says_which_one_and_how_to_fix_it() {
        assert_eq!(
            design("<p>nothing</p>"),
            Err(DesignFailed::NoArtboards {
                path: "x.leaf".into()
            })
        );
        assert_eq!(
            design(r#"<leaf-artboard width="10"></leaf-artboard>"#),
            Err(DesignFailed::MissingId { index: 1 })
        );
        assert_eq!(
            design(r#"<leaf-artboard id="a b" width="10"></leaf-artboard>"#),
            Err(DesignFailed::BadId { id: "a b".into() })
        );
        assert_eq!(
            design(
                r#"<leaf-artboard id="a" width="10"></leaf-artboard><leaf-artboard id="a" width="10"></leaf-artboard>"#
            ),
            Err(DesignFailed::DuplicateId { id: "a".into() })
        );
        assert_eq!(
            design(r#"<leaf-artboard id="a"></leaf-artboard>"#),
            Err(DesignFailed::MissingWidth { id: "a".into() })
        );
        assert_eq!(
            design(r#"<leaf-artboard id="a" width="0"></leaf-artboard>"#),
            Err(DesignFailed::BadSize {
                id: "a".into(),
                attribute: "width",
                value: "0".into()
            })
        );
        assert_eq!(
            design(r#"<leaf-artboard id="a" width="10" x="left" y="0"></leaf-artboard>"#),
            Err(DesignFailed::BadPosition {
                id: "a".into(),
                attribute: "x",
                value: "left".into()
            })
        );
    }

    #[test]
    fn scripts_and_undefined_tokens_are_warnings_not_errors() {
        let design = design(
            r#"<leaf-artboard id="a" width="10"><script>alert(1)</script><p style="color: var(--brand); margin: var(--gap, 4px); background: var(--bg)">x</p></leaf-artboard>"#,
        )
        .expect("still opens");
        assert_eq!(
            design.warnings,
            vec![
                "1 script left out: designs are HTML and CSS only".to_owned(),
                "used but not defined in <style data-leaf-tokens>: --brand".to_owned()
            ]
        );
    }

    #[test]
    fn the_outline_names_layers_by_selector_data_name_and_text() {
        let source = r#"<leaf-artboard id="a" width="10"><style>p{}</style><nav id="top" class="bar dark" data-name="Nav"><a>Sign in</a><svg><path/></svg></nav></leaf-artboard>"#;
        let layers = outline(source, "a").expect("artboard a");
        assert_eq!(
            render_outline(&layers),
            "nav#top.bar.dark  \"Nav\"\n  a  · Sign in\n  svg\n"
        );
        assert_eq!(outline(source, "missing"), None);
    }

    #[test]
    fn an_artboard_id_with_spaces_around_it_is_found_by_its_trimmed_id() {
        let source = r#"<leaf-artboard id=" a " width="10"><p>Hi</p></leaf-artboard>"#;
        let layers = outline(source, "a").expect("artboard a");
        assert_eq!(layers.len(), 1);
    }

    #[test]
    fn long_text_in_the_outline_is_cut_with_an_ellipsis() {
        assert_eq!(words("  a\n  b  ", 10), "a b");
        assert_eq!(words("abcdefghijkl", 5), "abcd…");
    }
}
