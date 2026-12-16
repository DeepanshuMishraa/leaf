//! 3D model format recognition and runtime hook for the `leaf-models` backend.

use std::path::Path;
use std::process::ExitCode;
use std::sync::OnceLock;

const NATIVE: &[&str] = &[
    "abc", "dae", "obj", "ply", "scn", "stl", "usd", "usda", "usdc", "usdz",
];

/// Assimp 6.0.6's import list, so leaf can identify models without linking Assimp.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const IMPORTED: &[&str] = &[
    "3d",
    "3ds",
    "3mf",
    "ac",
    "ac3d",
    "acc",
    "amf",
    "ase",
    "ask",
    "assbin",
    "b3d",
    "blend",
    "bsp",
    "bvh",
    "cob",
    "csm",
    "dae",
    "dxf",
    "enff",
    "fbx",
    "glb",
    "gltf",
    "hmp",
    "ifc",
    "ifczip",
    "iqm",
    "irr",
    "irrmesh",
    "lwo",
    "lws",
    "lxo",
    "md2",
    "md3",
    "md5anim",
    "md5camera",
    "md5mesh",
    "mdc",
    "mdl",
    "mesh",
    "mesh.xml",
    "mot",
    "ms3d",
    "ndo",
    "nff",
    "obj",
    "off",
    "ogex",
    "pk3",
    "ply",
    "pmx",
    "prj",
    "q3o",
    "q3s",
    "raw",
    "scn",
    "sib",
    "smd",
    "step",
    "stl",
    "stp",
    "ter",
    "uc",
    "vrm",
    "vta",
    "x",
    "x3d",
    "x3db",
    "xgl",
    "zgl",
];

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const IMPORTED: &[&str] = &[];

pub fn recognizes(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".mesh.xml") {
        return IMPORTED.contains(&"mesh.xml");
    }
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    NATIVE.contains(&ext.as_str()) || IMPORTED.contains(&ext.as_str())
}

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
