use anyhow::Result;
use rayon::prelude::*;
use rustfft::{num_complex::Complex, FftPlanner};

use super::decode::AudioData;
use super::features::{FrameFeatures, GlobalAnalysis, SmoothedFrame};

const FFT_SIZE: usize = 2048;
const HOP_SIZE: usize = 1024;

/// Count every frame whose start timestamp is inside the audio. Rounding
/// seconds as f32 before taking ceil can add a frame at an exact boundary.
fn frame_count(samples: usize, sample_rate: u32, fps: u32) -> Result<usize> {
    anyhow::ensure!(sample_rate > 0 && fps > 0, "Invalid audio or video rate");
    let frames = (samples as u128 * u128::from(fps)).div_ceil(u128::from(sample_rate));
    anyhow::ensure!(
        frames <= u128::from(u32::MAX),
        "Frame count exceeds shader index range"
    );
    Ok(frames as usize)
}

pub fn analyze(
    audio: &AudioData,
    fps: u32,
    smoothing: f32,
) -> Result<(GlobalAnalysis, Vec<SmoothedFrame>)> {
    let samples = &audio.samples;
    let sr = audio.sample_rate;
    let total_frames = frame_count(samples.len(), sr, fps)?;
    let duration = samples.len() as f32 / sr as f32;

    log::info!("Pass 1: Global analysis...");
    let global = pass1_global(samples, sr, duration);

    log::info!("Pass 2: Per-frame FFT ({} frames)...", total_frames);
    let raw_frames = pass2_per_frame(samples, sr, fps, total_frames);

    log::info!(
        "Pass 3: Smoothing & normalization (smoothing={:.2})...",
        smoothing
    );
    let smoothed = pass3_smooth(raw_frames, &global, fps, smoothing);

    Ok((global, smoothed))
}

fn pass1_global(samples: &[f32], sample_rate: u32, duration: f32) -> GlobalAnalysis {
    // RMS in windows
    let window_size = (sample_rate as usize / 10).max(1); // 100ms windows
    let mut peak_rms = 0.0f32;
    for chunk in samples.chunks(window_size) {
        let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt();
        peak_rms = peak_rms.max(rms);
    }

    // Onset detection via spectral flux
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(FFT_SIZE);
    let hann = hann_window(FFT_SIZE);

    // Every window is exactly FFT_SIZE samples, so the input buffer and the
    // magnitude buffers are written fully each iteration; swapping with the
    // previous-magnitude buffer replaces what used to be a fresh pair of
    // ~1024-element allocations per hop.
    let mut buffer: Vec<Complex<f32>> = vec![Complex::new(0.0, 0.0); FFT_SIZE];
    let mut magnitudes = vec![0.0f32; FFT_SIZE / 2];
    let mut previous_magnitudes = vec![0.0f32; FFT_SIZE / 2];
    let mut flux_values: Vec<(f32, f32)> = Vec::new(); // (time, flux)

    let mut pos = 0;
    while pos + FFT_SIZE <= samples.len() {
        for (i, &s) in samples[pos..pos + FFT_SIZE].iter().enumerate() {
            buffer[i] = Complex::new(s * hann[i], 0.0);
        }
        fft.process(&mut buffer);

        for (magnitude, bin) in magnitudes.iter_mut().zip(&buffer[..FFT_SIZE / 2]) {
            *magnitude = bin.norm();
        }

        let flux: f32 = magnitudes
            .iter()
            .zip(previous_magnitudes.iter())
            .map(|(cur, prev)| (cur - prev).max(0.0))
            .sum();

        // The flux of this window reflects energy over [pos, pos+FFT_SIZE);
        // stamp its midpoint, not its start, so onsets line up with the
        // loud part of the attack rather than arriving half a window early.
        let time = (pos + FFT_SIZE / 2) as f32 / sample_rate as f32;
        flux_values.push((time, flux));
        std::mem::swap(&mut magnitudes, &mut previous_magnitudes);
        pos += HOP_SIZE;
    }

    // Adaptive threshold for beat detection
    let beat_times = detect_beats(&flux_values);

    // Tempo estimation
    let tempo_bpm = estimate_tempo(&beat_times);

    log::info!(
        "Global: peak_rms={:.4}, beats={}, tempo={:.1} BPM",
        peak_rms,
        beat_times.len(),
        tempo_bpm
    );

    GlobalAnalysis {
        duration,
        peak_rms,
        beat_times,
        tempo_bpm,
    }
}

