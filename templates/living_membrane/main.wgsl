// #import "modern.wgsl"

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let p = canvas(in.uv);
    let aspect = u.resolution.x / u.resolution.y;
    let orientation = select(-0.65, -0.24, aspect > 1.0);
    let fit = mix(0.9, 1.0, smoothstep(0.9, 1.4, aspect));
    let q = turn(p, orientation) / fit;
    let t = scene.motion.y * 0.28 + hash21(vec2<f32>(5.2, 1.7)) * MODERN_TAU;
    let tension = PARAM_TENSION * (0.2 + scene.motion.x * 0.3 + u.bass * 0.5);
    let centerline = sin(q.x * 2.8 - t * 0.6) * (0.13 + tension * 0.1);
    let fabric = vec2<f32>(q.x, q.y - centerline);
    let end_shape = max(1.0 - square(square(fabric.x / 0.94)), 0.0);
    let half_width = 0.08 + 0.39 * sqrt(end_shape);
    let distance_to_sheet = max(abs(fabric.y) - half_width, abs(fabric.x) - 0.94);
    let pixel = 2.0 / min(u.resolution.x, u.resolution.y);
    let coverage = 1.0 - smoothstep(-pixel, pixel, distance_to_sheet);

    let fold_phase = fabric.y * f32(PARAM_FOLDS) * 5.0
        + sin(fabric.x * 2.4 + t * 0.45) * 3.0
        + sin(fabric.x * 7.0 - t) * (0.15 + u.mid * 0.45);
    let envelope = exp(-fabric.x * fabric.x * 0.8);
    let fold = sin(fold_phase) * envelope;
    let traveling = sin(length(fabric - vec2<f32>(-0.35, 0.06)) * 17.0 - u.beat_phase * MODERN_TAU)
        * u.beat_intensity * exp(-dot(fabric, fabric) * 2.0);
    let height = fold * (0.025 + tension * 0.055)
        + sin(fabric.x * 3.1 + t * 0.4) * 0.25
        + traveling * 0.018
        + sin(fold_phase * 2.7 + fabric.x * 8.0) * u.high * 0.006;
    let gradient = vec2<f32>(dpdx(height), dpdy(height)) / pixel;
    let normal = normalize(vec3<f32>(-gradient, 1.0));
    let light = normalize(vec3<f32>(-0.5, -0.6, 1.0));
    let diffuse = max(dot(normal, light), 0.0);
    let halfway = normalize(light + vec3<f32>(0.0, 0.0, 1.0));
    let gloss = pow(max(dot(normal, halfway), 0.0), 38.0);
    let edge_glow = square(1.0 - normal.z);
    let weave = 0.5 + 0.5 * sin(fold_phase * 1.25 + fabric.x * 3.0);
    let base = mix(scene.accent.rgb, scene.background.rgb, 0.24 + 0.32 * weave);
    var silk = base * (0.36 + diffuse * 0.64);
    silk += mix(scene.background.rgb, vec3<f32>(1.0), 0.32) * gloss * 0.5;
    silk += scene.accent.rgb * edge_glow * 0.18;
    let background = paper_background(p);
    let shadow = exp(-square((fabric.y - 0.32) / 0.38) - square(square(fabric.x / 0.8))) * 0.08;
    let transmission = PARAM_TRANSLUCENCY * (0.1 + 0.2 * (1.0 - smoothstep(0.05, 0.4, abs(fabric.y))));
    silk = mix(silk, background, transmission);
    let color = mix(background * (1.0 - shadow), silk, coverage);
    return vec4<f32>(max(color, vec3<f32>(0.0)), 1.0);
}
