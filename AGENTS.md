# AGENTS.md - Sonica Project Guide

## Overview

Sonica is a GPU-accelerated audio visualizer that generates MP4 videos from audio files. It uses Rust + wgpu (Metal backend on macOS) for headless GPU rendering with FFmpeg or direct AVFoundation video encoding. README screenshots live in `docs/previews/`. The original demo videos are hosted via GitHub Issue #1.

## Architecture

```
Audio File → symphonia decode → 3-pass analysis → Vec<SmoothedFrame>
                              → whisper-rs transcribe → Vec<SubtitleCue> (optional, --features subtitles)
                                                        ↓
                              wgpu headless render (WGSL shaders)
                                                        ↓
                              post-process chain (ping-pong textures)
                                                        ↓
                              GPU overlays (title, time, subtitles)
                                                        ↓
                              FFmpeg readback or Metal → AVAssetWriter → MP4
```

### Data Flow Per Frame

1. Upload `FrameUniforms`, `SceneUniforms`, FFT bins, waveform and any active history row.
2. Run any fixed ink substeps, then draw the fullscreen triangle for the current template.
3. Apply the active effect chain with shared scratch textures and independent temporal history.
4. Draw ordered glyphs and subtitle rectangles on the unorm view of the last target.
5. Submit the template, effects, overlays and optional readback in one command buffer.
6. FFmpeg consumes completed mappings in FIFO order. Direct macOS encoding uses
   IOSurface-backed Metal textures, then combines compressed video and AAC.

## Key Source Files

| File | Purpose |
|------|---------|
| `src/main.rs` | CLI parsing, orchestration loop |
| `src/cli.rs` | clap derive struct for all CLI args |
| `src/config.rs` | TOML config schema, loaded from `sonica.toml` or `--config` |
| `src/audio/decode.rs` | symphonia → `Vec<f32>` mono PCM |
| `src/audio/analysis.rs` | 3-pass pipeline: global stats → per-frame FFT (rayon) → bidirectional smoothing |
| `src/audio/features.rs` | `FrameFeatures`, `SmoothedFrame`, `GlobalAnalysis` structs |
| `src/render/gpu.rs` | `GpuContext`: headless wgpu init (Metal/Vulkan/DX12), `--backend` override |
| `src/render/pipeline.rs` | `FrameUniforms` (repr(C) Pod), `RenderPipeline` builder |
| `src/render/frame.rs` | Fullscreen passes, GPU completion polling and staging buffer recycling |
| `src/render/scene.rs` | Palette conversion, visual timeline, template boundaries |
| `src/render/fft_history.rs` | Bounded FFT ring for the spectrogram and spectral relief |
| `src/render/ink.rs`, `src/render/ink.wgsl` | Fixed-step pigment advection and diffusion |
| `src/render/poster.rs` | Fits and rasterizes a title into a reusable mask |
| `src/render/postprocess.rs` | Effect registry, chain, trails and diffusion for 12 built-in effects |
| `src/templates/loader.rs` | Template loading: filesystem first, embedded fallback |
| `src/templates/embedded.rs` | Compile-time embedded templates and shaders via `include_str!` |
| `src/templates/manifest.rs` | `manifest.json` serde schema |
| `src/subtitle/mod.rs` | Subtitle module (behind `subtitles` feature flag) |
| `src/subtitle/transcribe.rs` | whisper-rs transcription, rubato 16kHz resampling |
| `src/subtitle/cue.rs` | Word→phrase grouping by timing/punctuation/char limit |
| `src/subtitle/model.rs` | Whisper model resolution and HuggingFace auto-download |
| `src/subtitle/render.rs` | Subtitle rendering: cue lookup, text wrapping, background box |
| `src/render/overlay.rs` | Instanced text and rectangle pass with a bounded mask atlas |
| `src/encode/mod.rs` | Select the encoder and submit one command buffer per frame |
| `src/encode/ffmpeg.rs` | Bounded stdin writer, concurrent AAC, mux and atomic publication |
| `src/encode/apple.rs` | Import Metal targets and retain frame tokens until GPU completion |
| `src/encode/avwriter.m` | CoreVideo pool, AVAssetWriter and explicit frame timestamps |

## Template System

Each template is a directory under `templates/` containing:
- `manifest.json` — metadata, default effects, parameter definitions
- `main.wgsl` — fragment shader (must export `vs_main` and `fs_main`)

