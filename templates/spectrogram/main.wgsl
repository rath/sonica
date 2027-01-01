// Spectrogram - retained FFT history scrolling from right to left.
// Each texture row is one completed audio-analysis frame. The CPU writes
// only the current row, so future spectra are never exposed.

struct FrameUniforms {
    resolution: vec2<f32>,
    time: f32,
    frame: u32,
    fps: f32,
    duration: f32,
    rms: f32,
    spectral_centroid: f32,
    spectral_flux: f32,
    beat_intensity: f32,
    beat_phase: f32,
    is_beat: f32,
    bass: f32,
    mid: f32,
    high: f32,
    sample_rate: f32,
};

@group(0) @binding(0) var<uniform> u: FrameUniforms;
@group(0) @binding(1) var<storage, read> fft_bins: array<f32>;
@group(0) @binding(2) var<storage, read> waveform: array<f32>;
@group(0) @binding(3) var fft_history: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOutput {
    var out: VertexOutput;
    let x = f32(i32(vertex_index) / 2) * 4.0 - 1.0;
    let y = f32(i32(vertex_index) % 2) * 4.0 - 1.0;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

// Inferno-like colormap
fn inferno(t: f32) -> vec3<f32> {
    let t_c = clamp(t, 0.0, 1.0);
    // Simplified inferno
    let r = clamp(1.5 * t_c - 0.1, 0.0, 1.0);
    let g = clamp(sin(t_c * 3.14159) * 0.9, 0.0, 1.0);
    let b = clamp(sin(t_c * 1.5708) * 0.8, 0.0, 1.0);

    if t_c < 0.33 {
        return vec3<f32>(t_c * 1.2, 0.0, t_c * 2.5);
    } else if t_c < 0.66 {
        let s = (t_c - 0.33) * 3.0;
        return vec3<f32>(0.4 + s * 0.6, s * 0.5, 0.83 - s * 0.83);
    } else {
        let s = (t_c - 0.66) * 3.0;
        return vec3<f32>(1.0, 0.5 + s * 0.5, s * 0.3);
    }
}

// Viridis-like colormap
fn viridis(t: f32) -> vec3<f32> {
    let t_c = clamp(t, 0.0, 1.0);
    if t_c < 0.25 {
        let s = t_c * 4.0;
        return vec3<f32>(0.267 + s * 0.01, 0.004 + s * 0.22, 0.329 + s * 0.14);
    } else if t_c < 0.5 {
        let s = (t_c - 0.25) * 4.0;
        return vec3<f32>(0.277 - s * 0.1, 0.224 + s * 0.22, 0.469 - s * 0.05);
    } else if t_c < 0.75 {
        let s = (t_c - 0.5) * 4.0;
        return vec3<f32>(0.177 + s * 0.35, 0.444 + s * 0.18, 0.419 - s * 0.14);
    } else {
        let s = (t_c - 0.75) * 4.0;
        return vec3<f32>(0.527 + s * 0.47, 0.624 + s * 0.22, 0.279 - s * 0.12);
    }
}

fn colormap(t: f32) -> vec3<f32> {
    if PARAM_COLOR_SCHEME == 1 {
        return viridis(t);
    } else if PARAM_COLOR_SCHEME == 2 {
        return vec3<f32>(clamp(t, 0.0, 1.0));
    }
    return inferno(t);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let dimensions = textureDimensions(fft_history);
    let freq_t = 1.0 - uv.y;
    let grid_lines = smoothstep(0.005, 0.0, abs(fract(freq_t * 10.0) - 0.5) - 0.48);
    let background = vec3<f32>(0.01, 0.01, 0.02) + vec3<f32>(0.02) * grid_lines;

    // Five seconds at normal speed. The oldest visible row must still be
    // retained in the bounded ring; faster frame rates can shorten the span.
    let span = min(5.0 * u.fps / PARAM_SCROLL_SPEED, f32(dimensions.y - 1u));
    // UVs address pixel centers: the rightmost center is 1 - 0.5 / width,
    // not 1. Without this offset narrow images skip the newest FFT frames.
    let pixels_from_right = max((1.0 - uv.x) * u.resolution.x - 0.5, 0.0);
    let age = u32(round(pixels_from_right / max(u.resolution.x - 1.0, 1.0) * span));
    if age > u.frame || age >= dimensions.y {
        return vec4<f32>(background, 1.0);
    }
    let row = (u.frame - age) % dimensions.y;

    // Keep a fixed 20 Hz–20 kHz axis across input sample rates. Frequencies
    // above the source Nyquist limit have no FFT data and stay blank.
    let frequency = 20.0 * pow(1000.0, freq_t);
    let bin_f = frequency / max(u.sample_rate * 0.5, 1.0) * f32(dimensions.x);
    let bin_lo = u32(floor(bin_f));
    if bin_lo >= dimensions.x {
        return vec4<f32>(background, 1.0);
    }
    let bin_hi = min(bin_lo + 1u, dimensions.x - 1u);
    let low = textureLoad(fft_history, vec2<i32>(i32(bin_lo), i32(row)), 0).r;
    let high = textureLoad(fft_history, vec2<i32>(i32(bin_hi), i32(row)), 0).r;
    let intensity = pow(max(mix(low, high, fract(bin_f)), 0.0), 0.6);
    return vec4<f32>(colormap(intensity), 1.0);
}
