use anyhow::Result;
use clap::Parser;
use std::collections::HashMap;
use std::path::PathBuf;

/// Shown at the bottom of `--help`. Kept task-shaped: each line is a job
/// someone actually comes to sonica to do, not a tour of the flags.
const EXAMPLES: &str = "\
EXAMPLES:
  # Defaults: frequency_bars, 1080p30, template's own effects
  sonica track.wav -o out.mp4

  # Pick a look, add effects (see --list-templates / --list-effects)
  sonica track.wav -t circular_spectrum --effects crt

  # Draw contours from sound history or animate the title itself
  sonica track.wav -t spectral_relief --palette ivory --param contours=24
  sonica track.wav -t kinetic_poster --title \"FORM IN MOTION\" --palette ember

  # Simulate ink from a repeatable starting pattern
  sonica track.wav -t ink_flow --seed 23 --effects echo:0.4

  # Dial an effect's intensity per effect (or for a whole preset)
  sonica track.wav --effects \"crt:0.6,bloom\"

  # Strip the template's default effects
  sonica track.wav -t kaleidoscope --effects none

  # Smaller, faster render for previewing
  sonica track.wav --width 1024 --height 576 --crf 23

  # Burn in speech subtitles (build with --features subtitles)
  sonica talk.mp3 --subtitles --whisper-model small --subtitle-lang en

  # Transcribe first, hand-correct the SRT, then render it
  sonica talk.mp3 --transcribe-only --write-subtitles talk.srt
  sonica talk.mp3 --subtitle-file talk.srt

  # Non-Latin subtitles need a font with those glyphs
  sonica talk.mp3 --subtitle-file zh.srt \\
    --subtitle-font \"/System/Library/Fonts/Hiragino Sans GB.ttc\"

NOTES:
  * --subtitle-font-size is in pixels, so lower it when you lower --height.
  * film_grain is high-entropy noise and can inflate the file size ~10x at a
    low --crf; raise --crf or set --bitrate if you use it.
  * Requires ffmpeg on PATH.
";

#[derive(Parser, Debug)]
#[command(
    name = "sonica",
    about = "GPU-accelerated audio visualizer video generator",
    long_about = "Renders an audio file into an MP4 visualization on the GPU.\n\
                  \n\
                  A run picks one TEMPLATE (the visual itself) and any number of\n\
                  EFFECTS (post-processing applied on top of it). These are separate\n\
                  things: circular_spectrum is a template, bloom is an effect.",
    after_help = "Run `sonica --help` for the full list of templates, effects, and examples.",
    after_long_help = EXAMPLES,
    max_term_width = 100
)]
pub struct Cli {
    /// Input audio file (WAV, MP3, FLAC, OGG, AAC, WebM/Opus, or any FFmpeg-supported format)
    pub input: Option<PathBuf>,

