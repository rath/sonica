use super::cue::{character_count, SubtitleCue};
use super::transcribe::TimedWord;
use crate::render::{overlay::OverlayBatch, text::TextOverlay};
use anyhow::{Context, Result};
use std::{cell::RefCell, collections::HashMap};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug)]
pub struct SubtitleStyle {
    background_color: [u8; 4],
    text_color: [u8; 4],
    dim_color: [u8; 4],
    highlight_color: [u8; 4],
    outline_color: [u8; 4],
    outline_width: u32,
    margin_bottom: f32,
    karaoke: bool,
}

impl SubtitleStyle {
    #[allow(clippy::too_many_arguments)]
    pub fn from_options(
        background_opacity: f32,
        dim_opacity: f32,
        text_color: &str,
        highlight_color: &str,
        outline_color: &str,
        outline_width: u32,
        margin_bottom: f32,
        karaoke: bool,
    ) -> Result<Self> {
        validate_fraction("subtitle background opacity", background_opacity, 1.0)?;
        validate_fraction("subtitle dim opacity", dim_opacity, 1.0)?;
        validate_fraction("subtitle bottom margin", margin_bottom, 0.5)?;

        let text_color = parse_rgb(text_color).context("Invalid subtitle text color")?;
        Ok(Self {
            background_color: with_alpha([0, 0, 0], background_opacity),
            text_color: with_alpha(text_color, 1.0),
            dim_color: with_alpha(text_color, dim_opacity),
            highlight_color: with_alpha(
                parse_rgb(highlight_color).context("Invalid subtitle highlight color")?,
                1.0,
            ),
            outline_color: with_alpha(
                parse_rgb(outline_color).context("Invalid subtitle outline color")?,
                1.0,
            ),
            outline_width,
            margin_bottom,
            karaoke,
        })
    }
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self::from_options(0.55, 0.75, "#FFFFFF", "#FFFFFF", "#000000", 2, 0.08, true)
            .expect("default subtitle style is valid")
    }
}

pub struct SubtitleRenderer {
    cues: Vec<SubtitleCue>,
    overlay: TextOverlay,
    max_chars_per_line: usize,
    style: SubtitleStyle,
    /// Wrapping depends on the viewport width as well as the font and the
    /// character limit. Reuse each layout while its cue and width are unchanged.
    layouts: RefCell<HashMap<(usize, u32), CachedCueLayout>>,
    /// Running maximum of cue end times, so "no cue is active" resolves with
    /// a single binary search instead of scanning backwards over every cue
    /// that started earlier.
    max_end_prefix: Vec<f32>,
}

impl SubtitleRenderer {
    pub fn new(
        cues: Vec<SubtitleCue>,
        overlay: TextOverlay,
        max_chars_per_line: usize,
        style: SubtitleStyle,
    ) -> Self {
        // Cues must be sorted by start_time for the binary searches below
        // (generation sorts; a user SRT is re-sorted by read_srt).
        let mut cues = cues;
        cues.sort_by(|a, b| a.start_time.total_cmp(&b.start_time));

        let mut current_max = f32::MIN;
        let max_end_prefix = cues
            .iter()
            .map(|cue| {
                current_max = current_max.max(cue.end_time);
                current_max
            })
            .collect();

        Self {
            cues,
            overlay,
            max_chars_per_line,
            style,
            layouts: RefCell::new(HashMap::new()),
            max_end_prefix,
        }
    }
}

/// One laid-out subtitle line: joined text plus cached geometry.
struct CachedLine {
    text: String,
    width: u32,
    /// Karaoke-only: the words in reading order.
    words: Vec<TimedWord>,
    /// Karaoke-only: x offset of each word within the line.
    word_x: Vec<f32>,
    /// Karaoke-only: measured width of each word.
    word_w: Vec<f32>,
}

/// Layout of one cue at a particular viewport width.
struct CachedCueLayout {
    lines: Vec<CachedLine>,
    bg_w: u32,
    bg_h: u32,
}

