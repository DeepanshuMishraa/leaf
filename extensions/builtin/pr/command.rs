//! Choose a pull request or issue to open, or show the queue.

use crate::{config, github::Forge, native::show_help, pr, prview, usage};
use std::process::ExitCode;

pub fn pr(args: &[String]) -> ExitCode {
    if args[1..].iter().any(|arg| arg == "-h" || arg == "--help") {
        return show_help();
    }
    pr_command(&args[1..])
}
/// `leaf pr`: lists the pull requests and issues that concern you, or opens the pull request named.
fn pr_command(args: &[String]) -> ExitCode {
    let here = pr::current_forge_repo();
    let start = match args {
        [] => prview::Start::List,
        [target] => match pr::PrRef::parse(target, here.as_ref()) {
            Ok((pr, kind)) => prview::Start::Item(pr, kind),
            Err(e) => {
                eprintln!("leaf: {e}");
                return ExitCode::from(2);
            }
        },
        _ => {
            eprintln!("{}", usage());
            return ExitCode::from(2);
        }
    };
    let keys = match config::load() {
        Ok(config) => config.keys,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    let gitlab = match &start {
        prview::Start::Item(pr, _) => pr.host.forge() == Forge::GitLab,
        prview::Start::List => matches!(here, Some(pr::Checkout::GitLab { .. })),
    };
    let forge = if gitlab { "GitLab" } else { "GitHub" };
    match prview::run(start, here, pr::current_branch(), keys) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!(
                "leaf: the terminal failed ({e}). Nothing was changed on {forge} after that."
            );
            ExitCode::from(1)
        }
    }
}
