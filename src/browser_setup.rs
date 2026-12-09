//! Offers the upstream Terminal Browser installer after Leaf is installed.
//! Package managers that don't run Leaf get the same offer on first browser use.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn executable() -> Option<PathBuf> {
    let mut dirs: Vec<_> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    // The upstream installer may put its launcher in a directory the
    // currently running shell hasn't put on PATH yet.
    if let Some(bin) = std::env::var_os("XDG_BIN_HOME").filter(|bin| !bin.is_empty()) {
        dirs.push(PathBuf::from(bin));
    } else if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        dirs.push(PathBuf::from(home).join(".local/bin"));
    }
    crate::agent::find_executable(&dirs, "terminal-browser")
}

pub fn offer(explicit: bool) -> bool {
    if executable().is_some() {
        if explicit {
            println!("Terminal Browser is already installed. Run `leaf browser` to open it.");
        }
        return true;
    }
    if cfg!(windows) {
        if explicit {
            eprintln!(
                "leaf: Terminal Browser's installer is a bash script for macOS and Linux, so `leaf browser setup` can't run it on Windows. Nothing was installed. leaf opens `terminal-browser` when it's on PATH."
            );
        }
        return !explicit;
    }
    // The curl installer reads its script from stdin, and older Leaf
    // upgraders pass /dev/null. Read the answer from the terminal itself.
    let tty = io::stderr()
        .is_terminal()
        .then(|| OpenOptions::new().read(true).write(true).open("/dev/tty"));
    let Some(Ok(mut tty)) = tty else {
        if explicit {
            eprintln!("leaf: run `leaf browser setup` from an interactive terminal.");
        }
        return !explicit;
    };
    let declined = crate::progress::default_path().with_file_name("terminal-browser-declined");
    if !explicit && declined.exists() {
        return true;
    }
    if let Err(error) = offer_in_terminal(&mut tty, &declined, explicit) {
        eprintln!(
            "leaf: Terminal Browser setup failed ({error}). Run `leaf browser setup` to try again."
        );
        return false;
    }
    true
}

pub fn post_install() {
    if !io::stderr().is_terminal() {
        return;
    }
    offer(false);
    // The installer is a bash script, so there is nothing to set up on Windows.
    if cfg!(windows) && executable().is_none() {
        eprintln!("Put `terminal-browser` on `PATH` to try Terminal Browser.");
        return;
    }
    let command = if executable().is_some() {
        "leaf browser"
    } else {
        "leaf browser setup"
    };
    eprintln!("Run `{command}` to try Terminal Browser.");
}

fn offer_in_terminal(tty: &mut File, declined: &Path, explicit: bool) -> io::Result<()> {
    fs::create_dir_all(declined.parent().unwrap_or(Path::new(".")))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(declined.with_file_name("terminal-browser-setup.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    if executable().is_some() || (!explicit && declined.exists()) {
        return Ok(());
    }

    let mut input = BufReader::new(tty.try_clone()?);
    let mut answer = String::new();
    loop {
        write!(
            tty,
            "Leaf uses Terminal Browser for web browsing. Install it now? [y/N] "
        )?;
        tty.flush()?;
        if input.read_line(&mut answer)? == 0 {
            return Ok(());
        }
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => break,
            "" | "n" | "no" => return fs::write(declined, b"no\n"),
            _ => answer.clear(),
        }
    }

    install(tty)?;
    if executable().is_none() {
        return Err(io::Error::other(
            "the installer didn't leave a Terminal Browser executable",
        ));
    }
    match fs::remove_file(declined) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn install(tty: &File) -> io::Result<()> {
    let script = tempfile::NamedTempFile::new()?;
    let status = Command::new("curl")
        .args([
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "-fsSL",
            "--max-time",
            "30",
            "-o",
        ])
        .arg(script.path())
        .arg("https://terminal-browser.sh/install")
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "installer download exited with {status}"
        )));
    }
    let status = Command::new("bash")
        .arg(script.path())
        .env("TERMINAL_BROWSER_SKIP_SETUP", "1")
        .stdin(Stdio::null())
        .stdout(tty.try_clone()?)
        .stderr(tty.try_clone()?)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("installer exited with {status}")));
    }
    Ok(())
}
