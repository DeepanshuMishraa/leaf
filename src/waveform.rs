//! The shape of a whole track, drawn as the audio player's seek bar: a
//! thread decodes the file once, start to end, and keeps how loud (RMS)
//! every short stretch is. The bar fills in from the left while it runs.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::audio::Track;

/// Seconds each loudness covers.
const STEP: f64 = 0.05;

pub struct Waveform {
    peaks: Arc<Mutex<Vec<f32>>>,
    stop: Arc<AtomicBool>,
}

impl Waveform {
    /// Starts reading `path`. A file that won't open gives a flat bar.
    pub fn scan(path: &Path) -> Waveform {
        let peaks = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (into, stopped, path) = (peaks.clone(), stop.clone(), path.to_owned());
        std::thread::spawn(move || {
            let Ok(mut track) = Track::open(&path) else {
                return;
            };
            let per = ((f64::from(track.info().rate) * STEP) as usize).max(1);
            let (mut power, mut counted) = (0.0f32, 0);
            let mut batch = Vec::new();
            while let Some(chunk) = track.next_chunk() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                for frame in chunk.samples.as_chunks::<{ crate::audio::CHANNELS }>().0 {
                    power += (frame[0] * frame[0] + frame[1] * frame[1]) * 0.5;
                    counted += 1;
                    if counted == per {
                        batch.push((power / counted as f32).sqrt());
                        (power, counted) = (0.0, 0);
                    }
                }
                // Handed over in batches, so drawing rarely waits on the lock.
                if batch.len() >= 64
                    && let Ok(mut peaks) = into.lock()
                {
                    peaks.append(&mut batch);
                }
            }
            if counted > 0 {
                batch.push((power / counted as f32).sqrt());
            }
            if let Ok(mut peaks) = into.lock() {
                peaks.append(&mut batch);
            }
        });
        Waveform { peaks, stop }
    }

    /// The track's shape over `columns` columns spanning `duration`
    /// seconds, 0 to 1; `None` for columns not read yet.
    pub fn columns(&self, columns: usize, duration: f64) -> Vec<Option<f32>> {
        let Ok(peaks) = self.peaks.lock() else {
            return vec![None; columns];
        };
        shape(&peaks, columns, duration)
    }
}

impl Drop for Waveform {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// `peaks` (one loudness per `STEP`) spread over `columns` columns of
/// `duration` seconds, each column as loud as its loudest stretch, scaled
/// so the loudest column is 1.
fn shape(peaks: &[f32], columns: usize, duration: f64) -> Vec<Option<f32>> {
    let loudest = peaks.iter().copied().fold(0.0f32, f32::max).max(1e-6);
    let per = duration / STEP / columns.max(1) as f64;
    (0..columns)
        .map(|column| {
            let first = (column as f64 * per) as usize;
            let last = (((column + 1) as f64 * per) as usize).max(first + 1);
            if last > peaks.len() {
                return None;
            }
            let peak = peaks[first..last].iter().copied().fold(0.0f32, f32::max);
            Some(peak / loudest)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shape_is_scaled_to_the_loudest_and_unread_columns_are_blank() {
        let peaks = [0.25, 0.5, 0.0, 0.5];
        // One peak a column.
        let one = shape(&peaks, 4, 0.2);
        assert_eq!(one, [Some(0.5), Some(1.0), Some(0.0), Some(1.0)]);
        // Two a column, over twice the time: the second half isn't read yet.
        let two = shape(&peaks, 4, 0.4);
        assert_eq!(two, [Some(1.0), Some(1.0), None, None]);
    }

    #[test]
    fn a_file_is_read_to_its_end_in_the_background() {
        let path = crate::audio::tests::temp_wav("waveform", 1.0);
        let waveform = Waveform::scan(&path);
        let mut columns = waveform.columns(10, 1.0);
        for _ in 0..200 {
            if columns.iter().all(Option::is_some) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            columns = waveform.columns(10, 1.0);
        }
        assert!(
            columns.iter().all(|c| c.is_some_and(|c| c > 0.9)),
            "{columns:?}"
        );
        let _ = std::fs::remove_file(path);
    }
}
