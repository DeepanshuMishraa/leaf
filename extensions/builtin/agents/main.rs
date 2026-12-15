//! The preinstalled agent setup and questions extension.

fn main() -> std::process::ExitCode {
    leaf_reader::provider(leaf_reader::native::agents)
}
