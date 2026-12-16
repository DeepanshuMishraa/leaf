//! The preinstalled sim extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::sim)
}