fn detect_beats(flux_values: &[(f32, f32)]) -> Vec<f32> {
    if flux_values.is_empty() {
        return Vec::new();
    }

    let window = 20; // ~200ms at typical hop rate
    let mut beat_times = Vec::new();

    for i in 0..flux_values.len() {
        let start = i.saturating_sub(window);
        let end = (i + window + 1).min(flux_values.len());
        let local_mean: f32 =
            flux_values[start..end].iter().map(|(_, f)| f).sum::<f32>() / (end - start) as f32;

        let threshold = local_mean * 1.5 + 0.01;

        if flux_values[i].1 > threshold {
            // Check if it's a local peak
            let is_peak = (i == 0 || flux_values[i].1 >= flux_values[i - 1].1)
                && (i == flux_values.len() - 1 || flux_values[i].1 >= flux_values[i + 1].1);

            // Minimum gap between beats (100ms)
            let far_enough = beat_times
                .last()
                .is_none_or(|&last: &f32| flux_values[i].0 - last > 0.1);

            if is_peak && far_enough {
                beat_times.push(flux_values[i].0);
            }
        }
    }

    beat_times
}

fn estimate_tempo(beat_times: &[f32]) -> f32 {
    if beat_times.len() < 2 {
        return 120.0; // default
    }

    let intervals: Vec<f32> = beat_times.windows(2).map(|w| w[1] - w[0]).collect();

    // Filter reasonable intervals (60-200 BPM → 0.3-1.0s)
    let reasonable: Vec<f32> = intervals
        .iter()
        .copied()
        .filter(|&i| (0.3..=1.0).contains(&i))
        .collect();

    if reasonable.is_empty() {
        return 120.0;
    }

    let median_interval = {
        let mut sorted = reasonable.clone();
        sorted.sort_by(f32::total_cmp);
        sorted[sorted.len() / 2]
    };

    60.0 / median_interval
}

