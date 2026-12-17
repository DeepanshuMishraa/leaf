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

#[cfg(test)]
mod tests {
    use mupdf::pdf::PdfDocument;

    #[test]
    fn downloaded_pdf_bytes_open_through_the_registered_backend() {
        let mut pdf = PdfDocument::new();
        pdf.new_page((200.0, 200.0)).unwrap();
        pdf.new_page((300.0, 300.0)).unwrap();
        let mut bytes = Vec::new();
        pdf.write_to(&mut bytes).unwrap();

        super::register();
        let doc =
            leaf_app::pdf::from_bytes(&bytes, "https://example.org/book.pdf", "Book").unwrap();
        assert_eq!(doc.title, "Book");
        assert_eq!(doc.page_count, Some(2));
    }
}
