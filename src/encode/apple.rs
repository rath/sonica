//! Metal-backed AVAssetWriter. The only objects crossing the FFI boundary
//! are the device, a serial writer, and individually retained pool frames.
use super::{ffmpeg, FrameViews};
use crate::{
    cli::Cli,
    render::{frame, gpu::GpuContext},
};
use anyhow::{ensure, Context, Result};
use objc2::rc::Retained;
use objc2_metal::MTLTextureType;
use std::{
    collections::VecDeque,
    ffi::{c_char, c_void, CStr, CString},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr::{self, NonNull},
    sync::mpsc::{self, Receiver},
};
use wgpu::hal::{api::Metal, metal};

unsafe extern "C" {
    fn sonica_av_open(
        path: *const c_char,
        device: *mut c_void,
        width: u32,
        height: u32,
        fps: u32,
        hevc: bool,
        bitrate: u64,
        error: *mut c_char,
        capacity: usize,
    ) -> *mut c_void;
    fn sonica_av_acquire(
        writer: *mut c_void,
        texture: *mut *mut c_void,
        error: *mut c_char,
        capacity: usize,
    ) -> *mut c_void;
    fn sonica_av_append(
        writer: *mut c_void,
        frame: *mut c_void,
        index: u64,
        error: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn sonica_av_finish(writer: *mut c_void, error: *mut c_char, capacity: usize) -> bool;
    fn sonica_av_release(frame: *mut c_void);
    fn sonica_av_destroy(writer: *mut c_void);
}

fn checked<T>(call: impl FnOnce(*mut c_char, usize) -> Option<T>) -> Result<T> {
    let mut error = [0u8; 1024];
    call(error.as_mut_ptr().cast(), error.len()).ok_or_else(|| {
        let msg = CStr::from_bytes_until_nul(&error).unwrap_or_default();
        anyhow::anyhow!("AVFoundation: {}", msg.to_string_lossy())
    })
}

struct Writer(NonNull<c_void>);

impl Drop for Writer {
    fn drop(&mut self) {
        // SAFETY: the writer is owned here exclusively, including on cancellation.
        unsafe { sonica_av_destroy(self.0.as_ptr()) };
    }
}

struct Frame(NonNull<c_void>);

// SAFETY: a frame only holds retained CoreVideo references, releasable on
// any thread. The completion callback transfers exclusive ownership.
unsafe impl Send for Frame {}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: each successful acquire transfers exactly one frame to Rust.
        unsafe { sonica_av_release(self.0.as_ptr()) };
    }
}

pub(super) struct AppleEncoder {
    writer: Writer,
    mux: ffmpeg::AudioMux,
    // Drop the writer before removing its temporary, video-only file.
    temp: tempfile::TempDir,
    size: wgpu::Extent3d,
    pending: VecDeque<Receiver<Frame>>,
    written: usize,
}

impl AppleEncoder {
    const DEPTH: usize = 3;

    pub(super) fn new(
        device: &wgpu::Device,
        cli: &Cli,
        input: &Path,
        bitrate: u64,
    ) -> Result<Self> {
        let temp = tempfile::Builder::new().prefix("sonica-").tempdir()?;
        let mux = ffmpeg::AudioMux::start(temp.path(), input, &cli.output)?;
        let path = CString::new(temp.path().join("video.mp4").as_os_str().as_bytes())?;
        // SAFETY: the borrowed Metal device is only used to create the texture
        // cache while the wgpu device guard is live. No queue state is changed.
        let writer = unsafe {
            let metal = device
                .as_hal::<Metal>()
                .context("Native encoding requires Metal")?;
            let raw = Retained::as_ptr(metal.raw_device()).cast_mut().cast();
            checked(|err, cap| {
                NonNull::new(sonica_av_open(
                    path.as_ptr(),
                    raw,
                    cli.width,
                    cli.height,
                    cli.fps,
                    cli.codec == "hevc_avfoundation",
                    bitrate,
                    err,
                    cap,
                ))
            })?
        };

        Ok(Self {
            writer: Writer(writer),
            mux,
            temp,
            size: wgpu::Extent3d {
                width: cli.width,
                height: cli.height,
                depth_or_array_layers: 1,
            },
            pending: VecDeque::with_capacity(Self::DEPTH),
            written: 0,
        })
    }

