// #import "modern.wgsl"

@group(0) @binding(4) var poster_text: texture_2d<f32>;
@group(0) @binding(6) var linear_sampler: sampler;

// The guard band belongs to the mask, so samples outside the title always
// remain transparent instead of repeating the last glyph at an edge.
fn poster_coverage(uv: vec2<f32>) -> f32 {
    if any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) {
        return 0.0;
    }
    return textureSampleLevel(poster_text, linear_sampler, uv, 0.0).r;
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
    let strength = PARAM_MOTION * 0.5;
    let impact = clamp(scene.rhythm.x, 0.0, 1.0);
    let follow = clamp(scene.rhythm.y, 0.0, 1.0);
    let bands = clamp(scene.dynamics.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
    let seed_phase = hash21(vec2<f32>(4.7, 8.1)) * MODERN_TAU;
    let travel = scene.rhythm.w * 0.85 + seed_phase;
    let flow = scene.rhythm.z * 0.95 + seed_phase;
    let aa = 1.0 / min(u.resolution.x, u.resolution.y);
    var color = paper;

    // The page remains a stable frame of reference. A substantial moving
    // register mark announces the same impact that contracts the typography.
    let margin = 0.06;
    let top_rule = poster_rect(uv, vec2<f32>(margin, 0.066), vec2<f32>(1.0 - margin, 0.068));
    color = mix(color, ink, top_rule * 0.55);
    let tab_width = 0.10 + strength * (0.13 * impact + 0.07 * bands.z);
    let tab_x = 0.5 - tab_width * 0.5 + 0.24 * sin(travel * 0.65) * strength;
    let tab = poster_rect(uv, vec2<f32>(tab_x, 0.047), vec2<f32>(tab_x + tab_width, 0.087));
    color = mix(color, ink, tab);

    // A broad sheet of colour sweeps under the real title. Its leading and
    // trailing edges have a single coherent shear; this is a moving print
    // layer, rather than a full-frame flash or an arbitrary lens distortion.
    let panel_center = 0.43 + strength * (0.18 * sin(flow * 0.72) + 0.07 * impact);
    let panel_height = 0.20 + strength * (0.10 * bands.x + 0.02 * follow);
    let panel_shear = strength * (0.085 * sin(travel * 0.55) + 0.025 * (impact - follow));
    let panel_uv = vec2<f32>(uv.x, uv.y - panel_shear * (uv.x - 0.5));
    let panel = poster_rect(panel_uv,
        vec2<f32>(margin, panel_center - panel_height * 0.5),
        vec2<f32>(1.0 - margin, panel_center + panel_height * 0.5));
    color = mix(color, accent, panel);

    // Three folded print elements form a large lower counterweight. Fast band
    // envelopes open their silhouettes; delayed follow-through tilts them back.
    // All extrema, including motion=2 in portrait, remain within the page.
    for (var i = 0u; i < 3u; i++) {
        let index = f32(i);
        let phase = travel + index * 1.45;
        let center = vec2<f32>(
            0.22 + index * 0.28 + 0.020 * sin(phase) * strength,
            select(0.77, 0.825, portrait) + 0.014 * sin(phase + 0.6) * strength);
        var p = (uv - center) * u.resolution / min(u.resolution.x, u.resolution.y);
        let angle = -0.42 + index * 0.28
            + strength * (0.55 * sin(phase * 0.80) + 0.28 * (impact - follow));
        p = turn(p, angle);
        let half_size = vec2<f32>(select(0.12, 0.115, portrait), 0.032 + 0.043 * bands[i] * strength);
        let distance = box_distance(p, half_size, 0.003);
        let shape = 1.0 - smoothstep(-aa, aa, distance);
        let shape_color = select(ink, accent, i == 1u);
        color = mix(color, shape_color, shape);
        let fold = 1.0 - smoothstep(aa * 0.65, aa * 1.6, abs(p.y + half_size.y * 0.28));
        color = mix(color, paper, fold * shape * 0.72);
    }

    // Each horizontal region has its own setting width and alignment rhythm.
    // Contracting type creates real space to travel into: the bounds are
    // solved from the available page width, so no title is clipped by a kick.
    // The continuous row phase keeps glyphs joined, including complex scripts.
    let title_top = 0.115 + strength * 0.030 * (follow - impact);
    let title_height = select(0.47, 0.58, portrait);
    let row = (uv.y - title_top) / title_height;
    // Wide lines need a shallower phase gradient through their glyph height.
    // This limits slant without reducing the horizontal travel or contraction.
    let wide_aspect = max(u.resolution.x / u.resolution.y, 1.0);
    let row_phase = clamp(row, 0.0, 1.0) * (3.0 / (wide_aspect * wide_aspect));
    let row_wave = 0.5 + 0.5 * sin(travel + row_phase);
    let setting_width = max(0.58, 0.88 - strength * (0.36 * impact + 0.18 * row_wave));
    let free_space = 0.88 - setting_width;
    let alignment = 0.5 + 0.5 * sin(travel * 0.72 - row_phase * 0.70 + follow * 0.75);
    let setting_left = margin + free_space * alignment;
    var title_uv = vec2<f32>((uv.x - setting_left) / setting_width, row);
    title_uv.y += strength * 0.012 * sin(travel * 0.9 + title_uv.x * 2.0) * follow;
    let texel = 1.0 / vec2<f32>(textureDimensions(poster_text));
    let weight = min(4.0, PARAM_WEIGHT * (1.0 + 1.25 * strength * impact));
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
    let luminance = vec3<f32>(0.2126, 0.7152, 0.0722);
    let accent_luma = dot(accent, luminance);
    let paper_luma = dot(paper, luminance);
    let ink_luma = dot(ink, luminance);
    let paper_contrast = (max(accent_luma, paper_luma) + 0.05) / (min(accent_luma, paper_luma) + 0.05);
    let ink_contrast = (max(accent_luma, ink_luma) + 0.05) / (min(accent_luma, ink_luma) + 0.05);
    let reversed_ink = select(paper, ink, ink_contrast > paper_contrast);
    color = mix(color, mix(ink, reversed_ink, panel), coverage);

    let bottom_rule = poster_rect(uv, vec2<f32>(margin, 0.941), vec2<f32>(1.0 - margin, 0.943));
    color = mix(color, ink, bottom_rule * 0.45);
    return vec4<f32>(color, 1.0);
}
