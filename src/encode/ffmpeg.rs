use anyhow::{ensure, Context, Result};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use tempfile::TempPath;

/// The render loop owns one RGBA allocation and the writer owns the other.
/// Exchanging buffers bounds the queue even if FFmpeg falls behind the GPU.
struct FramePipe {
    send: SyncSender<Vec<u8>>,
    recycled: Receiver<Vec<u8>>,
    worker: JoinHandle<io::Result<usize>>,
}

impl FramePipe {
    fn start(mut stdin: impl Write + Send + 'static) -> io::Result<Self> {
        let (send, frames) = mpsc::sync_channel::<Vec<u8>>(1);
        let (recycle, recycled) = mpsc::sync_channel(2);
        let worker = thread::Builder::new()
            .name("ffmpeg-stdin".into())
            .spawn(move || {
                let mut count = 0;
                // The first submission can return immediately with a fresh spare.
                let _ = recycle.send(Vec::new());
                for mut frame in frames {
                    stdin.write_all(&frame)?;
                    count += 1;
                    frame.clear();
                    if recycle.send(frame).is_err() {
                        break;
                    }
                }
                Ok(count)
            })?;
        Ok(Self {
            send,
            recycled,
            worker,
        })
    }

    /// A disconnected channel means the caller must join for the actual error.
    fn exchange(&self, pixels: &mut Vec<u8>) -> bool {
        if self.send.send(std::mem::take(pixels)).is_err() {
            return false;
        }
        match self.recycled.recv() {
            Ok(empty) => {
                *pixels = empty;
                true
            }
            Err(_) => false,
        }
    }

    fn finish(self) -> Result<usize> {
        drop(self.send);
        self.worker
            .join()
            .map_err(|_| anyhow::anyhow!("FFmpeg writer thread panicked"))?
            .context("Failed to write frame to FFmpeg")
    }
}

/// Drain continuously so FFmpeg never stalls on a full stderr pipe. Slice
/// bytes before converting to text, since truncation can split a UTF-8 glyph.
fn read_diagnostics(mut stderr: impl Read) -> io::Result<String> {
    const LIMIT: usize = 4096;
    let mut tail = Vec::with_capacity(LIMIT * 2);
    let mut chunk = [0; LIMIT];
    loop {
        let n = match stderr.read(&mut chunk) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..n]);
        tail.drain(..tail.len().saturating_sub(LIMIT));
    }
    Ok(String::from_utf8_lossy(&tail).trim().to_owned())
}

struct Ffmpeg {
    child: Child,
    stderr: Option<JoinHandle<io::Result<String>>>,
    pipe: Option<FramePipe>,
}

impl Ffmpeg {
    fn spawn(args: &[OsString], pipe_frames: bool) -> Result<Self> {
        let child = Command::new("ffmpeg")
            .args(args)
            .stdin(if pipe_frames {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("Failed to spawn ffmpeg. Is ffmpeg installed?")?;

        // Install the drop guard before starting either worker.
        let mut process = Self {
            child,
            stderr: None,
            pipe: None,
        };
        let stderr = process
            .child
            .stderr
            .take()
            .context("FFmpeg stderr unavailable")?;
        process.stderr = Some(
            thread::Builder::new()
                .name("ffmpeg-stderr".into())
                .spawn(move || read_diagnostics(stderr))?,
        );
        if pipe_frames {
            let stdin = process
                .child
                .stdin
                .take()
                .context("FFmpeg stdin unavailable")?;
            process.pipe = Some(FramePipe::start(stdin)?);
        }
        Ok(process)
    }

    /// Closing the frame channel drains queued writes and then sends EOF.
    /// Prefer FFmpeg's diagnostic over a secondary broken-pipe error.
    fn wait(&mut self) -> Result<usize> {
        let written = self.pipe.take().map(FramePipe::finish).transpose();
        let status = self.child.wait().context("Failed to wait for FFmpeg")?;
        let stderr = self
            .stderr
            .take()
            .context("FFmpeg already stopped")?
            .join()
            .map_err(|_| anyhow::anyhow!("FFmpeg stderr thread panicked"))?
            .context("Failed to read FFmpeg stderr")?;
        ensure!(status.success(), "FFmpeg exited with {status}: {stderr}");
        Ok(written?.unwrap_or_default())
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        // On a render error kill first to unblock the writer even if the
        // process has stopped reading stdin. Child::kill is a no-op after wait.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(pipe) = self.pipe.take() {
            let _ = pipe.finish();
        }
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.join();
        }
    }
}

