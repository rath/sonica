//! One ordered, instanced overlay pass after post-processing. Blend on a
//! non-sRGB view to keep text colors and opacity in the original byte space.
use super::pipeline::with_error_scope;
use anyhow::{ensure, Result};
use bytemuck::{Pod, Zeroable};
use std::{collections::HashMap, rc::Rc};

const SHADER: &str = include_str!("overlay.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Instance {
    bounds: [f32; 4],
    origin: [i32; 2],
    offset: u32,
    stride: u32,
    color: [u8; 4],
}

/// Reuse both lists across frames. Rectangles have a zero mask stride.
#[derive(Default)]
pub struct OverlayBatch {
    instances: Vec<Instance>,
    glyphs: Vec<(usize, Rc<[u8]>)>,
}

impl OverlayBatch {
    pub(crate) fn push(
        &mut self,
        [width, height]: [u32; 2],
        origin @ [x, y]: [i32; 2],
        [w, h]: [u32; 2],
        color: [u8; 4],
        mask: Option<(Rc<[u8]>, u32)>,
    ) {
        let left = x.max(0) as u32;
        let top = y.max(0) as u32;
        let right = (i64::from(x) + i64::from(w)).clamp(0, i64::from(width)) as u32;
        let bottom = (i64::from(y) + i64::from(h)).clamp(0, i64::from(height)) as u32;
        if left >= right || top >= bottom || color[3] == 0 {
            return;
        }
        let stride = if let Some((bitmap, stride)) = mask {
            debug_assert!(stride >= w && bitmap.len() >= stride as usize * h as usize);
            self.glyphs.push((self.instances.len(), bitmap));
            stride
        } else {
            0
        };

        let ndc_x = |x: u32| 2.0 * x as f32 / width as f32 - 1.0;
        let ndc_y = |y: u32| 1.0 - 2.0 * y as f32 / height as f32;
        self.instances.push(Instance {
            bounds: [ndc_x(left), ndc_y(top), ndc_x(right), ndc_y(bottom)],
            origin,
            offset: 0,
            stride,
            color,
        });
    }
}

/// A bitmap's allocation identifies the exact font, size and glyph. Keep a
/// strong reference for each entry so its address cannot be reused.
#[derive(Default)]
struct MaskAtlas {
    offsets: HashMap<*const u8, (Rc<[u8]>, u32)>,
    pending: Vec<u8>,
    uploaded: usize,
}

impl MaskAtlas {
    fn prepare(&mut self, batch: &mut OverlayBatch) {
        for (index, bitmap) in &batch.glyphs {
            let entry = self.offsets.entry(bitmap.as_ptr()).or_insert_with(|| {
                let offset = self.uploaded + self.pending.len();
                self.pending.extend_from_slice(bitmap);
                (Rc::clone(bitmap), offset as u32)
            });
            batch.instances[*index].offset = entry.1;
        }
        // Queue writes must start and end on a word boundary.
        self.pending
            .resize(self.pending.len().next_multiple_of(4), 0);
    }

    fn reset(&mut self) {
        self.offsets.clear();
        self.pending.clear();
        self.uploaded = 0;
    }
}

pub struct OverlayRenderer {
    pipeline: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
    atlas: MaskAtlas,
    masks: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

fn buffer(
    device: &wgpu::Device,
    label: &str,
    size: u64,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn mask_buffer(
    device: &wgpu::Device,
    pipeline: &wgpu::RenderPipeline,
    size: u64,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let masks = buffer(device, "glyph_masks", size, wgpu::BufferUsages::STORAGE);
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("overlay_bind_group"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: masks.as_entire_binding(),
        }],
    });
    (masks, group)
}

