use std::mem;

use tabula_live::Speaker;
use tabula_shell::Caption;

use crate::pointing;

/// Turns transcript fragments into captions, which carry a speaker's whole line so far.
///
/// What the model says in one go often comes as several utterances, with tool calls between
/// them. They are shown as one line, so that an utterance is not wiped off the screen by the
/// next one a moment later. The line starts afresh once the model answers something new: the
/// person has spoken, a notice was sent, or an utterance ended as interrupted. That last is
/// how a reply ends that was cut off or taken back, and how a sentence ends that the provider
/// said in passing, such as that it is trying again.
///
/// A line of the person's is shown without the passage about their pointing that the runtime
/// may have sent ahead of it. A provider gives back what it was sent and need not know of that.
#[derive(Debug, Default)]
pub(crate) struct Captions {
    user: Line,
    model: Line,
}

#[derive(Debug, Default)]
struct Line {
    text: String,
    /// An utterance is under way, and `text` ends with what has been heard of it.
    speaking: bool,
    /// The next utterance replaces `text` instead of adding to it.
    stale: bool,
}

impl Captions {
    /// Takes one fragment of a transcript. Gives the caption to show, unless the line is still
    /// blank.
    pub(crate) fn hear(
        &mut self,
        speaker: Speaker,
        fragment: &str,
        is_final: bool,
    ) -> Option<Caption> {
        let line = match speaker {
            Speaker::User => {
                self.model.stale = true;
                &mut self.user
            }
            Speaker::Model => &mut self.model,
        };
        if !line.speaking {
            line.speaking = true;
            if line.stale || speaker == Speaker::User {
                line.text.clear();
            } else if !line.text.is_empty() && !fragment.is_empty() {
                line.text.push(' ');
            }
            line.stale = false;
        }
        line.text.push_str(fragment);
        if is_final {
            line.speaking = false;
            line.text.truncate(line.text.trim_end().len());
        }
        line.caption(speaker, is_final)
    }

    /// An utterance of the model's ended as interrupted, so nothing reads on from its line.
    /// Gives the caption that settles the line as it stands, when the utterance was cut off
    /// before its last fragment and the line is therefore not settled yet.
    pub(crate) fn cut_off(&mut self) -> Option<Caption> {
        self.model.stale = true;
        if !mem::take(&mut self.model.speaking) {
            return None;
        }
        self.model.caption(Speaker::Model, true)
    }

    /// What the model says next answers something new.
    pub(crate) fn new_subject(&mut self) {
        self.model.stale = true;
    }
}

