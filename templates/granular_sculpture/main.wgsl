// #import "modern.wgsl"

// Analytic dunes and continuous particle trajectories: grains advect through
// curved streams and settle into a relief, without a persistent simulation.
fn dune(p: vec2<f32>, radius: vec2<f32>, direction: f32, phase: f32) -> vec2<f32> {
    let base = turn(p, direction) / radius;
    let local = base + vec2<f32>(base.y * base.y * 0.21,
        sin(base.x * 2.8 + phase * 0.24) * 0.16);
    let edge = sin(local.x * 10.0 + phase * 0.28)
        * sin(local.y * 9.0 - phase * 0.19) * 0.11;
    let envelope = 1.0 - dot(local, local) + edge;
    let fold = 0.5 + 0.5 * sin(local.x * 3.2 + local.y * 2.5
        + sin(local.y * 2.5) * 1.2 - phase);
    let ridge = 0.74 + 0.26 * fold;
    return vec2<f32>(pow(max(envelope, 0.0), 1.2) * ridge, envelope);
}

fn stream_grains(
    q: vec2<f32>, start: vec2<f32>, end: vec2<f32>, arc: f32,
    travel: f32, attack: f32, follow: f32, identity: f32, pixel: f32
) -> vec2<f32> {
    let span = end.x - start.x;
    let s = (q.x - start.x) / span;
    let along = clamp(s, 0.0, 1.0);
    let curve = mix(start.y, end.y, along) - sin(along * MODERN_PI) * arc
        + sin(along * MODERN_PI * 3.0 + travel * 0.7) * sin(along * MODERN_PI) * 0.035;
    let cross = q.y - curve;
    let width = (0.045 + 0.115 * follow + 0.035 * scene.dynamics.z)
        * (0.45 + PARAM_DISPERSION);
    // Keep the two particle neighbourhood searches local to the actual sprays.
    if PARAM_DISPERSION == 0.0 || s < 0.0 || s > 1.0 || abs(cross) > width * 2.8 + pixel {
        return vec2<f32>(0.0);
    }
    let count = mix(35.0, 65.0, (PARAM_GRAIN_DENSITY - 50.0) / 210.0);
    let across = 55.0;
    let field = vec2<f32>(s * count - travel * count, cross * across);
    let cell = floor(field);
    let local = fract(field);
    var coverage = 0.0;
    var tone = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let offset = vec2<f32>(f32(x), f32(y));
            let id = cell + offset + vec2<f32>(identity, 17.0);
            let random = hash22(id);
            let drift = sin(travel * 3.0 + random.x * MODERN_TAU) * 0.18;
            let delta = offset + 0.05 + random * 0.9 + vec2<f32>(0.0, drift) - local;
            let distance = length(delta * vec2<f32>(abs(span) / count, 1.0 / across));
            let radius = mix(0.0025, 0.009, random.y);
            let grain = 1.0 - smoothstep(radius - pixel * 0.7, radius + pixel * 0.7, distance);
            coverage = max(coverage, grain);
            tone = max(tone, grain * random.x);
        }
    }
    let impulse = mix(attack, follow, smoothstep(0.12, 0.85, along));
    let support = exp(-square(cross / width));
    let ends = smoothstep(0.0, 0.13, s) * (1.0 - smoothstep(0.86, 1.0, s));
    let amount = (1.0 - square(1.0 - PARAM_DISPERSION) * (1.0 - PARAM_DISPERSION))
        * min(1.0, 0.25 * scene.dynamics.w + impulse * 2.0);
    let haze = (0.6 + noise2(field * 0.16) * 0.4) * 0.21;
    return vec2<f32>(min(coverage + haze, 1.0) * support * ends * amount, tone);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let p = canvas(in.uv);
    let aspect = u.resolution.x / u.resolution.y;
    let wide = smoothstep(0.8, 1.7, aspect);
    let fit = vec2<f32>(mix(1.12, 1.5, wide), mix(1.8, 1.0, wide))
        * (0.92 * PARAM_SCULPTURE_SCALE);
    let q = turn(p / fit, mix(0.0, -0.13, wide));
    let pixel = 2.0 / (min(u.resolution.x, u.resolution.y) * min(fit.x, fit.y));
    let clock = scene.rhythm.z;
    let travel = scene.rhythm.w;
    let impact = scene.rhythm.x;
    let follow = scene.rhythm.y;
    let drift = sin(clock * 0.86 + travel * 0.18);
    let left = vec2<f32>(-0.24 - impact * 0.14, 0.04 - impact * 0.27 + drift * 0.055);
    let right = vec2<f32>(0.24 + follow * 0.14, 0.04 + follow * 0.25 - drift * 0.065);
    let phase = clock * 2.4 + travel * 0.64;
    let left_dune = dune(q - left, vec2<f32>(0.39 - impact * 0.06, 0.27 + follow * 0.035),
        -0.25 - drift * 0.3, phase);
    let right_dune = dune(q - right, vec2<f32>(0.39 - follow * 0.04, 0.28 + impact * 0.045),
        0.35 + drift * 0.3, phase + 2.3);
    let left_height = left_dune.x * (0.30 + impact * 0.16);
    let right_height = right_dune.x * (0.29 + follow * 0.17);
    let bridge_y = mix(left.y, right.y, clamp((q.x + 0.3) / 0.6, 0.0, 1.0))
        + sin(q.x * 5.0 + phase * 0.45) * 0.035;
    let bridge_dune = dune(vec2<f32>(q.x, q.y - bridge_y),
        vec2<f32>(0.53, 0.18 - impact * 0.06 + follow * 0.035), 0.0, phase + 1.2);
    let joined = 1.0 - smoothstep(0.12, 0.57, impact);
    let bridge = bridge_dune.x * (0.12 + follow * 0.035) * joined;
    let height = sqrt(square(left_height) + square(right_height) + square(bridge));
    // Derivatives are evaluated uniformly, including outside the sculpture.
    let gradient = vec2<f32>(dpdx(height), dpdy(height))
        / (2.0 / min(u.resolution.x, u.resolution.y));
    let normal = normalize(vec3<f32>(-gradient * 0.95, 1.0));
    let light = normalize(vec3<f32>(-0.72 + sin(clock * 0.7) * 0.43,
        -0.66 + follow * 0.30, 1.1));
    let diffuse = max(dot(normal, light), 0.0);
    let edge_aa = max(fwidth(height), 0.0007);
    var body = smoothstep(0.001, 0.001 + edge_aa * 1.3, height);

    // Stable cells advect continuously. Subpixel grains average out so that
    // silhouette motion, rather than high-frequency sparkle, survives a thumbnail.
    let flow = vec2<f32>(clock * 0.026 + travel * 0.013,
        sin(q.x * 4.0 + phase * 0.45) * 0.035);
    let grain_uv = (q + flow) * PARAM_GRAIN_DENSITY;
    let cell = floor(grain_uv);
    let local = fract(grain_uv);
    var nearest = 2.0;
    var grain_color = 0.5;
    var nearest_vector = vec2<f32>(0.0);
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let offset = vec2<f32>(f32(x), f32(y));
            let random = hash22(cell + offset);
            let point = offset + 0.2 + 0.6 * random - local;
            let distance = dot(point, point);
            if distance < nearest {
                nearest = distance;
                grain_color = random.x;
                nearest_vector = point;
            }
        }
    }
    let grain_distance = sqrt(nearest);
    let grain_aa = max(fwidth(grain_distance), 0.025);
    let grain_mask = 1.0 - smoothstep(0.2 - grain_aa, 0.2 + grain_aa, grain_distance);
    let detail = 1.0 - smoothstep(0.5, 2.2, PARAM_GRAIN_DENSITY * pixel);
    let glint = max(dot(normalize(vec3<f32>(nearest_vector, 0.18)), light), 0.0);
    var sand = mix(scene.accent.rgb, scene.background.rgb,
        0.17 + 0.18 * smoothstep(0.05, 0.42, height));
    sand *= 0.46 + 0.60 * diffuse;
    sand *= 1.0 + (grain_color - 0.5) * 0.50 * detail;
    sand += scene.background.rgb * glint * grain_mask * detail * 0.10;

    let outline = max(max(left_dune.y, right_dune.y),
        bridge_dune.y - (1.0 - joined) * 4.0);
    let dispersal = 1.0 - square(1.0 - PARAM_DISPERSION);
    let edge_scatter = grain_mask * (1.0 - smoothstep(0.07, 0.35 + impact * 0.10, abs(outline)))
        * (0.45 + 0.35 * grain_color) * dispersal;
    let edge_solid = smoothstep(0.0, 0.20 + impact * 0.09, outline);
    let eroded = mix(0.25 + grain_mask * 0.75, 1.0, edge_solid);
    body = max(body * mix(1.0, eroded, dispersal), edge_scatter);

    let shadow_offset = vec2<f32>(0.055, 0.09 + impact * 0.04);
    let shadow_left = (q - left - shadow_offset) / vec2<f32>(0.44, 0.31);
    let shadow_right = (q - right - shadow_offset) / vec2<f32>(0.45, 0.32);
    let shadow = exp(-dot(shadow_left, shadow_left) * 2.2)
        + exp(-dot(shadow_right, shadow_right) * 2.2);
    let background = paper_background(p) * (1.0 - min(shadow * 0.14, 0.23));
    var color = mix(background, sand, body);

    let outbound = stream_grains(q, left + vec2<f32>(-0.08, -0.12),
        right + vec2<f32>(0.10, -0.11), 0.24 + impact * 0.17,
        clock * 0.52 + travel * 0.17, impact, follow, 213.0, pixel);
    let returning = stream_grains(q, right + vec2<f32>(0.10, 0.12),
        left + vec2<f32>(-0.05, 0.14), -0.20 - follow * 0.13,
        clock * 0.44 + travel * 0.15, follow, impact, 521.0, pixel);
    let loose = max(outbound.x, returning.x);
    let loose_tone = max(outbound.y, returning.y);
    let grain_sand = mix(scene.accent.rgb * 0.58, scene.background.rgb,
        0.10 + loose_tone * 0.17);
    color = mix(color, grain_sand, loose);
    return vec4<f32>(max(color, vec3<f32>(0.0)), 1.0);
}
