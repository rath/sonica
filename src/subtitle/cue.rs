use super::transcribe::TimedWord;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn character_count(text: &str) -> usize {
    UnicodeSegmentation::graphemes(text, true).count()
}

/// A subtitle cue: a grouped phrase/sentence with timing and per-word karaoke data.
#[derive(Clone, Debug)]
pub struct SubtitleCue {
    pub text: String,
    pub start_time: f32,
    pub end_time: f32,
    pub words: Vec<TimedWord>,
}

/// Tuning thresholds for cue grouping and merging, exposed through the CLI.
#[derive(Clone, Copy, Debug)]
pub struct CueTiming {
    /// Break the current cue when silence between spoken words exceeds this.
    pub break_gap: f32,
    /// Extend instead of absorb-merge cues shorter than this.
    pub min_duration: f32,
}

impl Default for CueTiming {
    fn default() -> Self {
        Self {
            break_gap: 0.5,
            min_duration: 0.8,
        }
    }
}

/// Group word-level segments into subtitle cues based on timing gaps,
/// punctuation boundaries, and maximum character count.
pub fn group_words(
    words: Vec<TimedWord>,
    max_chars: usize,
    timing: CueTiming,
    audio_duration: f32,
) -> Vec<SubtitleCue> {
    if words.is_empty() {
        return Vec::new();
    }

    let mut cues: Vec<SubtitleCue> = Vec::new();
    let mut current_words: Vec<TimedWord> = Vec::new();
    let mut current_text = String::new();
    let mut current_start = words[0].start_time;
    let mut current_end = words[0].end_time;

    for word in &words {
        let would_be = if current_text.is_empty() {
            character_count(&word.text)
        } else {
            character_count(&current_text) + 1 + character_count(&word.text)
        };

        let timing_gap = word.start_time - current_end;
        let should_break = !current_text.is_empty()
            && (timing_gap > timing.break_gap
                || would_be > max_chars
                || ends_with_sentence_punct(&current_text));

        if should_break {
            cues.push(SubtitleCue {
                text: current_text.clone(),
                start_time: current_start,
                end_time: current_end,
                words: current_words.clone(),
            });
            current_text.clear();
            current_words.clear();
            current_start = word.start_time;
        }

        if current_text.is_empty() {
            current_text.push_str(&word.text);
            current_start = word.start_time;
        } else {
            current_text.push(' ');
            current_text.push_str(&word.text);
        }
        current_end = word.end_time;
        current_words.push(word.clone());
    }

    // Flush remaining text
    if !current_text.is_empty() {
        cues.push(SubtitleCue {
            text: current_text,
            start_time: current_start,
            end_time: current_end,
            words: current_words,
        });
    }

    // Merge short cues (<800ms) with the next cue
    merge_short_cues(&mut cues, timing, audio_duration);

    cues
}

fn ends_with_sentence_punct(text: &str) -> bool {
    let trimmed = text.trim_end();
    trimmed.ends_with('.')
        || trimmed.ends_with('?')
        || trimmed.ends_with('!')
        || trimmed.ends_with('。')
        || trimmed.ends_with('？')
        || trimmed.ends_with('！')
}

