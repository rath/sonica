mod audio;
mod cli;
mod config;
mod encode;
mod files;
mod render;
#[cfg(feature = "subtitles")]
mod subtitle;
mod templates;

use anyhow::{Context, Result};
use clap::parser::ValueSource;
use clap::{ArgMatches, CommandFactory, FromArgMatches};
use indicatif::{ProgressBar, ProgressStyle};

use audio::features::SmoothedFrame;
use cli::Cli;
use encode::Encoder;
use render::fft_history::FftHistory;
use render::frame::{self, TEXTURE_FORMAT};
use render::gpu::GpuContext;
use render::ink::InkSimulation;
use render::overlay::{OverlayBatch, OverlayRenderer};
use render::pipeline::{FrameUniforms, RenderPipeline, TemplateInputs};
use render::poster::PosterText;
use render::postprocess::PostProcessChain;
use render::scene::{Palette, Rhythm, SceneUniforms, VisualTimeline};
use render::text::{load_font_from_url, TextOverlay};
use templates::loader;

/// True when the user passed the flag on the command line, so a config file
/// must not override it.
fn from_command_line(matches: &ArgMatches, key: &str) -> bool {
    matches.value_source(key) == Some(ValueSource::CommandLine)
}

/// Template name paired with its manifest description, falling back to an empty
/// description when a manifest is unreadable (mirrors `--list-templates`).
fn template_catalog() -> Vec<(String, String)> {
    loader::list_templates()
        .unwrap_or_default()
        .into_iter()
        .map(|name| {
            let description = loader::load_template(&name)
                .map(|t| t.manifest.description)
                .unwrap_or_default();
            (name, description)
        })
        .collect()
}

/// Built at runtime rather than hardcoded, so `--help` also shows any custom
/// templates found on the filesystem and can never drift from what loads.
fn template_long_help() -> String {
    let mut help = String::from(
        "Visual template -- the picture itself, not a post-processing effect.\n\n\
         Available templates:\n",
    );
    for (name, description) in template_catalog() {
        help.push_str(&format!("  {name:<20} {description}\n"));
    }
    help.push_str("\nCustom templates in ./templates/<name>/ are picked up automatically.");
    help
}

/// Generated from the effect registry in `postprocess`, so a new shader shows
/// up here as soon as it is registered.
fn effects_long_help() -> String {
    let mut help = String::from(
        "Post-processing applied on top of the template, comma-separated and\n\
         run in the order given. Omit to use the template's own defaults.\n\n\
         Available effects:\n",
    );
    for (name, description) in render::postprocess::EFFECTS {
        help.push_str(&format!("  {name:<22} {description}\n"));
    }
    help.push_str("\nPresets:\n");
    for (name, expansion) in render::postprocess::EFFECT_PRESETS {
        help.push_str(&format!("  {name:<22} {expansion}\n"));
    }
    help.push_str("\nExample: --effects bloom,vignette");
    help
}

