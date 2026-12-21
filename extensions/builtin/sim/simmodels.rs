//! The simulator pane's 3D devices. They aren't shipped inside leaf, or kept
//! in its repository, so nobody downloads them just by upgrading:
//! `leaf sim install` lists them, asks, downloads them from leaf's model
//! store, checks each against its size and checksum, and turns the simulator
//! on in leaf's config so Rex's palette offers it. macOS only.
//!
//! The store is the Cloudflare R2 bucket `leaf-sim-models`, served at
//! `STORE`. A changed model goes up under a new version folder, and `STORE`
//! and the manifest move to it, so a URL always names the same bytes:
//!
//! ```text
//! wrangler r2 object put leaf-sim-models/v2/<file> --file <file> \
//!   --content-type model/vnd.usdz+zip \
//!   --cache-control "public, max-age=31536000, immutable" --remote
//! ```
//!
//! The models, and what the pane relies on in each (see `Phone.models` in
//! src/simulator.swift):
//!
//! - iphone-duo-open.usdz: the iPhone Duo, open, baked for leaf from "Apple
//!   iPhone Duo Fold Night Sky 2026" by extraakash
//!   (https://sketchfab.com/AakashMansukhani), Sketchfab Standard. Screen
//!   COLOUR_Cherry_Screen, cover display C_NS_Screen_Outer; the pane folds
//!   it by turning the left half half a turn about x = 0, z = 0.002584.
//! - iphone.usdz: the iPhone 18 Pro Max (burgundy), made for leaf by its
//!   author. The file kept the name it shipped under. Screen material
//!   COLOUR_Cherry_Screen.
//! - iphone-17-pro-max.usdz: the iPhone 17 Pro Max in silver, supplied by
//!   leaf's author. Screen _7ProMax_Screen, facing -Z, under cover glass
//!   _7ProMax_glass.
//! - ipad-pro.usdz: "Apple iPad Pro" by DatSketch, CC BY-NC 4.0.
//!   https://sketchfab.com/3d-models/apple-ipad-pro-e5ffb3c80b2d4d6690249f8ee2bdafbe
//!   Pencil and wallpaper removed, scale and materials adjusted, screen
//!   mesh baked onto its local XY plane facing +Z. Material: screen.
//! - galaxy-s26-ultra.usdz: the Galaxy model supplied for the Android pane.
//!   Screen material Screen, facing +Z on the mesh's local XY plane.

use std::fmt;
use std::fs;
use std::io::{self, IsTerminal, Read as _, Write};
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::spinner;

/// Where the models are served from. A new set of models goes under a new
/// version, so a file's URL always names the same bytes.
const STORE: &str = "https://leaf-models.dipxsy.app/v1";
const USER_AGENT: &str = concat!("leaf/", env!("CARGO_PKG_VERSION"));

/// One device model in the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    /// Its file name, in the store and on disk.
    pub file: &'static str,
    /// The devices it is drawn for.
    pub devices: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

/// Models downloaded by the iOS install option.
const IOS_MODELS: [Model; 4] = [
    Model {
        file: "iphone-duo-open.usdz",
        devices: "iPhone Duo (folds and opens)",
        bytes: 5_518_334,
        sha256: "35a0d21666ba69c778678c85625eb1e630302c078808fe0c2b47b49f5a04daab",
    },
    Model {
        file: "iphone.usdz",
        devices: "iPhone 18 Pro Max",
        bytes: 2_018_308,
        sha256: "6d25abe9fa1e05e0fac98e18055071cf638212700a5e186b19aea54d464cc04d",
    },
    Model {
        file: "iphone-17-pro-max.usdz",
        devices: "iPhone 17 Pro Max",
        bytes: 5_347_715,
        sha256: "47f01e5ec7d22832d392389606617d6c5fe4a184f04212fbc7acfb9ae82f7a2c",
    },
    Model {
        file: "ipad-pro.usdz",
        devices: "iPad Pro (all iPads)",
        bytes: 1_434_104,
        sha256: "3d5214281ec2d0ed0de5d280f6803244ebca6279a85a620ba8cefbd2a5b4c3db",
    },
];

pub const GALAXY: Model = Model {
    file: "galaxy-s26-ultra.usdz",
    devices: "Galaxy S26 Ultra",
    bytes: 5_079_819,
    sha256: "92acc696248a28a1d15685a23e88c7e3bfd2553d2ba1773e84a7ee34b0034658",
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Ios,
    Android,
}

