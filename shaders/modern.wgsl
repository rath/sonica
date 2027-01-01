// Shared contract and continuous, deterministic helpers for material templates.
// Kept self-contained because template #import directives are single-level.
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

struct SceneUniforms {
    background: vec4<f32>,
    foreground: vec4<f32>,
    accent: vec4<f32>,
    // Slow energy, integrated energy time, segment progress, cumulative beats.
    motion: vec4<f32>,
    // Impact, delayed response, integrated audio time, smooth onset count.
    rhythm: vec4<f32>,
    // Fast bass, mid, high and full-band envelopes.
    dynamics: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: FrameUniforms;
@group(0) @binding(1) var<storage, read> fft_bins: array<f32>;
@group(0) @binding(2) var<storage, read> waveform: array<f32>;
@group(0) @binding(5) var<uniform> scene: SceneUniforms;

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

const MODERN_PI: f32 = 3.14159265359;
const MODERN_TAU: f32 = 6.28318530718;

// WGSL pow has no defined result for a negative base, even for exponent 2.
fn square(x: f32) -> f32 {
    return x * x;
}

fn canvas(uv: vec2<f32>) -> vec2<f32> {
    return (uv - 0.5) * 2.0 * u.resolution / min(u.resolution.x, u.resolution.y);
}

fn turn(p: vec2<f32>, angle: f32) -> vec2<f32> {
    let c = cos(angle);
    let s = sin(angle);
    return vec2<f32>(c * p.x - s * p.y, s * p.x + c * p.y);
}

fn hash21(p: vec2<f32>) -> f32 {
    let seeded = p + vec2<f32>(scene.background.w % 4093.0, floor(scene.background.w / 4093.0));
    var q = fract(vec3<f32>(seeded.x, seeded.y, seeded.x) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

fn hash22(p: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(hash21(p), hash21(p + vec2<f32>(19.19, 83.17)));
}

fn noise2(p: vec2<f32>) -> f32 {
    let cell = floor(p);
    let local = fract(p);
    let weight = local * local * (3.0 - 2.0 * local);
    return mix(
        mix(hash21(cell), hash21(cell + vec2<f32>(1.0, 0.0)), weight.x),
        mix(hash21(cell + vec2<f32>(0.0, 1.0)), hash21(cell + vec2<f32>(1.0)), weight.x),
        weight.y
    );
}

fn fbm2(p: vec2<f32>) -> f32 {
    var q = p;
    var value = 0.0;
    var amplitude = 0.5;
    for (var octave = 0; octave < 4; octave++) {
        value += amplitude * noise2(q);
        q = turn(q, 0.53) * 2.03 + vec2<f32>(7.1, 13.7);
        amplitude *= 0.5;
    }
    return value;
}

fn box_distance(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half_size + radius;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

fn paper_background(p: vec2<f32>) -> vec3<f32> {
    // Static broad illumination leaves quiet negative space around the object.
    let light = 0.97 + 0.03 * exp(-dot(p - vec2<f32>(-0.6, -0.5), p - vec2<f32>(-0.6, -0.5)));
    return scene.background.rgb * light;
}

fn sample_spectrum(t: f32) -> f32 {
    let count = arrayLength(&fft_bins);
    let frequency = 25.0 * pow(640.0, clamp(t, 0.0, 1.0));
    let bin = frequency / max(u.sample_rate * 0.5, 1.0) * f32(count);
    let low = min(u32(bin), count - 1u);
    let high = min(low + 1u, count - 1u);
    let value = mix(fft_bins[low], fft_bins[high], fract(bin));
    return select(value, 0.0, bin >= f32(count));
}
