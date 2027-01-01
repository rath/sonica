// #import "modern.wgsl"
@group(0) @binding(3) var fft_history: texture_2d<f32>;

// Interpolate broad log-spaced knots in the recorded FFT. The last knot
// stays inside the decoded audio's Nyquist limit, including speech inputs.
fn spectrum_knot(band: f32, time: f32) -> f32 {
    let size = textureDimensions(fft_history);
    let nyquist = max(u.sample_rate * 0.5, 1.0);
    let hz = min(nyquist, 38.0) * pow(clamp(nyquist / 38.0, 1.0, 368.0), band);
    let bin = min(u32(hz * f32(size.x) / nyquist + 0.5), size.x - 1u);
    let oldest = u.frame - min(u.frame, size.y - 1u);
    let lo = clamp(u32(time), oldest, u.frame);
    let hi = min(lo + 1u, u.frame);
    let a = textureLoad(fft_history, vec2<i32>(i32(bin), i32(lo % size.y)), 0).r;
    let b = textureLoad(fft_history, vec2<i32>(i32(bin), i32(hi % size.y)), 0).r;
    return mix(a, b, fract(time));
}

fn recorded_height(band: f32, recorded: f32) -> f32 {
    // Anchor to recording time. Fixed knots slide between rows as history
    // advances, so peaks do not snap to a different FFT on every draw.
    let stride = max(1.0, u.fps * 0.12);
    let t0 = floor(recorded / stride) * stride;
    let t1 = min(t0 + stride, f32(u.frame));
    let blend = smoothstep(0.0, max(1.0, t1 - t0), recorded - t0);
    return mix(spectrum_knot(band, t0), spectrum_knot(band, t1), blend);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let background = paper_background(canvas(uv));
    let light = scene.background.rgb;
    let dark = scene.foreground.rgb;
    let blue = scene.accent.rgb;
    let pixel = 1.0 / u.resolution.y;
    let phase = scene.rhythm.z * 1.8 + scene.rhythm.w * 0.48;
    let seed = hash21(vec2<f32>(7.1, 2.0)) * MODERN_TAU;
    let turntable = sin(phase * 0.32 + seed);
    let available = min(u.frame, textureDimensions(fft_history).y - 1u);
    let span = min(PARAM_HISTORY_SECONDS * u.fps, f32(available));
    let portrait = clamp(1.0 - u.resolution.x / u.resolution.y, 0.0, 0.5);
    // A live crest runs across the foreground, followed by a delayed swell.
    // Older rows recede into the distance, retaining their actual spectra.
    let pressure = scene.rhythm.x * (0.55 + 0.45 * scene.dynamics.x);
    let body = 0.6 * scene.dynamics.x + 0.4 * scene.dynamics.w;
    let bottom = 0.845 + portrait * 0.07;
    let y = uv.y - (uv.x - 0.5) * turntable * 0.11;
    let line_width = max(0.0018, pixel * 0.58);
    var color = vec3<f32>(0.0);
    var remaining = 1.0;
    // Front to back. A fully covered pixel needs no further history reads.
    // The far rows narrow faster than their centers shift on either side.
    let aa = max(pixel, 0.00085);
    let bottom_mask = 1.0 - smoothstep(bottom + 0.032 - aa, bottom + 0.032 + aa, y);
    for (var row = 0; row < PARAM_CONTOURS; row++) {
        let z = f32(row) / f32(PARAM_CONTOURS - 1);
        let base = bottom - (0.54 + portrait * 0.15) * z;
        let width = 0.422 - z * 0.14 + portrait * 0.052;
        let center = 0.5 + (z - 0.3) * turntable * 0.135;
        let x = (uv.x - center) / width;
        if abs(x) >= 1.0 || bottom_mask <= 0.0 {
            break;
        }
        let edge = 1.0 - smoothstep(0.63, 1.0, abs(x));
        let falloff = edge * (1.0 - z * 0.36);
        if y + aa + line_width < base - 0.425 * falloff {
            continue;
        }
        let freq = clamp(x * 0.5 + 0.5, 0.0, 1.0) * 16.0;
        let recorded = max(f32(u.frame) - z * z * span, 0.0);
        let a = recorded_height(floor(freq) / 16.0, recorded);
        let b = recorded_height(min(floor(freq) + 1.0, 16.0) / 16.0, recorded);
        let spectrum = mix(a, b, smoothstep(0.0, 1.0, fract(freq)));
        let wave = 0.5 + 0.5 * sin(4.4 * x + z * 7.0 - phase + seed);
        let shoulder = 0.5 + 0.5 * cos(7.5 * x - z * 10.0 + phase * 0.73);
        let front = exp(-square(z / 0.19)) * pressure;
        let wake = exp(-square((z - 0.31) / 0.19)) * scene.rhythm.y;
        let elevation = (0.065 + body * 0.175) * wave + shoulder * 0.048
            + front * 0.16 * shoulder + wake * 0.14 * wave + sqrt(spectrum) * 0.22;
        let height = min(elevation * PARAM_RELIEF, 0.425) * falloff;
        let d = y - base + height;
        let mask = (1.0 - smoothstep(1.0 - 2.0 / u.resolution.x, 1.0, abs(x)))
            * smoothstep(-aa, aa, d + line_width);
        let contour = 1.0 - smoothstep(line_width, line_width + aa, abs(d));
        let crest = smoothstep(0.045, 0.25, height);
        let pigment = mix(dark, blue, 0.22 + 0.78 * wave);
        let wash = smoothstep(0.01, 0.16, height) * (1.0 - z * 0.57);
        let body_ink = mix(pigment, dark, smoothstep(0.0, 0.26, d) * 0.85);
        let face = mix(light, body_ink, 0.04 + wash * 0.96);
        let stroke = mix(pigment, light, crest);
        color += remaining * mask * mix(face, stroke, contour);
        remaining *= 1.0 - mask;
        if remaining < 0.001 {
            break;
        }
    }
    return vec4<f32>(mix(background, color + background * remaining, bottom_mask), 1.0);
}
