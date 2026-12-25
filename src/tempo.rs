//! Speeding speech or music up or slowing it down without changing its pitch.
//!
//! WSOLA (waveform similarity overlap-add): the output is built from
//! windowed frames of the input, half-overlapped, taken `speed` times
//! further apart than they're laid down. Each frame is nudged a little so
//! its start matches the waveform the last frame was heading into, which
//! keeps voices from warbling. Every channel of a frame is nudged by the
//! same amount, so stereo keeps its image.

/// Samples in one frame at 24 kHz: about 21 ms, enough to hold a pitch period.
const FRAME: usize = 512;
/// Output samples per frame at 24 kHz: frames overlap by half.
#[cfg(test)]
const HOP: usize = FRAME / 2;
/// How far either way a frame may move at 24 kHz to line up with the last one.
const REACH: usize = 120;
/// The rate the sizes above are for; other rates scale them to the same time.
const BASE_RATE: f64 = 24_000.0;
/// Every this many samples are compared when lining frames up; enough to
/// find the best fit at a fraction of the work.
const STRIDE: usize = 2;

/// One sound being stretched. Feed it the whole clip, or a window of it
/// that [`Stretch::rebase`] keeps in step; pull output a sample at a time.
/// A clip with several channels is interleaved, and positions count frames
/// (one sample per channel).
pub struct Stretch {
    channels: usize,
    frame: usize,
    hop: usize,
    reach: usize,
    /// Every this many samples are compared when lining frames up.
    stride: usize,
    window: Vec<f32>,
    heading: Vec<f32>,
    mixed: Vec<f32>,
    /// Where the next frame would be taken from at the current speed.
    nominal: f64,
    /// Where the last frame was taken from.
    previous: Option<usize>,
    /// The falling half of the last frame, still to be added to the next.
    tail: Vec<f32>,
    /// Output samples ready to hand out, and how many have been.
    ready: Vec<f32>,
    taken: usize,
}

impl Default for Stretch {
    /// Mono speech at 24 kHz, as reading aloud plays it.
    fn default() -> Self {
        Stretch::new(1, BASE_RATE as u32)
    }
}

