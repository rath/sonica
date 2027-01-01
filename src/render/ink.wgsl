struct InkUniforms {
    geometry: vec4<f32>,
    audio: vec4<f32>,
    motion: vec4<f32>,
};
@group(0) @binding(0) var<uniform> ink: InkUniforms;
@group(0) @binding(1) var previous: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};
@vertex fn vs_main(@builtin(vertex_index) i: u32) -> VertexOutput {
    var out: VertexOutput;
    let xy = vec2<f32>(f32(i / 2u) * 4.0 - 1.0, f32(i % 2u) * 4.0 - 1.0);
    out.position = vec4<f32>(xy, 0.0, 1.0);
    out.uv = vec2<f32>((xy.x + 1.0) * 0.5, (1.0 - xy.y) * 0.5);
    return out;
}

fn sample_dye(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(previous, linear_sampler, uv, 0.0).rgb;
}

// A curved brush stroke across the long axis supplies the first frame
// and a slowly changing source of new pigment throughout the piece.
fn brush(p: vec2<f32>, time: f32, seed: f32) -> vec3<f32> {
    let x = p.x;
    let y = p.y + x * 0.22 + 0.09 * sin(x * 6.0 + seed + time)
        + 0.025 * sin(x * 14.0 - time * 1.7);
    let edge = 1.0 - smoothstep(0.48, 0.80, abs(x));
    let bands = vec3<f32>(
        y + 0.065 * sin(x * 8.0 - time),
        y - 0.095 * cos(x * 4.0 + time * 1.3),
        y + 0.13 * cos(x * 3.0 + seed - time * 0.8)
    ) / vec3<f32>(0.09, 0.065, 0.048);
    return edge * exp(-bands * bands);
}

@fragment fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let resolution = ink.geometry.xy;
    let aspect = resolution / min(resolution.x, resolution.y);
    let impact = ink.audio.w;
    let follow = ink.motion.z;
    let activity = min(1.0, ink.motion.x * 1.8 + impact + follow * 0.5);
    let dt = ink.geometry.z * activity;
    let seed = (ink.geometry.w % 997.0) * 0.0063;
    let time = ink.motion.y * 1.12;
    let portrait = resolution.y > resolution.x;
    let point = (in.uv - 0.5) * aspect;
    let p = select(point, point.yx, portrait);
    let extent = min(max(aspect.x, aspect.y), 2.25);
    let stroke = vec2<f32>(p.x * 1.78 / extent, p.y);
    if ink.motion.w > 0.5 {
        // Warp the initial brush through three eddies. The starting state
        // has fine folds even for very short cuts without a GPU warm-up.
        var q = stroke;
        for (var i = 0; i < 3; i++) {
            let center = vec2<f32>((f32(i) - 1.0) * 0.40, 0.09 * sin(f32(i) + seed));
            let r = q - center;
            let a = select(1.0, -1.0, i == 1) * 3.8 * exp(-dot(r,r) * 23.0);
            q = center + vec2<f32>(r.x * cos(a) - r.y * sin(a), r.x * sin(a) + r.y * cos(a));
        }
        return vec4<f32>(brush(q, time, seed), 1.0);
    }

    // An analytic current transports the previous pigment field. Bass
    // strengthens large eddies and treble adds smaller cross-currents.
    var velocity = vec2<f32>(sin(p.y * 7.0 + time + seed), -sin(p.x * 7.0 - time * 0.7 + seed)) * 0.048;
    velocity += 0.016 * (0.3 + ink.audio.y) * sin(p.yx * 31.0 + time * 1.5);
    for (var i = 0; i < 4; i++) {
        let phase = f32(i) * 1.57 + seed;
        let center = vec2<f32>(
            (f32(i) - 1.5) * 0.18 * extent + cos(phase + time * 0.37) * 0.085,
            sin(phase - time * 0.52) * 0.16);
        let q = p - center;
        let spin = select(1.0, -1.0, i % 2 == 1);
        velocity += vec2<f32>(-q.y, q.x) * exp(-dot(q,q) * 17.0) * spin * (0.85 + ink.audio.x * 1.6 + follow * 1.35);
    }
    // A pressure front from the center pushes pigment outward on attacks.
    // The delayed current pulls the folds back through the spinning eddies.
    let radial_offset = (length(p) - 0.33) / 0.24;
    let surge = exp(-radial_offset * radial_offset);
    velocity += p * surge * (impact * 1.35 - follow * 0.67);
    // Ease the current near the paper edges to avoid clamped streaks.
    let edge = max(abs(p.y), abs(p.x) / extent);
    velocity *= (0.48 + ink.motion.x) * (1.0 - smoothstep(0.32, 0.485, edge));
    let source_uv = in.uv - select(velocity, velocity.yx, portrait) * dt / aspect;
    let texel = 1.0 / resolution;
    let center = sample_dye(source_uv);
    let neighbors = sample_dye(source_uv + vec2<f32>(texel.x, 0.0))
        + sample_dye(source_uv - vec2<f32>(texel.x, 0.0))
        + sample_dye(source_uv + vec2<f32>(0.0, texel.y))
        + sample_dye(source_uv - vec2<f32>(0.0, texel.y));
    var dye = mix(center, neighbors * 0.25, 0.022 * activity) * exp(-dt * 0.36);
    let pulse = 0.18 + ink.motion.x * 0.23 + ink.audio.z * 0.38 + impact * 0.48;
    let fresh = brush(stroke, time, seed);
    dye += dt * pulse * fresh * fresh;
    return vec4<f32>(clamp(dye, vec3<f32>(0.0), vec3<f32>(3.0)), 1.0);
}
