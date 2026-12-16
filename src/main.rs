//! Portable Leaf, with the standard extensions linked for Cargo and older installers.

fn main() -> std::process::ExitCode {
    leaf_reader::launch(Some(leaf_reader::native::linked))
}
