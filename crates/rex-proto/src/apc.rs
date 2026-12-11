//! Split Rex's own messages out of a terminal stream.
//!
//! After the snapshot, a terminal stream is the program's output with Rex
//! messages placed between sequences: `ESC _ rex1;<nonce>;<json> ESC \`.
//! Only messages whose nonce matches the data WELCOME are Rex's; anything
//! else that looks like one was printed by a program and is passed through.

use serde::Deserialize;

const PREFIX: &[u8] = b"\x1b_rex1;";
const TERMINATOR: &[u8] = b"\x1b\\";
/// Hold at most this many bytes waiting for a terminator. Rex messages are
/// small JSON objects; a longer candidate cannot be one of ours.
const MAX_MESSAGE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RexMessage {
    Resize {
        cols: u16,
        rows: u16,
        #[serde(default)]
        cell_width_px: u32,
        #[serde(default)]
        cell_height_px: u32,
        #[serde(default)]
        owner: Option<String>,
    },
    Theme {
        #[serde(default)]
        foreground: Option<String>,
        #[serde(default)]
        background: Option<String>,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        palette: Vec<String>,
        #[serde(default)]
        scheme: Option<String>,
    },
    ChildExited {
        #[serde(default)]
        exit_code: Option<i64>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    /// Bytes for the terminal emulator.
    Output(Vec<u8>),
    Rex(RexMessage),
}

pub struct Splitter {
    nonce: Vec<u8>,
    held: Vec<u8>,
}

impl Splitter {
    pub fn new(nonce: u64) -> Self {
        Self { nonce: nonce.to_string().into_bytes(), held: Vec::new() }
    }

    /// Split the next piece of the stream. Output order is preserved; bytes
    /// that might start a Rex message are held until the next call.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Segment> {
        let mut data = std::mem::take(&mut self.held);
        data.extend_from_slice(chunk);

        let mut out = Vec::new();
        let mut emit_from = 0;
        let mut i = 0;
        while let Some(off) = data[i..].iter().position(|&b| b == 0x1b) {
            let p = i + off;
            let rest = &data[p..];
            if rest.len() < PREFIX.len() {
                if PREFIX.starts_with(rest) {
                    // Possibly the start of a message split across pieces.
                    push_output(&mut out, &data[emit_from..p]);
                    self.held = data[p..].to_vec();
                    return out;
                }
                i = p + 1;
                continue;
            }
            if !rest.starts_with(PREFIX) {
                i = p + 1;
                continue;
            }
            let body_start = p + PREFIX.len();
            let Some(end) = find(&data[body_start..], TERMINATOR) else {
                if data.len() - p <= MAX_MESSAGE {
                    push_output(&mut out, &data[emit_from..p]);
                    self.held = data[p..].to_vec();
                    return out;
                }
                i = p + 1;
                continue;
            };
            let body = &data[body_start..body_start + end];
            let next = body_start + end + TERMINATOR.len();
            match body.iter().position(|&b| b == b';') {
                Some(semi) if body[..semi] == self.nonce[..] => {
                    push_output(&mut out, &data[emit_from..p]);
                    let msg = serde_json::from_slice(&body[semi + 1..]).unwrap_or_else(|e| {
                        tracing::warn!("unparseable rex1 message: {e}");
                        RexMessage::Unknown
                    });
                    out.push(Segment::Rex(msg));
                    emit_from = next;
                    i = next;
                }
                // Not ours: leave it in the output for the emulator.
                _ => i = p + 1,
            }
        }
        push_output(&mut out, &data[emit_from..]);
        out
    }
}

fn push_output(out: &mut Vec<Segment>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Some(Segment::Output(prev)) = out.last_mut() {
        prev.extend_from_slice(bytes);
    } else {
        out.push(Segment::Output(bytes.to_vec()));
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONCE: u64 = 12937927810112676684;

    fn msg(nonce: u64, json: &str) -> Vec<u8> {
        format!("\x1b_rex1;{nonce};{json}\x1b\\").into_bytes()
    }

    fn collect(chunks: &[&[u8]]) -> (Vec<u8>, Vec<RexMessage>) {
        let mut s = Splitter::new(NONCE);
        let (mut bytes, mut msgs) = (Vec::new(), Vec::new());
        for c in chunks {
            for seg in s.push(c) {
                match seg {
                    Segment::Output(b) => bytes.extend(b),
                    Segment::Rex(m) => msgs.push(m),
                }
            }
        }
        (bytes, msgs)
    }

    #[test]
    fn extracts_message_at_every_split_point() {
        let mut stream = b"before\x1b[31m".to_vec();
        stream.extend(msg(NONCE, r#"{"type":"resize","cols":80,"rows":24,"owner":null}"#));
        stream.extend(b"after");
        for cut in 0..=stream.len() {
            let (bytes, msgs) = collect(&[&stream[..cut], &stream[cut..]]);
            assert_eq!(bytes, b"before\x1b[31mafter", "cut at {cut}");
            assert_eq!(
                msgs,
                vec![RexMessage::Resize { cols: 80, rows: 24, cell_width_px: 0, cell_height_px: 0, owner: None }]
            );
        }
    }

    #[test]
    fn passes_through_wrong_nonce() {
        let fake = msg(1, r#"{"type":"child_exited","exit_code":0}"#);
        let (bytes, msgs) = collect(&[&fake]);
        assert_eq!(bytes, fake);
        assert!(msgs.is_empty());
    }

    #[test]
    fn unknown_type_is_skipped_not_fatal() {
        let (bytes, msgs) = collect(&[&msg(NONCE, r#"{"type":"future_thing","x":1}"#)]);
        assert!(bytes.is_empty());
        assert_eq!(msgs, vec![RexMessage::Unknown]);
    }

    #[test]
    fn unterminated_candidate_is_eventually_released() {
        let mut stream = b"\x1b_rex1;".to_vec();
        stream.extend(vec![b'x'; MAX_MESSAGE + 10]);
        let (bytes, msgs) = collect(&[&stream[..10], &stream[10..]]);
        assert_eq!(bytes, stream);
        assert!(msgs.is_empty());
    }
}
