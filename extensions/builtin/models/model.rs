//! Opens local models in Rex or a Kitty graphics terminal. SceneKit and Model I/O read
//! their own formats directly. Assimp imports the rest, and supplies meshes
//! directly to the software renderer on Linux.

use std::path::Path;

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
    "xml",
    "zae",
    "zgl",
];

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const IMPORTED: &[&str] = &[
    "3ds", "3mf", "blend", "fbx", "glb", "gltf", "ifc", "off", "wrl", "x3d",
];

pub fn recognizes(path: &Path) -> bool {
    let Some(extension) = extension(path) else {
        return false;
    };
    // `.abc` also names ABC music notation, which is text. Only binary
    // Alembic archives open as models.
    if extension == "abc" {
        return is_alembic(path);
    }
    // These extensions can also name everyday text or data files.
    !matches!(extension.as_str(), "xml" | "raw" | "txt" | "json" | "x")
        && (NATIVE.contains(&extension.as_str()) || imported_format(&extension))
}

// Alembic archives are Ogawa files or, in old exports, HDF5 files.
fn is_alembic(path: &Path) -> bool {
    use std::io::Read;

    let mut magic = [0; 5];
    std::fs::File::open(path).is_ok_and(|mut file| file.read_exact(&mut magic).is_ok())
        && (&magic == b"Ogawa" || magic.starts_with(b"\x89HDF"))
}

fn extension(path: &Path) -> Option<String> {
    path.extension()?.to_str().map(str::to_ascii_lowercase)
}

fn imported_format(extension: &str) -> bool {
    IMPORTED.binary_search(&extension).is_ok()
}

#[cfg(feature = "models")]
#[derive(Debug, thiserror::Error)]
pub enum OpenFailed {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    #[error("3D models need Linux or macOS 13 or later.")]
    Platform,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[error("couldn't open {} as a 3D model. {reason}", path.display())]
    Model {
        path: std::path::PathBuf,
        reason: String,
    },
}

#[cfg(all(feature = "models", not(any(target_os = "macos", target_os = "linux"))))]
pub fn open(_: &Path) -> Result<(), OpenFailed> {
    Err(OpenFailed::Platform)
}

#[cfg(all(feature = "models", any(target_os = "macos", target_os = "linux")))]
pub fn open(path: &Path) -> Result<(), OpenFailed> {
    open_on_platform(path).map_err(|reason| OpenFailed::Model {
        path: path.to_owned(),
        reason,
    })
}

#[cfg(all(feature = "models", target_os = "macos"))]
use mac::open as open_on_platform;

#[cfg(all(feature = "models", target_os = "linux"))]
fn open_on_platform(path: &Path) -> Result<(), String> {
    use std::process::Command;

    let source = std::path::absolute(path).map_err(|error| error.to_string())?;
    if !source
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("Name a model file.".into());
    }
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = Command::new(executable);
    command.arg("--model-render-helper").arg(source);
    let title = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    match crate::modelview::TerminalView::enter()?.run(&mut command, &title)? {
        crate::modelview::Outcome::Closed => Ok(()),
        crate::modelview::Outcome::Rejected(reason) if !reason.is_empty() => Err(reason),
        crate::modelview::Outcome::Rejected(_) => Err(
            "The viewer couldn't read any geometry. Check the file or export it as GLB or OBJ."
                .into(),
        ),
    }
}

#[cfg(all(feature = "models", any(target_os = "macos", target_os = "linux")))]
pub(crate) fn import(
    source: &Path,
    steps: asset_importer::postprocess::PostProcessSteps,
) -> Result<asset_importer::Scene, String> {
    use asset_importer::Importer;
    use asset_importer::postprocess::PostProcessSteps;
    use std::fs::File;
    use std::io::Read;

    let mut header = [0; 84];
    let unknown_suffix = extension(source)
        .is_none_or(|ext| !NATIVE.contains(&ext.as_str()) && !imported_format(&ext));
    let binary_stl = unknown_suffix
        && File::open(source).is_ok_and(|mut file| {
            let Ok(metadata) = file.metadata() else {
                return false;
            };
            if file.read_exact(&mut header).is_err() {
                return false;
            }
            let triangles = u64::from(u32::from_le_bytes([
                header[80], header[81], header[82], header[83],
            ]));
            triangles > 0 && metadata.len() == 84 + triangles * 50
        });
    // Binary STL has no magic string. Supply the suffix Assimp uses to
    // select the importer, without copying or renaming the original.
    let temp;
    let alias;
    let file = if binary_stl {
        temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        alias = temp.path().join("model.stl");
        std::os::unix::fs::symlink(source, &alias)
            .map_err(|error| format!("Couldn't prepare the STL file ({error})."))?;
        &alias
    } else {
        source
    };
    Importer::new()
        .import_file_with(file, |options| {
            options.with_post_process(
                steps
                    | PostProcessSteps::TRIANGULATE
                    | PostProcessSteps::GEN_SMOOTH_NORMALS
                    | PostProcessSteps::VALIDATE_DATA_STRUCTURE,
            )
        })
        .map_err(|error| {
            format!(
                "The importer couldn't read the file ({error}). Try exporting it as GLB or OBJ."
            )
        })
}

