//! File formats recognized by the host and the 3D model importer.

use std::path::Path;

pub(super) const NATIVE: &[&str] = &[
    "abc", "dae", "obj", "ply", "scn", "stl", "usd", "usda", "usdc", "usdz",
];

/// Assimp 6.0.6's import list, so leaf can identify models without linking Assimp.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) const IMPORTED: &[&str] = &[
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
    "xml",
    "zae",
    "zgl",
];

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) const IMPORTED: &[&str] = &[
    "3ds", "3mf", "blend", "fbx", "glb", "gltf", "ifc", "off", "wrl", "x3d",
];

pub fn recognizes(path: &Path) -> bool {
    let Some(ext) = extension(path) else {
        return false;
    };
    // `.abc` also names ABC music notation, which is text. Only binary
    // Alembic archives open as models.
    if ext == "abc" {
        return is_alembic(path);
    }
    if ext == "xml" {
        return imported_format("mesh.xml")
            && path
                .file_stem()
                .and_then(|stem| extension(Path::new(stem)))
                .as_deref()
                == Some("mesh")
            && is_ogre_mesh(path);
    }
    // These extensions can also name everyday text or data files.
    !matches!(ext.as_str(), "raw" | "txt" | "json" | "x")
        && (NATIVE.contains(&ext.as_str()) || imported_format(&ext))
}

fn open_regular(path: &Path) -> Option<std::fs::File> {
    if !path.is_file() {
        return None;
    }
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn is_ogre_mesh(path: &Path) -> bool {
    use quick_xml::events::Event;
    use std::io::{BufReader, Read};

    let Some(file) = open_regular(path) else {
        return false;
    };
    let mut reader = quick_xml::Reader::from_reader(BufReader::new(file.take(64 * 1024)));
    reader.config_mut().trim_text(true);
    let mut buffer = Vec::new();
    let mut skipped = Vec::new();
    let mut in_mesh = false;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Decl(_) | Event::Comment(_) | Event::PI(_)) => {}
            Ok(Event::Start(tag)) if !in_mesh && tag.name().as_ref() == "mesh" => in_mesh = true,
            Ok(Event::Empty(_)) if in_mesh => {}
            Ok(Event::Start(tag)) if in_mesh => {
                if matches!(tag.name().as_ref(), "sharedgeometry" | "submeshes") {
                    return true;
                }
                if reader.read_to_end_into(tag.name(), &mut skipped).is_err() {
                    return false;
                }
            }
            _ => return false,
        }
        buffer.clear();
    }
}

// Alembic archives are Ogawa files or, in old exports, HDF5 files.
fn is_alembic(path: &Path) -> bool {
    use std::io::Read;

    let mut magic = [0; 5];
    open_regular(path).is_some_and(|mut file| file.read_exact(&mut magic).is_ok())
        && (&magic == b"Ogawa" || magic.starts_with(b"\x89HDF"))
}

pub(super) fn extension(path: &Path) -> Option<String> {
    path.extension()?.to_str().map(str::to_ascii_lowercase)
}

pub(super) fn imported_format(extension: &str) -> bool {
    IMPORTED.binary_search(&extension).is_ok()
}
