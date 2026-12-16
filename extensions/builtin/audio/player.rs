//! Playing an audio file: a thread decodes the track (`audio.rs`) a little
//! ahead and hands the chunks to the audio device's thread, which stretches
//! them to the chosen speed (`tempo.rs`) without changing the pitch. Seeks
//! bump a generation number, so chunks decoded before a seek are dropped on
//! arrival instead of played. The sound just played is kept for the
//! spectrum to draw.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::audio::{AudioFailed, CHANNELS, Chunk, Decoder, Info, Track};
use crate::tempo::Stretch;

/// Frames worked out at a time on the audio thread.
const BLOCK: usize = 512;
/// Chunks the decoder may get ahead of the audio thread.
const QUEUED: usize = 48;
/// Seconds of sound the audio thread holds ahead of what it plays.
const AHEAD: u32 = 3;
/// Mono samples kept for the spectrum.
const RECENT: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum PlayerFailed {
    #[error(transparent)]
    Audio(#[from] AudioFailed),
    #[error(transparent)]
    Online(#[from] crate::online::OnlineFailed),
    #[error(
        "no sound output could be opened ({0}). Check that a speaker or headphones are connected, then open the file again."
    )]
    NoOutput(String),
    #[error(
        "the terminal failed while playing ({0}), so playback stopped. Nothing was changed; run the command again."
    )]
    Terminal(std::io::Error),
}

/// What the player and the audio thread share.
struct Shared {
    paused: AtomicBool,
    /// `f32` bits.
    speed: AtomicU32,
    volume: AtomicU32,
    /// The frame being heard.
    position: AtomicU64,
    /// The generation the audio thread should play, and the frame it starts at.
    wanted: AtomicU64,
    target: AtomicU64,
    ended: AtomicBool,
    recent: Mutex<VecDeque<f32>>,
}

impl Shared {
    fn speed(&self) -> f32 {
        f32::from_bits(self.speed.load(Ordering::Relaxed))
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }
}

/// A seek, to `seconds`, starting `generation`.
struct Seek {
    generation: u64,
    seconds: f64,
}

/// Decoded sound on its way to the audio thread; `None` is the end of the track.
struct Delivery {
    generation: u64,
    chunk: Option<Chunk>,
}

/// A track playing.
pub struct Player {
    shared: Arc<Shared>,
    seeks: Sender<Seek>,
    info: Info,
    generation: u64,
    /// Kept open while the track plays; dropping it stops the sound.
    _output: rodio::MixerDeviceSink,
}

impl Player {
    /// Opens the file at `path` and starts playing it from the beginning.
    pub fn open_file(path: &std::path::Path) -> Result<Player, PlayerFailed> {
        Player::open(Box::new(Track::open(path)?))
    }

