//! The DAP wire format: a header part (`Content-Length: N`, other headers
//! ignored) terminated by an empty line (`\r\n\r\n`), then `N` bytes of
//! UTF-8 JSON.

use std::io::{self, BufRead, Write};

use serde_json::Value;

/// Largest message body accepted (guards against a garbled header).
pub const MAX_BODY: usize = 64 * 1024 * 1024;

/// Writes `msg` with its header and flushes.
pub fn write_message(w: &mut dyn Write, msg: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(msg).map_err(io::Error::other)?;
    write!(w, "Content-Length: {}\r\n\r\n", body.len())?;
    w.write_all(&body)?;
    w.flush()
}

/// Reads the next message. `Ok(None)` at a clean end of the stream (before
/// any header byte); a stream that ends inside a message, a missing or bad
/// `Content-Length` and a body that is not JSON are errors.
pub fn read_message(r: &mut dyn BufRead) -> io::Result<Option<Value>> {
    let mut length: Option<usize> = None;
    let mut line = Vec::new();
    let mut first = true;
    let mut saw_header = false;
    loop {
        line.clear();
        let n = r.read_until(b'\n', &mut line)?;
        if n == 0 {
            if first {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "stream ended inside a header",
            ));
        }
        first = false;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            if length.is_some() {
                break;
            }
            if saw_header {
                return Err(bad("header without Content-Length".into()));
            }
            // Blank lines before a header are tolerated.
            first = true;
            continue;
        }
        saw_header = true;
        if let Some((name, value)) = text.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let n: usize = value
                .trim()
                .parse()
                .map_err(|_| bad(format!("bad Content-Length: {}", value.trim())))?;
            if n > MAX_BODY {
                return Err(bad(format!("message of {n} bytes is too large")));
            }
            length = Some(n);
        }
    }
    let n = length.expect("loop exits with a length");
    let mut body = vec![0; n];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| bad(format!("message is not JSON: {e}")))
}

fn bad(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufReader, Cursor, Read};

    #[test]
    fn round_trip_several_messages() {
        let mut buf = Vec::new();
        let a = json!({"seq": 1, "type": "request", "command": "initialize"});
        let b =
            json!({"seq": 2, "type": "event", "event": "output", "body": {"output": "héllo\n"}});
        write_message(&mut buf, &a).unwrap();
        write_message(&mut buf, &b).unwrap();
        let text = String::from_utf8(buf.clone()).unwrap();
        assert!(text.starts_with("Content-Length: "));
        let mut r = Cursor::new(buf);
        assert_eq!(read_message(&mut r).unwrap(), Some(a));
        assert_eq!(read_message(&mut r).unwrap(), Some(b));
        assert_eq!(read_message(&mut r).unwrap(), None);
    }

    #[test]
    fn length_counts_bytes_not_chars() {
        let mut buf = Vec::new();
        write_message(&mut buf, &json!({"s": "äöü€"})).unwrap();
        let text = String::from_utf8(buf).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let n: usize = head.trim_start_matches("Content-Length: ").parse().unwrap();
        assert_eq!(n, body.len());
        assert!(n > body.chars().count());
    }

    #[test]
    fn extra_headers_and_case_are_accepted() {
        let raw = "content-length: 2\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n{}";
        let mut r = Cursor::new(raw.as_bytes().to_vec());
        assert_eq!(read_message(&mut r).unwrap(), Some(json!({})));
    }

    /// Delivers its bytes one at a time, like a slow pipe.
    struct Trickle(Vec<u8>, usize);
    impl Read for Trickle {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.1 >= self.0.len() || out.is_empty() {
                return Ok(0);
            }
            out[0] = self.0[self.1];
            self.1 += 1;
            Ok(1)
        }
    }

    #[test]
    fn messages_split_across_reads() {
        let mut buf = Vec::new();
        write_message(&mut buf, &json!({"a": [1, 2, 3]})).unwrap();
        write_message(&mut buf, &json!({"b": true})).unwrap();
        let mut r = BufReader::with_capacity(3, Trickle(buf, 0));
        assert_eq!(read_message(&mut r).unwrap(), Some(json!({"a": [1, 2, 3]})));
        assert_eq!(read_message(&mut r).unwrap(), Some(json!({"b": true})));
        assert_eq!(read_message(&mut r).unwrap(), None);
    }

    #[test]
    fn broken_input_is_an_error() {
        for raw in [
            "Content-Length: 10\r\n\r\n{}",
            "Content-Length: x\r\n\r\n{}",
            "Content-Length: 3\r\n\r\nabc",
            "Content-Length: 2\r\n",
            "X-Other: 1\r\n\r\n",
        ] {
            let mut r = Cursor::new(raw.as_bytes().to_vec());
            assert!(read_message(&mut r).is_err(), "{raw:?}");
        }
    }
}
