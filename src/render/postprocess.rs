use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use wgpu;

use super::frame::{self, TEXTURE_FORMAT};

/// Every post-processing effect, in the order the `all` preset applies them.
/// This is the single source of truth for `--help`, `--list-effects`, and
/// `--effects` validation; adding a shader to `get_effect_shader` requires a
/// matching entry here (enforced by `effect_registry_matches_shaders`).
pub const EFFECTS: &[(&str, &str)] = &[
    ("bloom", "Soft glow bleeding out of bright areas"),
    (
        "crt_scanlines",
        "Horizontal scanlines with slight screen curvature",
    ),
    (
        "chromatic_aberration",
        "RGB channel split, strongest near the edges",
    ),
    ("vignette", "Darkens the corners to draw the eye inward"),
    (
        "film_grain",
        "Animated sensor noise (warning: inflates file size)",
    ),
    ("color_grading", "Cinematic contrast and colour tint"),
];

/// Shorthand names that expand to several effects (or none at all).
pub const EFFECT_PRESETS: &[(&str, &str)] = &[
    (
        "crt",
        "crt_scanlines + chromatic_aberration + vignette + film_grain + color_grading",
    ),
    ("all", "every effect listed above, in order"),
    (
        "none",
        "no effects at all, overriding the template's defaults",
    ),
];

/// Rejects unknown effect names before any expensive work begins.
///
/// Unknown names used to only produce a `log::warn!` mid-render, so a typo like
/// `vignete` yielded a successful video that was silently missing the effect.
pub fn validate_effects(effects: &[String]) -> Result<()> {
    for spec in effects {
        let (name, strength) = parse_effect_spec(spec)
            .map_err(|err| anyhow::anyhow!("{err}\n(effect was '{spec}')"))?;
        let known = EFFECTS.iter().any(|(e, _)| *e == name)
            || EFFECT_PRESETS.iter().any(|(p, _)| *p == name);
        if !known {
            let all: Vec<&str> = EFFECTS
                .iter()
                .chain(EFFECT_PRESETS.iter())
                .map(|(n, _)| *n)
                .collect();
            anyhow::bail!(
                "Unknown effect '{}'.\nAvailable effects: {}\nRun `sonica --list-effects` for descriptions.",
                name,
                all.join(", ")
            );
        }
        let _ = strength;
    }
    Ok(())
}

/// Whether resolving these specs produces any passes, including preset and
/// `none` semantics. Callers can avoid allocating unused scratch textures.
pub fn has_effects(effects: &[String]) -> Result<bool> {
    Ok(!expand_effects(effects)?.is_empty())
}

/// Parse one `name` or `name:strength` spec into its parts.
///
/// `name` must be lower-case alnum/underscore (matches the effect ids);
/// strength is finite and in 0.0..=10.0, because WGSL intensities are
/// multipliers — negatives or silly magnitudes are typos, not intent.
fn parse_effect_spec(spec: &str) -> Result<(String, f32)> {
    let (name, strength_str) = match spec.split_once(':') {
        Some((n, s)) => (n, s),
        None => (spec, ""),
    };

    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || name.is_empty()
    {
        anyhow::bail!("Invalid effect name '{name}'");
    }

    if strength_str.is_empty() {
        return Ok((name.to_string(), 1.0));
    }

    let strength: f32 = strength_str
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid effect strength '{strength_str}'"))?;
    if !strength.is_finite() || !(0.0..=10.0).contains(&strength) {
        anyhow::bail!("Effect strength must be between 0.0 and 10.0, got {strength}");
    }

    Ok((name.to_string(), strength))
}

