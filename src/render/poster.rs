//! Rasterize the poster title once, then let its template animate the mask.
//!
//! This uses the same font selection, glyph fallback and signed bearings as
//! captions. Only the initial composition is submitted here; rendering a new
//! video frame never re-rasterizes the text or allocates another mask.
use super::{overlay::OverlayBatch, overlay::OverlayRenderer, text::TextOverlay};
use anyhow::{ensure, Context, Result};
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;

const MAX_MASK_SIDE: u32 = 2048;
const REFERENCE_FONT_SIZE: f32 = 64.0;
const MIN_FONT_SIZE: f32 = 8.0;
const MAX_TITLE_GRAPHEMES: usize = 4096;

pub struct PosterText {
    view: wgpu::TextureView,
}

#[derive(Debug)]
struct Line {
    text: String,
    bounds: [i64; 4],
}

impl Line {
    fn width(&self) -> u32 {
        (self.bounds[2] - self.bounds[0]) as u32
    }

    fn height(&self) -> u32 {
        (self.bounds[3] - self.bounds[1]) as u32
    }
}

struct Layout {
    lines: Vec<Line>,
    step: u32,
    height: u32,
    width: u32,
}

impl PosterText {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        title: &str,
        font_path: Option<&Path>,
        font_bytes: Option<&[u8]>,
        font_family: Option<&str>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let title = normalize_title(title);
        ensure!(!title.is_empty(), "The kinetic poster title is empty");
        ensure!(
            title.graphemes(true).count() <= MAX_TITLE_GRAPHEMES,
            "The kinetic poster title exceeds {MAX_TITLE_GRAPHEMES} characters"
        );
        let [mask_width, mask_height] =
            mask_size(width, height, device.limits().max_texture_dimension_2d)?;
        // The shader can move/expand the entire block within this guard band.
        let pad_x = (mask_width as f32 * 0.055).ceil().max(2.0) as u32;
        let pad_y = (mask_height as f32 * 0.055).ceil().max(2.0) as u32;
        let available = [mask_width - 2 * pad_x, mask_height - 2 * pad_y];
        let make_overlay = |size| TextOverlay::new(size, font_path, font_bytes, font_family);
        let (overlay, layout) = fit_title(&title, available, make_overlay)?;

        // Height-limited titles can leave most of a wide mask empty. Trim at
        // most a quarter of its width so even a single glyph keeps its shape.
        // Center the block as a unit and keep line starts aligned within it.
        let mask_width = (layout.width + 2 * pad_x)
            .max((mask_width * 3).div_ceil(4))
            .max(16);
        let left = (mask_width - layout.width) / 2;
        let mut batch = OverlayBatch::default();
        let top = pad_y + (available[1] - layout.height) / 2;
        for (index, line) in layout.lines.iter().enumerate() {
            // Place actual ink, including accents and negative bearings, at
            // the same left edge. The pen itself may legitimately be negative.
            let x = i64::from(left) - line.bounds[0];
            let y = i64::from(top + index as u32 * layout.step) - line.bounds[1];
            overlay.composite_at(
                &mut batch,
                mask_width,
                mask_height,
                &line.text,
                i32::try_from(x).context("Poster title x coordinate overflows")?,
                i32::try_from(y).context("Poster title y coordinate overflows")?,
                [255; 4],
                mask_width,
            );
        }

        let view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("poster_title_mask"),
                size: wgpu::Extent3d {
                    width: mask_width,
                    height: mask_height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let mut commands = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("poster_title_upload"),
        });
        {
            let _clear = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clear_poster_title"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
        }
        OverlayRenderer::new(device, wgpu::TextureFormat::R8Unorm)?.draw(
            device,
            queue,
            &mut commands,
            &view,
            &mut batch,
        )?;
        queue.submit([commands.finish()]);
        Ok(Self { view })
    }

    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }
}