impl Platform {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ios" => Some(Self::Ios),
            "android" => Some(Self::Android),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ios => "iOS",
            Self::Android => "Android",
        }
    }

    pub(crate) fn models(self) -> &'static [Model] {
        match self {
            Self::Ios => &IOS_MODELS,
            Self::Android => std::slice::from_ref(&GALAXY),
        }
    }
}

fn all_models() -> impl Iterator<Item = &'static Model> {
    IOS_MODELS.iter().chain([&GALAXY])
}

/// Why the models couldn't be installed or found.
#[derive(Debug)]
pub enum ModelsFailed {
    /// HOME is unset, so there's no Library folder to keep them in.
    NoHome,
    /// The person said no, or there was no one to ask.
    Declined {
        interactive: bool,
    },
    Download {
        file: &'static str,
        url: String,
        cause: String,
    },
    Corrupt {
        file: &'static str,
        expected: &'static str,
        actual: String,
    },
    Disk {
        path: PathBuf,
        cause: io::Error,
    },
}

impl fmt::Display for ModelsFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelsFailed::NoHome => write!(
                f,
                "HOME is unset, so there's nowhere to keep the simulator's 3D models. Set HOME and run `leaf sim install` again."
            ),
            ModelsFailed::Declined { interactive: true } => write!(
                f,
                "nothing was installed. Run `leaf sim install` again when you want the simulator pane."
            ),
            ModelsFailed::Declined { interactive: false } => write!(
                f,
                "`leaf sim install` needs a yes before it downloads, and there's no terminal to ask in. Run `leaf sim install --yes` to accept."
            ),
            ModelsFailed::Download { file, url, cause } => write!(
                f,
                "couldn't download {file} from {url} ({cause}). The models already installed are kept; check the connection and run `leaf sim install` again to finish."
            ),
            ModelsFailed::Corrupt {
                file,
                expected,
                actual,
            } => write!(
                f,
                "{file} arrived damaged (its SHA-256 is {actual}, not {expected}), so it was thrown away. Run `leaf sim install` again; if it keeps happening, please report it."
            ),
            ModelsFailed::Disk { path, cause } => write!(
                f,
                "couldn't write {} ({cause}). Nothing there was changed; free some space or fix its permissions, then run `leaf sim install` again.",
                path.display()
            ),
        }
    }
}

impl From<ModelsFailed> for String {
    fn from(failed: ModelsFailed) -> String {
        failed.to_string()
    }
}

impl Model {
    fn url(&self) -> String {
        format!("{STORE}/{}", self.file)
    }

    /// True when it's on disk whole: its size and SHA-256 match. A damaged
    /// or half-replaced file counts as missing, so `leaf sim install`
    /// fetches it again.
    fn installed(&self) -> Result<bool, ModelsFailed> {
        Ok(self.is_whole(&dir()?.join(self.file)))
    }

    /// True when `path` holds exactly this model.
    fn is_whole(&self, path: &std::path::Path) -> bool {
        if !fs::metadata(path).is_ok_and(|meta| meta.len() == self.bytes) {
            return false;
        }
        let Ok(mut file) = fs::File::open(path) else {
            return false;
        };
        let mut hash = Sha256::new();
        let mut chunk = [0; 64 * 1024];
        loop {
            match file.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => hash.update(&chunk[..read]),
                Err(_) => return false,
            }
        }
        hex(&hash.finalize()) == self.sha256
    }
}

/// Where the models live: `~/Library/Application Support/leaf/simulator`.
pub fn dir() -> Result<PathBuf, ModelsFailed> {
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .ok_or(ModelsFailed::NoHome)?;
    Ok(PathBuf::from(home).join("Library/Application Support/leaf/simulator"))
}

/// The models not yet installed.
fn missing(models: &[Model]) -> Result<Vec<Model>, ModelsFailed> {
    let mut missing = Vec::new();
    for &model in models {
        if !model.installed()? {
            missing.push(model);
        }
    }
    Ok(missing)
}

/// The installed model `file`, or None when that file isn't one leaf ships
/// or it isn't on disk whole.
pub fn path(file: &str) -> Result<Option<PathBuf>, ModelsFailed> {
    let Some(model) = all_models().find(|model| model.file == file) else {
        return Ok(None);
    };
    if model.installed()? {
        Ok(Some(dir()?.join(model.file)))
    } else {
        Ok(None)
    }
}

