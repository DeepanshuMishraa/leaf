//! The preinstalled postgres extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::postgres)
}
