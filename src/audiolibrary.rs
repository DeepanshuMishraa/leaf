//! The audio player's library: the tracks `leaf play` saved in the cache
//! (`online::library`), listed in a sidebar beside the player. The
//! selection moves with keys or the mouse, and the player plays the
//! selected track in place of the one playing.

use std::path::Path;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use crate::audio::clock;
use crate::audioview::fit;
use crate::online::{self, Kept};

/// Rows each track takes: its title, then its artist and length.
const ROWS: u16 = 2;
/// Rows above the list: the heading and a gap.
const HEAD: u16 = 2;

pub struct Library {
    tracks: Vec<Kept>,
    selected: usize,
    /// The first track shown, kept so the selection stays in view.
    top: usize,
    /// Where the list was drawn last, for the mouse.
    list: Option<Rect>,
}

/// The styles the sidebar draws in, from the player's palette.
pub struct Ink {
    pub text: Style,
    pub dim: Style,
    pub accent: Style,
    pub selected: Style,
}

impl Library {
    /// The saved tracks, with `playing` selected when it's one of them.
    pub fn open(playing: Option<&Path>) -> Library {
        Library::of(online::library(), playing)
    }

    fn of(tracks: Vec<Kept>, playing: Option<&Path>) -> Library {
        let selected = playing
            .and_then(|path| tracks.iter().position(|t| t.path == path))
            .unwrap_or(0);
        Library {
            tracks,
            selected,
            top: 0,
            list: None,
        }
    }

    pub fn selected(&self) -> Option<&Kept> {
        self.tracks.get(self.selected)
    }

    /// Moves the selection by `by` tracks, stopping at either end.
    pub fn move_by(&mut self, by: isize) {
        let last = self.tracks.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(by).min(last);
    }

    pub fn first(&mut self) {
        self.selected = 0;
    }

    pub fn last(&mut self) {
        self.selected = self.tracks.len().saturating_sub(1);
    }

    /// Whether the list was drawn over this cell.
    pub fn contains(&self, column: u16, row: u16) -> bool {
        self.list.is_some_and(|list| {
            (list.x..list.right()).contains(&column) && (list.y..list.bottom()).contains(&row)
        })
    }

    /// Selects the track drawn at `row` (a screen row), when there is one.
    pub fn select_at(&mut self, column: u16, row: u16) -> Option<&Kept> {
        let list = self.list.filter(|_| self.contains(column, row))?;
        let index = self.top + usize::from((row - list.y) / ROWS);
        (index < self.tracks.len()).then(|| {
            self.selected = index;
            &self.tracks[index]
        })
    }

    /// Draws the sidebar into `area`, its right column a divider; `playing`
    /// marks the track playing now, and `footer` names the keys.
    pub fn draw(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        ink: &Ink,
        playing: Option<&Path>,
        footer: &str,
    ) {
        for row in area.y..area.bottom() {
            buf.set_string(area.right().saturating_sub(1), row, "│", ink.dim);
        }
        let x = area.x + 2;
        let room = usize::from(area.width.saturating_sub(5));
        if room < 8 || area.height < HEAD + ROWS + 2 {
            return;
        }
        buf.set_string(x, area.y + 1, "Library", ink.text);
        let count = self.tracks.len().to_string();
        buf.set_string(
            area.right().saturating_sub(3 + count.width() as u16),
            area.y + 1,
            &count,
            ink.dim,
        );
        let list = Rect::new(
            area.x,
            area.y + 1 + HEAD,
            area.width.saturating_sub(1),
            area.height.saturating_sub(HEAD + 3),
        );
        self.list = Some(list);
        buf.set_string(x, area.bottom() - 1, fit(footer, room), ink.dim);
        if self.tracks.is_empty() {
            let lines = [
                "Nothing saved yet.",
                "Tracks from `leaf play`",
                "are kept here.",
            ];
            for (i, line) in lines.iter().enumerate() {
                buf.set_string(x, list.y + i as u16, fit(line, room), ink.dim);
            }
            return;
        }
        let shown = usize::from(list.height / ROWS).max(1);
        self.top = scrolled(self.top, self.selected, shown);
        for (i, track) in self.tracks.iter().enumerate().skip(self.top).take(shown) {
            let y = list.y + (i - self.top) as u16 * ROWS;
            let is_playing = playing == Some(track.path.as_path());
            let title_style = match (i == self.selected, is_playing) {
                (true, _) => ink.selected,
                (false, true) => ink.accent,
                (false, false) => ink.text,
            };
            if i == self.selected {
                buf.set_string(area.x, y, "▎", ink.accent);
                buf.set_string(area.x, y + 1, "▎", ink.accent);
            }
            let mark = if is_playing { "♪ " } else { "" };
            let title = format!("{mark}{}", track.meta.title);
            buf.set_string(x, y, fit(&title, room), title_style);
            let length = track.meta.duration.map(clock).unwrap_or_default();
            let artist_room = room.saturating_sub(length.width() + 2);
            let artist = track.meta.artist.as_deref().unwrap_or("");
            buf.set_string(x, y + 1, fit(artist, artist_room), ink.dim);
            buf.set_string(x + (room - length.width()) as u16, y + 1, &length, ink.dim);
        }
    }
}

