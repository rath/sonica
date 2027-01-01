//! Exercise the shipped CLI, including GPU rendering, encoding and final mux.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{fs, process::Command};

fn run(command: &mut Command) -> Result<Vec<u8>> {
    let output = command
        .output()
        .with_context(|| format!("Starting {command:?}"))?;
    ensure!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn seconds(value: &Value) -> Result<f64> {
    Ok(value
        .as_str()
        .context("missing stream or frame timestamp")?
        .parse()?)
}

fn check_pipeline<const WIDTH: usize>(
    codec: &str,
    expected_codec: &str,
    effects: &str,
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().canonicalize()?;
    // 7.1 frame intervals. The last frame must survive both ring drain and mux.
    run(Command::new("ffmpeg")
        .current_dir(&dir)
        .args(["-v", "error", "-f", "lavfi"])
        .args(["-i", "sine=sample_rate=48000:duration=0.71", "tone.wav"]))?;

    // Encode the frame number in red. A valid timeline alone would not catch
    // stale, duplicated or swapped textures with freshly assigned timestamps.
    fs::write(
        dir.join("manifest.json"),
        r#"{"name":"ramp","display_name":"Ramp","shaders":{"fragment":"main.wgsl"}}"#,
    )?;
    fs::write(
        dir.join("main.wgsl"),
        r#"// #import "common.wgsl"
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let red = 0.15 + 0.10 * f32(u.frame);
    return vec4<f32>(red * red, 0.02, 0.25, 1.0);
}
"#,
    )?;
    let mut cli = Command::new(env!("CARGO_BIN_EXE_sonica"));
    cli.current_dir(&dir)
        .args(["tone.wav", "-o", "out.mp4", "-t"])
        .arg(&dir)
        .args([
            "--width",
            &WIDTH.to_string(),
            "--height",
            "192",
            "--fps",
            "10",
        ])
        .args(["--codec", codec, "--effects", effects])
        .args(["--title", "SONICA", "--show-time"]);
    if codec.ends_with("_avfoundation") {
        cli.args(["--bitrate", "3M"]);
    }
    #[cfg(feature = "subtitles")]
    {
        fs::write(
            dir.join("cue.srt"),
            "1\n00:00:00,250 --> 00:00:00,550\nCAPTION\n\n",
        )?;
        cli.args(["--subtitle-file", "cue.srt"]).args([
            "--subtitle-margin-bottom",
            "0.25",
            "--subtitle-font-size",
            "24",
        ]);
    }
    run(&mut cli)?;

    let fields =
        "stream=codec_name,duration,width,height:frame=media_type,best_effort_timestamp_time";
    let probe = run(Command::new("ffprobe").current_dir(&dir).args([
        "-v",
        "error",
        "-of",
        "json",
        "-show_entries",
        fields,
        "out.mp4",
    ]))?;
    let probe: Value = serde_json::from_slice(&probe)?;
    let video = &probe["streams"][0];
    let audio = &probe["streams"][1];
    assert_eq!(video["codec_name"], expected_codec);
    assert_eq!(
        (video["width"].as_u64(), video["height"].as_u64()),
        (Some(WIDTH as u64), Some(192))
    );
    assert!(
        (seconds(&video["duration"])? - 0.8).abs() < 0.005,
        "{video}"
    );
    assert_eq!(audio["codec_name"], "aac");
    assert!(
        (seconds(&audio["duration"])? - 0.71).abs() < 0.03,
        "{audio}"
    );
    let frames: Vec<_> = probe["frames"]
        .as_array()
        .context("missing frames")?
        .iter()
        .filter(|f| f["media_type"] == "video")
        .collect();
    assert_eq!(frames.len(), 8);

    // Decode without duplicating frames.
    let pixels = run(Command::new("ffmpeg")
        .current_dir(&dir)
        .args(["-v", "error", "-i", "out.mp4", "-map", "0:v:0"])
        .args(["-fps_mode", "passthrough", "-pix_fmt", "rgb24"])
        .args(["-f", "rawvideo", "pipe:1"]))?;
    let row = WIDTH * 3;
    assert_eq!(pixels.len(), 8 * row * 192);
    let mut previous = 0;
    for (i, frame) in pixels.chunks_exact(row * 192).enumerate() {
        let pts = seconds(&frames[i]["best_effort_timestamp_time"])?;
        assert!((pts - i as f64 / 10.0).abs() < 0.005, "frame {i}: {pts}");
        let center = 96 * row + WIDTH / 2 * 3;
        let red = frame[center];
        assert!(
            red.saturating_sub(previous) > 10,
            "{codec} frame {i}: red {previous} -> {red}"
        );
        previous = red;
        let blue = frame[center + 2];
        assert!((115..=160).contains(&blue), "incorrect blue channel at {i}");
        assert_eq!(
            blue.saturating_sub(frame[2]) > 20,
            effects != "none",
            "unexpected vignette at {i}"
        );
        let text = |rows: &[u8]| {
            rows.as_chunks::<3>()
                .0
                .iter()
                .filter(|p| p[1] > 175)
                .count()
                > 15
        };
        assert!(text(&frame[..48 * row]), "missing title at {i}");
        assert!(text(&frame[160 * row..]), "missing time at {i}");
        #[cfg(feature = "subtitles")]
        assert_eq!(
            text(&frame[100 * row..148 * row]),
            (3..=5).contains(&i),
            "caption at {i}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires a GPU, FFmpeg with libx264 and ffprobe"]
fn ffmpeg_pipeline() -> Result<()> {
    // 352 pixels require row packing, 384 allow direct mapped writes.
    check_pipeline::<352>("libx264", "h264", "vignette,vignette")?;
    check_pipeline::<384>("libx264", "h264", "vignette")
}

#[cfg(unix)]
#[test]
#[ignore = "requires a GPU, FFmpeg and ffprobe"]
fn relative_paths_with_colons_are_local_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let audio = dir.path().join("take:01.wav");
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", "anullsrc=r=48000:d=0.1"])
        .arg(&audio))?;
    fs::create_dir(dir.path().join("videos:out"))?;
    let mut codecs = vec!["libx264"];
    if cfg!(target_os = "macos") {
        codecs.push("h264_avfoundation");
    }
    for codec in codecs {
        run(Command::new(env!("CARGO_BIN_EXE_sonica"))
            .current_dir(dir.path())
            .args(["take:01.wav", "-o", "videos:out/clip.mp4", "--codec", codec])
            .args(["--width", "64", "--height", "64", "--effects", "none"]))?;
        let output = run(Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type",
                "-of",
                "json",
            ])
            .arg(dir.path().join("videos:out/clip.mp4")))?;
        let probe: Value = serde_json::from_slice(&output)?;
        assert_eq!(probe["streams"][0]["codec_type"], "video");
        assert_eq!(probe["streams"][1]["codec_type"], "audio");
    }
    Ok(())
}

