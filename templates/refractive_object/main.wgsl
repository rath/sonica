// #import "modern.wgsl"

// An organic torus with a genuine empty aperture. Bass changes the aperture
// and tube thickness; audio-driven rotation exposes those changes in depth.
fn glass_distance(position: vec3<f32>) -> f32 {
    let time = scene.rhythm.z;
    let travel = scene.rhythm.w;
    let seed_phase = hash21(vec2<f32>(3.4, 7.9)) * MODERN_TAU;
    let tilt_y = sin(time * 1.2 + seed_phase) * 0.52 + scene.rhythm.x * 0.27;
    let tilt_x = cos(time * 0.95 + seed_phase) * 0.36 - scene.rhythm.y * 0.26;
    let xz = turn(position.xz, tilt_y);
    let yz = turn(vec2<f32>(position.y, xz.y), tilt_x);
    let xy = turn(vec2<f32>(xz.x, yz.x), time * 0.8 + travel * 0.42 + seed_phase);
    let p = vec3<f32>(xy, yz.y);
    let angle = atan2(p.y, p.x + 0.000001);
    let bass = scene.dynamics.x;
    let pressure = scene.rhythm.x - scene.rhythm.y * 0.55;
    let major = 0.46 + bass * 0.13
        + PARAM_DEFORMATION * (0.075 * sin(angle * 3.0 - time * 1.8)
            + pressure * 0.045 * sin(angle * 2.0 + travel));
    let tube = (0.235 - bass * 0.065)
        * (1.0 + PARAM_DEFORMATION * 0.22 * sin(angle * 2.0 + time * 2.3));
    let z = p.z + PARAM_DEFORMATION * 0.055 * sin(angle * 3.0 + time * 1.4);
    // Conservative stepping compensates for the spatially varying radii.
    return (length(vec2<f32>(length(p.xy) - major, z)) - tube) * 0.58;
}

fn glass_normal(p: vec3<f32>) -> vec3<f32> {
    let e = 0.0015;
    return normalize(vec3<f32>(
        glass_distance(p + vec3<f32>(e, 0.0, 0.0)) - glass_distance(p - vec3<f32>(e, 0.0, 0.0)),
        glass_distance(p + vec3<f32>(0.0, e, 0.0)) - glass_distance(p - vec3<f32>(0.0, e, 0.0)),
        glass_distance(p + vec3<f32>(0.0, 0.0, e)) - glass_distance(p - vec3<f32>(0.0, 0.0, e))
    ));
}

