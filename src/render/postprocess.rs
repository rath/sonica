use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use wgpu;

use super::frame::{self, TEXTURE_FORMAT};
use super::pipeline::FrameUniforms;
use super::scene::SceneUniforms;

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
    (
        "palette_map",
        "Map luminance through the scene's three-colour palette",
    ),
    (
        "soft_refraction",
        "Audio-responsive distortion through a soft glass surface",
    ),
    (
        "surface_relief",
        "Directional lighting from small image details",
    ),
    (
        "temporal_trails",
        "Persistent motion trails with frame-rate-independent decay",
    ),
    ("soft_diffusion", "Restrained diffusion around bright areas"),
    (
        "print_texture",
        "Stable, fine paper grain and ordered dithering",
    ),
];

/// Shorthand names that expand to several effects (or none at all).
pub const EFFECT_PRESETS: &[(&str, &str)] = &[
    (
        "crt",
        "crt_scanlines + chromatic_aberration + vignette + film_grain + color_grading",
    ),
    (
        "paper",
        "palette_map + subtle surface_relief + print_texture",
    ),
    ("glass", "soft_refraction + restrained soft_diffusion"),
    ("echo", "temporal_trails + restrained soft_diffusion"),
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
    /// Bass, mid, high and RMS energy, normalized to 0..=1.
    pub audio: [f32; 4],
    /// Spectral flux, beat envelope, beat phase and onset flag.
    pub events: [f32; 4],
    /// Frame interval, valid-history flag, and padding.
    pub temporal: [f32; 4],
    pub scene: SceneUniforms,
}

impl Default for PostProcessUniforms {
    fn default() -> Self {
        Self {
            resolution: [1.0, 1.0],
            time: 0.0,
            intensity: 1.0,
            audio: [0.0; 4],
            events: [0.0; 4],
            temporal: [1.0 / 30.0, 0.0, 0.0, 0.0],
            scene: SceneUniforms::default(),
        }
    }
}

/// History belongs to an effect occurrence, not to a shared scratch target.
/// Its float attachments retain low-amplitude tails without 8-bit rounding.
struct TemporalHistory {
    targets: [wgpu::TextureView; 2],
    inputs: [wgpu::BindGroup; 2],
    copies: [wgpu::BindGroup; 2],
    copy_pipeline: wgpu::RenderPipeline,
    write_index: usize,
    valid: bool,
}

/// Bright-pass extraction and a separable Gaussian run at quarter resolution.
/// Only their compositing pass touches every output pixel.
struct Diffusion {
    targets: [wgpu::TextureView; 2],
    extract: wgpu::RenderPipeline,
    horizontal: wgpu::RenderPipeline,
    vertical: wgpu::RenderPipeline,
    extract_input: wgpu::BindGroup,
    horizontal_input: wgpu::BindGroup,
    vertical_input: wgpu::BindGroup,
}

struct PostProcessPass {
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    strength: f32,
    bind_group: wgpu::BindGroup,
    source: wgpu::TextureView,
    name: String,
    history: Option<TemporalHistory>,
    diffusion: Option<Diffusion>,
}

pub struct PostProcessChain {
    passes: Vec<PostProcessPass>,
    output_format: wgpu::TextureFormat,
    previous_frame: Option<(u32, f32)>,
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
            previous_frame: None,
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

    /// Invalidate histories without a device wait or eager texture clear. The
    /// first following draw ignores old texels and fully overwrites its target.
    pub fn reset_history(&mut self) {
        self.previous_frame = None;
        for pass in &mut self.passes {
            if let Some(history) = &mut pass.history {
                history.valid = false;
            }
        }
    }

