//! Voice selection in the reader, Rex and `leaf voices`.

use crate::{agent, edge, palette, print_json, progress, progress::Store, remote, voicepick};
use std::process::ExitCode;

/// `leaf voices --list`: every voice for Rex's palette, or the built-in
/// ones when Microsoft's list doesn't come within a few seconds.
pub(crate) fn list_voices() -> ExitCode {
    let current = Store::open(&progress::default_path())
        .ok()
        .and_then(|s| s.load_voice().ok().flatten())
        .unwrap_or_else(|| edge::DEFAULT_VOICE.to_owned());
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(edge::voices());
    });
    let voices = match receive.recv_timeout(std::time::Duration::from_secs(6)) {
        Ok(Ok(voices)) if !voices.is_empty() => voices,
        _ => edge::built_in(),
    };
    print_json(&palette::voices(&voices, &current))
}

/// Shows the voices; the one picked reads in the reader pane `reader`, or
/// else becomes the default.
pub(crate) fn voices_command(reader: Option<&str>) -> ExitCode {
    let store = Store::open(&progress::default_path());
    let current = store
        .as_ref()
        .ok()
        .and_then(|s| s.load_voice().ok().flatten())
        .unwrap_or_else(|| edge::DEFAULT_VOICE.to_owned());
    let name = match voicepick::pick(&current) {
        Ok(Some(name)) => name,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: the terminal failed ({e}). Set a voice with leaf voice NAME.");
            return ExitCode::from(1);
        }
    };
    if let Some(block) = reader {
        // The reader saves it as the default when it switches.
        let line = format!("{}voice {name}\r", "\x1b[24~");
        match agent::rex_write(block, &line) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("leaf: the reader didn't get the voice ({e}). Saving it for next time.")
            }
        }
    }
    match store.and_then(|s| s.save_voice(&name)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}

/// Shows the voice that reads aloud, or makes `name` the one from now on.
pub(crate) fn voice_command(args: &[String]) -> ExitCode {
    let store = match Store::open(&progress::default_path()) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    match args {
        [] => {
            let voice = store
                .load_voice()
                .ok()
                .flatten()
                .unwrap_or_else(|| edge::DEFAULT_VOICE.to_owned());
            println!("{voice}");
            ExitCode::SUCCESS
        }
        [name] if remote::is_voice_name(name) => match store.save_voice(name) {
            Ok(()) => {
                println!("leaf reads in {name} from now on.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("leaf: {e}");
                ExitCode::from(1)
            }
        },
        _ => {
            eprintln!(
                "leaf: name one voice, such as en-GB-SoniaNeural. In a document, s searches every voice."
            );
            ExitCode::from(2)
        }
    }
}
