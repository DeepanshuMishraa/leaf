//! Preview and drive one native macOS app window in a Rex pane.

use std::process::ExitCode;

#[cfg(target_os = "macos")]
mod host;

const USAGE: &str = "Usage: leaf app open <App.app | bundle-id> [--build <command>] [--watch <dir>]
       leaf app list
       leaf app snapshot [-i] [--diff] [--pane <id>]
       leaf app tap <@eN> [--pane <id>]
       leaf app fill <@eN> <text> [--pane <id>]
       leaf app screenshot [path.png] [--pane <id>]
       leaf app relaunch [--pane <id>]

Open a macOS app in a local Rex pane. Run `leaf app list` for pane IDs.
The build command runs in the directory where you opened the pane.";

pub fn run(args: &[String]) -> ExitCode {
    if args.is_empty() || matches!(args[0].as_str(), "help" | "--help" | "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "macos")]
    let result = host::run(args);
    #[cfg(not(target_os = "macos"))]
    let result: Result<(), &str> = Err("app previews need macOS and a local Rex session.");
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    }
}
