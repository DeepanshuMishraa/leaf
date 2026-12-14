//! Installed reader fonts and the preference shared by the CLI and Rex.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::io;
use std::process::ExitCode;

use crossterm::event::{self, Event, KeyEventKind};
use parley::FontContext;

use crate::palette::Item;
use crate::popover::{self, Edit, Row, Section};
use crate::progress::{self, Store};
use crate::textbox::TextBox;

const TERMINAL: &str = "terminal";
const TERMINAL_LABEL: &str = "Use terminal font";
const USAGE: &str = "Usage: leaf font list | select <family or ID> | reset | --pick";

thread_local! {
    pub(crate) static FONTS: RefCell<FontContext> = RefCell::new(FontContext::new());
}

#[derive(Debug, PartialEq, Eq)]
struct Family {
    name: String,
    id: String,
}

impl Family {
    fn new(name: &str) -> Self {
        let mut id = String::new();
        for byte in name.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => {
                    id.push(char::from(byte.to_ascii_lowercase()));
                }
                b' ' => id.push('-'),
                _ => {
                    let _ = write!(id, "%{byte:02x}");
                }
            }
        }
        if id == TERMINAL {
            id = "%74erminal".to_owned();
        }
        Self {
            name: name.into(),
            id,
        }
    }
}

fn installed() -> Vec<Family> {
    FONTS.with_borrow_mut(|fonts| {
        // Family IDs group localized names together. Core Text also exposes
        // private fallback and interface families, whose names start with a dot.
        let ids: Vec<_> = fonts.collection.family_ids().collect();
        let mut names: Vec<_> = ids
            .into_iter()
            .filter_map(|id| {
                fonts
                    .collection
                    .family_name(id)
                    .filter(|name| !name.starts_with('.') && !name.trim().is_empty())
                    .map(Family::new)
            })
            .collect();
        names.sort_by_cached_key(|family| family.name.to_lowercase());
        names.dedup_by(|a, b| a.id == b.id);
        names
    })
}

pub fn available(name: &str) -> bool {
    FONTS.with_borrow_mut(|fonts| {
        if fonts.collection.family_id(name).is_none() {
            // Fontique's collection caches system fonts at creation and ignores
            // later load_system_fonts calls, so rebuild it when a family is missing.
            *fonts = FontContext::new();
        }
        fonts.collection.family_id(name).is_some()
    })
}

fn resolve<'a>(families: &'a [Family], input: &str) -> Option<&'a Family> {
    families
        .iter()
        .find(|family| family.id == input || family.name == input)
        .or_else(|| {
            families
                .iter()
                .find(|family| family.name.eq_ignore_ascii_case(input))
        })
}

fn items(current: Option<&str>) -> Vec<Item> {
    std::iter::once(Item {
        id: TERMINAL.into(),
        title: TERMINAL_LABEL.into(),
        subtitle: String::new(),
        icon: "terminal",
        detail: if current.is_none() {
            "✓".into()
        } else {
            String::new()
        },
    })
    .chain(installed().into_iter().map(|family| Item {
        detail: if current == Some(family.name.as_str()) {
            "✓".into()
        } else {
            String::new()
        },
        title: family.name,
        id: family.id,
        subtitle: String::new(),
        icon: "",
    }))
    .collect()
}

fn list(current: Option<&str>, json: bool) -> ExitCode {
    let items = items(current);
    if json {
        return crate::print_json(&items);
    }
    for item in items {
        let mark = if item.detail.is_empty() { " " } else { "*" };
        println!("{mark} {}\t{}", item.id, item.title);
    }
    if let Some(family) = current.filter(|name| !available(name)) {
        eprintln!(
            "leaf: {family} is saved but isn't installed. The reader uses the terminal font."
        );
    }
    ExitCode::SUCCESS
}

/// The items whose name or ID contains what's typed, ignoring case.
fn matching<'a>(items: &'a [Item], typed: &str) -> Vec<&'a Item> {
    let query = typed.trim().to_lowercase();
    items
        .iter()
        .filter(|item| item.title.to_lowercase().contains(&query) || item.id.contains(&query))
        .collect()
}