/// FFmpeg infers the container from the suffix. Stage beside the destination
/// so the final rename is atomic and existing files survive failed renders.
struct Output {
    temp: TempPath,
    destination: PathBuf,
}

impl Output {
    fn new(output: &Path, audio: &Path) -> Result<Self> {
        if let Ok(meta) = output.symlink_metadata() {
            ensure!(
                meta.is_file(),
                "Expected a regular output file: {}",
                output.display()
            );
            ensure!(
                output.canonicalize()? != audio.canonicalize()?,
                "Output must differ from input audio: {}",
                output.display()
            );
        }
        let dir = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut suffix = OsString::from(".");
        suffix.push(
            output
                .extension()
                .context("Output file needs a video extension")?,
        );
        let temp = tempfile::Builder::new()
            .prefix(".sonica-")
            .suffix(&suffix)
            .tempfile_in(dir)
            .with_context(|| format!("Cannot stage output for {}", output.display()))?
            .into_temp_path();
        Ok(Self {
            temp,
            destination: output.to_owned(),
        })
    }

    fn publish(self) -> Result<()> {
        ensure!(
            self.temp.metadata()?.len() > 0,
            "FFmpeg produced an empty file"
        );
        self.temp
            .persist(&self.destination)
            .with_context(|| format!("Cannot publish {}", self.destination.display()))?;
        Ok(())
    }
}

pub struct FfmpegEncoder {
    process: Ffmpeg,
    output: Output,
    frame_bytes: usize,
}

impl FfmpegEncoder {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        output_path: &Path,
        input_audio: &Path,
        width: u32,
        height: u32,
        fps: u32,
        codec: &str,
        pix_fmt: &str,
        crf: u32,
        bitrate: Option<&str>,
    ) -> Result<Self> {
        let output = Output::new(output_path, input_audio)?;
        let args = build_args(
            &output.temp,
            input_audio,
            width,
            height,
            fps,
            codec,
            pix_fmt,
            crf,
            bitrate,
        );
        let process = Ffmpeg::spawn(&args, true)?;
        log::info!(
            "FFmpeg encoder started: {}x{} @ {}fps, codec={}",
            width,
            height,
            fps,
            codec
        );
        Ok(Self {
            process,
            output,
            frame_bytes: (width as usize) * (height as usize) * 4,
        })
    }

    pub fn write_frame(&mut self, pixels: &mut Vec<u8>) -> Result<()> {
        ensure!(
            pixels.len() == self.frame_bytes,
            "Frame buffer is {} bytes, but FFmpeg expects {} bytes per RGBA frame",
            pixels.len(),
            self.frame_bytes
        );
        let pipe = self
            .process
            .pipe
            .as_ref()
            .context("FFmpeg encoder already stopped")?;
        if !pipe.exchange(pixels) {
            self.process.wait()?;
            anyhow::bail!("FFmpeg stopped accepting frames");
        }
        Ok(())
    }

    pub fn finish(mut self, expected_frames: usize) -> Result<()> {
        let written = self.process.wait()?;
        ensure!(
            written == expected_frames && written > 0,
            "Sent {written} frames to FFmpeg, expected {expected_frames} non-empty frames"
        );
        self.output.publish()
    }
}

/// Encode AAC alongside the Metal render. The final mux then only copies
/// compressed packets, with no raw frames and no serial audio encode.
#[cfg(target_os = "macos")]
pub(super) struct AudioMux {
    process: Ffmpeg,
    audio: PathBuf,
    output: Output,
}

#[cfg(target_os = "macos")]
impl AudioMux {
    pub(super) fn start(dir: &Path, input: &Path, destination: &Path) -> Result<Self> {
        let output = Output::new(destination, input)?;
        let audio = dir.join("audio.m4a");
        let mut args = common_args();
        args.extend([
            "-i".into(),
            input.as_os_str().to_owned(),
            "-map".into(),
            "0:a:0".into(),
        ]);
        append_aac(&mut args);
        args.push(audio.as_os_str().to_owned());
        let process = Ffmpeg::spawn(&args, false)?;
        Ok(Self {
            process,
            audio,
            output,
        })
    }

