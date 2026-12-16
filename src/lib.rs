//! Thin top-level crate wiring `leaf-app`, `leaf-pdf`, and (optionally) `leaf-models`.

use std::process::ExitCode;

pub use leaf_app::{Dispatcher, Feature, native};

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