impl Stretch {
    /// A stretch for `channels` interleaved channels at `rate` samples a second.
    pub fn new(channels: usize, rate: u32) -> Self {
        let scale = f64::from(rate.max(1)) / BASE_RATE;
        let frame = ((FRAME as f64 * scale).round() as usize).max(64) & !1;
        let hop = frame / 2;
        let channels = channels.max(1);
        // A periodic Hann window: half-overlapped copies sum to exactly one,
        // so at normal speed the input comes out unchanged.
        let window = (0..frame)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / frame as f32).cos())
            .collect();
        Stretch {
            channels,
            frame,
            hop,
            reach: (REACH as f64 * scale).round() as usize,
            stride: ((STRIDE as f64 * scale).round() as usize).max(STRIDE),
            window,
            heading: Vec::new(),
            mixed: Vec::new(),
            nominal: 0.0,
            previous: None,
            tail: vec![0.0; hop * channels],
            ready: Vec::new(),
            taken: 0,
        }
    }

    /// Starts playing mono 24 kHz speech from sample `at` of the clip.
    pub fn at(at: usize) -> Self {
        Stretch::default().starting_at(at)
    }

    /// The same stretch, starting from frame `at` of the clip.
    pub fn starting_at(mut self, at: usize) -> Self {
        self.nominal = at as f64;
        self
    }

    /// Where in `clip` the sound being played comes from: the middle of the
    /// frame now being handed out.
    pub fn position(&self) -> usize {
        match self.previous {
            Some(previous) => previous + (self.taken / self.channels).min(self.hop),
            None => self.nominal as usize,
        }
    }

    /// How many frames of the clip the next output frame may read: a clip
    /// this long or longer plays on without running short.
    pub fn reads_to(&self) -> usize {
        self.nominal as usize + self.reach + self.frame + self.hop
    }

    /// The first frame still needed; everything before it may be dropped
    /// from the clip, with [`Stretch::rebase`] told how much was.
    pub fn needs_from(&self) -> usize {
        let nominal = (self.nominal as usize).saturating_sub(self.reach);
        self.previous
            .map_or(nominal, |previous| previous.min(nominal))
    }

    /// Follows `frames` frames being dropped from the front of the clip.
    pub fn rebase(&mut self, frames: usize) {
        self.nominal = (self.nominal - frames as f64).max(0.0);
        self.previous = self.previous.map(|p| p.saturating_sub(frames));
    }

    /// The next output sample of `clip` played at `speed`, or `None` at its end.
    pub fn next(&mut self, clip: &[f32], speed: f32) -> Option<f32> {
        if self.taken >= self.ready.len() {
            if self.nominal as usize >= clip.len() / self.channels {
                return None;
            }
            self.step(clip, speed);
        }
        let sample = self.ready[self.taken];
        self.taken += 1;
        Some(sample)
    }

    /// Lays down one more hop of output.
    fn step(&mut self, clip: &[f32], speed: f32) {
        let channels = self.channels;
        let at = |frame: usize, channel: usize| -> f32 {
            clip.get(frame * channels + channel).copied().unwrap_or(0.0)
        };
        let (hop, reach) = (self.hop, self.reach);
        let nominal = self.nominal as usize;
        let start = match self.previous {
            // At normal speed the natural continuation is exactly where the
            // next frame would be taken, so there's nothing to line up.
            Some(previous) if (speed - 1.0).abs() > f32::EPSILON => {
                let stride = self.stride;
                let natural = previous + hop;
                let lowest = nominal.saturating_sub(reach);
                let highest = nominal + reach;
                let radius = stride * 2;
                let base = lowest.saturating_sub(radius);
                let mix = |frame| -> f32 { (0..channels).map(|c| at(frame, c)).sum() };
                self.heading.clear();
                self.heading
                    .extend((natural..natural + hop).step_by(stride).map(mix));
                self.mixed.clear();
                self.mixed.extend((base..highest + radius + hop).map(mix));
                let score = |candidate: usize| -> f32 {
                    self.heading
                        .iter()
                        .zip(self.mixed[candidate - base..].iter().step_by(stride))
                        .map(|(h, sample)| h * sample)
                        .sum()
                };
                let best_of = |candidates: std::ops::RangeInclusive<usize>, step| {
                    candidates
                        .step_by(step)
                        .map(|c| (score(c), c))
                        .fold((f32::MIN, nominal), |best, next| {
                            if next.0 > best.0 { next } else { best }
                        })
                        .1
                };
                // Every few positions first, then each one near the best of
                // those: a fraction of the work of trying them all, which
                // the audio thread can't afford at music's sample rates.
                let coarse = best_of(lowest..=highest, radius);
                best_of(coarse.saturating_sub(radius)..=coarse + radius, 1)
            }
            _ => nominal,
        };
        self.ready.clear();
        self.taken = 0;
        for i in 0..hop {
            for c in 0..channels {
                let t = i * channels + c;
                self.ready
                    .push(self.tail[t] + at(start + i, c) * self.window[i]);
                self.tail[t] = at(start + hop + i, c) * self.window[hop + i];
            }
        }
        self.previous = Some(start);
        self.nominal += hop as f64 * speed.max(0.1) as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(len: usize, period: f32) -> Vec<f32> {
        (0..len)
            .map(|i| (std::f32::consts::TAU * i as f32 / period).sin())
            .collect()
    }

    fn play(clip: &[f32], speed: f32) -> Vec<f32> {
        let mut stretch = Stretch::default();
        std::iter::from_fn(|| stretch.next(clip, speed)).collect()
    }

    /// Zero crossings going up, a measure of pitch.
    fn crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count()
    }

    #[test]
    fn normal_speed_gives_back_the_input() {
        let clip = tone(24_000, 97.0);
        let out = play(&clip, 1.0);
        // The first half frame fades in; past it, the output is the input.
        for i in HOP..clip.len() - FRAME {
            assert!((out[i] - clip[i]).abs() < 1e-4, "sample {i}");
        }
    }

    #[test]
    fn double_speed_halves_the_length_and_keeps_the_pitch() {
        let clip = tone(48_000, 97.0);
        let out = play(&clip, 2.0);
        let expected = clip.len() / 2;
        assert!(out.len().abs_diff(expected) <= HOP, "{} samples", out.len());
        let (input_rate, output_rate) = (
            crossings(&clip) as f32 / clip.len() as f32,
            crossings(&out) as f32 / out.len() as f32,
        );
        assert!((output_rate / input_rate - 1.0).abs() < 0.05);
    }

    #[test]
    fn half_speed_doubles_the_length() {
        let clip = tone(24_000, 97.0);
        let out = play(&clip, 0.5);
        assert!(out.len().abs_diff(clip.len() * 2) <= HOP * 2);
    }

    #[test]
    fn the_position_follows_the_input_at_any_speed() {
        let clip = tone(48_000, 97.0);
        let mut stretch = Stretch::default();
        for _ in 0..12_000 {
            stretch.next(&clip, 2.0);
        }
        assert!(stretch.position().abs_diff(24_000) <= REACH + HOP);
    }

    #[test]
    fn stereo_keeps_each_channel_and_its_length_at_any_rate() {
        let (left, right) = (tone(44_100, 101.0), tone(44_100, 61.0));
        let clip: Vec<f32> = left
            .iter()
            .zip(&right)
            .flat_map(|(l, r)| [*l, *r])
            .collect();
        let mut stretch = Stretch::new(2, 44_100);
        let out: Vec<f32> = std::iter::from_fn(|| stretch.next(&clip, 1.0)).collect();
        let hop = stretch.hop;
        for i in hop..left.len() - stretch.frame {
            assert!((out[i * 2] - left[i]).abs() < 1e-4, "left {i}");
            assert!((out[i * 2 + 1] - right[i]).abs() < 1e-4, "right {i}");
        }
        let mut fast = Stretch::new(2, 44_100);
        let out: Vec<f32> = std::iter::from_fn(|| fast.next(&clip, 1.5)).collect();
        assert!((out.len() / 2).abs_diff(left.len() * 2 / 3) <= fast.hop * 2);
    }

    /// The processor time this thread has used, which leaves out the time it
    /// waits while other threads and programs run.
    #[cfg(unix)]
    fn worked() -> std::time::Duration {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is valid for the call to write to.
        let failed = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
        assert_eq!(failed, 0, "{}", std::io::Error::last_os_error());
        std::time::Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    /// Without a thread clock here, a busy machine counts against the test.
    #[cfg(not(unix))]
    fn worked() -> std::time::Duration {
        static START: std::sync::LazyLock<std::time::Instant> =
            std::sync::LazyLock::new(std::time::Instant::now);
        START.elapsed()
    }

    /// Music at 44.1 kHz stereo, sped up, must stretch much faster than it
    /// plays, even unoptimized, or the audio device runs dry and crackles.
    #[test]
    fn stretching_stereo_music_keeps_well_ahead_of_playing_it() {
        let (left, right) = (tone(44_100 * 2, 101.0), tone(44_100 * 2, 61.0));
        let clip: Vec<f32> = left
            .iter()
            .zip(&right)
            .flat_map(|(l, r)| [*l, *r])
            .collect();
        for speed in [0.75, 1.5, 2.0] {
            let mut stretch = Stretch::new(2, 44_100);
            let started = worked();
            let out: Vec<f32> = std::iter::from_fn(|| stretch.next(&clip, speed)).collect();
            let took = (worked() - started).as_secs_f32();
            let played = out.len() as f32 / 2.0 / 44_100.0;
            assert!(
                took < played / 4.0,
                "{speed}×: {took:.3}s to stretch {played:.2}s"
            );
        }
    }

    /// Sped up, a steady tone stays a steady tone: no clicks between frames
    /// and nothing louder than the input.
    #[test]
    fn sped_up_stereo_stays_smooth_and_no_louder() {
        let (left, right) = (tone(44_100, 101.0), tone(44_100, 61.0));
        let clip: Vec<f32> = left
            .iter()
            .zip(&right)
            .flat_map(|(l, r)| [*l, *r])
            .collect();
        let mut stretch = Stretch::new(2, 44_100);
        let out: Vec<f32> = std::iter::from_fn(|| stretch.next(&clip, 1.5)).collect();
        let skip = stretch.frame * 2;
        let body = &out[skip..out.len() - skip];
        let loudest = body.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(loudest < 1.1, "peaks at {loudest}");
        // A sine with a 61-sample period moves at most 2π/61 a sample.
        let right: Vec<f32> = body.as_chunks::<2>().0.iter().map(|f| f[1]).collect();
        let jump = right
            .windows(2)
            .map(|w| (w[0] - w[1]).abs())
            .fold(0.0f32, f32::max);
        assert!(jump < 0.25, "jumps by {jump}");
    }

    #[test]
    fn a_window_dropped_from_the_front_plays_on_unchanged() {
        let clip = tone(48_000, 97.0);
        let mut whole = Stretch::default();
        let expected: Vec<f32> = std::iter::from_fn(|| whole.next(&clip, 1.5)).collect();
        let mut windowed = Stretch::default();
        let (mut base, mut out) = (0, Vec::new());
        while let Some(sample) = windowed.next(&clip[base..], 1.5) {
            out.push(sample);
            let drop = windowed.needs_from();
            if drop > 1000 {
                windowed.rebase(drop);
                base += drop;
            }
        }
        assert_eq!(out, expected);
    }

    #[test]
    fn lining_up_stereo_reuses_samples_without_shifting_the_channels_apart() {
        let mut stereo = Stretch::new(2, 24_000);
        let mono = tone(10_001, 59.0);
        let clip: Vec<_> = mono.iter().flat_map(|&x| [x, x]).collect();
        let expected = play(&mono, 0.75);
        let actual: Vec<_> = std::iter::from_fn(|| stereo.next(&clip, 0.75)).collect();
        assert_eq!(actual.len(), expected.len() * 2);
        for (pair, sample) in actual.as_chunks::<2>().0.iter().zip(expected) {
            assert_eq!(*pair, [sample; 2]);
        }
    }

    #[test]
    fn playing_can_start_partway_in() {
        let clip = tone(48_000, 97.0);
        let mut stretch = Stretch::at(30_000);
        let out: Vec<f32> = std::iter::from_fn(|| stretch.next(&clip, 1.0)).collect();
        assert!(out.len().abs_diff(18_000) <= HOP);
        assert!(stretch.position() >= 47_000);
    }
}
