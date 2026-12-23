//! Text model for dictation: the composer text around the insertion point
//! plus the dictated words, with spacing applied.

use super::VoiceEvent;
use std::ops::Range;

const PUNCT: &str = ".,;:!?)";

pub struct DictationView<'a> {
    pub before: &'a str,
    pub settled: &'a str,
    pub volatile: &'a str,
    pub after: &'a str,
}

pub struct Dictation {
    before: String,
    after: String,
    range: Range<usize>,
    /// Settled words with the leading space (if any) already applied.
    settled: String,
    /// The unsettled tail with its joining space already applied.
    volatile: String,
    /// `after`, with a leading space when the dictated words need one.
    after_view: String,
}

/// Strip standalone spoken hesitation fillers ("um", "uh", "umm", "uhh", "erm")
/// while preserving surrounding spacing and punctuation.
fn clean_fillers(text: &str) -> String {
    let leading_ws = text.starts_with(char::is_whitespace);
    let trailing_ws = text.ends_with(char::is_whitespace);
    let mut kept: Vec<&str> = Vec::new();
    for token in text.split_whitespace() {
        let stripped = token.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':'));
        let lower = stripped.to_ascii_lowercase();
        let is_filler = matches!(lower.as_str(), "um" | "uh" | "umm" | "uhh" | "erm");
        if is_filler {
            // If the filler ended a sentence (e.g. "uh."), keep trailing sentence punctuation.
            if token.ends_with('.') || token.ends_with('?') || token.ends_with('!') {
                if let Some(last) = kept.last_mut() {
                    let _ = last;
                }
            }
            continue;
        }
        kept.push(token);
    }
    if kept.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    if leading_ws {
        out.push(' ');
    }
    out.push_str(&kept.join(" "));
    if trailing_ws {
        out.push(' ');
    }
    out
}

/// True when a space must separate `prev` from `next`.
fn needs_space(prev: &str, next: &str) -> bool {
    let Some(last) = prev.chars().next_back() else {
        return false;
    };
    let Some(first) = next.chars().next() else {
        return false;
    };
    !last.is_whitespace() && !first.is_whitespace() && !PUNCT.contains(first)
}

impl Dictation {
    pub fn begin(text: &str, selection: Range<usize>) -> Dictation {
        let after = text[selection.end..].to_owned();
        Dictation {
            before: text[..selection.start].to_owned(),
            after_view: after.clone(),
            after,
            range: selection,
            settled: String::new(),
            volatile: String::new(),
        }
    }

    pub fn apply(&mut self, event: &VoiceEvent) {
        match event {
            VoiceEvent::Final(text) => {
                let cleaned = clean_fillers(text);
                let seg = self.segment(&cleaned, &self.settled);
                self.settled.push_str(&seg);
                self.volatile.clear();
            }
            VoiceEvent::Volatile(text) => self.volatile = self.segment(text, &self.settled),
            _ => return,
        }
        self.after_view = if self.is_empty() {
            self.after.clone()
        } else if needs_space(&self.dictated_tail(), &self.after) {
            format!(" {}", self.after)
        } else {
            self.after.clone()
        };
    }

    /// `text` with the joining space needed after the words so far.
    fn segment(&self, text: &str, settled: &str) -> String {
        let first = settled.is_empty();
        let text = if first || settled.ends_with(char::is_whitespace) { text.trim_start() } else { text };
        if text.is_empty() || text.trim().is_empty() {
            return String::new();
        }
        let prev = if first { &self.before } else { settled };
        if needs_space(prev, text) {
            format!(" {text}")
        } else {
            text.to_owned()
        }
    }

    fn dictated_tail(&self) -> String {
        format!("{}{}", self.settled, self.volatile)
    }

    pub fn view(&self) -> DictationView<'_> {
        DictationView {
            before: &self.before,
            settled: &self.settled,
            volatile: &self.volatile,
            after: &self.after_view,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.settled.is_empty() && self.volatile.is_empty()
    }