#[cfg(all(feature = "models", any(target_os = "macos", target_os = "linux")))]
pub(crate) fn is_gltf(scene: &asset_importer::Scene) -> bool {
    use asset_importer::metadata::common_metadata::SOURCE_FORMAT;

    scene.metadata().is_ok_and(|metadata| {
        metadata
            .get_string(SOURCE_FORMAT)
            .is_some_and(|format| format.starts_with("glTF"))
    })
}

#[cfg(all(feature = "models", target_os = "macos"))]
mod mac {
    use super::{NATIVE, extension, imported_format};
    use crate::modelview::Outcome;
    use crate::{agent, helper};
    use asset_importer::exporter::{Exporter, formats};
    use asset_importer::postprocess::PostProcessSteps;
    use std::path::Path;
    use std::process::Command;

    const HOST_NAME: &str = "leaf-model-host";
    const HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-model-host.gz"));

    pub(super) fn open(path: &Path) -> Result<(), String> {
        let source = std::path::absolute(path).map_err(|error| error.to_string())?;
        let metadata = source.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err("Name a model file.".into());
        }
        if helper::macos_version().is_some_and(|version| version < (13, 0)) {
            return Err("The model viewer needs macOS 13 or later.".into());
        }
        if HOST.is_empty() {
            return Err(
                "Install Apple's Swift toolchain and rebuild leaf to get the model viewer.".into(),
            );
        }
        let dir = helper::unpack(
            "model",
            "3D model viewer",
            &[helper::Part {
                name: HOST_NAME,
                gzip: HOST,
                mode: 0o755,
            }],
        )?;

        let rex = agent::rex_block()
            .map(|block| {
                Ok::<_, String>((block, agent::rex_session_api_id()?, agent::rex_program()?))
            })
            .transpose()?;
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let launch = |model: &Path, gltf: bool| {
            let mut command = Command::new(dir.join(HOST_NAME));
            command
                .arg(model)
                .arg(&source)
                .env("LEAF_MODEL_GLTF", if gltf { "1" } else { "0" });
            if rex.is_none() {
                let mut view = crate::modelview::TerminalView::enter()?;
                return view.run(&mut command, &title);
            }
            if let Some((block, session, rex)) = &rex {
                command
                    .env("REX_SESSION", session)
                    .env("REX_BLOCK", block)
                    .env("LEAF_REX", rex);
            }
            let status = command
                .status()
                .map_err(|error| format!("Couldn't start the viewer ({error})."))?;
            match status.code() {
                Some(0) => Ok(Outcome::Closed),
                Some(65) => Ok(Outcome::Rejected(String::new())),
                _ => Err(format!("The viewer exited unexpectedly ({status}).")),
            }
        };