fn pass2_per_frame(
    samples: &[f32],
    sample_rate: u32,
    fps: u32,
    total_frames: usize,
) -> Vec<FrameFeatures> {
    let samples_per_frame = (sample_rate / fps).max(1) as usize;
    let freq_resolution = sample_rate as f32 / FFT_SIZE as f32;
    let hann = hann_window(FFT_SIZE);

    (0..total_frames)
        .into_par_iter()
        // One planner + scratch buffer per rayon thread, instead of building
        // a fresh FFT plan (potential butterfly recurrency passes) and
        // allocating a 2048-slot scratch vector for every frame.
        .map_init(
            || {
                let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
                let fft_input = vec![Complex::new(0.0, 0.0); FFT_SIZE];
                (fft, fft_input)
            },
            |(fft, fft_input), frame_idx| {
                let center = (frame_idx as u64 * u64::from(sample_rate) / u64::from(fps)) as usize;
                let start = center.saturating_sub(FFT_SIZE / 2);
                let end = (start + FFT_SIZE).min(samples.len());

                // Extract windowed samples (short frames zero-fill the tail)
                for (i, slot) in fft_input.iter_mut().enumerate() {
                    *slot = if i < end - start {
                        Complex::new(samples[start + i] * hann[i], 0.0)
                    } else {
                        Complex::new(0.0, 0.0)
                    };
                }

                fft.process(fft_input);

                let half = FFT_SIZE / 2;
                let fft_bins: Vec<f32> = fft_input[..half].iter().map(|c| c.norm()).collect();

                // Band energies
                let band_energy = |low_hz: f32, high_hz: f32| -> f32 {
                    let low_bin = (low_hz / freq_resolution) as usize;
                    let high_bin = ((high_hz / freq_resolution) as usize).min(half);
                    if low_bin >= high_bin {
                        return 0.0;
                    }
                    let sum: f32 = fft_bins[low_bin..high_bin].iter().map(|&x| x * x).sum();
                    (sum / (high_bin - low_bin) as f32).sqrt()
                };

                let sub_bass = band_energy(20.0, 60.0);
                let bass = band_energy(60.0, 250.0);
                let low_mid = band_energy(250.0, 500.0);
                let mid = band_energy(500.0, 2000.0);
                let upper_mid = band_energy(2000.0, 4000.0);
                let presence = band_energy(4000.0, 6000.0);
                let brilliance = band_energy(6000.0, 20000.0);

                // RMS
                let frame_start = center.saturating_sub(samples_per_frame / 2);
                let frame_end = (frame_start + samples_per_frame).min(samples.len());
                let frame_samples = &samples[frame_start..frame_end];
                let rms = if frame_samples.is_empty() {
                    0.0
                } else {
                    (frame_samples.iter().map(|s| s * s).sum::<f32>() / frame_samples.len() as f32)
                        .sqrt()
                };

                // Spectral centroid
                let total_energy: f32 = fft_bins.iter().sum();
                let spectral_centroid = if total_energy > 1e-10 {
                    fft_bins
                        .iter()
                        .enumerate()
                        .map(|(i, &mag)| i as f32 * freq_resolution * mag)
                        .sum::<f32>()
                        / total_energy
                } else {
                    0.0
                };

                // Waveform samples for this frame (downsample to ~512 points).
                // Min/max alternation keeps the envelope's peaks and troughs that
                // naive left-in-each-bucket sampling aliases away; the count is
                // unchanged so shaders need no adjustment.
                let waveform_len = 512;
                let waveform: Vec<f32> = if frame_samples.is_empty() {
                    vec![0.0; 512]
                } else {
                    (0..waveform_len)
                        .map(|i| {
                            let bucket_start = i * frame_samples.len() / waveform_len;
                            let bucket_end = ((i + 1) * frame_samples.len() / waveform_len)
                                .max(bucket_start + 1)
                                .min(frame_samples.len());
                            let bucket = &frame_samples[bucket_start..bucket_end];
                            if i % 2 == 0 {
                                bucket.iter().copied().fold(f32::MIN, f32::max)
                            } else {
                                bucket.iter().copied().fold(f32::MAX, f32::min)
                            }
                        })
                        .collect()
                };

                FrameFeatures {
                    fft_bins,
                    sub_bass,
                    bass,
                    low_mid,
                    mid,
                    upper_mid,
                    presence,
                    brilliance,
                    rms,
                    spectral_centroid,
                    waveform,
                }
            },
        )
        .collect()
}

