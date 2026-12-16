//! Native entry points shared by the portable binary and the separately shipped providers.

#[cfg(feature = "models")]
use crate::model;
#[cfg(all(feature = "models", target_os = "linux"))]
use crate::modelrender;
#[cfg(target_os = "macos")]
use crate::simulator;
use crate::{
    Feature, Feature::*, OFFICE_LOADER, browser, browser_agent, config, dbkeys, designview, git,
    keymap, margin, office, open_with_ready, pg, sheetview, usage,
};
pub use crate::{
    agents_command::agents, audio_command::audio, board_command::board, diff_command::diff,
    pr_command::pr, reader_command::reader, sponsors_command::sponsors,
};
use std::path::Path;
use std::process::ExitCode;

pub fn linked(feature: Feature, args: &[String]) -> ExitCode {
    let _ = OFFICE_LOADER.set(office::open);
    match feature {
        Reader | Docs | Aloud | Pictures | Translate | Web => reader(args),
        Board => board(args),
        Git => git(args),
        Diff => diff(args),
        Review => review(args),
        Plan => plan(args),
        Pr => pr(args),
        Browser => browser(args),
        Design => design(args),
        Sim => sim(args),
        Audio => audio(args),
        Office => office(args),
        Sqlite => sqlite(args),
        Postgres => postgres(args),
        Sheets => sheets(args),
        Models => models(args),
        Agents => agents(args),
        Sponsors => sponsors(args),
    }
}

pub(crate) fn invalid() -> ExitCode {
    eprintln!("{}", usage());
    ExitCode::from(2)
}

pub(crate) fn show_help() -> ExitCode {
    println!("{}", usage());
    ExitCode::SUCCESS
}

pub fn git(args: &[String]) -> ExitCode {
    git::command_line(&args[1..])
}

pub fn plan(args: &[String]) -> ExitCode {
    margin::plan_command(&args[1..])
}

pub fn review(args: &[String]) -> ExitCode {
    margin::review_command(&args[1..])
}

pub fn design(args: &[String]) -> ExitCode {
    designview::command(&args[1..])
}

pub fn browser(args: &[String]) -> ExitCode {
    match args {
        [mode, draft, browser_pane] if mode == "--browser-question" => {
            browser_agent::compose(Path::new(draft), browser_pane)
        }
        [cmd, rest @ ..] if cmd == "browser" => browser::run(rest),
        _ => invalid(),
    }
}

pub fn sim(_args: &[String]) -> ExitCode {
    #[cfg(target_os = "macos")]
    {
        simulator::run(&_args[1..])
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!(
            "leaf: `leaf sim` runs on macOS only. Open a session on a Mac host and run `leaf sim open` there."
        );
        ExitCode::FAILURE
    }
}

pub fn models(args: &[String]) -> ExitCode {
    #[cfg(feature = "models")]
    {
        #[cfg(target_os = "linux")]
        if let [mode, path, terminal] = args
            && mode == "--model-render-helper"
            && terminal == "--terminal"
        {
            return modelrender::run(Path::new(path));
        }
        if let [cmd, path] = args
            && cmd == "open"
        {
            return open_model(Path::new(path));
        }
        if let [cmd, flag, path] = args
            && cmd == "open"
            && flag == "--model"
        {
            return open_model(Path::new(path));
        }
    }
    let _ = args;
    invalid()
}

#[cfg(feature = "models")]
fn open_model(path: &Path) -> ExitCode {
    match model::open(path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    }
}

pub fn office(args: &[String]) -> ExitCode {
    let [mode, target] = args else {
        return invalid();
    };
    if mode == "--reader-office" {
        return crate::reader_command::serve_office(office::open(Path::new(target)));
    }
    let _ = OFFICE_LOADER.set(office::open);
    open_with_ready(target, None, None, None)
}
pub fn sheets(args: &[String]) -> ExitCode {
    let [_, target] = args else { return invalid() };
    let source_path = Path::new(target);
    let config = match config::load() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    match sheetview::run(source_path, config.keys.sheet) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}

pub fn sqlite(args: &[String]) -> ExitCode {
    let [_, path] = args else { return invalid() };
    let config = match config::load() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    open_database(
        sheetview::dbview::Source::Sqlite(path.into()),
        config.keys.db,
        config.keys.db_input,
    )
}

pub fn postgres(args: &[String]) -> ExitCode {
    let [_, target] = args else { return invalid() };
    let from_env;
    let first = if target == "--database-url" {
        from_env = std::env::var("DATABASE_URL").unwrap_or_default();
        &from_env
    } else {
        target
    };
    let config = match config::load() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    match pg::Target::parse(first) {
        Ok(target) => open_database(
            sheetview::dbview::Source::Postgres(Box::new(target)),
            config.keys.db,
            config.keys.db_input,
        ),
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    }
}
fn open_database(
    source: sheetview::dbview::Source,
    keys: keymap::Keymap<dbkeys::DbAction>,
    input: keymap::Keymap<dbkeys::DbInputAction>,
) -> ExitCode {
    match sheetview::dbview::run(source, keys, input) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    }
}