        let unreadable =
            "The viewer couldn't read any geometry. Check the file or export it as GLB or OBJ.";
        if let Some(ext) = extension(path).filter(|ext| NATIVE.contains(&ext.as_str())) {
            if let Outcome::Closed = launch(&source, false)? {
                return Ok(());
            }
            if !imported_format(&ext) {
                return Err(unreadable.into());
            }
        }
        // The Collada exporter can also write textures. Keep them next to
        // the converted scene until the viewer closes.
        let converted = tempfile::Builder::new()
            .prefix("leaf-model-")
            .tempdir()
            .map_err(|error| format!("Couldn't create a temporary folder ({error})."))?;
        let model = converted.path().join("model.dae");
        let gltf = convert(&source, &model)?;
        match launch(&model, gltf)? {
            Outcome::Closed => Ok(()),
            Outcome::Rejected(reason) if !reason.is_empty() => Err(reason),
            Outcome::Rejected(_) => Err(unreadable.into()),
        }
    }

    pub(super) fn convert(source: &Path, output: &Path) -> Result<bool, String> {
        let scene = super::import(source, PostProcessSteps::empty())?;
        if scene.num_meshes() == 0 {
            return Err("The file contains no meshes to display.".into());
        }
        let gltf = super::is_gltf(&scene);
        Exporter::new()
            .export_to_file(&scene, formats::COLLADA, output)
            .map_err(|error| format!("Couldn't prepare the scene for the viewer ({error})."))?;
        Ok(gltf)
    }

    #[cfg(test)]
    pub(super) fn check(scene: &Path, original: &Path) {
        if HOST.is_empty() || helper::macos_version().is_some_and(|version| version < (13, 0)) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join(HOST_NAME);
        helper::write_gzip(&executable, HOST).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let status = Command::new(executable)
            .args([scene, original, Path::new("--check")])
            .status()
            .unwrap();
        assert!(
            status.success(),
            "SceneKit couldn't open {} ({status})",
            scene.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(feature = "models", any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn the_import_list_matches_the_bundled_assimp() {
        let list = asset_importer::get_import_extensions_list();
        let extensions: Vec<_> = list.iter().map(|ext| ext.trim_start_matches('.')).collect();
        assert_eq!(extensions, IMPORTED);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn less_common_imports_are_recognized_without_claiming_ambiguous_suffixes() {
        for name in ["scene.irrmesh", "city.IFCZIP", "part.step", "avatar.vrm"] {
            assert!(recognizes(Path::new(name)), "{name}");
        }
        for name in ["file.x", "notes.txt", "data.json", "mesh.xml", "photo.raw"] {
            assert!(!recognizes(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn model_extensions_are_case_insensitive_and_leave_ambiguous_files_alone() {
        for name in ["part.OBJ", "Scene.USDZ", "figure.GlB", "room.fbx"] {
            assert!(recognizes(Path::new(name)), "{name}");
        }
        for name in ["notes.md", "data.xml", "image.raw", "code.rs", "README"] {
            assert!(!recognizes(Path::new(name)), "{name}");
        }
    }

    #[cfg(all(feature = "models", target_os = "macos"))]
    #[test]
    fn assimp_imports_gltf_geometry_and_rejects_invalid_models() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("Triangle model.gltf");
        let output = dir.path().join("model.dae");
        let positions: [f32; 9] = [0., 0., 0., 1., 0., 0., 0., 1., 0.];
        let bytes: Vec<u8> = positions.into_iter().flat_map(f32::to_le_bytes).collect();
        std::fs::write(dir.path().join("positions.bin"), bytes).unwrap();
        std::fs::write(
            &input,
            r#"{
                "asset": {"version": "2.0"},
                "scenes": [{"nodes": [0]}], "scene": 0,
                "nodes": [{"mesh": 0, "translation": [2, 0, 0]}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
                "buffers": [{"uri": "positions.bin", "byteLength": 36}],
                "bufferViews": [{"buffer": 0, "byteLength": 36, "target": 34962}],
                "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3,
                    "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]}]
            }"#,
        )
        .unwrap();

        assert!(mac::convert(&input, &output).unwrap());
        assert!(
            std::fs::read_to_string(&output)
                .unwrap()
                .contains("instance_geometry")
        );
        mac::check(&output, &input);

        std::fs::remove_file(dir.path().join("positions.bin")).unwrap();
        assert!(mac::convert(&input, &output).is_err());
    }

    #[cfg(all(feature = "models", target_os = "macos"))]
    #[test]
    fn a_binary_stl_with_a_blank_header_imports_without_its_extension() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("triangle");
        let output = dir.path().join("model.dae");
        let mut bytes = vec![0; 80];
        bytes.extend(1u32.to_le_bytes());
        let normal_and_vertices: [f32; 12] = [0., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1., 0.];
        bytes.extend(normal_and_vertices.into_iter().flat_map(f32::to_le_bytes));
        bytes.extend(0u16.to_le_bytes());
        std::fs::write(&input, bytes).unwrap();

        assert!(!mac::convert(&input, &output).unwrap());
        mac::check(&output, &input);

        let renamed = dir.path().join("triangle.bin");
        std::fs::rename(&input, &renamed).unwrap();
        assert!(!mac::convert(&renamed, &output).unwrap());
    }

    #[test]
    fn abc_files_open_as_models_only_when_they_are_alembic_archives() {
        let dir = tempfile::tempdir().unwrap();
        let tune = dir.path().join("reel.abc");
        std::fs::write(&tune, "X:1\nT:The Reel\nK:D\n|:DFA dAF:|\n").unwrap();
        let archive = dir.path().join("shot.ABC");
        std::fs::write(&archive, b"Ogawa\xff\x00\x01").unwrap();

        assert!(!recognizes(&tune));
        assert!(recognizes(&archive));
    }
}
