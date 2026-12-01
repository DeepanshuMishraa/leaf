//! TeX math for the Markdown reader, drawn with the bundled KaTeX fonts.

use std::borrow::Cow;

use image::RgbaImage;
use pulldown_cmark::{Event, Parser, TagEnd};
use ratex_layout::{LayoutOptions, layout, to_display_list, validate_layout};
use ratex_svg::{SvgColorSyntax, SvgOptions, render_to_svg_with_color_syntax};
use ratex_types::math_style::MathStyle;
use resvg::usvg::Tree;

use crate::doc::Doc;
use crate::mono::Rgb;
use crate::prmedia;
use crate::render::MARKDOWN;

pub fn href(tex: &str, display: bool) -> String {
    let mode = if display { "display" } else { "inline" };
    Doc::image_href(&format!("math:{mode}:{}", tex.trim()))
}

pub fn source(id: &str) -> Option<(&str, bool)> {
    match id.strip_prefix("math:")?.split_once(':')? {
        ("inline", tex) => Some((tex, false)),
        ("display", tex) => Some((tex, true)),
        _ => None,
    }
}

pub struct Formula(Tree);

impl Formula {
    pub fn new(tex: &str, display: bool) -> Option<Self> {
        if tex.is_empty() || tex.len() > 16_384 {
            return None;
        }
        let ast = ratex_parser::parse(tex).ok()?;
        let style = if display {
            MathStyle::Display
        } else {
            MathStyle::Text
        };
        let layout = layout(&ast, &LayoutOptions::default().with_style(style));
        validate_layout(&layout).ok()?;
        let list = to_display_list(&layout);
        if list.items.is_empty() {
            return None;
        }
        let opts = SvgOptions {
            font_size: if display { 22.0 } else { 12.5 },
            padding: if display { 4.0 } else { 1.0 },
            embed_glyphs: true,
            ..SvgOptions::default()
        };
        let svg = render_to_svg_with_color_syntax(&list, &opts, SvgColorSyntax::Rgb);
        Some(Self(prmedia::svg(svg.as_bytes())?))
    }

    pub fn size(&self) -> (u32, u32) {
        let size = self.0.size();
        (size.width().ceil() as u32, size.height().ceil() as u32)
    }

    pub fn rasterize(&self, width: u32, ink: Rgb) -> Option<RgbaImage> {
        let mut image = prmedia::draw_svg(&self.0, width)?;
        // TeX's default black follows the terminal foreground. Explicit colors
        // such as those set by \textcolor retain their RGB values.
        for pixel in image.pixels_mut() {
            if pixel.0[3] != 0 && pixel.0[..3] == [0, 0, 0] {
                pixel.0[..3].copy_from_slice(&ink);
            }
        }
        Some(image)
    }
}