/// Keep meaningful explicit line breaks while treating runs of spacing as a
/// single space. No glyph is uppercased, substituted or silently truncated.
fn normalize_title(title: &str) -> String {
    title
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn mask_size(width: u32, height: u32, device_limit: u32) -> Result<[u32; 2]> {
    ensure!(width > 0 && height > 0, "Poster viewport must be nonzero");
    // Keep these fractions in sync with the title rectangle in main.wgsl.
    let region_width = width as f64 * 0.88;
    let region_height = height as f64 * if height > width { 0.58 } else { 0.47 };
    let limit = MAX_MASK_SIDE.min(device_limit);
    ensure!(
        limit >= 16,
        "GPU texture limit is too small for poster text"
    );
    let scale = (f64::from(limit) / region_width.max(region_height)).min(1.0);
    Ok([
        (region_width * scale).round().clamp(16.0, f64::from(limit)) as u32,
        (region_height * scale)
            .round()
            .clamp(16.0, f64::from(limit)) as u32,
    ])
}

fn fit_title(
    title: &str,
    available: [u32; 2],
    make_overlay: impl Fn(f32) -> TextOverlay,
) -> Result<(TextOverlay, Layout)> {
    let reference = make_overlay(REFERENCE_FONT_SIZE);
    let mut low = MIN_FONT_SIZE;
    let mut high = available[1] as f32 * 1.5;
    // Font parsing is done only for the reference and final size. The search
    // uses scaled metrics and a safety margin for final raster-grid rounding.
    for _ in 0..14 {
        let candidate = (low + high) * 0.5;
        let scale = candidate / REFERENCE_FONT_SIZE;
        let fits = layout_title(
            &reference,
            title,
            available[0] as f32 / scale,
            REFERENCE_FONT_SIZE,
        )
        .is_some_and(|layout| layout.height as f32 * scale <= available[1] as f32);
        if fits {
            low = candidate;
        } else {
            high = candidate;
        }
    }

    let mut size = (low * 0.98).max(MIN_FONT_SIZE);
    // Validate actual rasterized extents; a hinted font can differ slightly
    // from scaled reference metrics. Never publish a clipped title.
    for _ in 0..4 {
        let overlay = make_overlay(size);
        if let Some(layout) = layout_title(&overlay, title, available[0] as f32, size) {
            if layout.width <= available[0] && layout.height <= available[1] {
                return Ok((overlay, layout));
            }
        }
        if size <= MIN_FONT_SIZE {
            break;
        }
        size = (size * 0.9).max(MIN_FONT_SIZE);
    }
    anyhow::bail!("The kinetic poster title cannot fit at a readable size; shorten --title or increase the video resolution")
}

fn layout_title(overlay: &TextOverlay, title: &str, width: f32, font_size: f32) -> Option<Layout> {
    let lines = wrap_title(overlay, title, width)?;
    let lines: Vec<Line> = lines
        .into_iter()
        .map(|text| {
            let bounds = overlay.ink_bounds(&text)?;
            Some(Line { text, bounds })
        })
        .collect::<Option<_>>()?;
    let line_height = lines.iter().map(Line::height).max()?;
    let step = line_height + (font_size * 0.16).ceil() as u32;
    let height = step.checked_mul(lines.len().saturating_sub(1) as u32)? + line_height;
    let width = lines.iter().map(Line::width).max()?;
    Some(Layout {
        lines,
        step,
        height,
        width,
    })
}

fn wrap_title(overlay: &TextOverlay, title: &str, width: f32) -> Option<Vec<String>> {
    let fits = |text: &str| {
        overlay
            .ink_bounds(text)
            .is_some_and(|bounds| (bounds[2] - bounds[0]) as f32 <= width)
    };
    let mut result = Vec::new();
    for paragraph in title.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if fits(&candidate) {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                result.push(std::mem::take(&mut line));
            }
            if fits(word) {
                line.push_str(word);
                continue;
            }
            for cluster in word.graphemes(true) {
                let candidate = format!("{line}{cluster}");
                if fits(&candidate) {
                    line = candidate;
                } else {
                    if line.is_empty() || !fits(cluster) {
                        return None;
                    }
                    result.push(std::mem::take(&mut line));
                    line.push_str(cluster);
                }
            }
        }
        if !line.is_empty() {
            result.push(line);
        }
    }
    (!result.is_empty()).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT: &[u8] = include_bytes!("../../assets/LiberationMono-Regular.ttf");

    fn overlay(size: f32) -> TextOverlay {
        TextOverlay::new(size, None, Some(FONT), None)
    }

    #[test]
    fn wrapping_preserves_words_and_grapheme_clusters() {
        let font = overlay(32.0);
        let title = normalize_title("  SOUND   IN\n MOTION e\u{301}e\u{301}e\u{301}e\u{301}  ");
        let wrapped = wrap_title(&font, &title, 105.0).unwrap();
        assert_eq!(
            wrapped.join("").replace(' ', ""),
            title.replace([' ', '\n'], "")
        );
        assert!(wrapped.iter().all(|line| !line.starts_with('\u{301}')));
        assert!(wrapped.len() > 2);
        assert_eq!(wrapped[0], "SOUND");
    }

    #[test]
    fn fitted_title_keeps_all_ink_inside_the_available_rectangle() {
        for available in [[300, 140], [180, 300], [1000, 220]] {
            let (_, layout) =
                fit_title("Échos of tomorrow — gj / 2027", available, overlay).unwrap();
            assert!(layout.width <= available[0]);
            assert!(layout.height <= available[1]);
            assert_eq!(
                layout
                    .lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<String>()
                    .replace(' ', ""),
                "Échos of tomorrow — gj / 2027".replace(' ', "")
            );
        }
    }

    #[test]
    fn mask_dimensions_are_bounded_and_portrait_aware() {
        assert_eq!(mask_size(1920, 1080, 8192).unwrap(), [1690, 508]);
        assert_eq!(mask_size(1080, 1920, 8192).unwrap(), [950, 1114]);
        for [width, height] in [[16000, 9000], [9000, 16000], [1, 1]] {
            let size = mask_size(width, height, 1024).unwrap();
            assert!(size.into_iter().all(|side| (16..=1024).contains(&side)));
        }
        assert!(mask_size(0, 100, 2048).is_err());
    }

    #[test]
    fn short_title_fits_a_small_pipeline_preview() {
        let [width, height] = mask_size(64, 64, 2048).unwrap();
        let pad_x = (width as f32 * 0.055).ceil().max(2.0) as u32;
        let pad_y = (height as f32 * 0.055).ceil().max(2.0) as u32;
        let available = [width - 2 * pad_x, height - 2 * pad_y];
        let (_, layout) = fit_title("audio", available, overlay).unwrap();
        assert!(layout.width <= available[0]);
        assert!(layout.height <= available[1]);
    }

    #[test]
    fn impossible_or_empty_titles_fail_instead_of_disappearing() {
        assert!(fit_title("", [300, 100], overlay).is_err());
        assert!(fit_title(&"W".repeat(1000), [20, 12], overlay).is_err());
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn title_mask_has_coverage_and_clear_guard_bands() -> Result<()> {
        use crate::render::{frame, gpu::GpuContext};
        let GpuContext { device, queue } = GpuContext::new(None)?;
        let mask = PosterText::new(&device, &queue, "É\ngj", None, Some(FONT), None, 640, 360)?;
        let texture = mask.view().texture();
        let width = texture.width();
        let height = texture.height();
        let full_width = mask_size(640, 360, device.limits().max_texture_dimension_2d)?[0];
        assert_eq!(width, (full_width * 3).div_ceil(4));
        let stride =
            width.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("poster_mask_readback"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut commands = device.create_command_encoder(&Default::default());
        commands.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(height),
                },
            },
            texture.size(),
        );
        queue.submit([commands.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        frame::collect(&device, &receiver)??;
        let pixels = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(std::io::Error::other)?;
        let mut coverage = 0;
        let (mut left, mut right) = (width as usize, 0);
        for (y, row) in pixels.chunks_exact(stride as usize).enumerate() {
            for (x, alpha) in row[..width as usize].iter().enumerate() {
                if *alpha > 0 {
                    left = left.min(x);
                    right = right.max(x);
                    coverage += 1;
                }
                if x < 2 || x >= width as usize - 2 || y < 2 || y >= height as usize - 2 {
                    assert_eq!(*alpha, 0, "title touches guard band at ({x}, {y})");
                }
            }
        }
        assert!(coverage > 100);
        assert!(left.abs_diff(width as usize - 1 - right) <= 2);
        drop(pixels);
        buffer.unmap();
        Ok(())
    }
}