    pub fn run_with_scene(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        frame: &FrameUniforms,
        scene: &SceneUniforms,
        output: &wgpu::TextureView,
    ) {
        let dt = 1.0 / frame.fps.max(1.0);
        if self.previous_frame.is_some_and(|(index, time)| {
            frame.frame != index.saturating_add(1)
                || frame.time < time
                || frame.time - time > (dt * 3.0).max(0.25)
        }) {
            self.reset_history();
        }
        self.previous_frame = Some((frame.frame, frame.time));

        for index in 0..self.passes.len() {
            // Clone only the inexpensive GPU handle, never a frame's pixels.
            let destination = self
                .passes
                .get(index + 1)
                .map_or_else(|| output.clone(), |next| next.source.clone());
            let pass = &mut self.passes[index];
            let uniforms = PostProcessUniforms {
                resolution: [
                    output.texture().width() as f32,
                    output.texture().height() as f32,
                ],
                time: frame.time,
                intensity: pass.strength,
                audio: [frame.bass, frame.mid, frame.high, frame.rms],
                events: [
                    frame.spectral_flux,
                    frame.beat_intensity,
                    frame.beat_phase,
                    frame.is_beat,
                ],
                temporal: [
                    dt,
                    u8::from(pass.history.as_ref().is_some_and(|history| history.valid)) as f32,
                    0.0,
                    0.0,
                ],
                scene: *scene,
            };
            queue.write_buffer(&pass.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
            pass.draw(encoder, &destination);
        }
    }
}

impl PostProcessPass {
    fn draw(&mut self, encoder: &mut wgpu::CommandEncoder, destination: &wgpu::TextureView) {
        if let Some(diffusion) = &self.diffusion {
            frame::draw_fullscreen(
                encoder,
                "diffusion_extract",
                &diffusion.targets[0],
                &diffusion.extract,
                &diffusion.extract_input,
            );
            frame::draw_fullscreen(
                encoder,
                "diffusion_horizontal",
                &diffusion.targets[1],
                &diffusion.horizontal,
                &diffusion.horizontal_input,
            );
            frame::draw_fullscreen(
                encoder,
                "diffusion_vertical",
                &diffusion.targets[0],
                &diffusion.vertical,
                &diffusion.vertical_input,
            );
        }
        if let Some(history) = &mut self.history {
            let index = history.write_index;
            frame::draw_fullscreen(
                encoder,
                &self.name,
                &history.targets[index],
                &self.pipeline,
                &history.inputs[index],
            );
            // Publish before overlays. Encoder surfaces may be BGRA, have
            // different usages, or be reused by the native video writer.
            frame::draw_fullscreen(
                encoder,
                "temporal_trails_publish",
                destination,
                &history.copy_pipeline,
                &history.copies[index],
            );
            history.write_index ^= 1;
            history.valid = true;
        } else {
            frame::draw_fullscreen(
                encoder,
                &self.name,
                destination,
                &self.pipeline,
                &self.bind_group,
            );
        }
    }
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
                let temporal = name == "temporal_trails" && strength > 0.0;
                let diffuse = name == "soft_diffusion" && strength > 0.0;
                // A disabled temporal effect is an ordinary identity pass: no
                // history textures, float conversion, or stale pixels.
                let identity = get_effect_shader("identity").expect("identity shader");
                let shader_source =
                    if matches!(name, "temporal_trails" | "soft_diffusion") && strength == 0.0 {
                        identity.as_str()
                    } else {
                        shader_source
                    };
                let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("pp_sampler"),
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                });
                let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("pp_uniform_buffer"),
                    size: std::mem::size_of::<PostProcessUniforms>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let layout = effect_layout(device, temporal || diffuse);
                let pipeline = effect_pipeline(
                    device,
                    shader_source,
                    name,
                    &layout,
                    if temporal {
                        wgpu::TextureFormat::Rgba16Float
                    } else {
                        format
                    },
                );
                let history = temporal.then(|| {
                    let targets = std::array::from_fn(|_| {
                        device
                            .create_texture(&wgpu::TextureDescriptor {
                                label: Some("temporal_trails_history"),
                                size: source.texture().size(),
                                mip_level_count: 1,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format: wgpu::TextureFormat::Rgba16Float,
                                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                                    | wgpu::TextureUsages::TEXTURE_BINDING,
                                view_formats: &[],
                            })
                            .create_view(&Default::default())
                    });
                    let inputs = std::array::from_fn(|index| {
                        effect_bind_group(
                            device,
                            &layout,
                            &uniform_buffer,
                            source,
                            &sampler,
                            Some(&targets[index ^ 1]),
                        )
                    });
                    let copy_layout = effect_layout(device, false);
                    let copy_pipeline = effect_pipeline(
                        device,
                        &identity,
                        "temporal_trails_publish",
                        &copy_layout,
                        format,
                    );
                    let copies = std::array::from_fn(|index| {
                        effect_bind_group(
                            device,
                            &copy_layout,
                            &uniform_buffer,
                            &targets[index],
                            &sampler,
                            None,
                        )
                    });
                    TemporalHistory {
                        targets,
                        inputs,
                        copies,
                        copy_pipeline,
                        write_index: 0,
                        valid: false,
                    }
                });
                let diffusion = diffuse.then(|| {
                    let targets = std::array::from_fn(|_| {
                        device
                            .create_texture(&wgpu::TextureDescriptor {
                                label: Some("soft_diffusion_scratch"),
                                size: wgpu::Extent3d {
                                    width: source.texture().width().div_ceil(4).max(1),
                                    height: source.texture().height().div_ceil(4).max(1),
                                    depth_or_array_layers: 1,
                                },
                                mip_level_count: 1,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format: wgpu::TextureFormat::Rgba16Float,
                                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                                    | wgpu::TextureUsages::TEXTURE_BINDING,
                                view_formats: &[],
                            })
                            .create_view(&Default::default())
                    });
                    let blur_layout = effect_layout(device, false);
                    let make_pipeline = |name| {
                        effect_pipeline(
                            device,
                            &get_effect_shader(name).expect("diffusion shader"),
                            name,
                            &blur_layout,
                            wgpu::TextureFormat::Rgba16Float,
                        )
                    };
                    let extract = make_pipeline("diffusion_extract");
                    let horizontal = make_pipeline("diffusion_horizontal");
                    let vertical = make_pipeline("diffusion_vertical");
                    let make_input = |source| {
                        effect_bind_group(
                            device,
                            &blur_layout,
                            &uniform_buffer,
                            source,
                            &sampler,
                            None,
                        )
                    };
                    Diffusion {
                        extract_input: make_input(source),
                        horizontal_input: make_input(&targets[0]),
                        vertical_input: make_input(&targets[1]),
                        targets,
                        extract,
                        horizontal,
                        vertical,
                    }
                });
                let bind_group = if let Some(history) = &history {
                    history.inputs[0].clone()
                } else if let Some(diffusion) = &diffusion {
                    effect_bind_group(
                        device,
                        &layout,
                        &uniform_buffer,
                        source,
                        &sampler,
                        Some(&diffusion.targets[0]),
                    )
                } else {
                    effect_bind_group(device, &layout, &uniform_buffer, source, &sampler, None)
                };
                Self {
                    pipeline,
                    uniform_buffer,
                    strength,
                    bind_group,
                    source: source.clone(),
                    name: name.to_string(),
                    history,
                    diffusion,
                }
            },
        )
    }
}

