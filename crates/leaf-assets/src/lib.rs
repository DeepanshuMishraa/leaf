//! Embedded build artifacts: compressed bundled scripts and macOS native pane helpers.

pub const TARGET: &str = env!("LEAF_TARGET");
pub const RELEASE_KEY: &str = concat!(env!("CARGO_PKG_VERSION"), "/", env!("LEAF_TARGET"));

pub const WEBKIT_HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-webkit-host.gz"));
pub const SIM_HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-sim-host.gz"));
pub const DUO_HINGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-duo-hinge.gz"));
#[cfg(feature = "models")]
pub const MODEL_HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-model-host.gz"));
pub const CAPTIONS_HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-captions.gz"));
pub const LINKS_HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-links.gz"));

pub const PELE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/pele.js.gz"));
pub const REACT_GRAB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/react-grab.js.gz"));
