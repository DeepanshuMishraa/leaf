//! A track played straight from the web: ffmpeg reads the stream's address
//! and hands over raw stereo samples, from the start or from wherever a
//! seek asks (a new ffmpeg, which fetches only that part). Once the whole
//! track is saved in the cache (`online.rs`), seeks go to the saved file
//! instead, where they're instant.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, OnceLock};

use crate::audio::{CHANNELS, Chunk, Decoder, Info, Track};

/// Frames read from ffmpeg at a time (about 90 ms at 44.1 kHz).
const FRAMES: usize = 4096;
const FRAME_BYTES: usize = 4 * CHANNELS;

pub struct Stream {
    url: String,
    info: Info,
    ffmpeg: Option<(Child, ChildStdout)>,
    /// Set once ffmpeg has been started, so the end of its output is the end.
    started: bool,
    next_frame: u64,
    /// Bytes read that don't make a whole frame yet.
    partial: Vec<u8>,
    /// The track saved in the cache, once it's complete.
    saved: Arc<OnceLock<PathBuf>>,
    file: Option<Track>,
}

impl Stream {
    /// A stream of `url`, which plays at `info.rate`.
    pub fn new(url: String, info: Info, saved: Arc<OnceLock<PathBuf>>) -> Stream {
        Stream {
            url,
            info,
            ffmpeg: None,
            started: false,
            next_frame: 0,
            partial: Vec::new(),
            saved,
            file: None,
        }
    }

    /// Starts ffmpeg at `seconds` in.
    fn start(&mut self, seconds: f64) -> bool {
        self.stop();
        self.started = true;
        self.partial.clear();
        self.next_frame = (seconds.max(0.0) * f64::from(self.info.rate)) as u64;
        let mut command = Command::new("ffmpeg");
        command.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
        if self.url.starts_with("http") {
            // A dropped connection picks up where it left off. One that
            // stays open but silent gives up after 20 seconds, so a read
            // here can't block the decoder thread, and its seeks, forever.
            command.args([
                "-reconnect",
                "1",
                "-reconnect_streamed",
                "1",
                "-reconnect_delay_max",
                "5",
                "-rw_timeout",
                "20000000",
            ]);
        }
        if seconds > 0.0 {
            command.args(["-ss", &format!("{seconds:.3}")]);
        }
        let spawned = command
            .arg("-i")
            .arg(&self.url)
            .args(["-vn", "-f", "f32le", "-ac", "2", "-ar"])
            .arg(self.info.rate.to_string())
            .arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Ok(mut child) => match child.stdout.take() {
                Some(out) => {
                    self.ffmpeg = Some((child, out));
                    true
                }
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    false
                }
            },
            Err(_) => false,
        }
    }

    fn stop(&mut self) {
        if let Some((mut child, _)) = self.ffmpeg.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Decoder for Stream {
    fn info(&self) -> &Info {
        &self.info
    }

    fn next_chunk(&mut self) -> Option<Chunk> {
        if let Some(file) = &mut self.file {
            return file.next_chunk();
        }
        if !self.started && !self.start(0.0) {
            return None;
        }
        let (_, out) = self.ffmpeg.as_mut()?;
        let mut bytes = std::mem::take(&mut self.partial);
        let have = bytes.len();
        bytes.resize(FRAMES * FRAME_BYTES, 0);
        let mut filled = have;
        // Read until there's at least one whole frame, or the stream ends.
        while filled < FRAME_BYTES {
            match out.read(&mut bytes[filled..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => filled += n,
            }
        }
        if filled < FRAME_BYTES {
            self.stop();
            return None;
        }
        let whole = filled / FRAME_BYTES * FRAME_BYTES;
        self.partial = bytes[whole..filled].to_vec();
        let samples: Vec<f32> = bytes[..whole]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        let start = self.next_frame;
        self.next_frame += (whole / FRAME_BYTES) as u64;
        Some(Chunk { start, samples })
    }

    fn seek(&mut self, seconds: f64) -> bool {
        // Only a saved file at the rate playing now: otherwise ffmpeg keeps
        // resampling, so speed and pitch stay right.
        if self.file.is_none()
            && let Some(path) = self.saved.get()
            && let Ok(track) = Track::open(path)
            && track.info().rate == self.info.rate
        {
            self.stop();
            self.file = Some(track);
        }
        match &mut self.file {
            Some(file) => file.seek(seconds),
            None => self.start(seconds),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Info {
        Info {
            rate: 8_000,
            duration: Some(2.0),
            ..Info::default()
        }
    }

    /// A stream over a local WAV, which ffmpeg reads like any address.
    fn stream(seconds: f32) -> (Stream, PathBuf, Arc<OnceLock<PathBuf>>) {
        let path = crate::audio::tests::temp_wav(&format!("stream-{seconds}"), seconds);
        let saved = Arc::new(OnceLock::new());
        let stream = Stream::new(path.to_string_lossy().into_owned(), info(), saved.clone());
        (stream, path, saved)
    }

    #[test]
    fn ffmpeg_hands_over_every_frame_then_ends() {
        if !crate::video::has_ffmpeg() {
            return;
        }
        let (mut stream, path, _) = stream(1.0);
        let mut frames = 0;
        while let Some(chunk) = stream.next_chunk() {
            assert_eq!(chunk.start, frames);
            frames += (chunk.samples.len() / CHANNELS) as u64;
        }
        assert_eq!(frames, 8_000);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_seek_restarts_at_the_time_and_goes_to_the_saved_file_once_there_is_one() {
        if !crate::video::has_ffmpeg() {
            return;
        }
        let (mut stream, path, saved) = stream(2.0);
        assert!(stream.next_chunk().is_some());
        assert!(stream.seek(1.5));
        assert_eq!(stream.next_chunk().map(|c| c.start), Some(12_000));
        assert!(stream.file.is_none());
        saved.set(path.clone()).unwrap();
        assert!(stream.seek(0.5));
        assert!(stream.file.is_some(), "the saved file plays now");
        assert!(stream.ffmpeg.is_none());
        let start = stream.next_chunk().unwrap().start;
        assert!(start <= 4_000 && start + 2_000 > 4_000, "{start}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_saved_file_at_another_rate_is_left_to_ffmpeg() {
        if !crate::video::has_ffmpeg() {
            return;
        }
        // Playing at 16 kHz, while the saved file is 8 kHz.
        let path = crate::audio::tests::temp_wav("stream-rate", 2.0);
        let saved = Arc::new(OnceLock::new());
        let info = Info {
            rate: 16_000,
            ..info()
        };
        let mut stream = Stream::new(path.to_string_lossy().into_owned(), info, saved.clone());
        saved.set(path.clone()).unwrap();
        assert!(stream.seek(0.5));
        assert!(stream.file.is_none(), "the 8 kHz file would play too fast");
        assert_eq!(stream.next_chunk().map(|c| c.start), Some(8_000));
        let _ = std::fs::remove_file(path);
    }
}
