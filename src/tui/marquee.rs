//! Timed, Unicode-safe scrolling for the one selected sidebar title.

use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const STEP_INTERVAL: Duration = Duration::from_millis(120);
const START_PAUSE_STEPS: u64 = 12;
const END_PAUSE_STEPS: u64 = 10;
const SEPARATOR: &str = " · ";

#[derive(Debug, Default)]
pub(crate) struct SelectedTitleMarquee {
    key: Option<(MarqueeKey, Instant)>,
}

#[derive(Debug, Eq, PartialEq)]
struct MarqueeKey {
    list_id: i64,
    title: String,
    width: usize,
}

impl SelectedTitleMarquee {
    pub(crate) fn text(&mut self, list_id: i64, title: &str, width: usize, now: Instant) -> String {
        if width == 0 {
            self.key = None;
            return String::new();
        }
        let graphemes = title.graphemes(true).collect::<Vec<_>>();
        if UnicodeWidthStr::width(title) <= width {
            self.key = None;
            return fit_graphemes(graphemes.iter().copied(), width);
        }

        let key = MarqueeKey {
            list_id,
            title: title.to_string(),
            width,
        };
        let started_at = match self.key.as_ref() {
            Some((current, started_at)) if *current == key => *started_at,
            _ => {
                self.key = Some((key, now));
                now
            }
        };
        scrolling_text(&graphemes, width, now.duration_since(started_at))
    }

    pub(crate) fn reset(&mut self) {
        self.key = None;
    }
}

fn scrolling_text(graphemes: &[&str], width: usize, elapsed: Duration) -> String {
    let separator = SEPARATOR.graphemes(true).collect::<Vec<_>>();
    let cycle_len = graphemes.len() + separator.len();
    let period = START_PAUSE_STEPS + cycle_len as u64 + END_PAUSE_STEPS;
    let step = u64::try_from(elapsed.as_millis() / STEP_INTERVAL.as_millis()).unwrap_or(u64::MAX);
    let phase = step % period;
    let offset = if phase < START_PAUSE_STEPS {
        0
    } else if phase < START_PAUSE_STEPS + cycle_len as u64 {
        (phase - START_PAUSE_STEPS + 1) as usize
    } else {
        cycle_len
    };
    fit_graphemes(
        graphemes
            .iter()
            .chain(separator.iter())
            .copied()
            .cycle()
            .skip(offset),
        width,
    )
}

fn fit_graphemes<'a>(graphemes: impl Iterator<Item = &'a str>, width: usize) -> String {
    let mut result = String::new();
    let mut used = 0;
    for grapheme in graphemes {
        let grapheme_width = UnicodeWidthStr::width(grapheme);
        if used + grapheme_width > width {
            break;
        }
        result.push_str(grapheme);
        used += grapheme_width;
    }
    result.push_str(&" ".repeat(width - used));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[kramli_test_macros::test]
    fn selected_title_pauses_scrolls_and_restarts_at_unicode_boundaries() {
        let mut marquee = SelectedTitleMarquee::default();
        let now = Instant::now();
        let title = "A👩‍👩‍👧‍👧e\u{301}BC";
        assert_eq!(marquee.text(7, title, 4, now), "A👩‍👩‍👧‍👧e\u{301}");
        assert_eq!(
            marquee.text(
                7,
                title,
                4,
                now + STEP_INTERVAL * (START_PAUSE_STEPS as u32 - 1)
            ),
            "A👩‍👩‍👧‍👧e\u{301}"
        );
        assert_eq!(
            marquee.text(7, title, 4, now + STEP_INTERVAL * START_PAUSE_STEPS as u32),
            "👩‍👩‍👧‍👧e\u{301}B"
        );
        let cycle = title.graphemes(true).count() + SEPARATOR.graphemes(true).count();
        let end = now + STEP_INTERVAL * (START_PAUSE_STEPS + cycle as u64) as u32;
        let at_end = marquee.text(7, title, 4, end);
        assert_eq!(
            marquee.text(
                7,
                title,
                4,
                end + STEP_INTERVAL * (END_PAUSE_STEPS as u32 - 1)
            ),
            at_end
        );
        assert!(!at_end.contains('\u{200d}') || at_end.contains("👩‍👩‍👧‍👧"));
        assert_eq!(UnicodeWidthStr::width(at_end.as_str()), 4);

        assert_eq!(marquee.text(8, title, 4, end), "A👩‍👩‍👧‍👧e\u{301}");
        assert_eq!(marquee.text(8, "Short", 8, end), "Short   ");
        assert_eq!(marquee.text(8, title, 0, end), "");
        marquee.reset();
        assert_eq!(marquee.text(8, title, 4, end), "A👩‍👩‍👧‍👧e\u{301}");
    }
}
