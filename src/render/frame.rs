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
            view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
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

/// A mapped staging buffer can go straight to the pipe when its rows have
/// no padding. Other widths need one tightly packed allocation per owner.
pub enum Pixels {
    Mapped(wgpu::Buffer),
    Packed(Vec<u8>),
}

impl Pixels {
    pub fn len(&self) -> usize {
        match self {
            Self::Mapped(buffer) => buffer.size() as usize,
            Self::Packed(bytes) => bytes.len(),
        }
    }

    /// A mapped buffer cannot be reused by the GPU until write_all returns
    /// and the mapped view has been dropped.
    pub fn write_to(&mut self, writer: &mut impl std::io::Write) -> std::io::Result<()> {
        match self {
            Self::Mapped(buffer) => {
                let bytes = buffer
                    .slice(..)
                    .get_mapped_range()
                    .map_err(std::io::Error::other)?;
                let result = writer.write_all(&bytes);
                drop(bytes);
                buffer.unmap();
                result
            }
            Self::Packed(bytes) => {
                writer.write_all(bytes)?;
                bytes.clear();
                Ok(())
            }
        }
    }
}

pub struct ReadbackRing {
    free: Vec<wgpu::Buffer>,
    packed: Vec<u8>,
    pending: VecDeque<PendingReadback>,
    row_bytes: u32,
    stride: u32,
    height: u32,
}

struct PendingReadback {
    buffer: wgpu::Buffer,
    receiver: Receiver<Result<(), wgpu::BufferAsyncError>>,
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
        // The writer can own one additional mapped buffer. No frame-sized
        // host allocations are needed for the aligned case.
        let count = FRAME_LAG + usize::from(row_bytes == stride);
        let free = (0..count)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("readback_buffer"),
                    size,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                })
            })
            .collect();
        Ok(Self {
            free,
            packed: Vec::new(),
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
    ) -> Result<()> {
        anyhow::ensure!(self.has_free_slot(), "Readback ring exhausted");
        let buffer = self.free.pop().context("Missing recycled staging buffer")?;
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride),
                    rows_per_image: Some(self.height),
                },
            },
            texture.size(),
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        encoder.map_buffer_on_submit(&buffer, wgpu::MapMode::Read, .., move |result| {
            let _ = sender.send(result);
        });
        self.pending.push_back(PendingReadback { buffer, receiver });
        Ok(())
    }

    pub fn collect_oldest(&mut self, gpu: &GpuContext) -> Result<Option<Pixels>> {
        let Some(pending) = self.pending.pop_front() else {
            return Ok(None);
        };
        collect(&gpu.device, &pending.receiver)?.context("Failed to map rendered frame")?;
        let buffer = pending.buffer;
        if self.row_bytes == self.stride {
            return Ok(Some(Pixels::Mapped(buffer)));
        }

        let data = buffer.slice(..).get_mapped_range()?;
        let mut packed = std::mem::take(&mut self.packed);
        packed.reserve(self.row_bytes as usize * self.height as usize);
        for row in data.chunks_exact(self.stride as usize) {
            packed.extend_from_slice(&row[..self.row_bytes as usize]);
        }
        drop(data);
        buffer.unmap();
        self.free.push(buffer);
        Ok(Some(Pixels::Packed(packed)))
    }

    pub fn recycle(&mut self, pixels: Pixels) {
        match pixels {
            Pixels::Mapped(buffer) => self.free.push(buffer),
            Pixels::Packed(bytes) => self.packed = bytes,
        }
    }
}
