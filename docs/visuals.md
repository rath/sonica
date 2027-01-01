# Material visuals and authoring

Sonica offers six material-oriented templates alongside the six classic
visualizers. Each scene has its own default palette. Short audio events and
slower energy changes control different parts of the image.

## Recipes

```sh
# Raise a foreground ridge above the recent spectrum.
sonica audio.wav -t spectral_relief --palette ivory --param contours=24,relief=0.8

# Twist a satin ribbon against a dark background.
sonica audio.wav -t living_membrane --palette dusk --effects glass:0.4

# Give the title its own layout, using the usual font options.
sonica audio.wav -t kinetic_poster --title "FORM IN MOTION" --palette ember

# Pigment remains in the scene after the sound that introduced it.
sonica audio.wav -t ink_flow --seed 23 --param density=1.8

# Shape the studio glass and its color separation.
sonica audio.wav -t refractive_object --param ior=1.6,dispersion=0.5

# Bring the sand closer and increase the grain count.
sonica audio.wav -t granular_sculpture --param sculpture_scale=1.1,grain_density=190

# Apply a consistent palette and paper texture to a classic visualizer.
sonica audio.wav -t waveform_scope --palette lagoon --effects paper
```

Use `--effects none` to override a template's default effect list. An explicit
effect list applies to every slot of `-t all`. Strengths range from 0 to 10.
Zero preserves the input. Effects run in the order listed.

## Template controls

Override one or more parameters using `--param key=value,key=value`. Values
outside the manifest range are clamped. The table shows defaults followed
by the supported range in parentheses.

| Template | Default palette | Parameters |
| --- | --- | --- |
| `spectral_relief` | ivory | `history_seconds=12` (1–40), `relief=0.75` (0–1.5), `contours=32` (8–80) |
| `living_membrane` | dusk | `tension=0.6` (0–1.5), `folds=9` (3–24), `translucency=0.6` (0–1) |
| `kinetic_poster` | ivory | `motion=1` (0–2), `weight=1.2` (0–4 mask pixels) |
| `ink_flow` | ivory | `density=1.5` (0.2–4), `relief=0.5` (0–1.5) |
| `granular_sculpture` | ember | `grain_density=155` (50–260), `sculpture_scale=1` (0.6–1.2), `dispersion=0.55` (0–1) |
| `refractive_object` | lagoon | `ior=1.45` (1.05–1.8), `deformation=0.55` (0–1), `dispersion=0.25` (0–1) |

`contours` and `folds` take integers. In `kinetic_poster`, `weight` sets the
base expansion of the rasterized strokes. Attacks can increase the expansion
up to four mask pixels. A weight of zero keeps the original strokes. With
`motion=0`, the layout and type stay still. Effects and overlays can still
change over time. Choose a font with glyphs for the title via `--font`,
`--font-family` or `--font-url`.

## Color and timing

`--palette` accepts `ivory`, `dusk`, `ember`, `lagoon`, `mono`, or three
comma-separated `#RRGGBB` colors. Their order is background, foreground,
accent. Inputs are sRGB and shader values are linear RGB. The `[visuals]`
configuration table accepts `palette` and `seed`. Command-line values win.

The six templates use two responses to each detected onset. A fast pulse
peaks after 45 ms. A second pulse peaks after 140 ms, so the far edge of
a surface can react after the near edge. Both use the audio timestamp,
even when it falls between video frames. The strongest overlapping pulse
wins in each channel.

Fast bass, mid, high and RMS envelopes come from the analysis window before
bidirectional smoothing. They use a 36 ms attack and a 115 ms release.
An energy floor limits the response to leakage in quiet bands. Sustained
sound advances the motion even between onsets. Once the envelopes and
onset tails settle in silence, motion stops. Spectrum history can continue
to scroll until older audio has left the frame.

The visual timeline derives a 1.5-second bidirectional energy envelope,
integrated motion time, approximate section progress, and cumulative beat
count from existing audio analysis. The clip is divided into roughly equal
sections, targeting 12 seconds per section. Boundaries shift toward energy
changes and onsets. The analysis does not identify verses or choruses.
Template cuts in `-t all` use the same scoring around equal divisions, with a
search radius of at most two seconds or one fifth of a slot, whichever is
shorter. Each slot gets at least one frame. Very short clips use only as many
templates as there are frames, in catalog order.

A fixed seed reproduces the same pattern for the same renderer and inputs.
Pixels and compressed bytes can differ across GPUs or encoders.

## Template resources

Existing custom templates retain their 64-byte `FrameUniforms` layout and
baseline group-0 bindings. Extra resources come from the manifest.