/// `leaf sim install`: lists the models, asks (unless `yes`), downloads the
/// missing ones, turns the simulator on in leaf's config and has Rex reload
/// its palette.
pub fn install(platform: Option<Platform>, yes: bool) -> Result<(), ModelsFailed> {
    let platform = match platform {
        Some(platform) => platform,
        None if yes => Platform::Ios,
        None => select_platform()?,
    };
    let models = platform.models();
    let dir = dir()?;
    let missing = missing(models)?;
    println!("{} simulator models\n", platform.name());
    let width = models
        .iter()
        .map(|model| model.devices.len())
        .max()
        .unwrap_or(0);
    for model in models {
        let state = if missing.contains(model) {
            ""
        } else {
            "  installed"
        };
        println!(
            "  {:<width$}  {:>8}{state}",
            model.devices,
            spinner::megabytes(model.bytes)
        );
    }
    if platform == Platform::Ios {
        println!("\n  iPad Pro adapted from DatSketch’s model (CC BY-NC 4.0, noncommercial use).");
        println!("  https://creativecommons.org/licenses/by-nc/4.0/");
    }
    if missing.is_empty() {
        println!("\nAll installed in {}.", dir.display());
    } else {
        let total: u64 = missing.iter().map(|model| model.bytes).sum();
        println!(
            "\n{} to download ({}) into {}.",
            plural(missing.len(), "model"),
            spinner::megabytes(total),
            dir.display()
        );
        if !yes {
            confirm("Install them?")?;
        }
        fs::create_dir_all(&dir).map_err(|cause| ModelsFailed::Disk {
            path: dir.clone(),
            cause,
        })?;
        for model in &missing {
            spinner::step(&format!("Downloading {}", model.devices), |spinner| {
                fetch(model, |got| {
                    spinner.detail(format!(
                        "({} of {})",
                        spinner::megabytes(got),
                        spinner::megabytes(model.bytes)
                    ))
                })
            })?;
        }
    }
    let config = crate::config::enable_simulator()
        .map_err(|(path, cause)| ModelsFailed::Disk { path, cause })?;
    println!("Turned the simulator on in {}.", config.display());
    if reload_rex() {
        println!("Rex's palette now has Leaf: Open Simulator….");
    } else {
        println!(
            "Restart Rex (or run `rex config reload`) to see Leaf: Open Simulator… in its palette."
        );
    }
    if platform == Platform::Android && !crate::androidsim::sdk_installed() {
        println!("{}", crate::androidsim::SETUP);
    }
    println!("From a terminal: `leaf sim list`, then `leaf sim open <udid>` in a Rex pane.");
    Ok(())
}

/// Picks a platform without taking over the terminal's alternate screen.
fn select_platform() -> Result<Platform, ModelsFailed> {
    use crossterm::{
        cursor::MoveUp,
        event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
        execute,
        style::{Color, Print, ResetColor, SetForegroundColor},
        terminal::{Clear, ClearType, disable_raw_mode, enable_raw_mode},
    };

    // Draw on stderr when stdout is redirected, so `leaf sim install > log`
    // still asks.
    let mut out: Box<dyn Write> = if io::stdout().is_terminal() {
        Box::new(io::stdout())
    } else if io::stderr().is_terminal() {
        Box::new(io::stderr())
    } else {
        return Err(ModelsFailed::Declined { interactive: false });
    };
    if !io::stdin().is_terminal() {
        return Err(ModelsFailed::Declined { interactive: false });
    }
    let failed = |cause| ModelsFailed::Disk {
        path: PathBuf::from("terminal"),
        cause,
    };
    writeln!(
        out,
        "Choose a simulator platform  ↑/↓ or 1/2, Enter to select, Esc to cancel"
    )
    .map_err(failed)?;
    enable_raw_mode().map_err(failed)?;
    let mut selected = Platform::Ios;
    let result = (|| {
        loop {
            for (platform, number, label, color) in [
                (Platform::Ios, "1", "iPhone and iPad (iOS)", Color::Blue),
                (Platform::Android, "2", "Android", Color::Green),
            ] {
                let cursor = if selected == platform { "❯" } else { " " };
                execute!(
                    out,
                    Clear(ClearType::CurrentLine),
                    SetForegroundColor(color),
                    Print(format!("  {cursor} {number}. {label}")),
                    ResetColor,
                    Print("\r\n")
                )
                .map_err(failed)?;
            }
            loop {
                let Event::Key(key) = event::read().map_err(failed)? else {
                    continue;
                };
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                match key.code {
                    KeyCode::Enter => return Ok(selected),
                    KeyCode::Esc | KeyCode::Char('q') => {
                        return Err(ModelsFailed::Declined { interactive: true });
                    }
                    KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Err(ModelsFailed::Declined { interactive: true });
                    }
                    KeyCode::Up | KeyCode::Left | KeyCode::Char('1') => selected = Platform::Ios,
                    KeyCode::Down | KeyCode::Right | KeyCode::Char('2') => {
                        selected = Platform::Android
                    }
                    KeyCode::Tab => {
                        selected = if selected == Platform::Ios {
                            Platform::Android
                        } else {
                            Platform::Ios
                        }
                    }
                    _ => continue,
                }
                execute!(out, MoveUp(2)).map_err(failed)?;
                break;
            }
        }
    })();
    let restored = disable_raw_mode().map_err(failed);
    result.and_then(|platform| restored.map(|()| platform))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Asks a yes-or-no question on the terminal; anything but yes declines.
