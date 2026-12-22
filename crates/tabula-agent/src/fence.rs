use std::mem;

const FENCE: &str = "```";

/// Takes a Markdown code fence off a document that arrives in pieces, for a model that wraps
/// its reply in one although it was asked not to. A document without a fence passes through,
/// less the white space before it.
#[derive(Debug, Default)]
pub(crate) struct Unfence {
    state: State,
    /// What has arrived and cannot be passed on yet.
    held: String,
}

#[derive(Debug, Default, Clone, Copy)]
enum State {
    /// Too little has arrived to tell whether the reply opens with a fence.
    #[default]
    Opening,
    Fenced,
    Plain,
}

impl Unfence {
    /// Takes the next piece of the reply and returns what is now known to belong to the
    /// document.
    pub(crate) fn push(&mut self, piece: &str) -> String {
        self.held.push_str(piece);
        if matches!(self.state, State::Opening) {
            let start = self.held.trim_start();
            if start.len() < FENCE.len() && FENCE.starts_with(start) {
                return String::new();
            }
            match start.strip_prefix(FENCE) {
                Some(after) => {
                    // The opening line goes on to name a language. The document starts on
                    // the next line, or at its first tag when the line was never ended.
                    let Some(end) = after.find(['\n', '<']) else {
                        return String::new();
                    };
                    let skipped = if after[end..].starts_with('\n') { 1 } else { 0 };
                    self.held = after[end + skipped..].to_owned();
                    self.state = State::Fenced;
                }
                None => {
                    self.held = start.to_owned();
                    self.state = State::Plain;
                }
            }
        }
        match self.state {
            State::Opening => String::new(),
            State::Plain => mem::take(&mut self.held),
            State::Fenced => {
                // The closing fence is made of backticks and white space, and so far nothing
                // says whether the ones at the end are it.
                let certain = self
                    .held
                    .trim_end_matches(|character: char| {
                        character == '`' || character.is_whitespace()
                    })
                    .len();
                let uncertain = self.held.split_off(certain);
                mem::replace(&mut self.held, uncertain)
            }
        }
    }

    /// The rest of the document, once the reply is complete.
    pub(crate) fn finish(self) -> String {
        match self.state {
            State::Opening | State::Plain => self.held.trim().to_owned(),
            State::Fenced => {
                let end = self.held.trim_end();
                end.strip_suffix(FENCE).unwrap_or(end).trim_end().to_owned()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENT: &str = "<!doctype html>\n<p>`one`</p>\n<script>const s = `a\n```\nb`;</script>";

    /// What comes out when `reply` arrives cut into pieces at `cuts`.
    fn unfenced(reply: &str, cuts: &[usize]) -> String {
        let mut unfence = Unfence::default();
        let mut document = String::new();
        let mut from = 0;
        for &cut in cuts {
            document.push_str(&unfence.push(&reply[from..cut]));
            from = cut;
        }
        document.push_str(&unfence.push(&reply[from..]));
        document.push_str(&unfence.finish());
        document
    }

    /// Checks `reply` whole, cut in two at every place, and cut in three at every pair.
    fn assert_unfences_to(reply: &str, document: &str) {
        assert_eq!(unfenced(reply, &[]), document, "whole");
        for first in 0..=reply.len() {
            assert_eq!(unfenced(reply, &[first]), document, "cut at {first}");
            for second in first..=reply.len() {
                assert_eq!(
                    unfenced(reply, &[first, second]),
                    document,
                    "cut at {first} and {second}"
                );
            }
        }
    }

    #[test]
    fn a_document_without_a_fence_passes_through() {
        assert_unfences_to(DOCUMENT, DOCUMENT);
        assert_unfences_to(&format!("\n  {DOCUMENT}"), DOCUMENT);
    }

    #[test]
    fn a_fence_around_the_document_is_removed_however_the_reply_is_cut() {
        for reply in [
            format!("```html\n{DOCUMENT}\n```"),
            format!("```html\n{DOCUMENT}\n```\n"),
            format!("\n```\n{DOCUMENT}\n```  \n\n"),
            format!("```HTML\r\n{DOCUMENT}```"),
            format!("```html{DOCUMENT}\n```"),
        ] {
            assert_unfences_to(&reply, DOCUMENT);
        }
    }

    #[test]
    fn a_fence_that_is_never_closed_still_gives_the_document() {
        assert_unfences_to(&format!("```html\n{DOCUMENT}\n"), DOCUMENT);
    }

    #[test]
    fn a_document_is_passed_on_before_the_reply_ends() {
        let mut unfence = Unfence::default();
        assert_eq!(unfence.push("``"), "");
        assert_eq!(unfence.push("`html\n<h1>Tea"), "<h1>Tea");
        assert_eq!(unfence.push("</h1>\n``"), "</h1>");
        assert_eq!(unfence.push("`"), "");
        assert_eq!(unfence.finish(), "");

        let mut plain = Unfence::default();
        assert_eq!(plain.push("<h1>Tea"), "<h1>Tea");
        assert_eq!(plain.push("</h1>\n"), "</h1>\n");
    }

    #[test]
    fn a_reply_of_nothing_but_a_fence_or_white_space_is_an_empty_document() {
        for reply in ["", " \n", "```html\n```", "```\n\n```\n"] {
            assert_unfences_to(reply, "");
        }
    }

    #[test]
    fn characters_of_more_than_one_byte_are_never_split() {
        let mut unfence = Unfence::default();
        let mut document = unfence.push("```html\n<p>thé ☕</p> `");
        document.push_str(&unfence.push("née`\u{a0}\n```"));
        document.push_str(&unfence.finish());
        assert_eq!(document, "<p>thé ☕</p> `née`");
    }
}