fn pass3_smooth(
    mut raw: Vec<FrameFeatures>,
    global: &GlobalAnalysis,
    fps: u32,
    smoothing: f32,
) -> Vec<SmoothedFrame> {
    if raw.is_empty() {
        return Vec::new();
    }

    let n = raw.len();
    let num_bins = raw[0].fft_bins.len();

    // Compute flux before replacing any of the original magnitudes.
    let mut flux_values = vec![0.0f32; n];
    for i in 1..n {
        flux_values[i] = raw[i]
            .fft_bins
            .iter()
            .zip(&raw[i - 1].fft_bins)
            .map(|(cur, prev)| (cur - prev).max(0.0))
            .sum();
    }
    let peak_flux = flux_values
        .iter()
        .copied()
        .fold(0.0f32, f32::max)
        .max(1e-10);
    let max_centroid = raw
        .iter()
        .map(|frame| frame.spectral_centroid)
        .fold(0.0f32, f32::max)
        .max(1e-10);
    let mut peak_bins = vec![1e-10f32; num_bins];
    let mut raw_peaks = [0.0f32; 4];
    for frame in &raw {
        for (peak, value) in raw_peaks.iter_mut().zip(levels(frame)) {
            *peak = peak.max(value);
        }
        for (peak, &value) in peak_bins.iter_mut().zip(&frame.fft_bins) {
            *peak = peak.max(value);
        }
    }

    let alpha = 1.0 - smoothing;
    let history = 1.0 - alpha;
    let beat_decay = 0.9f32.powf(1.0 / fps as f32 * 10.0);
    let mut beat_intensity = 0.0f32;
    let mut beats = BeatTracker::new(&global.beat_times, fps);
    let mut frames: Vec<SmoothedFrame> = Vec::with_capacity(n);
    let mut previous_levels = levels(&raw[0]);
    let mut peak_levels = [global.peak_rms.max(1e-10), 1e-10, 1e-10, 1e-10];
    let mut dynamics = Dynamics::new(raw_peaks, fps);

    // Store forward values directly in the final frames. Only the original
    // FFT and the forward/output FFT need whole-track storage; waveforms move
    // into their output frames without a second allocation.
    for (i, frame) in raw.iter_mut().enumerate() {
        let mut fft_bins = frame.fft_bins.clone();
        if let Some(previous) = frames.last() {
            for (value, &previous_value) in fft_bins.iter_mut().zip(&previous.fft_bins) {
                *value = alpha * *value + history * previous_value;
            }
            for (previous, current) in previous_levels.iter_mut().zip(levels(frame)) {
                *previous = alpha * current + history * *previous;
            }
        }
        // RMS retains the global-window normalization. Band normalization
        // uses forward peaks, matching the original bidirectional pipeline.
        for (peak, &value) in peak_levels[1..].iter_mut().zip(&previous_levels[1..]) {
            *peak = peak.max(value);
        }
        let [rms, bass, mid, high] = previous_levels;
        let time = i as f32 / fps as f32;
        let (is_beat, beat_phase) = beats.sample(time);
        if is_beat {
            beat_intensity = 1.0;
        } else {
            beat_intensity *= beat_decay;
        }
        frames.push(SmoothedFrame {
            dynamics: dynamics.sample(levels(frame)),
            silent_spectrum: frame.fft_bins.iter().all(|&bin| bin == 0.0),
            fft_bins,
            bass,
            mid,
            high,
            rms,
            spectral_centroid: (frame.spectral_centroid / max_centroid).min(1.0),
            spectral_flux: (flux_values[i] / peak_flux).min(1.0),
            beat_intensity,
            beat_phase,
            is_beat,
            waveform: std::mem::take(&mut frame.waveform),
            time,
        });
    }

    // A reverse traversal needs just the next frame's backward state. Merge
    // it into each forward frame in place, then release that original FFT.
    let mut backward_bins = Vec::new();
    let mut backward_levels = [0.0; 4];
    for (frame, original) in frames.iter_mut().zip(raw).rev() {
        if backward_bins.is_empty() {
            backward_levels = levels(&original);
            backward_bins = original.fft_bins;
        } else {
            for (backward, current) in backward_levels.iter_mut().zip(levels(&original)) {
                *backward = alpha * current + history * *backward;
            }
            for (backward, &current) in backward_bins.iter_mut().zip(&original.fft_bins) {
                *backward = alpha * current + history * *backward;
            }
        }
        for ((value, &backward), &peak) in frame
            .fft_bins
            .iter_mut()
            .zip(&backward_bins)
            .zip(&peak_bins)
        {
            *value = ((*value + backward) * 0.5 / peak).min(1.0);
        }
        for ((value, backward), peak) in [
            &mut frame.rms,
            &mut frame.bass,
            &mut frame.mid,
            &mut frame.high,
        ]
        .into_iter()
        .zip(backward_levels)
        .zip(peak_levels)
        {
            *value = ((*value + backward) * 0.5 / peak).min(1.0);
        }
    }
    frames
}

/// A causal envelope alongside the slower bidirectional spectrum. Compute it
/// before smoothing so a short attack survives and silence has no pre-echo.
struct Dynamics {
    peaks: [f32; 4],
    state: [f32; 4],
    attack: f32,
    release: f32,
}