    pub(super) fn finish(mut self, video: &Path) -> Result<()> {
        self.process.wait().context("Failed to encode AAC audio")?;
        let mut args = common_args();
        args.extend([
            "-i".into(),
            video.as_os_str().to_owned(),
            "-i".into(),
            self.audio.as_os_str().to_owned(),
            "-c".into(),
            "copy".into(),
        ]);
        append_output(&mut args, &self.output.temp);
        Ffmpeg::spawn(&args, false)?.wait()?;
        self.output.publish()
    }
}

fn append_aac(args: &mut Vec<OsString>) {
    args.extend(["-c:a", "aac", "-b:a", "192k"].map(OsString::from));
}

fn common_args() -> Vec<OsString> {
    ["-hide_banner", "-loglevel", "error", "-nostats", "-y"]
        .into_iter()
        .map(OsString::from)
        .collect()
}

fn append_output(args: &mut Vec<OsString>, output: &Path) {
    // Don't let embedded artwork or a video track in the audio source
    // replace the rendered picture via FFmpeg's default stream selection.
    // Both inputs are finite. A partial frame at the end of the audio
    // rounds up to a full video frame, which -shortest can drop.
    args.extend([
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "1:a:0".into(),
        output.as_os_str().to_owned(),
    ]);
}

#[allow(clippy::too_many_arguments)]
fn build_args(
    output_path: &Path,
    input_audio: &Path,
    width: u32,
    height: u32,
    fps: u32,
    codec: &str,
    pix_fmt: &str,
    crf: u32,
    bitrate: Option<&str>,
) -> Vec<OsString> {
    let mut args = common_args();
    args.extend([
        "-f".into(),
        "rawvideo".into(),
        "-pixel_format".into(),
        "rgba".into(),
        "-video_size".into(),
        format!("{width}x{height}").into(),
        "-framerate".into(),
        fps.to_string().into(),
        "-i".into(),
        "pipe:0".into(),
        "-i".into(),
        input_audio.as_os_str().to_owned(),
        "-c:v".into(),
        codec.into(),
        "-pix_fmt".into(),
        pix_fmt.into(),
    ]);

    if let Some(br) = bitrate {
        args.extend([OsString::from("-b:v"), OsString::from(br)]);
    } else {
        args.extend([OsString::from("-crf"), OsString::from(crf.to_string())]);
        args.extend([OsString::from("-preset"), OsString::from("medium")]);
    }
    append_aac(&mut args);
    append_output(&mut args, output_path);
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn disables_progress_logs_and_preserves_paths() {
        let input = Path::new("audio input.wav");
        let output = Path::new("video output.mp4");
        let args = build_args(output, input, 1280, 720, 30, "libx264", "yuv420p", 18, None);

        assert!(args.windows(2).any(|pair| pair == ["-loglevel", "error"]));
        assert!(args.iter().any(|arg| arg == "-nostats"));
        assert!(!args.iter().any(|arg| arg == "-shortest"));
        assert!(args.iter().any(|arg| arg == input.as_os_str()));
        assert_eq!(args.last().unwrap(), output.as_os_str());
        assert!(args.windows(2).any(|pair| pair == ["-map", "0:v:0"]));
        assert!(args.windows(2).any(|pair| pair == ["-map", "1:a:0"]));
        assert!(args.windows(2).any(|pair| pair == ["-crf", "18"]));
    }

    #[test]
    fn hardware_codec_and_bitrate_pass_through() {
        let args = build_args(
            Path::new("out.mov"),
            Path::new("in.wav"),
            64,
            64,
            24,
            "h264_videotoolbox",
            "nv12",
            18,
            Some("3M"),
        );
        assert!(args
            .windows(2)
            .any(|pair| pair == ["-c:v", "h264_videotoolbox"]));
        assert!(args.windows(2).any(|pair| pair == ["-pix_fmt", "nv12"]));
        assert!(args.windows(2).any(|pair| pair == ["-b:v", "3M"]));
        assert!(!args.iter().any(|a| a == "-crf" || a == "-preset"));
    }

    #[test]
    fn two_buffers_rotate_without_copying_or_reordering() {
        struct CheckFrames(u8);
        impl Write for CheckFrames {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                assert_eq!(bytes, &[self.0; 16]);
                self.0 += 1;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let pipe = FramePipe::start(CheckFrames(0)).unwrap();
        let mut buffer = Vec::new();
        let mut addresses = [std::ptr::null(); 2];
        for n in 0..50 {
            buffer.resize(16, n as u8);
            if n < 2 {
                addresses[n] = buffer.as_ptr();
            }
            assert_eq!(buffer.as_ptr(), addresses[n % 2]);
            assert!(pipe.exchange(&mut buffer));
            assert!(buffer.is_empty());
        }
        assert_ne!(addresses[0], addresses[1]);
        assert_eq!(pipe.finish().unwrap(), 50);
    }

    #[test]
    fn writer_failure_unblocks_producer_and_surfaces_on_join() {
        let pipe = FramePipe::start(io::Cursor::new([0u8; 0])).unwrap();
        let mut frame = vec![0; 16];
        assert!(pipe.exchange(&mut frame));
        frame.resize(16, 1);
        assert!(!pipe.exchange(&mut frame));
        let err = pipe.finish().unwrap_err();
        assert_eq!(
            err.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::WriteZero
        );
    }

    #[test]
    fn diagnostic_tail_can_start_mid_character() {
        let bytes = format!("{}!!", "한".repeat(3000));
        let stderr = read_diagnostics(bytes.as_bytes()).unwrap();
        assert!(stderr.starts_with(char::REPLACEMENT_CHARACTER));
        assert!(stderr.ends_with("한!!"));
        let tail = &bytes.as_bytes()[bytes.len() - 4096..];
        assert_eq!(stderr, String::from_utf8_lossy(tail));
    }

    #[test]
    fn publication_is_atomic_and_protects_the_input() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("in.wav");
        let output = dir.path().join("out.mov");
        fs::write(&audio, b"audio").unwrap();
        fs::write(&output, b"keep").unwrap();
        assert!(Output::new(&audio, &audio).is_err());
        let staged = Output::new(&output, &audio).unwrap();
        assert_eq!(staged.temp.extension().unwrap(), "mov");
        fs::write(&staged.temp, b"partial").unwrap();
        drop(staged);
        assert_eq!(fs::read(&output).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        let staged = Output::new(&output, &audio).unwrap();
        fs::write(&staged.temp, b"complete").unwrap();
        staged.publish().unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"complete");
    }

    #[test]
    #[ignore = "requires FFmpeg with lavfi, MPEG-4 and AAC"]
    fn ffmpeg_round_trip_and_interrupted_output() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("silence.wav");
        let output = dir.path().join("test video.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                // 4.05 frames at 5 fps. Both encode and mux must keep frame 5.
                "-t",
                "0.81",
            ])
            .arg(&input)
            .status()
            .unwrap();
        assert!(status.success());

        let open = || {
            FfmpegEncoder::new(
                &output,
                &input,
                16,
                16,
                5,
                "mpeg4",
                "yuv420p",
                18,
                Some("1M"),
            )
            .unwrap()
        };
        fs::write(&output, b"previous render").unwrap();
        let mut frame = Vec::new();
        {
            let mut cancelled = open();
            assert!(cancelled.write_frame(&mut frame).is_err());
            frame.resize(16 * 16 * 4, 255);
            cancelled.write_frame(&mut frame).unwrap();
        }
        assert_eq!(fs::read(&output).unwrap(), b"previous render");

        let mut incomplete = open();
        frame.resize(16 * 16 * 4, 0);
        incomplete.write_frame(&mut frame).unwrap();
        assert!(incomplete.finish(5).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"previous render");

        let mut encoder = open();
        for n in 0..5 {
            frame.resize(16 * 16 * 4, n * 50);
            encoder.write_frame(&mut frame).unwrap();
        }
        encoder.finish(5).unwrap();
        let decode = |path: &Path| {
            let decoded = Command::new("ffmpeg")
                .args(["-loglevel", "error", "-i"])
                .arg(path)
                .args([
                    "-map",
                    "0:v:0",
                    "-pix_fmt",
                    "gray",
                    "-fps_mode",
                    "passthrough",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                    "-map",
                    "0:a:0",
                    "-f",
                    "null",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(
                decoded.status.success(),
                "{}",
                String::from_utf8_lossy(&decoded.stderr)
            );
            decoded.stdout
        };
        let pixels = decode(&output);
        assert_eq!(pixels.len(), 16 * 16 * 5);
        let shades: Vec<_> = pixels.chunks_exact(16 * 16).map(|slice| slice[0]).collect();
        assert!(shades.windows(2).all(|w| w[0] < w[1]));
        #[cfg(target_os = "macos")]
        {
            let muxed = dir.path().join("muxed.mp4");
            AudioMux::start(dir.path(), &input, &muxed)
                .unwrap()
                .finish(&output)
                .unwrap();
            assert_eq!(decode(&muxed), pixels);
        }
    }
}
