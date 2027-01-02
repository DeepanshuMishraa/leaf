//! Reads terminal replies for the reader and native viewers.

#[cfg(unix)]
use std::io::{self, Write};
#[cfg(unix)]
use std::time::Duration;

/// `LEAF_THEME=light` or `dark` sets the theme outright.
pub(crate) fn theme_hint(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "light" => Some(true),
        "dark" => Some(false),
        _ => None,
    }
}

/// Whether a background color is light enough for dark text.
pub(crate) fn is_light_rgb([r, g, b]: [u8; 3]) -> bool {
    (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000 > 140
}

/// Asks the terminal whether it shows a light (`Some(true)`) or dark
/// (`Some(false)`) theme. `LEAF_THEME` wins when set. Otherwise asks for the
/// background color (`OSC 11`) and the color scheme (`CSI ? 996 n`) in one
/// round trip, preferring the actual background color so terminals whose color
/// scheme report disagrees with their palette (or that don't answer
/// `CSI ? 996 n`) still match what's on screen. Falls back to `CSI ? 996 n`
/// when the terminal withholds its background, as an unclaimed remote Rex pane
/// does.
pub(crate) fn query_terminal_light() -> Option<bool> {
    if let Some(light) = theme_hint(std::env::var("LEAF_THEME").ok().as_deref()) {
        return Some(light);
    }
    let reply = query_terminal("\x1b]11;?\x1b\\\x1b[?996n")?;
    parse_terminal_light(&reply)
}

/// Asks the terminal for its text (`OSC 10`) or background (`OSC 11`) color, so
/// painted images and diagrams match the text.
pub(crate) fn query_color(code: u8) -> Option<[u8; 3]> {
    let reply = query_terminal(&format!("\x1b]{code};?\x1b\\"))?;
    parse_color_reply(&String::from_utf8_lossy(&reply))
}

/// Reads "rgb:RRRR/GGGG/BBBB" (one to four hex digits a channel) from an OSC
/// color reply; some terminals answer "rgba:" with an alpha channel after.
pub(crate) fn parse_color_reply(reply: &str) -> Option<[u8; 3]> {
    let (_, rgb) = reply
        .split_once("rgb:")
        .or_else(|| reply.split_once("rgba:"))?;
    let mut channels = rgb.split(['/', '\x07', '\x1b']);
    let mut channel = || {
        let hex = channels.next()?;
        if !(1..=4).contains(&hex.len()) {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        let max = (1u32 << (4 * hex.len())) - 1;
        Some((value * 255 / max) as u8)
    };
    Some([channel()?, channel()?, channel()?])
}

/// Finds an `OSC <code>;...` color reply inside a possibly batched terminal reply.
fn parse_osc_color(reply: &str, code: &str) -> Option<[u8; 3]> {
    for osc in reply.split("\x1b]").skip(1) {
        let Some((osc_code, rest)) = osc.split_once(';') else {
            continue;
        };
        let value = rest.split(['\x07', '\x1b']).next().unwrap_or(rest);
        if osc_code == code
            && let Some(color) = parse_color_reply(value)
        {
            return Some(color);
        }
    }
    None
}

/// Reads light or dark from a combined `OSC 11` and `CSI ? 996 n` reply.
fn parse_terminal_light(reply: &[u8]) -> Option<bool> {
    let text = String::from_utf8_lossy(reply);
    if let Some(background) = parse_osc_color(&text, "11") {
        return Some(is_light_rgb(background));
    }
    parse_scheme_reply(reply)
}

/// Asks the terminal whether it shows its light or dark theme (`CSI ? 996 n`,
/// which Rex and Ghostty answer); `Some(true)` for light.
pub(crate) fn query_color_scheme() -> Option<bool> {
    parse_scheme_reply(&query_terminal("\x1b[?996n")?)
}

/// Reads "ESC [ ? 997 ; 1 n" (dark) or "; 2 n" (light).
fn parse_scheme_reply(reply: &[u8]) -> Option<bool> {
    let at = reply.windows(5).position(|w| w == b"?997;")?;
    match reply.get(at + 5..at + 7)? {
        b"1n" => Some(false),
        b"2n" => Some(true),
        _ => None,
    }
}

/// Writes `request` and then a primary device attributes request (`CSI c`),
/// which every terminal answers, and in order: the read stops at that
/// answer, so a terminal that ignores `request` costs one round trip, not
/// the whole half-second deadline. Returns what came before the answer.
/// Reads a byte at a time, so no key typed after it is taken.
///
/// On Windows the console hands replies over as input records, and only in
/// VT input mode, so leaf doesn't ask there and takes the fallbacks.
#[cfg(windows)]
pub(crate) fn query_terminal(_request: &str) -> Option<Vec<u8>> {
    None
}

#[cfg(unix)]
pub(crate) fn query_terminal(request: &str) -> Option<Vec<u8>> {
    let mut out = io::stdout();
    out.write_all(request.as_bytes()).ok()?;
    out.write_all(b"\x1b[c").ok()?;
    out.flush().ok()?;
    let mut reply = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        let left = deadline
            .saturating_duration_since(std::time::Instant::now())
            .as_millis() as i32;
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for stdin, polled with a timeout.
        if unsafe { libc::poll(&mut fd, 1, left.max(1)) } <= 0 {
            break;
        }
        let mut byte = 0u8;
        // SAFETY: reads one byte into a stack variable.
        let n = unsafe { libc::read(libc::STDIN_FILENO, (&raw mut byte).cast(), 1) };
        if n <= 0 {
            break;
        }
        reply.push(byte);
        if let Some(at) = device_attributes_at(&reply) {
            reply.truncate(at);
            return Some(reply);
        }
    }
    // No attributes answer: the terminal said nothing, or only part of a reply.
    (!reply.is_empty()).then_some(reply)
}

/// Where the reply ends in a device attributes answer, `ESC [ ? 6 2 ; 2 2 c`.
#[cfg_attr(windows, allow(dead_code))]
fn device_attributes_at(reply: &[u8]) -> Option<usize> {
    if !reply.ends_with(b"c") {
        return None;
    }
    let start = reply.windows(3).rposition(|w| w == b"\x1b[?")?;
    let params = &reply[start + 3..reply.len() - 1];
    params
        .iter()
        .all(|b| b.is_ascii_digit() || *b == b';')
        .then_some(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_reply_ends_at_the_device_attributes_answer() {
        let rex = b"\x1b[?997;2n\x1b[?62;22c";
        assert_eq!(device_attributes_at(rex), Some(9));
        assert_eq!(parse_scheme_reply(&rex[..9]), Some(true));
        // A terminal that ignores the query answers only the attributes.
        assert_eq!(device_attributes_at(b"\x1b[?1;2c"), Some(0));
        assert_eq!(device_attributes_at(b"\x1b[?997;1n"), None);
        assert_eq!(
            device_attributes_at(b"\x1b]11;rgb:ffff/ffff/ffff\x07"),
            None
        );
    }

    #[test]
    fn color_scheme_replies_say_light_or_dark() {
        assert_eq!(parse_scheme_reply(b"\x1b[?997;1n"), Some(false));
        assert_eq!(parse_scheme_reply(b"\x1b[?997;2n"), Some(true));
        assert_eq!(parse_scheme_reply(b"\x1b[?997;3n"), None);
        assert_eq!(parse_scheme_reply(b"\x1b[?62;22c"), None);
    }

    #[test]
    fn background_color_wins_over_a_disagreeing_color_scheme_reply() {
        // Dark OSC 11 background wins even when CSI ? 996 n reports light.
        assert_eq!(
            parse_terminal_light(b"\x1b]11;rgb:0000/0000/0000\x1b\\\x1b[?997;2n"),
            Some(false)
        );
        // Light OSC 11 background wins even when CSI ? 996 n reports dark.
        assert_eq!(
            parse_terminal_light(b"\x1b]11;rgb:f5f5/f6f6/f8f8\x1b\\\x1b[?997;1n"),
            Some(true)
        );
        // Out-of-order replies still read the background color.
        assert_eq!(
            parse_terminal_light(b"\x1b[?997;2n\x1b]11;rgb:1e1e/1e1e/2e2e\x07"),
            Some(false)
        );
        // Terminals without CSI ? 996 n still answer OSC 11.
        assert_eq!(
            parse_terminal_light(b"\x1b]11;rgba:1e/1e/2e/ff\x07"),
            Some(false)
        );
        // Terminals that withhold OSC 11 fall back to CSI ? 996 n.
        assert_eq!(parse_terminal_light(b"\x1b[?997;1n"), Some(false));
        assert_eq!(parse_terminal_light(b"\x1b[?997;2n"), Some(true));
        // Other OSC replies (like OSC 10 foreground) or broken OSC 11 do not override.
        assert_eq!(
            parse_terminal_light(b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\\x1b[?997;1n"),
            Some(false)
        );
        assert_eq!(
            parse_terminal_light(b"\x1b]11;garbage\x07\x1b[?997;1n"),
            Some(false)
        );
        assert_eq!(parse_terminal_light(b""), None);
    }
}
