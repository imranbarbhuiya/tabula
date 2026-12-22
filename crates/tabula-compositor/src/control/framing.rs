use std::mem;

/// Cuts a byte stream into lines, giving up on a line that grows past a limit.
pub(super) struct LineBuffer {
    limit: usize,
    partial: Vec<u8>,
    /// The line being read was already reported as too long; skip to its end.
    skipping: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Line {
    Complete(Vec<u8>),
    /// Reported once, as soon as a line exceeds the limit. The rest of that line is dropped.
    TooLong,
}

impl LineBuffer {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            partial: Vec::new(),
            skipping: false,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Line> {
        let mut lines = Vec::new();
        for chunk in bytes.split_inclusive(|byte| *byte == b'\n') {
            let (body, ended) = match chunk.split_last() {
                Some((b'\n', body)) => (body, true),
                _ => (chunk, false),
            };

            if !self.skipping {
                if self.partial.len() + body.len() > self.limit {
                    self.partial = Vec::new();
                    self.skipping = true;
                    lines.push(Line::TooLong);
                } else {
                    self.partial.extend_from_slice(body);
                }
            }
            if ended {
                if self.skipping {
                    self.skipping = false;
                } else {
                    lines.push(Line::Complete(mem::take(&mut self.partial)));
                }
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(line: &str) -> Line {
        Line::Complete(line.as_bytes().to_vec())
    }

    #[test]
    fn lines_come_out_whole_however_the_bytes_arrive() {
        let mut buffer = LineBuffer::new(16);
        assert_eq!(
            buffer.push(b"one\ntwo\nth"),
            [complete("one"), complete("two")]
        );
        assert_eq!(buffer.push(b"r"), []);
        assert_eq!(buffer.push(b"ee\n\n"), [complete("three"), complete("")]);
    }

    #[test]
    fn a_line_at_the_limit_is_kept() {
        let mut buffer = LineBuffer::new(4);
        assert_eq!(buffer.push(b"abcd\n"), [complete("abcd")]);
        assert_eq!(buffer.push(b"ab"), []);
        assert_eq!(buffer.push(b"cd\n"), [complete("abcd")]);
    }

    #[test]
    fn a_line_past_the_limit_is_reported_once_and_skipped() {
        let mut buffer = LineBuffer::new(4);
        assert_eq!(buffer.push(b"abcde"), [Line::TooLong]);
        assert_eq!(buffer.push(b"fghij"), []);
        assert_eq!(buffer.push(b"klm\nok\n"), [complete("ok")]);

        assert_eq!(
            buffer.push(b"abc\nabcdefgh\nabc\n"),
            [complete("abc"), Line::TooLong, complete("abc")]
        );
    }
}
