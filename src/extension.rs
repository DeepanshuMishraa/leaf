//! `leaf extension` manages first-party providers and opt-in community programs.

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use serde::Serialize;

use crate::extcatalog::{self, Catalog, Listing, TARGET};
use crate::extmanifest::{API, Manifest, Prompt, valid_id};
use crate::extstore::{Installed, State, Store};
use crate::{builtin, config, extview};

mod picker;

const USAGE: &str = "Usage: leaf extension list [--installed] [--offline] [--json]
       leaf extension list --repair [--json]
       leaf extension info <id> [--offline]
       leaf extension check <folder>
       leaf extension install <id | ./folder> [--yes]
       leaf extension run [<id> [args ...]]
       leaf extension disable | enable | remove | rollback <id>
       leaf extension cleanup
       leaf extension update <id> [--yes]
       leaf extension profile [standard | reader | custom]
       leaf extension manage | leaf open extensions
       leaf <installed-community-id> [args ...]";

pub fn command(args: &[String]) -> ExitCode {
    let pane = matches!(args, [flag, op, ..] if flag == "--rex-pane" && matches!(op.as_str(), "manage" | "run"));
    let args = if pane { &args[1..] } else { args };
    if args.is_empty() || matches!(args, [arg] if matches!(arg.as_str(), "help" | "--help" | "-h"))
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    finish(Store::here().and_then(|store| execute(&store, args)), pane)
}

pub fn direct(id: &str, args: &[String]) -> Option<ExitCode> {
    let store = Store::here().ok()?;
    run_direct(&store, id, args).map(|result| finish(result, false))
}

fn run_direct(store: &Store, id: &str, args: &[String]) -> Option<Result<(), String>> {
    let state = store.load().ok()?;
    let package = direct_package(&state, id)?;
    Some(run_package(store, &state, package, args))
}

/// Says that `command` is built in now, if an extension of that name is still installed.
pub fn warn_replaced(command: &str) {
    if let Ok(state) = crate::extstore::local()
        && let Some(package) = state.packages.get(command)
        && let Err(why) = package.check_name()
    {
        eprintln!("leaf: {why}");
    }
}

fn direct_package<'a>(state: &'a State, id: &str) -> Option<&'a Installed> {
    if !valid_id(id) || builtin::reserved(id) {
        return None;
    }
    state.packages.get(id)
}

#[cfg(unix)]
pub(crate) fn is_direct(id: &str) -> bool {
    crate::extstore::local().is_ok_and(|state| direct_package(state, id).is_some())
}

fn finish(result: Result<(), String>, pane: bool) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("leaf: {message}");
            if pane && io::stdin().is_terminal() {
                let _ = prompt("Press enter to close this pane.");
            }
            ExitCode::FAILURE
        }
    }
}

fn operand<'a>(args: &'a [String], flag: &str) -> Result<(&'a str, bool), String> {
    let (value, set) = match args {
        [value] => (value, false),
        [option, value] if option == flag => (value, true),
        [value, option] if option == flag => (value, true),
        _ => return Err(USAGE.into()),
    };
    if value.starts_with("--") || value.is_empty() {
        return Err(USAGE.into());
    }
    Ok((value, set))
}

