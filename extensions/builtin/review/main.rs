//! The preinstalled review extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::review)
}
