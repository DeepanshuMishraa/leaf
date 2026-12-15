//! Manage installed agents and send a question from the current selection.

use crate::{
    agent, agentpick, hook, native::invalid, palette, print_json, progress, progress::Store, usage,
};
use std::io::IsTerminal;
use std::process::ExitCode;

pub fn agents(args: &[String]) -> ExitCode {
    let rest = &args[1..];
    match args[0].as_str() {
        "agents" => agents_command(rest),
        "agent" => hook::agent_command(rest),
        "hook" | "hooks" => hook::command(rest),
        "skills" | "skill" => {
            eprintln!(
                "leaf: skills are installed with `leaf agent setup`; `leaf agent skill <name>` prints one."
            );
            ExitCode::from(2)
        }
        "ask" => {
            if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
                println!("{}", usage());
                return ExitCode::SUCCESS;
            }
            ask_command(rest)
        }
        _ => invalid(),
    }
}

fn agents_command(args: &[String]) -> ExitCode {
    let installed = match agent::installed() {
        Ok(installed) => installed,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    let pick = match args {
        [] => match agentpick::pick(&installed, agent::default_agent().as_deref()) {
            Ok(Some(agentpick::Pick::Any)) => None,
            Ok(Some(agentpick::Pick::Agent(name))) => Some(name),
            Ok(None) => return ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("leaf: the terminal failed ({e}). The agent is unchanged.");
                return ExitCode::FAILURE;
            }
        },
        [flag] if flag == "--list" => {
            return print_json(&palette::agents(
                &installed,
                agent::default_agent().as_deref(),
            ));
        }
        [flag, name] if flag == "--set" => {
            if name == palette::ANY_AGENT {
                None
            } else if let Some(agent) = installed
                .iter()
                .find(|agent| agent.name == agent::agent_id(name))
            {
                Some(agent.name.clone())
            } else {
                let names: Vec<_> = installed.iter().map(|agent| agent.name.as_str()).collect();
                let found = if names.is_empty() {
                    "none".into()
                } else {
                    names.join(", ")
                };
                eprintln!(
                    "leaf: {name} isn't an installed agent here. Installed: {found}. The agent is unchanged."
                );
                return ExitCode::from(2);
            }
        }
        _ => {
            eprintln!("{}", usage());
            return ExitCode::from(2);
        }
    };
    match Store::open(&progress::default_path()).and_then(|store| store.save_agent(pick.as_deref()))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: {e} Questions still go to the agent picked before.");
            ExitCode::FAILURE
        }
    }
}

/// Pastes a selected passage, and an optional question, into an open agent pane.
fn ask_command(args: &[String]) -> ExitCode {
    let mut title = "this document".to_owned();
    let mut question = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--title" => {
                i += 1;
                title = args.get(i).cloned().unwrap_or_default();
            }
            "--question" => {
                i += 1;
                question = args.get(i).cloned().unwrap_or_default();
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("leaf: unknown option {other}. The selection is read from stdin.");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let mut passage = String::new();
    if !std::io::stdin().is_terminal() {
        use std::io::Read;
        if std::io::stdin().read_to_string(&mut passage).is_err() {
            eprintln!("leaf: could not read the selection.");
            return ExitCode::from(1);
        }
    }
    if passage.trim().is_empty() {
        eprintln!("leaf: select some text in the document first.");
        return ExitCode::from(2);
    }
    let context = agent::recall(&passage).unwrap_or_else(|| {
        agent::prompt(
            &title,
            None,
            &[agent::Excerpt {
                page: None,
                text: passage.clone(),
                start: 0,
                end: passage.chars().count(),
            }],
            "",
        )
    });
    let prompt = agent::with_question(&context, &question);
    match agent::deliver(&prompt) {
        Ok(found) => {
            println!("Sent to {}.", found.command);
            println!("LEAF_AGENT_BLOCK={}", found.pane);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}
