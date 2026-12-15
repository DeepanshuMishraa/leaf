//! The preinstalled sheets extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::sheets)
}
