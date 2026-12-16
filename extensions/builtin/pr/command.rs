//! Choose a pull request or issue to open, or show the queue.

use crate::{config, native::show_help, pr, prview, usage};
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
        [] => {
            if let Some(pr::Checkout::GitLab(project)) = &here {
                let e = pr::PrFailed::GitLabRepo {
                    project: project.clone(),
                };
                eprintln!("leaf: {e}");
                return ExitCode::from(2);
            }
            prview::Start::List
        }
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
    match prview::run(start, here, pr::current_branch(), keys) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: the terminal failed ({e}). Nothing was changed on GitHub after that.");
            ExitCode::from(1)
        }
    }
}
