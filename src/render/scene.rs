//! Art direction and musical motion, independent of the legacy shader ABI.
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};

use crate::audio::features::SmoothedFrame;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SceneUniforms {
    /// Linear RGB; w carries a reproducible, exactly representable seed.
    pub background: [f32; 4],
    pub foreground: [f32; 4],
    pub accent: [f32; 4],
    /// Slow energy, integrated motion time, section progress, beat count.
    pub motion: [f32; 4],
    /// Impact, delayed response, level-driven time, continuous beat travel.
    pub rhythm: [f32; 4],
    /// Fast bass, mid, high and RMS envelopes.
    pub dynamics: [f32; 4],
}

impl Default for SceneUniforms {
    fn default() -> Self {
        Palette::parse("ivory").unwrap().uniforms(7, [0.0; 4])
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    colors: [[f32; 3]; 3],
}

impl Palette {
    pub fn text_color(self) -> [u8; 4] {
        let encode = |value: f32| {
            let srgb = if value <= 0.0031308 {
                value * 12.92
            } else {
                1.055 * value.powf(1.0 / 2.4) - 0.055
            };
            (srgb * 255.0).round() as u8
        };
        [
            encode(self.colors[1][0]),
            encode(self.colors[1][1]),
            encode(self.colors[1][2]),
            220,
        ]
    }
    pub fn parse(spec: &str) -> Result<Self> {
        let colors = match spec {
            "ivory" => ["#F3EFE6", "#192A3A", "#365BD8"],
            "dusk" => ["#141824", "#DAE4EE", "#E8A19A"],
            "ember" => ["#F1E5D5", "#33282A", "#D94F30"],
            "lagoon" => ["#E9F1EC", "#183D42", "#328C8A"],
            "mono" => ["#F2F1ED", "#202124", "#757575"],
            custom => {
                let parts: Vec<_> = custom.split(',').map(str::trim).collect();
                anyhow::ensure!(parts.len() == 3,
                    "Unknown palette '{spec}'. Use ivory, dusk, ember, lagoon, mono, or three #RRGGBB colors (background,foreground,accent)");
                [parts[0], parts[1], parts[2]]
            }
        };
        Ok(Self {
            colors: [
                parse_color(colors[0])?,
                parse_color(colors[1])?,
                parse_color(colors[2])?,
            ],
        })
    }

    pub fn uniforms(self, seed: u32, motion: [f32; 4]) -> SceneUniforms {
        let rgba = |i: usize| [self.colors[i][0], self.colors[i][1], self.colors[i][2], 1.0];
        let mut background = rgba(0);
        // Integer arithmetic mixes all 32 seed bits before conversion to f32.
        let mixed = seed.wrapping_mul(0x9e3779b9) ^ seed.rotate_left(13);
        background[3] = (mixed & 0x00ff_ffff) as f32;
        SceneUniforms {
            background,
            foreground: rgba(1),
            accent: rgba(2),
            motion,
            rhythm: [0.0; 4],
            dynamics: [0.0; 4],
        }
    }
}

fn parse_color(value: &str) -> Result<[f32; 3]> {
    let hex = value.strip_prefix('#').unwrap_or(value);
    anyhow::ensure!(
        hex.len() == 6 && hex.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid palette color '{value}': expected #RRGGBB"
    );
    let rgb = u32::from_str_radix(hex, 16).context("Invalid palette color")?;
    let linear = |shift: u32| {
        let c = ((rgb >> shift) & 255u32) as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Ok([linear(16), linear(8), linear(0)])
}

/// Evaluate each detected attack at its audio timestamp, even between video
/// frames. The two pulse shapes peak at different times. The integral of
/// the third shape advances one unit per onset without a hard phase reset.
pub struct Rhythm<'a> {
    onsets: &'a [f32],
    settled: usize,
    elapsed: f64,
    dt: f64,
}

impl<'a> Rhythm<'a> {
    pub fn new(onsets: &'a [f32], fps: u32) -> Self {
        Self {
            onsets,
            settled: 0,
            elapsed: 0.0,
            dt: 1.0 / f64::from(fps.max(1)),
        }
    }

