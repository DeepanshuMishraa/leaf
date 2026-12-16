//! The preinstalled reader extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::reader)
}
