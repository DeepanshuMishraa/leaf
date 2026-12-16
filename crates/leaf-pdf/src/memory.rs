//! Giving memory back from MuPDF's store cache.

use std::ffi::c_void;

unsafe extern "C" {
    fn fz_empty_store(ctx: *mut c_void);
    fn fz_shrink_store(ctx: *mut c_void, percent: u32);
}

/// mupdf-rs keeps its context pointer to itself, and its `Debug` output
/// (`Context { inner: 0x… }`) is the one place that shows it. `None` if that
/// output ever changes shape; the cache then just isn't trimmed.
fn mupdf_context() -> Option<*mut c_void> {
    let shown = format!("{:?}", mupdf::Context::get());
    let hex: String = shown
        .split("0x")
        .nth(1)?
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    let address = usize::from_str_radix(&hex, 16).ok().filter(|&a| a != 0)?;
    Some(std::ptr::with_exposed_provenance_mut(address))
}

/// mupdf caches what it reads (fonts, objects, decoded images) up to a
/// quarter gigabyte before it lets anything go. This evicts the least
/// recently used items until the cache is at `percent` of its size; 0 empties it.
pub fn shrink_mupdf_cache(percent: u32) {
    let Some(ctx) = mupdf_context() else { return };
    // SAFETY: `ctx` is this thread's live mupdf context, and evicting from the
    // store neither throws nor touches anything still in use.
    unsafe {
        if percent == 0 {
            fz_empty_store(ctx);
        } else {
            fz_shrink_store(ctx, percent);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_mupdf_context() {
        assert!(super::mupdf_context().is_some());
    }
}
