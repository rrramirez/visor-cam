//! From what the speech engine hears to lines a person can read: where in
//! the recording each word was said, and where to break the text.

use visor_core::Micros;

/// A word as heard, its text with the space before it if it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub start: Micros,
    pub end: Micros,
    pub text: String,
}

/// A line of what's said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    pub start: Micros,
    pub end: Micros,
    pub text: String,
}

/// The longest line: two rows of a subtitle.
const MAX_WIDTH: usize = 84;
/// A pause this long starts a new line.
const PAUSE: Micros = 1_000_000;

/// Groups `words` into lines: a sentence each, split near the middle (after
/// a comma if there is one) when too long to read at once.
pub fn lines(words: &[Word]) -> Vec<Said> {
    let mut out = Vec::new();
    let mut from = 0;
    for i in 0..words.len() {
        let last = i + 1 == words.len();
        if last || ends_sentence(&words[i].text) || words[i + 1].start > words[i].end + PAUSE {
            split(&words[from..=i], &mut out);
            from = i + 1;
        }
    }
    out
}

fn split(words: &[Word], out: &mut Vec<Said>) {
    let widths: Vec<usize> = words.iter().map(|w| width(&w.text)).collect();
    let total: usize = widths.iter().sum();
    if total > MAX_WIDTH && words.len() > 1 {
        let mut before = 0;
        let best = (1..words.len())
            .min_by_key(|&i| {
                before += widths[i - 1];
                // A comma is worth going some way from the middle for.
                let uneven = before.abs_diff(total - before);
                let comma = words[i - 1].text.ends_with([',', ';', ':', '、', '，']);
                uneven + if comma { 0 } else { MAX_WIDTH / 2 }
            })
            .unwrap_or(1);
        split(&words[..best], out);
        split(&words[best..], out);
        return;
    }
    let text: String = words.iter().map(|w| w.text.as_str()).collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    // Marks alone ("...", "♪") say nothing.
    if text.chars().any(char::is_alphanumeric) {
        out.push(Said {
            start: words[0].start,
            end: words[words.len() - 1].end.max(words[0].start + 1),
            text,
        });
    }
}

fn ends_sentence(word: &str) -> bool {
    const SHORTENED: [&str; 9] = [
        "Mr.", "Mrs.", "Ms.", "Dr.", "St.", "vs.", "e.g.", "i.e.", "Sr.",
    ];
    let word = word
        .trim()
        .trim_end_matches(['"', '\'', '”', '’', ')', '»']);
    word.ends_with(['.', '!', '?', '…', '。', '！', '？']) && !SHORTENED.contains(&word)
}

/// How wide text is, in Latin letters.
fn width(text: &str) -> usize {
    text.chars().map(|c| if is_wide(c) { 2 } else { 1 }).sum()
}

/// Chinese, Japanese and Korean characters: as wide as two Latin letters.
/// Text in the first two has no spaces, so a line can break at any of them.
fn is_wide(c: char) -> bool {
    matches!(u32::from(c), 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF | 0xFF00..=0xFF60)
}

/// Collects the engine's pieces of text into words. One may be part of a
/// word, and even of a character.
#[derive(Default)]
pub struct Words {
    words: Vec<Word>,
    /// Bytes that aren't a whole character yet, and since when.
    partial: Option<(Micros, Vec<u8>)>,
    /// Whether what comes next is a word of its own, space or not.
    fresh: bool,
}

impl Words {
    /// What comes next doesn't go on from what came before.
    pub fn start_anew(&mut self) {
        self.partial = None;
        self.fresh = true;
    }