fn merge_short_cues(cues: &mut Vec<SubtitleCue>, timing: CueTiming, audio_duration: f32) {
    let mut i = 0;
    while i < cues.len() {
        let duration = cues[i].end_time - cues[i].start_time;
        if duration >= timing.min_duration {
            i += 1;
            continue;
        }

        let extended = (cues[i].start_time + timing.min_duration)
            .min(audio_duration)
            .max(cues[i].end_time);
        let Some(next) = cues.get(i + 1) else {
            cues[i].end_time = extended;
            break;
        };
        let next_start = next.start_time;
        let absorbed_gap = next_start - cues[i].end_time;
        if absorbed_gap > timing.break_gap {
            // The next cue is conversationally distant: absorbing it would
            // display one long cue across the silence and reveal its text
            // seconds early. Extend this short cue instead, without running
            // into the next cue's start.
            cues[i].end_time = extended.min(next_start).max(cues[i].end_time);
            i += 1;
        } else {
            // Absorb the neighbor into the short cue and re-check the result.
            let next = cues.remove(i + 1);
            cues[i].text.push(' ');
            cues[i].text.push_str(next.text.trim_start());
            cues[i].end_time = next.end_time;
            cues[i].words.extend(next.words);
            // Don't increment i — re-check the merged cue
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group_words(words: Vec<TimedWord>, max_chars: usize, timing: CueTiming) -> Vec<SubtitleCue> {
        super::group_words(words, max_chars, timing, 60.0)
    }

    #[test]
    fn extends_single_and_final_short_cues_within_the_audio() {
        let single = super::group_words(vec![word("Hi", 1.0, 1.2)], 42, CueTiming::default(), 2.0);
        assert!((single[0].end_time - 1.8).abs() < 1e-6);

        let final_cue = super::group_words(
            vec![word("Earlier.", 0.0, 1.0), word("Bye", 3.0, 3.2)],
            42,
            CueTiming::default(),
            3.5,
        );
        assert_eq!(final_cue.len(), 2);
        assert_eq!(final_cue[1].end_time, 3.5);
        // Extending the display interval must not fabricate spoken time.
        assert_eq!(final_cue[1].words[0].end_time, 3.2);
    }

    fn word(text: &str, start: f32, end: f32) -> TimedWord {
        TimedWord {
            text: text.to_string(),
            start_time: start,
            end_time: end,
        }
    }

    #[test]
    fn groups_by_max_chars() {
        let words = vec![
            word("Hello", 0.0, 0.5),
            word("world", 0.5, 1.0),
            word("this", 1.0, 1.5),
            word("is", 1.5, 1.8),
            word("a", 1.8, 1.9),
            word("test", 1.9, 2.5),
        ];
        let cues = group_words(words, 12, CueTiming::default());
        assert!(cues.len() >= 2);
        for cue in &cues {
            assert!(!cue.text.is_empty());
            assert!(!cue.words.is_empty());
        }
    }

    #[test]
    fn groups_korean_by_grapheme_count() {
        let words = vec![
            word("암세포는", 0.0, 1.0),
            word("미토콘드리아가", 1.0, 2.0),
            word("손상되었기", 2.0, 3.0),
        ];

        let cues = group_words(words, 13, CueTiming::default());

        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "암세포는 미토콘드리아가");
        assert_eq!(cues[1].text, "손상되었기");
    }

    #[test]
    fn counts_combining_sequence_as_one_character() {
        assert_eq!(character_count("e\u{301}"), 1);
    }

    #[test]
    fn groups_by_timing_gap() {
        let words = vec![
            word("Hello", 0.0, 0.5),
            word("world.", 0.5, 1.0),
            word("New", 2.0, 2.5), // 1.0s gap
            word("sentence", 2.5, 3.0),
        ];
        let cues = group_words(words, 100, CueTiming::default());
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Hello world.");
        assert_eq!(cues[0].words.len(), 2);
        assert_eq!(cues[1].text, "New sentence");
        assert_eq!(cues[1].words.len(), 2);
    }

    #[test]
    fn groups_by_punctuation() {
        let words = vec![word("Hello.", 0.0, 1.5), word("World", 1.5, 3.0)];
        let cues = group_words(words, 100, CueTiming::default());
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Hello.");
        assert_eq!(cues[1].text, "World");
    }

    #[test]
    fn merges_short_cues() {
        let words = vec![
            word("Hi", 0.0, 0.3), // very short
            word("there", 0.3, 1.0),
        ];
        let cues = group_words(words, 100, CueTiming::default());
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Hi there");
        assert_eq!(cues[0].words.len(), 2);
    }

    #[test]
    fn empty_input() {
        let cues = group_words(vec![], 42, CueTiming::default());
        assert!(cues.is_empty());
    }

    #[test]
    fn words_preserve_timing() {
        let words = vec![
            word("one", 0.0, 0.5),
            word("two", 0.6, 1.0),
            word("three", 1.1, 1.8),
        ];
        let cues = group_words(words, 100, CueTiming::default());
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].words.len(), 3);
        assert_eq!(cues[0].words[0].text, "one");
        assert_eq!(cues[0].words[1].start_time, 0.6);
        assert_eq!(cues[0].words[2].text, "three");
    }

    #[test]
    fn merges_short_cues_that_are_adjacent() {
        // Punctuation breaks "Yes." into its own (too short) cue, so the
        // merge path must absorb the adjacent continuation.
        let words = vec![word("Yes.", 0.0, 0.4), word("really", 0.6, 1.0)];
        let cues = group_words(words, 100, CueTiming::default());
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Yes. really");
    }

    #[test]
    fn extends_short_cue_far_from_next_instead_of_absorbing_it() {
        let words = vec![
            word("Okay.", 0.0, 0.4),
            word("Later", 6.0, 7.0),
            word("sentence", 7.0, 8.0),
        ];

        let cues = group_words(words, 100, CueTiming::default());

        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Okay.");
        // Extended to min_duration, never into the next sentence's slot.
        assert!(
            (cues[0].end_time - 0.8).abs() < 1e-4,
            "end={}",
            cues[0].end_time
        );
        assert!(cues[0].end_time <= cues[1].start_time);
        assert_eq!(cues[1].text, "Later sentence");
    }

    #[test]
    fn extended_short_cue_never_overlaps_an_immediate_next_cue() {
        let words = vec![word("Okay.", 0.0, 0.4), word("Next", 0.6, 1.6)];

        let cues = group_words(words, 100, CueTiming::default());

        // The 0.2s gap is <= break_gap so the neighbor is absorbed.
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Okay. Next");
    }

    #[test]
    fn custom_thresholds_are_honored() {
        // break_gap raised so the 0.6s gap no longer breaks the cue.
        let timing = CueTiming {
            break_gap: 1.0,
            min_duration: 0.8,
        };
        let words = vec![word("Hi", 0.0, 0.5), word("again", 1.1, 1.5)];
        let cues = group_words(words, 100, timing);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Hi again");
    }
}
