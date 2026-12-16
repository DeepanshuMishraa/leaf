//! Live captions for the audio player. On macOS a helper (src/captions.swift)
//! transcribes the file on the device with Apple's SpeechTranscriber, faster
//! than it plays, and prints each phrase with the time of every word. The
//! player shows the phrase being heard and marks the word being said.
//! Elsewhere there are no captions, and the player says why.

use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Words heard together, as the transcriber hands them over.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Phrase {
    pub words: Vec<Word>,
}

impl Phrase {
    fn start(&self) -> f64 {
        self.words.first().map_or(0.0, |w| w.start)
    }

    fn end(&self) -> f64 {
        self.words.last().map_or(0.0, |w| w.end)
    }
}

/// How the transcription is going.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Reading the file; phrases arrive as they're heard.
    Listening,
    /// Fetching the speech model for the language first.
    Preparing(String),
    /// Every phrase is in.
    Done,
    /// There are no captions, and why.
    Off(String),
}

/// The phrase being heard and how far into it the speaker is.
#[derive(Debug, Clone, PartialEq)]
pub struct Now {
    pub phrase: Phrase,
    /// The word being said; `None` in a pause.
    pub word: Option<usize>,
    /// The last word that has started, which a pause keeps on screen;
    /// `None` before the first.
    pub reached: Option<usize>,
}

/// One line the helper prints.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(untagged)]
enum Line {
    Phrase(Phrase),
    Status { status: String },
    Error { error: String },
}

/// How long a phrase stays up after its last word, and shows before its first.
const LINGER: f64 = 1.6;
const LEAD: f64 = 0.25;

#[derive(Default)]
struct Heard {
    phrases: Vec<Phrase>,
    status: Option<Status>,
}

impl Heard {
    fn take(&mut self, line: &str) {
        match serde_json::from_str::<Line>(line) {
            Ok(Line::Phrase(phrase)) if !phrase.words.is_empty() => {
                // Phrases come in order; keep them sorted all the same.
                let at = self
                    .phrases
                    .partition_point(|p| p.start() <= phrase.start());
                self.phrases.insert(at, phrase);
                self.status = Some(Status::Listening);
            }
            Ok(Line::Status { status }) => self.status = Some(Status::Preparing(status)),
            Ok(Line::Error { error }) => self.status = Some(Status::Off(error)),
            Ok(Line::Phrase(_)) | Err(_) => {}
        }
    }

    fn at(&self, seconds: f64) -> Option<Now> {
        let index = self
            .phrases
            .partition_point(|p| p.start() - LEAD <= seconds)
            .checked_sub(1)?;
        let phrase = &self.phrases[index];
        let next_starts = self.phrases.get(index + 1).map(Phrase::start);
        let shown_until = (phrase.end() + LINGER).min(next_starts.unwrap_or(f64::MAX));
        if seconds > shown_until {
            return None;
        }
        let reached = phrase.words.iter().rposition(|w| w.start <= seconds);
        // In a pause, or past the last word, nothing is being said.
        let word = reached.filter(|&i| seconds <= phrase.words[i].end + 0.15);
        Some(Now {
            phrase: phrase.clone(),
            word,
            reached,
        })
    }
}

pub struct Captions {
    heard: Arc<Mutex<Heard>>,
    #[cfg(target_os = "macos")]
    child: Option<std::process::Child>,
}

#[cfg(target_os = "macos")]
const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-captions.gz"));

