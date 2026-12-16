//! The preinstalled audio extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::audio)
}