impl Line {
    fn caption(&self, speaker: Speaker, is_final: bool) -> Option<Caption> {
        let text = match speaker {
            Speaker::User => pointing::said(&self.text, is_final),
            Speaker::Model => &self.text,
        };
        (!text.trim().is_empty()).then(|| Caption {
            speaker,
            text: text.to_owned(),
            is_final,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caption(speaker: Speaker, text: &str, is_final: bool) -> Option<Caption> {
        Some(Caption {
            speaker,
            text: text.to_owned(),
            is_final,
        })
    }

    #[test]
    fn fragments_build_up_one_line_for_each_speaker() {
        let mut captions = Captions::default();

        assert_eq!(
            captions.hear(Speaker::User, "show me ", false),
            caption(Speaker::User, "show me ", false)
        );
        assert_eq!(
            captions.hear(Speaker::Model, "Here", false),
            caption(Speaker::Model, "Here", false)
        );
        assert_eq!(
            captions.hear(Speaker::User, "a guide", true),
            caption(Speaker::User, "show me a guide", true)
        );
        assert_eq!(
            captions.hear(Speaker::Model, " it is.", false),
            caption(Speaker::Model, "Here it is.", false)
        );
        assert_eq!(
            captions.hear(Speaker::Model, "", true),
            caption(Speaker::Model, "Here it is.", true)
        );
    }

    #[test]
    fn utterances_of_one_answer_share_a_line_and_the_next_answer_starts_a_new_one() {
        let mut captions = Captions::default();
        captions.hear(Speaker::User, "show me a guide", true);
        captions.hear(Speaker::Model, "Writing a guide.\n", false);
        captions.hear(Speaker::Model, "", true);

        assert_eq!(
            captions.hear(Speaker::Model, "One moment.", false),
            caption(Speaker::Model, "Writing a guide. One moment.", false)
        );
        captions.hear(Speaker::Model, "", true);

        captions.new_subject();
        assert_eq!(
            captions.hear(Speaker::Model, "There it is.", true),
            caption(Speaker::Model, "There it is.", true)
        );

        assert_eq!(
            captions.hear(Speaker::User, "thanks", true),
            caption(Speaker::User, "thanks", true)
        );
        assert_eq!(
            captions.hear(Speaker::Model, "Any time.", true),
            caption(Speaker::Model, "Any time.", true)
        );
    }

    #[test]
    fn a_line_that_was_cut_off_is_settled_and_not_added_to() {
        let mut captions = Captions::default();
        captions.hear(Speaker::Model, "Let me tell you a long", false);

        assert_eq!(
            captions.cut_off(),
            caption(Speaker::Model, "Let me tell you a long", true)
        );
        assert_eq!(
            captions.hear(Speaker::Model, "Sure.", false),
            caption(Speaker::Model, "Sure.", false)
        );
    }

    #[test]
    fn a_sentence_said_in_passing_is_replaced_by_what_is_said_next() {
        let mut captions = Captions::default();
        captions.hear(Speaker::User, "show me a guide", true);
        captions.hear(Speaker::Model, "Putting up a guide.", false);
        captions.hear(Speaker::Model, "", true);

        // The whole utterance arrives, final fragment included, and then ends as interrupted.
        assert_eq!(
            captions.hear(Speaker::Model, "One moment.", false),
            caption(Speaker::Model, "Putting up a guide. One moment.", false)
        );
        assert_eq!(
            captions.hear(Speaker::Model, "", true),
            caption(Speaker::Model, "Putting up a guide. One moment.", true)
        );
        assert_eq!(
            captions.cut_off(),
            None,
            "the line was settled by its last fragment, and is not sent twice"
        );

        assert_eq!(
            captions.hear(Speaker::Model, "It is being written now.", false),
            caption(Speaker::Model, "It is being written now.", false)
        );
    }

    #[test]
    fn a_passage_about_pointing_is_never_shown_however_it_comes_back() {
        const PASSAGE: &str = "<pointing>Just before saying this, the person pointed at x 0.80, \
            y 0.10 of the screen, where the screen is empty.</pointing>";
        let mut captions = Captions::default();

        let earlier = PASSAGE.replace(
            "Just before saying this,",
            "Some time before saying this, and before an earlier line,",
        );
        for line in [
            format!("{PASSAGE}\nmake this bigger"),
            format!("{earlier}\nmake this bigger"),
            format!(" {PASSAGE}\nmake this bigger"),
            format!("{PASSAGE} make this bigger"),
            format!("\n{earlier}  make this bigger"),
        ] {
            assert_eq!(
                captions.hear(Speaker::User, &line, true),
                caption(Speaker::User, "make this bigger", true),
                "{line:?}"
            );

            let shown: Vec<String> = line
                .char_indices()
                .map(|(at, letter)| (&line[at..at + letter.len_utf8()], at + 1 == line.len()))
                .filter_map(|(fragment, last)| captions.hear(Speaker::User, fragment, last))
                .map(|caption| caption.text)
                .collect();
            assert_eq!(shown.first().map(String::as_str), Some("m"), "{shown:?}");
            assert_eq!(shown.last().map(String::as_str), Some("make this bigger"));
        }

        // Someone who types the tag themselves has said it, and so has one who means less by it.
        let typed = "<pointing>that</pointing> make it bigger";
        assert_eq!(captions.hear(Speaker::User, "<point", false), None);
        assert_eq!(
            captions.hear(Speaker::User, "ing>that</pointing> make it bigger", true),
            caption(Speaker::User, typed, true)
        );
        assert_eq!(
            captions.hear(Speaker::User, "<", true),
            caption(Speaker::User, "<", true)
        );
        assert_eq!(
            captions.hear(Speaker::Model, "<pointing>", false),
            caption(Speaker::Model, "<pointing>", false)
        );
    }

    #[test]
    fn a_blank_line_is_not_shown() {
        let mut captions = Captions::default();

        assert_eq!(captions.hear(Speaker::Model, "\n\n", false), None);
        assert_eq!(captions.hear(Speaker::Model, "", true), None);
        assert_eq!(captions.cut_off(), None);
    }
}