    /// Starts playing `track` from the beginning.
    pub fn open(track: Box<dyn Decoder>) -> Result<Player, PlayerFailed> {
        let info = track.info().clone();
        let shared = Arc::new(Shared {
            paused: AtomicBool::new(false),
            speed: AtomicU32::new(1.0f32.to_bits()),
            volume: AtomicU32::new(1.0f32.to_bits()),
            position: AtomicU64::new(0),
            wanted: AtomicU64::new(0),
            target: AtomicU64::new(0),
            ended: AtomicBool::new(false),
            recent: Mutex::new(VecDeque::with_capacity(RECENT)),
        });
        let mut output =
            crate::aloud::open_device().map_err(|e| PlayerFailed::NoOutput(e.to_string()))?;
        output.log_on_drop(false);
        let (deliveries, arrivals) = mpsc::sync_channel(QUEUED);
        let (seeks, requests) = mpsc::channel();
        std::thread::spawn(move || decode(track, requests, deliveries));
        output
            .mixer()
            .add(Output::new(shared.clone(), arrivals, info.rate));
        Ok(Player {
            shared,
            seeks,
            info,
            generation: 0,
            _output: output,
        })
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    /// Seconds into the track being heard.
    pub fn position(&self) -> f64 {
        self.shared.position.load(Ordering::Relaxed) as f64 / f64::from(self.info.rate.max(1))
    }

    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed)
    }

    /// Whether the track has played to its end.
    pub fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::Relaxed)
    }

    /// Pauses, or plays on; at the end, plays again from the start.
    pub fn toggle(&mut self) {
        if self.ended() {
            self.seek(0.0);
            self.shared.paused.store(false, Ordering::Relaxed);
            return;
        }
        let paused = self.paused();
        self.shared.paused.store(!paused, Ordering::Relaxed);
    }

    /// Plays from `seconds` in, kept within the track.
    pub fn seek(&mut self, seconds: f64) {
        let end = self.info.duration.unwrap_or(f64::MAX);
        let seconds = seconds.clamp(0.0, (end - 0.05).max(0.0));
        let frame = (seconds * f64::from(self.info.rate)) as u64;
        self.generation += 1;
        self.shared.target.store(frame, Ordering::SeqCst);
        self.shared.position.store(frame, Ordering::SeqCst);
        self.shared.ended.store(false, Ordering::SeqCst);
        self.shared.wanted.store(self.generation, Ordering::SeqCst);
        let _ = self.seeks.send(Seek {
            generation: self.generation,
            seconds,
        });
    }

    pub fn speed(&self) -> f32 {
        self.shared.speed()
    }

    pub fn set_speed(&self, speed: f32) {
        self.shared
            .speed
            .store(speed.clamp(0.25, 4.0).to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        self.shared.volume()
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// The last `len` samples heard, mixed to mono, oldest first; silence
    /// where there are fewer.
    pub fn recent(&self, len: usize) -> Vec<f32> {
        let mut out = vec![0.0; len];
        if let Ok(recent) = self.shared.recent.lock() {
            let have = recent.len().min(len);
            for (slot, sample) in out[len - have..]
                .iter_mut()
                .zip(recent.iter().skip(recent.len() - have))
            {
                *slot = *sample;
            }
        }
        out
    }
}

/// The decoding thread: reads ahead until the queue is full, and follows
/// seeks. Ends when the player is dropped.
fn decode(mut track: Box<dyn Decoder>, seeks: Receiver<Seek>, deliveries: SyncSender<Delivery>) {
    let mut generation = 0;
    let mut waiting: Option<Delivery> = None;
    let mut done = false;
    loop {
        // Only the newest seek matters.
        let mut seek = None;
        loop {
            match seeks.try_recv() {
                Ok(newer) => seek = Some(newer),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if let Some(seek) = seek {
            track.seek(seek.seconds);
            generation = seek.generation;
            waiting = None;
            done = false;
        }
        if waiting.is_none() && !done {
            let chunk = track.next_chunk();
            done = chunk.is_none();
            waiting = Some(Delivery { generation, chunk });
        }
        match waiting.take() {
            Some(delivery) => match deliveries.try_send(delivery) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(delivery)) => {
                    waiting = Some(delivery);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return,
            },
            // At the end: nothing to do until a seek.
            None => match seeks.recv_timeout(Duration::from_millis(250)) {
                Ok(seek) => {
                    track.seek(seek.seconds);
                    generation = seek.generation;
                    done = false;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            },
        }
    }
}

/// The sound as the audio device pulls it: stretched to the speed, at the
/// volume, and silent while paused, seeking or waiting on the decoder.
struct Output {
    shared: Arc<Shared>,
    arrivals: Receiver<Delivery>,
    rate: u32,
    generation: u64,
    /// Interleaved stereo, from frame `base` of the track.
    buffer: Vec<f32>,
    base: u64,
    stretch: Option<Stretch>,
    input_ended: bool,
    block: Vec<f32>,
    next: usize,
}

impl Output {
    fn new(shared: Arc<Shared>, arrivals: Receiver<Delivery>, rate: u32) -> Self {
        Output {
            shared,
            arrivals,
            rate: rate.max(1),
            generation: 0,
            buffer: Vec::new(),
            base: 0,
            stretch: None,
            input_ended: false,
            block: Vec::new(),
            next: 0,
        }
    }

    /// Takes what the decoder has sent, up to `AHEAD` seconds.
    fn receive(&mut self) {
        let wanted = self.shared.wanted.load(Ordering::SeqCst);
        if wanted != self.generation {
            self.generation = wanted;
            self.buffer.clear();
            self.stretch = None;
            self.input_ended = false;
        }
        let limit = (self.rate * AHEAD) as usize * CHANNELS;
        while self.buffer.len() < limit {
            match self.arrivals.try_recv() {
                Ok(delivery) if delivery.generation != self.generation => {}
                Ok(Delivery { chunk: None, .. }) => {
                    self.input_ended = true;
                    break;
                }
                Ok(Delivery {
                    chunk: Some(chunk), ..
                }) => {
                    if self.stretch.is_none() {
                        // Accurate seeks land at or before the target; start there.
                        let target = self.shared.target.load(Ordering::SeqCst);
                        self.base = chunk.start;
                        let skip = target.saturating_sub(chunk.start) as usize;
                        self.stretch = Some(Stretch::new(CHANNELS, self.rate).starting_at(skip));
                    }
                    self.buffer.extend(chunk.samples);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.input_ended = true;
                    break;
                }
            }
        }
    }

    /// Works out the next block of output.
    fn fill(&mut self) {
        self.receive();
        self.block.clear();
        self.block.resize(BLOCK * CHANNELS, 0.0);
        self.next = 0;
        let paused = self.shared.paused.load(Ordering::Relaxed);
        let (speed, volume) = (self.shared.speed(), self.shared.volume());
        let mut heard = 0;
        if self.stretch.is_none() && self.input_ended {
            // The decoder ended before sending any sound: the track is over.
            self.shared.ended.store(true, Ordering::Relaxed);
            self.shared.paused.store(true, Ordering::Relaxed);
        }
        if let Some(stretch) = self.stretch.as_mut().filter(|_| !paused) {
            let frames = self.buffer.len() / CHANNELS;
            for frame in 0..BLOCK {
                // Short of sound while the decoder catches up: wait in silence.
                if !self.input_ended && stretch.reads_to() > frames {
                    break;
                }
                let (Some(left), Some(right)) = (
                    stretch.next(&self.buffer, speed),
                    stretch.next(&self.buffer, speed),
                ) else {
                    if self.input_ended {
                        self.shared.ended.store(true, Ordering::Relaxed);
                        self.shared.paused.store(true, Ordering::Relaxed);
                    }
                    break;
                };
                self.block[frame * 2] = left * volume;
                self.block[frame * 2 + 1] = right * volume;
                heard = frame + 1;
            }
            self.shared
                .position
                .store(self.base + stretch.position() as u64, Ordering::Relaxed);
            // Drop what's been played, a second at a time.
            let done = stretch.needs_from();
            if done > self.rate as usize {
                self.buffer.drain(..done * CHANNELS);
                stretch.rebase(done);
                self.base += done as u64;
            }
        }
        if let Ok(mut recent) = self.shared.recent.try_lock() {
            let frames = if paused { BLOCK } else { heard.max(1) };
            for frame in self.block.as_chunks::<CHANNELS>().0.iter().take(frames) {
                if recent.len() == RECENT {
                    recent.pop_front();
                }
                recent.push_back((frame[0] + frame[1]) * 0.5);
            }
        }
    }
}

impl Iterator for Output {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.next >= self.block.len() {
            self.fill();
        }
        let sample = self.block[self.next];
        self.next += 1;
        Some(sample)
    }
}

impl rodio::Source for Output {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        rodio::ChannelCount::new(CHANNELS as u16).unwrap_or(rodio::ChannelCount::MIN)
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        rodio::SampleRate::new(self.rate).unwrap_or(rodio::SampleRate::MIN)
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::tests::temp_wav;

    fn shared() -> Arc<Shared> {
        Arc::new(Shared {
            paused: AtomicBool::new(false),
            speed: AtomicU32::new(1.0f32.to_bits()),
            volume: AtomicU32::new(1.0f32.to_bits()),
            position: AtomicU64::new(0),
            wanted: AtomicU64::new(0),
            target: AtomicU64::new(0),
            ended: AtomicBool::new(false),
            recent: Mutex::new(VecDeque::new()),
        })
    }

    /// An output fed by a decoding thread over the test tone, as `open` wires it.
    fn wired(seconds: f32) -> (Arc<Shared>, Output, Sender<Seek>, std::path::PathBuf) {
        let path = temp_wav(&format!("player-{seconds}"), seconds);
        let track: Box<dyn Decoder> = Box::new(Track::open(&path).unwrap());
        let rate = track.info().rate;
        let shared = shared();
        let (deliveries, arrivals) = mpsc::sync_channel(QUEUED);
        let (seeks, requests) = mpsc::channel();
        std::thread::spawn(move || decode(track, requests, deliveries));
        (
            shared.clone(),
            Output::new(shared, arrivals, rate),
            seeks,
            path,
        )
    }

    /// Pulls output until `done` says so or a few seconds of samples pass.
    fn pull_until(output: &mut Output, done: impl Fn(&Output) -> bool) -> usize {
        let mut pulled = 0;
        while !done(output) && pulled < 8_000 * 2 * 20 {
            output.next();
            pulled += 1;
            if pulled % 1024 == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        pulled
    }

    #[test]
    fn the_whole_track_plays_through_then_pauses_at_its_end() {
        let (shared, mut output, _seeks, path) = wired(1.0);
        pull_until(&mut output, |o| o.shared.ended.load(Ordering::Relaxed));
        assert!(shared.ended.load(Ordering::Relaxed));
        assert!(shared.paused.load(Ordering::Relaxed));
        let heard = shared.position.load(Ordering::Relaxed);
        assert!(heard.abs_diff(8_000) < 600, "{heard}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_track_that_ends_before_any_sound_arrives_is_marked_ended() {
        let shared = shared();
        let (deliveries, arrivals) = mpsc::sync_channel(QUEUED);
        deliveries
            .send(Delivery {
                generation: 0,
                chunk: None,
            })
            .unwrap();
        let mut output = Output::new(shared.clone(), arrivals, 8_000);
        pull_until(&mut output, |o| o.shared.ended.load(Ordering::Relaxed));
        assert!(shared.ended.load(Ordering::Relaxed));
        assert!(shared.paused.load(Ordering::Relaxed));
    }

    #[test]
    fn a_seek_drops_sound_decoded_before_it_and_plays_from_the_target() {
        let (shared, mut output, seeks, path) = wired(4.0);
        pull_until(&mut output, |o| {
            o.shared.position.load(Ordering::Relaxed) > 2_000
        });
        shared.target.store(24_000, Ordering::SeqCst);
        shared.wanted.store(1, Ordering::SeqCst);
        seeks
            .send(Seek {
                generation: 1,
                seconds: 3.0,
            })
            .unwrap();
        pull_until(&mut output, |o| {
            o.generation == 1 && o.shared.position.load(Ordering::Relaxed) > 24_000
        });
        let heard = shared.position.load(Ordering::Relaxed);
        assert!((24_000..26_000).contains(&heard), "{heard}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn paused_output_is_silent_and_holds_its_place() {
        let (shared, mut output, _seeks, path) = wired(2.0);
        pull_until(&mut output, |o| {
            o.shared.position.load(Ordering::Relaxed) > 1_000
        });
        shared.paused.store(true, Ordering::Relaxed);
        output.next = output.block.len();
        let at = shared.position.load(Ordering::Relaxed);
        for _ in 0..4096 {
            assert_eq!(output.next(), Some(0.0));
        }
        assert_eq!(shared.position.load(Ordering::Relaxed), at);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn double_speed_reaches_the_end_in_half_the_samples() {
        let (shared, mut output, _seeks, path) = wired(2.0);
        shared.speed.store(2.0f32.to_bits(), Ordering::Relaxed);
        let pulled = pull_until(&mut output, |o| o.shared.ended.load(Ordering::Relaxed));
        let frames = pulled / CHANNELS;
        assert!(frames.abs_diff(8_000) < 2_000, "{frames} frames");
        let _ = std::fs::remove_file(path);
    }
}