    pub fn sample(&mut self, time: f32, level: f32) -> [f32; 4] {
        // Once the slowest tail falls below 0.001 the whole beat is carried
        // by the integer count. Work stays bounded even for long recordings.
        while self.settled < self.onsets.len() && time - self.onsets[self.settled] >= 1.5 {
            self.settled += 1;
        }
        let mut hit = 0.0f32;
        let mut follow = 0.0f32;
        let mut travel = self.settled as f32;
        for onset in &self.onsets[self.settled..] {
            let age = time - onset;
            if age < 0.0 {
                break;
            }
            let pulse = |x: f32| x * (1.0 - x).exp();
            hit = hit.max(pulse(age / 0.045));
            follow = follow.max(pulse(age / 0.14));
            let t = age / 0.075;
            travel += 1.0 - (1.0 + t) * (-t).exp();
        }
        let elapsed = self.elapsed as f32;
        self.elapsed += self.dt * f64::from(1.85 * level);
        [hit, follow, elapsed, travel]
    }
}

/// Offline analysis adds a slower timescale without changing audio features.
/// Sections are energy-change heuristics, not semantic verse/chorus labels.
pub struct VisualTimeline {
    motion: Vec<[f32; 4]>,
    novelty: Vec<f32>,
}

impl VisualTimeline {
    pub fn new(frames: &[SmoothedFrame], fps: u32) -> Self {
        let n = frames.len();
        if n == 0 {
            return Self {
                motion: Vec::new(),
                novelty: Vec::new(),
            };
        }
        let dt = 1.0 / fps.max(1) as f64;
        let alpha = (1.0 - (-dt / 1.5).exp()) as f32;
        let mut motion = vec![[0.0; 4]; n];
        let mut energy = frames[0].rms;
        for (value, frame) in motion.iter_mut().zip(frames) {
            energy += alpha * (frame.rms - energy);
            value[0] = energy;
        }
        energy = frames[n - 1].rms;
        for (value, frame) in motion.iter_mut().zip(frames).rev() {
            energy += alpha * (frame.rms - energy);
            value[0] = 0.5 * (value[0] + energy);
        }

        let radius = (fps as usize / 2).max(1);
        let mut novelty = vec![0.0; n];
        for (i, value) in novelty.iter_mut().enumerate() {
            let before = motion[i.saturating_sub(radius)][0];
            let after = motion[(i + radius).min(n - 1)][0];
            *value = (after - before).abs()
                + frames[i].spectral_flux * 0.15
                + f32::from(frames[i].is_beat) * 0.025;
        }
        let mut integrated = 0.0;
        let mut beats = 0u32;
        for (value, frame) in motion.iter_mut().zip(frames) {
            if frame.is_beat {
                beats += 1;
            }
            value[1] = integrated as f32;
            value[3] = beats as f32;
            integrated += dt * (0.12 + f64::from(value[0]) * 0.88);
        }
        let mut timeline = Self { motion, novelty };
        let section_count = (n as f64 / (12.0 * f64::from(fps.max(1)))).ceil() as usize;
        let boundaries = timeline.boundaries(section_count.max(1), fps);
        for pair in boundaries.windows(2) {
            let length = (pair[1] - pair[0]).max(1) as f32;
            for (offset, motion) in timeline.motion[pair[0]..pair[1]].iter_mut().enumerate() {
                motion[2] = offset as f32 / length;
            }
        }
        timeline
    }

    pub fn motion(&self, frame: usize) -> [f32; 4] {
        self.motion[frame]
    }