impl SubtitleRenderer {
    /// Queue the active subtitle cue at the given time.
    ///
    /// Uses karaoke-style rendering when per-word timing exists and the style
    /// enables it; otherwise plain rendering.
    pub fn render_frame(&self, batch: &mut OverlayBatch, width: u32, height: u32, time: f32) {
        let Some(cue_idx) = self.find_active_cue_index(time) else {
            return;
        };

        let karaoke = !self.cues[cue_idx].words.is_empty() && self.style.karaoke;

        let layout = self.layout_for(cue_idx, width);

        if karaoke {
            self.render_karaoke(batch, width, height, &layout, time);
        } else {
            self.render_plain(batch, width, height, &layout);
        }
    }

    /// Lazily build and memoize the layout for a cue (first time it shows).
    fn layout_for(&self, cue_idx: usize, width: u32) -> std::cell::Ref<'_, CachedCueLayout> {
        {
            let mut layouts = self.layouts.borrow_mut();
            layouts
                .entry((cue_idx, width))
                .or_insert_with(|| self.build_layout(cue_idx, width));
        }
        std::cell::Ref::map(self.layouts.borrow(), |map| {
            map.get(&(cue_idx, width)).expect("layout inserted above")
        })
    }

    fn build_layout(&self, cue_idx: usize, viewport_width: u32) -> CachedCueLayout {
        let cue = &self.cues[cue_idx];
        let font_size = self.overlay.font_size() as u32;
        let line_spacing = (font_size as f32 * 0.2) as u32;
        let pad_x = (font_size as f32 * 0.6) as u32;
        let pad_top = (font_size as f32 * 0.3) as u32;
        let pad_bottom = (font_size as f32 * 0.55) as u32;
        let max_width = viewport_width.saturating_sub(pad_x * 2).max(1);

        // Karaoke path: split the timed words into lines; otherwise wrap the
        // plain text. Both produce joined lines with cached widths.
        let use_words = !cue.words.is_empty() && self.style.karaoke;

        let mut lines: Vec<CachedLine> = Vec::new();
        if use_words {
            for line_words in self.split_words_into_lines(cue, max_width) {
                let text = line_words
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");

                // Keep the exact pen advances of the complete line. The bright
                // layer draws this same line and only changes its clip boundary.
                let mut word_x = Vec::with_capacity(line_words.len());
                let mut word_w = Vec::with_capacity(line_words.len());
                let mut cursor = 0.0f32;
                for (index, word) in line_words.iter().enumerate() {
                    if index > 0 {
                        cursor = self.overlay.advance_x(" ", cursor);
                    }
                    word_x.push(cursor);
                    let end = self.overlay.advance_x(&word.text, cursor);
                    word_w.push(end - cursor);
                    cursor = end;
                }

                lines.push(CachedLine {
                    width: self.overlay.measure_width(&text),
                    text,
                    words: line_words,
                    word_x,
                    word_w,
                });
            }
        } else {
            for text in wrap_text(&cue.text, self.max_chars_per_line, |text| {
                self.overlay.measure_width(text) <= max_width
            }) {
                let width = self.overlay.measure_width(&text);
                lines.push(CachedLine {
                    text,
                    width,
                    words: Vec::new(),
                    word_x: Vec::new(),
                    word_w: Vec::new(),
                });
            }
        }

        let total_text_height =
            lines.len() as u32 * font_size + lines.len().saturating_sub(1) as u32 * line_spacing;
        let max_line_width = lines.iter().map(|line| line.width).max().unwrap_or(0);

        CachedCueLayout {
            bg_w: (max_line_width + pad_x * 2).min(viewport_width),
            bg_h: total_text_height + pad_top + pad_bottom,
            lines,
        }
    }

    /// Karaoke-style rendering: dim base layer + bright overlay for spoken words.
    fn render_karaoke(
        &self,
        batch: &mut OverlayBatch,
        width: u32,
        height: u32,
        layout: &CachedCueLayout,
        time: f32,
    ) {
        let font_size = self.overlay.font_size() as u32;
        let line_spacing = (font_size as f32 * 0.2) as u32;

        let pad_top = (font_size as f32 * 0.3) as u32;
        let pad_bottom = (font_size as f32 * 0.55) as u32;

        let margin_bottom = (height as f32 * self.style.margin_bottom) as u32;
        let bg_y = height.saturating_sub(margin_bottom + layout.bg_h);
        let bg_x = if layout.bg_w < width {
            (width - layout.bg_w) / 2
        } else {
            0
        };

        batch.push(
            [width, height],
            [bg_x as i32, bg_y as i32],
            [layout.bg_w, layout.bg_h],
            self.style.background_color,
            None,
        );
        let text_y = bg_y + pad_top;

        for (i, line) in layout.lines.iter().enumerate() {
            let line_y = text_y + i as u32 * (font_size + line_spacing);
            let line_x = if line.width < width {
                (width - line.width) / 2
            } else {
                0
            };

            // Pass 1: Draw entire line in dim color
            self.overlay.composite_outlined(
                batch,
                width,
                height,
                &line.text,
                line_x,
                line_y,
                self.style.dim_color,
                self.style.outline_color,
                self.style.outline_width,
            );

            // Pass 2: Overdraw spoken portion in bright color
            self.render_karaoke_highlight(
                batch,
                width,
                height,
                line,
                line_x,
                line_y,
                time,
                self.style.highlight_color,
            );
        }
        let _ = pad_bottom; // bottom padding lives inside layout.bg_h
    }

    /// Render the bright highlight over spoken words in a single line,
    /// driven by the line's cached word positions.
    #[allow(clippy::too_many_arguments)]
    fn render_karaoke_highlight(
        &self,
        batch: &mut OverlayBatch,
        width: u32,
        height: u32,
        line: &CachedLine,
        line_x: u32,
        y: u32,
        time: f32,
        bright_color: [u8; 4],
    ) {
        let Some(end) = line.highlight_end(time) else {
            return;
        };
        let max_x = if end.is_finite() {
            line_x.saturating_add(end.round() as u32)
        } else {
            width
        };
        self.overlay.composite_clipped(
            batch,
            width,
            height,
            &line.text,
            line_x,
            y,
            bright_color,
            max_x,
        );
    }

    /// Split timed words at grapheme boundaries when a word itself exceeds a
    /// line. Split fragments divide the original time span proportionally.
    fn split_words_into_lines(&self, cue: &SubtitleCue, max_width: u32) -> Vec<Vec<TimedWord>> {
        wrap_words(&cue.words, self.max_chars_per_line, |text| {
            self.overlay.measure_width(text) <= max_width
        })
    }

    /// Plain subtitle rendering (no karaoke), used as fallback when words are empty.
    fn render_plain(
        &self,
        batch: &mut OverlayBatch,
        width: u32,
        height: u32,
        layout: &CachedCueLayout,
    ) {
        let font_size = self.overlay.font_size() as u32;
        let line_spacing = (font_size as f32 * 0.2) as u32;
        let pad_top = (font_size as f32 * 0.3) as u32;

        let margin_bottom = (height as f32 * self.style.margin_bottom) as u32;
        let bg_y = height.saturating_sub(margin_bottom + layout.bg_h);
        let bg_x = if layout.bg_w < width {
            (width - layout.bg_w) / 2
        } else {
            0
        };

        batch.push(
            [width, height],
            [bg_x as i32, bg_y as i32],
            [layout.bg_w, layout.bg_h],
            self.style.background_color,
            None,
        );
        let text_y = bg_y + pad_top;

        for (i, line) in layout.lines.iter().enumerate() {
            let x = if line.width < width {
                (width - line.width) / 2
            } else {
                0
            };
            let y = text_y + i as u32 * (font_size + line_spacing);
            self.overlay.composite_outlined(
                batch,
                width,
                height,
                &line.text,
                x,
                y,
                self.style.text_color,
                self.style.outline_color,
                self.style.outline_width,
            );
        }
    }

    /// Index of the latest cue that is active at `time`.
    fn find_active_cue_index(&self, time: f32) -> Option<usize> {
        let idx = self.cues.partition_point(|c| c.start_time <= time);

        if idx == 0 {
            return None;
        }

        // The max of end times over the prefix is monotonically non-decreasing,
        // so one comparison decides whether ANY earlier-started cue could still
        // be running; without it, a gap in speech would walk the whole history.
        if self.max_end_prefix[idx - 1] < time {
            return None;
        }

        // Overlapping user SRT cues can outlive cues that start later; walk
        // back to the latest one that ends at/after `time`. For standard
        // non-overlapping files this is exactly one step.
        let mut i = idx - 1;
        while self.cues[i].end_time < time {
            i -= 1;
        }
        Some(i)
    }

    /// Reference to the active cue at the given time (tests use this to
    /// exercise the lookup rules directly; the loop uses
    /// [[SubtitleRenderer::render_frame]]).
    #[cfg(test)]
    fn find_active_cue(&self, time: f32) -> Option<&SubtitleCue> {
        self.find_active_cue_index(time).map(|idx| &self.cues[idx])
    }
}