All templates and shared shaders (`shaders/common.wgsl` and `shaders/modern.wgsl`) are embedded in the binary at compile time via `include_str!` in `embedded.rs`. The loader tries the filesystem first (for development), then falls back to embedded data (for `cargo install`).

### Shader Contract

Bindings 0–2 are always present. A manifest can enable additional resources.
- `@group(0) @binding(0)` — `FrameUniforms` (64-byte uniform buffer)
- `@group(0) @binding(1)` — `array<f32>` FFT magnitude bins (storage, read-only)
- `@group(0) @binding(2)` — `array<f32>` waveform samples (storage, read-only)
- With `"fft_history": true` in the manifest, `@group(0) @binding(3)` —
  `texture_2d<f32>` FFT history (R32Float, unfilterable). Columns are FFT bins;
  row `frame % textureDimensions(history).y` is the current frame. Only rows
  at or before the current frame and within the ring capacity are valid.
- `"poster_text": true` supplies a single-channel R8Unorm mask at binding 4 and consumes the title.
- `"scene": true` enables the 96-byte `SceneUniforms` at binding 5. The first 64 bytes hold three linear colors, the seed and the original motion values. Append `rhythm` and `dynamics` as two vec4s for onset timing and fast band levels.
- Poster and ink inputs include a linear clamp-to-edge sampler at binding 6.
- `"simulation": "ink"` supplies the current Rgba16Float pigment state at binding 7.
  The 60 Hz simulation interpolates inputs at each fixed tick and swaps two bounded textures.
  Use the current view even when a frame records zero or several ticks. The first tick seeds a stroke and the simulation holds its state during sustained silence.

See `docs/visuals.md` for recipes, parameter ranges and shader authoring details.

`FrameUniforms` remains 64 bytes. Its final float is now `sample_rate`, the
sample rate of the decoded PCM; map FFT bins using its Nyquist frequency.
The history ring is updated even while another template is active. Empty
FFT windows write zero rows to prevent pre-echo from bidirectional smoothing.

The vertex shader uses a fullscreen triangle trick: `draw(0..3, 0..1)` with no vertex buffer, vertex positions computed from `vertex_index`.

### Available Templates

| Template | Description |
|----------|-------------|
| `frequency_bars` | Classic equalizer bars, log frequency mapping |
| `waveform_scope` | PCM oscilloscope with glow |
| `circular_spectrum` | Radial spectrum, beat-reactive radius |
| `spectrogram` | Scrolling time-frequency heatmap |
| `particle_burst` | Procedural particles driven by beats |
| `kaleidoscope` | Audio-reactive fractal patterns |
| `spectral_relief` | Foreground crests and receding ridges from FFT history |
| `living_membrane` | Twisting ribbon with analytic gradients and traveling waves |
| `refractive_object` | Deforming glass ring with entry and exit refraction |
| `granular_sculpture` | Separating dunes and procedural arcs of grains |
| `kinetic_poster` | Animated type and print layers with input filename fallback |
| `ink_flow` | Persistent pigments with outward pressure and delayed return flow |

## Post-Processing Effects

Each WGSL effect has a separate bind group.

- Binding 0 contains resolution, time, intensity, audio bands, beat data, frame interval, history validity and scene uniforms.
- Bindings 1 and 2 contain the input texture and linear sampler.
- Binding 3 holds temporal history or a blurred highlight texture for passes that need it.

The registry in `src/render/postprocess.rs` defines the CLI catalog. The original
effects are `bloom`, `chromatic_aberration`, `vignette`, `film_grain`, `crt_scanlines`
and `color_grading`. The material effects are `palette_map`, `soft_refraction`,
`surface_relief`, `temporal_trails`, `soft_diffusion` and `print_texture`.
Presets include `paper`, `glass`, `echo`, `crt`, `all` and `none`. Scale individual
effects or presets with `name:strength` between 0 and 10. Zero preserves the input.

Each template uses its manifest defaults unless overridden by the CLI or
configuration file. In `-t all`, identical lists share a chain. Invalidate its
history at each cut. Distinct chains share scratch targets and use a separate
encoder output to avoid input/output aliasing. Temporal occurrences within a
chain keep independent floating-point histories. Overlay labels are drawn last.

## Audio Analysis Pipeline

