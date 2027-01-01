// #import "modern.wgsl"

// A continuous height field and local Voronoi grains form a material. This is
// an analytic sculpture, not a persistent particle or fluid simulation.
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let p = canvas(in.uv);
    let aspect = u.resolution.x / u.resolution.y;
    let fit = mix(0.84, 1.0, smoothstep(0.9, 1.4, aspect));
    let q = turn(p, -0.22) / (PARAM_SCULPTURE_SCALE * fit);
    let t = scene.motion.y * 0.09;
    let bend = sin(q.x * 3.5 + t) * 0.15;
    let shape = vec2<f32>(q.x / 1.04, (q.y - bend) / 0.57);
    let radius = length(shape);
    let terrain_noise = fbm2(q * 2.5 + vec2<f32>(t * 0.2, -t * 0.25));
    let dune_phase = q.x * 5.7 + q.y * 8.0 + terrain_noise * 3.6 - t;
    let ridges = 0.5 + 0.5 * sin(dune_phase);
    let envelope = max(1.0 - radius * radius, 0.0);
    let height = pow(envelope, 1.3) * (0.21 + ridges * 0.19 + u.bass * 0.14);
    let pixel = 2.0 / min(u.resolution.x, u.resolution.y);
    let gradient = vec2<f32>(dpdx(height), dpdy(height)) / pixel;
    let normal = normalize(vec3<f32>(-gradient, 1.0));
    let light = normalize(vec3<f32>(-0.7, -0.65, 1.1));
    let diffuse = max(dot(normal, light), 0.0);

    let flow = vec2<f32>(sin(q.y * 4.0 + t), cos(q.x * 3.5 - t))
        * (0.02 + u.mid * 0.025);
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
    let grain_glint = max(dot(normalize(vec3<f32>(nearest_vector, 0.18)), light), 0.0);
    let edge_noise = noise2(q * 9.0 + flow * 5.0);
    let disturbed_edge = 0.95 + (edge_noise - 0.5) * 0.09
        + PARAM_DISPERSION * u.spectral_flux * (0.04 + grain_color * 0.15);
    let body = 1.0 - smoothstep(disturbed_edge - pixel * 2.0, disturbed_edge + pixel * 2.0, radius);
    let loose_grains = (1.0 - smoothstep(disturbed_edge, disturbed_edge + 0.17, radius))
        * grain_mask * smoothstep(0.62, 0.9, grain_color);
    let coverage = max(body, loose_grains);

    var sand = mix(scene.accent.rgb, scene.background.rgb, 0.28 + ridges * 0.22);
    sand *= 0.35 + 0.65 * diffuse;
    sand *= 0.84 + 0.25 * grain_color;
    sand += scene.background.rgb * grain_glint * grain_mask * (0.06 + u.high * 0.08);
    let shadow = exp(-pow((radius - 0.84) / 0.24, 2.0)) * 0.09;
    let background = paper_background(p) * (1.0 - shadow);
    return vec4<f32>(max(mix(background, sand, coverage), vec3<f32>(0.0)), 1.0);
}