    fn acquire(&self, device: &wgpu::Device) -> Result<(Frame, FrameViews)> {
        let mut texture = ptr::null_mut();
        // SAFETY: the live writer returns two independent +1 references. The
        // frame owns the pixel buffer and CVMetalTexture until GPU completion.
        let frame = Frame(checked(|err, cap| unsafe {
            NonNull::new(sonica_av_acquire(
                self.writer.0.as_ptr(),
                &mut texture,
                err,
                cap,
            ))
        })?);
        let desc = wgpu::TextureDescriptor {
            label: Some("encoder_surface"),
            size: self.size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[wgpu::TextureFormat::Bgra8UnormSrgb],
        };
        // SAFETY: avwriter.m creates a 2D BGRA8 render target of exactly
        // this size on the same Metal device. The first pass always clears
        // the surface, discarding any contents left by a previous pool user.
        let output = unsafe {
            let raw = Retained::from_raw(texture.cast()).context("Missing Metal texture")?;
            let hal = metal::Device::texture_from_raw(
                raw,
                desc.format,
                MTLTextureType::Type2D,
                1,
                1,
                self.size.into(),
                None,
            );
            device.create_texture_from_hal::<Metal>(hal, &desc, wgpu::TextureUses::UNINITIALIZED)
        };
        let view = output.create_view(&wgpu::TextureViewDescriptor {
            format: Some(wgpu::TextureFormat::Bgra8UnormSrgb),
            ..Default::default()
        });
        Ok((frame, FrameViews::new(view)))
    }

    pub(super) fn render(
        &mut self,
        gpu: &GpuContext,
        commands: &mut wgpu::CommandEncoder,
        draw: impl FnOnce(&mut wgpu::CommandEncoder, &FrameViews) -> Result<()>,
    ) -> Result<()> {
        if self.pending.len() == Self::DEPTH {
            self.append_oldest(&gpu.device)?;
        }
        let (frame, views) = self.acquire(&gpu.device)?;
        draw(commands, &views)?;
        let (sender, receiver) = mpsc::channel();
        // Keep the pool buffer alive even if the render fails and the FIFO
        // disappears while submitted work is still using its IOSurface.
        commands.on_submitted_work_done(move || {
            let _ = sender.send(frame);
        });
        self.pending.push_back(receiver);
        Ok(())
    }

    fn append_oldest(&mut self, device: &wgpu::Device) -> Result<()> {
        let receiver = self
            .pending
            .pop_front()
            .context("Missing pending video frame")?;
        let frame = frame::collect(device, &receiver)?;
        // SAFETY: both objects remain live for the call. AVAssetWriter retains
        // the pixel buffer until the compressor is done with it.
        checked(|err, cap| unsafe {
            sonica_av_append(
                self.writer.0.as_ptr(),
                frame.0.as_ptr(),
                self.written as u64,
                err,
                cap,
            )
            .then_some(())
        })?;
        self.written += 1;
        Ok(())
    }

    pub(super) fn finish(mut self, device: &wgpu::Device, expected: usize) -> Result<()> {
        while !self.pending.is_empty() {
            self.append_oldest(device)?;
        }
        ensure!(
            self.written == expected,
            "Expected {expected} frames, wrote {}",
            self.written
        );
        // SAFETY: all pending frames have been appended, and finish consumes self.
        checked(|err, cap| unsafe {
            sonica_av_finish(self.writer.0.as_ptr(), err, cap).then_some(())
        })?;
        drop(self.writer);
        self.mux.finish(&self.temp.path().join("video.mp4"))
    }
}