/// One expanded effect with its strength multiplier.
#[derive(Clone, Debug)]
pub struct EffectSpec {
    pub name: String,
    pub strength: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct PostProcessUniforms {
    pub resolution: [f32; 2],
    pub time: f32,
    pub intensity: f32,
}

struct PostProcessPass {
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    strength: f32,
    bind_group: wgpu::BindGroup,
    source: wgpu::TextureView,
    name: String,
}

pub struct PostProcessChain {
    passes: Vec<PostProcessPass>,
    output_format: wgpu::TextureFormat,
}

impl PostProcessChain {
    pub fn new(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        effects: &[String],
        output_format: wgpu::TextureFormat,
    ) -> Result<Self> {
        // Only intermediate passes need persistent textures. The last pass
        // can target a different encoder surface on every frame.
        let expanded = expand_effects(effects)?;
        let inputs: Vec<_> = (0..expanded.len().min(2))
            .map(|_| frame::target(device, width, height))
            .collect();
        Self::from_targets(device, &expanded, output_format, &inputs)
    }

    /// Several sequential templates can share the same two scratch textures.
    /// Their final output must be independent of these targets so chains with
    /// different lengths cannot read and write the same texture in one pass.
    pub fn new_with_targets(
        device: &wgpu::Device,
        effects: &[String],
        output_format: wgpu::TextureFormat,
        targets: &[wgpu::TextureView; 2],
    ) -> Result<Self> {
        let expanded = expand_effects(effects)?;
        Self::from_targets(device, &expanded, output_format, targets)
    }

    fn from_targets(
        device: &wgpu::Device,
        expanded: &[EffectSpec],
        output_format: wgpu::TextureFormat,
        inputs: &[wgpu::TextureView],
    ) -> Result<Self> {
        let mut passes = Vec::with_capacity(expanded.len());
        for (index, effect) in expanded.iter().enumerate() {
            let shader = get_effect_shader(&effect.name)
                .ok_or_else(|| anyhow::anyhow!("Unknown effect: {}", effect.name))?;
            let format = if index + 1 == expanded.len() {
                output_format
            } else {
                TEXTURE_FORMAT
            };
            passes.push(PostProcessPass::new(
                device,
                &shader,
                &effect.name,
                effect.strength,
                &inputs[index % 2],
                format,
            )?);
        }
        Ok(Self {
            passes,
            output_format,
        })
    }

    pub fn template_format(&self) -> wgpu::TextureFormat {
        if self.passes.is_empty() {
            self.output_format
        } else {
            TEXTURE_FORMAT
        }
    }

    pub fn template_target<'a>(&'a self, output: &'a wgpu::TextureView) -> &'a wgpu::TextureView {
        self.passes.first().map_or(output, |pass| &pass.source)
    }

    /// The portable encoder can read back from the other ping-pong target
    /// after the last pass, saving a separate output texture.
    pub fn reusable_output(&self) -> Option<&wgpu::TextureView> {
        self.passes.iter().rev().nth(1).map(|pass| &pass.source)
    }

    pub fn run(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        time: f32,
        output: &wgpu::TextureView,
    ) {
        for (index, pass) in self.passes.iter().enumerate() {
            let uniforms = PostProcessUniforms {
                resolution: [
                    output.texture().width() as f32,
                    output.texture().height() as f32,
                ],
                time,
                intensity: pass.strength,
            };
            queue.write_buffer(&pass.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
            let destination = self
                .passes
                .get(index + 1)
                .map_or(output, |next| &next.source);
            frame::draw_fullscreen(
                encoder,
                &pass.name,
                destination,
                &pass.pipeline,
                &pass.bind_group,
            );
        }
    }
}

impl PostProcessPass {
    fn new(
        device: &wgpu::Device,
        shader_source: &str,
        name: &str,
        strength: f32,
        source: &wgpu::TextureView,
        format: wgpu::TextureFormat,
    ) -> Result<Self> {
        super::pipeline::with_error_scope(
            device,
            || format!("Effect shader '{name}' failed to compile"),
            || -> Self {
                let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some(name),
                    source: wgpu::ShaderSource::Wgsl(shader_source.into()),
                });

                let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("pp_sampler"),
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                });

