//! The preinstalled sqlite extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::sqlite)
}
