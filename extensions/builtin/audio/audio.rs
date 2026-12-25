//! An audio file opened for playing: symphonia reads its container and
//! decodes its sound into stereo frames a packet at a time, from the start
//! or from any point it seeks to. The player (`player.rs`) and the
//! waveform (`waveform.rs`) each read the file through their own `Track`.

use std::fs::File;
use std::path::{Path, PathBuf};

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTag};
use symphonia::core::units::{Time, TimeBase};

/// Every track plays as two channels: mono is doubled, and of more than
/// two, the front left and right are kept.
pub const CHANNELS: usize = 2;

/// The extensions leaf plays as audio.
const EXTENSIONS: [&str; 15] = [
    "mp3", "m4a", "m4b", "aac", "alac", "flac", "wav", "wave", "ogg", "oga", "aif", "aiff", "aifc",
    "caf", "mka",
];

/// Whether `path` names an audio file leaf plays.
pub fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|known| e.eq_ignore_ascii_case(known)))
}

#[derive(Debug, thiserror::Error)]
pub enum AudioFailed {
    #[error("couldn't open {path}: {cause}", path = .path.display())]
    Open {
        path: PathBuf,
        cause: std::io::Error,
    },
    #[error(
        "{path} isn't audio leaf can play ({cause}). It plays MP3, AAC and ALAC (.m4a), FLAC, WAV, AIFF, CAF and Ogg Vorbis.",
        path = .path.display()
    )]
    Unsupported { path: PathBuf, cause: String },
}

/// What a track says about itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub rate: u32,
    /// Seconds, when the container says.
    pub duration: Option<f64>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// Decoded sound: `samples` are interleaved stereo frames starting at frame
/// `start` of the track.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub start: u64,
    pub samples: Vec<f32>,
}

/// A file being decoded.
pub struct Track {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    id: u32,
    time_base: Option<TimeBase>,
    info: Info,
    /// Where the next chunk starts when packets carry no usable time.
    next_frame: u64,
    scratch: Vec<f32>,
    path: PathBuf,
    /// Read to the end.
    ended: bool,
}

impl Track {
    pub fn open(path: &Path) -> Result<Track, AudioFailed> {
        let file = File::open(path).map_err(|cause| AudioFailed::Open {
            path: path.to_owned(),
            cause,
        })?;
        let unsupported = |cause: String| AudioFailed::Unsupported {
            path: path.to_owned(),
            cause,
        };
        let source = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(extension);
        }
        let mut format = symphonia::default::get_probe()
            .probe(
                &hint,
                source,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| unsupported(e.to_string()))?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| unsupported("it has no audio track".into()))?;
        let (id, time_base) = (track.id, track.time_base);
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| unsupported("its audio track names no codec".into()))?
            .clone();
        let duration = match (time_base, track.duration) {
            (Some(base), Some(length)) => base.calc_duration(length).map(|t| t.as_secs_f64()),
            _ => None,
        };
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(|e| unsupported(e.to_string()))?;
        let mut info = Info {
            rate: params.sample_rate.unwrap_or(44_100),
            duration,
            ..Info::default()
        };
        if let Some(revision) = format.metadata().skip_to_latest() {
            for tag in &revision.media.tags {
                match &tag.std {
                    Some(StandardTag::TrackTitle(s)) => info.title = Some(s.to_string()),
                    Some(StandardTag::Artist(s)) => info.artist = Some(s.to_string()),
                    Some(StandardTag::Album(s)) => info.album = Some(s.to_string()),
                    _ => {}
                }
            }
        }
        Ok(Track {
            format,
            decoder,
            id,
            time_base,
            info,
            next_frame: 0,
            scratch: Vec::new(),
            path: path.to_owned(),
            ended: false,
        })
    }
}

/// Where the player's sound comes from: a file (`Track`) or a stream from
/// the web (`stream.rs`). Both hand out stereo chunks and seek by time.
pub trait Decoder: Send {
    fn info(&self) -> &Info;
    /// The next chunk, or `None` at the end.
    fn next_chunk(&mut self) -> Option<Chunk>;
    /// Moves to `seconds` in; false when it couldn't.
    fn seek(&mut self, seconds: f64) -> bool;
}

impl Decoder for Track {
    fn info(&self) -> &Info {
        Track::info(self)
    }

    fn next_chunk(&mut self) -> Option<Chunk> {
        Track::next_chunk(self)
    }

    fn seek(&mut self, seconds: f64) -> bool {
        Track::seek(self, seconds)
    }
}

impl Track {
    pub fn info(&self) -> &Info {
        &self.info
    }

