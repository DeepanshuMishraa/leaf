//! Whiteboard commands, including export without opening a terminal.

use crate::{Feature::Board, board, boardview, config, native::invalid};
use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

pub fn board(args: &[String]) -> ExitCode {
    match &args[1..] {
        [] => match board::fresh_path(Path::new(".")) {
            Ok(path) => {
                if let Some(path) = std::path::absolute(&path)
                    .ok()
                    .and_then(|path| path.to_str().map(str::to_owned))
                {
                    crate::resume::refine(&["board".into(), path], true);
                }
                board_command(&path)
            }
            Err(e) => {
                eprintln!("leaf: {e}");
                ExitCode::FAILURE
            }
        },
        [path] if !path.starts_with('-') => board_command(Path::new(path)),
        [path, flag, to] if flag == "--export" => export_board(Path::new(path), Path::new(to)),
        [flag, _] if flag == "--export" => {
            eprintln!(
                "leaf: name the board to export, as in leaf board sketch.excalidraw --export sketch.png."
            );
            ExitCode::from(2)
        }

        _ => invalid(),
    }
}
/// Writes the board at `path` as an SVG or PNG picture at `to`.
fn export_board(path: &Path, to: &Path) -> ExitCode {
    if let (Ok(board), Ok(picture)) = (std::fs::canonicalize(path), std::fs::canonicalize(to))
        && board == picture
    {
        eprintln!(
            "leaf: exporting to {} would write over the board itself. Name a different .png or .svg file.",
            to.display()
        );
        return ExitCode::from(2);
    }
    if !path.exists() {
        eprintln!(
            "leaf: there's no board at {}. Name an existing .excalidraw file.",
            path.display()
        );
        return ExitCode::FAILURE;
    }
    let board = match board::Board::load(path) {
        Ok(board) => board,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::FAILURE;
        }
    };
    match boardview::export_to(&board, to) {
        Ok(()) => {
            println!("{}", to.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::FAILURE
        }
    }
}

fn board_command(path: &Path) -> ExitCode {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("leaf: the board needs a terminal to draw in. Run leaf board in one.");
        return ExitCode::from(2);
    }
    let config = match config::load_for(Board) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    let snapshot = match board::Board::open(path) {
        Ok(board) => board,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::FAILURE;
        }
    };
    match boardview::run(path.to_owned(), snapshot, config.keys.board, config.board) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!(
                "leaf: the board closed after a terminal error ({e}). Open {} with `leaf board` to see what's on disk.",
                path.display()
            );
            ExitCode::FAILURE
        }
    }
}