/// Asks for a font. `highlighted` hears each item the highlight moves to, so
/// open readers can show it before it's chosen.
fn pick(items: &[Item], mut highlighted: impl FnMut(&Item)) -> io::Result<Option<&Item>> {
    let mut terminal = ratatui::init();
    let mut typed = TextBox::default();
    let mut selected = items
        .iter()
        .position(|item| !item.detail.is_empty())
        .unwrap_or(0);
    let mut shown = items.get(selected).map(|item| item.id.as_str());
    let result = (|| loop {
        let matches = matching(items, &typed.text());
        selected = selected.min(matches.len().saturating_sub(1));
        let section = Section {
            title: String::new(),
            rows: matches
                .iter()
                .map(|item| Row {
                    icon: "",
                    label: item.title.clone(),
                    detail: String::new(),
                    checked: !item.detail.is_empty(),
                })
                .collect(),
        };
        terminal.draw(|frame| {
            popover::draw(
                frame,
                &popover::View {
                    chip: "Reader font",
                    typed: &typed,
                    placeholder: "Search installed fonts…",
                    sections: &[section],
                    selected,
                    empty: "No installed font matches.",
                    footer: "enter use this font · esc keep the old one",
                },
            )
        })?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match popover::edit(
            key.code,
            key.modifiers,
            &mut typed,
            &mut selected,
            matches.len(),
        ) {
            Edit::Quit => return Ok(None),
            Edit::Choose if !matches.is_empty() => return Ok(matches.get(selected).copied()),
            _ => {}
        }
        // The filter changed with the key, so match again before reading the highlight.
        let matches = matching(items, &typed.text());
        let now = matches.get(selected.min(matches.len().saturating_sub(1)));
        if let Some(item) = now
            && shown != Some(item.id.as_str())
        {
            shown = Some(item.id.as_str());
            highlighted(item);
        }
    })();
    ratatui::restore();
    result
}

pub fn command(args: &[String]) -> ExitCode {
    if args == ["--pick"] {
        return pick_command();
    }
    let json = match args {
        [action] if action == "list" || action == "reset" => false,
        [flag] if flag == "--list" => true,
        [action, flag] if action == "list" && flag == "--json" => true,
        [action, _] if action == "select" => false,
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = (|| {
        let store = Store::open(&progress::default_path())?;
        if args[0] == "list" || args[0] == "--list" {
            return Ok(list(store.load_reader_font()?.as_deref(), json));
        }
        let families;
        let family = match args.get(1).map(String::as_str) {
            None | Some(TERMINAL) => None,
            Some(input) => {
                families = installed();
                let Some(family) = resolve(&families, input) else {
                    eprintln!(
                        "leaf: {input} isn't an installed font. Run leaf font list for names and IDs."
                    );
                    return Ok(ExitCode::from(2));
                };
                Some(family.name.as_str())
            }
        };
        store.save_reader_font(family)?;
        if let Some(family) = family {
            println!("Reader font: {family}");
        } else {
            println!("Reader font: terminal");
        }
        Ok::<_, progress::StoreFailed>(ExitCode::SUCCESS)
    })();
    result.unwrap_or_else(|error| {
        eprintln!("leaf: {error}");
        ExitCode::FAILURE
    })
}

fn pick_command() -> ExitCode {
    let outcome = (|| {
        let store = Store::open(&progress::default_path())?;
        let saved = store.load_reader_font()?;
        let items = items(saved.as_deref());
        let family = |item: &Item| (item.id != TERMINAL).then(|| item.title.clone());
        // Open readers follow the setting, so saving the highlighted font previews it.
        let mut previewed = false;
        let mut failed = None;
        let picked = pick(&items, |item| {
            previewed = true;
            if let Err(error) = store.save_reader_font(family(item).as_deref()) {
                failed.get_or_insert(error);
            }
        });
        let outcome: Result<(), Box<dyn std::error::Error>> = match (picked, failed) {
            (Ok(Some(item)), None) => {
                return store
                    .save_reader_font(family(item).as_deref())
                    .map_err(Into::into);
            }
            (Ok(None), None) => Ok(()),
            (Err(error), _) => Err(error.into()),
            (Ok(_), Some(error)) => Err(error.into()),
        };
        // Cancelled or failed: a preview must not outlive the picker.
        if previewed && let Err(error) = store.save_reader_font(saved.as_deref()) {
            let kept = saved.as_deref().unwrap_or("terminal");
            return Err(format!(
                "{error}. Open readers may still show a previewed font. Run `leaf font select {kept}` to restore it."
            )
            .into());
        }
        outcome
    })();
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_can_be_selected_by_name_or_stable_id() {
        let families = [
            Family::new("IBM Plex Serif"),
            Family::new("IBM-Plex Serif"),
            Family::new("Terminal"),
        ];
        assert_eq!(families[0].id, "ibm-plex-serif");
        assert_eq!(resolve(&families, "IBM Plex Serif"), Some(&families[0]));
        assert_eq!(resolve(&families, "ibm-plex-serif"), Some(&families[0]));
        assert_eq!(resolve(&families, "ibm%2dplex-serif"), Some(&families[1]));
        assert_ne!(families[2].id, TERMINAL);
    }
}