impl Captions {
    /// Starts transcribing the file at `path`.
    #[cfg(target_os = "macos")]
    pub fn start(path: &std::path::Path) -> Captions {
        use std::io::BufRead;
        use std::process::{Command, Stdio};

        let heard = Arc::new(Mutex::new(Heard::default()));
        let off = |reason: String| {
            if let Ok(mut heard) = heard.lock() {
                heard.status = Some(Status::Off(reason));
            }
        };
        if HELPER.is_empty() {
            off("this leaf was built without the captions helper (Apple's Swift toolchain wasn't available). Install the Xcode Command Line Tools, then reinstall leaf.".into());
            return Captions { heard, child: None };
        }
        let helper = match crate::helper::unpack(
            "captions",
            "captions",
            &[crate::helper::Part {
                name: "leaf-captions",
                gzip: HELPER,
                mode: 0o755,
            }],
        ) {
            Ok(dir) => dir.join("leaf-captions"),
            Err(error) => {
                off(error);
                return Captions { heard, child: None };
            }
        };
        let spawned = Command::new(helper)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                off(format!("the captions helper didn't start ({error})"));
                return Captions { heard, child: None };
            }
        };
        if let Some(out) = child.stdout.take() {
            let into = heard.clone();
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(out).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(mut heard) = into.lock() {
                        heard.take(&line);
                    }
                }
                if let Ok(mut heard) = into.lock()
                    && !matches!(heard.status, Some(Status::Off(_)))
                {
                    heard.status = Some(Status::Done);
                }
            });
        }
        Captions {
            heard,
            child: Some(child),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn start(_path: &std::path::Path) -> Captions {
        let heard = Heard {
            phrases: Vec::new(),
            status: Some(Status::Off(
                "live captions use macOS's own speech recognition, so they show only on a Mac"
                    .into(),
            )),
        };
        Captions {
            heard: Arc::new(Mutex::new(heard)),
        }
    }

    pub fn status(&self) -> Status {
        self.heard
            .lock()
            .ok()
            .and_then(|h| h.status.clone())
            .unwrap_or(Status::Listening)
    }

    /// What's being said `seconds` into the track, if anything.
    pub fn at(&self, seconds: f64) -> Option<Now> {
        self.heard.lock().ok()?.at(seconds)
    }

    /// Whether any phrase has been heard yet.
    pub fn any(&self) -> bool {
        self.heard.lock().is_ok_and(|h| !h.phrases.is_empty())
    }
}

#[cfg(target_os = "macos")]
impl Drop for Captions {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard() -> Heard {
        let mut heard = Heard::default();
        heard.take(r#"{"words":[{"text":"Hello","start":0,"end":0.24},{"text":"there.","start":0.24,"end":0.78}]}"#);
        heard.take(r#"{"words":[{"text":"This","start":1.02,"end":1.32},{"text":"is","start":1.32,"end":1.5},{"text":"it.","start":1.5,"end":1.9}]}"#);
        heard
    }

    #[test]
    fn the_word_being_said_is_marked_in_its_phrase() {
        let heard = heard();
        let now = heard.at(0.3).unwrap();
        assert_eq!(now.phrase.words[0].text, "Hello");
        assert_eq!(now.word, Some(1));
        let now = heard.at(1.4).unwrap();
        assert_eq!(now.phrase.words[0].text, "This");
        assert_eq!(now.word, Some(1));
    }

    #[test]
    fn no_word_is_marked_in_a_pause_inside_a_phrase() {
        let mut heard = Heard::default();
        heard.take(r#"{"words":[{"text":"Wait","start":0,"end":0.2},{"text":"now.","start":2.0,"end":2.3}]}"#);
        let pause = heard.at(1.0).unwrap();
        assert_eq!(pause.phrase.words[0].text, "Wait");
        assert_eq!(pause.word, None);
        assert_eq!(pause.reached, Some(0), "the pause keeps its place");
        assert_eq!(heard.at(2.1).unwrap().word, Some(1));
    }

    #[test]
    fn a_phrase_shows_just_before_it_starts_and_lingers_after() {
        let heard = heard();
        let early = heard.at(0.9).unwrap();
        assert_eq!(early.phrase.words[0].text, "This");
        assert_eq!(early.word, None);
        let after = heard.at(2.5).unwrap();
        assert_eq!(after.word, None, "nothing is said after the last word");
        assert!(heard.at(1.9 + LINGER + 0.1).is_none());
    }

    #[test]
    fn helper_status_and_errors_are_kept() {
        let mut heard = Heard::default();
        heard.take(r#"{"status":"downloading the speech model for en_US"}"#);
        assert!(matches!(heard.status, Some(Status::Preparing(_))));
        heard.take(r#"{"error":"no on-device speech model for xx"}"#);
        assert_eq!(
            heard.status,
            Some(Status::Off("no on-device speech model for xx".into()))
        );
        heard.take("not json");
        assert!(heard.phrases.is_empty());
    }
}
