//! The live spectrum the audio player draws: the latest sound windowed and
//! run through an FFT, its energy gathered into bands spaced evenly by
//! pitch (as ears hear them) from low bass to the top of the treble. Bars
//! jump up at once and fall back slowly, so the picture moves with the beat
//! without flickering.

/// Samples looked at each time: about 46 ms at 44.1 kHz.
pub const SIZE: usize = 2048;
/// The lowest and highest pitches shown, in Hz.
const LOWEST: f32 = 35.0;
const HIGHEST: f32 = 16_000.0;
/// Levels at or below `FLOOR` dB under full scale are drawn as nothing,
/// and at or above `CEILING` as a full bar.
const FLOOR: f32 = -72.0;
const CEILING: f32 = -16.0;
/// How fast a bar falls back, in its height per second.
const FALL: f32 = 1.6;
/// How fast a bar's peak marker falls back, after holding a moment.
const PEAK_FALL: f32 = 1.0;
const PEAK_HOLD: f32 = 0.35;

pub struct Spectrum {
    window: Vec<f32>,
    levels: Vec<f32>,
    peaks: Vec<(f32, f32)>,
}

impl Default for Spectrum {
    fn default() -> Self {
        // A Hann window keeps a loud bass note from smearing over the treble.
        let window = (0..SIZE)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SIZE as f32).cos())
            .collect();
        Spectrum {
            window,
            levels: Vec::new(),
            peaks: Vec::new(),
        }
    }
}

impl Spectrum {
    /// Takes in the latest `samples` (mono, at `rate`; the last `SIZE` are
    /// used) as `bands` bands, `elapsed` seconds after the last update.
    pub fn update(&mut self, samples: &[f32], rate: u32, bands: usize, elapsed: f32) {
        if self.levels.len() != bands {
            self.levels = vec![0.0; bands];
            self.peaks = vec![(0.0, 0.0); bands];
        }
        let fresh = measure(&self.window, samples, rate, bands);
        for ((level, peak), new) in self.levels.iter_mut().zip(&mut self.peaks).zip(fresh) {
            *level = new.max(*level - FALL * elapsed).max(0.0);
            if *level >= peak.0 {
                *peak = (*level, PEAK_HOLD);
            } else if peak.1 > 0.0 {
                peak.1 -= elapsed;
            } else {
                peak.0 = (peak.0 - PEAK_FALL * elapsed).max(*level);
            }
        }
    }

    /// Each band's height, 0 to 1, lowest pitch first.
    pub fn levels(&self) -> &[f32] {
        &self.levels
    }

    /// Where each band's peak marker is, 0 to 1.
    pub fn peaks(&self) -> impl Iterator<Item = f32> + '_ {
        self.peaks.iter().map(|p| p.0)
    }
}

/// The heights of `bands` bands of the newest `SIZE` samples, 0 to 1.
fn measure(window: &[f32], samples: &[f32], rate: u32, bands: usize) -> Vec<f32> {
    let mut re = vec![0.0f32; SIZE];
    let mut im = vec![0.0f32; SIZE];
    let tail = &samples[samples.len().saturating_sub(SIZE)..];
    let offset = SIZE - tail.len();
    for (i, sample) in tail.iter().enumerate() {
        re[offset + i] = sample * window[offset + i];
    }
    fft(&mut re, &mut im);
    // A full-scale sine under a Hann window peaks at SIZE / 4.
    let scale = 4.0 / SIZE as f32;
    let magnitude = |bin: usize| (re[bin] * re[bin] + im[bin] * im[bin]).sqrt() * scale;
    let rate = rate.max(1) as f32;
    let top = HIGHEST.min(rate / 2.0 * 0.95);
    let hz_per_bin = rate / SIZE as f32;
    let edge = |band: f32| LOWEST * (top / LOWEST).powf(band / bands as f32);
    (0..bands)
        .map(|band| {
            let (low, high) = (edge(band as f32), edge(band as f32 + 1.0));
            let (first, last) = (
                (low / hz_per_bin).ceil() as usize,
                (high / hz_per_bin).floor() as usize,
            );
            // Averaged, not the loudest bin, so the wide treble bands
            // don't outshine the narrow bass ones.
            let amplitude = if last >= first {
                let bins = first..=last.min(SIZE / 2 - 1);
                let count = bins.clone().count().max(1) as f32;
                (bins.map(|b| magnitude(b).powi(2)).sum::<f32>() / count).sqrt()
            } else {
                // Narrower than one bin: read between the two nearest.
                let at = (low + high) / 2.0 / hz_per_bin;
                let below = (at.floor() as usize).min(SIZE / 2 - 2);
                let t = at - below as f32;
                magnitude(below) * (1.0 - t) + magnitude(below + 1) * t
            };
            // Music has less energy up high; tilt by 3 dB an octave so the
            // treble shows as the ear hears it.
            let tilt = 3.0 * ((low + high) / 2.0 / 1000.0).log2();
            20.0 * amplitude.max(1e-9).log10() + tilt
        })
        .map(|db| ((db - FLOOR) / (CEILING - FLOOR)).clamp(0.0, 1.0))
        .collect()
}

/// An in-place radix-2 FFT; `re` and `im` are a power of two long.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let angle = -std::f32::consts::TAU / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (sin, cos) = (angle * k as f32).sin_cos();
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, rate: u32) -> Vec<f32> {
        (0..SIZE)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin() * 0.8)
            .collect()
    }

    fn loudest(levels: &[f32]) -> usize {
        levels
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .unwrap()
    }

    #[test]
    fn a_low_note_lights_the_left_and_a_high_one_the_right() {
        let mut spectrum = Spectrum::default();
        spectrum.update(&tone(80.0, 44_100), 44_100, 32, 0.0);
        let low = loudest(spectrum.levels());
        let mut spectrum = Spectrum::default();
        spectrum.update(&tone(6_000.0, 44_100), 44_100, 32, 0.0);
        let high = loudest(spectrum.levels());
        assert!(low < 8, "{low}");
        assert!(high > 24, "{high}");
    }

    #[test]
    fn silence_shows_nothing_and_bars_fall_back_slowly() {
        let mut spectrum = Spectrum::default();
        spectrum.update(&[0.0; SIZE], 44_100, 16, 0.0);
        assert!(spectrum.levels().iter().all(|l| *l == 0.0));
        spectrum.update(&tone(440.0, 44_100), 44_100, 16, 0.0);
        let top = spectrum.levels()[loudest(spectrum.levels())];
        assert!(top > 0.8, "{top}");
        spectrum.update(&[0.0; SIZE], 44_100, 16, 0.1);
        let after = spectrum.levels().iter().copied().fold(0.0, f32::max);
        assert!((after - (top - FALL * 0.1)).abs() < 1e-4, "{after}");
        assert!(spectrum.peaks().any(|p| p == top), "the peak holds");
    }

    #[test]
    fn a_short_history_is_padded_with_silence() {
        let mut spectrum = Spectrum::default();
        spectrum.update(&tone(440.0, 44_100)[..300], 44_100, 8, 0.0);
        assert_eq!(spectrum.levels().len(), 8);
    }
}
