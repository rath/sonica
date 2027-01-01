use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use wgpu;

/// Run GPU-object creation under a validation error scope.
///
/// WGSL compile errors and pipeline-layout mismatches surface as *uncaptured*
/// wgpu errors that abort the process with no context about which template or
/// effect caused them. Wrapping the creation in an error scope turns them back
/// into a contextual [`Result`] instead.
pub(crate) fn with_error_scope<T>(
    device: &wgpu::Device,
    context: impl FnOnce() -> String,
    build: impl FnOnce() -> T,
) -> Result<T> {
    let guard = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let result = build();
    match pollster::block_on(guard.pop()) {
        Some(err) => Err(anyhow::anyhow!("{}: {err}", context())),
        None => Ok(result),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct FrameUniforms {
    pub resolution: [f32; 2],
    pub time: f32,
    pub frame: u32,
    pub fps: f32,
    pub duration: f32,
    pub rms: f32,
    pub spectral_centroid: f32,
    pub spectral_flux: f32,
    pub beat_intensity: f32,
    pub beat_phase: f32,
    pub is_beat: f32,
    pub bass: f32,
    pub mid: f32,
    pub high: f32,
    /// Sample rate of the PCM used to calculate the FFT bins.
    pub sample_rate: f32,
}

impl Default for FrameUniforms {
    fn default() -> Self {
        Self {
            resolution: [1920.0, 1080.0],
            time: 0.0,
            frame: 0,
            fps: 30.0,
            duration: 0.0,
            rms: 0.0,
            spectral_centroid: 0.0,
            spectral_flux: 0.0,
            beat_intensity: 0.0,
            beat_phase: 0.0,
            is_beat: 0.0,
            bass: 0.0,
            mid: 0.0,
            high: 0.0,
            sample_rate: 48000.0,
        }
    }
}

pub struct RenderPipeline {
    pub pipeline: wgpu::RenderPipeline,
    pub bind_group_layout: wgpu::BindGroupLayout,
}

#[derive(Clone, Copy, Default)]
pub struct TemplateInputs {
    pub fft_history: bool,
    pub scene: bool,
    pub poster_text: bool,
    pub simulation: bool,
}

impl RenderPipeline {
    pub fn new(
        device: &wgpu::Device,
        shader_source: &str,
        texture_format: wgpu::TextureFormat,
        inputs: TemplateInputs,
    ) -> Result<Self> {
        let context = || {
            let head = shader_source
                .lines()
                .find(|line| line.starts_with("const PARAM_"))
                .map(|line| format!(" ({}..)", line.split('=').next().unwrap_or(line)))
                .unwrap_or_default();
            format!("Template shader failed to compile{head}")
        };
        with_error_scope(device, context, || {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("template_shader"),
                source: wgpu::ShaderSource::Wgsl(shader_source.into()),
            });

            let mut entries = vec![
                // @binding(0): FrameUniforms
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // @binding(1): FFT bins (storage)
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // @binding(2): waveform samples (storage)
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ];
            if inputs.fft_history {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                });
            }
            if inputs.scene {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<
                            super::scene::SceneUniforms,
                        >() as u64),
                    },
                    count: None,
                });
            }
            if inputs.poster_text {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                });
            }
            if inputs.simulation || inputs.poster_text {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                });
            }
            if inputs.simulation {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                });
            }
            let bind_group_layout =
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("main_bind_group_layout"),
                    entries: &entries,
                });

            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("render_pipeline_layout"),
                bind_group_layouts: &[Some(&bind_group_layout)],
                immediate_size: 0,
            });

            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("main_render_pipeline"),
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
                        format: texture_format,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });

            Self {
                pipeline,
                bind_group_layout,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{frame, gpu::GpuContext};
    use crate::templates::{embedded, loader, manifest::TemplateManifest};
    use wgpu::util::DeviceExt;

    #[test]
    fn sample_rate_reuses_the_existing_uniform_padding() {
        assert_eq!(std::mem::size_of::<FrameUniforms>(), 64);
        assert_eq!(std::mem::offset_of!(FrameUniforms, sample_rate), 60);
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn logarithmic_sampling_uses_the_input_sample_rate() -> Result<()> {
        let GpuContext { device, queue } = GpuContext::new(None)?;
        let mut sources = vec![(
            "common",
            embedded::embedded_shared_shader("common.wgsl")
                .unwrap()
                .to_owned(),
        )];
        for name in ["frequency_bars", "circular_spectrum"] {
            let template = &embedded::embedded_templates()
                .iter()
                .find(|(candidate, _)| *candidate == name)
                .unwrap()
                .1;
            let manifest: TemplateManifest = serde_json::from_str(template.manifest_json)?;
            let source =
                loader::inject_params(template.fragment_wgsl, &manifest, &Default::default())?;
            sources.push((name, source.split("@fragment").next().unwrap().to_owned()));
        }

        for (name, source) in sources {
            // Exercise the exact sampling helper shipped by each template.
            let source = source
                + r#"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let bins = arrayLength(&fft_bins);
    let low = sample_fft_log(log(1000.0 / 20.0) / log(1000.0), bins);
    let high = sample_fft_log(log(9500.0 / 20.0) / log(1000.0), bins);
    return vec4<f32>(low, high, 0.0, 1.0);
}
"#;
            let pipeline =
                RenderPipeline::new(&device, &source, frame::TEXTURE_FORMAT, Default::default())?;
            for sample_rate in [16000.0f32, 22050.0, 44100.0, 48000.0, 96000.0] {
                let bins: Vec<f32> = (0..1024)
                    .map(|index| {
                        let hz = index as f32 * sample_rate / 2048.0;
                        if (950.0..=1050.0).contains(&hz) || (9000.0..=10000.0).contains(&hz) {
                            1.0
                        } else {
                            0.0
                        }
                    })
                    .collect();
                let fft = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("frequency_test_fft"),
                    contents: bytemuck::cast_slice(&bins),
                    usage: wgpu::BufferUsages::STORAGE,
                });
                let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("frequency_test_uniforms"),
                    contents: bytemuck::bytes_of(&FrameUniforms {
                        resolution: [1.0, 1.0],
                        sample_rate,
                        ..Default::default()
                    }),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("frequency_test_bind_group"),
                    layout: &pipeline.bind_group_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: uniform.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: fft.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: fft.as_entire_binding(),
                        },
                    ],
                });
                let output = frame::target(&device, 1, 1);
                let readback = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("frequency_test_readback"),
                    size: 4,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                let mut commands = device.create_command_encoder(&Default::default());
                frame::draw_fullscreen(
                    &mut commands,
                    name,
                    &output,
                    &pipeline.pipeline,
                    &bind_group,
                );
                commands.copy_texture_to_buffer(
                    output.texture().as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &readback,
                        layout: Default::default(),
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
                let pixels = readback.slice(..).get_mapped_range()?;
                assert!(
                    pixels[0] >= 254,
                    "{name} at {sample_rate} Hz moved the 1 kHz peak: {:?}",
                    &pixels[..]
                );
                assert_eq!(
                    pixels[1],
                    if sample_rate > 19000.0 { 255 } else { 0 },
                    "{name} at {sample_rate} Hz sampled the wrong high frequency"
                );
                drop(pixels);
                readback.unmap();
            }
        }
        Ok(())
    }
}