impl OverlayRenderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<Self> {
        let pipeline = with_error_scope(
            device,
            || "Overlay shader failed to compile".into(),
            || {
                let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("overlay_shader"),
                    source: wgpu::ShaderSource::Wgsl(SHADER.into()),
                });
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("overlay_pipeline"),
                    layout: None,
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_main"),
                        buffers: &[Some(wgpu::VertexBufferLayout {
                            array_stride: std::mem::size_of::<Instance>() as u64,
                            step_mode: wgpu::VertexStepMode::Instance,
                            attributes: &wgpu::vertex_attr_array![
                                0 => Float32x4, 1 => Sint32x2, 2 => Uint32x2, 3 => Unorm8x4
                            ],
                        })],
                        compilation_options: Default::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs_main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: Default::default(),
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleStrip,
                        ..Default::default()
                    },
                    depth_stencil: None,
                    multisample: Default::default(),
                    multiview_mask: None,
                    cache: None,
                })
            },
        )?;
        let (masks, bind_group) = mask_buffer(device, &pipeline, 256 * 1024);
        Ok(Self {
            pipeline,
            instances: buffer(
                device,
                "overlay_instances",
                16384,
                wgpu::BufferUsages::VERTEX,
            ),
            atlas: MaskAtlas::default(),
            masks,
            bind_group,
        })
    }

    /// Upload only new glyphs. If the atlas fills up, repack the current
    /// frame, evicting old cues. Grow only for a larger single frame.
    fn upload_masks(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        batch: &mut OverlayBatch,
    ) -> Result<()> {
        let atlas = &mut self.atlas;
        atlas.prepare(batch);
        if (atlas.uploaded + atlas.pending.len()) as u64 > self.masks.size() {
            if atlas.uploaded > 0 {
                atlas.reset();
                atlas.prepare(batch);
            }
            let required = atlas.pending.len() as u64;
            if required > self.masks.size() {
                let limit = device.limits().max_storage_buffer_binding_size;
                ensure!(
                    required <= limit,
                    "Glyph masks need {required} bytes, exceeding the GPU limit of {limit}"
                );
                (self.masks, self.bind_group) = mask_buffer(
                    device,
                    &self.pipeline,
                    required.next_power_of_two().min(limit),
                );
            }
        }
        if !atlas.pending.is_empty() {
            queue.write_buffer(&self.masks, atlas.uploaded as u64, &atlas.pending);
            atlas.uploaded += atlas.pending.len();
            atlas.pending.clear();
        }
        Ok(())
    }

    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        batch: &mut OverlayBatch,
    ) -> Result<()> {
        if batch.instances.is_empty() {
            return Ok(());
        }
        self.upload_masks(device, queue, batch)?;
        let bytes = bytemuck::cast_slice(&batch.instances);
        if bytes.len() as u64 > self.instances.size() {
            let limit = device.limits().max_buffer_size;
            ensure!(
                bytes.len() as u64 <= limit,
                "Overlay instances exceed the GPU buffer limit of {limit} bytes"
            );
            self.instances = buffer(
                device,
                "overlay_instances",
                (bytes.len() as u64).next_power_of_two().min(limit),
                wgpu::BufferUsages::VERTEX,
            );
        }
        queue.write_buffer(&self.instances, 0, bytes);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("overlay_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, 0..batch.instances.len() as u32);
        batch.instances.clear();
        batch.glyphs.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_shader_validates() {
        let module = naga::front::wgsl::parse_str(SHADER).unwrap();
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .unwrap();
    }

    #[test]
    fn clips_to_viewport_without_changing_glyph_origin_or_stride() {
        let mut batch = OverlayBatch::default();
        batch.push([4, 2], [4, 0], [2, 2], [255; 4], None);
        batch.push([4, 2], [0, 0], [1, 1], [0; 4], None);
        batch.push(
            [4, 2],
            [1, -1],
            [2, 2],
            [255; 4],
            Some((Rc::from([1; 6]), 3)),
        );
        assert_eq!(batch.instances.len(), 1);
        let glyph = batch.instances[0];
        assert_eq!(glyph.bounds, [-0.5, 1.0, 0.5, 0.0]);
        assert_eq!(glyph.origin, [1, -1]);
        assert_eq!(glyph.stride, 3);
    }

    #[test]
    fn atlas_reuses_shared_masks_and_rebinds_offsets_after_eviction() {
        let mut atlas = MaskAtlas::default();
        let mut batch = OverlayBatch::default();
        let first: Rc<[u8]> = Rc::from([1, 2, 3]);
        let second: Rc<[u8]> = Rc::from([4, 5, 6]);
        for bitmap in [first.clone(), second.clone(), first] {
            batch.push([3, 1], [0, 0], [3, 1], [255; 4], Some((bitmap, 3)));
        }
        atlas.prepare(&mut batch);
        assert_eq!(atlas.pending, [1, 2, 3, 4, 5, 6, 0, 0]);
        assert_eq!(batch.instances[0].offset, batch.instances[2].offset);

        atlas.uploaded = atlas.pending.len();
        atlas.pending.clear();
        let mut next = OverlayBatch::default();
        next.push([3, 1], [0, 0], [3, 1], [255; 4], Some((second, 3)));
        atlas.prepare(&mut next);
        assert!(atlas.pending.is_empty());
        assert_eq!(next.instances[0].offset, 3);
        atlas.reset();
        atlas.prepare(&mut next);
        assert_eq!(next.instances[0].offset, 0);
        assert_eq!(atlas.pending, [4, 5, 6, 0]);
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn gpu_blends_coverage_and_opacity_in_encoded_color_space() -> Result<()> {
        use crate::render::gpu::GpuContext;
        use wgpu::util::DeviceExt;

        let GpuContext { device, queue } = GpuContext::new(None)?;
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let texture = device.create_texture_with_data(
            &queue,
            &wgpu::TextureDescriptor {
                label: Some("overlay_test"),
                size: wgpu::Extent3d {
                    width: 4,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[format],
            },
            Default::default(),
            &[50, 100, 150, 255].repeat(4),
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(format),
            ..Default::default()
        });
        let mut overlays = OverlayRenderer::new(&device, format)?;
        let mut batch = OverlayBatch::default();
        // A translucent background, then a clipped glyph with title opacity.
        // The two visible mask bytes straddle a packed word boundary.
        batch.push([4, 1], [1, 0], [3, 1], [0, 0, 0, 128], None);
        batch.push(
            [4, 1],
            [1, -1],
            [2, 2],
            [255, 255, 255, 220],
            Some((Rc::from([0, 0, 0, 255, 128, 255]), 3)),
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        overlays.draw(&device, &queue, &mut encoder, &view, &mut batch)?;
        assert!(batch.instances.is_empty() && batch.glyphs.is_empty());

        let output = buffer(
            &device,
            "overlay_test_readback",
            16,
            wgpu::BufferUsages::MAP_READ,
        );
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &output,
                layout: Default::default(),
            },
            texture.size(),
        );
        let submission = queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        let slice = output.slice(..);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(10)),
        })?;
        receiver.try_recv()??;
        let pixels = slice.get_mapped_range()?;
        let expected = [
            50, 100, 150, 255, 223, 227, 230, 255, 125, 139, 153, 255, 25, 50, 75, 255,
        ];
        for (&actual, target) in pixels.iter().zip(expected) {
            assert!(
                actual.abs_diff(target) <= 1,
                "actual RGBA: {:?}",
                &pixels[..]
            );
        }
        Ok(())
    }
}
