//! Opens local models in Rex or a Kitty graphics terminal. SceneKit and Model I/O read
//! their own formats directly. Assimp translates the others into Collada.

use std::path::Path;

const NATIVE: &[&str] = &[
    "abc", "dae", "obj", "ply", "scn", "stl", "usd", "usda", "usdc", "usdz",
];

pub fn recognizes(path: &Path) -> bool {
    let Some(extension) = extension(path) else {
        return false;
    };
    // These extensions can also name everyday text or data files.
    !matches!(extension.as_str(), "xml" | "raw" | "txt" | "json" | "x")
        && (NATIVE.contains(&extension.as_str()) || imported_format(&extension))
}

fn extension(path: &Path) -> Option<String> {
    path.extension()?.to_str().map(str::to_ascii_lowercase)
}

#[cfg(target_os = "macos")]
fn imported_format(extension: &str) -> bool {
    asset_importer::is_extension_supported(&format!(".{extension}")).unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn imported_format(extension: &str) -> bool {
    matches!(
        extension,
        "3ds" | "3mf" | "blend" | "fbx" | "glb" | "gltf" | "ifc" | "off" | "wrl" | "x3d"
    )
}

#[derive(Debug, thiserror::Error)]
pub enum OpenFailed {
    #[cfg(not(target_os = "macos"))]
    #[error("3D models need macOS 13 or later.")]
    Platform,
    #[cfg(target_os = "macos")]
    #[error("couldn't open {} as a 3D model. {reason}", path.display())]
    Model {
        path: std::path::PathBuf,
        reason: String,
    },
}

#[cfg(not(target_os = "macos"))]
pub fn open(_: &Path) -> Result<(), OpenFailed> {
    Err(OpenFailed::Platform)
}

#[cfg(target_os = "macos")]
pub fn open(path: &Path) -> Result<(), OpenFailed> {
    mac::open(path).map_err(|reason| OpenFailed::Model {
        path: path.to_owned(),
        reason,
    })
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{NATIVE, extension, imported_format};
    use crate::{agent, helper};
    use asset_importer::Importer;
    use asset_importer::exporter::{Exporter, formats};
    use asset_importer::postprocess::PostProcessSteps;
    use std::path::Path;
    use std::process::Command;

    const HOST_NAME: &str = "leaf-model-host";
    const HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-model-host"));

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
                bytes: HOST,
                mode: 0o755,
            }],
        )?;

        let rex = agent::rex_block()
            .map(|block| {
                Ok::<_, String>((block, agent::rex_session_api_id()?, agent::rex_program()?))
            })
            .transpose()?;
        let mut terminal = if rex.is_none() {
            Some(crate::modelview::TerminalView::enter()?)
        } else {
            None
        };
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let mut launch = |model: &Path| {
            let mut command = Command::new(dir.join(HOST_NAME));
            command.arg(model).arg(&source);
            if let Some(view) = terminal.as_mut() {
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
                Some(0) => Ok(true),
                Some(65) => Ok(false),
                _ => Err(format!("The viewer exited unexpectedly ({status}).")),
            }
        };

        let unreadable =
            "The viewer couldn't read any geometry. Check the file or export it as GLB or OBJ.";
        if let Some(ext) = extension(path).filter(|ext| NATIVE.contains(&ext.as_str())) {
            if launch(&source)? {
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
        convert(&source, &model)?;
        launch(&model)?
            .then_some(())
            .ok_or_else(|| unreadable.into())
    }

    pub(super) fn convert(source: &Path, output: &Path) -> Result<(), String> {
        let scene = Importer::new()
            .import_file_with(source, |options| {
                options.with_post_process(
                    PostProcessSteps::TRIANGULATE
                        | PostProcessSteps::GEN_SMOOTH_NORMALS
                        | PostProcessSteps::VALIDATE_DATA_STRUCTURE,
                )
            })
            .map_err(|error| {
                format!(
                    "The importer couldn't read the file ({error}). Try exporting it as GLB or OBJ."
                )
            })?;
        if scene.num_meshes() == 0 {
            return Err("The file contains no meshes to display.".into());
        }
        Exporter::new()
            .export_to_file(&scene, formats::COLLADA, output)
            .map_err(|error| format!("Couldn't prepare the scene for the viewer ({error})."))
    }

    #[cfg(test)]
    pub(super) fn check(scene: &Path, original: &Path) {
        if HOST.is_empty() || helper::macos_version().is_some_and(|version| version < (13, 0)) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join(HOST_NAME);
        std::fs::write(&executable, HOST).unwrap();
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

    #[test]
    fn model_extensions_are_case_insensitive_and_leave_ambiguous_files_alone() {
        for name in ["part.OBJ", "Scene.USDZ", "figure.GlB", "room.fbx"] {
            assert!(recognizes(Path::new(name)), "{name}");
        }
        for name in ["notes.md", "data.xml", "image.raw", "code.rs", "README"] {
            assert!(!recognizes(Path::new(name)), "{name}");
        }
    }

    #[cfg(target_os = "macos")]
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

        mac::convert(&input, &output).unwrap();
        assert!(
            std::fs::read_to_string(&output)
                .unwrap()
                .contains("instance_geometry")
        );
        mac::check(&output, &input);

        std::fs::remove_file(dir.path().join("positions.bin")).unwrap();
        assert!(mac::convert(&input, &output).is_err());
    }
}
