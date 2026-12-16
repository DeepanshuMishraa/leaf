//! 3D model importer and viewer, isolated in its own crate so Assimp's C++
//! build does not block compiling the rest of Leaf.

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
#[path = "../../../extensions/builtin/models/model.rs"]
mod model;
#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
#[path = "../../../extensions/builtin/models/modelrender.rs"]
mod modelrender;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../../../extensions/builtin/models/modelview.rs"]
mod modelview;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../../../src/terminalquery.rs"]
mod viewer;

pub fn open(path: &Path) -> Result<(), String> {
    model::open(path).map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
pub fn render(path: &Path) -> ExitCode {
    modelrender::run(path)
}

#[cfg(not(target_os = "linux"))]
pub fn render(_path: &Path) -> ExitCode {
    ExitCode::from(2)
}