impl Dynamics {
    fn new(mut peaks: [f32; 4], fps: u32) -> Self {
        // Avoid turning spectral leakage from a single tone into full-scale
        // motion in bands that have little or no recorded energy.
        let floor = peaks[1..].iter().copied().fold(0.0, f32::max) * 0.025;
        for peak in &mut peaks[1..] {
            *peak = peak.max(floor).max(1e-8);
        }
        peaks[0] = peaks[0].max(1e-5);
        let dt = 1.0 / fps.max(1) as f32;
        Self {
            peaks,
            state: [0.0; 4],
            attack: 1.0 - (-dt / 0.036).exp(),
            release: 1.0 - (-dt / 0.115).exp(),
        }
    }

    fn sample(&mut self, levels: [f32; 4]) -> [f32; 4] {
        let audible = levels[0] > (self.peaks[0] * 0.005).max(1e-5);
        for ((state, value), peak) in self.state.iter_mut().zip(levels).zip(self.peaks) {
            let target = if audible {
                (value / peak).clamp(0.0, 1.0).sqrt()
            } else {
                0.0
            };
            let alpha = if target > *state {
                self.attack
            } else {
                self.release
            };
            *state += alpha * (target - *state);
            if *state < 1e-5 {
                *state = 0.0;
            }
        }
        let [rms, bass, mid, high] = self.state;
        [bass, mid, high, rms]
    }
}

/// RMS followed by the three band groups consumed by frame uniforms.
fn levels(frame: &FrameFeatures) -> [f32; 4] {
    [
        frame.rms,
        frame.sub_bass + frame.bass,
        frame.low_mid + frame.mid,
        frame.upper_mid + frame.presence + frame.brilliance,
    ]
}

/// Frame times arrive in order, so the surrounding beat interval only moves
/// forward. The adjacent beats are also sufficient for the half-frame onset
/// test, even when several beats fall between two low-frame-rate samples.
struct BeatTracker<'a> {
    times: &'a [f32],
    next: usize,
    half_frame: f32,
}

impl<'a> BeatTracker<'a> {
    fn new(times: &'a [f32], fps: u32) -> Self {
        Self {
            times,
            next: 0,
            half_frame: 0.5 / fps as f32,
        }
    }

    fn sample(&mut self, time: f32) -> (bool, f32) {
        while self.next < self.times.len() && self.times[self.next] <= time {
            self.next += 1;
        }
        let neighbors = self.next.saturating_sub(1)..(self.next + 1).min(self.times.len());
        let is_beat = self.times[neighbors]
            .iter()
            .any(|&beat| (time - beat).abs() < self.half_frame);
        let phase = if self.times.is_empty() {
            0.0
        } else if self.next == 0 {
            if self.times[0] > 0.0 {
                (time / self.times[0]).min(1.0)
            } else {
                0.0
            }
        } else if self.next == self.times.len() {
            1.0
        } else {
            let previous = self.times[self.next - 1];
            let interval = self.times[self.next] - previous;
            if interval > 0.0 {
                (time - previous) / interval
            } else {
                0.0
            }
        };
        (is_beat, phase)
    }
}

