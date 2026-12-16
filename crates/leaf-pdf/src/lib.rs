//! PDF and EPUB reader backend powered by MuPDF, isolated in its own crate
//! so MuPDF's C build does not block compiling the rest of Leaf.

pub use leaf_app::{doc, office};

mod memory;

#[path = "../../../extensions/builtin/reader/pdf.rs"]
pub mod pdf;

pub fn register() {
    leaf_app::pdf::register_backend(leaf_app::pdf::Backend {
        open: pdf::open,
        from_bytes: pdf::from_bytes,
    });
}
