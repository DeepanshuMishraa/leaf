//! Reads terminal replies for the reader and native viewers.

#[cfg(unix)]
use std::io::{self, Write};
#[cfg(unix)]
use std::time::Duration;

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
}