    /// The next decoded chunk, or `None` at the end. A packet that won't
    /// decode is skipped, as players do, so one bad frame isn't the end.
    pub fn next_chunk(&mut self) -> Option<Chunk> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) | Err(_) => {
                    self.ended = true;
                    return None;
                }
            };
            if packet.track_id != self.id {
                continue;
            }
            let start = self
                .time_base
                .and_then(|base| base.calc_time(packet.pts))
                .map(|time| (time.as_secs_f64().max(0.0) * f64::from(self.info.rate)) as u64)
                .unwrap_or(self.next_frame);
            let Ok(audio) = self.decoder.decode(&packet) else {
                continue;
            };
            let channels = audio.spec().channels().count().max(1);
            let rate = audio.spec().rate();
            if rate > 0 {
                self.info.rate = rate;
            }
            let samples = if channels == CHANNELS {
                let mut samples = vec![0.0; audio.samples_interleaved()];
                audio.copy_to_slice_interleaved(&mut samples);
                samples
            } else {
                self.scratch.resize(audio.samples_interleaved(), 0.0);
                audio.copy_to_slice_interleaved(&mut self.scratch);
                stereo(&self.scratch, channels)
            };
            self.next_frame = start + (samples.len() / CHANNELS) as u64;
            if samples.is_empty() {
                continue;
            }
            return Some(Chunk { start, samples });
        }
    }

    /// Moves to `seconds` in; the next chunk starts at or before it.
    pub fn seek(&mut self, seconds: f64) -> bool {
        // Some readers (MP4) can't seek once they've read to the end, so a
        // track played through is opened again first.
        if self.ended {
            match Track::open(&self.path) {
                Ok(fresh) => *self = fresh,
                Err(_) => return false,
            }
        }
        let Some(time) = Time::try_from_secs_f64(seconds.max(0.0)) else {
            return false;
        };
        let sought = self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(self.id),
            },
        );
        self.decoder.reset();
        match sought {
            Ok(_) => {
                self.next_frame = (seconds * f64::from(self.info.rate)) as u64;
                true
            }
            Err(_) => false,
        }
    }
}

/// `samples` with `channels` interleaved, as interleaved stereo.
fn stereo(samples: &[f32], channels: usize) -> Vec<f32> {
    match channels {
        1 => {
            let mut frames = Vec::with_capacity(samples.len() * CHANNELS);
            for &sample in samples {
                frames.push(sample);
                frames.push(sample);
            }
            frames
        }
        _ => samples
            .chunks_exact(channels)
            .flat_map(|frame| [frame[0], frame[1]])
            .collect(),
    }
}

/// `seconds` as `m:ss`, or `h:mm:ss` from an hour on.
pub fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A 16-bit mono WAV of a 440 Hz tone, `seconds` long at `rate`.
    pub(crate) fn tone_wav(seconds: f32, rate: u32) -> Vec<u8> {
        let frames = (seconds * rate as f32) as u32;
        let mut wav = Vec::new();
        let data = frames * 2;
        wav.extend(b"RIFF");
        wav.extend((36 + data).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 2).to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(data.to_le_bytes());
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            let s = (std::f32::consts::TAU * 440.0 * t).sin() * 0.5;
            wav.extend(((s * i16::MAX as f32) as i16).to_le_bytes());
        }
        wav
    }

    pub(crate) fn temp_wav(name: &str, seconds: f32) -> PathBuf {
        // Tests that ask for the same name each remove their own file.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "leaf-{name}-{}-{}.wav",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, tone_wav(seconds, 8_000)).unwrap();
        path
    }

    #[test]
    fn audio_files_are_told_by_their_extension() {
        assert!(is_audio(Path::new("song.MP3")));
        assert!(is_audio(Path::new("a/b/talk.m4a")));
        assert!(!is_audio(Path::new("movie.mp4")));
        assert!(!is_audio(Path::new("notes.md")));
    }

    #[test]
    fn mono_and_surround_frames_keep_their_stereo_order() {
        assert_eq!(stereo(&[0.5, -0.25], 1), [0.5, 0.5, -0.25, -0.25]);
        assert_eq!(
            stereo(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3),
            [1.0, 2.0, 4.0, 5.0]
        );
    }

    #[test]
    fn a_wav_decodes_to_stereo_frames_from_the_start_or_a_seek() {
        let path = temp_wav("decode", 2.0);
        let mut track = Track::open(&path).unwrap();
        assert_eq!(track.info().rate, 8_000);
        let duration = track.info().duration.unwrap();
        assert!((duration - 2.0).abs() < 0.01, "{duration}");
        let first = track.next_chunk().unwrap();
        assert_eq!(first.start, 0);
        assert_eq!(first.samples[0], first.samples[1], "mono is doubled");
        let mut frames = (first.samples.len() / CHANNELS) as u64;
        while let Some(chunk) = track.next_chunk() {
            frames += (chunk.samples.len() / CHANNELS) as u64;
        }
        assert_eq!(frames, 16_000);
        assert!(track.seek(1.5));
        let after = track.next_chunk().unwrap();
        assert!(
            after.start <= 12_000 && after.start + 2_000 > 12_000,
            "{}",
            after.start
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn something_that_isnt_audio_says_what_plays() {
        let path = std::env::temp_dir().join(format!("leaf-notaudio-{}.mp3", std::process::id()));
        std::fs::write(&path, b"plain text, not sound").unwrap();
        let error = Track::open(&path).err().unwrap().to_string();
        assert!(error.contains("isn't audio leaf can play"), "{error}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn clocks_show_minutes_then_hours() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(83.9), "1:23");
        assert_eq!(clock(3_725.0), "1:02:05");
    }
}
