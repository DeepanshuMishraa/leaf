//! Asks the terminal to tell modified keys apart, the first level of the
//! kitty keyboard protocol, so `shift+enter` reaches a text box as its own key
//! instead of a plain `enter`, and `alt` and `cmd` arrive with the arrows. A
//! terminal without the protocol keeps sending the old codes, so the boxes
//! also take `alt+enter` and `ctrl+j`, and the hints name `alt+enter` there.
//!
//! The views that hold a text box call `enhance` after `ratatui::init` and
//! `restore` before `ratatui::restore`. A panic skips those calls, so the
//! first `enhance` that turns the protocol on also sets a panic hook that
//! calls `restore` and then the hook before it. That pops the setting on the
//! alternate screen, where it was pushed, before ratatui's hook leaves it.

use std::io;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;

static ENHANCED: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK: Once = Once::new();

/// Turns the protocol on when the terminal says it has it.
pub fn enhance() -> io::Result<()> {
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
        execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        ENHANCED.store(true, Ordering::Relaxed);
        PANIC_HOOK.call_once(|| {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                restore();
                previous(info);
            }));
        });
    }
    Ok(())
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