fn execute(store: &Store, args: &[String]) -> Result<(), String> {
    let rest = &args[1..];
    match args[0].as_str() {
        "list"
            if rest.iter().all(|s| {
                matches!(
                    s.as_str(),
                    "--installed" | "--offline" | "--json" | "--repair"
                )
            }) =>
        {
            let flag = |s| rest.iter().any(|a| a == s);
            if flag("--repair") && (flag("--installed") || flag("--offline")) {
                return Err(
                    "repair needs a fresh catalog. Run `leaf extension list --repair`.".into(),
                );
            }
            return list(
                store,
                flag("--installed"),
                flag("--offline"),
                flag("--json"),
                flag("--repair"),
            );
        }
        "manage" if rest.is_empty() => return picker::manage(store),
        "cleanup" if rest.is_empty() => return store.cleanup(),
        "run" if rest.is_empty() => return picker::run(store),
        "profile" if rest.is_empty() => {
            println!("{}", store.load()?.profile());
            return Ok(());
        }
        "profile" if rest.len() == 1 => {
            store.edit(|s| s.preset(&rest[0]))?;
            println!("Applied the {} profile to installed features.", rest[0]);
        }
        "provision" if rest.len() >= 2 && builtin::linked().is_none() => {
            return store.provision(Path::new(&rest[0]), &rest[1], &rest[2..]);
        }
        "check" if rest.len() == 1 => {
            let (manifest, bytes) = extcatalog::read_local(Path::new(&rest[0]))?;
            println!(
                "{} {} by {}: valid API {}, {} bytes, SHA-256 {}.\n{}",
                manifest.id,
                manifest.version,
                manifest.author,
                manifest.api,
                bytes.len(),
                extcatalog::digest(&bytes),
                manifest.examples()
            );
            return Ok(());
        }
        "install" | "update" => {
            let (name, yes) = operand(rest, "--yes")?;
            install(store, name, yes, args[0] == "update")?;
        }
        "info" => {
            let (id, offline) = operand(rest, "--offline")?;
            if !valid_id(id) {
                return Err(USAGE.into());
            }
            return info(store, id, offline);
        }
        op if rest.first().is_some_and(|id| valid_id(id)) => {
            let id = &rest[0];
            match op {
                "run" => return run(store, id, &rest[1..]),
                "enable" | "disable" if rest.len() == 1 => {
                    store.edit(|s| {
                        if op == "enable"
                            && builtin::find(id).is_none()
                            && let Some(package) = s.packages.get(id)
                        {
                            store.check_allowed(package)?;
                        }
                        s.toggle(id, op == "enable")
                    })?;
                    println!("{id} is {op}d.");
                }
                "remove" if rest.len() == 1 => {
                    let replaced = store.load()?.replaced(id);
                    store.remove(id)?;
                    if replaced {
                        println!(
                            "Removed the {id} extension. The built-in {id}, your settings and documents are unchanged."
                        );
                        if builtin::find(id).is_some() {
                            println!(
                                "The built-in {id} now reads `[extensions.{id}]` in config.toml. Delete any settings there that were for the extension."
                            );
                        }
                    } else {
                        println!("Removed {id}. Your settings and documents are unchanged.");
                    }
                }
                "rollback" if rest.len() == 1 => {
                    store.rollback(id)?;
                    println!("Restored the previous version of {id}.");
                }
                _ => return Err(USAGE.into()),
            }
        }
        _ => return Err(USAGE.into()),
    }
    crate::plugin::notify_extensions_changed();
    Ok(())
}

#[derive(Serialize)]
struct Row<'a> {
    id: &'a str,
    kind: &'static str,
    description: &'a str,
    author: &'a str,
    version: &'a str,
    provider: &'a str,
    opens_files: bool,
    installed: bool,
    enabled: bool,
    status: &'static str,
    #[serde(skip_serializing_if = "<[Prompt]>::is_empty")]
    prompts: &'a [Prompt],
}

fn status(installed: bool, enabled: bool) -> &'static str {
    if enabled {
        "enabled"
    } else if installed {
        "disabled"
    } else {
        "available"
    }
}

