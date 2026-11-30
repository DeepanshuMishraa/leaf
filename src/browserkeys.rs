//! What `leaf browser` does from a key, and the keys it does it from until
//! `[keys.browser]` in `config.toml` says otherwise. Every other key goes to
//! the page, so these use `ctrl` and `alt`, which pages rarely need.

use crate::keymap::actions;

actions! {
    pub enum BrowserAction in "browser", "The browser drawn in the terminal (leaf browser)" {
        Quit = "quit" ["ctrl+q", "ctrl+c"] "close the browser",
        Address = "address" ["ctrl+l"] "type an address or a search",
        Back = "back" ["alt+left"] "go back",
        Forward = "forward" ["alt+right"] "go forward",
        Reload = "reload" ["ctrl+r"] "reload, or stop loading",
        Point = "point" ["alt+p"] "point at part of the page to ask your agent about it",
        Copy = "copy" ["alt+c"] "copy the text selected on the page",
        ZoomIn = "zoom_in" ["alt+="] "zoom in",
        ZoomOut = "zoom_out" ["alt+-"] "zoom out",
        ZoomReset = "zoom_reset" ["alt+0"] "actual size",
    }
}
