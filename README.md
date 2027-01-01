# Sonica

Sonica turns an audio file into an MP4 with GPU-rendered visuals and the original
soundtrack. Choose a template, tune its palette and effects, and render in
landscape, portrait or square format.

## Template previews

<details>
<summary>Watch all six templates in motion (10 seconds, silent loop)</summary>

<p align="center">
  <img src="docs/previews/motion.webp" width="512" alt="Ridges rise, a satin ribbon twists, lettering contracts, ink swirls, dunes split and a glass ring turns in time with the same recording">
</p>

</details>

Each screenshot shows the same recording at 3.9 seconds. Pass the name below
an image to `-t` to try that template.

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/previews/ink_flow.webp" alt="Marbled ribbons of cobalt and dark ink flowing over ivory paper"><br>
      <code>ink_flow</code>
    </td>
    <td align="center" width="50%">
      <img src="docs/previews/living_membrane.webp" alt="A twisted coral satin ribbon with bright folds on a dark background"><br>
      <code>living_membrane</code>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/previews/spectral_relief.webp" alt="A field of cobalt ridges receding into fine contour lines"><br>
      <code>spectral_relief</code>
    </td>
    <td align="center" width="50%">
      <img src="docs/previews/granular_sculpture.webp" alt="Two rose-colored dunes joined by a narrow ridge and a spray of grains"><br>
      <code>granular_sculpture</code>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/previews/kinetic_poster.webp" alt="Korean and Latin lettering over a vermilion band with three folded marks below"><br>
      <code>kinetic_poster</code>
    </td>
    <td align="center" width="50%">
      <img src="docs/previews/refractive_object.webp" alt="A tilted sea-green glass ring refracting the studio lights"><br>
      <code>refractive_object</code>
    </td>
  </tr>
</table>

<details>
<summary>Render these six looks with your own audio</summary>

Use a Korean font for the poster. The example uses Apple SD Gothic Neo on
macOS. Replace the font path if you use a different system.

```sh
sonica audio.wav -t ink_flow -o ink.mp4
sonica audio.wav -t living_membrane --effects glass:0.4 -o membrane.mp4
sonica audio.wav -t spectral_relief --palette ivory -o relief.mp4
sonica audio.wav -t granular_sculpture --effects print_texture:0.25 -o sand.mp4
sonica audio.wav -t kinetic_poster --palette ember --title "소리의 형태
SONICA" --font /System/Library/Fonts/AppleSDGothicNeo.ttc -o poster.mp4
sonica audio.wav -t refractive_object --effects soft_diffusion:0.35 -o glass.mp4
```

The source videos used `--width 1280 --height 720 --fps 30 --crf 16 --seed 7`.
The line break in the poster title is intentional.

</details>

## Requirements

- Current stable Rust
- ffmpeg (must be in PATH)
- macOS with Metal and Xcode Command Line Tools — tested
- Linux (Vulkan) / Windows (DX12) — should work but untested

## Install

```bash
cargo install --git https://github.com/rath/sonica
```

All templates and shaders are embedded in the binary, so no additional files are needed.

### With subtitle support

```bash
cargo install --git https://github.com/rath/sonica --features subtitles
```