fn hann_window(size: usize) -> Vec<f32> {
    (0..size)
        .map(|i| 0.5 * (1.0 - (2.0 * std::f32::consts::PI * i as f32 / (size - 1) as f32).cos()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_frames_at_exact_and_partial_intervals() {
        assert_eq!(frame_count(0, 48_000, 30).unwrap(), 0);
        assert_eq!(frame_count(1, 48_000, 30).unwrap(), 1);
        assert_eq!(frame_count(28_800, 48_000, 25).unwrap(), 15);
        assert_eq!(frame_count(385_600, 48_000, 30).unwrap(), 241);
        assert_eq!(frame_count(385_601, 48_000, 30).unwrap(), 242);
        assert_eq!(frame_count(44_100 * 3600 + 1, 44_100, 59).unwrap(), 212_401);
        assert!(frame_count(1, 0, 30).is_err());
        assert!(frame_count(usize::MAX, 1, 2).is_err());
    }

    fn fixture_frames(count: usize) -> Vec<FrameFeatures> {
        (0..count)
            .map(|i| {
                let level = ((i * 17 + 3) % 19) as f32 / 19.0;
                FrameFeatures {
                    fft_bins: vec![0.0, level, level * level, 1.0 - level],
                    rms: level,
                    sub_bass: level * 0.4,
                    bass: level * 0.6,
                    low_mid: level * level * 0.3,
                    mid: level * level * 0.7,
                    upper_mid: (1.0 - level) * 0.3,
                    presence: (1.0 - level) * 0.2,
                    brilliance: (1.0 - level) * 0.5,
                    spectral_centroid: 1000.0 * (level + 1.0),
                    waveform: vec![-level, level],
                }
            })
            .collect()
    }

    fn reference_directions(values: &[f32], smoothing: f32) -> (Vec<f32>, Vec<f32>) {
        let alpha = 1.0 - smoothing;
        let history = 1.0 - alpha;
        let mut forward = values.to_vec();
        let mut backward = values.to_vec();
        for i in 1..values.len() {
            forward[i] = alpha * values[i] + history * forward[i - 1];
        }
        for i in (0..values.len().saturating_sub(1)).rev() {
            backward[i] = alpha * values[i] + history * backward[i + 1];
        }
        (forward, backward)
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
    }

    #[test]
    fn smoothing_matches_independent_scalar_passes_and_moves_waveforms() {
        let global = GlobalAnalysis {
            duration: 1.0,
            peak_rms: 0.7,
            beat_times: Vec::new(),
            tempo_bpm: 120.0,
        };
        for count in [1, 2, 31] {
            for smoothing in [0.0, 0.15, 0.85, 0.99] {
                let raw = fixture_frames(count);
                let waveform_ptrs: Vec<_> =
                    raw.iter().map(|frame| frame.waveform.as_ptr()).collect();
                let original = raw.clone();
                let actual = pass3_smooth(raw, &global, 30, smoothing);
                assert_eq!(actual.len(), count);
                for (i, frame) in actual.iter().enumerate() {
                    assert_eq!(frame.waveform.as_ptr(), waveform_ptrs[i]);
                    assert_eq!(frame.waveform, original[i].waveform);
                    assert_eq!(frame.time, i as f32 / 30.0);
                    assert!(!frame.is_beat);
                    assert_eq!(frame.beat_intensity, 0.0);
                    assert_eq!(frame.beat_phase, 0.0);
                }
                for bin in 0..original[0].fft_bins.len() {
                    let values: Vec<_> = original.iter().map(|frame| frame.fft_bins[bin]).collect();
                    let peak = values.iter().copied().fold(1e-10, f32::max);
                    let (forward, backward) = reference_directions(&values, smoothing);
                    for i in 0..count {
                        assert_close(
                            actual[i].fft_bins[bin],
                            ((forward[i] + backward[i]) * 0.5 / peak).min(1.0),
                        );
                    }
                }
                for band in 0..4 {
                    let values: Vec<_> = original.iter().map(|frame| levels(frame)[band]).collect();
                    let (forward, backward) = reference_directions(&values, smoothing);
                    let peak = if band == 0 {
                        global.peak_rms
                    } else {
                        forward.iter().copied().fold(1e-10, f32::max)
                    };
                    for i in 0..count {
                        let frame = &actual[i];
                        let observed = [frame.rms, frame.bass, frame.mid, frame.high][band];
                        assert_close(observed, ((forward[i] + backward[i]) * 0.5 / peak).min(1.0));
                    }
                }
                let peak_centroid = original
                    .iter()
                    .map(|frame| frame.spectral_centroid)
                    .fold(1e-10, f32::max);
                let mut flux = vec![0.0; count];
                for i in 1..count {
                    flux[i] = original[i]
                        .fft_bins
                        .iter()
                        .zip(&original[i - 1].fft_bins)
                        .map(|(a, b)| (a - b).max(0.0))
                        .sum();
                }
                let peak_flux = flux.iter().copied().fold(1e-10, f32::max);
                for i in 0..count {
                    assert_close(
                        actual[i].spectral_centroid,
                        original[i].spectral_centroid / peak_centroid,
                    );
                    assert_close(actual[i].spectral_flux, flux[i] / peak_flux);
                }
            }
        }
    }

    #[test]
    fn beat_cursor_matches_full_search_at_boundaries_and_skipped_intervals() {
        for times in [
            vec![],
            vec![0.0],
            vec![0.0625, 0.125, 0.25, 0.25, 0.5, 0.8, 1.9],
        ] {
            for fps in [1, 8, 30, 59, 1000] {
                let mut tracker = BeatTracker::new(&times, fps);
                for frame in 0..=fps * 3 {
                    let time = frame as f32 / fps as f32;
                    let (is_beat, phase) = tracker.sample(time);
                    let expected = times
                        .iter()
                        .any(|&beat| (time - beat).abs() < 0.5 / fps as f32);
                    assert_eq!(is_beat, expected, "time={time}, fps={fps}");
                    let next = times.partition_point(|&beat| beat <= time);
                    let expected_phase = if times.is_empty() {
                        0.0
                    } else if next == 0 {
                        time / times[0]
                    } else if next == times.len() {
                        1.0
                    } else {
                        (time - times[next - 1]) / (times[next] - times[next - 1])
                    };
                    assert_close(phase, expected_phase);
                }
            }
        }
    }

    #[test]
    fn dynamics_capture_attacks_without_changing_the_smoothed_bands() {
        let mut raw = fixture_frames(60);
        for (i, frame) in raw.iter_mut().enumerate() {
            let hot = f32::from(i == 10);
            frame.fft_bins.fill(hot);
            frame.rms = hot * 0.5;
            frame.bass = hot;
            frame.sub_bass = 0.0;
            frame.low_mid = 0.0;
            frame.mid = hot * 0.000001;
            frame.upper_mid = 0.0;
            frame.presence = 0.0;
            frame.brilliance = 0.0;
        }
        let global = GlobalAnalysis {
            duration: 2.0,
            peak_rms: 0.5,
            beat_times: vec![1.0 / 3.0],
            tempo_bpm: 120.0,
        };
        let slow = pass3_smooth(raw.clone(), &global, 30, 0.99);
        let direct = pass3_smooth(raw, &global, 30, 0.0);
        assert!(slow[10].rms < 0.02);
        assert!(slow[9].fft_bins[0] > 0.0 && slow[11].fft_bins[0] > 0.0);
        assert!(slow[9].silent_spectrum && slow[11].silent_spectrum);
        assert!(!slow[10].silent_spectrum);
        assert!(slow[..10].iter().all(|f| f.dynamics == [0.0; 4]));
        let [bass, mid, high, level] = slow[10].dynamics;
        assert!(bass > 0.55 && level > 0.55 && mid < 0.01 && high == 0.0);
        assert_eq!(slow[59].dynamics, [0.0; 4]);
        for (a, b) in slow.iter().zip(&direct) {
            assert_eq!(a.dynamics, b.dynamics);
        }
    }

    #[test]
    fn dynamics_follow_wall_time_across_frame_rates() {
        let mut reference = None;
        for fps in [15, 30, 60, 120, 1000] {
            let mut dynamics = Dynamics::new([1.0; 4], fps);
            let mut attack = 0.0;
            let mut release = 0.0;
            for _ in 0..fps / 5 {
                attack = dynamics.sample([1.0; 4])[0];
            }
            for _ in 0..fps / 5 {
                release = dynamics.sample([0.0; 4])[0];
            }
            let (a, r) = *reference.get_or_insert((attack, release));
            assert_close(a, attack);
            assert!((r - release).abs() < 1e-5);
        }
    }

    #[test]
    fn silence_and_short_audio_stay_finite() {
        for samples in [Vec::new(), vec![0.0], vec![0.0; 48_000]] {
            let audio = AudioData {
                samples,
                sample_rate: 48_000,
            };
            let (_, frames) = analyze(&audio, 30, 0.85).unwrap();
            assert_eq!(
                frames.len(),
                frame_count(audio.samples.len(), 48_000, 30).unwrap()
            );
            for frame in frames {
                assert_eq!(frame.rms, 0.0);
                assert_eq!(frame.spectral_flux, 0.0);
                assert_eq!(frame.spectral_centroid, 0.0);
                assert!(frame.fft_bins.iter().all(|&value| value == 0.0));
                assert!(frame.waveform.iter().all(|&value| value == 0.0));
            }
        }
    }
}