#[test]
#[ignore = "requires a GPU and FFmpeg"]
fn template_switches_preserve_default_effects_and_explicit_overrides() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("config.toml"), "")?;
    for (name, effects) in [
        ("000_plain", vec![]),
        ("001_single", vec!["vignette"]),
        ("002_double", vec!["vignette", "vignette"]),
        ("003_black", vec![]),
    ] {
        let template = dir.path().join("templates").join(name);
        fs::create_dir_all(&template)?;
        fs::write(
            template.join("manifest.json"),
            serde_json::json!({
                "name": name, "display_name": name,
                "shaders": {"fragment": "main.wgsl"}, "default_effects": effects,
            })
            .to_string(),
        )?;
        let level = if name == "003_black" { "0.0" } else { "0.5" };
        fs::write(template.join("main.wgsl"), format!(
            "// #import \"common.wgsl\"\n@fragment fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {{ return vec4<f32>({level}, {level}, {level}, 1.0); }}\n"))?;
    }
    let listing = run(Command::new(env!("CARGO_BIN_EXE_sonica"))
        .current_dir(dir.path())
        .args(["--config", "config.toml", "--list-templates"]))?;
    let count = String::from_utf8(listing)?.lines().skip(1).count();
    // Two frames per template, including any other discoverable templates.
    let source = format!("anullsrc=r=48000:d={}", count as f64 / 5.0);
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", &source])
        .arg(dir.path().join("audio.wav")))?;
    for override_effects in [None, Some("none"), Some("echo:2")] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sonica"));
        command.current_dir(dir.path()).args([
            "audio.wav",
            "--config",
            "config.toml",
            "-t",
            "all",
            "-o",
            "all.mp4",
            "--width",
            "64",
            "--height",
            "64",
            "--fps",
            "10",
            "--crf",
            "0",
        ]);
        if let Some(effects) = override_effects {
            command.args(["--effects", effects]);
        }
        run(&mut command)?;
        let pixels = run(Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(dir.path().join("all.mp4"))
            .args([
                "-map",
                "0:v:0",
                "-frames:v",
                "8",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "pipe:1",
            ]))?;
        let frame_size = 64 * 64 * 3;
        assert_eq!(pixels.len(), 8 * frame_size);
        let corner = |frame: usize| pixels[frame * frame_size];
        let center = |frame: usize| pixels[frame * frame_size + (32 * 64 + 32) * 3];
        for frame in [0, 2, 4] {
            assert!(center(frame).abs_diff(center(0)) <= 3, "center at {frame}");
        }
        // The first black frame must not inherit the previous gray frame,
        // even when every slot reuses the same temporal history surfaces.
        assert!(
            center(6) <= 3 && center(7) <= 3,
            "stale history at cut {override_effects:?}"
        );
        if override_effects.is_some() {
            assert_eq!(corner(0), corner(2));
            assert_eq!(corner(2), corner(4));
        } else {
            assert!(corner(0).saturating_sub(corner(2)) > 20);
            assert!(corner(2).saturating_sub(corner(4)) > 10);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires a GPU, FFmpeg with libx264rgb and ffprobe"]
fn seeded_ink_pipeline_preserves_motion_and_explicit_art_direction() -> Result<()> {
    const WIDTH: usize = 96;
    const HEIGHT: usize = 64;
    const FPS: usize = 10;
    const FRAME_SIZE: usize = WIDTH * HEIGHT * 3;
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("config.toml"),
        "effects = ['vignette']\n[visuals]\nseed = 23\npalette = 'dusk'\n",
    )?;
    run(Command::new("ffmpeg").current_dir(dir.path()).args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=330:sample_rate=48000:duration=1",
        "audio.wav",
    ]))?;

    let render = |name: &str, seed: Option<u32>, palette: &str, effects: &str| -> Result<Vec<u8>> {
        let output = format!("{name}.mp4");
        let mut cli = Command::new(env!("CARGO_BIN_EXE_sonica"));
        cli.current_dir(dir.path()).args([
            "audio.wav",
            "--config",
            "config.toml",
            "-t",
            "ink_flow",
            "-o",
            &output,
            "--width",
            &WIDTH.to_string(),
            "--height",
            &HEIGHT.to_string(),
            "--fps",
            &FPS.to_string(),
            "--palette",
            palette,
            "--effects",
            effects,
            // RGB lossless encoding avoids chroma subsampling, video-range
            // conversions and quantization thresholds in pixel assertions.
            "--codec",
            "libx264rgb",
            "--pix-fmt",
            "rgb24",
            "--crf",
            "0",
        ]);
        if let Some(seed) = seed {
            cli.args(["--seed", &seed.to_string()]);
        }
        run(&mut cli)?;
        let pixels = run(Command::new("ffmpeg").current_dir(dir.path()).args([
            "-v",
            "error",
            "-i",
            &output,
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ]))?;
        ensure!(
            pixels.len() == FPS * FRAME_SIZE,
            "{name}: wrong video frame count"
        );
        Ok(pixels)
    };

    let first = render("seed7", Some(7), "ivory", "none")?;
    let repeated = render("seed7-repeat", Some(7), "ivory", "none")?;
    ensure!(
        first == repeated,
        "The same seed did not reproduce the ink frames"
    );
    let configured_seed = render("configured-seed23", None, "ivory", "none")?;
    let first_last = &first[first.len() - FRAME_SIZE..];
    let configured_last = &configured_seed[configured_seed.len() - FRAME_SIZE..];
    let changed_samples =
        |a: &[u8], b: &[u8]| a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 2).count();
    ensure!(
        changed_samples(first_last, configured_last) > FRAME_SIZE / 100,
        "Explicit --seed 7 did not override configured seed 23"
    );
    ensure!(
        changed_samples(&first[..FRAME_SIZE], first_last) > FRAME_SIZE / 100,
        "Ink state did not evolve across the video"
    );

    let black_palette = "#000000,#000000,#000000";
    let unmapped = render("black-unmapped", Some(7), black_palette, "none")?;
    ensure!(
        unmapped.iter().any(|value| *value > 0),
        "Expected visible paper texture before palette mapping"
    );
    let mapped = render("black-mapped", Some(7), black_palette, "palette_map")?;
    ensure!(
        mapped.iter().all(|value| *value == 0),
        "The custom palette or explicit palette_map override was not applied"
    );

    // Exercise the complete modern effect chain through the CLI and encoder,
    // including history allocation and the frame-audio uniform plumbing.
    let processed = render(
        "modern-effects",
        Some(7),
        "ivory",
        "palette_map,soft_refraction:0.4,surface_relief:0.3,temporal_trails:0.4,soft_diffusion:0.3,print_texture:0.3",
    )?;
    ensure!(
        changed_samples(first_last, &processed[processed.len() - FRAME_SIZE..]) > FRAME_SIZE / 100,
        "The modern effect chain did not change the rendered image"
    );
    let probe = run(Command::new("ffprobe").current_dir(dir.path()).args([
        "-v",
        "error",
        "-show_entries",
        "stream=codec_type,nb_frames,width,height",
        "-of",
        "json",
        "modern-effects.mp4",
    ]))?;
    let probe: Value = serde_json::from_slice(&probe)?;
    assert_eq!(probe["streams"][0]["codec_type"], "video");
    assert_eq!(probe["streams"][0]["nb_frames"], FPS.to_string());
    assert_eq!(probe["streams"][0]["width"], WIDTH);
    assert_eq!(probe["streams"][0]["height"], HEIGHT);
    assert_eq!(probe["streams"][1]["codec_type"], "audio");
    Ok(())
}