fn apply_config(cli: &mut Cli, matches: &ArgMatches, cfg: config::Config) {
    if !from_command_line(matches, "palette") {
        cli.palette = cfg.visuals.palette;
    }
    if !from_command_line(matches, "seed") {
        if let Some(seed) = cfg.visuals.seed {
            cli.seed = seed;
        }
    }
    // Config values apply only to flags the user did not pass explicitly;
    // comparing against hardcoded defaults would override an explicit
    // `--width 1920` whenever the config sets 1280.
    if !from_command_line(matches, "width") {
        cli.width = cfg.output.width;
    }
    if !from_command_line(matches, "height") {
        cli.height = cfg.output.height;
    }
    if !from_command_line(matches, "fps") {
        cli.fps = cfg.output.fps;
    }
    if !from_command_line(matches, "codec") {
        cli.codec = cfg.output.codec;
    }
    if !from_command_line(matches, "crf") && !cli.native_codec() {
        cli.crf = cfg.output.crf;
    }
    if !from_command_line(matches, "smoothing") {
        cli.smoothing = cfg.audio.smoothing;
    }
    if !from_command_line(matches, "effects") && !cfg.effects.is_empty() {
        cli.effects = cfg.effects;
    }
    if !["font", "font_url", "font_family"]
        .iter()
        .any(|key| from_command_line(matches, key))
    {
        cli.font = cfg.output.font;
        cli.font_url = cfg.output.font_url;
        cli.font_family = cfg.output.font_family;
    }
    if !from_command_line(matches, "whisper_model") {
        cli.whisper_model = cfg.subtitle.whisper_model;
    }
    if !from_command_line(matches, "subtitle_lang") {
        cli.subtitle_lang = cfg.subtitle.language;
    }
    if !from_command_line(matches, "subtitle_font_size") {
        cli.subtitle_font_size = cfg.subtitle.font_size;
    }
    if !from_command_line(matches, "subtitle_max_chars") {
        cli.subtitle_max_chars = cfg.subtitle.max_chars_per_line;
    }
    if !from_command_line(matches, "subtitle_gap") {
        cli.subtitle_gap = cfg.subtitle.gap;
    }
    if !from_command_line(matches, "subtitle_min_duration") {
        cli.subtitle_min_duration = cfg.subtitle.min_duration;
    }
    if !["subtitle_font", "subtitle_font_url", "subtitle_font_family"]
        .iter()
        .any(|key| from_command_line(matches, key))
    {
        cli.subtitle_font = cfg.subtitle.font;
        cli.subtitle_font_url = cfg.subtitle.font_url;
        cli.subtitle_font_family = cfg.subtitle.font_family;
    }
    if !from_command_line(matches, "subtitle_background_opacity") {
        cli.subtitle_background_opacity = cfg.subtitle.background_opacity;
    }
    if !from_command_line(matches, "subtitle_dim_opacity") {
        cli.subtitle_dim_opacity = cfg.subtitle.dim_opacity;
    }
    if !from_command_line(matches, "subtitle_text_color") {
        cli.subtitle_text_color = cfg.subtitle.text_color;
    }
    if !from_command_line(matches, "subtitle_highlight_color") {
        cli.subtitle_highlight_color = cfg.subtitle.highlight_color;
    }
    if !from_command_line(matches, "subtitle_outline_color") {
        cli.subtitle_outline_color = cfg.subtitle.outline_color;
    }
    if !from_command_line(matches, "subtitle_outline_width") {
        cli.subtitle_outline_width = cfg.subtitle.outline_width;
    }
    if !from_command_line(matches, "subtitle_margin_bottom") {
        cli.subtitle_margin_bottom = cfg.subtitle.margin_bottom;
    }
    if !from_command_line(matches, "no_subtitle_karaoke") && !cfg.subtitle.karaoke {
        cli.no_subtitle_karaoke = true;
    }
}

/// An explicit CLI/config effect list applies to every template. Otherwise
/// each template retains its own defaults, including when cycling through all.
fn resolved_effects<'a>(requested: &'a [String], defaults: &'a [String]) -> &'a [String] {
    if requested.is_empty() {
        defaults
    } else {
        requested
    }
}

