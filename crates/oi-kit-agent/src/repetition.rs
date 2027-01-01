//! Detects a streamed response that has fallen into an exact repetition loop.
//!
//! Some models, especially self-hosted ones without a repetition penalty, can get stuck
//! emitting the same short fragment until the provider's output limit or a client timeout.
//! [`RepetitionGuard`] watches the text and thinking of a single streamed response and
//! reports when either one ends in the same fragment repeated back to back over an
//! abnormal length, so the caller can stop the response instead of waiting it out.

use oi_kit_provider_types::conversation::message::{Message, MessageContent};

/// Notice shown when a response is stopped for repeating itself.
pub(crate) const REPETITION_STOP_MESSAGE: &str =
    "Stopped: the response kept repeating the same text. Try rephrasing your request.";

/// Longest fragment, in characters, that is checked for repetition.
const MAX_FRAGMENT_CHARS: usize = 100;
/// Characters the repeated run must cover: at least ten repeats of the longest fragment.
const MIN_REPEATED_CHARS: usize = 1000;
/// Characters kept per channel, enough for the longest run that is checked.
const TAIL_CHARS: usize = MIN_REPEATED_CHARS + MAX_FRAGMENT_CHARS;

/// Whether `text` ends in one fragment of 1..=MAX_FRAGMENT_CHARS characters
/// repeated back to back over the last MIN_REPEATED_CHARS characters.
fn ends_in_repetition(text: &[char]) -> bool {
    let len = text.len();
    (1..=MAX_FRAGMENT_CHARS)
        .take_while(|fragment| len >= MIN_REPEATED_CHARS + fragment)
        .any(|fragment| (len - MIN_REPEATED_CHARS..len).all(|i| text[i] == text[i - fragment]))
}

/// The end of one channel's text. It is trimmed in batches, once it is twice
/// the needed length, to avoid shifting the buffer on every chunk.
#[derive(Default)]
struct Tail(Vec<char>);

impl Tail {
    /// Appends a delta and returns whether anything was added.
    fn push(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        self.0.extend(text.chars());
        if self.0.len() > TAIL_CHARS * 2 {
            self.0.drain(..self.0.len() - TAIL_CHARS);
        }
        true
    }

    fn repeats(&self) -> bool {
        ends_in_repetition(&self.0)
    }
}

/// Watches one streamed response. Text and thinking are checked separately.
#[derive(Default)]
pub(crate) struct RepetitionGuard {
    text: Tail,
    thinking: Tail,
}

impl RepetitionGuard {
    /// Feeds one streamed chunk and returns true once the response is looping.
    pub(crate) fn observe(&mut self, chunk: &Message) -> bool {
        let mut text_grew = false;
        let mut thinking_grew = false;
        for content in &chunk.content {
            match content {
                MessageContent::Text(text) => text_grew |= self.text.push(&text.text),
                MessageContent::Thinking(thinking) => {
                    thinking_grew |= self.thinking.push(&thinking.thinking)
                }
                _ => {}
            }
        }
        (text_grew && self.text.repeats()) || (thinking_grew && self.thinking.repeats())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use test_case::test_case;

    const INTRO: &str = "Here is the summary you asked for.\n\n";

    fn table(rows: usize) -> String {
        let mut text = String::from("| # | name | value |\n|---|---|---|\n");
        for i in 0..rows {
            text.push_str(&format!(
                "| {} | item-{} | {} |\n",
                i + 1,
                i + 1,
                (i * 37) % 100
            ));
        }
        text
    }

    /// Streams `text` in 7-character chunks and returns the length at which the guard trips.
    fn cut_at(text: &str, thinking: bool) -> Option<usize> {
        let chars: Vec<char> = text.chars().collect();
        let mut guard = RepetitionGuard::default();
        let mut seen = 0;
        for piece in chars.chunks(7) {
            let piece: String = piece.iter().collect();
            seen += piece.chars().count();
            let chunk = if thinking {
                Message::assistant().with_thinking(piece, "")
            } else {
                Message::assistant().with_text(piece)
            };
            if guard.observe(&chunk) {
                return Some(seen);
            }
        }
        None
    }

    #[test_case(format!("{INTRO}{}", "重复内容".repeat(3750)), 1043; "short cjk fragment")]
    #[test_case(format!("{INTRO}{}", "I will check the file again. ".repeat(200)), 1071; "repeated sentence")]
    #[test_case(format!("{INTRO}{}", "!".repeat(2000)), 1043; "single character")]
    #[test_case(format!("{INTRO}{}", format!("{}.\n", "x".repeat(98)).repeat(30)), 1141; "longest fragment")]
    fn runaway_repetition_is_cut(text: String, expected: usize) {
        assert_eq!(cut_at(&text, false), Some(expected));
        assert_eq!(cut_at(&text, true), Some(expected));
    }

    #[test_case(table(40); "table with distinct rows")]
    #[test_case(
        ["Intro", "Setup", "Usage", "FAQ"]
            .iter()
            .map(|s| format!("{}\n{s}\nSome text about {s}.\n", "=".repeat(80)))
            .collect();
        "separator lines between sections"
    )]
    #[test_case(format!("{INTRO}{}\nend", "─".repeat(200)); "long rule")]
    #[test_case((1..=60).map(|i| format!("{i}. retry the request\n")).collect(); "numbered list")]
    #[test_case(
        (1..=200).map(|i| format!("Step {i}: check again.\n")).collect();
        "drifting loop is out of scope"
    )]
    #[test_case(
        format!("| a | b | c |\n|---|---|---|\n{}", "|   |   |   |\n".repeat(30));
        "table with empty rows"
    )]
    #[test_case(format!("const buf = [{}];", "0, ".repeat(256)); "array of zeros")]
    #[test_case("=".repeat(404); "one line of separators")]
    #[test_case("-".repeat(120); "short rule")]
    #[test_case(format!("{}\n{}", "z".repeat(44), format!("{}\n", "A".repeat(44)).repeat(10)); "ten long lines")]
    #[test_case(format!("{}\n{}", "z".repeat(44), format!("{}\n", "A".repeat(44)).repeat(11)); "eleven long lines")]
    fn normal_repetition_is_kept(text: String) {
        assert_eq!(cut_at(&text, false), None);
        assert_eq!(cut_at(&text, true), None);
    }

    #[test]
    fn text_and_thinking_are_checked_separately() {
        // Thinking loops while the text keeps changing: the loop must still be found.
        let mut guard = RepetitionGuard::default();
        let cut = (0..1000).position(|i| {
            guard.observe(
                &Message::assistant()
                    .with_thinking("ab", "")
                    .with_text(format!("{i} ")),
            )
        });
        assert_eq!(cut, Some(500));

        // Each channel alone is normal; mixing them must not create a false loop.
        let mut guard = RepetitionGuard::default();
        for i in 0..1000 {
            let chunk = Message::assistant()
                .with_thinking(format!("t{i} "), "")
                .with_text(format!("x{i} "));
            assert!(!guard.observe(&chunk));
        }
    }

    #[test]
    fn tail_stays_bounded() {
        let mut guard = RepetitionGuard::default();
        for i in 0..10_000 {
            guard.observe(&Message::assistant().with_text(format!("{i} ")));
        }
        assert!(guard.text.0.len() <= TAIL_CHARS * 2);
    }
}