/// CommonMark reports an escaped delimiter as text starting after the backslash.
/// Use those offsets so backslashes in code, URLs, and existing math stay literal.
/// Pulldown then handles container prefixes and multiline math as usual.
pub fn normalize(markdown: &str) -> Cow<'_, str> {
    if !markdown.contains(r"\(") && !markdown.contains(r"\[") {
        return Cow::Borrowed(markdown);
    }

    let mut edits = Vec::new();
    let mut open = None;
    for (event, range) in Parser::new_ext(markdown, MARKDOWN).into_offset_iter() {
        match event {
            Event::Text(_) if (1..markdown.len()).contains(&range.start) => {
                let delimiter = &markdown.as_bytes()[range.start - 1..range.start + 1];
                match delimiter {
                    b"\\(" | b"\\[" if open.is_none() => {
                        open = Some((range.start - 1, delimiter[1] == b'['));
                    }
                    b"\\)" | b"\\]" => {
                        let display = delimiter[1] == b']';
                        if let Some((start, kind)) = open
                            && kind == display
                        {
                            let tex = &markdown[start + 2..range.start - 1];
                            if !tex.trim().is_empty() {
                                let dollars = if display { "$$" } else { "$" };
                                let (after_open, before_close) = if display {
                                    (start + 2, range.start - 1)
                                } else {
                                    // LaTeX allows spaces next to inline delimiters.
                                    let inner = tex.trim();
                                    let content = start + 2 + tex.len() - tex.trim_start().len();
                                    (content, content + inner.len())
                                };
                                edits.push((start..after_open, dollars));
                                edits.push((before_close..range.start + 1, dollars));
                            }
                            open = None;
                        }
                    }
                    _ => {}
                }
            }
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::Item
                | TagEnd::TableCell
                | TagEnd::DefinitionListTitle
                | TagEnd::DefinitionListDefinition,
            ) => open = None,
            _ => {}
        }
    }

    if edits.is_empty() {
        return Cow::Borrowed(markdown);
    }
    let mut normalized = String::with_capacity(markdown.len());
    let mut start = 0;
    for (range, dollars) in edits {
        normalized.push_str(&markdown[start..range.start]);
        normalized.push_str(dollars);
        start = range.end;
    }
    normalized.push_str(&markdown[start..]);
    Cow::Owned(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn math_events(markdown: &str) -> Vec<(&'static str, String)> {
        Parser::new_ext(&normalize(markdown), MARKDOWN)
            .filter_map(|event| match event {
                Event::InlineMath(tex) => Some(("inline", tex.into_string())),
                Event::DisplayMath(tex) => Some(("display", tex.into_string())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn dollars_and_backslash_delimiters_read_as_the_same_math() {
        for (markdown, kind, tex) in [
            ("$x^2$", "inline", "x^2"),
            (r"\(x^2\)", "inline", "x^2"),
            ("$$x^2$$", "display", "x^2"),
            (r"\[x^2\]", "display", "x^2"),
            ("\\[\n a + b\n\\]", "display", "\n a + b\n"),
        ] {
            assert_eq!(
                math_events(markdown),
                vec![(kind, tex.to_owned())],
                "{markdown:?}"
            );
        }
    }

    #[test]
    fn a_backslash_dollar_keeps_its_dollar_and_does_not_open_math() {
        let normalized = normalize(r"costs \$5 and \(x\) stays");
        assert_eq!(normalized, "costs \\$5 and $x$ stays");
    }

    #[test]
    fn escaped_delimiters_in_code_and_unpaired_ones_stay_literal() {
        for markdown in ["`\\(x\\)`", "```\n\\(x\\)\n```", r"\(x", r"one \(a and b"] {
            assert_eq!(math_events(markdown), Vec::new(), "{markdown:?}");
        }
    }

    #[test]
    fn an_empty_pair_is_left_as_text() {
        assert_eq!(math_events(r"\(   \)"), Vec::new());
    }

    #[test]
    fn a_delimiter_pair_inside_one_paragraph_keeps_the_text_around_it() {
        let normalized = normalize(r"before \(a+b\) after");
        assert_eq!(normalized, "before $a+b$ after");
    }

    #[test]
    fn inline_and_display_sources_round_trip_through_their_href() {
        let inline = href("x^2", false);
        assert_eq!(source(&inline["leaf-image:".len()..]), Some(("x^2", false)));
        let display = href("\\frac{1}{2}", true);
        assert_eq!(
            source(&display["leaf-image:".len()..]),
            Some(("\\frac{1}{2}", true))
        );
        assert_eq!(source("https://example.com/x.png"), None);
        assert_eq!(source("math:wrong:x"), None);
    }

    #[test]
    fn a_formula_renders_and_rasterizes_with_the_terminal_ink() {
        let formula = Formula::new("x^2 + \\frac{1}{2}", true).expect("formula renders");
        let (width, height) = formula.size();
        assert!(width > 0 && height > 0);
        let image = formula
            .rasterize(width, [255, 0, 0])
            .expect("formula draws");
        assert!(image.pixels().any(|pixel| pixel.0[..3] == [255, 0, 0]));
    }

    #[test]
    fn empty_or_broken_tex_has_no_formula() {
        assert!(Formula::new("", false).is_none());
        assert!(Formula::new("\\frac{1}{", false).is_none());
    }
}