fn confirm(question: &str) -> Result<(), ModelsFailed> {
    if !io::stdin().is_terminal() {
        return Err(ModelsFailed::Declined { interactive: false });
    }
    print!("{question} [y/N] ");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    let _ = io::stdin().read_line(&mut answer);
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(ModelsFailed::Declined { interactive: true })
    }
}

/// Downloads `model` beside its place, checks its size and checksum, then
/// moves it in; a failed download leaves nothing behind.
fn fetch(model: &Model, progress: impl Fn(u64)) -> Result<(), ModelsFailed> {
    let url = model.url();
    let failed = |cause: String| ModelsFailed::Download {
        file: model.file,
        url: url.clone(),
        cause,
    };
    let dir = dir()?;
    let target = dir.join(model.file);
    // Each process downloads into a file of its own, so two installs at
    // once can't truncate or publish each other's half-written download.
    let partial = dir.join(format!("{}.{}.partial", model.file, std::process::id()));
    let disk = |path: &PathBuf| {
        let path = path.clone();
        move |cause| ModelsFailed::Disk { path, cause }
    };
    let body = ureq::get(&url)
        .header("user-agent", USER_AGENT)
        .call()
        .map_err(|e| failed(e.to_string()))?
        .into_body();
    let mut reader = body.into_with_config().limit(model.bytes + 1).reader();
    let mut out = fs::File::create(&partial).map_err(disk(&partial))?;
    let mut hash = Sha256::new();
    let mut got = 0u64;
    let mut chunk = [0; 64 * 1024];
    let result = (|| {
        loop {
            let read = reader.read(&mut chunk).map_err(|e| failed(e.to_string()))?;
            if read == 0 {
                break;
            }
            hash.update(&chunk[..read]);
            out.write_all(&chunk[..read]).map_err(disk(&partial))?;
            got += read as u64;
            progress(got);
        }
        let actual = hex(&hash.finalize());
        if got != model.bytes || actual != model.sha256 {
            return Err(ModelsFailed::Corrupt {
                file: model.file,
                expected: model.sha256,
                actual,
            });
        }
        out.sync_all().map_err(disk(&partial))?;
        fs::rename(&partial, &target).map_err(disk(&target))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// Has Rex read its config again, so the palette's simulator actions match
/// leaf's config; false when Rex isn't there to ask. A bare `rex config
/// reload` isn't enough: the Rex app refetches its actions only when init.lua
/// changed, so this rewrites the plugin's open line, which names the
/// simulator once it's on.
fn reload_rex() -> bool {
    crate::plugin::note_open(&crate::remote::state()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_are_sha256_hex() {
        for model in all_models() {
            assert_eq!(model.sha256.len(), 64, "{}", model.file);
            assert!(
                model.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "{}",
                model.file
            );
        }
    }

    #[test]
    fn a_damaged_model_of_the_right_size_is_missing() {
        let dir = std::env::temp_dir().join(format!("leaf-simmodels-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("model.usdz");
        let bytes = b"leaf model bytes";
        let right = Model {
            file: "model.usdz",
            devices: "test",
            bytes: bytes.len() as u64,
            // `printf 'leaf model bytes' | shasum -a 256`
            sha256: "263bcf23644ae362f22c13b0a08b0f27087d056a2ac5b82c6a72378bc47fc79f",
        };
        fs::write(&path, bytes).expect("write");
        assert!(right.is_whole(&path));
        // Same size, one byte changed.
        let mut damaged = bytes.to_vec();
        damaged[3] ^= 1;
        fs::write(&path, &damaged).expect("write");
        assert!(!right.is_whole(&path));
        // Wrong size.
        fs::write(&path, b"short").expect("write");
        assert!(!right.is_whole(&path));
        assert!(!right.is_whole(&dir.join("absent.usdz")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn urls_are_versioned() {
        assert!(IOS_MODELS[0].url().ends_with("/v1/iphone-duo-open.usdz"));
        assert!(
            IOS_MODELS
                .iter()
                .any(|model| model.url().ends_with("/v1/iphone-17-pro-max.usdz"))
        );
    }
}
