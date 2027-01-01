use anyhow::Result;

/// Maximum history requested by the built-in spectrogram: five seconds at
/// normal speed and fifty seconds at its slowest speed. The texture dimension
/// cap bounds storage independently of input duration and video frame rate.
const HISTORY_SECONDS: u32 = 50;
const MAX_HISTORY_FRAMES: u32 = 8192;

pub struct FftHistory {
    view: wgpu::TextureView,
}

impl FftHistory {
    pub fn new(device: &wgpu::Device, num_bins: u32, fps: u32) -> Result<Self> {
        let max_dimension = device.limits().max_texture_dimension_2d;
        anyhow::ensure!(
            num_bins > 0 && num_bins <= max_dimension && fps > 0,
            "Invalid FFT history dimensions or frame rate"
        );
        let frames = history_capacity(fps, max_dimension);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fft_history"),
            size: wgpu::Extent3d {
                width: num_bins,
                height: frames,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        Ok(Self {
            view: texture.create_view(&Default::default()),
        })
    }

    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Write every frame, including while another template is active. Queue
    /// ordering keeps the row alive through its consuming render submission;
    /// no CPU readback or per-frame device wait is needed.
    pub fn write(&self, queue: &wgpu::Queue, frame_idx: u32, bins: &[f32]) -> Result<()> {
        let texture = self.view.texture();
        anyhow::ensure!(
            bins.len() == texture.width() as usize,
            "FFT history expected {} bins, got {}",
            texture.width(),
            bins.len()
        );
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: frame_idx % texture.height(),
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            bytemuck::cast_slice(bins),
            wgpu::TexelCopyBufferLayout::default(),
            wgpu::Extent3d {
                width: texture.width(),
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        Ok(())
    }
}

fn history_capacity(fps: u32, max_dimension: u32) -> u32 {
    fps.saturating_mul(HISTORY_SECONDS)
        .min(max_dimension)
        .min(MAX_HISTORY_FRAMES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{
        frame,
        gpu::GpuContext,
        pipeline::{FrameUniforms, RenderPipeline, TemplateInputs},
    };
    use crate::templates::{embedded, loader, manifest::TemplateManifest};
    use wgpu::util::DeviceExt;

    #[test]
    fn history_capacity_is_independent_of_audio_duration_and_bounded() {
        assert_eq!(history_capacity(30, 8192), 1500);
        assert_eq!(history_capacity(1000, 8192), 8192);
        assert_eq!(history_capacity(u32::MAX, 16384), 8192);
        assert_eq!(history_capacity(1000, 2048), 2048);
    }

    fn render_history(
        gpu: &GpuContext,
        history: &FftHistory,
        frame_idx: u32,
        scroll_speed: f32,
    ) -> Result<Vec<u8>> {
        render_history_at(gpu, history, frame_idx, scroll_speed, 64, 1)
    }

    fn render_history_at(
        gpu: &GpuContext,
        history: &FftHistory,
        frame_idx: u32,
        scroll_speed: f32,
        width: u32,
        fps: u32,
    ) -> Result<Vec<u8>> {
        let GpuContext { device, queue } = gpu;
        let template = &embedded::embedded_templates()
            .iter()
            .find(|(name, _)| *name == "spectrogram")
            .unwrap()
            .1;
        let manifest: TemplateManifest = serde_json::from_str(template.manifest_json)?;
        let source = loader::inject_params(
            template.fragment_wgsl,
            &manifest,
            &[
                ("color_scheme".to_owned(), "2".to_owned()),
                ("scroll_speed".to_owned(), scroll_speed.to_string()),
            ]
            .into_iter()
            .collect(),
        )?;
        let pipeline = RenderPipeline::new(
            device,
            &source,
            frame::TEXTURE_FORMAT,
            TemplateInputs {
                fft_history: true,
                ..Default::default()
            },
        )?;
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("history_test_uniforms"),
            contents: bytemuck::bytes_of(&FrameUniforms {
                resolution: [width as f32, 64.0],
                frame: frame_idx,
                fps: fps as f32,
                sample_rate: 48000.0,
                ..Default::default()
            }),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let dummy = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("history_test_unused_buffers"),
            contents: bytemuck::cast_slice(&[0.0f32; 1024]),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("history_test_bind_group"),
            layout: &pipeline.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: dummy.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: dummy.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(history.view()),
                },
            ],
        });
        let output = frame::target(device, width, 64);
        let stride = (width * 4).div_ceil(256) * 256;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("history_test_readback"),
            size: u64::from(stride) * 64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut commands = device.create_command_encoder(&Default::default());
        frame::draw_fullscreen(
            &mut commands,
            "history_test",
            &output,
            &pipeline.pipeline,
            &group,
        );
        commands.copy_texture_to_buffer(
            output.texture().as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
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
        let pixels = readback
            .slice(..)
            .get_mapped_range()?
            .chunks(stride as usize)
            .flat_map(|row| row[..(width * 4) as usize].iter().copied())
            .collect();
        readback.unmap();
        Ok(pixels)
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn newest_spectrum_is_visible_at_the_rightmost_pixel_center() -> Result<()> {
        let gpu = GpuContext::new(None)?;
        let mut bins = [0.0f32; 1024];
        bins[21..64].fill(1.0);
        for (width, fps) in [(1, 30), (8, 30), (64, 30), (64, 1000)] {
            let history = FftHistory::new(&gpu.device, 1024, fps)?;
            history.write(&gpu.queue, 0, &bins)?;
            let pixels = render_history_at(&gpu, &history, 0, 1.0, width, fps)?;
            let row_start = (27 * width * 4) as usize;
            assert!(
                pixels[row_start + ((width - 1) * 4) as usize] > 200,
                "{width}px at {fps}fps skipped the current spectrum"
            );
            if width > 1 {
                assert!(pixels[row_start] < 80, "unwritten history was visible");
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn spectrogram_keeps_past_frequencies_and_wraps_without_future_or_stale_rows() -> Result<()> {
        let gpu = GpuContext::new(None)?;
        let history = FftHistory::new(&gpu.device, 1024, 1)?;
        let mut low = [0.0f32; 1024];
        low[21..64].fill(1.0); // About 500–1500 Hz at 48 kHz.
        let mut high = [0.0f32; 1024];
        high[171..342].fill(1.0); // About 4–8 kHz.
        let silent = [0.0f32; 1024];
        let intensity = |pixels: &[u8], x: usize, y: usize| pixels[(y * 64 + x) * 4];

        history.write(&gpu.queue, 0, &low)?;
        let initial = render_history(&gpu, &history, 0, 1.0)?;
        assert!(intensity(&initial, 63, 27) > 200);
        assert!(
            intensity(&initial, 38, 27) < 80,
            "unwritten rows must stay hidden"
        );

        history.write(&gpu.queue, 1, &high)?;
        history.write(&gpu.queue, 2, &silent)?;
        let changed = render_history(&gpu, &history, 2, 1.0)?;
        assert!(
            intensity(&changed, 38, 27) > 200,
            "older low frequencies disappeared"
        );
        assert!(intensity(&changed, 38, 11) < 80);
        assert!(
            intensity(&changed, 51, 11) > 200,
            "previous high frequencies disappeared"
        );
        assert!(intensity(&changed, 51, 27) < 80);
        assert!(intensity(&changed, 63, 27) < 80);
        assert!(intensity(&changed, 63, 11) < 80);

        for frame in 3..50 {
            history.write(&gpu.queue, frame, &silent)?;
        }
        history.write(&gpu.queue, 50, &high)?;
        let wrapped = render_history(&gpu, &history, 50, 0.1)?;
        assert!(intensity(&wrapped, 63, 11) > 200);
        assert!(
            (0..64).all(|x| intensity(&wrapped, x, 27) < 80),
            "overwritten low frequencies leaked into the history"
        );
        assert!(history.write(&gpu.queue, 51, &[0.0]).is_err());
        Ok(())
    }
}