    // ---------------------------------------------------------------- Visuals
    /// Visual template; see --list-templates
    #[arg(
        short,
        long,
        default_value = "frequency_bars",
        help_heading = "Visuals"
    )]
    pub template: String,

    /// Post-processing effects, comma-separated; see --list-effects
    /// (append `:0.0`–`10.0` to scale one, e.g. `bloom:0.4`)
    #[arg(long, value_delimiter = ',', help_heading = "Visuals")]
    pub effects: Vec<String>,

    /// Template parameter overrides (key=value, comma-separated)
    #[arg(
        long = "param",
        value_delimiter = ',',
        value_name = "KEY=VALUE",
        help_heading = "Visuals"
    )]
    pub params: Vec<String>,

    /// Choose ivory, dusk, ember, lagoon, mono or three comma-separated
    /// #RRGGBB colors (background, foreground, accent). Use --effects
    /// palette_map to recolor a classic template.
    #[arg(long, value_name = "PALETTE", help_heading = "Visuals")]
    pub palette: Option<String>,

    /// Reproducible seed for modern visual templates
    #[arg(long, default_value_t = 7, help_heading = "Visuals")]
    pub seed: u32,

    /// Video width in pixels
    #[arg(long, default_value_t = 1920, help_heading = "Visuals")]
    pub width: u32,

    /// Video height in pixels
    #[arg(long, default_value_t = 1080, help_heading = "Visuals")]
    pub height: u32,

    /// Frames per second
    #[arg(long, default_value_t = 30, help_heading = "Visuals")]
    pub fps: u32,

    /// Force a GPU backend: auto, metal, vulkan, dx12, gl, webgpu
    #[arg(long, value_name = "BACKEND", help_heading = "Visuals")]
    pub backend: Option<String>,

    // ------------------------------------------------------ Output & encoding
    /// Output video file
    #[arg(
        short,
        long,
        default_value = "output.mp4",
        help_heading = "Output & Encoding"
    )]
    pub output: PathBuf,

    /// FFmpeg quality (0-51, lower = better). Ignored when --bitrate is set
    #[arg(long, default_value_t = 18, help_heading = "Output & Encoding")]
    pub crf: u32,

    /// Target bitrate (e.g. 2400k, 5M). Overrides --crf
    #[arg(short, long, help_heading = "Output & Encoding")]
    pub bitrate: Option<String>,

    /// FFmpeg video codec, or h264_avfoundation / hevc_avfoundation on macOS
    #[arg(long, default_value = "libx264", help_heading = "Output & Encoding")]
    pub codec: String,

    /// FFmpeg pixel format
    #[arg(long, default_value = "yuv420p", help_heading = "Output & Encoding")]
    pub pix_fmt: String,

    // ----------------------------------------------------------- Text overlay
    /// Main text in kinetic_poster (defaults to the input file stem),
    /// or a corner overlay on other templates
    #[arg(long, help_heading = "Text Overlay")]
    pub title: Option<String>,

    /// Show elapsed time overlay
    #[arg(long, help_heading = "Text Overlay")]
    pub show_time: bool,

    /// Font file for title/time overlay (TTF/OTF path)
    #[arg(long, value_name = "PATH", help_heading = "Text Overlay")]
    pub font: Option<PathBuf>,

    /// Font URL for title/time overlay (direct TTF/OTF URL or Google Fonts URL)
    #[arg(long, value_name = "URL", help_heading = "Text Overlay")]
    pub font_url: Option<String>,

    /// Installed font family for title/time overlay
    #[arg(long, value_name = "NAME", help_heading = "Text Overlay")]
    pub font_family: Option<String>,

    // -------------------------------------------------------------- Subtitles
    /// Transcribe speech and burn in subtitles (build with --features subtitles)
    #[arg(long, help_heading = "Subtitles")]
    pub subtitles: bool,

    /// Burn in subtitles from an existing SRT instead of transcribing
    #[arg(long, value_name = "PATH", help_heading = "Subtitles")]
    pub subtitle_file: Option<PathBuf>,

    /// Save the generated subtitles as an editable SRT
    #[arg(long, value_name = "PATH", help_heading = "Subtitles")]
    pub write_subtitles: Option<PathBuf>,

    /// Transcribe only, skipping the video render
    #[arg(long, requires = "write_subtitles", help_heading = "Subtitles")]
    pub transcribe_only: bool,

    /// Whisper model: tiny/base/small/medium/large (+ .en variants), or a ggml path
    #[arg(long, default_value = "base", help_heading = "Subtitles")]
    pub whisper_model: String,

    /// Language as ISO 639-1 (e.g. "en", "ko", "zh"). Auto-detects if unset
    #[arg(long, help_heading = "Subtitles")]
    pub subtitle_lang: Option<String>,

    /// Subtitle font size in pixels, up to 1024 (scale this with --height)
    #[arg(long, default_value_t = 48.0, help_heading = "Subtitles")]
    pub subtitle_font_size: f32,

    /// Subtitle font file; needed for non-Latin scripts (TTF/OTF/TTC path)
    #[arg(long, value_name = "PATH", help_heading = "Subtitles")]
    pub subtitle_font: Option<PathBuf>,

    /// Subtitle font URL
    #[arg(long, value_name = "URL", help_heading = "Subtitles")]
    pub subtitle_font_url: Option<String>,

    /// Installed font family for subtitles
    #[arg(long, value_name = "NAME", help_heading = "Subtitles")]
    pub subtitle_font_family: Option<String>,

    /// Maximum characters per subtitle line (lower for CJK)
    #[arg(long, default_value_t = 42, help_heading = "Subtitles")]
    pub subtitle_max_chars: usize,

    /// Silence (seconds) that splits speech into separate subtitle cues
    #[arg(long, default_value_t = 0.5, help_heading = "Subtitles")]
    pub subtitle_gap: f32,

    /// Short cue minimum duration (seconds); short cues are extended or absorbed
    #[arg(long, default_value_t = 0.8, help_heading = "Subtitles")]
    pub subtitle_min_duration: f32,

    /// Subtitle background opacity (0.0-1.0)
    #[arg(long, default_value_t = 0.55, help_heading = "Subtitles")]
    pub subtitle_background_opacity: f32,

    /// Opacity of not-yet-spoken karaoke text (0.0-1.0)
    #[arg(long, default_value_t = 0.75, help_heading = "Subtitles")]
    pub subtitle_dim_opacity: f32,

    /// Subtitle text color as #RRGGBB
    #[arg(long, default_value = "#FFFFFF", help_heading = "Subtitles")]
    pub subtitle_text_color: String,

    /// Karaoke highlight color as #RRGGBB
    #[arg(long, default_value = "#FFFFFF", help_heading = "Subtitles")]
    pub subtitle_highlight_color: String,

    /// Subtitle outline color as #RRGGBB
    #[arg(long, default_value = "#000000", help_heading = "Subtitles")]
    pub subtitle_outline_color: String,

    /// Subtitle outline width in pixels
    #[arg(long, default_value_t = 2, help_heading = "Subtitles")]
    pub subtitle_outline_width: u32,

    /// Bottom margin as a fraction of video height (0.0-0.5)
    #[arg(long, default_value_t = 0.08, help_heading = "Subtitles")]
    pub subtitle_margin_bottom: f32,

    /// Disable word-by-word karaoke highlighting
    #[arg(long, help_heading = "Subtitles")]
    pub no_subtitle_karaoke: bool,

    // --------------------------------------------------------- Audio analysis
    /// Smoothing factor for audio analysis (0.0-1.0; higher = calmer motion)
    #[arg(long, default_value_t = 0.85, help_heading = "Audio Analysis")]
    pub smoothing: f32,

    // --------------------------------------------------- Discovery and config
    /// List available templates and exit
    #[arg(long, help_heading = "Discovery & Config")]
    pub list_templates: bool,

    /// List available post-processing effects and exit
    #[arg(long, help_heading = "Discovery & Config")]
    pub list_effects: bool,

    /// Config file path (defaults to ./sonica.toml if present)
    #[arg(long, value_name = "PATH", help_heading = "Discovery & Config")]
    pub config: Option<PathBuf>,
}

