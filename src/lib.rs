//! Thin top-level crate wiring `leaf-app`, `leaf-pdf`, and (optionally) `leaf-models`.

use std::process::ExitCode;

pub use leaf_app::{Dispatcher, Feature};

/// Native calls use linked features unless `launch` or `provider` selected a
/// modular installation. They register their backends even when called directly.
pub mod native {
    use super::{ExitCode, Feature, init};

    pub fn linked(feature: Feature, args: &[String]) -> ExitCode {
        init();
        leaf_app::native::linked(feature, args)
    }

    macro_rules! entry_points {
        ($($name:ident),+ $(,)?) => {
            $(
                pub fn $name(args: &[String]) -> ExitCode {
                    init();
                    leaf_app::native::$name(args)
                }
            )+
        };
    }

    entry_points!(
        agents, audio, board, browser, design, diff, git, models, office, plan, postgres, pr,
        reader, review, sheets, sim, sponsors, sqlite,
    );
}

fn init() {
    leaf_pdf::register();
    #[cfg(feature = "models")]
    leaf_app::model::register_backend(leaf_app::model::Backend {
        open: leaf_models::open,
        render: leaf_models::render,
    });
}

pub fn launch(linked: Option<Dispatcher>) -> ExitCode {
    init();
    leaf_app::launch(linked)
}

pub fn provider(run: fn(&[String]) -> ExitCode) -> ExitCode {
    init();
    leaf_app::provider(run)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_native_calls_register_their_backends_in_a_fresh_process() {
        if let Ok(file) = std::env::var("LEAF_NATIVE_TEST_FILE") {
            let args = ["open".to_owned(), file.clone()];
            let run = if file.ends_with(".pdf") {
                native::reader
            } else {
                native::models
            };
            assert_eq!(run(&args), ExitCode::FAILURE);
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        for file in [
            "missing.pdf",
            #[cfg(all(feature = "models", any(target_os = "linux", target_os = "macos")))]
            "missing.glb",
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::direct_native_calls_register_their_backends_in_a_fresh_process",
                    "--nocapture",
                ])
                .env("LEAF_NATIVE_TEST_FILE", dir.path().join(file))
                .env("HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .env("XDG_DATA_HOME", dir.path())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success() && stderr.contains(file), "{stderr}");
        }
    }
}
