//! 3D model format recognition and runtime hook for the `leaf-models` backend.

use std::path::Path;
use std::process::ExitCode;
use std::sync::OnceLock;

#[path = "../../../extensions/builtin/models/formats.rs"]
mod formats;
pub use formats::recognizes;

pub struct Backend {
    pub open: fn(&Path) -> Result<(), String>,
    pub render: fn(&Path) -> ExitCode,
}

static BACKEND: OnceLock<Backend> = OnceLock::new();

pub fn register_backend(backend: Backend) {
    let _ = BACKEND.set(backend);
}

pub fn open(path: &Path) -> Result<(), String> {
    let backend = BACKEND
        .get()
        .ok_or_else(|| "This leaf build does not include the 3D model viewer.".to_string())?;
    (backend.open)(path)
}

pub fn render(path: &Path) -> ExitCode {
    match BACKEND.get() {
        Some(backend) => (backend.render)(path),
        None => ExitCode::from(2),
    }
}
