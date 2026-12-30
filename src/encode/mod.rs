#[cfg(target_os = "macos")]
mod apple;
mod ffmpeg;

use crate::{
    cli::Cli,
    render::{
        frame::{self, ReadbackRing},
        gpu::GpuContext,
        postprocess::PostProcessChain,
    },
};
use anyhow::{ensure, Result};
use std::path::Path;

pub const NATIVE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

/// Template and effect shaders produce linear colors. Text colors are already
/// encoded, so their render pass uses the same pixels through the unorm view.
struct FrameViews {
    pub scene: wgpu::TextureView,
    pub overlay: wgpu::TextureView,
}

impl FrameViews {
    fn new(scene: wgpu::TextureView) -> Self {
        let overlay = scene.texture().create_view(&wgpu::TextureViewDescriptor {
            format: Some(scene.texture().format().remove_srgb_suffix()),
            ..Default::default()
        });
        Self { scene, overlay }
    }
}

struct Portable {
    encoder: ffmpeg::FfmpegEncoder,
    views: FrameViews,
    ring: ReadbackRing,
    pixels: Vec<u8>,
}

pub struct Encoder(Backend);

enum Backend {
    Ffmpeg(Box<Portable>),
    #[cfg(target_os = "macos")]
    Apple(apple::AppleEncoder),
}

impl Encoder {
    pub fn new(
        gpu: &GpuContext,
        cli: &Cli,
        input: &Path,
        chain: &PostProcessChain,
    ) -> Result<Self> {
        #[cfg(target_os = "macos")]
        if cli.native_codec() {
            log::info!(
                "Rendering directly into AVFoundation surfaces ({})",
                cli.codec
            );
            let bitrate = cli.native_bitrate()?;
            return Ok(Self(Backend::Apple(apple::AppleEncoder::new(
                &gpu.device,
                cli,
                bitrate,
            )?)));
        }

        let scene = chain
            .reusable_output()
            .cloned()
            .unwrap_or_else(|| frame::target(&gpu.device, cli.width, cli.height));
        let ring = ReadbackRing::new(&gpu.device, scene.texture())?;
        let encoder = ffmpeg::FfmpegEncoder::new(
            &cli.output,
            input,
            cli.width,
            cli.height,
            cli.fps,
            &cli.codec,
            &cli.pix_fmt,
            cli.crf,
            cli.bitrate.as_deref(),
        )?;
        Ok(Self(Backend::Ffmpeg(Box::new(Portable {
            encoder,
            views: FrameViews::new(scene),
            ring,
            pixels: Vec::new(),
        }))))
    }

    /// Record every pass against the selected destination and submit once.
    /// Backpressure is applied before acquiring another staging or pool slot.
    pub fn render(
        &mut self,
        gpu: &GpuContext,
        draw: impl FnOnce(
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
            &wgpu::TextureView,
        ) -> Result<()>,
    ) -> Result<()> {
        let mut commands = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        let record = |commands: &mut wgpu::CommandEncoder, views: &FrameViews| {
            draw(commands, &views.scene, &views.overlay)
        };
        match &mut self.0 {
            Backend::Ffmpeg(out) => {
                if !out.ring.has_free_slot() {
                    ensure!(
                        out.ring.collect_oldest(gpu, &mut out.pixels)?,
                        "Readback ring empty"
                    );
                    out.encoder.write_frame(&mut out.pixels)?;
                }
                record(&mut commands, &out.views)?;
                out.ring
                    .queue_readback(&mut commands, out.views.scene.texture())?;
            }
            #[cfg(target_os = "macos")]
            Backend::Apple(out) => out.render(gpu, &mut commands, record)?,
        }
        gpu.queue.submit([commands.finish()]);
        Ok(())
    }

    pub fn finish(
        self,
        gpu: &GpuContext,
        expected: usize,
        _input: &Path,
        _output: &Path,
    ) -> Result<()> {
        match self.0 {
            Backend::Ffmpeg(mut out) => {
                while out.ring.collect_oldest(gpu, &mut out.pixels)? {
                    out.encoder.write_frame(&mut out.pixels)?;
                }
                out.encoder.finish(expected)
            }
            #[cfg(target_os = "macos")]
            Backend::Apple(out) => out.finish(&gpu.device, expected, _input, _output),
        }
    }
}
