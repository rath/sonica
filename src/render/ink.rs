//! Persistent pigment advection on a bounded, fixed-step simulation grid.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};

use super::{pipeline::FrameUniforms, scene::SceneUniforms};

const STEP_RATE: u32 = 60;
const MAX_STEPS: usize = STEP_RATE as usize;
const MAX_SIDE: u32 = 768;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct InkUniforms {
    geometry: [f32; 4],
    audio: [f32; 4],
    motion: [f32; 4],
}

/// Driver samples are interpolated independently from constant geometry and
/// seed data. Every fixed tick receives its own immutable GPU uniform slot.
#[derive(Clone, Copy)]
struct Drivers {
    audio: [f32; 4],
    motion: [f32; 4],
}

impl Drivers {
    fn from_scene(scene: &SceneUniforms) -> Self {
        let [bass, mid, high, level] = scene.dynamics;
        let [impact, follow, elapsed, _] = scene.rhythm;
        Self {
            audio: [bass, high, mid, impact],
            motion: [level, elapsed, follow, 0.0],
        }
    }

    fn at_rest(self) -> bool {
        self.motion[0] == 0.0 && self.motion[2] == 0.0 && self.audio[3] == 0.0
    }

    fn interpolate(self, next: Self, fraction: f64) -> Self {
        let blend = |a: [f32; 4], b: [f32; 4]| {
            std::array::from_fn(|i| {
                (f64::from(a[i]) + (f64::from(b[i]) - f64::from(a[i])) * fraction) as f32
            })
        };
        Self {
            audio: blend(self.audio, next.audio),
            motion: blend(self.motion, next.motion),
        }
    }
}

#[derive(Default)]
struct StepClock {
    previous: Option<(u32, u32)>,
    /// Integer phase: units of 1/fps of one simulation tick.
    phase: u32,
}

struct StepPlan {
    reset: bool,
    steps: u32,
    previous_phase: u32,
    fps: u32,
}

impl StepPlan {
    /// Position of this fixed tick within the previous/current render-frame
    /// interval. For 30fps the two fractions are 1/2 and 1, not both 1.
    fn fraction(&self, index: u32) -> f64 {
        debug_assert!(index < self.steps);
        if self.reset {
            return 1.0;
        }
        (f64::from(index + 1) * f64::from(self.fps) - f64::from(self.previous_phase))
            / f64::from(STEP_RATE)
    }
}

impl StepClock {
    fn advance(&mut self, frame: u32, fps: u32) -> StepPlan {
        let fps = fps.max(1);
        let reset = !self.previous.is_some_and(|(previous, previous_fps)| {
            previous.checked_add(1) == Some(frame) && previous_fps == fps
        });
        self.previous = Some((frame, fps));
        if reset {
            self.phase = 0;
            // Seed visible pigment with one bootstrap tick at local t=0.
            // Subsequent ticks lie exactly on the 60Hz local timeline.
            return StepPlan {
                reset: true,
                steps: 1,
                previous_phase: 0,
                fps,
            };
        }
        let previous_phase = self.phase;
        let phase = u64::from(self.phase) + u64::from(STEP_RATE);
        let steps = (phase / u64::from(fps)) as u32;
        self.phase = (phase % u64::from(fps)) as u32;
        StepPlan {
            reset: false,
            steps,
            previous_phase,
            fps,
        }
    }
}

pub struct InkSimulation {
    views: [wgpu::TextureView; 2],
    groups: [wgpu::BindGroup; 2],
    pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    uniform_stride: u32,
    uniform_slots: Vec<u8>,
    previous_drivers: Option<Drivers>,
    current: usize,
    clock: StepClock,
}

