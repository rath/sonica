use anyhow::{anyhow, Context, Result};
use std::path::Path;
use std::process::Command;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

pub struct AudioData {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

pub fn decode_audio(path: &Path) -> Result<AudioData> {
    let audio = match decode_with_symphonia(path) {
        Ok(audio) => audio,
        Err(symphonia_error) => {
            log::warn!(
                "Symphonia could not decode {}: {:#}. Falling back to FFmpeg.",
                path.display(),
                symphonia_error
            );
            decode_with_ffmpeg(path).map_err(|ffmpeg_error| {
                anyhow!(
                    "Failed to decode audio with both Symphonia and FFmpeg.\n\
                     Symphonia: {symphonia_error:#}\n\
                     FFmpeg: {ffmpeg_error:#}"
                )
            })?
        }
    };

    log::info!(
        "Decoded audio: {} samples, {}Hz, {:.1}s",
        audio.samples.len(),
        audio.sample_rate,
        audio.samples.len() as f32 / audio.sample_rate as f32
    );

    Ok(audio)
}

fn decode_with_symphonia(path: &Path) -> Result<AudioData> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("Failed to open audio file: {}", path.display()))?;

    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .context("Failed to probe audio format")?;

    // Match the encoder's explicit 0:a:0 selection. Container defaults can
    // point at a different language or commentary track.
    let track = format
        .first_track(TrackType::Audio)
        .context("No audio tracks found")?;

    let track_id = track.id;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .context("Audio track has no codec parameters")?;

    let sample_rate = codec_params.sample_rate.context("Unknown sample rate")?;

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
        .context("Failed to create audio decoder")?;

    let mut all_samples: Vec<f32> = Vec::new();
    let mut packet_samples: Vec<f32> = Vec::new();

    // Channel metadata is unreliable for some streams (e.g. raw AAC can carry
    // none), so the authoritative channel count comes from the first
    // successfully decoded buffer.
    let mut channels = codec_params.channels.as_ref().map(|c| c.count());

    // A corrupt stream can emit decode errors for every packet; bail out
    // instead of "successfully" decoding nothing.
    const MAX_CONSECUTIVE_DECODE_ERRORS: usize = 100;
    let mut consecutive_decode_errors: usize = 0;

    while let Some(packet) = format.next_packet()? {
        if packet.track_id != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(symphonia::core::errors::Error::DecodeError(_)) => {
                consecutive_decode_errors += 1;
                if consecutive_decode_errors > MAX_CONSECUTIVE_DECODE_ERRORS {
                    anyhow::bail!(
                        "Exceeded {} consecutive audio decode errors; the file is likely corrupt",
                        MAX_CONSECUTIVE_DECODE_ERRORS
                    );
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        consecutive_decode_errors = 0;

        let channels = channels.get_or_insert_with(|| {
            let detected = decoded.spec().channels().count();
            log::info!("Detected {} audio channel(s)", detected);
            detected
        });

        decoded.copy_to_vec_interleaved(&mut packet_samples);
        downmix_to_mono(&mut all_samples, &packet_samples, *channels);
    }

    if all_samples.is_empty() {
        anyhow::bail!(
            "No decodable audio frames in {} (probe succeeded, but every packet failed or was empty)",
            path.display()
        );
    }
    drop(decoder);
    drop(format);

    Ok(AudioData {
        samples: all_samples,
        sample_rate,
    })
}

/// Downmix interleaved samples to mono, appending to `out`.
///
/// A truncated final interleaved frame (fewer than `channels` samples) can
/// never average correctly, so it is skipped instead of averaged with a short
/// divisor that skews the peak level.
fn downmix_to_mono(out: &mut Vec<f32>, interleaved: &[f32], channels: usize) {
    assert!(channels >= 1, "channel count must be positive");
    if channels == 1 {
        out.extend_from_slice(interleaved);
        return;
    }
    for frame_samples in interleaved.chunks_exact(channels) {
        let mono: f32 = frame_samples.iter().sum::<f32>() / channels as f32;
        out.push(mono);
    }
}

const FFMPEG_FALLBACK_SAMPLE_RATE: u32 = 48_000;

fn decode_with_ffmpeg(path: &Path) -> Result<AudioData> {
    // A colon in a relative filename is otherwise interpreted as a protocol
    // by FFmpeg. The decoder only accepts existing local files.
    let path = path
        .canonicalize()
        .with_context(|| format!("Failed to resolve audio file: {}", path.display()))?;
    let sample_rate = FFMPEG_FALLBACK_SAMPLE_RATE.to_string();
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:a:0",
            "-vn",
            "-ac",
            "1",
            "-ar",
            &sample_rate,
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "pipe:1",
        ])
        .output()
        .context("Failed to run FFmpeg audio decoder. Is ffmpeg installed?")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("FFmpeg audio decoder exited with an error:\n{stderr}");
    }

    let samples = parse_f32le(&output.stdout)?;
    if samples.is_empty() {
        anyhow::bail!("FFmpeg audio decoder returned no samples");
    }

    Ok(AudioData {
        samples,
        sample_rate: FFMPEG_FALLBACK_SAMPLE_RATE,
    })
}