impl Cli {
    pub fn parameter_overrides(&self) -> Result<HashMap<String, String>> {
        self.params
            .iter()
            .map(|spec| {
                let (key, value) = spec
                    .split_once('=')
                    .filter(|(key, value)| !key.trim().is_empty() && !value.trim().is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!("Invalid --param '{spec}': expected KEY=VALUE")
                    })?;
                Ok((key.trim().to_owned(), value.trim().to_owned()))
            })
            .collect()
    }

    pub fn native_codec(&self) -> bool {
        matches!(
            self.codec.as_str(),
            "h264_avfoundation" | "hevc_avfoundation"
        )
    }

    /// Only an omitted bitrate selects the system default.
    pub fn native_bitrate(&self) -> Result<u64> {
        let Some(rate) = self.bitrate.as_deref() else {
            return Ok(0);
        };
        let (number, scale) = match rate.as_bytes().last() {
            Some(b'k' | b'K') => (&rate[..rate.len() - 1], 1_000.0),
            Some(b'm' | b'M') => (&rate[..rate.len() - 1], 1_000_000.0),
            Some(b'g' | b'G') => (&rate[..rate.len() - 1], 1_000_000_000.0),
            _ => (rate, 1.0),
        };
        let bps = number.parse::<f64>().unwrap_or(f64::NAN) * scale;
        anyhow::ensure!(
            number.bytes().all(|c| c.is_ascii_digit() || c == b'.')
                && (1.0..=f64::from(i32::MAX)).contains(&bps),
            "Invalid AVFoundation --bitrate '{rate}', expected positive bits/s, 2400k or 5M"
        );
        Ok(bps.round() as u64)
    }
}