fn validate_fraction(name: &str, value: f32, maximum: f32) -> Result<()> {
    if value.is_finite() && (0.0..=maximum).contains(&value) {
        Ok(())
    } else {
        anyhow::bail!("{name} must be between 0.0 and {maximum}")
    }
}

fn parse_rgb(value: &str) -> Result<[u8; 3]> {
    let value = value.strip_prefix('#').unwrap_or(value);
    if value.len() != 6 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        anyhow::bail!("expected #RRGGBB, got '{value}'");
    }

    Ok([
        u8::from_str_radix(&value[0..2], 16)?,
        u8::from_str_radix(&value[2..4], 16)?,
        u8::from_str_radix(&value[4..6], 16)?,
    ])
}

fn with_alpha(color: [u8; 3], opacity: f32) -> [u8; 4] {
    [
        color[0],
        color[1],
        color[2],
        (opacity * 255.0).round() as u8,
    ]
}

impl CachedLine {
    /// Horizontal frontier of the spoken text. Infinity means the entire line
    /// is spoken, including glyphs that overhang the final pen advance.
    fn highlight_end(&self, time: f32) -> Option<f32> {
        let mut end = None;
        for (index, word) in self.words.iter().enumerate() {
            if time < word.start_time {
                return end;
            }
            if time < word.end_time {
                let duration = word.end_time - word.start_time;
                let progress = ((time - word.start_time) / duration).clamp(0.0, 1.0);
                return Some(self.word_x[index] + self.word_w[index] * progress);
            }
            end = Some(self.word_x.get(index + 1).copied().unwrap_or(f32::INFINITY));
        }
        end
    }
}

