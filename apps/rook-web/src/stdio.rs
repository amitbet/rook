//! Bytes the C side writes to stdout or stderr, cut into whole lines for
//! the browser console ([`crate`]'s `wasi` module feeds it). Bytes are
//! kept until their line ends, so a character split across two writes
//! (or two buffers of one write) comes out whole; a line that never ends
//! is let out once it's [`LONGEST`] bytes long.

/// The longest line held back waiting for its end, in bytes.
pub const LONGEST: usize = 4096;

#[derive(Debug, Default)]
pub struct Lines {
    pending: Vec<u8>,
}

impl Lines {
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Add `bytes`; the lines they finish, without their line breaks.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            out.push(text(&line[..line.len() - 1]));
        }
        if self.pending.len() >= LONGEST {
            // Cut where a character starts, so it isn't split.
            let mut cut = LONGEST;
            while cut > 0 && (self.pending[cut] & 0xC0) == 0x80 {
                cut -= 1;
            }
            let cut = if cut == 0 { LONGEST } else { cut };
            let line: Vec<u8> = self.pending.drain(..cut).collect();
            out.push(text(&line));
        }
        out
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches('\r')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_lines_and_split_characters() {
        let mut lines = Lines::default();
        let e = "é".as_bytes();
        assert!(lines.push(b"caf").is_empty());
        assert!(lines.push(&e[..1]).is_empty());
        assert_eq!(
            lines.push(&[&e[1..], b"\nnext\r\nrest"].concat()),
            ["café", "next"]
        );
        assert_eq!(lines.push(b"\n"), ["rest"]);
    }

    #[test]
    fn an_endless_line_comes_out_in_pieces() {
        let mut lines = Lines::default();
        let long = "é".repeat(LONGEST);
        let out = lines.push(long.as_bytes());
        assert_eq!(out.len(), 1);
        assert!(out[0].len() <= LONGEST && !out[0].contains('\u{FFFD}'));
    }
}
