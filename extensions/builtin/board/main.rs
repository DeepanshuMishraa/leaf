//! The preinstalled board extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::board)
}
