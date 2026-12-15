//! Compiles the Highlights lexers to Rust on every target, and Leaf's
//! native pane helpers on macOS so they can be embedded in
//! the leaf binary: the WebKit browser (src/browser.swift and its entry
//! point, src/browser/main.swift), the iOS Simulator (src/simulator.swift
//! and 3D model viewer (with the pane code in src/pane.swift), the audio player's captions
//! (src/captions.swift), and the app that opens Markdown clicked in Rex
//! (src/links.swift). Elsewhere, or without Apple's Swift toolchain, an
//! empty helper is embedded and `leaf browser`, `leaf sim open` or the
//! player says so.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::{Compression, write::GzEncoder};

/// A helper Leaf embeds.
struct Helper {
    /// Its file name in OUT_DIR.
    name: &'static str,
    sources: &'static [&'static str],
    /// True when no source is a main.swift, so the entry point is `@main`.
    library: bool,
    /// What a warning calls it.
    what: &'static str,
}

const HELPERS: &[Helper] = &[
    Helper {
        name: "leaf-webkit-host",
        sources: &[
            "src/browser.swift",
            "src/rex-layout.swift",
            "src/browser/surface.swift",
            "src/browser/design-shot.swift",
            "src/pane-output.swift",
            "src/browser/main.swift",
        ],
        library: false,
        what: "the WebKit browser helper",
    },
    Helper {
        name: "leaf-sim-host",
        sources: &[
            "src/pane.swift",
            "src/rex-layout.swift",
            "src/scrcpy.swift",
            "src/simulator.swift",
            "src/simagent.swift",
            "src/pane-output.swift",
            "src/sim-surface.swift",
        ],
        library: true,
        what: "the iOS Simulator helper",
    },
    #[cfg(feature = "models")]
    Helper {
        name: "leaf-model-host",
        sources: &[
            "src/pane.swift",
            "src/rex-layout.swift",
            "src/model.swift",
            "src/model-surface.swift",
        ],
        library: true,
        what: "the 3D model viewer",
    },
    Helper {
        name: "leaf-captions",
        sources: &["src/captions.swift"],
        library: true,
        what: "the audio captions helper",
    },
    Helper {
        name: "leaf-links",
        sources: &["src/links.swift"],
        library: true,
        what: "the Leaf Links helper",
    },
];

fn main() {
    println!(
        "cargo:rustc-env=LEAF_TARGET={}",
        env::var("TARGET").expect("Cargo sets TARGET")
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    // The lexers, the scripts and the native helpers don't depend on each
    // other, so they're built at once: one after another, the Swift helpers
    // alone keep a release build waiting for minutes on macOS.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let options = wasm2rs::TranspileOptions::default()
                .with_entry_exports(Some(vec!["highlight".into()]))
                .with_named_exports(true)
                .with_named_imports(true)
                .with_reentrant_imports(true)
                .with_call_depth_limit(Some(128));
            wasm2rs::build::transpile_to_out_dir_with_options(
                "vendor/highlights/highlights.wasm",
                "highlights.rs",
                &options,
            )
            .expect("compile the bundled Highlights lexers");
        });
        for (name, source) in [
            ("pele.js.gz", "vendor/pele/pele.global.js"),
            ("react-grab.js.gz", "vendor/react-grab/react-grab.js"),
        ] {
            println!("cargo:rerun-if-changed={source}");
            let target = out.join(name);
            scope.spawn(move || pack(Path::new(source), &target).expect("pack a bundled script"));
        }
        native_helpers(&out);
    });
}

fn pack(source: &Path, target: &Path) -> std::io::Result<()> {
    let mut input = fs::File::open(source)?;
    let output = fs::File::create(target)?;
    if input.metadata()?.len() != 0 {
        let mut encoder = GzEncoder::new(output, Compression::best());
        std::io::copy(&mut input, &mut encoder)?;
        encoder.finish()?;
    }
    Ok(())
}

/// Compresses the helper `name` in `out` for embedding, as `name.gz`.
fn pack_helper(out: &Path, name: &str) {
    pack(&out.join(name), &out.join(format!("{name}.gz"))).expect("pack a native helper");
}