/// Reject values that would misbehave mid-pipeline instead of producing a
/// silent failure: zero-sized output panics wgpu, zero fps yields zero frames,
/// smoothing of 1.0 freezes the EMA (higher would amplify history), and libx264
/// rejects crf values above 51. Called after the config merge so config-sourced
/// values go through the same checks.
pub fn validate(cli: &Cli) -> Result<()> {
    if let Some(palette) = &cli.palette {
        crate::render::scene::Palette::parse(palette)?;
    }
    if cli.width == 0 || cli.height == 0 {
        anyhow::bail!(
            "--width/--height must be at least 1 pixel, got {}x{}",
            cli.width,
            cli.height
        );
    }
    if cli.width > 8192 || cli.height > 8192 {
        anyhow::bail!(
            "--width/--height larger than 8192 will exhaust GPU and disk buffers, got {}x{}",
            cli.width,
            cli.height
        );
    }
    if cli.fps == 0 {
        anyhow::bail!("--fps must be at least 1, got 0 (this would render zero frames)");
    }
    if cli.fps > 1000 {
        anyhow::bail!(
            "--fps values above 1000 are almost certainly a mistake and will exhaust memory; got {}",
            cli.fps
        );
    }
    if !(0.0..=0.99).contains(&cli.smoothing) {
        anyhow::bail!(
            "--smoothing must be in 0.0..=0.99 (1.0 would freeze all motion), got {}",
            cli.smoothing
        );
    }
    if cli.native_codec() && !cli.transcribe_only {
        anyhow::ensure!(
            cfg!(target_os = "macos"),
            "AVFoundation requires macOS and Metal"
        );
        let backend = cli.backend.as_deref().unwrap_or("auto");
        anyhow::ensure!(
            backend.eq_ignore_ascii_case("metal") || backend.eq_ignore_ascii_case("auto"),
            "AVFoundation requires --backend metal or auto"
        );
        anyhow::ensure!(
            (cli.width | cli.height) & 1 == 0 && cli.pix_fmt == "yuv420p",
            "AVFoundation requires even dimensions and --pix-fmt yuv420p"
        );
        anyhow::ensure!(
            cli.output
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4")),
            "AVFoundation requires an MP4 output file"
        );
        cli.native_bitrate()?;
    }
    if cli.bitrate.is_none() && cli.crf > 51 {
        anyhow::bail!(
            "--crf must be 0-51 (lower is better), got {} -- use --bitrate to cap size by rate instead",
            cli.crf
        );
    }
    if !cli.subtitle_font_size.is_finite()
        || cli.subtitle_font_size <= 0.0
        || cli.subtitle_font_size > 1024.0
    {
        anyhow::bail!(
            "--subtitle-font-size must be finite and within 0 < size <= 1024 pixels, got {}",
            cli.subtitle_font_size
        );
    }
    if cli.subtitle_max_chars == 0 {
        anyhow::bail!("--subtitle-max-chars must be at least 1 character per line");
    }
    for (label, value) in [
        ("--subtitle-gap", cli.subtitle_gap),
        ("--subtitle-min-duration", cli.subtitle_min_duration),
    ] {
        if !(0.0..=10.0).contains(&value) {
            anyhow::bail!("{label} must be within 0.0-10.0 seconds, got {value}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, FromArgMatches};

    fn cli_from(args: &[&str]) -> Cli {
        // try_get_matches_from so a malformed test argument surfaces as a
        // test panic instead of exiting the whole test runner process.
        let matches = Cli::command().try_get_matches_from(args).unwrap();
        Cli::from_arg_matches(&matches).unwrap()
    }

    #[test]
    fn native_bitrates_are_scaled_and_checked() {
        let mut cli = cli_from(&["sonica", "track.wav", "--codec", "hevc_avfoundation"]);
        assert!(cli.native_codec());
        assert_eq!(cli.native_bitrate().unwrap(), 0);
        for (value, bps) in [
            ("500000", 500_000),
            ("2400k", 2_400_000),
            ("4.5M", 4_500_000),
        ] {
            cli.bitrate = Some(value.into());
            assert_eq!(cli.native_bitrate().unwrap(), bps);
        }
        for value in ["", "0", "-1", "2MB", "nan", "9G", "12.3.4k", "가"] {
            cli.bitrate = Some(value.into());
            assert!(cli.native_bitrate().is_err(), "{value}");
        }
    }

    #[test]
    fn native_output_is_explicit_and_platform_checked() {
        let mut cli = cli_from(&["sonica", "track.wav", "--codec", "h264_avfoundation"]);
        assert_eq!(validate(&cli).is_ok(), cfg!(target_os = "macos"));
        cli.width = 321;
        assert!(validate(&cli).is_err());
        cli.width = 320;
        cli.output = "out.webm".into();
        assert!(validate(&cli).is_err());
        cli.output = "out.mp4".into();
        cli.backend = Some("vulkan".into());
        assert!(validate(&cli).is_err());
        cli.backend = None;
        cli.pix_fmt = "yuv444p".into();
        assert!(validate(&cli).is_err());
        cli.codec = "h264_videotoolbox".into();
        assert!(!cli.native_codec());
    }

    #[test]
    fn defaults_pass_validation() {
        validate(&cli_from(&["sonica", "track.wav"])).unwrap();
    }

    #[test]
    fn rejects_zero_dimensions_and_fps() {
        for bad_args in [
            vec!["sonica", "track.wav", "--width", "0"],
            vec!["sonica", "track.wav", "--height", "0"],
            vec!["sonica", "track.wav", "--fps", "0"],
        ] {
            assert!(
                validate(&cli_from(&bad_args)).is_err(),
                "should reject {bad_args:?}"
            );
        }
    }

    #[test]
    fn rejects_frozen_smoothing_and_out_of_range_crf() {
        assert!(validate(&cli_from(&["sonica", "t", "--smoothing", "1.0"])).is_err());
        assert!(validate(&cli_from(&["sonica", "t", "--smoothing=-0.1"])).is_err());
        assert!(validate(&cli_from(&["sonica", "t", "--crf", "60"])).is_err());
        // With --bitrate, crf is ignored and out-of-range values are fine.
        validate(&cli_from(&[
            "sonica",
            "t",
            "--crf",
            "60",
            "--bitrate",
            "5M",
        ]))
        .unwrap();
    }

    #[test]
    fn rejects_zero_subtitle_knobs() {
        assert!(validate(&cli_from(&["sonica", "t", "--subtitle-font-size", "0"])).is_err());
        assert!(validate(&cli_from(&["sonica", "t", "--subtitle-max-chars", "0"])).is_err());
    }

    #[test]
    fn rejects_nonfinite_and_excessive_font_sizes() {
        for value in ["NaN", "inf", "-inf", "1025", "1e20"] {
            let arg = format!("--subtitle-font-size={value}");
            assert!(
                validate(&cli_from(&["sonica", "t", &arg])).is_err(),
                "{value}"
            );
        }
        validate(&cli_from(&["sonica", "t", "--subtitle-font-size", "1024"])).unwrap();
    }

    #[test]
    fn parameter_syntax_is_checked_without_discarding_mistakes() {
        for value in ["bar_count", "", "=2", "bar_count=", " = "] {
            let cli = cli_from(&["sonica", "t", "--param", value]);
            assert!(cli.parameter_overrides().is_err(), "{value:?}");
        }
        let cli = cli_from(&["sonica", "t", "--param", "bar_count=64,mirror=false"]);
        let values = cli.parameter_overrides().unwrap();
        assert_eq!(values["bar_count"], "64");
        assert_eq!(values["mirror"], "false");
    }
}
