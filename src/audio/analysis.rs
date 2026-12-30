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
    anyhow::ensure!(frames <= u128::from(u32::MAX), "Frame count exceeds shader index range");
    Ok(frames as usize)
}

pub fn analyze(audio: &AudioData, fps: u32, smoothing: f32) -> Result<(GlobalAnalysis, Vec<SmoothedFrame>)> {
    let samples = &audio.samples;
    let sr = audio.sample_rate;
    let total_frames = frame_count(samples.len(), sr, fps)?;
    let duration = samples.len() as f32 / sr as f32;

    log::info!("Pass 1: Global analysis...");
    let global = pass1_global(samples, sr, duration);

    log::info!("Pass 2: Per-frame FFT ({} frames)...", total_frames);
    let raw_frames = pass2_per_frame(samples, sr, fps, total_frames);

    log::info!("Pass 3: Smoothing & normalization (smoothing={:.2})...", smoothing);
    let smoothed = pass3_smooth(&raw_frames, &global, fps, duration, smoothing);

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
        peak_rms, beat_times.len(), tempo_bpm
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
        let local_mean: f32 = flux_values[start..end].iter().map(|(_, f)| f).sum::<f32>()
            / (end - start) as f32;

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
    raw: &[FrameFeatures],
    global: &GlobalAnalysis,
    fps: u32,
    _duration: f32,
    smoothing: f32,
) -> Vec<SmoothedFrame> {
    if raw.is_empty() {
        return Vec::new();
    }

    let n = raw.len();
    let num_bins = raw[0].fft_bins.len();

    // Compute spectral flux sequentially
    let mut flux_values: Vec<f32> = vec![0.0; n];
    for i in 1..n {
        let flux: f32 = raw[i]
            .fft_bins
            .iter()
            .zip(raw[i - 1].fft_bins.iter())
            .map(|(cur, prev)| (cur - prev).max(0.0))
            .sum();
        flux_values[i] = flux;
    }

    // Find peaks for normalization
    let peak_rms = global.peak_rms.max(1e-10);
    let peak_flux = flux_values.iter().copied().fold(0.0f32, f32::max).max(1e-10);
    let max_centroid = raw
        .iter()
        .map(|f| f.spectral_centroid)
        .fold(0.0f32, f32::max)
        .max(1e-10);

    // Find peak per FFT bin for normalization
    let mut peak_bins = vec![1e-10f32; num_bins];
    for frame in raw {
        for (i, &val) in frame.fft_bins.iter().enumerate() {
            peak_bins[i] = peak_bins[i].max(val);
        }
    }

    // Bidirectional EMA smoothing
    let alpha = 1.0 - smoothing; // smoothing=0.85 → alpha=0.15 (default behavior)

    // Forward pass
    let mut forward_bins: Vec<Vec<f32>> = vec![vec![0.0; num_bins]; n];
    let mut forward_rms = vec![0.0f32; n];
    let mut forward_bass = vec![0.0f32; n];
    let mut forward_mid = vec![0.0f32; n];
    let mut forward_high = vec![0.0f32; n];

    forward_bins[0] = raw[0].fft_bins.clone();
    forward_rms[0] = raw[0].rms;
    forward_bass[0] = raw[0].sub_bass + raw[0].bass;
    forward_mid[0] = raw[0].low_mid + raw[0].mid;
    forward_high[0] = raw[0].upper_mid + raw[0].presence + raw[0].brilliance;

    for i in 1..n {
        let (previous_rows, current_rows) = forward_bins.split_at_mut(i);
        let previous = &previous_rows[i - 1];
        let current = &mut current_rows[0];
        for ((output, &input), &previous_value) in current
            .iter_mut()
            .zip(&raw[i].fft_bins)
            .zip(previous)
        {
            *output = alpha * input + (1.0 - alpha) * previous_value;
        }
        forward_rms[i] = alpha * raw[i].rms + (1.0 - alpha) * forward_rms[i - 1];
        let bass_val = raw[i].sub_bass + raw[i].bass;
        let mid_val = raw[i].low_mid + raw[i].mid;
        let high_val = raw[i].upper_mid + raw[i].presence + raw[i].brilliance;
        forward_bass[i] = alpha * bass_val + (1.0 - alpha) * forward_bass[i - 1];
        forward_mid[i] = alpha * mid_val + (1.0 - alpha) * forward_mid[i - 1];
        forward_high[i] = alpha * high_val + (1.0 - alpha) * forward_high[i - 1];
    }

    // Backward pass
    let mut backward_bins: Vec<Vec<f32>> = vec![vec![0.0; num_bins]; n];
    let mut backward_rms = vec![0.0f32; n];
    let mut backward_bass = vec![0.0f32; n];
    let mut backward_mid = vec![0.0f32; n];
    let mut backward_high = vec![0.0f32; n];

    backward_bins[n - 1] = raw[n - 1].fft_bins.clone();
    backward_rms[n - 1] = raw[n - 1].rms;
    backward_bass[n - 1] = raw[n - 1].sub_bass + raw[n - 1].bass;
    backward_mid[n - 1] = raw[n - 1].low_mid + raw[n - 1].mid;
    backward_high[n - 1] = raw[n - 1].upper_mid + raw[n - 1].presence + raw[n - 1].brilliance;

    for i in (0..n - 1).rev() {
        let (current_rows, following_rows) = backward_bins.split_at_mut(i + 1);
        let current = &mut current_rows[i];
        let following = &following_rows[0];
        for ((output, &input), &following_value) in current
            .iter_mut()
            .zip(&raw[i].fft_bins)
            .zip(following)
        {
            *output = alpha * input + (1.0 - alpha) * following_value;
        }
        backward_rms[i] = alpha * raw[i].rms + (1.0 - alpha) * backward_rms[i + 1];
        let bass_val = raw[i].sub_bass + raw[i].bass;
        let mid_val = raw[i].low_mid + raw[i].mid;
        let high_val = raw[i].upper_mid + raw[i].presence + raw[i].brilliance;
        backward_bass[i] = alpha * bass_val + (1.0 - alpha) * backward_bass[i + 1];
        backward_mid[i] = alpha * mid_val + (1.0 - alpha) * backward_mid[i + 1];
        backward_high[i] = alpha * high_val + (1.0 - alpha) * backward_high[i + 1];
    }

    // Peak values for band normalization
    let peak_bass = forward_bass.iter().copied().fold(0.0f32, f32::max).max(1e-10);
    let peak_mid = forward_mid.iter().copied().fold(0.0f32, f32::max).max(1e-10);
    let peak_high = forward_high.iter().copied().fold(0.0f32, f32::max).max(1e-10);

    // Beat tracking
    let beat_decay = 0.9f32.powf(1.0 / fps as f32 * 10.0); // ~100ms decay

    let mut beat_intensity = 0.0f32;
    let mut frames: Vec<SmoothedFrame> = Vec::with_capacity(n);

    for i in 0..n {
        let time = i as f32 / fps as f32;

        // Check if this frame is on a beat
        let is_beat = global.beat_times.iter().any(|&bt| {
            let frame_time = time;
            (frame_time - bt).abs() < 0.5 / fps as f32
        });

        if is_beat {
            beat_intensity = 1.0;
        } else {
            beat_intensity *= beat_decay;
        }

        // Beat phase
        let beat_phase = compute_beat_phase(time, &global.beat_times);

        // Average forward + backward, then normalize
        let smoothed_bins: Vec<f32> = (0..num_bins)
            .map(|j| {
                let avg = (forward_bins[i][j] + backward_bins[i][j]) * 0.5;
                (avg / peak_bins[j]).min(1.0)
            })
            .collect();

        let rms = ((forward_rms[i] + backward_rms[i]) * 0.5 / peak_rms).min(1.0);
        let bass = ((forward_bass[i] + backward_bass[i]) * 0.5 / peak_bass).min(1.0);
        let mid = ((forward_mid[i] + backward_mid[i]) * 0.5 / peak_mid).min(1.0);
        let high = ((forward_high[i] + backward_high[i]) * 0.5 / peak_high).min(1.0);

        let spectral_centroid = (raw[i].spectral_centroid / max_centroid).min(1.0);
        let spectral_flux = (flux_values[i] / peak_flux).min(1.0);

        frames.push(SmoothedFrame {
            fft_bins: smoothed_bins,
            bass,
            mid,
            high,
            rms,
            spectral_centroid,
            spectral_flux,
            beat_intensity,
            beat_phase,
            is_beat,
            waveform: raw[i].waveform.clone(),
            time,
        });
    }

    frames
}

fn compute_beat_phase(time: f32, beat_times: &[f32]) -> f32 {
    if beat_times.is_empty() {
        return 0.0;
    }

    // Find surrounding beats
    let idx = beat_times.partition_point(|&bt| bt <= time);

    if idx == 0 {
        // Before first beat
        if beat_times[0] > 0.0 {
            return (time / beat_times[0]).min(1.0);
        }
        return 0.0;
    }

    if idx >= beat_times.len() {
        // After last beat
        return 1.0;
    }

    let prev = beat_times[idx - 1];
    let next = beat_times[idx];
    let interval = next - prev;

    if interval > 0.0 {
        (time - prev) / interval
    } else {
        0.0
    }
}

fn hann_window(size: usize) -> Vec<f32> {
    (0..size)
        .map(|i| {
            0.5 * (1.0 - (2.0 * std::f32::consts::PI * i as f32 / (size - 1) as f32).cos())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::frame_count;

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
}
