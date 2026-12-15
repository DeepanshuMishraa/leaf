//! A terminal theme's own colors, which diff tints are mixed from so added
//! and removed lines take the theme's green and red instead of fixed ones.

use crate::mono::Rgb;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub background: Rgb,
    /// ANSI 1, 2 and 4.
    pub red: Rgb,
    pub green: Rgb,
    pub blue: Rgb,
    /// The theme's own accent: its cursor color, or its blue when it gives none.
    pub accent: Rgb,
    /// ANSI 5, or the blue when the theme gives none.
    pub magenta: Rgb,
    /// ANSI 0 to 15, each `None` where the theme doesn't say. Text drawn in
    /// the reader font takes these so it matches the terminal's own text.
    pub ansi: [Option<Rgb>; 16],
}

impl Theme {
    /// Ask for the background, cursor and palette in one terminal round trip.
    #[cfg(not(test))]
    pub fn query() -> Option<Self> {
        use std::fmt::Write;
        let mut request = String::from("\x1b]11;?\x1b\\\x1b]12;?\x1b\\");
        for index in 0..16 {
            let _ = write!(request, "\x1b]4;{index};?\x1b\\");
        }
        let reply = crate::viewer::query_terminal(&request)?;
        Self::from_reply(&String::from_utf8_lossy(&reply))
    }

    fn from_reply(reply: &str) -> Option<Self> {
        let (mut background, mut cursor) = (None, None);
        let mut ansi = [None; 16];
        for osc in reply.split("\x1b]").skip(1) {
            let Some((code, value)) = osc.split_once(';') else {
                continue;
            };
            let Some(color) = crate::viewer::parse_color_reply(value) else {
                continue;
            };
            match code {
                "11" => background = Some(color),
                "12" => cursor = Some(color),
                "4" => {
                    if let Some((index, _)) = value.split_once(';')
                        && let Ok(index) = index.parse::<usize>()
                        && let Some(slot) = ansi.get_mut(index)
                    {
                        *slot = Some(color);
                    }
                }
                _ => {}
            }
        }
        let blue = ansi[4]?;
        Some(Theme {
            background: background?,
            red: ansi[1]?,
            green: ansi[2]?,
            blue,
            accent: cursor.unwrap_or(blue),
            magenta: ansi[5].unwrap_or(blue),
            ansi,
        })
    }

    #[cfg(test)]
    pub fn query() -> Option<Self> {
        None
    }

    #[cfg_attr(test, allow(dead_code))]
    pub fn is_light(self) -> bool {
        is_light(self.background)
    }
}

/// Whether a background color is light enough for dark text.
pub fn is_light([r, g, b]: Rgb) -> bool {
    (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000 > 140
}

/// `top` laid over `bottom` at `amount` (0 to 1).
pub fn mix(bottom: Rgb, top: Rgb, amount: f32) -> Rgb {
    let channel =
        |b: u8, t: u8| (f32::from(b) + (f32::from(t) - f32::from(b)) * amount).round() as u8;
    [
        channel(bottom[0], top[0]),
        channel(bottom[1], top[1]),
        channel(bottom[2], top[2]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_replies_can_arrive_out_of_order_and_omit_optional_colors() {
        let reply = "\x1b]4;4;rgb:0/0/f\x1b\\\x1b]4;255;rgb:f/f/f\x07\
                     \x1b]4;1;rgb:f/0/0\x07\x1b]11;rgb:0/0/0\x1b\\";
        assert!(Theme::from_reply(reply).is_none());
        let reply = format!("{reply}\x1b]4;2;rgb:0/f/0\x07");
        let theme = Theme::from_reply(&reply).unwrap();
        assert_eq!(theme.background, [0; 3]);
        assert_eq!(theme.red, [255, 0, 0]);
        assert_eq!(theme.green, [0, 255, 0]);
        assert_eq!(theme.ansi[4], Some([0, 0, 255]));
        assert_eq!(theme.accent, theme.blue);
        assert_eq!(theme.magenta, theme.blue);
        assert_eq!(theme.ansi[5], None);
        let reply = format!("{reply}\x1b]12;rgba:f/f/f/f\x07\x1b]4;5;rgb:f/0/f\x07");
        let theme = Theme::from_reply(&reply).unwrap();
        assert_eq!(theme.accent, [255; 3]);
        assert_eq!(theme.magenta, [255, 0, 255]);
    }

    #[test]
    fn mixing_moves_toward_the_top_color() {
        assert_eq!(mix([0, 0, 0], [200, 100, 50], 0.0), [0, 0, 0]);
        assert_eq!(mix([0, 0, 0], [200, 100, 50], 1.0), [200, 100, 50]);
        assert_eq!(mix([255, 255, 255], [0, 128, 0], 0.5), [128, 192, 128]);
        assert!(is_light([255, 255, 255]));
        assert!(!is_light([30, 30, 30]));
    }
}
