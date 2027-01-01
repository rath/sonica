// #import "modern.wgsl"

// The ribbon is a ruled surface: its centerline, projected width and normal
// all change together. Movement is in the material, never a screen transform.
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let p = canvas(in.uv);
    let aspect = u.resolution.x / u.resolution.y;
    let orientation = mix(-1.04, -0.22, smoothstep(0.8, 1.3, aspect));
    let q = turn(p, orientation);
    let ribbon_length = 0.94 + 0.33 * smoothstep(0.0, 0.4, abs(log(aspect)));
    let x = q.x / ribbon_length;
    let seed_phase = hash21(vec2<f32>(5.2, 1.7)) * MODERN_TAU;
    let time = scene.rhythm.z;
    let travel = scene.rhythm.w;
    let impact = scene.rhythm.x;
    let follow = scene.rhythm.y;
    let energy = scene.dynamics.w;
    let tension = PARAM_TENSION * (0.32 + scene.dynamics.x * 0.68);
    let envelope = sqrt(max(1.0 - pow(abs(x), 6.0), 0.0));
    let envelope_slope = select(0.0, -3.0 * square(x) * square(x) * x / max(envelope, 0.05), abs(x) < 1.0);

    // The traveling phase stays continuous across onsets. Impact and its
    // delayed follow-through form a push/pull gesture, not an opacity flash.
    let pressure_phase = x * 5.8 - travel * 2.2 + seed_phase;
    let pressure = sin(pressure_phase) * impact - sin(pressure_phase - 0.8) * follow * 0.6;
    let pressure_slope = 5.8 * (cos(pressure_phase) * impact - cos(pressure_phase - 0.8) * follow * 0.6);
    let sway = sin(x * 3.2 - time * 2.6 + seed_phase) * (0.1 + energy * 0.13);
    let sway_slope = cos(x * 3.2 - time * 2.6 + seed_phase) * (0.1 + energy * 0.13) * 3.2;
    let centerline = sway + pressure * 0.18 * envelope
        + sin(x * 5.1 + time * 1.5) * tension * 0.065;
    let centerline_slope = sway_slope + (pressure_slope * envelope + pressure * envelope_slope) * 0.18
        + cos(x * 5.1 + time * 1.5) * tension * 0.065 * 5.1;
    let twist = x * 3.1 + time * 2.0 + travel * 0.6 + seed_phase
        + pressure * PARAM_TENSION * 0.75;
    let twist_slope = 3.1 + pressure_slope * PARAM_TENSION * 0.75;
    let width_factor = 0.055 + abs(cos(twist)) * 0.23 + tension * 0.035;
    let projected_width = width_factor * envelope;
    let width_slope = width_factor * envelope_slope
        - sign(cos(twist)) * sin(twist) * twist_slope * 0.23 * envelope;
    let across = q.y - centerline;
    let safe_width = max(projected_width, 0.025);
    let v = across / safe_width;
    let v_slope = -centerline_slope / safe_width
        - across * select(0.0, width_slope, projected_width > 0.025) / square(safe_width);
    let pixel = 2.0 / min(u.resolution.x, u.resolution.y);
    let edge_distance = max(abs(across) - projected_width, abs(q.x) - ribbon_length);
    let coverage = 1.0 - smoothstep(-pixel, pixel, edge_distance);

    // Large folds carry the motion at thumbnail size. The smaller folds add
    // satin texture at full resolution without driving the silhouette.
    let fold_phase = v * f32(PARAM_FOLDS) * 1.8 + x * 3.8 - time * 2.0;
    let fold_gradient = vec2<f32>(v_slope * f32(PARAM_FOLDS) * 1.8 + 3.8, f32(PARAM_FOLDS) * 1.8 / safe_width);
    // Analytic gradients avoid the 2x2 normal discontinuities produced by
    // screen derivatives. Remove folds as they become finer than a pixel.
    let fold_frequency = length(fold_gradient / vec2<f32>(ribbon_length, 1.0)) * pixel;
    let fold_visibility = (1.0 - smoothstep(0.65, 2.8, fold_frequency))
        * smoothstep(0.0, 0.35, envelope);
    let fold_amplitude = (0.009 + scene.dynamics.y * 0.012) * fold_visibility;
    let height_slope = (cos(twist) * twist_slope * across - sin(twist) * centerline_slope) * 1.8
        + cos(x * 2.4 - time * 1.7 + seed_phase) * 0.15 * 2.4
        + sin(fold_phase) * fold_amplitude * envelope_slope
        + (pressure_slope * envelope + pressure * envelope_slope) * 0.09;
    let local_gradient = vec2<f32>(height_slope, sin(twist) * 1.8)
        + cos(fold_phase) * fold_amplitude * envelope * fold_gradient;
    let gradient = turn(local_gradient / vec2<f32>(ribbon_length, 1.0), -orientation);
    let normal = normalize(vec3<f32>(-gradient, 1.0));
    let light = normalize(vec3<f32>(-0.55, -0.7, 1.0));
    let diffuse = max(dot(normal, light), 0.0);
    let halfway = normalize(light + vec3<f32>(0.0, 0.0, 1.0));
    let specular = pow(max(dot(normal, halfway), 0.0), 24.0);
    let edge_sheen = pow(max(1.0 - normal.z, 0.0), 1.6);
    let backside = smoothstep(-0.28, 0.28, cos(twist));
    let front = mix(scene.accent.rgb, scene.background.rgb, 0.12);
    let back = mix(scene.accent.rgb, scene.foreground.rgb, 0.28);
    let base = mix(back, front, backside);
    var silk = base * (0.18 + diffuse * 0.82);
    silk += mix(scene.foreground.rgb, vec3<f32>(1.0), 0.75)
        * (specular * 0.64 + edge_sheen * 0.11);
    let curl_shadow = 1.0 - (1.0 - abs(cos(twist))) * 0.24;
    silk *= curl_shadow;
    let background = paper_background(p);
    let transmission = PARAM_TRANSLUCENCY * (0.08 + 0.07 * min(abs(v), 1.0));
    silk = mix(silk, background, transmission);

    // A separated soft cast shadow makes the lifting and twisting legible.
    let shadow_distance = max(abs(across - 0.075) - projected_width, abs(q.x + 0.025) - ribbon_length);
    let shadow = exp(-max(shadow_distance, 0.0) * 22.0) * 0.16;
    let color = mix(background * (1.0 - shadow), silk, coverage);
    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