impl InkSimulation {
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Result<Self> {
        let uniform_size = std::mem::size_of::<InkUniforms>() as u64;
        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(1);
        let stride = uniform_size.div_ceil(alignment) * alignment;
        let storage_size = stride * MAX_STEPS as u64;
        anyhow::ensure!(
            storage_size <= device.limits().max_buffer_size && storage_size <= u64::from(u32::MAX),
            "Pigment uniform slots exceed the GPU buffer limit"
        );
        super::pipeline::with_error_scope(
            device,
            || "Creating pigment simulation".into(),
            || {
                let size = grid_size(width, height);
                let views = std::array::from_fn(|_| {
                    device
                        .create_texture(&wgpu::TextureDescriptor {
                            label: Some("ink_state"),
                            size: wgpu::Extent3d {
                                width: size[0],
                                height: size[1],
                                depth_or_array_layers: 1,
                            },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba16Float,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING
                                | wgpu::TextureUsages::RENDER_ATTACHMENT
                                | wgpu::TextureUsages::COPY_SRC,
                            view_formats: &[],
                        })
                        .create_view(&Default::default())
                });
                let uniform = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("ink_uniforms"),
                    size: storage_size,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("ink_layout"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: true,
                                min_binding_size: wgpu::BufferSize::new(uniform_size),
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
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
                let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("ink_sampler"),
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                });
                let groups = std::array::from_fn(|i| {
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("ink_source"),
                        layout: &layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                    buffer: &uniform,
                                    offset: 0,
                                    size: wgpu::BufferSize::new(uniform_size),
                                }),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&views[i]),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::Sampler(&sampler),
                            },
                        ],
                    })
                });
                let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("ink_advection"),
                    source: wgpu::ShaderSource::Wgsl(include_str!("ink.wgsl").into()),
                });
                let pipeline_layout =
                    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("ink_pipeline_layout"),
                        bind_group_layouts: &[Some(&layout)],
                        immediate_size: 0,
                    });
                let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("ink_advection"),
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_main"),
                        compilation_options: Default::default(),
                        buffers: &[],
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs_main"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: wgpu::TextureFormat::Rgba16Float,
                            blend: None,
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    multiview_mask: None,
                    cache: None,
                });
                Self {
                    views,
                    groups,
                    pipeline,
                    uniform,
                    uniform_stride: stride as u32,
                    uniform_slots: vec![0; storage_size as usize],
                    previous_drivers: None,
                    current: 0,
                    clock: StepClock::default(),
                }
            },
        )
    }

    pub fn views(&self) -> &[wgpu::TextureView; 2] {
        &self.views
    }
    pub fn current(&self) -> usize {
        self.current
    }

    /// Record one output frame, interpolating its driver interval at 60Hz.
    /// Submit this command buffer before recording another frame with the
    /// same simulation, so the next bulk upload cannot replace these slots.
    pub fn advance(
        &mut self,
        commands: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        frame: &FrameUniforms,
        scene: &SceneUniforms,
    ) {
        let plan = self.clock.advance(frame.frame, frame.fps as u32);
        if plan.reset {
            // The bootstrap pass writes the entire destination without
            // sampling history. The next tick overwrites the other target.
            self.current = 0;
        }
        let current_drivers = Drivers::from_scene(scene);
        let previous_drivers = if plan.reset {
            current_drivers
        } else {
            self.previous_drivers.unwrap_or(current_drivers)
        };
        // Keep the latest endpoint even when high output FPS yields no tick.
        self.previous_drivers = Some(current_drivers);
        // The seed stroke must exist even when the recording opens in
        // silence. Hold it without advecting or fading until the first sound.
        if plan.steps == 0
            || (!plan.reset && previous_drivers.at_rest() && current_drivers.at_rest())
        {
            return;
        }

        let texture = self.views[0].texture();
        let geometry = [
            texture.width() as f32,
            texture.height() as f32,
            1.0 / STEP_RATE as f32,
            scene.background[3],
        ];
        let stride = self.uniform_stride as usize;
        for index in 0..plan.steps {
            let drivers = previous_drivers.interpolate(current_drivers, plan.fraction(index));
            let uniforms = InkUniforms {
                geometry,
                audio: drivers.audio,
                motion: [
                    drivers.motion[0],
                    drivers.motion[1],
                    drivers.motion[2],
                    f32::from(plan.reset),
                ],
            };
            let offset = index as usize * stride;
            self.uniform_slots[offset..offset + std::mem::size_of::<InkUniforms>()]
                .copy_from_slice(bytemuck::bytes_of(&uniforms));
        }
        // Each draw selects an immutable aligned slot. One bulk write avoids
        // queued writes making all substeps observe the last uniform value.
        queue.write_buffer(
            &self.uniform,
            0,
            &self.uniform_slots[..plan.steps as usize * stride],
        );
        for index in 0..plan.steps {
            let next = 1 - self.current;
            draw_step(
                commands,
                &self.views[next],
                &self.pipeline,
                &self.groups[self.current],
                index * self.uniform_stride,
            );
            self.current = next;
        }
    }
}