struct TemplateSlot {
    pipeline: RenderPipeline,
    bind_groups: Vec<wgpu::BindGroup>,
    simulation: Option<InkSimulation>,
    chain_index: usize,
    name: String,
    end_frame: usize,
    palette: Palette,
    poster_text: bool,
    scene: bool,
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    // Attach the runtime-generated value lists before parsing so `--help`
    // documents the templates and effects this binary actually supports.
    let command = Cli::command()
        .mut_arg("template", |arg| arg.long_help(template_long_help()))
        .mut_arg("effects", |arg| arg.long_help(effects_long_help()));
    let matches = command.get_matches();
    let mut cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => err.exit(),
    };

    // Load config: explicit --config path, or auto-detect sonica.toml / global config
    let config_path = cli.config.clone().or_else(|| {
        let local = std::path::PathBuf::from("sonica.toml");
        if local.exists() {
            return Some(local);
        }
        if let Some(home) = dirs::home_dir() {
            let xdg = home.join(".config").join("sonica").join("config.toml");
            if xdg.exists() {
                return Some(xdg);
            }
        }
        if let Some(config_dir) = dirs::config_dir() {
            let platform = config_dir.join("sonica").join("config.toml");
            if platform.exists() {
                return Some(platform);
            }
        }
        None
    });

    if let Some(ref path) = config_path {
        let cfg = config::load_config(path).map_err(|err| {
            anyhow::anyhow!("Failed to load config from {}: {err:#}", path.display())
        })?;
        log::info!("Loaded config from {}", path.display());

        apply_config(&mut cli, &matches, cfg);
    }

    // List templates mode. Prints the name you pass to -t, not the manifest's
    // display name, which is not a valid value for the flag.
    if cli.list_templates {
        println!("Available templates (pass with -t/--template):");
        for (name, description) in template_catalog() {
            println!("  {name:<20} {description}");
        }
        return Ok(());
    }

    // List effects mode
    if cli.list_effects {
        println!("Available effects (pass with --effects, comma-separated):");
        for (name, description) in render::postprocess::EFFECTS {
            println!("  {name:<22} {description}");
        }
        println!("\nPresets:");
        for (name, expansion) in render::postprocess::EFFECT_PRESETS {
            println!("  {name:<22} {expansion}");
        }
        return Ok(());
    }

    // Validate once, after the merge, so config-sourced values get the same
    // checks as CLI-passed ones.
    cli::validate(&cli)?;
    if cli.native_codec() && !cli.transcribe_only && from_command_line(&matches, "crf") {
        anyhow::bail!("AVFoundation does not support --crf. Use --bitrate or the system default.");
    }

    // Fail on unknown effect names now rather than warning mid-render and
    // producing a video that is silently missing the effect.
    render::postprocess::validate_effects(&cli.effects)?;
    let param_overrides = cli.parameter_overrides()?;

    let input = cli.input.as_ref().context("Input audio file is required")?;
    if !input.exists() {
        anyhow::bail!("Input file not found: {}", input.display());
    }

    if cli.subtitle_file.is_some()
        && (cli.subtitles || cli.write_subtitles.is_some() || cli.transcribe_only)
    {
        anyhow::bail!(
            "--subtitle-file cannot be combined with --subtitles, --write-subtitles, or --transcribe-only"
        );
    }

    files::validate_outputs(
        input,
        (!cli.transcribe_only).then_some(cli.output.as_path()),
        cli.write_subtitles.as_deref(),
        cli.subtitle_file.as_deref(),
    )?;

    let title_font_sources = [
        cli.font.is_some(),
        cli.font_url.is_some(),
        cli.font_family.is_some(),
    ];
    if title_font_sources
        .into_iter()
        .filter(|selected| *selected)
        .count()
        > 1
    {
        anyhow::bail!("Use only one of --font, --font-url, or --font-family");
    }

    let subtitle_font_sources = [
        cli.subtitle_font.is_some(),
        cli.subtitle_font_url.is_some(),
        cli.subtitle_font_family.is_some(),
    ];
    if subtitle_font_sources
        .into_iter()
        .filter(|selected| *selected)
        .count()
        > 1
    {
        anyhow::bail!(
            "Use only one of --subtitle-font, --subtitle-font-url, or --subtitle-font-family"
        );
    }

    log::info!("sonica - GPU-accelerated audio visualizer");
    log::info!("Input: {}", input.display());
    log::info!("Output: {}", cli.output.display());
    log::info!("Template: {}", cli.template);
    log::info!("Resolution: {}x{} @ {}fps", cli.width, cli.height, cli.fps);

    // 1. Decode audio
    log::info!("Decoding audio...");
    let audio_data = audio::decode::decode_audio(input)?;

    // 1b. Transcribe audio (if subtitles enabled)
    #[cfg(feature = "subtitles")]
    let subtitle_cues = if let Some(ref subtitle_path) = cli.subtitle_file {
        let cues = subtitle::srt::read_srt(subtitle_path)?;
        log::info!(
            "Loaded {} subtitle cues from {}",
            cues.len(),
            subtitle_path.display()
        );
        Some(cues)
    } else if cli.subtitles || cli.write_subtitles.is_some() {
        log::info!("Transcribing audio for subtitles...");
        let model_path = subtitle::model::resolve_model_path(&cli.whisper_model)?;
        let transcriber = subtitle::transcribe::WhisperTranscriber::new(
            &model_path,
            cli.subtitle_lang.as_deref(),
        )?;
        let words = transcriber.transcribe(&audio_data.samples, audio_data.sample_rate)?;
        log::info!("Whisper returned {} word segments:", words.len());
        for (i, w) in words.iter().enumerate() {
            log::info!(
                "  [{:3}] {:.2}s - {:.2}s  {:?}",
                i,
                w.start_time,
                w.end_time,
                w.text
            );
        }
        let cue_timing = subtitle::cue::CueTiming {
            break_gap: cli.subtitle_gap,
            min_duration: cli.subtitle_min_duration,
        };
        let cues = subtitle::cue::group_words(
            words,
            cli.subtitle_max_chars,
            cue_timing,
            audio_data.samples.len() as f32 / audio_data.sample_rate as f32,
        );
        log::info!("Grouped into {} subtitle cues:", cues.len());
        for (i, c) in cues.iter().enumerate() {
            log::info!(
                "  [{:3}] {:.2}s - {:.2}s  {:?}",
                i,
                c.start_time,
                c.end_time,
                c.text
            );
        }
        if let Some(ref subtitle_path) = cli.write_subtitles {
            subtitle::srt::write_srt(subtitle_path, &cues)?;
            log::info!("Wrote subtitles to {}", subtitle_path.display());
            // Two previously missing output names can alias on a case- or
            // Unicode-insensitive filesystem. Recheck once the SRT exists,
            // before the video encoder can replace it.
            files::validate_outputs(
                input,
                (!cli.transcribe_only).then_some(cli.output.as_path()),
                cli.write_subtitles.as_deref(),
                None,
            )?;
        }
        if cli.transcribe_only {
            log::info!("Transcription complete; skipping video render");
            return Ok(());
        }
        Some(cues)
    } else {
        None
    };

    #[cfg(not(feature = "subtitles"))]
    if cli.subtitles
        || cli.subtitle_file.is_some()
        || cli.write_subtitles.is_some()
        || cli.transcribe_only
    {
        anyhow::bail!(
            "Subtitle support requires the 'subtitles' feature. \
             Rebuild with: cargo build --features subtitles"
        );
    }

    // 2. Analyze audio (3-pass pipeline)
    log::info!("Analyzing audio...");
    let (global, frames) = audio::analysis::analyze(&audio_data, cli.fps, cli.smoothing)?;

    let sample_rate = audio_data.sample_rate;
    drop(audio_data);
    let total_frames = frames.len();
    let timeline = VisualTimeline::new(&frames, cli.fps);
    anyhow::ensure!(total_frames > 0, "Audio produced no video frames");
    log::info!(
        "Total frames: {}, Duration: {:.1}s",
        total_frames,
        global.duration
    );

    // 3. Resolve template names
    let template_names: Vec<String> = if cli.template == "all" {
        loader::list_templates()?
    } else {
        vec![cli.template.clone()]
    };

    if template_names.is_empty() {
        anyhow::bail!("No templates found");
    }

    let num_templates = template_names.len().min(total_frames);
    let templates = template_names
        .iter()
        .take(num_templates)
        .map(|name| loader::load_template(name))
        .collect::<Result<Vec<_>>>()?;
    // Each slot runs once. Reuse identical chains, including their full-size
    // temporal targets, and invalidate the history at every cut.
    let mut effect_lists = Vec::new();
    let mut chain_indices = Vec::with_capacity(num_templates);
    for template in &templates {
        let effects = resolved_effects(&cli.effects, &template.manifest.default_effects);
        let index = match effect_lists.iter().position(|list| *list == effects) {
            Some(index) => index,
            None => {
                render::postprocess::validate_effects(effects)?;
                effect_lists.push(effects);
                effect_lists.len() - 1
            }
        };
        chain_indices.push(index);
    }

    // 4. Initialize GPU
    log::info!("Initializing GPU...");
    let gpu = GpuContext::new(cli.backend.as_deref())?;
    let output_format = if cli.native_codec() {
        encode::NATIVE_FORMAT
    } else {
        TEXTURE_FORMAT
    };
    // Chains of different lengths share scratch targets but require a
    // separate final output to avoid reading and writing the same surface.
    let uses_effects = effect_lists
        .iter()
        .map(|effects| render::postprocess::has_effects(effects))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .any(|enabled| enabled);
    let shared_targets = (effect_lists.len() > 1 && uses_effects).then(|| {
        [
            frame::target(&gpu.device, cli.width, cli.height),
            frame::target(&gpu.device, cli.width, cli.height),
        ]
    });
    let mut chains = effect_lists
        .iter()
        .map(|effects| {
            if let Some(targets) = &shared_targets {
                PostProcessChain::new_with_targets(&gpu.device, effects, output_format, targets)
            } else {
                PostProcessChain::new(&gpu.device, cli.width, cli.height, effects, output_format)
            }
        })
        .collect::<Result<Vec<_>>>()?;

    // 5. Create shared GPU buffers
    let uniform_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("uniform_buffer"),
        size: std::mem::size_of::<FrameUniforms>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let scene_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene_uniforms"),
        size: std::mem::size_of::<SceneUniforms>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let num_fft_bins = frames[0].fft_bins.len();
    let fft_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("fft_buffer"),
        size: (num_fft_bins * std::mem::size_of::<f32>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let num_waveform = frames[0].waveform.len();
    let waveform_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("waveform_buffer"),
        size: (num_waveform * std::mem::size_of::<f32>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let fft_history = templates
        .iter()
        .any(|template| template.manifest.fft_history)
        .then(|| FftHistory::new(&gpu.device, num_fft_bins as u32, cli.fps))
        .transpose()?;

    let font_bytes = if let Some(ref font_url) = cli.font_url {
        match load_font_from_url(font_url) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::warn!("Failed to load font from URL: {}", err);
                None
            }
        }
    } else {
        None
    };

    // Build per-template pipelines and bind groups, assigning frame ranges.
    let boundaries = timeline.boundaries(num_templates, cli.fps);
    let mut slots: Vec<TemplateSlot> = Vec::with_capacity(num_templates);

    for (i, tmpl) in templates.iter().enumerate() {
        let chain_index = chain_indices[i];
        let shader_src =
            loader::inject_params(&tmpl.fragment_shader, &tmpl.manifest, &param_overrides)?;
        let inputs = TemplateInputs {
            fft_history: tmpl.manifest.fft_history,
            scene: tmpl.manifest.scene,
            poster_text: tmpl.manifest.poster_text,
            simulation: tmpl.manifest.simulation.is_some(),
        };
        let pipeline = RenderPipeline::new(
            &gpu.device,
            &shader_src,
            chains[chain_index].template_format(),
            inputs,
        )?;
        let poster = if tmpl.manifest.poster_text {
            let fallback = input.file_stem().unwrap_or_default().to_string_lossy();
            Some(PosterText::new(
                &gpu.device,
                &gpu.queue,
                cli.title.as_deref().unwrap_or(&fallback),
                cli.font.as_deref(),
                font_bytes.as_deref(),
                cli.font_family.as_deref(),
                cli.width,
                cli.height,
            )?)
        } else {
            None
        };
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: fft_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: waveform_buffer.as_entire_binding(),
            },
        ];
        if tmpl.manifest.fft_history {
            entries.push(wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(
                    fft_history.as_ref().context("Missing FFT history")?.view(),
                ),
            });
        }
        if tmpl.manifest.scene {
            entries.push(wgpu::BindGroupEntry {
                binding: 5,
                resource: scene_buffer.as_entire_binding(),
            });
        }
        if let Some(poster) = &poster {
            entries.push(wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(poster.view()),
            });
        }
        let sampler = (inputs.simulation || inputs.poster_text).then(|| {
            gpu.device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("template_linear"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        });
        if let Some(sampler) = &sampler {
            entries.push(wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::Sampler(sampler),
            });
        }
        let simulation = tmpl
            .manifest
            .simulation
            .map(|kind| match kind {
                templates::manifest::SimulationKind::Ink => {
                    InkSimulation::new(&gpu.device, cli.width, cli.height)
                }
            })
            .transpose()?;
        let make_group = |state: Option<&wgpu::TextureView>| {
            let mut entries = entries.clone();
            if let Some(view) = state {
                entries.push(wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(view),
                });
            }
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("main_bind_group"),
                layout: &pipeline.bind_group_layout,
                entries: &entries,
            })
        };
        let bind_groups = if let Some(simulation) = &simulation {
            simulation
                .views()
                .iter()
                .map(|view| make_group(Some(view)))
                .collect()
        } else {
            vec![make_group(None)]
        };
        log::info!(
            "Template {} effects: {:?}",
            tmpl.manifest.display_name,
            effect_lists[chain_index]
        );

        let start_frame = boundaries[i];
        let end_frame = boundaries[i + 1];
        let palette = Palette::parse(
            cli.palette
                .as_deref()
                .or(tmpl.manifest.palette.as_deref())
                .unwrap_or("ivory"),
        )?;

        log::info!(
            "Template [{}]: {} (frames {}-{})",
            i,
            tmpl.manifest.display_name,
            start_frame,
            end_frame - 1
        );

        slots.push(TemplateSlot {
            pipeline,
            bind_groups,
            simulation,
            chain_index,
            name: tmpl.manifest.display_name.clone(),
            end_frame,
            palette,
            poster_text: tmpl.manifest.poster_text,
            scene: tmpl.manifest.scene,
        });
    }

    // 8. Text overlay
    #[cfg(feature = "subtitles")]
    let subtitle_font_bytes = if let Some(ref font_url) = cli.subtitle_font_url {
        match load_font_from_url(font_url) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::warn!("Failed to load subtitle font from URL: {}", err);
                None
            }
        }
    } else {
        None
    };

    let text_overlay = if cli.title.is_some() || cli.show_time {
        let shorter = cli.width.min(cli.height) as f32;
        let font_size = (shorter * 0.046).max(24.0);
        Some(TextOverlay::new(
            font_size,
            cli.font.as_deref(),
            font_bytes.as_deref(),
            cli.font_family.as_deref(),
        ))
    } else {
        None
    };

    // 8b. Subtitle renderer
    #[cfg(feature = "subtitles")]
    let subtitle_renderer = subtitle_cues
        .map(|cues| -> Result<_> {
            let has_subtitle_font = cli.subtitle_font.is_some()
                || cli.subtitle_font_url.is_some()
                || cli.subtitle_font_family.is_some();
            let font_path = if has_subtitle_font {
                cli.subtitle_font.as_deref()
            } else {
                cli.font.as_deref()
            };
            let font_data = if has_subtitle_font {
                subtitle_font_bytes.as_deref()
            } else {
                font_bytes.as_deref()
            };
            let font_family = if has_subtitle_font {
                cli.subtitle_font_family.as_deref()
            } else {
                cli.font_family.as_deref()
            };
            let sub_overlay =
                TextOverlay::new(cli.subtitle_font_size, font_path, font_data, font_family);
            let style = subtitle::render::SubtitleStyle::from_options(
                cli.subtitle_background_opacity,
                cli.subtitle_dim_opacity,
                &cli.subtitle_text_color,
                &cli.subtitle_highlight_color,
                &cli.subtitle_outline_color,
                cli.subtitle_outline_width,
                cli.subtitle_margin_bottom,
                !cli.no_subtitle_karaoke,
            )?;
            let renderer = subtitle::render::SubtitleRenderer::new(
                cues,
                sub_overlay,
                cli.subtitle_max_chars,
                style,
            );
            renderer.validate_viewport(cli.width, cli.height, cli.fps, total_frames)?;
            Ok(renderer)
        })
        .transpose()?;

    // 9. Render loop
    let pb = ProgressBar::new(total_frames as u64);
    pb.set_style(
        ProgressStyle::default_bar()
            .template("[{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} frames ({eta} remaining)")
            .unwrap()
            .progress_chars("=>-"),
    );

    let mut current_slot_idx = 0;

    let labels = FrameLabels {
        title: cli.title.as_deref(),
        show_time: cli.show_time,
        overlay: text_overlay.as_ref(),
        #[cfg(feature = "subtitles")]
        subtitle: subtitle_renderer.as_ref(),
        width: cli.width,
        height: cli.height,
    };

    let mut batch = OverlayBatch::default();
    let mut overlay_pass = labels
        .enabled()
        .then(|| OverlayRenderer::new(&gpu.device, output_format.remove_srgb_suffix()))
        .transpose()?;
    let reusable_output = if chains.len() == 1 {
        chains[0].reusable_output()
    } else {
        None
    };
    let mut encoder = Encoder::new(&gpu, &cli, input, reusable_output)?;

    let mut rhythm = Rhythm::new(&global.beat_times, cli.fps);
    for (frame_idx, mut frame) in frames.into_iter().enumerate() {
        // Advance to the correct template slot
        while current_slot_idx + 1 < slots.len() && frame_idx >= slots[current_slot_idx].end_frame {
            current_slot_idx += 1;
            chains[slots[current_slot_idx].chain_index].reset_history();
            log::info!("Switching to template: {}", slots[current_slot_idx].name);
        }
        let slot = &mut slots[current_slot_idx];
        let postprocess = &mut chains[slot.chain_index];

        // Update uniforms
        let uniforms = build_uniforms(
            &frame,
            frame_idx as u32,
            cli.width,
            cli.height,
            cli.fps,
            global.duration,
            sample_rate,
        );
        gpu.queue
            .write_buffer(&uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
        let mut scene = slot.palette.uniforms(cli.seed, timeline.motion(frame_idx));
        scene.dynamics = frame.dynamics;
        scene.rhythm = rhythm.sample(frame.time, frame.dynamics[3]);
        gpu.queue
            .write_buffer(&scene_buffer, 0, bytemuck::bytes_of(&scene));
        gpu.queue
            .write_buffer(&fft_buffer, 0, bytemuck::cast_slice(&frame.fft_bins));
        gpu.queue
            .write_buffer(&waveform_buffer, 0, bytemuck::cast_slice(&frame.waveform));

        if let Some(history) = &fft_history {
            // The live FFT above retains bidirectional smoothing. Do not
            // record its pre-echo in silent rows of the history texture.
            // write_buffer has already copied the live bins into staging.
            if frame.silent_spectrum {
                frame.fft_bins.fill(0.0);
            }
            history.write(&gpu.queue, frame_idx as u32, &frame.fft_bins)?;
        }

        encoder.render(&gpu, |commands, output, overlay| {
            if let Some(simulation) = &mut slot.simulation {
                simulation.advance(commands, &gpu.queue, &uniforms, &scene);
            }
            let state_index = slot.simulation.as_ref().map_or(0, InkSimulation::current);
            frame::draw_fullscreen(
                commands,
                "template",
                postprocess.template_target(output),
                &slot.pipeline.pipeline,
                &slot.bind_groups[state_index],
            );
            postprocess.run_with_scene(commands, &gpu.queue, &uniforms, &scene, output);
            if let Some(pass) = &mut overlay_pass {
                let color = if slot.scene {
                    slot.palette.text_color()
                } else {
                    [255, 255, 255, 220]
                };
                labels.compose(&mut batch, frame.time, !slot.poster_text, color);
                pass.draw(&gpu.device, &gpu.queue, commands, overlay, &mut batch)?;
            }
            Ok(())
        })?;
        pb.inc(1);
    }

    pb.finish_with_message("Rendering complete");

    // 10. Finish encoding
    log::info!("Finishing encoding...");
    encoder.finish(&gpu, total_frames)?;

    log::info!("Done! Output: {}", cli.output.display());
    Ok(())
}

