//! The preinstalled diff extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::diff)
}
