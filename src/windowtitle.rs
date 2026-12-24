//! Names the terminal's window, which is its tab in most terminals. Views
//! name it after documents, songs, files and pages, so every view goes
//! through here, and `clippy.toml` warns about crossterm's own `SetTitle`.

use std::fmt::Display;

use crossterm::terminal::SetTitle;

/// The command that names the window `title`, without its control characters.
/// The terminal reads the name until a control character ends it, so one in
/// the title would leave the rest to be read as commands.
#[allow(clippy::disallowed_methods)]
pub(crate) fn window_title(title: impl Display) -> SetTitle<String> {
    let mut title = title.to_string();
    title.retain(|c| !c.is_control());
    SetTitle(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::Command;

    fn written(title: &str) -> String {
        let mut out = String::new();
        window_title(title).write_ansi(&mut out).unwrap();
        out
    }

    #[test]
    fn a_title_keeps_its_text_and_loses_every_control_character() {
        assert_eq!(written("♪ Café: 日本語"), "\x1b]0;♪ Café: 日本語\x07");
        let controls = ('\0'..='\x1f').chain('\x7f'..='\u{9f}');
        for control in controls {
            assert_eq!(
                written(&format!("one{control}two")),
                "\x1b]0;onetwo\x07",
                "{control:?}"
            );
        }
    }
}