fn draw_step(
    commands: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    group: &wgpu::BindGroup,
    uniform_offset: u32,
) {
    let mut pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("advect_ink"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, group, &[uniform_offset]);
    pass.draw(0..3, 0..1);
}

fn grid_size(width: u32, height: u32) -> [u32; 2] {
    let scale = (MAX_SIDE as f64 / f64::from(width.max(height).max(1))).min(0.5);
    [
        (f64::from(width) * scale).round().max(1.0) as u32,
        (f64::from(height) * scale).round().max(1.0) as u32,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::frame;

    #[test]
    fn simulation_steps_are_frame_rate_independent_and_reset_on_discontinuity() {
        for fps in [1, 24, 30, 60, 120, 1000] {
            let mut clock = StepClock::default();
            let total: u32 = (0..=fps).map(|frame| clock.advance(frame, fps).steps).sum();
            assert_eq!(total, 61, "fps {fps}");
            let gap = clock.advance(fps + 3, fps);
            assert!(gap.reset && gap.steps == 1);
            let restart = clock.advance(0, fps);
            assert!(restart.reset && restart.steps == 1);
        }
    }

    fn linear_drivers(time: f32) -> Drivers {
        Drivers {
            audio: [
                0.2 + time * 0.5,
                0.8 - time * 0.4,
                0.1 + time * 0.4,
                0.6 - time * 0.3,
            ],
            motion: [0.25 + time * 0.5, time * 0.9, time, 0.0],
        }
    }

    #[test]
    fn linear_drivers_are_sampled_on_the_same_fixed_timeline_at_every_output_rate() {
        for fps in [1, 24, 30, 59, 60, 120, 1000] {
            let mut clock = StepClock::default();
            let mut previous = linear_drivers(0.0);
            let mut samples = Vec::new();
            for frame in 0..=fps {
                let current = linear_drivers(frame as f32 / fps as f32);
                let plan = clock.advance(frame, fps);
                for tick in 0..plan.steps {
                    let sample = previous.interpolate(current, plan.fraction(tick));
                    samples.push(sample);
                }
                previous = current;
            }
            assert_eq!(samples.len(), 61);
            for (tick, sample) in samples.iter().enumerate() {
                let expected = linear_drivers(tick as f32 / STEP_RATE as f32);
                for (actual, expected) in sample
                    .audio
                    .iter()
                    .chain(&sample.motion)
                    .zip(expected.audio.iter().chain(&expected.motion))
                {
                    assert!(
                        (actual - expected).abs() < 2e-6,
                        "{fps}fps tick {tick}: {actual} differs from {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn pigment_storage_is_bounded_and_preserves_aspect() {
        assert_eq!(grid_size(1920, 1080), [768, 432]);
        assert_eq!(grid_size(1080, 1920), [432, 768]);
        assert_eq!(grid_size(64, 64), [32, 32]);
        assert_eq!(grid_size(1, 1), [1, 1]);
        assert_eq!(grid_size(8192, 8192), [768, 768]);
    }

    #[test]
    fn ink_shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("ink.wgsl")).unwrap();
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .unwrap();
    }

    fn read_state(
        gpu: &super::super::gpu::GpuContext,
        simulation: &InkSimulation,
    ) -> Result<Vec<u8>> {
        let texture = simulation.views[simulation.current].texture();
        let row = texture.width() * 8;
        let stride = row.div_ceil(256) * 256;
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ink_test_readback"),
            size: u64::from(stride) * u64::from(texture.height()),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut commands = gpu.device.create_command_encoder(&Default::default());
        commands.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        gpu.queue.submit([commands.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        frame::collect(&gpu.device, &rx)??;
        let data = buffer
            .slice(..)
            .get_mapped_range()?
            .chunks(stride as usize)
            .flat_map(|row_data| row_data[..row as usize].iter().copied())
            .collect();
        buffer.unmap();
        Ok(data)
    }

    fn draw_linear_frame(
        gpu: &super::super::gpu::GpuContext,
        simulation: &mut InkSimulation,
        index: u32,
        fps: u32,
    ) {
        let time = index as f32 / fps as f32;
        let drivers = linear_drivers(time);
        let frame = FrameUniforms {
            frame: index,
            fps: fps as f32,
            time,
            ..Default::default()
        };
        let scene = SceneUniforms {
            dynamics: [
                drivers.audio[0],
                drivers.audio[2],
                drivers.audio[1],
                drivers.motion[0],
            ],
            rhythm: [drivers.audio[3], drivers.motion[2], drivers.motion[1], 0.0],
            ..Default::default()
        };
        let mut commands = gpu.device.create_command_encoder(&Default::default());
        simulation.advance(&mut commands, &gpu.queue, &frame, &scene);
        gpu.queue.submit([commands.finish()]);
    }

    /// Decode the small, nonnegative float16 pigment readbacks without adding
    /// a runtime dependency solely for GPU assertions.
    fn state_values(bytes: &[u8]) -> Vec<f32> {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                let bits = u16::from_le_bytes(pair);
                assert_eq!(bits & 0x8000, 0, "negative pigment");
                let exponent = (bits >> 10) & 31;
                let fraction = f32::from(bits & 1023);
                assert_ne!(exponent, 31, "nonfinite pigment");
                if exponent == 0 {
                    fraction * 2.0f32.powi(-24)
                } else {
                    (1.0 + fraction / 1024.0) * 2.0f32.powi(i32::from(exponent) - 15)
                }
            })
            .collect()
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn changing_drivers_use_distinct_substep_uniforms_at_all_output_rates() -> Result<()> {
        let gpu = super::super::gpu::GpuContext::new(None)?;
        let render = |fps| -> Result<Vec<f32>> {
            let mut simulation = InkSimulation::new(&gpu.device, 96, 64)?;
            for index in 0..=fps {
                draw_linear_frame(&gpu, &mut simulation, index, fps);
            }
            let values = state_values(&read_state(&gpu, &simulation)?);
            assert!(values.iter().all(|value| (0.0..=3.0).contains(value)));
            Ok(values)
        };
        let reference = render(60)?;
        for fps in [1, 30, 120, 1000] {
            let result = render(fps)?;
            let mut maximum = 0.0f32;
            let mut total = 0.0;
            for (actual, expected) in result.iter().zip(&reference) {
                let error = (actual - expected).abs();
                maximum = maximum.max(error);
                total += error;
            }
            let mean = total / result.len() as f32;
            assert!(
                maximum < 0.005 && mean < 0.0005,
                "{fps}fps changed the fixed-step result: max {maximum}, mean {mean}"
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn silence_holds_the_seed_and_the_last_pigment_until_sound_returns() -> Result<()> {
        let gpu = super::super::gpu::GpuContext::new(None)?;
        let mut simulation = InkSimulation::new(&gpu.device, 96, 64)?;
        let silence = |simulation: &mut InkSimulation, index| {
            let frame = FrameUniforms {
                frame: index,
                fps: 60.0,
                time: index as f32 / 60.0,
                ..Default::default()
            };
            let mut commands = gpu.device.create_command_encoder(&Default::default());
            simulation.advance(&mut commands, &gpu.queue, &frame, &SceneUniforms::default());
            gpu.queue.submit([commands.finish()]);
        };
        silence(&mut simulation, 0);
        let seed = read_state(&gpu, &simulation)?;
        assert!(state_values(&seed)
            .as_chunks::<4>()
            .0
            .iter()
            .any(|rgba| rgba[0] > 0.1));
        silence(&mut simulation, 1);
        assert_eq!(simulation.current(), 1);
        assert_eq!(read_state(&gpu, &simulation)?, seed);

        draw_linear_frame(&gpu, &mut simulation, 2, 60);
        silence(&mut simulation, 3);
        let settled = read_state(&gpu, &simulation)?;
        let index = simulation.current();
        assert_ne!(settled, seed);
        silence(&mut simulation, 4);
        assert_eq!(simulation.current(), index);
        assert_eq!(read_state(&gpu, &simulation)?, settled);
        draw_linear_frame(&gpu, &mut simulation, 5, 60);
        assert_ne!(read_state(&gpu, &simulation)?, settled);
        Ok(())
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn skipped_ticks_preserve_state_and_rate_changes_reseed_both_targets() -> Result<()> {
        let gpu = super::super::gpu::GpuContext::new(None)?;
        let mut simulation = InkSimulation::new(&gpu.device, 96, 64)?;
        draw_linear_frame(&gpu, &mut simulation, 0, 120);
        assert_eq!(simulation.current(), 1);
        let bootstrap = read_state(&gpu, &simulation)?;
        draw_linear_frame(&gpu, &mut simulation, 1, 120);
        assert_eq!(
            simulation.current(),
            1,
            "zero ticks must not swap the current target"
        );
        assert_eq!(bootstrap, read_state(&gpu, &simulation)?);
        draw_linear_frame(&gpu, &mut simulation, 2, 120);
        assert_eq!(
            simulation.current(),
            0,
            "one tick must publish the alternate target"
        );
        let evolved = read_state(&gpu, &simulation)?;
        assert_ne!(bootstrap, evolved);
        draw_linear_frame(&gpu, &mut simulation, 3, 120);
        assert_eq!(simulation.current(), 0);
        assert_eq!(evolved, read_state(&gpu, &simulation)?);

        // A contiguous frame index with a changed rate is still a reset.
        draw_linear_frame(&gpu, &mut simulation, 4, 30);
        let mut fresh = InkSimulation::new(&gpu.device, 96, 64)?;
        draw_linear_frame(&gpu, &mut fresh, 4, 30);
        assert_eq!(simulation.current(), 1);
        assert_eq!(read_state(&gpu, &simulation)?, read_state(&gpu, &fresh)?);
        draw_linear_frame(&gpu, &mut simulation, 5, 30);
        draw_linear_frame(&gpu, &mut fresh, 5, 30);
        assert_eq!(
            simulation.current(),
            1,
            "two ticks return to the same target index"
        );
        assert_eq!(
            read_state(&gpu, &simulation)?,
            read_state(&gpu, &fresh)?,
            "the other target retained stale pigment after reset"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn pigment_persists_matches_fixed_steps_and_resets_cleanly() -> Result<()> {
        let gpu = super::super::gpu::GpuContext::new(None)?;
        let mut simulation = InkSimulation::new(&gpu.device, 96, 64)?;
        let scene = SceneUniforms {
            dynamics: [0.5, 0.4, 0.3, 0.7],
            rhythm: [0.2, 0.0, 0.0, 0.0],
            ..Default::default()
        };
        let draw = |simulation: &mut InkSimulation, frame_index, fps| {
            let frame = FrameUniforms {
                frame: frame_index,
                fps: fps as f32,
                time: frame_index as f32 / fps as f32,
                ..Default::default()
            };
            let mut commands = gpu.device.create_command_encoder(&Default::default());
            simulation.advance(&mut commands, &gpu.queue, &frame, &scene);
            gpu.queue.submit([commands.finish()]);
        };
        draw(&mut simulation, 0, 30);
        let initial = read_state(&gpu, &simulation)?;
        for frame in 1..=30 {
            draw(&mut simulation, frame, 30);
        }
        let evolved = read_state(&gpu, &simulation)?;
        assert_ne!(initial, evolved, "pigment must accumulate across frames");
        for frame in 0..=60 {
            draw(&mut simulation, frame, 60);
        }
        assert_eq!(
            evolved,
            read_state(&gpu, &simulation)?,
            "constant input must integrate identically at 30 and 60fps"
        );
        draw(&mut simulation, 0, 30);
        assert_eq!(
            initial,
            read_state(&gpu, &simulation)?,
            "reset must discard previous pigment"
        );
        Ok(())
    }
}