    /// Keep all slots represented; snap near equal divisions to stronger
    /// changes only when the audio supplies evidence. Silence stays even.
    pub fn boundaries(&self, count: usize, fps: u32) -> Vec<usize> {
        let n = self.motion.len();
        if n == 0 {
            return vec![0];
        }
        let count = count.max(1).min(n);
        let radius = (n / count / 5).min(fps as usize * 2);
        let mut ends = vec![0];
        for slot in 1..count {
            let target = slot * n / count;
            let lo = target.saturating_sub(radius).max(ends[slot - 1] + 1);
            let hi = (target + radius).min(n - (count - slot));
            let mut best = target.clamp(lo, hi);
            let mut score = self.novelty[best];
            for (offset, novelty) in self.novelty[lo..=hi].iter().enumerate() {
                let i = lo + offset;
                let penalty = i.abs_diff(target) as f32 / radius.max(1) as f32 * 0.04;
                let candidate = novelty - penalty;
                if candidate > score + 0.005 {
                    best = i;
                    score = candidate;
                }
            }
            ends.push(best);
        }
        ends.push(n);
        ends
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(n: usize, fps: u32, level: f32) -> Vec<SmoothedFrame> {
        (0..n)
            .map(|i| SmoothedFrame {
                dynamics: [level; 4],
                fft_bins: vec![],
                silent_spectrum: level == 0.0,
                bass: level,
                mid: level,
                high: level,
                rms: level,
                spectral_centroid: 0.0,
                spectral_flux: 0.0,
                beat_intensity: 0.0,
                beat_phase: 0.0,
                is_beat: false,
                waveform: vec![],
                time: i as f32 / fps as f32,
            })
            .collect()
    }

    #[test]
    fn palettes_validate_and_decode_srgb() {
        for name in ["ivory", "dusk", "ember", "lagoon", "mono"] {
            Palette::parse(name).unwrap();
        }
        let p = Palette::parse("#808080,000000,FFFFFF")
            .unwrap()
            .uniforms(7, [0.0; 4]);
        assert!((p.background[0] - 0.21586).abs() < 0.00001);
        assert_eq!(p.foreground[..3], [0.0; 3]);
        assert_eq!(p.accent[..3], [1.0; 3]);
        for bad in [
            "unknown",
            "#fff,#000,#abc",
            "NaN,0,1",
            "#000000,#ffffff",
            "ffffff,zzzzzz,ffffff",
        ] {
            assert!(Palette::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(std::mem::size_of::<SceneUniforms>(), 96);
        assert_eq!(std::mem::offset_of!(SceneUniforms, motion), 48);
        assert_eq!(std::mem::offset_of!(SceneUniforms, rhythm), 64);
        assert_eq!(std::mem::offset_of!(SceneUniforms, dynamics), 80);
    }

    #[test]
    fn attacks_lead_follow_through_and_do_not_reset_travel() {
        let mut rhythm = Rhythm::new(&[0.25, 0.55, 0.67], 30);
        assert_eq!(rhythm.sample(0.24, 0.0), [0.0; 4]);
        let hit = rhythm.sample(0.295, 0.0);
        assert!(hit[0] > 0.99 && hit[1] < 0.7);
        let follow = rhythm.sample(0.39, 0.0);
        assert!(follow[0] < 0.4 && follow[1] > 0.99);
        let mut previous = follow[3];
        for i in 40..300 {
            let [hit, tail, elapsed, travel] = rhythm.sample(i as f32 / 100.0, 0.0);
            assert!((0.0..=1.0).contains(&hit) && (0.0..=1.0).contains(&tail));
            assert_eq!(elapsed, 0.0);
            assert!(travel >= previous && travel - previous < 0.1);
            previous = travel;
        }
        assert_eq!(rhythm.sample(3.0, 0.0), [0.0, 0.0, 0.0, 3.0]);
    }

    #[test]
    fn motion_preserves_subframe_beats_and_stops_with_the_sound() {
        for fps in [1, 15, 24, 30, 60, 120, 1000] {
            let mut rhythm = Rhythm::new(&[0.05, 0.35, 0.71], fps);
            for i in 0..fps * 3 {
                rhythm.sample(i as f32 / fps as f32, if i < fps { 1.0 } else { 0.0 });
            }
            assert_eq!(rhythm.sample(3.0, 0.0), [0.0, 0.0, 1.85, 3.0]);
        }
    }

    #[test]
    fn motion_integrates_in_seconds_and_silence_preserves_even_slots() {
        let a = VisualTimeline::new(&frames(601, 60, 0.5), 60);
        let b = VisualTimeline::new(&frames(301, 30, 0.5), 30);
        assert!((a.motion(600)[1] - b.motion(300)[1]).abs() < 0.0001);
        let silence = VisualTimeline::new(&frames(30, 10, 0.0), 10);
        assert_eq!(
            silence.boundaries(15, 10),
            (0..=15).map(|i| i * 2).collect::<Vec<_>>()
        );
        assert_eq!(silence.boundaries(100, 10).len(), 31);
        assert!(silence
            .motion
            .iter()
            .flatten()
            .all(|value| value.is_finite()));
    }

    #[test]
    fn changes_attract_boundaries_without_empty_slots() {
        let mut input = frames(240, 10, 0.2);
        input[125].spectral_flux = 1.0;
        input[125].is_beat = true;
        let timeline = VisualTimeline::new(&input, 10);
        assert_eq!(timeline.boundaries(2, 10), vec![0, 125, 240]);
        assert_eq!(timeline.motion(124)[3], 0.0);
        assert_eq!(timeline.motion(125)[3], 1.0);
        assert_eq!(VisualTimeline::new(&[], 30).boundaries(4, 30), vec![0]);
    }
}