/// The first of `shown` tracks to draw so `selected` is in view, moving
/// `top` as little as it can.
fn scrolled(top: usize, selected: usize, shown: usize) -> usize {
    if selected < top {
        selected
    } else if selected >= top + shown {
        selected + 1 - shown
    } else {
        top
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::online::Meta;
    use std::path::PathBuf;

    fn kept(id: &str) -> Kept {
        Kept {
            path: PathBuf::from(format!("/cache/{id}.m4a")),
            meta: Meta {
                id: id.into(),
                title: format!("Song {id}"),
                artist: Some("Someone".into()),
                duration: Some(200.0),
            },
        }
    }

    fn library(playing: Option<&str>) -> Library {
        let tracks = ["a", "b", "c", "d"].map(kept).to_vec();
        let playing = playing.map(|id| PathBuf::from(format!("/cache/{id}.m4a")));
        Library::of(tracks, playing.as_deref())
    }

    #[test]
    fn the_track_playing_is_selected_when_the_library_opens() {
        assert_eq!(library(Some("c")).selected().unwrap().meta.id, "c");
        assert_eq!(library(None).selected().unwrap().meta.id, "a");
        assert_eq!(library(Some("elsewhere")).selected().unwrap().meta.id, "a");
    }

    #[test]
    fn the_selection_stops_at_either_end() {
        let mut library = library(None);
        library.move_by(-1);
        assert_eq!(library.selected, 0);
        library.move_by(10);
        assert_eq!(library.selected, 3);
        library.first();
        assert_eq!(library.selected, 0);
        library.last();
        assert_eq!(library.selected, 3);
        let mut empty = Library::of(Vec::new(), None);
        empty.move_by(1);
        assert!(empty.selected().is_none());
    }

    #[test]
    fn the_list_scrolls_just_enough_to_show_the_selection() {
        assert_eq!(scrolled(0, 2, 3), 0);
        assert_eq!(scrolled(0, 3, 3), 1);
        assert_eq!(scrolled(4, 2, 3), 2);
    }

    #[test]
    fn a_click_on_a_drawn_track_selects_it() {
        let mut library = library(None);
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 20));
        let ink = Ink {
            text: Style::default(),
            dim: Style::default(),
            accent: Style::default(),
            selected: Style::default(),
        };
        library.draw(buf.area, &mut buf, &ink, None, "enter play");
        let list = library.list.unwrap();
        let picked = library.select_at(5, list.y + ROWS + 1).unwrap();
        assert_eq!(picked.meta.id, "b");
        assert!(library.select_at(5, 0).is_none());
        let screen: String = buf.content.iter().map(|c| c.symbol()).collect();
        assert!(
            screen.contains("Song a") && screen.contains("3:20"),
            "{screen}"
        );
    }
}
