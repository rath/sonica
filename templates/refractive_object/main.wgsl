// #import "modern.wgsl"

fn glass_distance(position: vec3<f32>) -> f32 {
    let t = scene.motion.y * 0.12 + hash21(vec2<f32>(3.4, 7.9)) * MODERN_TAU;
    let xz = turn(position.xz, 0.3 + t * 0.6);
    let xy = turn(vec2<f32>(xz.x, position.y), -0.18 + sin(t * 0.35) * 0.16);
    let p = vec3<f32>(xy, xz.y);
    let q = p * vec3<f32>(1.0, 0.88, 1.16);
    let fold = sin(p.x * 4.8 + t) * sin(p.y * 4.2 - t * 0.7) * sin(p.z * 3.9 + 0.9);
    let amplitude = PARAM_DEFORMATION * (0.07 + u.bass * 0.09);
    return (length(q) - 0.67 + fold * amplitude) * 0.7;
}

fn glass_normal(p: vec3<f32>) -> vec3<f32> {
    let e = 0.002;
    return normalize(vec3<f32>(
        glass_distance(p + vec3<f32>(e, 0.0, 0.0)) - glass_distance(p - vec3<f32>(e, 0.0, 0.0)),
        glass_distance(p + vec3<f32>(0.0, e, 0.0)) - glass_distance(p - vec3<f32>(0.0, e, 0.0)),
        glass_distance(p + vec3<f32>(0.0, 0.0, e)) - glass_distance(p - vec3<f32>(0.0, 0.0, e))
    ));
}

// A procedural studio environment supplies distinct transmitted and reflected
// forms without downloading an HDRI or pretending to trace the whole scene.
fn glass_environment(direction: vec3<f32>) -> vec3<f32> {
    let horizon = smoothstep(-0.55, 0.65, direction.y);
    var color = mix(scene.background.rgb * 0.55, scene.background.rgb, horizon);
    let diagonal = (direction.x + direction.y * 0.46) * 3.5;
    let band = exp(-pow((diagonal + 0.28) / 0.26, 2.0));
    color = mix(color, scene.accent.rgb, band * 0.7);
    let dark_band = exp(-pow((diagonal - 0.44) / 0.16, 2.0));
    color = mix(color, scene.foreground.rgb, dark_band * 0.66);
    let softbox = pow(max(dot(direction, normalize(vec3<f32>(-0.6, 0.8, 0.9))), 0.0), 36.0);
    return color + vec3<f32>(softbox * 1.3);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let p = canvas(in.uv);
    let pixel = 2.0 / min(u.resolution.x, u.resolution.y);
    let floor_shadow = exp(-pow(p.x / 0.66, 2.0) - pow((p.y - 0.73) / 0.095, 2.0));
    let ground = paper_background(p) * (1.0 - floor_shadow * 0.17);
    let origin = vec3<f32>(0.0, 0.0, 2.8);
    let direction = normalize(vec3<f32>(p.x * 0.88, -p.y * 0.88, -2.4));

    // Bound work to the object's sphere. Pixels in the poster's negative space
    // do not execute the raymarch, normal or refraction calculations.
    let b = dot(origin, direction);
    let discriminant = b * b - dot(origin, origin) + 0.94 * 0.94;
    if discriminant < 0.0 {
        return vec4<f32>(ground, 1.0);
    }
    var travel = max(-b - sqrt(discriminant), 0.0);
    let far = -b + sqrt(discriminant);
    var position = origin + direction * travel;
    var hit = false;
    for (var step = 0; step < 56; step++) {
        position = origin + direction * travel;
        let distance = glass_distance(position);
        if distance < pixel * 0.28 {
            hit = true;
            break;
        }
        travel += max(distance, pixel * 0.1);
        if travel > far {
            break;
        }
    }
    if !hit {
        return vec4<f32>(ground, 1.0);
    }

    let normal = glass_normal(position);
    let reflected = reflect(direction, normal);
    let refracted = refract(direction, normal, 1.0 / PARAM_IOR);
    let chroma = PARAM_DISPERSION * 0.014;
    let refracted_red = refract(direction, normal, 1.0 / (PARAM_IOR - chroma));
    let refracted_blue = refract(direction, normal, 1.0 / (PARAM_IOR + chroma));
    let transmitted = vec3<f32>(
        glass_environment(refracted_red).r,
        glass_environment(refracted).g,
        glass_environment(refracted_blue).b
    );
    let facing = max(dot(-direction, normal), 0.0);
    let f0 = pow((PARAM_IOR - 1.0) / (PARAM_IOR + 1.0), 2.0);
    let fresnel = f0 + (1.0 - f0) * pow(1.0 - facing, 5.0);
    let thickness = sqrt(max(1.0 - dot(position.xy / 0.8, position.xy / 0.8), 0.0));
    let absorption = exp(-thickness * (vec3<f32>(1.0) - scene.accent.rgb) * 0.23);
    var glass = mix(transmitted * absorption, glass_environment(reflected), fresnel);
    let light = normalize(vec3<f32>(-0.65, 0.8, 1.2));
    let specular = pow(max(dot(reflected, light), 0.0), 90.0);
    glass += vec3<f32>(specular * 0.85);
    // Compress bright reflection energy locally; the output remains SDR.
    glass = glass / (vec3<f32>(1.0) + max(glass - 0.92, vec3<f32>(0.0)));
    // Only soften the tangent silhouette. Using the last march distance as
    // coverage would modulate opacity across the entire interior surface.
    let coverage = smoothstep(0.0, sqrt(pixel * 0.8), facing);
    return vec4<f32>(mix(ground, glass, coverage), 1.0);
}