fn native_helpers(out: &Path) {
    for helper in HELPERS {
        for source in helper.sources {
            println!("cargo:rerun-if-changed={source}");
        }
    }
    println!("cargo:rerun-if-changed={DUO_HINGE_SOURCE}");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    let target = env::var("TARGET").expect("Cargo sets TARGET");

    let Some(arch) = target.strip_suffix("-apple-darwin") else {
        for name in HELPERS.iter().map(|h| h.name).chain([DUO_HINGE]) {
            fs::write(out.join(name), []).expect("write an empty helper");
            pack_helper(out, name);
        }
        return;
    };
    let arch = if arch == "aarch64" { "arm64" } else { arch };
    // The helpers use macOS 13 API, whatever Leaf itself targets.
    let triple = format!("{arch}-apple-macos13.0");
    // Each helper is its own compiler run, so they all run at once.
    let any_failed = std::thread::scope(|scope| {
        let hinge = scope.spawn(|| {
            let output = out.join(DUO_HINGE);
            let built = compile_duo_hinge(arch, &output);
            if !built {
                fs::write(&output, []).expect("write an empty helper");
            }
            pack_helper(out, DUO_HINGE);
            built
        });
        let helpers: Vec<_> = HELPERS
            .iter()
            .map(|helper| {
                let triple = &triple;
                scope.spawn(move || {
                    let output = out.join(helper.name);
                    let built = compile(triple, helper, &output);
                    if !built {
                        fs::write(&output, []).expect("write an empty helper");
                    }
                    pack_helper(out, helper.name);
                    built
                })
            })
            .collect();
        // A panic (a helper that must build and didn't) carries on to the build.
        let join = |handle: std::thread::ScopedJoinHandle<'_, bool>| {
            handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        };
        let mut built = join(hinge);
        for handle in helpers {
            built &= join(handle);
        }
        !built
    });
    if any_failed {
        // Without a helper, try again once a toolchain appears: Cargo reruns
        // this script while a watched path is missing or has changed.
        println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
        for swiftc in [
            "/Library/Developer/CommandLineTools/usr/bin/swiftc",
            "/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin/swiftc",
        ] {
            println!("cargo:rerun-if-changed={swiftc}");
        }
        // And the iOS Simulator SDK, which the Duo's hinge helper needs.
        println!(
            "cargo:rerun-if-changed=/Applications/Xcode.app/Contents/Developer/Platforms/iPhoneSimulator.platform/Developer/SDKs/iPhoneSimulator.sdk"
        );
    }
}

/// The iPhone Duo's hinge helper: an iOS Simulator program the simulator pane
/// runs inside the device (`simctl spawn`), so it's built for the simulator
/// SDK, not for macOS.
const DUO_HINGE: &str = "leaf-duo-hinge";
const DUO_HINGE_SOURCE: &str = "src/duo-hinge.m";

/// Compiles the hinge helper for the simulator on this Mac's architecture;
/// false (after a warning) when it couldn't be built. The pane then still
/// shows the Duo, but its iOS stays on the cover screen.
fn compile_duo_hinge(arch: &str, output: &Path) -> bool {
    let result = Command::new("xcrun")
        .args([
            "-sdk",
            "iphonesimulator",
            "clang",
            "-O2",
            "-fobjc-arc",
            "-target",
        ])
        .arg(format!("{arch}-apple-ios17.0-simulator"))
        .args([
            "-framework",
            "Foundation",
            "-framework",
            "IOKit",
            DUO_HINGE_SOURCE,
            "-o",
        ])
        .arg(output)
        .env_remove("MACOSX_DEPLOYMENT_TARGET")
        .env_remove("IPHONEOS_DEPLOYMENT_TARGET")
        .status();
    // A release must never ship a Duo that can't unfold, as with the helpers.
    let failed = !matches!(&result, Ok(status) if status.success());
    if failed && env::var_os("CI").is_some() {
        panic!("could not compile {DUO_HINGE_SOURCE} for the iOS Simulator: {result:?}");
    }
    match result {
        Ok(status) if status.success() => true,
        Ok(status) => {
            println!(
                "cargo:warning=the iPhone Duo hinge helper failed to compile ({status}); the Duo's iOS will stay on its cover screen in this build"
            );
            false
        }
        Err(error) => {
            println!(
                "cargo:warning=xcrun wasn't found ({error}); the iPhone Duo hinge helper will be unavailable. Install Xcode with the iOS Simulator SDK."
            );
            false
        }
    }
}

/// Compiles one helper; false (after a warning) when it couldn't be built.
fn compile(triple: &str, helper: &Helper, output: &Path) -> bool {
    let what = helper.what;
    let mut command = Command::new("xcrun");
    command.args(["swiftc", "-O", "-swift-version", "5", "-target", triple]);
    if helper.library {
        command.arg("-parse-as-library");
    }
    let result = command
        .args(helper.sources)
        .arg("-o")
        .arg(output)
        .env_remove("MACOSX_DEPLOYMENT_TARGET")
        .status();
    let failed = match &result {
        Ok(status) => !status.success(),
        Err(_) => true,
    };
    // A release must never ship without its helpers.
    if failed && env::var_os("CI").is_some() {
        panic!(
            "could not compile {} for {triple}: {result:?}",
            helper.sources.join(" ")
        );
    }
    match result {
        Ok(status) if status.success() => return true,
        Ok(status) => println!(
            "cargo:warning={what} failed to compile ({status}); it will be unavailable in this build"
        ),
        Err(error) => println!(
            "cargo:warning=Apple's Swift toolchain wasn't found ({error}); {what} will be unavailable. Install the Xcode Command Line Tools with `xcode-select --install`."
        ),
    }
    false
}