// Broad studio panels plus narrow softboxes create readable refraction bands
// at thumbnail size. Their motion uses the same clock that stops in silence.
fn glass_environment(direction: vec3<f32>) -> vec3<f32> {
    let time = scene.rhythm.z;
    let d = direction;
    let diagonal = d.x * 2.2 + d.y * 0.8;
    let sweep = sin(time * 0.6) * 0.3;
    let lit = smoothstep(-0.4, 0.65, d.y + d.z * 0.25);
    var color = mix(scene.foreground.rgb * 0.6, scene.background.rgb, 0.28 + lit * 0.7);
    let panel = exp(-square((diagonal + 0.45 - sweep) / 0.52));
    color = mix(color, scene.accent.rgb, panel * 0.82);
    let black_strip = exp(-square((diagonal - 0.5 + sweep) / 0.19));
    color = mix(color, scene.foreground.rgb * 0.26, black_strip * 0.92);
    let white_strip = exp(-square((diagonal + 0.05 - sweep * 0.5) / 0.075));
    let softbox = pow(max(dot(d, normalize(vec3<f32>(-0.5, 0.8, 0.75))), 0.0), 24.0);
    return color + vec3<f32>(white_strip * 1.05 + softbox * 1.15);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let p = canvas(in.uv);
    let pixel = 2.0 / min(u.resolution.x, u.resolution.y);
    let floor_shadow = exp(-square(p.x / 0.7) - square((p.y - 0.8) / 0.105));
    let ground = paper_background(p) * (1.0 - floor_shadow * 0.19);
    let origin = vec3<f32>(0.0, 0.0, 3.0);
    let direction = normalize(vec3<f32>(p.x * 0.86, -p.y * 0.86, -2.5));

    // The bounding sphere keeps empty background pixels out of both marches.
    let b = dot(origin, direction);
    let discriminant = b * b - dot(origin, origin) + 1.02 * 1.02;
    if discriminant < 0.0 {
        return vec4<f32>(ground, 1.0);
    }
    var distance_traveled = max(-b - sqrt(discriminant), 0.0);
    let far = -b + sqrt(discriminant);
    var position = origin + direction * distance_traveled;
    var hit = false;
    for (var step = 0; step < 72; step++) {
        position = origin + direction * distance_traveled;
        let distance = glass_distance(position);
        if distance < pixel * 0.16 {
            hit = true;
            break;
        }
        distance_traveled += max(distance, pixel * 0.08);
        if distance_traveled > far {
            break;
        }
    }
    if !hit {
        return vec4<f32>(ground, 1.0);
    }

    let normal = glass_normal(position);
    let reflected = reflect(direction, normal);
    let inside_direction = refract(direction, normal, 1.0 / PARAM_IOR);
    let inside_origin = position - normal * 0.006;
    var inside_distance = 0.008;
    var exit_position = inside_origin;
    var exit_found = false;
    // A bounded second march finds the far surface of the glass tube. This
    // produces exit refraction rather than treating a solid object as a lens
    // painted onto a flat screen. Multiple internal bounces are approximated.
    for (var step = 0; step < 36; step++) {
        exit_position = inside_origin + inside_direction * inside_distance;
        let distance = glass_distance(exit_position);
        if distance >= 0.0005 {
            exit_found = true;
            break;
        }
        inside_distance += max(-distance, 0.008);
        if inside_distance > 1.6 {
            break;
        }
    }
    // Rays that exhaust the exit budget use the entry reflection. Never
    // derive an exit normal from an arbitrary point still inside the glass.
    var green_ray = reflected;
    var red_ray = reflected;
    var blue_ray = reflected;
    if exit_found {
        let exit_normal = glass_normal(exit_position);
        let chroma = PARAM_DISPERSION * 0.018;
        let transmitted_direction = refract(inside_direction, -exit_normal, PARAM_IOR);
        let transmitted_red = refract(inside_direction, -exit_normal, PARAM_IOR - chroma);
        let transmitted_blue = refract(inside_direction, -exit_normal, PARAM_IOR + chroma);
        let internal_reflection = reflect(inside_direction, -exit_normal);
        green_ray = select(internal_reflection, transmitted_direction, dot(transmitted_direction, transmitted_direction) > 0.01);
        red_ray = select(internal_reflection, transmitted_red, dot(transmitted_red, transmitted_red) > 0.01);
        blue_ray = select(internal_reflection, transmitted_blue, dot(transmitted_blue, transmitted_blue) > 0.01);
    }
    let transmitted = vec3<f32>(glass_environment(red_ray).r, glass_environment(green_ray).g, glass_environment(blue_ray).b);
    let facing = clamp(dot(-direction, normal), 0.0, 1.0);
    let f0 = square((PARAM_IOR - 1.0) / (PARAM_IOR + 1.0));
    let fresnel = f0 + (1.0 - f0) * pow(1.0 - facing, 5.0);
    let absorption = exp(-inside_distance * (vec3<f32>(1.0) - scene.accent.rgb) * 0.8);
    var glass = mix(transmitted * absorption, glass_environment(reflected), fresnel);
    let light = normalize(vec3<f32>(-0.65, 0.8, 1.2));
    let specular = pow(max(dot(reflected, light), 0.0), 65.0);
    glass += vec3<f32>(specular * 0.8);
    glass = glass / (vec3<f32>(1.0) + max(glass - 0.88, vec3<f32>(0.0)));
    let coverage = smoothstep(0.0, sqrt(pixel * 0.55), facing);
    return vec4<f32>(mix(ground, glass, coverage), 1.0);
}
