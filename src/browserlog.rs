//! The debug log for `leaf browser`, on when `LEAF_BROWSER_LOG` names a file.
//!
//! A blank pane gives the person nothing to report, so this records what
//! leaf found out about the terminal, what it sent the WebKit helper, and
//! which frames came back and were drawn. The helper writes its own lines
//! (the ops it gets, how it captured each frame) to its stderr, which
//! `browserview` points at the same file. Lines are appended, so one file
//! can collect several runs.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The environment variable that names the log file.
pub const VARIABLE: &str = "LEAF_BROWSER_LOG";

/// A handle to the log, cheap to clone into threads. Off, it does nothing.
#[derive(Clone, Default)]
pub struct BrowserLog {
    inner: Option<Arc<Inner>>,
}

struct Inner {
    path: PathBuf,
    file: Mutex<File>,
    started: Instant,
}

impl BrowserLog {
    /// Opens the file `LEAF_BROWSER_LOG` names, or stays off when it's
    /// unset or empty. A file that can't be opened is said once on stderr,
    /// and the browser opens without the log.
    pub fn from_env() -> Self {
        Self::from_variable(VARIABLE)
    }

    pub fn from_variable(variable: &str) -> Self {
        let Some(path) = std::env::var_os(variable).filter(|path| !path.is_empty()) else {
            return Self::default();
        };
        let path = PathBuf::from(path);
        match Self::open(path.clone()) {
            Ok(log) => log,
            Err(error) => {
                eprintln!(
                    "leaf: couldn't open the pane log {} ({error}). Set {variable} to a file you can write.",
                    path.display()
                );
                Self::default()
            }
        }
    }

    /// Opens `path` for appending and writes the first line.
    pub fn open(path: PathBuf) -> std::io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let log = Self {
            inner: Some(Arc::new(Inner {
                path,
                file: Mutex::new(file),
                started: Instant::now(),
            })),
        };
        log.line(&format!(
            "leaf {} browser log started, pid {}",
            env!("CARGO_PKG_VERSION"),
            std::process::id()
        ));
        Ok(log)
    }

    /// Appends one line, stamped with the seconds since the log opened.
    pub fn line(&self, text: &str) {
        let Some(inner) = &self.inner else {
            return;
        };
        let seconds = inner.started.elapsed().as_secs_f64();
        if let Ok(mut file) = inner.file.lock() {
            let _ = writeln!(file, "[leaf {seconds:8.3}] {text}");
        }
    }

    /// The log file, for the helper's stderr. `None` when the log is off
    /// or the file can't be opened a second time.
    pub fn helper_stderr(&self) -> Option<File> {
        let inner = self.inner.as_ref()?;
        OpenOptions::new().append(true).open(&inner.path).ok()
    }
}

/// Whether the `n`th event of a kind (counting from 1) is worth a line:
/// the first few, then every hundredth, so a long session stays readable.
pub fn worth_logging(n: u64) -> bool {
    n <= 3 || n.is_multiple_of(100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_few_events_and_every_hundredth_are_logged() {
        let logged: Vec<u64> = (1..=300).filter(|n| worth_logging(*n)).collect();
        assert_eq!(logged, vec![1, 2, 3, 100, 200, 300]);
    }

    #[test]
    fn an_off_log_writes_nothing_and_gives_the_helper_no_file() {
        let log = BrowserLog::default();
        log.line("ignored");
        assert!(log.inner.is_none());
        assert!(log.helper_stderr().is_none());
    }

    #[test]
    fn lines_are_appended_after_earlier_runs_and_the_helper_writes_to_the_same_file() {
        let path = std::env::temp_dir().join(format!("leaf-browserlog-{}.log", std::process::id()));
        std::fs::write(&path, "earlier run\n").unwrap();
        let log = BrowserLog::open(path.clone()).unwrap();
        log.line("kitty graphics: yes");
        let mut helper = log.helper_stderr().unwrap();
        writeln!(helper, "[helper] resize 800x600").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "earlier run");
        assert!(lines[1].contains("browser log started"), "{text}");
        assert!(lines[2].ends_with("] kitty graphics: yes"), "{text}");
        assert_eq!(lines[3], "[helper] resize 800x600");
    }
}
