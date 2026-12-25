//! Reading one push from a stream that the client may keep open until it has the report.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-pack> (Reference Update Request and
//! Packfile Transfer)

use crate::error::ServerError;
use arks_pack::PackEnd;
use arks_protocol::{Packet, ProtocolError, decode_packet};
use arks_store::ObjectFormat;
use std::io::Read;

/// The commands of a push, its options and its pack, and nothing after them.
///
/// A pack is there when a command gives a ref a value. When the stream ends early, or when
/// what comes is no pack, this returns what has arrived.
pub(crate) fn read_push(
    from: &mut impl Read,
    format: ObjectFormat,
) -> Result<Vec<u8>, ServerError> {
    let mut body = Body {
        from,
        bytes: Vec::new(),
        at: 0,
    };
    let (mut has_pack, mut has_options) = (false, false);
    while let Some(line) = body.line()? {
        let (command, capabilities) = match line.iter().position(|b| *b == 0) {
            Some(end) => (&line[..end], &line[end + 1..]),
            None => (&line[..], &[][..]),
        };
        let new = command.split(|b| *b == b' ').nth(1).unwrap_or_default();
        has_pack |= command.split(|b| *b == b' ').count() > 2 && new.iter().any(|b| *b != b'0');
        has_options |= capabilities
            .split(|b| b.is_ascii_whitespace())
            .any(|c| c == b"push-options");
    }
    while has_options && body.line()?.is_some() {}
    let start = body.at;
    let mut pack = PackEnd::new(format);
    if has_pack {
        body.at = loop {
            match pack.find(&body.bytes[start..]) {
                Ok(Some(length)) => break start + length,
                Ok(None) if body.more()? => {}
                Ok(None) | Err(_) => break body.bytes.len(),
            }
        };
    }
    body.bytes.truncate(body.at);
    Ok(body.bytes)
}

struct Body<'a, R> {
    from: &'a mut R,
    bytes: Vec<u8>,
    /// Up to here the push is read.
    at: usize,
}

impl<R: Read> Body<'_, R> {
    /// Read what is there; false at the end of the stream.
    fn more(&mut self) -> Result<bool, ServerError> {
        let mut part = [0; 64 * 1024];
        let n = self.from.read(&mut part)?;
        self.bytes.extend_from_slice(&part[..n]);
        Ok(n > 0)
    }

    /// The next line, or `None` after a flush packet or at the end of the stream.
    fn line(&mut self) -> Result<Option<Vec<u8>>, ServerError> {
        loop {
            match decode_packet(&self.bytes[self.at..]) {
                Ok((packet, length)) => {
                    self.at += length;
                    return Ok(match packet {
                        Packet::Data(line) => Some(line),
                        Packet::Flush => None,
                        Packet::Delim | Packet::ResponseEnd => Some(Vec::new()),
                    });
                }
                Err(ProtocolError::Truncated) if self.more()? => {}
                Err(ProtocolError::Truncated) => {
                    self.at = self.bytes.len();
                    return Ok(None);
                }
                Err(e) => return Err(ServerError::Protocol(e.to_string())),
            }
        }
    }
}
