// #import "modern.wgsl"
@group(0) @binding(6) var linear_sampler: sampler;
@group(0) @binding(7) var pigment: texture_2d<f32>;

fn dye_at(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(pigment, linear_sampler, uv, 0.0).rgb;
}

@fragment fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let dye = dye_at(in.uv) * PARAM_DENSITY;
    let total = dot(dye, vec3<f32>(1.0));
    let ratio = clamp((dye.y + dye.z * 0.3) / max(total, 0.00001), 0.0, 1.0);
    let mineral = mix(scene.foreground.rgb, scene.accent.rgb, smoothstep(0.12, 0.72, ratio));

    // Fine, uneven tidelines follow the advected ink. Fade undersampled
    // bands before they flicker in small or fast-moving renders.
    let depth = log(1.0 + total);
    let phase = depth * 32.0 + dye.z * 5.5;
    let line = (0.5 + 0.5 * sin(phase)) * (1.0 - smoothstep(0.45, 2.4, fwidth(phase)));
    let vein = line * line * line;
    let coverage = smoothstep(0.035, 0.60, depth) * (0.96 - 0.37 * vein);
    var color = mix(scene.background.rgb, mineral, coverage);
    let pixel = 1.0 / vec2<f32>(textureDimensions(pigment));
    let gx = dot(dye_at(in.uv + vec2<f32>(pixel.x, 0.0)) - dye_at(in.uv - vec2<f32>(pixel.x, 0.0)), vec3<f32>(1.0));
    let gy = dot(dye_at(in.uv + vec2<f32>(0.0, pixel.y)) - dye_at(in.uv - vec2<f32>(0.0, pixel.y)), vec3<f32>(1.0));
    let normal = normalize(vec3<f32>(-gx * 3.0, -gy * 3.0, 1.0));
    let shading = dot(normal, normalize(vec3<f32>(-0.5, -0.8, 1.5)));
    color *= 1.0 + (shading - 0.846) * PARAM_RELIEF * coverage;
    color += (hash21(floor(in.position.xy)) - 0.5) * (0.005 + coverage * 0.022);
    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