/// Queue text and subtitles against the current frame's audio timestamp.
struct FrameLabels<'a> {
    title: Option<&'a str>,
    show_time: bool,
    overlay: Option<&'a TextOverlay>,
    #[cfg(feature = "subtitles")]
    subtitle: Option<&'a subtitle::render::SubtitleRenderer>,
    width: u32,
    height: u32,
}

impl FrameLabels<'_> {
    fn enabled(&self) -> bool {
        #[cfg(feature = "subtitles")]
        if self.subtitle.is_some() {
            return true;
        }
        self.overlay.is_some()
    }

    fn compose(&self, batch: &mut OverlayBatch, time: f32, show_title: bool, color: [u8; 4]) {
        // Text overlay compositing
        if let Some(overlay) = self.overlay {
            let shorter = self.width.min(self.height) as f32;
            let margin = (shorter * 0.07) as u32;

            if let Some(title) = self.title.filter(|_| show_title) {
                let tw = overlay.measure_width(title);
                let tx = self.width.saturating_sub(margin).saturating_sub(tw);
                let ty = margin;
                overlay.composite(batch, self.width, self.height, title, tx, ty, color);
            }

            if self.show_time {
                let total_secs = time as u64;
                let centis = ((time - total_secs as f32) * 100.0) as u64;
                let time_str = if total_secs >= 3600 {
                    format!(
                        "{:02}:{:02}:{:02}.{:02}",
                        total_secs / 3600,
                        (total_secs % 3600) / 60,
                        total_secs % 60,
                        centis
                    )
                } else {
                    format!(
                        "{:02}:{:02}.{:02}",
                        total_secs / 60,
                        total_secs % 60,
                        centis
                    )
                };
                let tw = overlay.measure_width(&time_str);
                let tx = self.width.saturating_sub(margin).saturating_sub(tw);
                let ty = self
                    .height
                    .saturating_sub(margin)
                    .saturating_sub(overlay.line_height());
                overlay.composite(batch, self.width, self.height, &time_str, tx, ty, color);
            }
        }

        // Subtitle overlay
        #[cfg(feature = "subtitles")]
        if let Some(sub) = self.subtitle {
            sub.render_frame(batch, self.width, self.height, time);
        }
    }
}

