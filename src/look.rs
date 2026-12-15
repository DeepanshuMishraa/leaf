//! How a running leaf's screens look: the theme's colors, followed as the
//! theme changes, and whether the dither UI is on, picked up when `leaf ui`
//! or Rex's palette switches it in another process.

use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::art::Ink;
use crate::progress::{Store, Ui};
use crate::scheme::{self, Colors, Scheme};

pub struct Look {
    scheme: Scheme,
    colors: Colors,
    ui: Ui,
    store: Option<Rc<Store>>,
    reader_font: Option<Option<String>>,
    reader_font_rev: u64,
    checked: Instant,
}

impl Look {
    /// The theme and the saved UI. Asks the terminal, so call it once the
    /// screen is in raw mode.
    pub fn detect() -> Self {
        let (scheme, colors) = Scheme::detect();
        let store = settings();
        let ui = store
            .as_ref()
            .and_then(|store| store.load_ui().ok())
            .unwrap_or_default();
        Look {
            scheme,
            colors,
            ui,
            store: store.map(Rc::new),
            reader_font: None,
            reader_font_rev: 0,
            checked: Instant::now(),
        }
    }

    pub fn store(&mut self) -> Option<Rc<Store>> {
        self.store_with(settings)
    }

    fn store_with(&mut self, open: impl FnOnce() -> Option<Store>) -> Option<Rc<Store>> {
        if self.store.is_none() {
            self.store = open().map(Rc::new);
        }
        self.store.clone()
    }

    pub fn watch_reader_font(&mut self) {
        self.reader_font = Some(
            self.store
                .as_ref()
                .and_then(|s| s.load_reader_font().ok().flatten()),
        );
        self.reader_font_rev = self
            .store
            .as_ref()
            .and_then(|s| s.load_reader_font_rev().ok())
            .unwrap_or(0);
    }

    pub fn reader_font(&self) -> Option<&str> {
        self.reader_font.as_ref()?.as_deref()
    }

    pub fn reader_font_rev(&self) -> u64 {
        self.reader_font_rev
    }

    pub fn colors(&self) -> Colors {
        self.colors
    }

    #[cfg(test)]
    pub(crate) fn set_test_colors(&mut self, colors: Colors) {
        self.colors = colors;
    }

    #[cfg(test)]
    pub(crate) fn set_test_store(&mut self, store: Store) {
        self.store = Some(Rc::new(store));
    }

    /// The dither's tints, or `None` when the classic UI is on.
    pub fn ink(&self) -> Option<Ink> {
        match self.ui {
            Ui::Dither => Some(Ink::of_colors(self.colors)),
            Ui::Classic => None,
        }
    }

    /// Reads the UI setting and the theme again once `scheme::EVERY` has
    /// passed. A terminal's theme is asked for only when `idle`: its reply
    /// comes on stdin, which would swallow a key typed meanwhile; Rex's is
    /// read from a file, so it's followed even while the mouse moves. True
    /// when either changed, so the screen is drawn again.
    pub fn refresh(&mut self, idle: bool) -> bool {
        let mut changed = false;
        if !idle && self.scheme.asks_terminal() {
            // Not now: wait a full turn, or `due` would stay at zero.
            if self.scheme.due() == Some(Duration::ZERO) {
                self.scheme.defer();
            }
        } else if let Some(colors) = self.scheme.refresh() {
            changed |= colors != self.colors;
            self.colors = colors;
        }
        if self.checked.elapsed() >= self.every() {
            self.checked = Instant::now();
            if let Some(ui) = self.store.as_ref().and_then(|s| s.load_ui().ok()) {
                changed |= ui != self.ui;
                self.ui = ui;
            }
            if let Some(current) = &mut self.reader_font
                && let Some(store) = &self.store
                && let Ok(font) = store.load_reader_font()
            {
                let rev = store.load_reader_font_rev().unwrap_or(self.reader_font_rev);
                changed |= *current != font || rev != self.reader_font_rev;
                *current = font;
                self.reader_font_rev = rev;
            }
        }
        changed
    }

    /// How often the settings are read again. A reader follows its font
    /// closely, so `leaf font --pick` previews a font while it's highlighted.
    fn every(&self) -> Duration {
        if self.reader_font.is_some() {
            scheme::REX_EVERY
        } else {
            scheme::EVERY
        }
    }

    /// How long an event loop may sleep before something here is due again.
    pub fn due(&self) -> Duration {
        let setting = self.every().saturating_sub(self.checked.elapsed());
        self.scheme
            .due()
            .map_or(setting, |theme| theme.min(setting))
    }
}

/// The settings store, read-only in spirit; tests never touch the real one.
#[cfg(not(test))]
fn settings() -> Option<Store> {
    Store::open(&crate::progress::default_path()).ok()
}

#[cfg(test)]
fn settings() -> Option<Store> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_retry_a_failed_open_and_share_the_first_store_that_works() {
        let mut look = Look::detect();
        assert!(look.store_with(|| None).is_none());
        let recovered = look
            .store_with(|| Store::open(std::path::Path::new(":memory:")).ok())
            .unwrap();
        recovered.save_seen_version("older").unwrap();
        assert!(crate::news::News::unseen(look.store().as_deref()).is_some());
        let shared = look
            .store_with(|| panic!("opened the store twice"))
            .unwrap();
        assert!(Rc::ptr_eq(&recovered, &shared));
        assert!(crate::news::News::unseen(Some(&shared)).is_none());
    }

    #[test]
    fn classic_draws_until_dither_is_picked() {
        let mut look = Look::detect();
        assert!(look.ink().is_none());
        look.ui = Ui::Dither;
        assert!(look.ink().is_some());
        look.ui = Ui::Classic;
        assert!(look.due() <= scheme::EVERY);
        assert!(!look.refresh(true), "nothing changed");
    }

    #[test]
    fn reselecting_the_same_font_triggers_a_refresh() {
        let path =
            std::env::temp_dir().join(format!("leaf-look-font-reselect-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let writer = Store::open(&path).unwrap();
        writer.save_reader_font(Some("Missing Font")).unwrap();

        let mut look = Look::detect();
        look.set_test_store(Store::open(&path).unwrap());
        look.watch_reader_font();
        assert_eq!(look.reader_font(), Some("Missing Font"));
        let first_rev = look.reader_font_rev();

        look.checked = Instant::now() - scheme::EVERY;
        assert!(!look.refresh(true));

        writer.save_reader_font(Some("Missing Font")).unwrap();
        look.checked = Instant::now() - scheme::EVERY;
        assert!(look.refresh(true));
        assert_eq!(look.reader_font(), Some("Missing Font"));
        assert_eq!(look.reader_font_rev(), first_rev + 1);
        drop(look);
        drop(writer);
        let _ = std::fs::remove_file(&path);
    }
}