/// Wrap at word boundaries first, then at grapheme boundaries for a word that
/// cannot fit alone. A single oversized grapheme is never broken into scalars.
fn wrap_words(
    words: &[TimedWord],
    max_chars: usize,
    fits_width: impl Fn(&str) -> bool,
) -> Vec<Vec<TimedWord>> {
    let fits = |text: &str| character_count(text) <= max_chars && fits_width(text);
    let mut lines = Vec::new();
    let mut line = Vec::new();
    let mut line_text = String::new();
    for word in words {
        let graphemes: Vec<_> = word.text.graphemes(true).collect();
        let mut start = 0;
        while start < graphemes.len() {
            let mut end = start + 1;
            let mut fragment = graphemes[start].to_string();
            while end < graphemes.len() {
                let candidate = format!("{fragment}{}", graphemes[end]);
                if !fits(&candidate) {
                    break;
                }
                fragment = candidate;
                end += 1;
            }
            let candidate = if line_text.is_empty() {
                fragment.clone()
            } else {
                format!("{line_text} {fragment}")
            };
            if !line.is_empty() && !fits(&candidate) {
                lines.push(std::mem::take(&mut line));
                line_text.clear();
            }
            if !line_text.is_empty() {
                line_text.push(' ');
            }
            line_text.push_str(&fragment);
            let duration = (word.end_time - word.start_time).max(0.0);
            let count = graphemes.len() as f32;
            line.push(TimedWord {
                text: fragment,
                start_time: word.start_time + duration * start as f32 / count,
                end_time: if end == graphemes.len() {
                    word.end_time
                } else {
                    word.start_time + duration * end as f32 / count
                },
            });
            start = end;
            if start < graphemes.len() {
                lines.push(std::mem::take(&mut line));
                line_text.clear();
            }
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn wrap_text(text: &str, max_chars: usize, fits_width: impl Fn(&str) -> bool) -> Vec<String> {
    let words: Vec<_> = text
        .split_whitespace()
        .map(|text| TimedWord {
            text: text.to_string(),
            start_time: 0.0,
            end_time: 0.0,
        })
        .collect();
    wrap_words(&words, max_chars, fits_width)
        .into_iter()
        .map(|words| {
            words
                .into_iter()
                .map(|word| word.text)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subtitle::transcribe::TimedWord;

    #[test]
    fn parses_custom_subtitle_style() {
        let style =
            SubtitleStyle::from_options(0.6, 0.8, "#F0F0F0", "00FFAA", "#101010", 3, 0.12, false)
                .unwrap();

        assert_eq!(style.background_color, [0, 0, 0, 153]);
        assert_eq!(style.text_color, [240, 240, 240, 255]);
        assert_eq!(style.dim_color, [240, 240, 240, 204]);
        assert_eq!(style.highlight_color, [0, 255, 170, 255]);
        assert_eq!(style.outline_width, 3);
        assert!(!style.karaoke);
    }

    #[test]
    fn rejects_invalid_subtitle_style_values() {
        assert!(SubtitleStyle::from_options(
            1.1, 0.75, "#FFFFFF", "#FFFFFF", "#000000", 2, 0.08, true,
        )
        .is_err());
        assert!(parse_rgb("#FFFF").is_err());
        assert!(validate_fraction("margin", 0.6, 0.5).is_err());
    }

    #[test]
    fn wrap_short_text() {
        let lines = wrap_text("Hello world", 42, |_| true);
        assert_eq!(lines, vec!["Hello world"]);
    }

    #[test]
    fn wrap_long_text() {
        let lines = wrap_text(
            "This is a somewhat longer sentence that should wrap",
            20,
            |_| true,
        );
        assert!(lines.len() >= 2);
        for line in &lines {
            assert!(line.len() <= 25);
        }
    }

    #[test]
    fn wrap_korean_text_by_grapheme_count() {
        let lines = wrap_text("암세포는 미토콘드리아가 손상되었기 때문에", 13, |_| true);

        assert_eq!(lines, vec!["암세포는 미토콘드리아가", "손상되었기 때문에"]);
    }

    #[test]
    fn wraps_unspaced_text_without_splitting_graphemes() {
        for text in [
            "你好世界今天晴朗",
            "日本語字幕の折返し",
            "e\u{301}e\u{301}e\u{301}e\u{301}",
        ] {
            let lines = wrap_text(text, 3, |_| true);
            assert_eq!(lines.concat(), text);
            assert!(lines.iter().all(|line| character_count(line) <= 3));
        }
    }

    #[test]
    fn splits_timed_tokens_without_losing_text_or_timing() {
        let words = vec![tw("你好世界今天晴朗", 1.0, 5.0), tw("hello", 6.0, 7.0)];
        let lines = wrap_words(&words, 3, |_| true);
        let fragments: Vec<_> = lines.iter().flatten().collect();
        assert!(lines.iter().all(|line| {
            character_count(
                &line
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            ) <= 3
        }));
        assert_eq!(
            fragments
                .iter()
                .map(|word| word.text.as_str())
                .collect::<String>(),
            "你好世界今天晴朗hello"
        );
        assert_eq!((fragments[0].start_time, fragments[0].end_time), (1.0, 2.5));
        assert_eq!((fragments[1].start_time, fragments[1].end_time), (2.5, 4.0));
        assert_eq!((fragments[2].start_time, fragments[2].end_time), (4.0, 5.0));
        assert_eq!(fragments.last().unwrap().end_time, 7.0);
    }

    #[test]
    fn wrapping_respects_pixel_width_and_caches_each_viewport() {
        let text = "WWWWWWWWWWWW";
        let overlay = TextOverlay::new(
            24.0,
            None,
            Some(include_bytes!("../../assets/LiberationMono-Regular.ttf")),
            None,
        );
        let renderer = SubtitleRenderer::new(
            vec![make_cue(text, 0.0, 5.0, vec![])],
            overlay,
            100,
            SubtitleStyle::default(),
        );
        let wide = renderer.layout_for(0, 320);
        assert_eq!(wide.lines.len(), 1);
        drop(wide);
        let narrow = renderer.layout_for(0, 96);
        assert!(narrow.lines.len() > 1);
        assert!(narrow.lines.iter().all(|line| line.width <= 68));
        assert_eq!(
            narrow
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<String>(),
            text
        );
        drop(narrow);
        assert_eq!(renderer.layouts.borrow().len(), 2);
    }

    #[test]
    fn karaoke_frontier_uses_unrounded_prefix_advances() {
        let text = "one two three four five six";
        let words: Vec<_> = text
            .split_whitespace()
            .enumerate()
            .map(|(index, text)| tw(text, index as f32, index as f32 + 1.0))
            .collect();
        let renderer = SubtitleRenderer::new(
            vec![make_cue(text, 0.0, 10.0, words)],
            TextOverlay::new(
                48.0,
                None,
                Some(include_bytes!("../../assets/LiberationMono-Regular.ttf")),
                None,
            ),
            100,
            SubtitleStyle::default(),
        );
        let layout = renderer.layout_for(0, 1920);
        let line = &layout.lines[0];
        let mut prefix = String::new();
        for (index, word) in line.words.iter().enumerate() {
            if index > 0 {
                prefix.push(' ');
            }
            let start = renderer.overlay.advance_x(&prefix, 0.0);
            assert_eq!(line.word_x[index], start);
            prefix.push_str(&word.text);
            let end = renderer.overlay.advance_x(&prefix, 0.0);
            assert_eq!(
                line.highlight_end(index as f32 + 0.5),
                Some(start + (end - start) * 0.5)
            );
        }
        assert_eq!(line.highlight_end(-0.1), None);
        assert_eq!(line.highlight_end(7.0), Some(f32::INFINITY));
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn gpu_karaoke_glyphs_match_the_plain_line_exactly() -> Result<()> {
        let gpu = crate::render::gpu::GpuContext::new(None)?;
        let text = "one two three four five six";
        let words: Vec<_> = text
            .split_whitespace()
            .enumerate()
            .map(|(index, text)| tw(text, index as f32, index as f32 + 1.0))
            .collect();
        let cue = make_cue(text, 0.0, 10.0, words);
        let mut images = Vec::new();
        for karaoke in [false, true] {
            let style = SubtitleStyle::from_options(
                0.0, 0.0, "#FFFFFF", "#FFFFFF", "#000000", 0, 0.08, karaoke,
            )?;
            let renderer = SubtitleRenderer::new(
                vec![cue.clone()],
                TextOverlay::new(
                    24.0,
                    None,
                    Some(include_bytes!("../../assets/LiberationMono-Regular.ttf")),
                    None,
                ),
                100,
                style,
            );
            let mut batch = OverlayBatch::default();
            renderer.render_frame(&mut batch, 640, 128, 7.0);
            images.push(crate::render::text::render_test_batch(
                &gpu.device,
                &gpu.queue,
                &mut batch,
                640,
                128,
            )?);
        }
        assert!(images[0].chunks_exact(4).any(|pixel| pixel[0] != 0));
        assert_eq!(images[0], images[1]);
        Ok(())
    }

    fn make_cue(text: &str, start: f32, end: f32, words: Vec<TimedWord>) -> SubtitleCue {
        SubtitleCue {
            text: text.to_string(),
            start_time: start,
            end_time: end,
            words,
        }
    }

    fn tw(text: &str, start: f32, end: f32) -> TimedWord {
        TimedWord {
            text: text.to_string(),
            start_time: start,
            end_time: end,
        }
    }

    #[test]
    fn find_active_cue_basic() {
        let cues = vec![
            make_cue("Hello", 1.0, 3.0, vec![tw("Hello", 1.0, 3.0)]),
            make_cue("World", 4.0, 6.0, vec![tw("World", 4.0, 6.0)]),
        ];

        let overlay = TextOverlay::new(24.0, None, None, None);
        let renderer = SubtitleRenderer::new(cues, overlay, 42, SubtitleStyle::default());

        assert!(renderer.find_active_cue(0.5).is_none());
        assert_eq!(renderer.find_active_cue(2.0).unwrap().text, "Hello");
        assert!(renderer.find_active_cue(3.5).is_none());
        assert_eq!(renderer.find_active_cue(5.0).unwrap().text, "World");
        assert!(renderer.find_active_cue(7.0).is_none());
    }

    #[test]
    fn split_words_into_lines_respects_max_chars() {
        let cue = make_cue(
            "Hello world this is test",
            0.0,
            5.0,
            vec![
                tw("Hello", 0.0, 1.0),
                tw("world", 1.0, 2.0),
                tw("this", 2.0, 3.0),
                tw("is", 3.0, 3.5),
                tw("test", 3.5, 5.0),
            ],
        );

        let overlay = TextOverlay::new(24.0, None, None, None);
        let renderer = SubtitleRenderer::new(vec![], overlay, 12, SubtitleStyle::default());

        let lines = renderer.split_words_into_lines(&cue, u32::MAX);
        assert!(lines.len() >= 2);
        for line in &lines {
            let text: String = line
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(character_count(&text) <= 14); // slight slack for word boundaries
        }
    }

    #[test]
    fn split_korean_words_respects_max_characters() {
        let cue = make_cue(
            "암세포는 미토콘드리아가 손상되었기 때문에",
            0.0,
            4.0,
            vec![
                tw("암세포는", 0.0, 1.0),
                tw("미토콘드리아가", 1.0, 2.0),
                tw("손상되었기", 2.0, 3.0),
                tw("때문에", 3.0, 4.0),
            ],
        );
        let overlay = TextOverlay::new(24.0, None, None, None);
        let renderer = SubtitleRenderer::new(vec![], overlay, 13, SubtitleStyle::default());

        let lines = renderer.split_words_into_lines(&cue, u32::MAX);

        assert_eq!(lines.len(), 2);
        for line in lines {
            let text = line
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(character_count(&text) <= 13);
        }
    }

    #[test]
    fn overlapping_cues_keep_the_latest_active_one() {
        // Both are on screen at t=4.0; the cue that started later wins.
        let cues = vec![
            make_cue("first", 1.0, 5.0, vec![]),
            make_cue("second", 3.0, 6.0, vec![]),
        ];
        let overlay = TextOverlay::new(24.0, None, None, None);
        let renderer = SubtitleRenderer::new(cues, overlay, 42, SubtitleStyle::default());

        assert_eq!(renderer.find_active_cue(4.0).unwrap().text, "second");
    }

    #[test]
    fn long_gap_after_many_cues_resolves_to_none() {
        let cues: Vec<SubtitleCue> = (0..200)
            .map(|i| make_cue("x", i as f32, i as f32 + 0.5, vec![]))
            .collect();
        let overlay = TextOverlay::new(24.0, None, None, None);
        let renderer = SubtitleRenderer::new(cues, overlay, 42, SubtitleStyle::default());

        assert!(renderer.find_active_cue(300.0).is_none());
    }

    #[test]
    fn overlapping_cue_than_ended_yet_still_active_cue_is_found() {
        // Cue 2 (later start) ends at 3.5, but cue 1 still runs until 5.0:
        // at t=4.0 the earlier cue is the only active one.
        let cues = vec![
            make_cue("longer", 1.0, 5.0, vec![]),
            make_cue("short", 3.0, 3.5, vec![]),
        ];
        let overlay = TextOverlay::new(24.0, None, None, None);
        let renderer = SubtitleRenderer::new(cues, overlay, 42, SubtitleStyle::default());

        assert_eq!(renderer.find_active_cue(4.0).unwrap().text, "longer");
    }
}
