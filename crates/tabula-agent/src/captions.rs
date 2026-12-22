use tabula_live::Speaker;
use tabula_shell::Caption;

/// Turns transcript fragments into captions, which carry a speaker's whole line so far.
///
/// What the model says in one go often comes as several utterances, with tool calls between
/// them. They are shown as one line, so that an utterance is not wiped off the screen by the
/// next one a moment later. The line starts afresh once the model answers something new: the
/// person has spoken, a notice was sent, or the model was cut off.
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

    /// The model was cut off in the middle of an utterance. Gives the caption that settles its
    /// line as it stands.
    pub(crate) fn cut_off(&mut self) -> Option<Caption> {
        self.model.stale = true;
        self.model.speaking = false;
        self.model.caption(Speaker::Model, true)
    }

    /// What the model says next answers something new.
    pub(crate) fn new_subject(&mut self) {
        self.model.stale = true;
    }
}

impl Line {
    fn caption(&self, speaker: Speaker, is_final: bool) -> Option<Caption> {
        (!self.text.trim().is_empty()).then(|| Caption {
            speaker,
            text: self.text.clone(),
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
    fn a_blank_line_is_not_shown() {
        let mut captions = Captions::default();

        assert_eq!(captions.hear(Speaker::Model, "\n\n", false), None);
        assert_eq!(captions.hear(Speaker::Model, "", true), None);
        assert_eq!(captions.cut_off(), None);
    }
}
