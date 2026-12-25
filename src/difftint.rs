//! The colors behind a diff's lines, for the diff view and for `diff` blocks in
//! Markdown.

use ratatui::style::Color;

use crate::scheme::Colors;
use crate::theme::{self, Theme};

/// Line tints: the theme's own green, red and blue mixed over its background
/// when the theme is known, otherwise fixed shades. Exact RGB either way, not
/// the 256-color palette: some terminals derive that palette from the theme,
/// which turns the light shades dark on a light background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub added: Color,
    pub removed: Color,
    pub added_word: Color,
    pub removed_word: Color,
    pub focus: Color,
    /// The cursor line: a faint wash on unchanged code, and stronger
    /// added and removed tints so a changed line keeps its color.
    pub cursor: Color,
    pub added_cursor: Color,
    pub removed_cursor: Color,
}

/// How strongly each tint shows over the theme's background.
const LINE_TINT: f32 = 0.2;
const WORD_TINT: f32 = 0.4;
const FOCUS_TINT: f32 = 0.3;
const CURSOR_TINT: f32 = 0.12;
const CHANGED_CURSOR_TINT: f32 = 0.3;

impl Palette {
    fn new(light: bool) -> Self {
        if light {
            Palette::light()
        } else {
            Palette::dark()
        }
    }

    fn dark() -> Self {
        Palette {
            added: Color::Rgb(0x00, 0x5f, 0x00),
            removed: Color::Rgb(0x5f, 0x00, 0x00),
            added_word: Color::Rgb(0x00, 0x87, 0x00),
            removed_word: Color::Rgb(0x87, 0x00, 0x00),
            focus: Color::Rgb(0x00, 0x5f, 0x87),
            cursor: Color::Rgb(0x1c, 0x26, 0x30),
            added_cursor: Color::Rgb(0x00, 0x73, 0x00),
            removed_cursor: Color::Rgb(0x73, 0x00, 0x00),
        }
    }

    fn light() -> Self {
        Palette {
            added: Color::Rgb(0xd7, 0xff, 0xd7),
            removed: Color::Rgb(0xff, 0xd7, 0xd7),
            added_word: Color::Rgb(0xaf, 0xff, 0xaf),
            removed_word: Color::Rgb(0xff, 0xaf, 0xaf),
            focus: Color::Rgb(0xaf, 0xd7, 0xff),
            cursor: Color::Rgb(0xea, 0xf2, 0xfb),
            added_cursor: Color::Rgb(0xc3, 0xff, 0xc3),
            removed_cursor: Color::Rgb(0xff, 0xc3, 0xc3),
        }
    }

    fn from_theme(theme: Theme) -> Self {
        let tint = |color, amount| {
            let [r, g, b] = theme::mix(theme.background, color, amount);
            Color::Rgb(r, g, b)
        };
        Palette {
            added: tint(theme.green, LINE_TINT),
            removed: tint(theme.red, LINE_TINT),
            added_word: tint(theme.green, WORD_TINT),
            removed_word: tint(theme.red, WORD_TINT),
            focus: tint(theme.blue, FOCUS_TINT),
            cursor: tint(theme.blue, CURSOR_TINT),
            added_cursor: tint(theme.green, CHANGED_CURSOR_TINT),
            removed_cursor: tint(theme.red, CHANGED_CURSOR_TINT),
        }
    }

    /// The terminal's colors when it gave them, else the fixed shades.
    fn of_terminal(theme: Option<Theme>, light: bool) -> Self {
        theme.map_or_else(|| Palette::new(light), Palette::from_theme)
    }

    pub fn of(colors: Colors) -> Self {
        Palette::of_terminal(colors.theme, colors.light)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_palette_falls_back_to_fixed_shades_when_the_terminal_wont_say() {
        assert_eq!(Palette::of_terminal(None, true), Palette::light());
        assert_eq!(Palette::of_terminal(None, false), Palette::dark());
    }

    #[test]
    fn the_palette_is_mixed_from_the_themes_own_colors() {
        let theme = Theme {
            background: [0x16, 0x16, 0x16],
            red: [0xd9, 0x6a, 0x4d],
            green: [0x9a, 0xab, 0x84],
            blue: [0x8a, 0xa0, 0xb4],
            accent: [0xe0, 0x5d, 0x3a],
            magenta: [0xb1, 0x93, 0xa8],
            ansi: [None; 16],
        };
        let palette = Palette::of_terminal(Some(theme), true);
        assert_eq!(palette, Palette::from_theme(theme));
        // A fifth of the theme's green over its background; the changed words
        // twice as strong, so they stand out within the line.
        assert_eq!(palette.added, Color::Rgb(0x30, 0x34, 0x2c));
        assert_eq!(palette.added_word, Color::Rgb(0x4b, 0x52, 0x42));
        assert_eq!(palette.removed, Color::Rgb(0x3d, 0x27, 0x21));
        let Color::Rgb(r, g, b) = palette.focus else {
            panic!("the focus tint is exact RGB, got {:?}", palette.focus);
        };
        assert!(b > r && b > g, "the focus row leans blue: {r} {g} {b}");
    }
}