    pub fn add(&mut self, start: Micros, end: Micros, bytes: &[u8]) {
        let (start, mut all) = self.partial.take().unwrap_or((start, Vec::new()));
        all.extend_from_slice(bytes);
        let text = match String::from_utf8(all) {
            Ok(text) => text,
            // Four bytes is the longest character: more is broken text.
            Err(e) if e.utf8_error().error_len().is_none() && e.as_bytes().len() < 64 => {
                self.partial = Some((start, e.into_bytes()));
                return;
            }
            Err(e) => String::from_utf8_lossy(e.as_bytes()).replace('\u{FFFD}', ""),
        };
        let Some(first) = text.chars().next() else {
            return;
        };
        let own = |c: char| c.is_alphanumeric() && is_wide(c);
        let fresh = std::mem::take(&mut self.fresh);
        match self.words.last_mut() {
            Some(w)
                if !fresh
                    && !first.is_whitespace()
                    && !own(first)
                    && !(first.is_alphanumeric() && w.text.chars().last().is_some_and(own)) =>
            {
                w.text.push_str(&text);
                w.end = w.end.max(end);
            }
            _ if fresh && !own(first) => {
                let text = format!(" {}", text.trim_start());
                self.words.push(Word { start, end, text });
            }
            _ => self.words.push(Word { start, end, text }),
        }
    }

    pub fn finish(self) -> Vec<Word> {
        self.words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words said one after the other, 300 ms each.
    fn said(text: &str) -> Vec<Word> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, w)| Word {
                start: i as u64 * 300_000,
                end: (i as u64 + 1) * 300_000,
                text: format!(" {w}"),
            })
            .collect()
    }

    fn texts(words: &[Word]) -> Vec<String> {
        lines(words).into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn each_sentence_is_a_line_with_its_own_times() {
        let l = lines(&said("Hello there. How are you? Dr. Smith is in."));
        let texts: Vec<_> = l.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Hello there.", "How are you?", "Dr. Smith is in."]);
        assert_eq!((l[1].start, l[1].end), (600_000, 1_500_000));
    }

    #[test]
    fn a_long_sentence_splits_evenly_and_leaves_no_word_behind() {
        let t = texts(&said(
            "If you click on the filter button in the top right corner, you can choose a date range.",
        ));
        assert_eq!(
            t,
            [
                "If you click on the filter button in the top right corner,",
                "you can choose a date range."
            ]
        );
        for l in texts(&said(&"word ".repeat(100))) {
            assert!((30..=MAX_WIDTH).contains(&l.len()), "{l}");
        }
    }

    #[test]
    fn a_pause_starts_a_new_line() {
        let mut w = said("so this is it");
        for w in &mut w[2..] {
            w.start += 2_000_000;
            w.end += 2_000_000;
        }
        assert_eq!(texts(&w), ["so this", "is it"]);
    }

    #[test]
    fn marks_without_words_are_no_line() {
        assert!(texts(&said("... ♪")).is_empty());
        assert!(texts(&[]).is_empty());
    }

    #[test]
    fn pieces_of_words_and_characters_come_together() {
        let mut w = Words::default();
        let jose = " José".as_bytes();
        w.add(0, 10, b" It");
        w.add(10, 20, b"'s");
        // Split inside the é.
        w.add(20, 30, &jose[..5]);
        w.add(30, 40, &jose[5..]);
        w.add(40, 50, b".");
        let w = w.finish();
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!((w[0].text.as_str(), w[0].end), (" It's", 20));
        assert_eq!(
            (w[1].text.as_str(), w[1].start, w[1].end),
            (" José.", 20, 50)
        );
    }

    #[test]
    fn what_starts_anew_is_a_word_of_its_own() {
        let mut w = Words::default();
        w.add(0, 10, b" so");
        w.start_anew();
        w.add(10, 20, b"what");
        w.add(20, 30, b"ever");
        let w = w.finish();
        assert_eq!(w[1].text, " whatever");
    }

    #[test]
    fn text_without_spaces_can_break_between_characters() {
        let mut w = Words::default();
        for (i, c) in "今日は新しい機能を紹介します"
            .chars()
            .cycle()
            .take(70)
            .enumerate()
        {
            let at = i as u64 * 100_000;
            w.add(at, at + 100_000, c.to_string().as_bytes());
        }
        w.add(7_000_000, 7_100_000, "。".as_bytes());
        let l = texts(&w.finish());
        assert_eq!(l.len(), 2, "{l:?}");
        assert!(l[1].ends_with('。'));
        assert!(l.iter().all(|l| width(l) <= MAX_WIDTH));
    }
}