### Pass 1 — Global Analysis
- Peak RMS, peak amplitude
- Beat detection via spectral flux with adaptive threshold
- Tempo estimation via autocorrelation of beat intervals

### Pass 2 — Per-Frame FFT (parallelized with rayon)
- 2048-point FFT, Hann window, 1024 hop size
- 7 frequency bands (sub_bass through brilliance)
- RMS, spectral centroid, waveform samples (downsampled to 512)

### Pass 3 — Smoothing & Normalization
- Fast bass, mid, high and RMS envelopes from raw levels with 36 ms attack and 115 ms release
- Bidirectional EMA (forward + backward, zero phase delay)
- All values normalized to 0.0–1.0 using global peaks
- Beat intensity: 1.0 on onset → exponential decay
- Beat phase: 0.0–1.0 within current beat interval

During rendering, `Rhythm` evaluates the original onset timestamps. It supplies
45 ms and 140 ms pulse peaks, a level-driven clock and a smooth onset count.

## Subtitle System (Optional Feature)

Enabled via `--features subtitles`. Uses whisper.cpp (via whisper-rs) for local speech-to-text transcription.

### Pipeline
1. Decode audio → mono PCM samples (reused from audio analysis input)
2. Resample to 16kHz if needed (rubato)
3. Whisper transcription → word-level segments with timestamps
4. Group words into subtitle cues by timing gaps (>500ms), punctuation, and max char limit
5. Merge short cues (<800ms) with neighbors
6. In render loop: binary search for active cue at each frame's timestamp
7. Wrap by grapheme and pixel width, paginate to the viewport height, and render on a semi-transparent background centered at the bottom. Validate actual glyph bounds before encoding.

### Model Management
- Known model names: `tiny`, `base`, `small`, `medium`, `large` (and `.en` variants through `medium`)
- Models cached in the platform cache directory (`~/Library/Caches/sonica/models/` on macOS, `~/.cache/sonica/models/` on Linux)
- Auto-downloaded from HuggingFace (`ggerganov/whisper.cpp`) on first use via `hf-hub`
- Can also specify a direct file path to a ggml model

### Key Structs
- `TimedWord { text, start_time, end_time }` — whisper output
- `SubtitleCue { text, start_time, end_time }` — grouped phrase/sentence
- `SubtitleRenderer` — owns cues + TextOverlay, renders per-frame
- `WhisperTranscriber` — wraps WhisperContext, handles resampling + transcription

## Build & Run

```bash
# Install from git (templates are embedded in the binary)
cargo install --git https://github.com/rath/sonica

# With subtitle support
cargo install --git https://github.com/rath/sonica --features subtitles

# Or build from source
cargo build --release
cargo build --release --features subtitles

./target/release/sonica audio.wav -o output.mp4
./target/release/sonica audio.wav -t circular_spectrum --effects crt --width 1920 --height 1080
./target/release/sonica audio.wav -o output.mp4 --subtitles --whisper-model base
```

Requires `ffmpeg` in PATH.

## Performance Notes

Keep GPU work pipelined. Avoid per-frame blocking device waits. Use short
non-blocking polls and consume completions in submission order. Two copies
can be pending in the FFmpeg path. Aligned frames transfer a third staging
buffer to the writer, and padded frames use two reusable packed vectors.
Smoothing retains the original and output FFT histories plus one backward
state; waveform buffers are moved into the output. Beat lookup advances a
monotonic cursor. The Metal path queues up to three frames. Hold the CoreVideo references
through GPU completion even on early errors.

Run the full pipeline tests with a GPU, FFmpeg and ffprobe available.

```bash
cargo test --release --locked -- --include-ignored
cargo test --release --locked --features subtitles -- --include-ignored
```

## Not Yet Implemented

- Compute shader dispatch is not implemented. Templates declaring a `compute` shader are rejected with a clear error before GPU pipeline creation.

## Conventions

- Edition 2021 (not 2024, for dependency compatibility)
- wgpu v30 (Metal backend confirmed working)
- All GPU structs use `#[repr(C)]` + `bytemuck::Pod` for safe buffer writes
- Templates can be self-contained or use a single-level shared import such as `// #import "modern.wgsl"`.
- Post-processing effect shaders are embedded as string literals in `postprocess.rs`
- Subtitle support is behind a Cargo feature flag (`subtitles`) to keep the default binary lean

