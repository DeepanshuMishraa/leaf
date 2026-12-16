//! Standalone model viewer for leaf installations without the built-in renderer.

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

#[cfg(target_os = "macos")]
#[path = "../../../src/rexenv.rs"]
mod agent;
#[cfg(target_os = "macos")]
#[path = "../../../src/helper.rs"]
mod helper;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(not(test), allow(dead_code))]
#[path = "../../../src/kitty.rs"]
mod kitty;
#[cfg_attr(not(test), allow(dead_code))]
mod model;
#[cfg(target_os = "linux")]
mod modelrender;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod modelview;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../../../src/terminalquery.rs"]
mod viewer;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    run(&args)
}

fn run(args: &[OsString]) -> ExitCode {
    let path = match args {
        [path] if Path::new(path).is_absolute() => Path::new(path),
        #[cfg(target_os = "linux")]
        [mode, path, terminal]
            if mode == "--model-render-helper"
                && Path::new(path).is_absolute()
                && terminal == "--terminal" =>
        {
            return modelrender::run(Path::new(path));
        }
        _ => {
            eprintln!(
                "leaf: name one model with an absolute path, as in `leaf-models /path/to/model.obj`."
            );
            return ExitCode::from(2);
        }
    };
    match model::open(path) {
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
    fn the_viewer_takes_one_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing part.obj").into_os_string();
        assert_eq!(run(&[]), ExitCode::from(2));
        assert_eq!(run(&["part.obj".into()]), ExitCode::from(2));
        assert_eq!(run(&[path.clone(), path.clone()]), ExitCode::from(2));
        assert_eq!(run(&[path]), ExitCode::FAILURE);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_renderer_only_runs_with_its_private_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.obj").into_os_string();
        let mode = OsString::from("--model-render-helper");
        assert_eq!(run(&[mode.clone(), path.clone()]), ExitCode::from(2));
        assert_eq!(run(&[mode, path, "--terminal".into()]), ExitCode::from(65));
    }
}
