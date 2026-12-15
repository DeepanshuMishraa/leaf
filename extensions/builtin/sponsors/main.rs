//! The preinstalled sponsor wall extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::sponsors)
}
