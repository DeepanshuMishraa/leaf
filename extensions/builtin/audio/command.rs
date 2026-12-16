//! Local playback and music searches for `leaf play`.

use crate::{audioview, config, native::invalid, online};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub fn audio(args: &[String]) -> ExitCode {
    match args {
        [cmd, path] if cmd == "open" => match config::load() {
            Ok(config) => play(audioview::Source::File(PathBuf::from(path)), &config.keys),
            Err(e) => {
                eprintln!("leaf: {e}");
                ExitCode::FAILURE
            }
        },
        [_, rest @ ..] => play_command(rest),
        _ => invalid(),
    }
}
/// `leaf play <file | link | words>`: an audio file, or a song or talk from the web, or found by name.
fn play_command(rest: &[String]) -> ExitCode {
    let Some(request) = online::Request::parse(rest) else {
        eprintln!(
            "Usage: leaf play <file | link | words to search for>\n  leaf play song.mp3   an audio file\n  leaf play https://youtu.be/…   a YouTube, YouTube Music, SoundCloud, Bandcamp or Spotify song link\n  leaf play daft punk one more time   the best match on YouTube Music"
        );
        return ExitCode::from(2);
    };
    // A local audio file works too.
    let source = match &request {
        online::Request::Search(words) if Path::new(words).is_file() => {
            audioview::Source::File(PathBuf::from(words))
        }
        _ => audioview::Source::Web(request),
    };
    let keys = match config::load() {
        Ok(config) => config.keys,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    play(source, &keys)
}

fn play(source: audioview::Source, keys: &config::KeysConfig) -> ExitCode {
    match audioview::run(source, keys.audio.clone(), keys.audio_library.clone()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}