fn parse_f32le(bytes: &[u8]) -> Result<Vec<f32>> {
    let (chunks, tail) = bytes.as_chunks::<4>();
    if !tail.is_empty() {
        anyhow::bail!("FFmpeg returned a truncated f32le audio stream");
    }

    Ok(chunks.iter().copied().map(f32::from_le_bytes).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_little_endian_float_samples() {
        let expected = [-1.0f32, -0.25, 0.0, 0.5, 1.0];
        let bytes = expected
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect::<Vec<_>>();

        let samples = parse_f32le(&bytes).unwrap();

        assert_eq!(samples, expected);
    }

    #[test]
    fn rejects_truncated_float_stream() {
        assert!(parse_f32le(&[0, 1, 2]).is_err());
    }

    #[test]
    fn mono_downmix_appends_as_is() {
        let mut out = vec![0.5];
        downmix_to_mono(&mut out, &[0.25, 0.75], 1);
        assert_eq!(out, vec![0.5, 0.25, 0.75]);
    }

    #[test]
    fn stereo_downmix_averages_frames_and_skips_truncated_remainder() {
        let mut out = Vec::new();
        // Two full frames plus one lone trailing sample, which is skipped.
        downmix_to_mono(&mut out, &[0.0, 1.0, 0.5, 0.5, 0.9], 2);
        let expected: Vec<f32> = vec![0.5, 0.5];
        assert_eq!(out, expected);
    }

    #[test]
    fn downmix_same_ogg_style_interleaving() {
        // Six-channel audio meaningfully downmixes to the true average of each
        // interleaved frame.
        let mut out = Vec::new();
        downmix_to_mono(&mut out, &[0.0, 0.0, 0.0, 1.0, 1.0, 1.0], 6);
        assert_eq!(out, vec![0.5]);
    }

    fn write_multitrack_fixture(
        directory: &Path,
        extension: &str,
        codec: &str,
    ) -> std::path::PathBuf {
        let path = directory.join(format!("take:01.{extension}"));
        let output = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=mono:d=0.2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=1000:sample_rate=48000:duration=0.8",
                "-map",
                "0:a:0",
                "-map",
                "1:a:0",
                "-c:a",
                codec,
                "-ac:a:1",
                "2",
                "-disposition:a:0",
                "0",
                "-disposition:a:1",
                "default",
            ])
            .arg(&path)
            .output()
            .expect("start FFmpeg");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        path
    }

    fn assert_first_track(audio: AudioData) {
        // Allow encoder priming, but not the longer default track. The first
        // track is silence; the default track is a clearly audible test tone.
        let seconds = audio.samples.len() as f32 / audio.sample_rate as f32;
        assert!(
            (0.19..0.26).contains(&seconds),
            "decoded {seconds}s instead of first track"
        );
        assert!(audio.samples.iter().all(|sample| sample.abs() < 1e-4));
    }

    #[test]
    #[ignore = "requires FFmpeg"]
    fn symphonia_selects_first_audio_track_instead_of_container_default() {
        let directory = tempfile::tempdir().unwrap();
        let path = write_multitrack_fixture(directory.path(), "mka", "pcm_s16le");
        assert_first_track(decode_with_symphonia(&path).unwrap());
    }

    #[test]
    #[ignore = "requires FFmpeg with libopus"]
    fn ffmpeg_selects_first_audio_track_instead_of_container_default() {
        let directory = tempfile::tempdir().unwrap();
        let path = write_multitrack_fixture(directory.path(), "webm", "libopus");
        assert_first_track(decode_with_ffmpeg(&path).unwrap());
    }
}
