//! Giving memory back: large blocks macOS malloc keeps after they're freed.

/// macOS malloc keeps up to 64 freed large blocks for reuse: for a reader
/// drawing figure after figure, a few hundred megabytes held for nothing. It
/// reads `MallocLargeCache` only at launch, so leaf sets it and starts itself
/// again, once, before touching the terminal. If that fails, leaf carries on
/// with the cache.
pub fn without_large_cache() {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        const VAR: &str = "MallocLargeCache";
        if std::env::var_os(VAR).is_some() {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let mut args = std::env::args_os();
        let mut command = std::process::Command::new(exe);
        if let Some(name) = args.next() {
            command.arg0(name);
        }
        // `exec` returns only if it failed.
        let _ = command.args(args).env(VAR, "0").exec();
    }
}
