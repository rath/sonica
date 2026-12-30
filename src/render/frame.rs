use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use super::gpu::GpuContext;

pub const TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

/// At most one more frame is submitted while collecting the previous one.
const FRAME_LAG: usize = 2;

pub fn target(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("frame_target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TEXTURE_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

/// Record a full-frame template or effect without submitting between passes.
pub fn draw_fullscreen(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    bind_group: &wgpu::BindGroup,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[]);
    pass.draw(0..3, 0..1);
}

/// Drive completion callbacks without a blocking device wait. Check again
/// immediately after polling so an already complete frame costs no sleep.
pub fn collect<T>(device: &wgpu::Device, receiver: &Receiver<T>) -> Result<T> {
    use std::sync::mpsc::TryRecvError;
    let start = std::time::Instant::now();
    if let Ok(value) = receiver.try_recv() {
        return Ok(value);
    }
    loop {
        device.poll(wgpu::PollType::Poll)?;
        match receiver.try_recv() {
            Ok(value) => return Ok(value),
            Err(TryRecvError::Disconnected) => anyhow::bail!("GPU callback disconnected"),
            Err(TryRecvError::Empty) => {
                anyhow::ensure!(
                    start.elapsed() < Duration::from_secs(60),
                    "GPU frame timed out"
                );
                std::thread::sleep(Duration::from_micros(100));
            }
        }
    }
}

/// Identifies a queued render so the CPU can composite overlays onto the
/// correct frame when its pixels finally read back.
#[derive(Clone, Copy, Debug)]
pub struct FrameStamp {
    /// Frame number within the whole render (matches the loop index order).
    pub index: u32,
    /// Timestamp of this frame's audio slice, in seconds.
    pub time: f32,
}

pub struct ReadbackRing {
    buffers: [wgpu::Buffer; FRAME_LAG],
    pending: VecDeque<PendingReadback>,
    row_bytes: u32,
    stride: u32,
    height: u32,
}

struct PendingReadback {
    slot: usize,
    receiver: Receiver<Result<(), wgpu::BufferAsyncError>>,
    stamp: FrameStamp,
}

impl ReadbackRing {
    pub fn new(device: &wgpu::Device, texture: &wgpu::Texture) -> Result<Self> {
        let row_bytes = texture.width() * 4;
        let stride = row_bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let height = texture.height();
        let size = u64::from(stride) * u64::from(height);
        anyhow::ensure!(
            size <= device.limits().max_buffer_size,
            "Frame exceeds the GPU staging buffer limit"
        );
        let buffers = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback_buffer"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        });
        Ok(Self {
            buffers,
            pending: VecDeque::with_capacity(FRAME_LAG),
            row_bytes,
            stride,
            height,
        })
    }

    pub fn has_free_slot(&self) -> bool {
        self.pending.len() < FRAME_LAG
    }

    pub fn queue_readback(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        stamp: FrameStamp,
    ) -> Result<()> {
        anyhow::ensure!(self.has_free_slot(), "Readback ring exhausted");
        let slot = self.pending.back().map_or(0, |p| (p.slot + 1) % FRAME_LAG);
        let buffer = &self.buffers[slot];
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride),
                    rows_per_image: Some(self.height),
                },
            },
            texture.size(),
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        encoder.map_buffer_on_submit(buffer, wgpu::MapMode::Read, .., move |result| {
            let _ = sender.send(result);
        });
        self.pending.push_back(PendingReadback {
            slot,
            receiver,
            stamp,
        });
        Ok(())
    }

    pub fn collect_oldest(
        &mut self,
        gpu: &GpuContext,
        out: &mut Vec<u8>,
    ) -> Result<Option<FrameStamp>> {
        let Some(pending) = self.pending.pop_front() else {
            return Ok(None);
        };
        collect(&gpu.device, &pending.receiver)?.context("Failed to map rendered frame")?;
        let buffer = &self.buffers[pending.slot];
        let data = buffer.slice(..).get_mapped_range()?;
        out.clear();
        out.reserve(self.row_bytes as usize * self.height as usize);
        if self.row_bytes == self.stride {
            out.extend_from_slice(&data);
        } else {
            for row in data.chunks_exact(self.stride as usize) {
                out.extend_from_slice(&row[..self.row_bytes as usize]);
            }
        }
        drop(data);
        buffer.unmap();
        Ok(Some(pending.stamp))
    }
}