                let bind_group_layout =
                    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some("pp_bind_group_layout"),
                        entries: &[
                            wgpu::BindGroupLayoutEntry {
                                binding: 0,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Buffer {
                                    ty: wgpu::BufferBindingType::Uniform,
                                    has_dynamic_offset: false,
                                    min_binding_size: None,
                                },
                                count: None,
                            },
                            wgpu::BindGroupLayoutEntry {
                                binding: 1,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Texture {
                                    sample_type: wgpu::TextureSampleType::Float {
                                        filterable: true,
                                    },
                                    view_dimension: wgpu::TextureViewDimension::D2,
                                    multisampled: false,
                                },
                                count: None,
                            },
                            wgpu::BindGroupLayoutEntry {
                                binding: 2,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                                count: None,
                            },
                        ],
                    });

                let pipeline_layout =
                    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("pp_pipeline_layout"),
                        bind_group_layouts: &[Some(&bind_group_layout)],
                        immediate_size: 0,
                    });

                let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("pp_render_pipeline"),
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_main"),
                        buffers: &[],
                        compilation_options: Default::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs_main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend: Some(wgpu::BlendState::REPLACE),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: Default::default(),
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        ..Default::default()
                    },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                });

                let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("pp_uniform_buffer"),
                    size: std::mem::size_of::<PostProcessUniforms>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });

                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("pp_bind_group"),
                    layout: &bind_group_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: uniform_buffer.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(source),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::Sampler(&sampler),
                        },
                    ],
                });

                Self {
                    pipeline,
                    uniform_buffer,
                    strength,
                    bind_group,
                    source: source.clone(),
                    name: name.to_string(),
                }
            },
        )
    }
}

fn expand_effects(effects: &[String]) -> Result<Vec<EffectSpec>, anyhow::Error> {
    let mut result = Vec::new();
    for spec_str in effects {
        let (name, strength) = parse_effect_spec(spec_str)?;
        match name.as_str() {
            "none" => return Ok(Vec::new()),
            // Preset strength scales every member of the preset.
            "crt" => {
                for member in [
                    "crt_scanlines",
                    "chromatic_aberration",
                    "vignette",
                    "film_grain",
                    "color_grading",
                ] {
                    result.push(EffectSpec {
                        name: member.into(),
                        strength,
                    });
                }
            }
            "all" => {
                result.extend(EFFECTS.iter().map(|(name, _)| EffectSpec {
                    name: name.to_string(),
                    strength,
                }));
            }
            _ => result.push(EffectSpec { name, strength }),
        }
    }
    Ok(result)
}

