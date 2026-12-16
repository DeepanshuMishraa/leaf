//! The preinstalled browser extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::browser)
}
