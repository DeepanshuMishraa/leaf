//! The host's extension picker, shared by the terminal and remote Rex panes.

use std::io::{self, IsTerminal};
use std::process::Command;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use super::{Catalog, Row, State, Store, builtin, catalog, prompt, rows};
use crate::popover::{self, Edit, Section};
use crate::textbox::TextBox;

#[derive(Default)]
struct Search {
    typed: TextBox,
    selected: usize,
}

impl Search {
    fn complete(&mut self, items: &[Row], id: &str, run: bool) {
        self.typed = TextBox::with(id);
        self.selected = listing(items, id, run)
            .1
            .iter()
            .position(|item| item.id == id)
            .unwrap_or_default();
    }
}

enum Choice<'a> {
    Action(&'static str, &'a str),
    Refresh,
    Close,
}

fn listing<'a, 's>(
    items: &'s [Row<'a>],
    query: &str,
    run: bool,
) -> (Vec<Section>, Vec<&'s Row<'a>>) {
    let query = query.trim().to_lowercase();
    let mut groups = Vec::new();
    let mut matches = Vec::new();
    for (kind, title) in [("community", "Community"), ("builtin", "Built-in")] {
        let mut rows = Vec::new();
        for item in items {
            if item.kind != kind
                || (run && (kind != "community" || !item.enabled))
                || ![item.id, item.description, item.author, item.status, title]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
            {
                continue;
            }
            matches.push(item);
            rows.push(popover::Row {
                icon: "",
                label: format!("{:<12}  {}", item.id, item.description),
                detail: format!(" {} ", item.status),
                checked: item.enabled,
            });
        }
        groups.push(Section {
            title: format!("{title} · {}", rows.len()),
            rows,
        });
    }
    (groups, matches)
}

fn actions(row: &Row, state: &State, index: Option<&Catalog>) -> Vec<(&'static str, &'static str)> {
    let mut choices = Vec::new();
    let id = row.id;
    if row.kind == "community" && row.enabled {
        choices.push(("run", "Run"));
    }
    choices.push(("info", "Show details"));
    if !row.installed {
        if matches!(row.status, "available" | "deprecated") {
            choices.push(("install", "Install"));
        }
        return choices;
    }
    if row.enabled {
        choices.push(("disable", "Disable"));
    } else if row.status == "disabled" {
        choices.push(("enable", "Enable"));
    }
    if state
        .packages
        .get(id)
        .is_some_and(|p| p.source.is_some() && p.check_name().is_ok())
        && index
            .and_then(|c| c.find(id))
            .is_none_or(|l| l.artifact().is_ok())
    {
        choices.push(("update", "Check for an update"));
    }
    if state
        .previous
        .get(id)
        .is_some_and(|p| p.allowed(index).is_ok())
    {
        choices.push(("rollback", "Restore previous version"));
    }
    // `remove` takes an extension before the feature that took its name, so
    // only the extension's row offers it while both are here.
    if row.kind == "community"
        || !(state.packages.contains_key(id) || builtin::find(id).is_some_and(|f| f.linked()))
    {
        choices.push(("remove", "Remove…"));
    }
    choices
}

fn pick<'a>(
    terminal: &mut ratatui::DefaultTerminal,
    search: &mut Search,
    items: &[Row<'a>],
    state: &State,
    index: Option<&Catalog>,
    run: bool,
) -> io::Result<Choice<'a>> {
    let mut submenu: Option<Search> = None;
    loop {
        let (mut sections, matches) = listing(items, &search.typed.text(), run);
        search.selected = search.selected.min(matches.len().saturating_sub(1));
        let row = matches.get(search.selected).copied();
        let mut options = Vec::new();
        let in_menu = submenu.is_some();
        let (active, chip, footer) = if let (Some(menu), Some(item)) = (&mut submenu, row) {
            let filter = menu.typed.text().to_lowercase();
            options = actions(item, state, index);
            options
                .retain(|(op, name)| op.contains(&filter) || name.to_lowercase().contains(&filter));
            sections = vec![Section {
                title: format!("{} · {} · {}", item.author, item.version, item.status),
                rows: options
                    .iter()
                    .map(|(op, label)| popover::Row {
                        icon: "",
                        label: label.to_string(),
                        detail: format!("leaf extension {op} {}  ", item.id),
                        checked: false,
                    })
                    .collect(),
            }];
            (menu, item.id, "↑↓ move · enter choose · esc back")
        } else if run {
            (
                &mut *search,
                "Run extension",
                "↑↓ move · enter run · esc close",
            )
        } else {
            (
                &mut *search,
                "Extensions",
                "↑↓ move · enter actions · ctrl+r refresh · esc close",
            )
        };
        let count = if in_menu {
            options.len()
        } else {
            matches.len()
        };
        active.selected = active.selected.min(count.saturating_sub(1));
        terminal.draw(|f| {
            popover::draw(
                f,
                &popover::View {
                    chip,
                    typed: &active.typed,
                    placeholder: if in_menu {
                        "Search actions…"
                    } else {
                        "Search by name, author or status…"
                    },
                    sections: &sections,
                    selected: active.selected,
                    empty: "No matches.",
                    footer,
                },
            )
        })?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if !run
            && !in_menu
            && key.code == KeyCode::Char('r')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Ok(Choice::Refresh);
        }
        match popover::edit(
            key.code,
            key.modifiers,
            &mut active.typed,
            &mut active.selected,
            count,
        ) {
            Edit::Quit if in_menu => submenu = None,
            Edit::Quit => return Ok(Choice::Close),
            Edit::Complete if !in_menu => {
                if let Some(item) = row {
                    search.complete(items, item.id, run);
                }
            }
            Edit::Choose => {
                let Some(item) = row else { continue };
                if run {
                    return Ok(Choice::Action("run", item.id));
                }
                if !in_menu {
                    submenu = Some(Search::default());
                } else if let Some(&(op, _)) = options.get(active.selected) {
                    return Ok(Choice::Action(op, item.id));
                }
            }
            _ => {}
        }
    }
}