fn get_effect_shader(name: &str) -> Option<String> {
    // Shared fullscreen VS + postprocess-specific uniform struct used in all effects
    let common_header = r#"
struct PPUniforms {
    resolution: vec2<f32>,
    time: f32,
    intensity: f32,
};

@group(0) @binding(0) var<uniform> pp: PPUniforms;
@group(0) @binding(1) var input_tex: texture_2d<f32>;
@group(0) @binding(2) var input_sampler: sampler;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOutput {
    var out: VertexOutput;
    let x = f32(i32(vertex_index) / 2) * 4.0 - 1.0;
    let y = f32(i32(vertex_index) % 2) * 4.0 - 1.0;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}
"#;

    let fragment = match name {
        "bloom" => {
            r#"
fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let texel_size = 1.0 / pp.resolution;
    var color = textureSample(input_tex, input_sampler, in.uv).rgb;

    // Extract bright areas and blur
    var bloom_color = vec3<f32>(0.0);
    let radius = 4;
    var total_weight = 0.0;

    for (var x = -radius; x <= radius; x++) {
        for (var y = -radius; y <= radius; y++) {
            let offset = vec2<f32>(f32(x), f32(y)) * texel_size * 2.0;
            let sample_color = textureSample(input_tex, input_sampler, in.uv + offset).rgb;
            let lum = luminance(sample_color);
            let threshold = 0.6;
            if lum > threshold {
                let w = 1.0 / (1.0 + f32(x * x + y * y));
                bloom_color += sample_color * w;
                total_weight += w;
            }
        }
    }

    if total_weight > 0.0 {
        bloom_color /= total_weight;
    }

    color += bloom_color * 0.4 * pp.intensity;
    return vec4<f32>(color, 1.0);
}
"#
        }
        "chromatic_aberration" => {
            r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let center = vec2<f32>(0.5, 0.5);
    let dir = in.uv - center;
    let dist = length(dir);
    let offset = dir * dist * 0.008 * pp.intensity;

    let r = textureSample(input_tex, input_sampler, in.uv + offset).r;
    let g = textureSample(input_tex, input_sampler, in.uv).g;
    let b = textureSample(input_tex, input_sampler, in.uv - offset).b;

    return vec4<f32>(r, g, b, 1.0);
}
"#
        }
        "vignette" => {
            r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    var color = textureSample(input_tex, input_sampler, in.uv).rgb;

    let center = vec2<f32>(0.5, 0.5);
    let dist = distance(in.uv, center) * 1.4142;
    let vignette = 1.0 - smoothstep(0.4, 1.2, dist) * 0.7 * pp.intensity;
    color *= vignette;

    return vec4<f32>(color, 1.0);
}
"#
        }
        "film_grain" => {
            r#"
fn hash(p: vec2<f32>) -> f32 {
    var p3 = fract(vec3<f32>(p.x, p.y, p.x) * 0.1031);
    p3 += dot(p3, vec3<f32>(p3.y + 33.33, p3.z + 33.33, p3.x + 33.33));
    return fract((p3.x + p3.y) * p3.z);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    var color = textureSample(input_tex, input_sampler, in.uv).rgb;

    let noise = hash(in.uv * pp.resolution + vec2<f32>(pp.time * 1000.0, pp.time * 573.0));
    let grain = (noise - 0.5) * 0.08 * pp.intensity;
    color += vec3<f32>(grain);

    return vec4<f32>(color, 1.0);
}
"#
        }
        "crt_scanlines" => {
            r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Barrel distortion
    let center = in.uv - vec2<f32>(0.5, 0.5);
    let dist2 = dot(center, center);
    let barrel = 0.15 * pp.intensity;
    let distorted_uv = in.uv + center * dist2 * barrel;

    // textureSample must stay in uniform control flow, so the out-of-bounds
    // early return is a mask: sample always (clamped UV) and black out pixels
    // whose distorted position left the screen.
    let inside = f32(
        distorted_uv.x >= 0.0 && distorted_uv.x <= 1.0
            && distorted_uv.y >= 0.0 && distorted_uv.y <= 1.0
    );
    var color = textureSample(input_tex, input_sampler, clamp(distorted_uv, vec2<f32>(0.0), vec2<f32>(1.0))).rgb;
    color *= inside;

    // Scanlines
    let scanline_freq = pp.resolution.y * 0.5;
    let scanline = sin(distorted_uv.y * scanline_freq * 3.14159) * 0.5 + 0.5;
    let scanline_intensity = 0.15 * pp.intensity;
    color *= 1.0 - scanline_intensity * (1.0 - scanline);

    // Phosphor dot pattern
    let pixel_pos = distorted_uv * pp.resolution;
    let dot = sin(pixel_pos.x * 3.14159 * 1.0) * 0.5 + 0.5;
    color *= 1.0 - 0.05 * pp.intensity * (1.0 - dot);

    return vec4<f32>(color, 1.0);
}
"#
        }
        "color_grading" => {
            r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let original = textureSample(input_tex, input_sampler, in.uv).rgb;
    var color = original;

    // Contrast boost
    let contrast = 1.15;
    color = (color - 0.5) * contrast + 0.5;

    // Slight warm tint
    color.r *= 1.02;
    color.b *= 0.98;

    // Saturation boost
    let gray = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    let saturation = 1.1;
    color = mix(vec3<f32>(gray), color, saturation);

    // Clamp
    color = clamp(mix(original, color, pp.intensity), vec3<f32>(0.0), vec3<f32>(1.0));

    return vec4<f32>(color, 1.0);
}
"#
        }
        _ => return None,
    };

    Some(format!("{}{}", common_header, fragment))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_allocation_follows_effect_expansion() {
        for specs in [
            vec![],
            vec!["none"],
            vec!["none:0.5"],
            vec!["bloom", "none:2"],
            vec!["none", "crt"],
        ] {
            let specs: Vec<_> = specs.into_iter().map(String::from).collect();
            assert!(!has_effects(&specs).unwrap(), "{specs:?}");
        }
        for specs in [vec!["bloom"], vec!["crt:0.5"], vec!["color_grading:0"]] {
            let specs: Vec<_> = specs.into_iter().map(String::from).collect();
            assert!(has_effects(&specs).unwrap(), "{specs:?}");
        }
        assert!(has_effects(&["bloom:not-a-number".into()]).is_err());
    }

    /// The registry drives `--help` and validation, so an effect that has a
    /// shader but no entry would be undocumented and rejected as a typo.
    #[test]
    fn effect_registry_matches_shaders() {
        for (name, _) in EFFECTS {
            assert!(
                get_effect_shader(name).is_some(),
                "EFFECTS lists '{name}' but get_effect_shader has no shader for it"
            );
        }
    }

    #[test]
    fn presets_expand_to_known_effects() {
        for (preset, _) in EFFECT_PRESETS {
            for spec in expand_effects(&[preset.to_string()]).unwrap() {
                assert!(
                    get_effect_shader(&spec.name).is_some(),
                    "preset '{preset}' expands to unknown effect '{}'",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn validate_effects_rejects_typos_and_accepts_presets() {
        assert!(validate_effects(&["vignete".to_string()]).is_err());
        assert!(validate_effects(&["vignette".to_string(), "crt".to_string()]).is_ok());
    }

    #[test]
    fn effect_strength_specs_parse_and_validate() {
        assert!(validate_effects(&["bloom:0.5".to_string()]).is_ok());
        assert!(validate_effects(&["crt:2.0".to_string()]).is_ok());
        assert!(validate_effects(&["bloom:0".to_string()]).is_ok());
        // Out of range / unparsable / unnamed
        assert!(validate_effects(&["bloom:11".to_string()]).is_err());
        assert!(validate_effects(&["bloom:-1".to_string()]).is_err());
        assert!(validate_effects(&["bloom:abc".to_string()]).is_err());
        assert!(validate_effects(&[":0.5".to_string()]).is_err());
        assert!(validate_effects(&["bloom:".to_string()]).is_ok()); // empty strength == 1.0

        let expanded = expand_effects(&["bloom:0.5".to_string()]).unwrap();
        assert_eq!(expanded.len(), 1);
        assert_eq!(expanded[0].name, "bloom");
        assert_eq!(expanded[0].strength, 0.5);

        // Preset scaling propagates to all members.
        let crt = expand_effects(&["crt:0.4".to_string()]).unwrap();
        assert_eq!(crt.len(), 5);
        assert!(crt.iter().all(|spec| spec.strength == 0.4));
    }

    /// Full naga validation (uniformity rules, types, addressing) of every
    /// effect shader, matching what the runtime backends enforce. This used to
    /// be a runtime failure only: a data-dependent early return feeding
    /// textureSample is rejected by stricter backends.
    #[test]
    fn effect_shaders_pass_strict_wgsl_validation() {
        let validate = |shader: &str| {
            let module =
                naga::front::wgsl::parse_str(shader).expect("WGSL parsed without syntax errors");
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::default(),
            )
            .validate(&module)
            .expect("WGSL module validation passed")
        };

        for (name, _) in EFFECTS {
            let shader = get_effect_shader(name).unwrap();
            validate(&shader);
        }
    }

    /// The composed per-effect source builds on a shared header; assert the
    /// header itself is also valid (guards future refactors of the common VS).
    #[test]
    fn common_vertex_block_passes_wgsl_validation() {
        // A minimal fragment referencing the header's bindings.
        let fragment = r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSampleLevel(
        input_tex,
        input_sampler,
        in.uv,
        0.0
    ).rgb, 1.0);
}
"#;
        let shader = format!("{}{}", common_vertex_header(), fragment);
        let module = naga::front::wgsl::parse_str(&shader).expect("WGSL parse");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .expect("valid WGSL");
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn effect_strength_controls_rendered_pixels() -> Result<()> {
        use crate::render::gpu::GpuContext;
        use wgpu::util::DeviceExt;

        let GpuContext { device, queue } = GpuContext::new(None)?;
        let original: Vec<u8> = (0..256u32)
            .flat_map(|i| {
                [
                    (40 + i % 160) as u8,
                    (90 + i % 100) as u8,
                    (120 + i % 120) as u8,
                    255,
                ]
            })
            .collect();
        let source = device
            .create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: Some("effect_test_source"),
                    size: wgpu::Extent3d {
                        width: 64,
                        height: 4,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: TEXTURE_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                Default::default(),
                &original,
            )
            .create_view(&Default::default());

        let render = |name: &str, strength: f32| -> Result<Vec<u8>> {
            let pass = PostProcessPass::new(
                &device,
                &get_effect_shader(name).unwrap(),
                name,
                strength,
                &source,
                TEXTURE_FORMAT,
            )?;
            queue.write_buffer(
                &pass.uniform_buffer,
                0,
                bytemuck::bytes_of(&PostProcessUniforms {
                    resolution: [64.0, 4.0],
                    time: 1.0,
                    intensity: strength,
                }),
            );
            let output = frame::target(&device, 64, 4);
            let readback = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("effect_test_readback"),
                size: 1024,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut commands = device.create_command_encoder(&Default::default());
            frame::draw_fullscreen(
                &mut commands,
                name,
                &output,
                &pass.pipeline,
                &pass.bind_group,
            );
            commands.copy_texture_to_buffer(
                output.texture().as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: None,
                    },
                },
                output.texture().size(),
            );
            let submission = queue.submit([commands.finish()]);
            let (sender, receiver) = std::sync::mpsc::channel();
            readback
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    let _ = sender.send(result);
                });
            device.poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(10)),
            })?;
            receiver.recv()??;
            let pixels = readback.slice(..).get_mapped_range()?.to_vec();
            readback.unmap();
            Ok(pixels)
        };

        for (name, _) in EFFECTS {
            let zero = render(name, 0.0)?;
            assert!(
                zero.iter()
                    .zip(&original)
                    .all(|(actual, expected)| actual.abs_diff(*expected) <= 1),
                "{name}: strength zero changed source pixels"
            );
        }
        for name in ["color_grading", "crt_scanlines"] {
            let zero = render(name, 0.0)?;
            let normal = render(name, 1.0)?;
            let strong = render(name, 10.0)?;
            assert_ne!(normal, zero, "{name}: normal strength is ineffective");
            assert_ne!(strong, normal, "{name}: strength is ignored");
        }
        Ok(())
    }

    /// The header shared by all effect shaders, surfaced separately so the
    /// header's vertex block can be validated on its own too.
    ///
    /// It is recovered from a known effect's composed source: everything
    /// before the fragment body's first `@fragment` marker.
    #[cfg(test)]
    fn common_vertex_header() -> String {
        let composed = get_effect_shader("vignette").expect("vignette exists");
        composed
            .split("@fragment")
            .next()
            .expect("vignette contains a fragment entry point")
            .to_string()
    }
}
