//! Asks the terminal to tell modified keys apart, the first level of the
//! kitty keyboard protocol, so `shift+enter` reaches a text box as its own key
//! instead of a plain `enter`, and `alt` and `cmd` arrive with the arrows. A
//! terminal without the protocol keeps sending the old codes, so the boxes
//! also take `alt+enter` and `ctrl+j`, and the hints name `alt+enter` there.
//!
//! The views that hold a text box call `enhance` after `ratatui::init` and
//! `restore` before `ratatui::restore`. A panic skips those calls, so each
//! `enhance` that turns the protocol on also sets a panic hook that calls
//! `restore` and then the hook before it. That pops the setting on the
//! alternate screen, where it was pushed, before ratatui's hook leaves it,
//! even when a view started ratatui again after the first `enhance`.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;

static ENHANCED: AtomicBool = AtomicBool::new(false);

/// Turns the protocol on when the terminal says it has it.
pub fn enhance() -> io::Result<()> {
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
        execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        ENHANCED.store(true, Ordering::Relaxed);
        // Set on every turn on, so it runs ahead of the hook of any ratatui
        // started since. The older copies find nothing left to pop.
        run_first_on_panic(restore);
    }
    Ok(())
}

/// Wraps the panic hook so `first` runs before every hook set until now.
fn run_first_on_panic(first: fn()) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        first();
        previous(info);
    }));
}

pub fn restore() {
    if ENHANCED.swap(false, Ordering::Relaxed) {
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
}

/// The key a hint names for a new line in a text box.
pub fn newline() -> &'static str {
    if ENHANCED.load(Ordering::Relaxed) {
        "shift+enter"
    } else {
        "alt+enter"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ORDER: Mutex<Vec<&str>> = Mutex::new(Vec::new());

    fn note(what: &'static str) {
        ORDER.lock().unwrap_or_else(|e| e.into_inner()).push(what);
    }

    #[test]
    fn the_restore_hook_runs_ahead_of_a_terminal_started_again() {
        let original = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| note("first terminal")));
        run_first_on_panic(|| note("keyboard"));
        // A second terminal wraps the hook, as `ratatui::init` does.
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            note("second terminal");
            previous(info);
        }));
        run_first_on_panic(|| note("keyboard"));
        let _ = std::panic::catch_unwind(|| panic!("a test panic"));
        std::panic::set_hook(original);
        let order = ORDER.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(
            order,
            ["keyboard", "second terminal", "keyboard", "first terminal"]
        );
    }
}
