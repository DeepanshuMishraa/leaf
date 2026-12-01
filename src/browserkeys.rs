//! What `leaf browser` does from a key, and the keys it does it from until
//! `[keys.browser]` in `config.toml` says otherwise. The browser's own `cmd`
//! shortcuts work when the terminal passes `cmd` on; these are for the keys
//! a terminal keeps for itself (Rex's `cmd+a`, `cmd+c`) and for terminals
//! that don't report `cmd` at all. Every other key goes to the page.

use crate::keymap::actions;

actions! {
    pub enum BrowserAction in "browser", "The browser drawn in the terminal (leaf browser)" {
        Quit = "quit" ["ctrl+q", "ctrl+c"] "close the browser",
        Address = "address" ["ctrl+l"] "type an address or a search (cmd+l)",
        Reload = "reload" ["ctrl+r"] "reload (cmd+r)",
        Back = "back" ["alt+left"] "go back (cmd+[)",
        Forward = "forward" ["alt+right"] "go forward (cmd+])",
        Find = "find" ["ctrl+f"] "find on the page (cmd+f)",
        Point = "point" ["alt+p"] "point at part of the page to ask your agent about it (shift+cmd+c)",
        SelectAll = "select_all" ["alt+a"] "select all (cmd+a)",
        Copy = "copy" ["alt+c"] "copy, to the clipboard of the device you're on (cmd+c)",
        Cut = "cut" ["alt+x"] "cut (cmd+x)",
        Undo = "undo" ["alt+z"] "undo (cmd+z)",
        ZoomIn = "zoom_in" ["alt+="] "zoom in (cmd+=)",
        ZoomOut = "zoom_out" ["alt+-"] "zoom out (cmd+-)",
        ZoomReset = "zoom_reset" ["alt+0"] "actual size (cmd+0)",
    }
}

impl BrowserAction {
    /// The browser shortcut the action stands for, as the key and the
    /// modifiers to send; `None` for what leaf does itself.
    pub fn shortcut(self) -> Option<(&'static str, &'static [&'static str])> {
        const CMD: &[&str] = &["cmd"];
        Some(match self {
            BrowserAction::Quit => return None,
            BrowserAction::Address => ("l", CMD),
            BrowserAction::Reload => ("r", CMD),
            BrowserAction::Back => ("[", CMD),
            BrowserAction::Forward => ("]", CMD),
            BrowserAction::Find => ("f", CMD),
            BrowserAction::Point => ("c", &["shift", "cmd"]),
            BrowserAction::SelectAll => ("a", CMD),
            BrowserAction::Copy => ("c", CMD),
            BrowserAction::Cut => ("x", CMD),
            BrowserAction::Undo => ("z", CMD),
            BrowserAction::ZoomIn => ("=", CMD),
            BrowserAction::ZoomOut => ("-", CMD),
            BrowserAction::ZoomReset => ("0", CMD),
        })
    }
}
