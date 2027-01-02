//! 3D model importer and viewer, isolated in its own crate so Assimp's C++
//! build does not block compiling the rest of Leaf.

use std::path::Path;
use std::process::ExitCode;

#[cfg(all(feature = "models", target_os = "macos"))]
#[path = "../../../src/rexenv.rs"]
mod agent;
#[cfg(all(feature = "models", target_os = "macos"))]
#[path = "../../../src/helper.rs"]
mod helper;
#[cfg(all(feature = "models", any(target_os = "linux", target_os = "macos")))]
#[cfg_attr(not(test), allow(dead_code))]
#[path = "../../../src/kitty.rs"]
mod kitty;
#[cfg(feature = "models")]
#[cfg_attr(not(test), allow(dead_code))]
#[path = "../../../extensions/builtin/models/model.rs"]
mod model;
#[cfg(all(
    feature = "models",
    any(target_os = "linux", all(test, target_os = "macos"))
))]
#[path = "../../../extensions/builtin/models/modelrender.rs"]
mod modelrender;
#[cfg(all(feature = "models", any(target_os = "linux", target_os = "macos")))]
#[path = "../../../extensions/builtin/models/modelview.rs"]
mod modelview;
#[cfg(all(feature = "models", any(target_os = "linux", target_os = "macos")))]
#[allow(dead_code)]
#[path = "../../../src/terminalquery.rs"]
mod viewer;

#[cfg(feature = "models")]
pub fn open(path: &Path) -> Result<(), String> {
    model::open(path).map_err(|e| e.to_string())
}

#[cfg(not(feature = "models"))]
pub fn open(_path: &Path) -> Result<(), String> {
    Err("This leaf build does not include the 3D model viewer.".into())
}

#[cfg(all(feature = "models", target_os = "linux"))]
pub fn render(path: &Path) -> ExitCode {
    modelrender::run(path)
}

#[cfg(not(all(feature = "models", target_os = "linux")))]
pub fn render(_path: &Path) -> ExitCode {
    ExitCode::from(2)
}

#[cfg(all(test, not(feature = "models")))]
mod tests {
    use super::*;

    #[test]
    fn builds_without_models_report_that_the_viewer_is_unavailable() {
        let path = Path::new("scene.glb");
        assert!(open(path).is_err());
        assert_eq!(render(path), ExitCode::from(2));
    }
}