fn rows<'a>(state: &'a State, catalog: Option<&'a Catalog>, installed_only: bool) -> Vec<Row<'a>> {
    let mut rows = Vec::new();
    for &feature in builtin::ALL {
        let installed = feature.supported() && state.installed(feature);
        if !installed && installed_only {
            continue;
        }
        let enabled = installed && state.enabled(feature);
        rows.push(Row {
            id: feature.id(),
            kind: "builtin",
            description: feature.description(),
            author: "Leaf",
            version: env!("CARGO_PKG_VERSION"),
            provider: feature.provider().id(),
            opens_files: feature.opens_files(),
            installed,
            enabled,
            status: if feature.supported() {
                status(installed, enabled)
            } else {
                "unsupported"
            },
            prompts: &[],
        });
    }
    for (id, package) in &state.packages {
        let manifest = &package.manifest;
        let blocked = package.allowed(catalog).is_err();
        let enabled = !blocked && !state.disabled.contains(id);
        rows.push(Row {
            id,
            kind: "community",
            description: &manifest.description,
            author: &manifest.author,
            version: &manifest.version,
            provider: id,
            opens_files: false,
            installed: true,
            enabled,
            status: if blocked {
                "blocked"
            } else {
                status(true, enabled)
            },
            prompts: &manifest.prompts,
        });
    }
    if !installed_only && let Some(catalog) = catalog {
        for item in &catalog.extensions {
            let m = &item.manifest;
            if state.packages.contains_key(&m.id) {
                continue;
            }
            rows.push(Row {
                id: &m.id,
                kind: "community",
                description: &m.description,
                author: &m.author,
                version: &m.version,
                provider: &m.id,
                opens_files: false,
                installed: false,
                enabled: false,
                status: if item.withdrawn.contains(&m.version) {
                    "withdrawn"
                } else if item.artifact().is_err() {
                    "unsupported"
                } else if item.deprecated {
                    "deprecated"
                } else {
                    "available"
                },
                prompts: &m.prompts,
            });
        }
    }
    rows
}

fn installed_catalog(store: &Store, state: &State) -> Option<Catalog> {
    state
        .packages
        .values()
        .any(|p| p.source.is_some())
        .then(|| Catalog::cached(store).ok().flatten())
        .flatten()
}

pub fn append_usage(usage: &mut String) {
    let (Ok(store), Ok(state)) = (Store::here(), crate::extstore::local()) else {
        return;
    };
    let catalog = installed_catalog(&store, state);
    for command in rows(state, catalog.as_ref(), true) {
        if command.kind == "community" && command.enabled {
            usage.push_str(&format!(
                "\n       leaf {} [args ...]   {}",
                command.id, command.description
            ));
        }
    }
}

pub fn palette_revision() -> String {
    let Ok(store) = Store::here() else {
        return String::new();
    };
    let Ok(state) = store.load() else {
        return String::new();
    };
    let catalog = installed_catalog(&store, &state);
    let entries = rows(&state, catalog.as_ref(), true);
    let hash = extcatalog::digest(&serde_json::to_vec(&entries).unwrap_or_default());
    hash[..16].to_owned()
}

fn catalog(store: &Store, offline: bool, quiet: bool) -> Option<Catalog> {
    if !offline {
        match Catalog::fetch(store, false) {
            Ok(index) => return Some(index),
            Err(error) => eprintln!("leaf: {error} Showing local results."),
        }
    }
    match Catalog::cached(store) {
        Ok(Some(index)) => {
            if !quiet {
                eprintln!("leaf: using cached {}.", index.cached_age());
            }
            Some(index)
        }
        Ok(None) => None,
        Err(e) => {
            eprintln!("leaf: {e}");
            None
        }
    }
}

fn list(
    store: &Store,
    installed: bool,
    offline: bool,
    json: bool,
    repair: bool,
) -> Result<(), String> {
    let state = store.load()?;
    let index = if repair {
        Some(Catalog::fetch(store, true)?)
    } else if installed && state.packages.values().all(|p| p.source.is_none()) {
        None
    } else {
        catalog(store, offline || installed, installed)
    };
    let rows = rows(&state, index.as_ref(), installed);
    if json {
        println!(
            "{}",
            serde_json::to_string(&rows).map_err(|e| e.to_string())?
        );
    } else {
        for item in rows {
            println!(
                "{:<14} {:<12} {:<9} {} ({})",
                item.id, item.status, item.version, item.description, item.author
            );
        }
    }
    Ok(())
}