fn choose<'a>(
    search: &mut Search,
    state: &'a State,
    index: Option<&'a Catalog>,
    run: bool,
) -> Result<Choice<'a>, String> {
    let items = rows(state, index, run);
    if run && !items.iter().any(|r| r.kind == "community" && r.enabled) {
        return Err("no community extensions are enabled. Run `leaf extension manage`.".into());
    }
    let result =
        ratatui::try_init().and_then(|mut term| pick(&mut term, search, &items, state, index, run));
    ratatui::restore();
    result.map_err(|e| {
        format!("couldn't show the extension picker ({e}). Run `leaf extension list`.")
    })
}

pub(super) fn run(store: &Store) -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(
            "name an extension with `leaf extension run <id>` or use a terminal to pick one."
                .into(),
        );
    }
    let state = store.load()?;
    let index = catalog(store, true, true);
    if let Choice::Action(_, id) = choose(&mut Search::default(), &state, index.as_ref(), true)? {
        super::run(store, id, &[])?;
    }
    Ok(())
}

pub(super) fn manage(store: &Store) -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("open a terminal and run `leaf extension manage`.".into());
    }
    let leaf = crate::executable().map_err(|e| e.to_string())?;
    let mut search = Search::default();
    let mut refresh = store
        .catalog_key
        .as_ref()
        .is_some_and(|key| !key.is_empty());
    loop {
        let state = store.load()?;
        let index = catalog(store, !refresh, true);
        refresh = false;
        match choose(&mut search, &state, index.as_ref(), false)? {
            Choice::Close => return Ok(()),
            Choice::Refresh => refresh = true,
            Choice::Action(op, id) => {
                if op == "remove" {
                    let answer = prompt(&format!("Remove {id} and its installed copies? [y/N] "))?;
                    if !matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes") {
                        continue;
                    }
                }
                let mut command = Command::new(&leaf);
                command.args(["extension", op, id]);
                if op == "info" {
                    command.arg("--offline");
                }
                let result = command
                    .status()
                    .map_err(|e| format!("couldn't start leaf ({e})."))?;
                if !result.success() || op == "info" {
                    prompt("Press enter to return to extensions.")?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extmanifest::Manifest;
    use crate::extstore::Installed;

    #[test]
    fn completing_an_id_keeps_it_selected_even_if_an_earlier_description_matches() {
        let state = State::default();
        let mut items = rows(&state, None, false);
        items.truncate(2);
        for (row, id) in items.iter_mut().zip(["alpha", "clock"]) {
            row.id = id;
            row.kind = "community";
            row.enabled = true;
            row.description = "A clock";
        }
        for run in [false, true] {
            let mut search = Search::default();
            search.complete(&items, "clock", run);
            let (_, filtered) = listing(&items, &search.typed.text(), run);
            assert_eq!(filtered[search.selected].id, "clock");
        }
    }

    #[test]
    fn the_host_lists_only_enabled_community_commands_in_the_run_picker() {
        let mut state = State::default();
        for id in ["clock", "timer", "countdown"] {
            let manifest = Manifest::parse(&format!(
                "id='{id}'\nversion='1.0.0'\napi=1\nauthor='Sam'\ndescription='Time'\nexecutable='show'"
            ))
            .unwrap();
            state.packages.insert(
                id.into(),
                Installed {
                    manifest,
                    sha256: "a".repeat(64),
                    source: (id == "countdown").then(|| "https://example.org".into()),
                },
            );
        }
        state.disabled.insert("timer".into());
        let entries = rows(&state, None, false);
        let (_, run) = listing(&entries, "", true);
        assert_eq!(run.len(), 1);
        assert_eq!(run[0].id, "clock");
        let (_, all) = listing(&entries, "SAM", false);
        assert_eq!(all.len(), 3);
        let options = |id| {
            let item = entries.iter().find(|r| r.id == id).unwrap();
            actions(item, &state, None)
                .into_iter()
                .map(|a| a.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(options("timer"), ["info", "enable", "remove"]);
        assert_eq!(options("clock"), ["run", "info", "disable", "remove"]);
        assert_eq!(options("countdown"), ["info", "update", "remove"]);
        assert_eq!(options("board"), ["info", "disable"]);
        assert!(listing(&entries, "whiteboard", true).1.is_empty());
        assert_eq!(listing(&entries, "whiteboard", false).1[0].id, "board");
    }

    #[test]
    fn an_extension_whose_name_was_reserved_later_offers_only_details_and_removal() {
        let mut state = State::default();
        for id in ["board", "whiteboard"] {
            let manifest = Manifest::parse(&format!(
                "id='{id}'\nversion='1.0.0'\napi=1\nauthor='Sam'\ndescription='Time'\nexecutable='show'"
            ))
            .unwrap();
            let package = Installed {
                manifest,
                sha256: "a".repeat(64),
                source: Some("https://example.org".into()),
            };
            state.packages.insert(id.into(), package.clone());
            state.previous.insert(id.into(), package);
        }
        let entries = rows(&state, None, false);
        let options = |kind, id| {
            let item = entries
                .iter()
                .find(|r| r.kind == kind && r.id == id)
                .unwrap();
            actions(item, &state, None)
                .into_iter()
                .map(|a| a.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(options("community", "board"), ["info", "remove"]);
        assert_eq!(options("community", "whiteboard"), ["info", "remove"]);
        assert_eq!(options("builtin", "board"), ["info", "disable"]);
        assert!(listing(&entries, "", true).1.is_empty());
    }
}