    /// The text to put in place of the original range, that range, and the
    /// cursor offset in the full new text. `None` when nothing was dictated.
    pub fn finish(self) -> Option<(String, Range<usize>, usize)> {
        if self.is_empty() {
            return None;
        }
        let dictated = self.settled.len() + self.volatile.len();
        let cursor = self.range.start + dictated;
        let mut replacement = self.settled;
        replacement.push_str(&self.volatile);
        replacement.push_str(&self.after_view[..self.after_view.len() - self.after.len()]);
        Some((replacement, self.range, cursor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, sel: Range<usize>, events: &[VoiceEvent]) -> Dictation {
        let mut d = Dictation::begin(text, sel);
        for e in events {
            d.apply(e);
        }
        d
    }

    fn fin(s: &str) -> VoiceEvent {
        VoiceEvent::Final(s.into())
    }

    /// Full text after finishing, plus the cursor.
    fn result(text: &str, sel: Range<usize>, events: &[VoiceEvent]) -> (String, usize) {
        let (rep, range, cursor) = run(text, sel, events).finish().unwrap();
        let mut out = text.to_owned();
        out.replace_range(range, &rep);
        (out, cursor)
    }

    #[test]
    fn empty_composer_gets_just_the_words() {
        assert_eq!(
            result("", 0..0, &[fin("Run the tests")]),
            ("Run the tests".into(), 13)
        );
    }

    #[test]
    fn adds_space_after_existing_text() {
        assert_eq!(result("Please", 6..6, &[fin("fix it")]).0, "Please fix it");
    }

    #[test]
    fn no_double_space() {
        assert_eq!(result("Please ", 7..7, &[fin("fix it")]).0, "Please fix it");
        assert_eq!(result("", 0..0, &[fin(" Run")]).0, "Run");
    }

    #[test]
    fn joins_segments() {
        let evs = [fin("Run the tests"), fin("for the module.")];
        assert_eq!(result("", 0..0, &evs).0, "Run the tests for the module.");
        let evs = [fin("Run the tests"), fin(" for the module.")];
        assert_eq!(result("", 0..0, &evs).0, "Run the tests for the module.");
    }

    #[test]
    fn no_double_space_between_segments() {
        let evs = [fin("Run the tests "), fin(" for the module.")];
        assert_eq!(result("", 0..0, &evs).0, "Run the tests for the module.");
        let d = run("", 0..0, &[fin("Run "), VoiceEvent::Volatile(" the".into())]);
        assert_eq!(d.view().volatile, "the");
    }

    #[test]
    fn punctuation_segment_has_no_space() {
        assert_eq!(result("", 0..0, &[fin("Done"), fin(".")]).0, "Done.");
    }

    #[test]
    fn inserts_mid_text_with_space_after() {
        let (text, cursor) = result("abcd", 2..2, &[fin("x")]);
        assert_eq!(text, "ab x cd");
        assert_eq!(cursor, 4);
    }

    #[test]
    fn replaces_selection() {
        assert_eq!(
            result("keep DROP keep", 5..9, &[fin("new")]).0,
            "keep new keep"
        );
    }

    #[test]
    fn volatile_replaced_then_settled() {
        let d = run(
            "",
            0..0,
            &[
                VoiceEvent::Volatile("fo".into()),
                VoiceEvent::Volatile("for the".into()),
            ],
        );
        assert_eq!(d.view().volatile, "for the");
        let d = run(
            "",
            0..0,
            &[
                VoiceEvent::Volatile("for the".into()),
                fin("for the build"),
                VoiceEvent::Level(0.5),
            ],
        );
        assert_eq!(d.view().volatile, "");
        assert_eq!(d.view().settled, "for the build");
    }

    #[test]
    fn volatile_kept_on_finish() {
        let evs = [fin("Run"), VoiceEvent::Volatile("the tests".into())];
        assert_eq!(result("", 0..0, &evs).0, "Run the tests");
    }

    #[test]
    fn nothing_dictated_finishes_none() {
        assert!(run("abc", 1..1, &[VoiceEvent::Ready]).finish().is_none());
        assert!(run("abc", 1..1, &[fin("  ")]).finish().is_none());
    }

    #[test]
    fn inserts_after_multibyte_text() {
        let t = "héllo 🙂";
        let (text, cursor) = result(t, t.len()..t.len(), &[fin("ok")]);
        assert_eq!(text, "héllo 🙂 ok");
        assert_eq!(cursor, text.len());
    }

    #[test]
    fn view_shows_spacing() {
        let d = run("ab", 2..2, &[fin("x")]);
        let v = d.view();
        assert_eq!((v.before, v.settled, v.after), ("ab", " x", ""));
        let d = run("abcd", 2..2, &[fin("x")]);
        assert_eq!(d.view().after, " cd");
    }

    #[test]
    fn strips_standalone_filler_words_without_touching_real_words() {
        assert_eq!(
            result("", 0..0, &[fin("um, fix the uh umbrella error")]).0,
            "fix the umbrella error"
        );
        assert!(run("", 0..0, &[fin("um uh erm")]).finish().is_none());
    }
}