fn info(store: &Store, id: &str, offline: bool) -> Result<(), String> {
    let state = store.load()?;
    if let Some(feature) = builtin::find(id) {
        let provider = feature.provider().id();
        let package = if feature.linked() {
            "linked"
        } else {
            "package"
        };
        println!(
            "{id} {} by Leaf (API {API}, {package}: {provider})\n{}\nTarget: {TARGET}",
            env!("CARGO_PKG_VERSION"),
            feature.description()
        );
        if !feature.commands().is_empty() {
            println!("Commands: leaf {}", feature.commands().join(", leaf "));
        }
        if let Some(example) = feature.open_example() {
            println!("Example: leaf open {example}");
        } else if feature == builtin::Feature::Translate {
            println!("In the reader, press `w` (the default key for `translate`).");
        }
        match feature.require() {
            Ok(()) => println!("Enabled. Run `leaf extension disable {id}` to hide it."),
            Err(why) => println!("{why}"),
        }
        if feature.linked() {
            println!(
                "This portable build links {id} into Leaf. You can disable it, but not remove its code."
            );
        } else if provider != id
            || builtin::ALL
                .iter()
                .any(|f| f.provider() == feature && *f != feature)
        {
            println!(
                "Shares the {provider} executable. Leaf removes the file after its last feature is removed."
            );
        }
        if let Some(Err(why)) = state.packages.get(id).map(Installed::check_name) {
            println!("Blocked: {why}");
        }
        return Ok(());
    }
    let installed = state.packages.get(id);
    let index = if installed.is_some_and(|p| p.source.is_none()) {
        None
    } else {
        catalog(store, offline, false)
    };
    let item = index.as_ref().and_then(|i| i.find(id));
    let manifest = installed
        .map(|p| &p.manifest)
        .or_else(|| item.map(|i| &i.manifest))
        .ok_or_else(|| format!("no listing for `{id}`. Run `leaf extension list`."))?;
    println!(
        "{} {} by {} (API {})\n{}\nExecutable: {}",
        manifest.id,
        manifest.version,
        manifest.author,
        manifest.api,
        manifest.description,
        manifest.executable
    );
    if let Some(entry) = item {
        println!(
            "Source: {}\nSupport: {}\nLicense: {}\nLatest: {}\nTargets: {}",
            entry.source,
            entry.support,
            entry.license,
            entry.manifest.version,
            entry
                .artifacts
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
        if let Ok(artifact) = entry.artifact() {
            println!(
                "{TARGET}: {} bytes, SHA-256 {}",
                artifact.bytes, artifact.sha256
            );
        }
        warnings(entry);
    }
    if let Some(pkg) = installed {
        println!(
            "Installed from: {}\nSHA-256: {}",
            pkg.source.as_deref().unwrap_or("local folder"),
            pkg.sha256
        );
        if let Err(e) = pkg.allowed(index.as_ref()) {
            println!("Blocked: {e}");
        } else if state.disabled.contains(id) {
            println!("Disabled. Run `leaf extension enable {id}`.");
        } else {
            println!("Enabled. Run `leaf {id}`.");
        }
    } else if let Some(entry) = item {
        match entry.artifact() {
            Ok(_) => println!("Not installed. Run `leaf extension install {id}`."),
            Err(e) => println!("{e}"),
        }
    }
    if !manifest.settings.is_empty() {
        print!("\n{}", manifest.examples());
    }
    Ok(())
}

fn warnings(item: &Listing) {
    if item.deprecated {
        eprintln!(
            "leaf: {} is deprecated. See {}.",
            item.manifest.id, item.support
        );
    }
    if !item.withdrawn.is_empty() {
        eprintln!(
            "leaf: withdrawn versions of {}: {}.",
            item.manifest.id,
            item.withdrawn.join(", ")
        );
    }
}

fn confirm(
    manifest: &Manifest,
    source: &str,
    size: u64,
    hash: &str,
    yes: bool,
) -> Result<(), String> {
    eprintln!(
        "leaf: {} {} by {} from {} ({} bytes).\nExecutable: {}\nSHA-256: {}\nThis is not a sandbox. The program can read and change files as your user. Only install code you trust.",
        manifest.id,
        manifest.version,
        manifest.author,
        source.escape_debug(),
        size,
        manifest.executable,
        hash
    );
    if yes {
        return Ok(());
    }
    if !io::stdin().is_terminal() {
        return Err("installation needs confirmation. Run the same command in a terminal or add `--yes` after checking the source.".into());
    }
    if !matches!(
        prompt("Install this program? [y/N] ")?
            .to_ascii_lowercase()
            .as_str(),
        "yes" | "y"
    ) {
        return Err("installation cancelled. Nothing changed.".into());
    }
    Ok(())
}

fn install(store: &Store, name: &str, yes: bool, update: bool) -> Result<(), String> {
    if let Some(feature) = builtin::find(name) {
        if update {
            return Err(format!(
                "Leaf updates {name} with its host. Run `leaf upgrade`."
            ));
        }
        store.add_native(feature)?;
        println!("Installed {name}. Run `leaf extension info {name}`.");
        return Ok(());
    }
    let (package, bytes, expected) = if !update
        && (Path::new(name).is_absolute() || name.contains(std::path::is_separator) || name == ".")
    {
        let folder = Path::new(name);
        let (manifest, bytes) = extcatalog::read_local(folder)?;
        let sha256 = extcatalog::digest(&bytes);
        confirm(&manifest, name, bytes.len() as u64, &sha256, yes)?;
        (
            Installed {
                manifest,
                sha256,
                source: None,
            },
            bytes,
            None,
        )
    } else {
        if !valid_id(name) {
            return Err("name an extension ID or a local folder such as `./clock`.".into());
        }
        let current = store.load()?.packages.remove(name);
        if let Some(pkg) = &current {
            pkg.check_name()?;
            if pkg.source.is_none() {
                return Err(format!(
                    "{name} is a local install. Run `leaf extension install ./folder` with its updated files."
                ));
            }
        } else if update {
            return Err(format!(
                "{name} isn't installed. Run `leaf extension install {name}`."
            ));
        }
        let index = Catalog::fetch(store, false)?;
        let item = index
            .find(name)
            .ok_or_else(|| format!("no listing for {name}. Run `leaf extension list`."))?;
        warnings(item);
        let artifact = item.artifact()?;
        let package = Installed {
            manifest: item.manifest.clone(),
            sha256: artifact.sha256.clone(),
            source: Some(item.source.clone()),
        };
        let expected = current.filter(|_| update);
        if let Some(old) = &expected
            && store.up_to_date(old, &package)?
        {
            println!("{name} {} is up to date.", old.manifest.version);
            return Ok(());
        }
        confirm(
            &item.manifest,
            &item.source,
            artifact.bytes,
            &artifact.sha256,
            yes,
        )?;
        let bytes = extcatalog::fetch(&artifact.url, artifact.bytes)?;
        if bytes.len() as u64 != artifact.bytes {
            return Err(format!(
                "the download for {name} has the wrong size. Nothing changed."
            ));
        }
        (package, bytes, expected)
    };
    let id = package.manifest.id.clone();
    let version = package.manifest.version.clone();
    store.install(package, &bytes, expected.as_ref())?;
    if store.load().is_ok_and(|state| state.disabled.contains(&id)) {
        println!(
            "Installed {id} {version}. It remains disabled. Run `leaf extension enable {id}`."
        );
    } else {
        println!("Installed {id} {version}. Run `leaf {id}` or `leaf extension info {id}`.");
    }
    Ok(())
}

fn run(store: &Store, id: &str, args: &[String]) -> Result<(), String> {
    if let Some(feature) = builtin::find(id) {
        feature.require()?;
        return Err(format!(
            "{id} is a built-in feature. Run `leaf extension info {id}` for its entry points."
        ));
    }
    let state = store.load()?;
    let pkg = state
        .packages
        .get(id)
        .ok_or_else(|| format!("{id} isn't installed. Run `leaf extension install {id}`."))?;
    run_package(store, &state, pkg, args)
}

fn run_package(
    store: &Store,
    state: &State,
    pkg: &Installed,
    args: &[String],
) -> Result<(), String> {
    pkg.check_name()?;
    let id = pkg.manifest.id.as_str();
    if state.disabled.contains(id) {
        return Err(format!(
            "{id} is disabled. Run `leaf extension enable {id}`."
        ));
    }
    if pkg.source.is_some() {
        let index = Catalog::cached(store)?;
        pkg.allowed(index.as_ref())?;
        if let Some(item) = index.as_ref().and_then(|i| i.find(id))
            && item.deprecated
        {
            eprintln!("leaf: {id} is deprecated. See {}.", item.support);
        }
    }
    let settings = config::load().map_err(|e| e.to_string())?;
    let resolved = pkg.manifest.resolve(settings.extensions.get(id))?;
    let path = store.verified(pkg)?;
    extview::run(&path, id, args, &resolved)
}

fn prompt(question: &str) -> Result<String, String> {
    eprint!("{question}");
    io::stderr().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    Ok(answer.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_installed_community_id_can_be_a_direct_command() {
        let mut state = State::default();
        let manifest = Manifest::parse(
            "id='tea-time'\nversion='1.0.0'\napi=1\nauthor='Sam'\ndescription='Time'\nexecutable='show'"
        ).unwrap();
        let package = Installed {
            manifest,
            sha256: "a".repeat(64),
            source: None,
        };
        assert!(direct_package(&state, "tea-time").is_none());
        state.packages.insert("tea-time".into(), package.clone());
        assert_eq!(direct_package(&state, "tea-time"), Some(&package));
        for id in [
            "diff",
            "whiteboard",
            "open",
            "extension",
            "./tea-time",
            "tea-time.md",
        ] {
            state.packages.insert(id.into(), package.clone());
            assert!(direct_package(&state, id).is_none(), "{id}");
        }
        state.packages.remove("tea-time");
        assert!(direct_package(&state, "tea-time").is_none());
    }

    #[test]
    fn direct_commands_see_a_disable_saved_after_startup() {
        let home = tempfile::tempdir().unwrap();
        let store = Store {
            root: home.path().to_owned(),
            catalog_key: None,
        };
        let manifest = Manifest::parse(
            "id='clock'\nversion='1.0.0'\napi=1\nauthor='Sam'\ndescription='Time'\nexecutable='show'"
        ).unwrap();
        store
            .install(
                Installed {
                    manifest,
                    sha256: extcatalog::digest(b"unused"),
                    source: None,
                },
                b"unused",
                None,
            )
            .unwrap();
        let startup = store.load().unwrap();
        assert!(!startup.disabled.contains("clock"));
        store.edit(|state| state.toggle("clock", false)).unwrap();
        let why = run_direct(&store, "clock", &[]).unwrap().unwrap_err();
        assert!(why.contains("leaf extension enable clock"), "{why}");
        store.remove("clock").unwrap();
        assert!(run_direct(&store, "clock", &[]).is_none());
    }

    #[test]
    fn direct_commands_obey_the_same_disable_and_trust_checks_as_the_picker() {
        let home = tempfile::tempdir().unwrap();
        let store = Store {
            root: home.path().to_owned(),
            catalog_key: None,
        };
        let mut state = State::default();
        let manifest = Manifest::parse(
            "id='clock'\nversion='1.0.0'\napi=1\nauthor='Sam'\ndescription='Time'\nexecutable='show'"
        ).unwrap();
        state.packages.insert(
            "clock".into(),
            Installed {
                manifest,
                sha256: "a".repeat(64),
                source: Some("https://example.org/clock".into()),
            },
        );
        for disabled in [true, false] {
            if disabled {
                state.disabled.insert("clock".into());
            } else {
                state.disabled.clear();
            }
            let package = direct_package(&state, "clock").unwrap();
            let why = run_package(&store, &state, package, &[]).unwrap_err();
            assert!(
                why.contains(if disabled {
                    "extension enable clock"
                } else {
                    "no verified record"
                }),
                "{why}"
            );
            assert!(
                !rows(&state, None, true)
                    .iter()
                    .any(|row| row.id == "clock" && row.enabled)
            );
        }
    }

    #[test]
    fn extension_options_work_on_either_side_of_the_operand() {
        for flag in ["--yes", "--offline"] {
            for args in [
                [flag.to_owned(), "clock".into()],
                ["clock".into(), flag.to_owned()],
            ] {
                assert_eq!(operand(&args, flag).unwrap(), ("clock", true));
            }
            assert_eq!(operand(&["clock".into()], flag).unwrap(), ("clock", false));
            assert!(operand(&[flag.into()], flag).is_err());
            assert!(operand(&[flag.into(), flag.into()], flag).is_err());
        }
    }
}