fn effect_layout(device: &wgpu::Device, history: bool) -> wgpu::BindGroupLayout {
    let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let mut entries = vec![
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
        texture_entry(1),
        wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
    ];
    if history {
        entries.push(texture_entry(3));
    }
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("pp_bind_group_layout"),
        entries: &entries,
    })
}

fn effect_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    source: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    history: Option<&wgpu::TextureView>,
) -> wgpu::BindGroup {
    let mut entries = vec![
        wgpu::BindGroupEntry {
            binding: 0,
            resource: uniforms.as_entire_binding(),
        },
        wgpu::BindGroupEntry {
            binding: 1,
            resource: wgpu::BindingResource::TextureView(source),
        },
        wgpu::BindGroupEntry {
            binding: 2,
            resource: wgpu::BindingResource::Sampler(sampler),
        },
    ];
    if let Some(history) = history {
        entries.push(wgpu::BindGroupEntry {
            binding: 3,
            resource: wgpu::BindingResource::TextureView(history),
        });
    }
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("pp_bind_group"),
        layout,
        entries: &entries,
    })
}

fn effect_pipeline(
    device: &wgpu::Device,
    source: &str,
    name: &str,
    layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(name),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("pp_pipeline_layout"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(name),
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
    })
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
            "paper" | "glass" | "echo" => {
                let members: &[(&str, f32)] = match name.as_str() {
                    "paper" => &[
                        ("palette_map", 1.0),
                        ("surface_relief", 0.35),
                        ("print_texture", 0.35),
                    ],
                    "glass" => &[("soft_refraction", 0.7), ("soft_diffusion", 0.4)],
                    _ => &[("temporal_trails", 1.0), ("soft_diffusion", 0.25)],
                };
                result.extend(members.iter().map(|(name, scale)| EffectSpec {
                    name: (*name).into(),
                    strength: strength * scale,
                }));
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
    audio: vec4<f32>,
    events: vec4<f32>,
    temporal: vec4<f32>,
    background: vec4<f32>,
    foreground: vec4<f32>,
    accent: vec4<f32>,
    motion: vec4<f32>,
    rhythm: vec4<f32>,
    dynamics: vec4<f32>,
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
        "identity" => {
            r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return textureSampleLevel(input_tex, input_sampler, in.uv, 0.0);
}
"#
        }
        "palette_map" => {
            r#"
fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let original = textureSampleLevel(input_tex, input_sampler, in.uv, 0.0);
    let value = clamp(luminance(original.rgb), 0.0, 1.0);
    // Keep dark and light endpoints in luminance order for both paper and
    // dark palettes. The accent occupies the middle of the tonal range.
    let background_is_dark = luminance(pp.background.rgb) < luminance(pp.foreground.rgb);
    let low = select(pp.foreground.rgb, pp.background.rgb, background_is_dark);
    let high = select(pp.background.rgb, pp.foreground.rgb, background_is_dark);
    let first = mix(low, pp.accent.rgb, smoothstep(0.0, 0.55, value));
    let mapped = mix(first, high, smoothstep(0.45, 1.0, value));
    return vec4<f32>(mix(original.rgb, mapped, min(pp.intensity, 1.0)), original.a);
}
"#
        }
        "soft_refraction" => {
            r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let aspect = pp.resolution.x / max(pp.resolution.y, 1.0);
    let p = (in.uv - vec2<f32>(0.5)) * vec2<f32>(aspect, 1.0);
    let time = pp.time * 0.12 + pp.motion.y * 0.05;
    let wave_a = dot(p, vec2<f32>(3.8, 2.4)) + time;
    let wave_b = dot(p, vec2<f32>(-2.2, 5.1)) - time * 0.7;
    let surface = vec2<f32>(
        cos(wave_a) * 0.65 - sin(wave_b) * 0.35,
        cos(wave_b) * 0.65 + sin(wave_a) * 0.35
    );
    let edge = smoothstep(vec2<f32>(0.0), vec2<f32>(0.12), in.uv)
        * smoothstep(vec2<f32>(0.0), vec2<f32>(0.12), vec2<f32>(1.0) - in.uv);
    let response = 0.5 + pp.audio.x * 0.55 + pp.events.x * 0.3;
    let offset = surface * vec2<f32>(1.0 / max(aspect, 0.001), 1.0)
        * (0.012 * pp.intensity * response * edge.x * edge.y);
    return textureSampleLevel(input_tex, input_sampler, in.uv + offset, 0.0);
}
"#
        }
        "surface_relief" => {
            r#"
fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let original = textureSampleLevel(input_tex, input_sampler, in.uv, 0.0);
    let delta = vec2<f32>(1.5) / max(pp.resolution, vec2<f32>(1.0));
    let left = luminance(textureSampleLevel(input_tex, input_sampler, in.uv - vec2<f32>(delta.x, 0.0), 0.0).rgb);
    let right = luminance(textureSampleLevel(input_tex, input_sampler, in.uv + vec2<f32>(delta.x, 0.0), 0.0).rgb);
    let top = luminance(textureSampleLevel(input_tex, input_sampler, in.uv - vec2<f32>(0.0, delta.y), 0.0).rgb);
    let bottom = luminance(textureSampleLevel(input_tex, input_sampler, in.uv + vec2<f32>(0.0, delta.y), 0.0).rgb);
    let normal = normalize(vec3<f32>((left - right) * 3.0, (top - bottom) * 3.0, 1.0));
    let light = normalize(vec3<f32>(-0.45, -0.6, 0.8));
    let relief = dot(normal, light) - light.z;
    let color = original.rgb + vec3<f32>(relief * pp.intensity * 0.24);
    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)), original.a);
}
"#
        }
        "temporal_trails" => {
            r#"
@group(0) @binding(3) var history_tex: texture_2d<f32>;

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let current = textureSampleLevel(input_tex, input_sampler, in.uv, 0.0);
    // A gentle flow is expressed in UV / second, not UV / frame.
    let flow = vec2<f32>(sin(pp.time * 0.17), cos(pp.time * 0.13))
        * pp.events.x * 0.009 * pp.temporal.x;
    let previous = textureSampleLevel(history_tex, input_sampler, in.uv - flow, 0.0);
    let half_life = max(pp.intensity * 0.18, 0.000001);
    let retention = exp2(-pp.temporal.x / half_life) * pp.temporal.y;
    // Symmetric persistence works on both dark scenes and light paper.
    return vec4<f32>(mix(current.rgb, previous.rgb, retention), current.a);
}
"#
        }
        "soft_diffusion" => {
            r#"
@group(0) @binding(3) var diffusion_tex: texture_2d<f32>;

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let original = textureSampleLevel(input_tex, input_sampler, in.uv, 0.0);
    let glow = textureSampleLevel(diffusion_tex, input_sampler, in.uv, 0.0).rgb;
    // Bounded LDR diffusion, preserving white instead of clipping highlights.
    let color = original.rgb + glow * (vec3<f32>(1.0) - original.rgb) * min(pp.intensity * 0.2, 1.0);
    return vec4<f32>(color, original.a);
}
"#
        }
        "diffusion_extract" => {
            r#"
fn highlight(uv: vec2<f32>) -> vec3<f32> {
    let color = textureSampleLevel(input_tex, input_sampler, uv, 0.0).rgb;
    let luminance = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    return color * smoothstep(0.55, 1.0, luminance);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Linear-filtered taps cover the 4x4 source footprint while downsampling.
    let delta = vec2<f32>(1.0) / vec2<f32>(textureDimensions(input_tex));
    let sum = highlight(in.uv + delta) + highlight(in.uv - delta)
        + highlight(in.uv + vec2<f32>(delta.x, -delta.y))
        + highlight(in.uv + vec2<f32>(-delta.x, delta.y));
    return vec4<f32>(sum * 0.25, 1.0);
}
"#
        }
        "diffusion_horizontal" | "diffusion_vertical" => {
            r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let delta = DIFFUSION_AXIS / vec2<f32>(textureDimensions(input_tex));
    // Symmetric, normalized nine-tap Gaussian. The same pixels are never
    // sampled and written by one pass.
    var color = textureSampleLevel(input_tex, input_sampler, in.uv, 0.0).rgb * 0.2270270270;
    let weights = array<f32, 4>(0.1945945946, 0.1216216216, 0.0540540541, 0.0162162162);
    for (var i = 0u; i < 4u; i++) {
        let offset = delta * f32(i + 1u);
        color += (textureSampleLevel(input_tex, input_sampler, in.uv + offset, 0.0).rgb
            + textureSampleLevel(input_tex, input_sampler, in.uv - offset, 0.0).rgb) * weights[i];
    }
    return vec4<f32>(color, 1.0);
}
"#
        }
        "print_texture" => {
            r#"
fn hash(p: vec2<f32>) -> f32 {
    var p3 = fract(vec3<f32>(p.x, p.y, p.x) * 0.1031);
    p3 += dot(p3, vec3<f32>(p3.y + 33.33, p3.z + 33.33, p3.x + 33.33));
    return fract((p3.x + p3.y) * p3.z);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let original = textureSampleLevel(input_tex, input_sampler, in.uv, 0.0);
    let pixel = vec2<u32>(in.position.xy);
    let matrix = array<f32, 16>(0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0,
        3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    let threshold = (matrix[(pixel.y % 4u) * 4u + pixel.x % 4u] + 0.5) / 16.0;
    let seed = vec2<f32>(pp.background.w % 251.0, floor(pp.background.w / 251.0) % 241.0);
    let fiber = hash(floor(in.position.xy / 2.0) + seed) - 0.5;
    let printed = floor(original.rgb * 48.0 + vec3<f32>(threshold)) / 48.0 + vec3<f32>(fiber * 0.008);
    let color = original.rgb + (printed - original.rgb) * pp.intensity;
    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)), original.a);
}
"#
        }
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

    let specialization = match name {
        "diffusion_horizontal" => "const DIFFUSION_AXIS: vec2<f32> = vec2<f32>(1.0, 0.0);\n",
        "diffusion_vertical" => "const DIFFUSION_AXIS: vec2<f32> = vec2<f32>(0.0, 1.0);\n",
        _ => "",
    };
    Some(format!("{common_header}{specialization}{fragment}"))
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

    #[test]
    fn uniforms_match_wgsl_alignment() {
        assert_eq!(std::mem::size_of::<PostProcessUniforms>(), 160);
        assert_eq!(std::mem::offset_of!(PostProcessUniforms, audio), 16);
        assert_eq!(std::mem::offset_of!(PostProcessUniforms, scene), 64);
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

        for name in EFFECTS.iter().map(|(name, _)| *name).chain([
            "identity",
            "diffusion_extract",
            "diffusion_horizontal",
            "diffusion_vertical",
        ]) {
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
                if i % 32 < 6 {
                    return [250, 245, 240, 255];
                }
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
            render_test_effect(
                &device,
                &queue,
                &source,
                name,
                PostProcessUniforms {
                    time: 1.0,
                    intensity: strength,
                    ..Default::default()
                },
            )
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
        for name in [
            "color_grading",
            "crt_scanlines",
            "soft_refraction",
            "surface_relief",
            "soft_diffusion",
            "print_texture",
        ] {
            let zero = render(name, 0.0)?;
            let normal = render(name, 1.0)?;
            let strong = render(name, 10.0)?;
            assert_ne!(normal, zero, "{name}: normal strength is ineffective");
            assert_ne!(strong, normal, "{name}: strength is ignored");
        }
        assert_ne!(
            render("palette_map", 1.0)?,
            original,
            "palette mapping is ineffective"
        );
        Ok(())
    }

    fn render_test_effect(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &wgpu::TextureView,
        name: &str,
        mut uniforms: PostProcessUniforms,
    ) -> Result<Vec<u8>> {
        let mut pass = PostProcessPass::new(
            device,
            &get_effect_shader(name).unwrap(),
            name,
            uniforms.intensity,
            source,
            TEXTURE_FORMAT,
        )?;
        uniforms.resolution = [
            source.texture().width() as f32,
            source.texture().height() as f32,
        ];
        queue.write_buffer(&pass.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
        let output = frame::target(device, source.texture().width(), source.texture().height());
        let mut commands = device.create_command_encoder(&Default::default());
        pass.draw(&mut commands, &output);
        queue.submit([commands.finish()]);
        read_test_target(device, queue, &output)
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn refraction_responds_to_audio_while_print_grain_stays_stable() -> Result<()> {
        use crate::render::gpu::GpuContext;
        use wgpu::util::DeviceExt;
        let GpuContext { device, queue } = GpuContext::new(None)?;
        let pixels: Vec<u8> = (0..64 * 32)
            .flat_map(|i| {
                let stripe = if (i % 64) % 8 < 4 { 30 } else { 220 };
                [stripe, 100, 180, 255]
            })
            .collect();
        let source = device
            .create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: Some("refraction_test_stripes"),
                    size: wgpu::Extent3d {
                        width: 64,
                        height: 32,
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
                &pixels,
            )
            .create_view(&Default::default());
        let quiet = PostProcessUniforms::default();
        let loud = PostProcessUniforms {
            audio: [1.0; 4],
            events: [1.0; 4],
            ..quiet
        };
        let still = render_test_effect(&device, &queue, &source, "soft_refraction", quiet)?;
        let moving = render_test_effect(&device, &queue, &source, "soft_refraction", loud)?;
        assert_ne!(still, moving, "audio inputs do not affect refraction");
        let print_a = render_test_effect(&device, &queue, &source, "print_texture", quiet)?;
        let print_b = render_test_effect(
            &device,
            &queue,
            &source,
            "print_texture",
            PostProcessUniforms { time: 7.0, ..loud },
        )?;
        assert_eq!(
            print_a, print_b,
            "paper grain should not shimmer with time or audio"
        );
        Ok(())
    }

    fn clear_target(
        commands: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        color: wgpu::Color,
    ) {
        let _pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("test_clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(color),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }

    fn read_test_target(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
    ) -> Result<Vec<u8>> {
        assert_eq!(target.texture().width(), 64);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("effect_test_readback"),
            size: 256 * u64::from(target.texture().height()),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut commands = device.create_command_encoder(&Default::default());
        commands.copy_texture_to_buffer(
            target.texture().as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: None,
                },
            },
            target.texture().size(),
        );
        queue.submit([commands.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        frame::collect(device, &receiver)??;
        let result = readback.slice(..).get_mapped_range()?.to_vec();
        readback.unmap();
        Ok(result)
    }

    fn temporal_frame(
        chain: &mut PostProcessChain,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        output: &wgpu::TextureView,
        frame_number: u32,
        fps: f32,
        color: wgpu::Color,
    ) {
        let mut commands = device.create_command_encoder(&Default::default());
        clear_target(&mut commands, chain.template_target(output), color);
        chain.run_with_scene(
            &mut commands,
            queue,
            &FrameUniforms {
                frame: frame_number,
                time: frame_number as f32 / fps,
                fps,
                ..Default::default()
            },
            &SceneUniforms::default(),
            output,
        );
        queue.submit([commands.finish()]);
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn temporal_trails_persist_decay_and_reset_without_capturing_overlays() -> Result<()> {
        use crate::render::gpu::GpuContext;
        let GpuContext { device, queue } = GpuContext::new(None)?;
        let output = frame::target(&device, 64, 4);
        let mut chain =
            PostProcessChain::new(&device, 64, 4, &["temporal_trails".into()], TEXTURE_FORMAT)?;
        temporal_frame(
            &mut chain,
            &device,
            &queue,
            &output,
            0,
            30.0,
            wgpu::Color::WHITE,
        );
        assert_eq!(read_test_target(&device, &queue, &output)?[0], 255);
        // Anything drawn after the effect, such as subtitles, must not enter
        // the next frame's history even if the final target is reused.
        let mut commands = device.create_command_encoder(&Default::default());
        clear_target(
            &mut commands,
            &output,
            wgpu::Color {
                r: 1.0,
                g: 0.0,
                b: 1.0,
                a: 1.0,
            },
        );
        queue.submit([commands.finish()]);
        temporal_frame(
            &mut chain,
            &device,
            &queue,
            &output,
            1,
            30.0,
            wgpu::Color::BLACK,
        );
        let held = read_test_target(&device, &queue, &output)?;
        assert!(
            held[0] > 200 && held[0] < 255,
            "expected a decayed previous frame: {held:?}"
        );
        assert_eq!(&held[..3], &[held[0]; 3], "overlay contaminated history");

        // A repeated frame index is a discontinuity and starts a fresh scene.
        temporal_frame(
            &mut chain,
            &device,
            &queue,
            &output,
            1,
            30.0,
            wgpu::Color::BLACK,
        );
        assert_eq!(read_test_target(&device, &queue, &output)?[0], 0);
        temporal_frame(
            &mut chain,
            &device,
            &queue,
            &output,
            2,
            30.0,
            wgpu::Color::WHITE,
        );
        chain.reset_history();
        temporal_frame(
            &mut chain,
            &device,
            &queue,
            &output,
            3,
            30.0,
            wgpu::Color::BLACK,
        );
        assert_eq!(read_test_target(&device, &queue, &output)?[0], 0);

        temporal_frame(
            &mut chain,
            &device,
            &queue,
            &output,
            4,
            30.0,
            wgpu::Color::WHITE,
        );
        temporal_frame(
            &mut chain,
            &device,
            &queue,
            &output,
            20,
            30.0,
            wgpu::Color::BLACK,
        );
        assert_eq!(read_test_target(&device, &queue, &output)?[0], 0);
        Ok(())
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn temporal_trails_are_frame_rate_independent_and_occurrences_are_isolated() -> Result<()> {
        use crate::render::gpu::GpuContext;
        let GpuContext { device, queue } = GpuContext::new(None)?;
        let sample = |fps: u32, frames: u32, effects: &[&str]| -> Result<u8> {
            let effects: Vec<String> = effects.iter().map(|s| (*s).into()).collect();
            let output = frame::target(&device, 64, 4);
            let mut chain = PostProcessChain::new(&device, 64, 4, &effects, TEXTURE_FORMAT)?;
            temporal_frame(
                &mut chain,
                &device,
                &queue,
                &output,
                0,
                fps as f32,
                wgpu::Color::WHITE,
            );
            for index in 1..=frames {
                temporal_frame(
                    &mut chain,
                    &device,
                    &queue,
                    &output,
                    index,
                    fps as f32,
                    wgpu::Color::BLACK,
                );
            }
            Ok(read_test_target(&device, &queue, &output)?[0])
        };
        let thirty = sample(30, 15, &["temporal_trails"])?;
        let sixty = sample(60, 30, &["temporal_trails"])?;
        assert!(
            thirty.abs_diff(sixty) <= 2,
            "30 fps {thirty}, 60 fps {sixty}"
        );
        // Half a second at a 0.18 s half-life retains ~14.6% linear light.
        let expected =
            ((1.055 * 2.0f32.powf(-0.5 / 0.18).powf(1.0 / 2.4) - 0.055) * 255.0).round() as u8;
        assert!(
            thirty.abs_diff(expected) <= 2,
            "decay {thirty}, expected {expected}"
        );

        let single = sample(30, 1, &["temporal_trails"])?;
        let repeated = sample(30, 1, &["temporal_trails", "vignette:0", "temporal_trails"])?;
        assert!(
            repeated > single + 5,
            "independent successive persistence: {single}, {repeated}"
        );
        assert_eq!(
            sample(30, 1, &["temporal_trails:0", "temporal_trails:0"])?,
            0
        );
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