This adds speech-to-text subtitle overlay via [whisper.cpp](https://github.com/ggerganov/whisper.cpp). Whisper models are automatically downloaded on first use. macOS builds enable Whisper's Metal backend automatically; other platforms use the backend provided by their standard build.

### Build from source

```bash
git clone https://github.com/rath/sonica
cd sonica
cargo build --release
# Or with subtitle support:
cargo build --release --features subtitles
```

## Usage

```bash
# Basic — generates output.mp4 using frequency_bars
sonica audio.wav

# Turn recent sound into a contour map
sonica audio.wav -o relief.mp4 -t spectral_relief --palette ivory

# Animate an existing title as part of the image
sonica audio.wav -o poster.mp4 -t kinetic_poster --title "FORM IN MOTION"

# Cycle through all templates, aligning cuts to nearby musical changes
sonica audio.wav -t all

# CRT retro style
sonica audio.wav --effects crt

# Portrait video for Instagram/TikTok (9:16)
sonica audio.wav -t circular_spectrum --width 1080 --height 1920

# Square video for Instagram feed (1:1)
sonica audio.wav -t particle_burst --width 1080 --height 1080

# 4K 60fps high quality
sonica track.flac -t kaleidoscope --width 3840 --height 2160 --fps 60 --crf 12

# macOS with Metal, direct H.264 or HEVC
sonica audio.wav --codec h264_avfoundation --bitrate 8M -o h264.mp4
sonica audio.wav --codec hevc_avfoundation --bitrate 5M -o hevc.mp4

# FFmpeg with VideoToolbox on macOS
sonica audio.wav --codec h264_videotoolbox --pix-fmt nv12 --bitrate 8M

# Korean title with Google Noto Sans KR
sonica audio.wav --title "안녕하세요, SONICA" --font-url "https://raw.githubusercontent.com/notofonts/noto-cjk/main/Sans/SubsetOTF/KR/NotoSansKR-Regular.otf"

# 실제 동작되는 Noto Sans KR TTF/OTF URL 예시
sonica audio.wav --title "안녕하세요" --font-url "https://raw.githubusercontent.com/notofonts/noto-cjk/main/Sans/SubsetOTF/KR/NotoSansKR-Regular.otf"

# 로컬 폰트 파일 경로 예시 (macOS)
sonica audio.wav --title "안녕하세요" --font "/System/Library/Fonts/Supplemental/NotoSansCJK-Regular.ttc"

# 설치된 시스템 폰트를 패밀리명으로 선택
sonica audio.wav --title "안녕하세요" --font-family "BM Dohyeon"

# Speech-to-text subtitles (requires --features subtitles)
sonica audio.wav -o output.mp4 --subtitles

# Subtitles with specific language and model
sonica audio.wav -o output.mp4 --subtitles --whisper-model small --subtitle-lang ko

# Customize subtitle appearance
sonica audio.wav -o output.mp4 --subtitles --subtitle-font-size 64 --subtitle-max-chars 30

# Use a different installed font for subtitles only
sonica audio.wav -o output.mp4 --subtitles --subtitle-font-family "BM Dohyeon"

# High-contrast custom subtitle style without karaoke highlighting
sonica audio.wav -o output.mp4 --subtitles \
  --subtitle-background-opacity 0.7 --subtitle-outline-width 3 \
  --subtitle-text-color "#FFFFFF" --subtitle-highlight-color "#00FFAA" \
  --no-subtitle-karaoke

# Write an editable subtitle draft without rendering video
sonica audio.wav --write-subtitles draft.srt --transcribe-only --subtitle-lang ko

# Render a corrected SRT file
sonica audio.wav -o output.mp4 --subtitle-file corrected.srt

# List the installed templates, effects and presets
sonica --list-templates
sonica --list-effects
```

## Choosing an encoder

The default `libx264` path accepts `--crf` and uses FFmpeg for both audio and
video. Other FFmpeg codec names, including `h264_videotoolbox`, keep using
this path. Sonica overlaps GPU rendering with a bounded FFmpeg writer.

On macOS, `h264_avfoundation` and `hevc_avfoundation` draw directly into the
encoder's shared Metal surfaces. This avoids CPU readback of every video
frame. AVFoundation requests hardware acceleration where available. Use
`--backend auto` or `metal`, even dimensions, MP4 output and the default
`yuv420p`. Set `--bitrate` or let the system select it. These codecs ignore
the config file's CRF and reject an explicit `--crf`.

FFmpeg is still required. For direct Metal output it encodes the source audio
as AAC concurrently, then combines the two compressed tracks without
re-encoding. Allow space for the temporary compressed tracks and final MP4.
Both paths replace the destination only after successful completion. Active video and subtitle destinations must be distinct from source audio, input subtitles, and one another. Subtitle export also uses atomic replacement, so a failed write preserves an existing SRT.

## Templates

The default remains `frequency_bars`. The six templates below work in portrait
and landscape. Short sounds trigger an immediate movement followed by a slower
response. Sustained notes keep the scene moving between attacks. Each template
has its own palette and runs without post-processing by default.

| Template | Visual | Main controls (`--param`) |
| --- | --- | --- |
| `spectral_relief` | Ridges rise on attacks and recede into the recent spectrum | `history_seconds`, `relief`, `contours` |
| `living_membrane` | Waves travel along a twisting satin ribbon | `tension`, `folds`, `translucency` |
| `refractive_object` | A rotating glass ring opens with the bass | `ior`, `deformation`, `dispersion` |
| `granular_sculpture` | Two dunes split, trade sprays of grains and rejoin | `grain_density`, `sculpture_scale`, `dispersion` |
| `kinetic_poster` | Lettering contracts and shifts over a sliding band of color | `motion`, `weight` |
| `ink_flow` | Pigment surges outward and folds back into swirling currents | `density`, `relief` |

Choose `ivory`, `dusk`, `ember`, `lagoon` or `mono` with `--palette`. Custom palettes contain
three sRGB hex colors in background, foreground, accent order. The renderer
converts them to linear RGB. An explicit palette also controls palette-aware
effects on classic templates. `--seed` defaults to 7.

```sh
sonica audio.wav -t spectral_relief --param contours=24,history_seconds=8
sonica audio.wav -t living_membrane --palette dusk --effects glass:0.4
sonica audio.wav -t kinetic_poster --title "FORM IN MOTION" --palette ember
sonica audio.wav -t ink_flow --seed 23 --width 1080 --height 1920
sonica audio.wav -t refractive_object --param ior=1.6,dispersion=0.5
sonica audio.wav -t granular_sculpture --palette "#F3EFE6,#192A3A,#365BD8"
```

The poster uses `--title`, or the input filename without its extension, as its
main text. Existing font options apply. It preserves grapheme clusters and
explicit line breaks, fits the title once, and animates the resulting GPU mask.
The poster replaces the corner title. Use `--param motion=0` for a static layout
or `--param weight=2` for two mask pixels of base stroke expansion. Attacks can
thicken the strokes up to four pixels. Time and subtitles remain separate
overlays. A title that cannot fit produces an error.

See [the visual authoring guide](docs/visuals.md) for shader bindings, effect
recipes, state handling, and the difference between procedural materials and
persistent simulations.

### Classic templates

<table>
  <tr>
    <td align="center" width="33%">
      <img src="docs/previews/frequency_bars.webp" alt="Colored vertical equalizer bars"><br>
      <code>frequency_bars</code>
    </td>
    <td align="center" width="33%">
      <img src="docs/previews/waveform_scope.webp" alt="Glowing waveform across an oscilloscope grid"><br>
      <code>waveform_scope</code>
    </td>
    <td align="center" width="33%">
      <img src="docs/previews/circular_spectrum.webp" alt="Spectrum bars around a multicolored ring"><br>
      <code>circular_spectrum</code>
    </td>
  </tr>
  <tr>
    <td align="center" width="33%">
      <img src="docs/previews/spectrogram.webp" alt="Scrolling purple frequency heatmap"><br>
      <code>spectrogram</code>
    </td>
    <td align="center" width="33%">
      <img src="docs/previews/particle_burst.webp" alt="Spiral of bright particles against a dark field"><br>
      <code>particle_burst</code>
    </td>
    <td align="center" width="33%">
      <img src="docs/previews/kaleidoscope.webp" alt="Radially repeated green and gold facets"><br>
      <code>kaleidoscope</code>
    </td>
  </tr>
</table>

The `spectrogram` template retains FFT history in a scrolling time-frequency
heatmap. The newest frame is at the right edge. `--param scroll_speed=1.0`
shows five seconds. Lower values show a longer window, up to fifty seconds
at 0.1. History uses a bounded GPU
texture (at most 8192 frames), so high frame rates may shorten the visible window.
Spectrum frequency axes use the decoded audio sample rate.

<details>
<summary>Watch the original circular spectrum and particle burst demos</summary>

**Circular spectrum**

https://github.com/user-attachments/assets/f4806740-7ca4-4bef-be9d-2cb1ddf34fef

**Particle burst**

https://github.com/user-attachments/assets/89f9a6b8-d322-4a01-b180-4b04c06015d7

</details>

### Cycling through templates

Use `-t all` to cycle through all templates. Cuts start from equal divisions and move slightly toward nearby energy changes or onsets. Silent inputs keep even divisions. Clips with fewer frames than templates show the first templates in catalog order.

## Effects

Compare the same frame of `-t circular_spectrum` with three presets and
an unprocessed reference. The glass example uses triple strength to make
the refraction easier to see in a still frame.

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/previews/preset-none.webp" alt="Unprocessed circular spectrum with sharp rainbow bars"><br>
      <code>--effects none</code>
    </td>
    <td align="center" width="50%">
      <img src="docs/previews/preset-paper.webp" alt="Cobalt and ivory print on a dark blue background"><br>
      <code>--effects paper</code>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/previews/preset-glass.webp" alt="The same spectrum refracted through a curved surface"><br>
      <code>--effects glass:3</code>
    </td>
    <td align="center" width="50%">
      <img src="docs/previews/preset-echo.webp" alt="Fading traces extending behind the moving spectrum bars"><br>
      <code>--effects echo</code>
    </td>
  </tr>
</table>

Combine individual effects in the order you want them applied.

```bash
# Single effect
sonica audio.wav --effects bloom

# Multiple effects
sonica audio.wav --effects bloom,vignette,chromatic_aberration

# CRT preset (scanlines + chromatic aberration + vignette + film grain + color grading)
sonica audio.wav --effects crt
```

| Effect | What it does |
| --- | --- |
| `palette_map` | Maps luminance to the palette, with the accent in the midtones |
| `soft_refraction` | Bends the image in response to bass and spectral changes |
| `surface_relief` | Lights edges using local brightness differences |
| `temporal_trails` | Blends current and previous frames with a time-based decay |
| `soft_diffusion` | Spreads bright details with a quarter-resolution separable blur |
| `print_texture` | Adds seeded, stationary paper grain and ordered dithering |

The classic effects are `bloom`, `chromatic_aberration`, `vignette`, `film_grain`,
`crt_scanlines` and `color_grading`. Use `--list-effects` to see the full order.

| Preset | Effects in order |
| --- | --- |
| `paper` | `palette_map`, `surface_relief:0.35`, `print_texture:0.35` |
| `glass` | `soft_refraction:0.7`, `soft_diffusion:0.4` |
| `echo` | `temporal_trails`, `soft_diffusion:0.25` |
| `crt` | Scanlines, chromatic aberration, vignette, film grain and color grading |
| `all` | Every effect in registry order |
| `none` | Disable all effects including template defaults |

Each occurrence of `temporal_trails` has independent floating-point history.
History resets at template cuts. The poster title participates in post-processing.
Corner titles, time and subtitles appear afterward and stay out of the trails.

Use `name:strength` to scale an effect or preset from 0.0 to 10.0.

```sh
# Softer film grain, normal bloom
sonica audio.wav --effects "film_grain:0.4,bloom"

# Scale a whole preset
sonica audio.wav -t ink_flow --effects "echo:0.6"

# Use a material palette on a classic visualizer
sonica audio.wav -t waveform_scope --palette lagoon --effects paper
```

When `--effects` is not specified, each template uses its own default effects, including while cycling with `-t all`. An explicit effect list applies to every template. A strength of zero preserves the input pixels.

## Subtitles

Speech-to-text subtitle overlay using local [whisper.cpp](https://github.com/ggerganov/whisper.cpp) inference. Requires building with `--features subtitles`.

```bash
# Auto-detect language, base model (downloaded automatically)
sonica audio.wav --subtitles

# Korean speech with small model for better accuracy
sonica audio.wav --subtitles --whisper-model small --subtitle-lang ko

# Use a local model file
sonica audio.wav --subtitles --whisper-model /path/to/ggml-large-v3-turbo.bin

# Save the generated cues while also rendering them
sonica audio.wav --subtitles --write-subtitles draft.srt

# Transcribe, edit, then render the corrected captions
sonica audio.wav --write-subtitles draft.srt --transcribe-only --subtitle-lang ko
sonica audio.wav --subtitle-file corrected.srt -o output.mp4
```

Available models: `tiny`, `base`, `small`, `medium`, `large` (and `.en` English-only variants for tiny through medium). Models use the platform cache directory: `~/Library/Caches/sonica/models/` on macOS and `~/.cache/sonica/models/` on Linux. Concurrent first runs publish complete model files atomically.

On macOS, subtitle-enabled builds use Metal acceleration for Whisper inference automatically.

Subtitles use a high-contrast semi-transparent background and outline at the bottom center of the video. Font size and line wrapping can be adjusted with `--subtitle-font-size` and `--subtitle-max-chars`. Use `--subtitle-font`, `--subtitle-font-url`, or `--subtitle-font-family` to override the title font for subtitles only. Background and dim-text opacity, text/highlight/outline colors, outline width, bottom margin, and karaoke highlighting are also configurable. Font size must be finite, positive, and at most 1024 pixels.

Long captions wrap at grapheme boundaries and paginate to fit the video height.
Timed captions turn pages with the spoken words; SRT captions distribute their
cue duration across pages by text length. If even one complete glyph line cannot
fit, Sonica stops before encoding and asks for a smaller font, outline or margin.
The requested font size is never silently reduced. Multi-page captions also require at least one video frame per page; if their timing is too short, increase the frame rate or cue duration, or use a smaller font.

## CLI Reference

```
sonica [OPTIONS] [INPUT]

Arguments:
  [INPUT]  Input audio file (WAV, MP3, FLAC, OGG, AAC, WebM/Opus, or any FFmpeg-supported format)

Options:
  -o, --output <PATH>        Output video file [default: output.mp4]
  -t, --template <NAME>      Template name, or "all" to cycle [default: frequency_bars]
  -b, --bitrate <RATE>       Video bitrate (e.g. 2400k, 5M), overrides --crf
      --palette <PALETTE>    Named palette or three comma-separated hex colors
      --seed <N>             Reproducible visual seed [default: 7]
      --width <PX>           Video width [default: 1920]
      --height <PX>          Video height [default: 1080]
      --fps <N>              Frames per second [default: 30]
      --crf <N>              FFmpeg quality, 0-51, lower=better [default: 18]
      --effects <LIST>       Post-processing effects, comma-separated (use "none" to disable)
      --smoothing <F>        Audio smoothing factor, 0.0-1.0 [default: 0.85]
      --title <TEXT>         Corner title or main text for kinetic_poster
      --font <PATH>          Font file for title/time overlay (TTF/OTF)
      --font-url <URL>       Font URL for title/time overlay (TTF/OTF or Google Fonts URL)
      --font-family <NAME>   Installed font family for title/time overlay
      --show-time            Show elapsed time overlay, MM:SS.CC (bottom right)
      --param <KEY=VALUE>    Template parameter overrides, comma-separated
      --config <PATH>        Config file path [default: ./sonica.toml]
      --codec <NAME>         FFmpeg or macOS AVFoundation codec [default: libx264]
      --pix-fmt <FMT>        FFmpeg pixel format [default: yuv420p]
      --list-templates       List available templates and exit
      --list-effects         List effects and presets and exit
      --subtitles            Enable speech-to-text subtitles (requires --features subtitles)
      --subtitle-file <PATH> Render subtitles from an existing SRT file
      --write-subtitles <PATH>  Save generated subtitles as an editable SRT file
      --transcribe-only      Write subtitles without rendering a video
      --whisper-model <M>    Whisper model name or file path [default: base]
      --subtitle-lang <L>    Subtitle language, ISO 639-1 (e.g. "en", "ko"). Auto-detect if omitted
      --subtitle-font-size <PX>  Subtitle font size [default: 48]
      --subtitle-font <PATH> Font file used only for subtitles
      --subtitle-font-url <URL>  Font URL used only for subtitles
      --subtitle-font-family <NAME>  Installed font family used only for subtitles
      --subtitle-max-chars <N>   Max characters per subtitle line [default: 42]
      --subtitle-gap <S>     Silence (seconds) that splits speech into cues [default: 0.5]
      --subtitle-min-duration <S>  Short cue minimum duration (seconds) [default: 0.8]
      --subtitle-background-opacity <N>  Background opacity [default: 0.55]
      --subtitle-dim-opacity <N>  Upcoming karaoke text opacity [default: 0.75]
      --subtitle-text-color <HEX> Subtitle text color [default: #FFFFFF]
      --subtitle-highlight-color <HEX>  Karaoke highlight color [default: #FFFFFF]
      --subtitle-outline-color <HEX>  Outline color [default: #000000]
      --subtitle-outline-width <PX>  Outline width [default: 2]
      --subtitle-margin-bottom <N>  Bottom margin fraction [default: 0.08]
      --no-subtitle-karaoke  Disable word-by-word highlighting
  -h, --help                 Print help
```

## Template Parameters

Each template defines configurable parameters (bar count, colors, etc.) with `--param`:

```bash
# Change bar count and disable mirroring
sonica audio.wav -t frequency_bars --param bar_count=128,mirror=false,gap_ratio=0.1

# Kaleidoscope with 8-fold symmetry
sonica audio.wav -t kaleidoscope --param symmetry=8,zoom=2.0

# More particles
sonica audio.wav -t particle_burst --param particle_count=500
```

Use `--list-templates` to see available templates. Check each template's `manifest.json` for parameter definitions. Parameters must use `KEY=VALUE` syntax.

Custom templates can be selected by an absolute or relative directory path.
Named templates are searched in the current directory's `templates/` first,
then installed/source assets, and finally embedded templates. Each directory
contains `manifest.json` and its fragment shader. Compute shader manifests are
rejected until compute dispatch is supported.

## Configuration File

Sonica loads config from the first file found in this order:

1. `--config <path>` (explicit)
2. `./sonica.toml` (current directory)
3. `~/.config/sonica/config.toml` (global, works on all platforms)
4. Platform-specific config dir (`~/Library/Application Support` on macOS)

CLI flags always take priority over config values. Selecting any one of `--font`, `--font-url`, or `--font-family` replaces the configured title font source as a group; the subtitle font options behave the same way. See `sonica.toml.example` for a full annotated example.

```toml
effects = []  # Use template defaults. Set ["none"] to disable them.

[visuals]
palette = "lagoon"
seed = 23

[output]
width = 1280
height = 720
fps = 60
crf = 15
codec = "libx264"
font = "/path/to/NotoSansKR-Regular.otf"
# Or use font_url instead of font:
# font_url = "https://raw.githubusercontent.com/notofonts/noto-cjk/main/Sans/SubsetOTF/KR/NotoSansKR-Regular.otf"

[audio]
smoothing = 0.9

[subtitle]
whisper_model = "base"
language = "ko"
font_size = 48.0
max_chars_per_line = 42
```

For Korean text, use a font that includes CJK glyphs (for example `NotoSansKR-Regular.otf` from Google Fonts) via `--font`, `--font-url`, or `font` / `font_url` in the config.

## Supported Audio Formats

WAV, MP3, FLAC, OGG/Vorbis, and AAC are decoded directly via [symphonia](https://github.com/pdeljanov/Symphonia). Unsupported codecs and containers, including WebM/Opus, automatically fall back to FFmpeg decoding. Analysis, transcription, and the encoded soundtrack all use the first audio track, even when a container marks another track as the default. Local input paths are normalized before invoking FFmpeg.

## How It Works

1. **Decode** audio to mono PCM samples
2. **Transcribe** speech to timed subtitles via whisper.cpp (optional)
3. **Analyze** in 3 passes:
   - Global stats (peak levels, beat detection, tempo)
   - Per-frame FFT with frequency band extraction (parallelized)
   - Bidirectional smoothing and normalization
4. **Render** each frame with WGSL shaders using the visual timeline, optional FFT history, title mask and pigment simulation
5. **Post-process** with the active effect chain and its optional history
6. **Overlay** title, time and subtitles in one GPU pass using cached glyph masks.
7. **Encode** through pipelined FFmpeg readback or direct Metal surfaces.
   Both paths preserve the final frame when the audio ends between frame boundaries.

## Performance

Apple M2 Max, release build, 8 seconds of 48 kHz test tone, 30 fps,
`frequency_bars` with `--title Sonica --show-time`. Each entry is the median
of three runs including startup and muxing. CPU seconds sum user and system
time across Sonica and its child processes.

| Resolution | Effects | H.264 encoder | Target bitrate | Elapsed | CPU seconds |
|---|---|---|---|---:|---:|
| 1920×1080 | none | FFmpeg VideoToolbox | 8 Mbps | 0.99 s | 1.81 |
| 1920×1080 | none | AVFoundation | 8 Mbps | 1.09 s | 0.74 |
| 3840×2160 | CRT | FFmpeg VideoToolbox | 24 Mbps | 3.03 s | 6.07 |
| 3840×2160 | CRT | AVFoundation | 24 Mbps | 3.10 s | 1.10 |

The direct path used less CPU in these runs. FFmpeg VideoToolbox finished
slightly sooner. Results vary with the GPU, encoder, template and input.

## License

MIT
