// #import "modern.wgsl"

@group(0) @binding(3) var fft_history: texture_2d<f32>;

fn history_row(age: u32, bin: f32) -> f32 {
    let size = textureDimensions(fft_history);
    // Do not repeat the newest spectrum into history that never happened.
    if age > u.frame || age >= size.y || bin >= f32(size.x) {
        return 0.0;
    }
    let row = i32((u.frame - age) % size.y);
    let low = min(u32(bin), size.x - 1u);
    let high = min(low + 1u, size.x - 1u);
    return mix(
        textureLoad(fft_history, vec2<i32>(i32(low), row), 0).r,
        textureLoad(fft_history, vec2<i32>(i32(high), row), 0).r,
        fract(bin)
    );
}

fn spectrum_at(frequency_axis: f32, age: f32) -> f32 {
    let size = textureDimensions(fft_history);
    let bin = 25.0 * pow(640.0, clamp(frequency_axis, 0.0, 1.0))
        / max(u.sample_rate * 0.5, 1.0) * f32(size.x);
    let available = min(u.frame, size.y - 1u);
    let bounded_age = clamp(age, 0.0, f32(available));
    let low_age = u32(bounded_age);
    let high_age = min(low_age + 1u, available);
    return mix(history_row(low_age, bin), history_row(high_age, bin), fract(bounded_age));
}

fn spectrum_history(frequency_axis: f32, depth: f32) -> f32 {
    let size = textureDimensions(fft_history);
    // Grow the displayed window until the configured duration is available.
    // All positions address recorded rows, even at the beginning of a clip.
    let span = min(min(PARAM_HISTORY_SECONDS * u.fps, f32(size.y - 1u)), f32(u.frame));
    let age = clamp(depth, 0.0, 1.0) * span;
    // Reconstruct a smooth relief from broad log-frequency bands and stable
    // recording-time knots. Raw FFT-bin detail otherwise makes contour lines
    // shimmer even after modest blur, especially at small output resolutions.
    let frequency_cell = clamp(frequency_axis, 0.0, 1.0) * 18.0;
    let f0 = floor(frequency_cell) / 18.0;
    let f1 = min(f0 + 1.0 / 18.0, 1.0);
    let fx = smoothstep(0.0, 1.0, fract(frequency_cell));
    let stride = max(u.fps * 0.3, 1.0);
    let recording_frame = max(f32(u.frame) - age, 0.0);
    let frame0 = floor(recording_frame / stride) * stride;
    let frame1 = min(frame0 + stride, f32(u.frame));
    let ty = smoothstep(0.0, 1.0, clamp((recording_frame - frame0) / max(frame1 - frame0, 1.0), 0.0, 1.0));
    let age0 = f32(u.frame) - frame0;
    let age1 = f32(u.frame) - frame1;
    let lower = mix(band_at(f0, age0), band_at(f1, age0), fx);
    let upper = mix(band_at(f0, age1), band_at(f1, age1), fx);
    return pow(max(mix(lower, upper, ty), 0.0), 0.8);
}

fn band_at(frequency_axis: f32, age: f32) -> f32 {
    return (spectrum_at(frequency_axis - 0.018, age)
        + 2.0 * spectrum_at(frequency_axis, age)
        + spectrum_at(frequency_axis + 0.018, age)) * 0.25;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let p = canvas(in.uv);
    let aspect = u.resolution.x / u.resolution.y;
    let q = turn(p, -0.12 / max(aspect, 1.0 / aspect));
    let extent = u.resolution / min(u.resolution.x, u.resolution.y) * 0.72;
    let local = q / extent;
    let t = scene.motion.y * 0.055;
    let warp = fbm2(local * 1.5 + vec2<f32>(0.0, t));
    let freq = local.x * 0.43 + 0.5 + (warp - 0.5) * 0.09;
    let depth = local.y * 0.43 + 0.5;
    let spectrum = spectrum_history(freq, depth);
    // A quiet foundational surface keeps rests legible; recorded sound adds
    // the ridges rather than controlling an unrelated looping animation.
    let foundation = 0.19 * sin(local.x * 2.4 + warp * 2.1)
        + 0.14 * cos(local.y * 2.8 - local.x * 0.65)
        + 0.17 * warp;
    let elevation = foundation + spectrum * PARAM_RELIEF * 0.3;

    let pixel = 2.0 / min(u.resolution.x, u.resolution.y);
    let gradient = vec2<f32>(dpdx(elevation), dpdy(elevation)) / pixel;
    let normal = normalize(vec3<f32>(-gradient * 0.42, 1.0));
    let light = normalize(vec3<f32>(-0.5, -0.7, 1.3));
    let diffuse = 0.52 + 0.48 * max(dot(normal, light), 0.0);
    let level = elevation * f32(PARAM_CONTOURS);
    let width = max(fwidth(level), 0.001);
    let contour = 1.0 - smoothstep(width * 0.35, width * 1.2, abs(fract(level + 0.5) - 0.5));
    let major_level = level / 4.0;
    let major_width = max(fwidth(major_level), 0.001);
    let major_contour = 1.0 - smoothstep(major_width * 0.5, major_width * 1.5, abs(fract(major_level + 0.5) - 0.5));
    let crest = smoothstep(0.2, 0.64, spectrum);
    var surface = mix(scene.background.rgb, scene.accent.rgb, 0.06 + 0.2 * crest);
    surface *= diffuse;
    surface = mix(surface, scene.foreground.rgb, contour * 0.34);
    surface = mix(surface, scene.accent.rgb, major_contour * 0.55);

    let edge = box_distance(q, extent, 0.13);
    let coverage = 1.0 - smoothstep(-pixel, pixel, edge);
    let shadow_edge = box_distance(q - vec2<f32>(0.028, 0.045), extent, 0.13);
    let shadow = exp(-max(shadow_edge, 0.0) * 23.0) * 0.095;
    var color = paper_background(p) * (1.0 - shadow);
    color = mix(color, surface, coverage);
    return vec4<f32>(max(color, vec3<f32>(0.0)), 1.0);
}
