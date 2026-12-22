use crate::ModelError;

/// Splits a server-sent event stream into the data payload of each event.
/// Event names are not kept, because every payload names its own type.
#[derive(Debug, Default)]
pub(super) struct Frames {
    pending: Vec<u8>,
    data: Option<String>,
}

impl Frames {
    /// Takes the next bytes of the body, split anywhere, and returns the
    /// events they complete.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, ModelError> {
        self.pending.extend_from_slice(chunk);
        let mut events = Vec::new();
        let mut consumed = 0;
        while let Some(length) = self.pending[consumed..].iter().position(|&b| b == b'\n') {
            let line = &self.pending[consumed..consumed + length];
            consumed += length + 1;
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                events.extend(self.data.take());
                continue;
            }
            let line = str::from_utf8(line)
                .map_err(|_| ModelError::MalformedStream("a line is not valid UTF-8".to_owned()))?;
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            if field == "data" {
                let value = value.strip_prefix(' ').unwrap_or(value);
                match &mut self.data {
                    Some(data) => {
                        data.push('\n');
                        data.push_str(value);
                    }
                    None => self.data = Some(value.to_owned()),
                }
            }
        }
        self.pending.drain(..consumed);
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(chunks: &[&str]) -> Vec<String> {
        let mut frames = Frames::default();
        chunks
            .iter()
            .flat_map(|chunk| frames.push(chunk.as_bytes()).unwrap())
            .collect()
    }

    #[test]
    fn an_event_is_complete_at_its_blank_line() {
        assert_eq!(
            events(&["event: ping\ndata: {\"type\": \"ping\"}\n", "\n"]),
            [r#"{"type": "ping"}"#]
        );
        assert!(events(&["event: ping\ndata: {\"type\": \"ping\"}\n"]).is_empty());
    }

    #[test]
    fn comments_and_other_fields_carry_no_event() {
        assert_eq!(
            events(&[": keep-alive\n\nid: 7\nretry: 100\n\ndata: a\n\n"]),
            ["a"]
        );
    }

    #[test]
    fn data_lines_of_one_event_are_joined_and_crlf_is_accepted() {
        assert_eq!(
            events(&["data: a\r\ndata:b\r\n\r\ndata\r\n\r\n"]),
            ["a\nb", ""]
        );
    }

    #[test]
    fn a_character_split_across_chunks_survives() {
        let bytes = "data: 72°F\n\n".as_bytes();
        let mut frames = Frames::default();
        let mut events = Vec::new();
        for byte in bytes {
            events.extend(frames.push(&[*byte]).unwrap());
        }
        assert_eq!(events, ["72°F"]);
    }

    #[test]
    fn invalid_utf8_is_a_malformed_stream() {
        let error = Frames::default().push(b"data: \xff\n\n").unwrap_err();
        assert!(matches!(error, ModelError::MalformedStream(_)));
    }
}