| Binding | Resource | Manifest opt-in |
| --- | --- | --- |
| 0 | `FrameUniforms` uniform | Always |
| 1 | Read-only FFT storage | Always |
| 2 | Read-only waveform storage | Always |
| 3 | Unfilterable R32Float FFT-history texture | `"fft_history": true` |
| 4 | R8Unorm title mask | `"poster_text": true` |
| 5 | 96-byte `SceneUniforms` uniform | `"scene": true` |
| 6 | Linear clamp-to-edge sampler | `"poster_text": true` or `"simulation": "ink"` |
| 7 | Current Rgba16Float pigment state | `"simulation": "ink"` |

The shared `modern.wgsl` contains base declarations, scene declarations,
deterministic noise, composition helpers, and the fullscreen vertex shader.
Set `"scene": true` when importing it with `// #import "modern.wgsl"`.
Imports are single-level. Declare any additional textures and samplers used
by the fragment shader.

```wgsl
struct SceneUniforms {
    background: vec4<f32>, // linear RGB and mixed integer seed
    foreground: vec4<f32>,
    accent: vec4<f32>,
    motion: vec4<f32>, // slow energy, integrated time, section phase, beats
    rhythm: vec4<f32>, // impact, delayed pulse, level-driven time, smooth onset count
    dynamics: vec4<f32>, // fast bass, mid, high and RMS envelopes
};
```

The first 64 bytes retain their original offsets. Existing shaders that
declare only that prefix still work. Use `rhythm.z` to advance a phase
at 1.85 times the fast RMS envelope per second. Use `rhythm.w` for travel
that advances by one unit per onset without an abrupt step. The original
`motion.y` clock maintains a minimum speed in silence.

`"palette": "ivory"` in a manifest supplies a default that `--palette` can
override. Template parameters remain compile-time constants injected from
the manifest before pipeline creation.

FFT-history columns hold bins and rows form a frame-indexed ring. Sample
only rows that have been written and are still retained. The requested
history is bounded by the texture capacity, especially at very high fps.
If the original FFT window was silent, the recorded row stays empty even
when smoothing pulls a nearby sound into the live spectrum.
`spectral_relief` concentrates recent spectra near the foreground. A live
crest rises on impact and a second swell travels through the older rows.

## Persistent state and approximations

`ink_flow` maintains pigment concentration in two floating-point textures,
with semi-Lagrangian advection through an analytic velocity field, diffusion,
injection and decay. The longest grid side is at most 768 pixels. The first
frame seeds a stroke. A pressure pulse pushes pigment outward before the
delayed current draws it back. Updates run at 60 Hz. Each tick interpolates
the audio and motion inputs at its own time between output frames. Frames
above 60 fps can reuse the last pigment state. When both ends of an interval
are at rest, the simulation holds its last texture. A frame discontinuity or
rate change seeds a fresh stroke. The velocity field is prescribed, so the
simulation does not solve the full fluid equations.

`temporal_trails` owns two floating-point history targets per effect
occurrence. At strength 1 the half-life is 0.18 seconds. Positive strength
scales the half-life. Identical effect lists reuse one chain in `-t all`.
Each cut invalidates the previous history, as does a timeline discontinuity.
The poster title is part of the scene. Corner labels and subtitles are drawn
after the chain and stay out of the history.

`granular_sculpture` separates two dunes and sends grains along curved
paths between them. The trajectories are procedural. A dispersion of zero
disables the sprays and edge erosion. `living_membrane` uses a twisting
ribbon with analytic surface gradients. In `refractive_object`, bass opens
a glass ring. Two bounded ray marches find entry and exit surfaces for
refraction through the ring. A procedural studio supplies the lighting,
and multiple internal reflections are approximated. Custom compute shaders
remain unsupported.

`soft_diffusion` extracts highlights and blurs them with two separable passes
at quarter resolution before compositing. The ordinary frame pipeline remains
LDR even though the blur targets use floating-point textures.

## Validation

```sh
cargo test --release --locked -- --include-ignored
cargo test --release --locked --features subtitles -- --include-ignored
cargo clippy --release --locked --all-targets --all-features -- -D warnings
cargo fmt --all -- --check
```

GPU tests cover effect pixels, independent temporal occurrences, resets,
decay, text-mask coverage and fixed-step integration. The CLI tests decode
lossless RGB video to check seed reproducibility and palette overrides.
The thumbnail regression renders three bursts separated by silence at
160×96 and checks changes in spatial contrast as well as brightness.
Review output after MP4 compression as well as raw frames, in portrait and landscape, with quiet
sections, dense audio, and subtitles. Fine texture should not produce
unintentional flicker or overwhelm a foreground title.