#[test]
#[ignore = "requires a GPU and FFmpeg with libx264"]
fn modern_templates_respond_to_attacks_at_thumbnail_size() -> Result<()> {
    const WIDTH: usize = 160;
    const HEIGHT: usize = 96;
    const FPS: usize = 20;
    const FRAME_SIZE: usize = WIDTH * HEIGHT * 3;
    const ATTACKS: [usize; 3] = [30, 55, 80];
    const RESPONSE_FRAMES: usize = 9;
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("config.toml"), "")?;
    // Three-band diagnostic bursts exercise bass, mids and highs. Long silence
    // on either side distinguishes audio response from a free-running loop.
    run(Command::new("ffmpeg").current_dir(dir.path()).args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "aevalsrc='if(between(t,1.5,1.7)+between(t,2.75,2.95)+between(t,4,4.2),0.24*(sin(2*PI*90*t)+sin(2*PI*660*t)+sin(2*PI*4500*t)),0)':sample_rate=48000:duration=7",
        "attacks.wav",
    ]))?;

    // Average 4x4 blocks so codec noise or fine grain cannot stand in for a
    // visible change of form. Contrast normalization rejects brightness-only
    // pulses while the absolute difference prevents amplifying near-black noise.
    let thumbnail = |frame: &[u8]| -> Vec<f64> {
        (0..HEIGHT / 4)
            .flat_map(|y| {
                (0..WIDTH / 4).map(move |x| {
                    let mut light = 0.0;
                    for dy in 0..4 {
                        for dx in 0..4 {
                            let i = ((y * 4 + dy) * WIDTH + x * 4 + dx) * 3;
                            light += 0.2126 * f64::from(frame[i])
                                + 0.7152 * f64::from(frame[i + 1])
                                + 0.0722 * f64::from(frame[i + 2]);
                        }
                    }
                    light / 16.0
                })
            })
            .collect()
    };
    let change = |a: &[f64], b: &[f64]| -> (f64, f64) {
        let n = a.len() as f64;
        let mean_a = a.iter().sum::<f64>() / n;
        let mean_b = b.iter().sum::<f64>() / n;
        let deviation = |v: &[f64], mean: f64| {
            (v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n)
                .sqrt()
                .max(5.0)
        };
        let std_a = deviation(a, mean_a);
        let std_b = deviation(b, mean_b);
        let absolute = a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum::<f64>() / n;
        let shape = (a
            .iter()
            .zip(b)
            .map(|(a, b)| ((a - mean_a) / std_a - (b - mean_b) / std_b).powi(2))
            .sum::<f64>()
            / n)
            .sqrt();
        (absolute, shape)
    };

    let mut failures = Vec::new();
    for template in [
        "spectral_relief",
        "living_membrane",
        "refractive_object",
        "kinetic_poster",
        "granular_sculpture",
        "ink_flow",
    ] {
        run(Command::new(env!("CARGO_BIN_EXE_sonica"))
            .current_dir(dir.path())
            .args([
                "attacks.wav",
                "--config",
                "config.toml",
                "-t",
                template,
                "-o",
                "out.mp4",
                "--width",
                &WIDTH.to_string(),
                "--height",
                &HEIGHT.to_string(),
                "--fps",
                &FPS.to_string(),
                "--seed",
                "7",
                "--effects",
                "none",
                "--codec",
                "libx264",
                "--crf",
                "18",
            ]))?;
        let pixels = run(Command::new("ffmpeg").current_dir(dir.path()).args([
            "-v",
            "error",
            "-i",
            "out.mp4",
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ]))?;
        ensure!(
            pixels.len() == 7 * FPS * FRAME_SIZE,
            "{template}: frame count"
        );
        let frames: Vec<_> = pixels
            .as_chunks::<FRAME_SIZE>()
            .0
            .iter()
            .map(|frame| thumbnail(frame))
            .collect();
        // Stop 200 ms before the first attack, beyond the FFT half-window.
        let silent_motion = (5..ATTACKS[0] - 4)
            .map(|i| change(&frames[5], &frames[i]).0)
            .fold(0.0, f64::max);
        if silent_motion >= 1.5 {
            failures.push(format!(
                "{template}: moves before the first sound ({silent_motion:.3}/255)"
            ));
        }

        let mut active_motion = 0.0;
        for attack in ATTACKS {
            let baseline = &frames[attack - 5];
            let response = attack + 1..=attack + RESPONSE_FRAMES;
            let changes: Vec<_> = response
                .clone()
                .map(|i| change(baseline, &frames[i]))
                .collect();
            let visible = changes
                .iter()
                .filter(|(a, s)| *a > 3.0 && *s > 0.10)
                .count();
            if visible < 3 {
                failures.push(format!(
                    "{template}: attack at {:.2}s lacks sustained shape change: {changes:?}",
                    attack as f64 / FPS as f64
                ));
            }
            active_motion += response
                .map(|i| change(&frames[i - 1], &frames[i]).0)
                .sum::<f64>();
        }
        // Only the recorded spectrum may still be scrolling after a release.
        if template != "spectral_relief" {
            active_motion /= (ATTACKS.len() * RESPONSE_FRAMES) as f64;
            let settled_motion = (6 * FPS + 1..7 * FPS)
                .map(|i| change(&frames[i - 1], &frames[i]).0)
                .sum::<f64>()
                / (FPS - 1) as f64;
            if settled_motion >= active_motion * 0.6 + 0.05 {
                failures.push(format!(
                    "{template}: still moving in silence: attack {active_motion:.3}, settled {settled_motion:.3}"
                ));
            }
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires Metal, AVFoundation H.264/HEVC, FFmpeg and ffprobe"]
fn avfoundation_pipeline() -> Result<()> {
    check_pipeline::<352>("h264_avfoundation", "h264", "none")?;
    check_pipeline::<352>("hevc_avfoundation", "hevc", "vignette,vignette")
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires Metal, AVFoundation H.264, FFmpeg and ffprobe"]
fn single_frame_has_one_frame_duration() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(Command::new("ffmpeg").current_dir(dir.path()).args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:d=0.02",
        "short.wav",
    ]))?;
    run(Command::new(env!("CARGO_BIN_EXE_sonica"))
        .current_dir(dir.path())
        .args([
            "short.wav",
            "-t",
            "all",
            "--effects",
            "none",
            "--codec",
            "h264_avfoundation",
        ])
        .args([
            "--width", "320", "--height", "192", "--fps", "30", "-o", "one.mp4",
        ]))?;
    let output = run(Command::new("ffprobe").current_dir(dir.path()).args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=duration,nb_frames",
        "-of",
        "json",
        "one.mp4",
    ]))?;
    let probe: Value = serde_json::from_slice(&output)?;
    let video = &probe["streams"][0];
    assert_eq!(video["nb_frames"], "1");
    assert!(
        (seconds(&video["duration"])? - 1.0 / 30.0).abs() < 0.001,
        "{video}"
    );
    Ok(())
}