fn build_uniforms(
    frame: &SmoothedFrame,
    frame_idx: u32,
    width: u32,
    height: u32,
    fps: u32,
    duration: f32,
    sample_rate: u32,
) -> FrameUniforms {
    FrameUniforms {
        resolution: [width as f32, height as f32],
        time: frame.time,
        frame: frame_idx,
        fps: fps as f32,
        duration,
        rms: frame.rms,
        spectral_centroid: frame.spectral_centroid,
        spectral_flux: frame.spectral_flux,
        beat_intensity: frame.beat_intensity,
        beat_phase: frame.beat_phase,
        is_beat: if frame.is_beat { 1.0 } else { 0.0 },
        bass: frame.bass,
        mid: frame.mid,
        high: frame.high,
        sample_rate: sample_rate as f32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(args: &[&str], config: &str) -> Cli {
        let matches = Cli::command().try_get_matches_from(args).unwrap();
        let mut cli = Cli::from_arg_matches(&matches).unwrap();
        apply_config(&mut cli, &matches, toml::from_str(config).unwrap());
        cli
    }

    #[test]
    fn palette_and_seed_follow_explicit_cli_precedence() {
        let config = "[visuals]\npalette='ivory'\nseed=42\n";
        let cli = configured(
            &["sonica", "audio.wav", "--palette", "dusk", "--seed", "0"],
            config,
        );
        assert_eq!(cli.palette.as_deref(), Some("dusk"));
        assert_eq!(cli.seed, 0);
        let cli = configured(&["sonica", "audio.wav"], config);
        assert_eq!(cli.palette.as_deref(), Some("ivory"));
        assert_eq!(cli.seed, 42);
    }

    #[test]
    fn explicit_font_source_replaces_the_configured_source_group() {
        let config = "[output]\nfont_family = 'Configured title'\n[subtitle]\nfont_url = 'https://example.test/font.otf'\n";
        let cli = configured(
            &[
                "sonica",
                "audio.wav",
                "--font",
                "chosen.ttf",
                "--subtitle-font-family",
                "Chosen caption",
            ],
            config,
        );
        assert_eq!(
            cli.font.as_deref(),
            Some(std::path::Path::new("chosen.ttf"))
        );
        assert!(cli.font_url.is_none());
        assert!(cli.font_family.is_none());
        assert_eq!(cli.subtitle_font_family.as_deref(), Some("Chosen caption"));
        assert!(cli.subtitle_font.is_none());
        assert!(cli.subtitle_font_url.is_none());

        let cli = configured(&["sonica", "audio.wav"], config);
        assert_eq!(cli.font_family.as_deref(), Some("Configured title"));
        assert_eq!(
            cli.subtitle_font_url.as_deref(),
            Some("https://example.test/font.otf")
        );
    }

    #[test]
    fn explicit_default_values_still_override_configuration() {
        let cli = configured(
            &[
                "sonica",
                "audio.wav",
                "--width",
                "1920",
                "--smoothing",
                "0.85",
            ],
            "[output]\nwidth=640\nheight=480\n[audio]\nsmoothing=0.5\n",
        );
        assert_eq!(cli.width, 1920);
        assert_eq!(cli.height, 480);
        assert_eq!(cli.smoothing, 0.85);
    }
}
