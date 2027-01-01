// #import "modern.wgsl"

@group(0) @binding(4) var poster_text: texture_2d<f32>;

// The guard band belongs to the mask, so samples outside the title always
// remain transparent instead of repeating the last glyph at an edge.
fn poster_coverage(uv: vec2<f32>) -> f32 {
    if any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) {
        return 0.0;
    }
    let dimensions = vec2<i32>(textureDimensions(poster_text));
    let pixel = uv * vec2<f32>(dimensions) - 0.5;
    let base = vec2<i32>(floor(pixel));
    let weight = fract(pixel);
    let edge = dimensions - vec2<i32>(1);
    let a = textureLoad(poster_text, clamp(base, vec2<i32>(0), edge), 0).r;
    let b = textureLoad(poster_text, clamp(base + vec2<i32>(1, 0), vec2<i32>(0), edge), 0).r;
    let c = textureLoad(poster_text, clamp(base + vec2<i32>(0, 1), vec2<i32>(0), edge), 0).r;
    let d = textureLoad(poster_text, clamp(base + vec2<i32>(1), vec2<i32>(0), edge), 0).r;
    return mix(mix(a, b, weight.x), mix(c, d, weight.x), weight.y);
}

fn poster_rect(uv: vec2<f32>, low: vec2<f32>, high: vec2<f32>) -> f32 {
    let distance = max(low - uv, uv - high);
    let pixels = distance * u.resolution;
    return 1.0 - smoothstep(-0.65, 0.65, max(pixels.x, pixels.y));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let portrait = u.resolution.y > u.resolution.x;
    let paper = scene.background.rgb;
    let ink = scene.foreground.rgb;
    let accent = scene.accent.rgb;
    let motion = PARAM_MOTION;
    let energy = clamp(scene.motion.x, 0.0, 1.0);
    let phrase = sin(scene.motion.z * MODERN_PI);
    let pulse = clamp(u.beat_intensity, 0.0, 1.0);
    let drift = scene.motion.y * 0.42;
    var color = paper;

    // A restrained top rule and a moving accent tab establish the page grid.
    let margin = 0.08;
    let top_rule = poster_rect(uv, vec2<f32>(margin, 0.074), vec2<f32>(1.0 - margin, 0.076));
    color = mix(color, ink, top_rule * 0.75);
    let tab_width = 0.10 + 0.055 * energy * motion;
    let tab_x = 0.5 - tab_width * 0.5 + 0.14 * sin(drift) * motion;
    let tab = poster_rect(uv, vec2<f32>(tab_x, 0.058), vec2<f32>(tab_x + tab_width, 0.092));
    color = mix(color, accent, tab);

    // The mask rectangle mirrors poster.rs. A gentle baseline-dependent
    // width/shear change makes the actual title elastic while retaining its
    // readability. Transform the sampling coordinates, not a duplicate title.
    let title_top = select(0.13, 0.12, portrait);
    let title_height = select(0.44, 0.54, portrait);
    var title_uv = (uv - vec2<f32>(margin, title_top)) / vec2<f32>(0.84, title_height);
    let expansion = 1.0 + motion * (0.028 * pulse + 0.020 * sin(drift + title_uv.y * 1.8));
    let shear = motion * 0.016 * sin(drift * 0.7) * (title_uv.y - 0.5);
    title_uv.x = 0.5 + (title_uv.x - 0.5) / expansion + shear;
    title_uv.y += motion * 0.010 * sin(drift + title_uv.x * 2.0) * (0.35 + u.spectral_flux);
    let texel = 1.0 / vec2<f32>(textureDimensions(poster_text));
    let weight = PARAM_WEIGHT;
    var coverage = poster_coverage(title_uv);
    // Fill every intervening texel. Sampling only at the outer radius leaves
    // disconnected echoes around thin strokes when the requested weight is
    // larger than their original width. The manifest caps this at four steps.
    for (var step = 1; step <= i32(ceil(weight)); step++) {
        let radius = min(f32(step), weight);
        coverage = max(coverage, poster_coverage(title_uv + vec2<f32>(texel.x * radius, 0.0)));
        coverage = max(coverage, poster_coverage(title_uv - vec2<f32>(texel.x * radius, 0.0)));
        coverage = max(coverage, poster_coverage(title_uv + vec2<f32>(0.0, texel.y * radius)));
        coverage = max(coverage, poster_coverage(title_uv - vec2<f32>(0.0, texel.y * radius)));
        let diagonal = texel * (radius * 0.70710678);
        coverage = max(coverage, poster_coverage(title_uv + diagonal));
        coverage = max(coverage, poster_coverage(title_uv - diagonal));
        coverage = max(coverage, poster_coverage(title_uv + vec2<f32>(diagonal.x, -diagonal.y)));
        coverage = max(coverage, poster_coverage(title_uv + vec2<f32>(-diagonal.x, diagonal.y)));
    }
    color = mix(color, ink, coverage);

    // One graphic gesture below the title: a solid disk with an offset cutout
    // and thin orbit. Its position reacts slowly; the beat only adjusts the cut.
    let center_x = select(0.70, 0.65, portrait) + select(0.025, 0.018, portrait) * sin(drift * 0.55) * motion;
    let center = vec2<f32>(center_x, select(0.735, 0.785, portrait));
    let p = (uv - center) * u.resolution / min(u.resolution.x, u.resolution.y);
    let radius = select(0.132, 0.14, portrait) * (1.0 + 0.06 * energy * motion);
    let aa = 1.0 / min(u.resolution.x, u.resolution.y);
    let disk = 1.0 - smoothstep(radius - aa, radius + aa, length(p));
    color = mix(color, accent, disk);
    let cut_center = vec2<f32>(0.038 + 0.008 * pulse * motion, -0.036);
    let cut = 1.0 - smoothstep(radius * 0.64 - aa, radius * 0.64 + aa, length(p - cut_center));
    color = mix(color, paper, cut * disk);
    let orbit_p = turn(p, -0.32 + 0.10 * phrase * motion);
    let ellipse = length(orbit_p / vec2<f32>(1.65, 0.42));
    let orbit = 1.0 - smoothstep(aa * 0.8, aa * 1.8, abs(ellipse - radius));
    color = mix(color, ink, orbit * 0.78);

    // A compact three-band signature occupies the opposite grid column.
    let band_top = select(0.665, 0.735, portrait);
    let bands = vec3<f32>(u.bass, u.mid, u.high);
    for (var i = 0u; i < 3u; i++) {
        let row = band_top + f32(i) * 0.028;
        let length = 0.08 + (0.10 + 0.025 * f32(i)) * bands[i] * motion;
        let mark = poster_rect(uv, vec2<f32>(margin, row), vec2<f32>(margin + length, row + 0.008));
        color = mix(color, select(ink, accent, i == 0u), mark);
    }
    let bottom_rule = poster_rect(uv, vec2<f32>(margin, 0.929), vec2<f32>(1.0 - margin, 0.930));
    color = mix(color, ink, bottom_rule * 0.25);
    return vec4<f32>(color, 1.0);
}
