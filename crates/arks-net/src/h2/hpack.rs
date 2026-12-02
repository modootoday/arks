use super::MAX_HPACK_TABLE_SIZE;
use std::collections::VecDeque;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// RFC 7541 HPACK Static Table (Appendix A, 61 entries)
// ---------------------------------------------------------------------------

const HPACK_STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

// ---------------------------------------------------------------------------
// RFC 7541 Appendix B Canonical Huffman Code Table (symbols 0..=255 + EOS 256)
// ---------------------------------------------------------------------------

pub(super) const HUFFMAN_TABLE: [(u32, u8); 257] = [
    (0x1ff8, 13),
    (0x7fffd8, 23),
    (0xfffffe2, 28),
    (0xfffffe3, 28),
    (0xfffffe4, 28),
    (0xfffffe5, 28),
    (0xfffffe6, 28),
    (0xfffffe7, 28),
    (0xfffffe8, 28),
    (0xffffea, 24),
    (0x3ffffffc, 30),
    (0xfffffe9, 28),
    (0xfffffea, 28),
    (0x3ffffffd, 30),
    (0xfffffeb, 28),
    (0xfffffec, 28),
    (0xfffffed, 28),
    (0xfffffee, 28),
    (0xfffffef, 28),
    (0xffffff0, 28),
    (0xffffff1, 28),
    (0xffffff2, 28),
    (0x3ffffffe, 30),
    (0xffffff3, 28),
    (0xffffff4, 28),
    (0xffffff5, 28),
    (0xffffff6, 28),
    (0xffffff7, 28),
    (0xffffff8, 28),
    (0xffffff9, 28),
    (0xffffffa, 28),
    (0xffffffb, 28),
    (0x14, 6),
    (0x3f8, 10),
    (0x3f9, 10),
    (0xffa, 12),
    (0x1ff9, 13),
    (0x15, 6),
    (0xf8, 8),
    (0x7fa, 11),
    (0x3fa, 10),
    (0x3fb, 10),
    (0xf9, 8),
    (0x7fb, 11),
    (0xfa, 8),
    (0x16, 6),
    (0x17, 6),
    (0x18, 6),
    (0x0, 5),
    (0x1, 5),
    (0x2, 5),
    (0x19, 6),
    (0x1a, 6),
    (0x1b, 6),
    (0x1c, 6),
    (0x1d, 6),
    (0x1e, 6),
    (0x1f, 6),
    (0x5c, 7),
    (0xfb, 8),
    (0x7ffc, 15),
    (0x20, 6),
    (0xffb, 12),
    (0x3fc, 10),
    (0x1ffa, 13),
    (0x21, 6),
    (0x5d, 7),
    (0x5e, 7),
    (0x5f, 7),
    (0x60, 7),
    (0x61, 7),
    (0x62, 7),
    (0x63, 7),
    (0x64, 7),
    (0x65, 7),
    (0x66, 7),
    (0x67, 7),
    (0x68, 7),
    (0x69, 7),
    (0x6a, 7),
    (0x6b, 7),
    (0x6c, 7),
    (0x6d, 7),
    (0x6e, 7),
    (0x6f, 7),
    (0x70, 7),
    (0x71, 7),
    (0x72, 7),
    (0xfc, 8),
    (0x73, 7),
    (0xfd, 8),
    (0x1ffb, 13),
    (0x7fff0, 19),
    (0x1ffc, 13),
    (0x3ffc, 14),
    (0x22, 6),
    (0x7ffd, 15),
    (0x3, 5),
    (0x23, 6),
    (0x4, 5),
    (0x24, 6),
    (0x5, 5),
    (0x25, 6),
    (0x26, 6),
    (0x27, 6),
    (0x6, 5),
    (0x74, 7),
    (0x75, 7),
    (0x28, 6),
    (0x29, 6),
    (0x2a, 6),
    (0x7, 5),
    (0x2b, 6),
    (0x76, 7),
    (0x2c, 6),
    (0x8, 5),
    (0x9, 5),
    (0x2d, 6),
    (0x77, 7),
    (0x78, 7),
    (0x79, 7),
    (0x7a, 7),
    (0x7b, 7),
    (0x7ffe, 15),
    (0x7fc, 11),
    (0x3ffd, 14),
    (0x1ffd, 13),
    (0xffffffc, 28),
    (0xfffe6, 20),
    (0x3fffd2, 22),
    (0xfffe7, 20),
    (0xfffe8, 20),
    (0x3fffd3, 22),
    (0x3fffd4, 22),
    (0x3fffd5, 22),
    (0x7fffd9, 23),
    (0x3fffd6, 22),
    (0x7fffda, 23),
    (0x7fffdb, 23),
    (0x7fffdc, 23),
    (0x7fffdd, 23),
    (0x7fffde, 23),
    (0xffffeb, 24),
    (0x7fffdf, 23),
    (0xffffec, 24),
    (0xffffed, 24),
    (0x3fffd7, 22),
    (0x7fffe0, 23),
    (0xffffee, 24),
    (0x7fffe1, 23),
    (0x7fffe2, 23),
    (0x7fffe3, 23),
    (0x7fffe4, 23),
    (0x1fffdc, 21),
    (0x3fffd8, 22),
    (0x7fffe5, 23),
    (0x3fffd9, 22),
    (0x7fffe6, 23),
    (0x7fffe7, 23),
    (0xffffef, 24),
    (0x3fffda, 22),
    (0x1fffdd, 21),
    (0xfffe9, 20),
    (0x3fffdb, 22),
    (0x3fffdc, 22),
    (0x7fffe8, 23),
    (0x7fffe9, 23),
    (0x1fffde, 21),
    (0x7fffea, 23),
    (0x3fffdd, 22),
    (0x3fffde, 22),
    (0xfffff0, 24),
    (0x1fffdf, 21),
    (0x3fffdf, 22),
    (0x7fffeb, 23),
    (0x7fffec, 23),
    (0x1fffe0, 21),
    (0x1fffe1, 21),
    (0x3fffe0, 22),
    (0x1fffe2, 21),
    (0x7fffed, 23),
    (0x3fffe1, 22),
    (0x7fffee, 23),
    (0x7fffef, 23),
    (0xfffea, 20),
    (0x3fffe2, 22),
    (0x3fffe3, 22),
    (0x3fffe4, 22),
    (0x7ffff0, 23),
    (0x3fffe5, 22),
    (0x3fffe6, 22),
    (0x7ffff1, 23),
    (0x3ffffe0, 26),
    (0x3ffffe1, 26),
    (0xfffeb, 20),
    (0x7fff1, 19),
    (0x3fffe7, 22),
    (0x7ffff2, 23),
    (0x3fffe8, 22),
    (0x1ffffec, 25),
    (0x3ffffe2, 26),
    (0x3ffffe3, 26),
    (0x3ffffe4, 26),
    (0x7ffffde, 27),
    (0x7ffffdf, 27),
    (0x3ffffe5, 26),
    (0xfffff1, 24),
    (0x1ffffed, 25),
    (0x7fff2, 19),
    (0x1fffe3, 21),
    (0x3ffffe6, 26),
    (0x7ffffe0, 27),
    (0x7ffffe1, 27),
    (0x3ffffe7, 26),
    (0x7ffffe2, 27),
    (0xfffff2, 24),
    (0x1fffe4, 21),
    (0x1fffe5, 21),
    (0x3ffffe8, 26),
    (0x3ffffe9, 26),
    (0xffffffd, 28),
    (0x7ffffe3, 27),
    (0x7ffffe4, 27),
    (0x7ffffe5, 27),
    (0xfffec, 20),
    (0xfffff3, 24),
    (0xfffed, 20),
    (0x1fffe6, 21),
    (0x3fffe9, 22),
    (0x1fffe7, 21),
    (0x1fffe8, 21),
    (0x7ffff3, 23),
    (0x3fffea, 22),
    (0x3fffeb, 22),
    (0x1ffffee, 25),
    (0x1ffffef, 25),
    (0xfffff4, 24),
    (0xfffff5, 24),
    (0x3ffffea, 26),
    (0x7ffff4, 23),
    (0x3ffffeb, 26),
    (0x7ffffe6, 27),
    (0x3ffffec, 26),
    (0x3ffffed, 26),
    (0x7ffffe7, 27),
    (0x7ffffe8, 27),
    (0x7ffffe9, 27),
    (0x7ffffea, 27),
    (0x7ffffeb, 27),
    (0xffffffe, 28),
    (0x7ffffec, 27),
    (0x7ffffed, 27),
    (0x7ffffee, 27),
    (0x7ffffef, 27),
    (0x7fffff0, 27),
    (0x3ffffee, 26),
    (0x3fffffff, 30), // EOS (256)
];

#[derive(Clone, Copy)]
struct HuffmanNode {
    children: [u16; 2],
    symbol: u16, // 0..=255 for byte, 256 for EOS, u16::MAX for internal node
}

fn huffman_trie() -> &'static [HuffmanNode] {
    static TRIE: OnceLock<Vec<HuffmanNode>> = OnceLock::new();
    TRIE.get_or_init(|| {
        let mut nodes = vec![HuffmanNode {
            children: [0, 0],
            symbol: u16::MAX,
        }];
        for (sym, &(code, len)) in HUFFMAN_TABLE.iter().enumerate() {
            let mut cur = 0usize;
            for bit_pos in (0..len).rev() {
                let bit = ((code >> bit_pos) & 1) as usize;
                let mut next = usize::from(nodes[cur].children[bit]);
                if next == 0 {
                    next = nodes.len();
                    nodes.push(HuffmanNode {
                        children: [0, 0],
                        symbol: u16::MAX,
                    });
                    nodes[cur].children[bit] = next as u16;
                }
                cur = next;
            }
            nodes[cur].symbol = sym as u16;
        }
        nodes
    })
}

/// Decode an RFC 7541 Appendix B Huffman-encoded byte slice.
pub fn huffman_decode(encoded: &[u8]) -> Result<Vec<u8>, String> {
    let trie = huffman_trie();
    let mut out = Vec::with_capacity(encoded.len() * 2);
    let mut node_idx = 0usize;
    let mut pending_bits = 0u8;
    let mut pending_all_ones = true;

    for &byte in encoded {
        for shift in (0..8).rev() {
            let bit = ((byte >> shift) & 1) as usize;
            let next = usize::from(trie[node_idx].children[bit]);
            if next == 0 {
                return Err("invalid HPACK Huffman code sequence".into());
            }
            node_idx = next;
            pending_bits = pending_bits.saturating_add(1);
            if bit == 0 {
                pending_all_ones = false;
            }
            let sym = trie[node_idx].symbol;
            if sym != u16::MAX {
                if sym == 256 {
                    return Err("HPACK Huffman string contains EOS symbol".into());
                }
                out.push(sym as u8);
                node_idx = 0;
                pending_bits = 0;
                pending_all_ones = true;
            }
        }
    }
    if pending_bits > 0 && (!pending_all_ones || pending_bits > 7) {
        return Err("invalid HPACK Huffman padding".into());
    }
    Ok(out)
}

/// Encode bytes with the RFC 7541 Appendix B canonical Huffman table (padded with 1-bits).
pub fn huffman_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut acc: u64 = 0;
    let mut nbits: u8 = 0;
    for &b in input {
        let (code, len) = HUFFMAN_TABLE[usize::from(b)];
        acc = (acc << len) | u64::from(code);
        nbits += len;
        while nbits >= 8 {
            nbits -= 8;
            out.push(((acc >> nbits) & 0xff) as u8);
        }
    }
    if nbits > 0 {
        let pad = 8 - nbits;
        let last = ((acc << pad) | ((1u64 << pad) - 1)) & 0xff;
        out.push(last as u8);
    }
    out
}

/// Encode an HPACK integer with an `N`-bit prefix (RFC 7541 §5.1).
pub fn hpack_encode_int(out: &mut Vec<u8>, prefix_bits: u8, prefix_flags: u8, value: usize) {
    let max_prefix = (1usize << prefix_bits) - 1;
    if value < max_prefix {
        out.push(prefix_flags | (value as u8));
        return;
    }
    out.push(prefix_flags | (max_prefix as u8));
    let mut rem = value - max_prefix;
    while rem >= 128 {
        out.push(((rem & 0x7f) as u8) | 0x80);
        rem >>= 7;
    }
    out.push(rem as u8);
}

/// Decode an HPACK integer with an `N`-bit prefix (RFC 7541 §5.1).
pub fn hpack_decode_int(input: &[u8], pos: &mut usize, prefix_bits: u8) -> Result<usize, String> {
    if *pos >= input.len() {
        return Err("truncated HPACK integer".into());
    }
    let max_prefix = (1usize << prefix_bits) - 1;
    let first = usize::from(input[*pos]) & max_prefix;
    *pos += 1;
    if first < max_prefix {
        return Ok(first);
    }
    let mut value = first;
    let mut shift = 0u32;
    loop {
        if *pos >= input.len() {
            return Err("truncated HPACK multi-byte integer".into());
        }
        let b = input[*pos];
        *pos += 1;
        if shift >= 28 {
            return Err("HPACK integer overflow".into());
        }
        let add = usize::from(b & 0x7f) << shift;
        value = value
            .checked_add(add)
            .ok_or_else(|| "HPACK integer overflow".to_string())?;
        if b & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

fn hpack_decode_string(input: &[u8], pos: &mut usize) -> Result<String, String> {
    if *pos >= input.len() {
        return Err("truncated HPACK string length".into());
    }
    let huffman = (input[*pos] & 0x80) != 0;
    let len = hpack_decode_int(input, pos, 7)?;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| "HPACK string length overflow".to_string())?;
    if end > input.len() {
        return Err("truncated HPACK string bytes".into());
    }
    let raw = &input[*pos..end];
    *pos = end;
    let bytes = if huffman {
        huffman_decode(raw)?
    } else {
        raw.to_vec()
    };
    String::from_utf8(bytes).map_err(|_| "HPACK header string is not valid UTF-8".into())
}

fn hpack_encode_string(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    hpack_encode_int(out, 7, 0x00, bytes.len());
    out.extend_from_slice(bytes);
}

/// Stateful RFC 7541 HPACK header block decoder with dynamic table support.
#[derive(Debug, Clone)]
pub struct HpackDecoder {
    dynamic: VecDeque<(String, String)>,
    size: usize,
    max_size: usize,
    protocol_max_size: usize,
}

impl HpackDecoder {
    pub fn new(max_size: usize) -> Self {
        let cap = max_size.min(MAX_HPACK_TABLE_SIZE);
        Self {
            dynamic: VecDeque::new(),
            size: 0,
            max_size: cap,
            protocol_max_size: cap,
        }
    }

    pub fn set_protocol_max_size(&mut self, max_size: usize) {
        let cap = max_size.min(MAX_HPACK_TABLE_SIZE);
        self.protocol_max_size = cap;
        if self.max_size > cap {
            self.max_size = cap;
            self.evict();
        }
    }

    fn lookup(&self, index: usize) -> Result<(String, String), String> {
        if index == 0 {
            return Err("HPACK index 0 is invalid".into());
        }
        if index <= HPACK_STATIC_TABLE.len() {
            let (k, v) = HPACK_STATIC_TABLE[index - 1];
            return Ok((k.to_string(), v.to_string()));
        }
        let dyn_idx = index - HPACK_STATIC_TABLE.len() - 1;
        self.dynamic
            .get(dyn_idx)
            .cloned()
            .ok_or_else(|| format!("HPACK index {index} out of range"))
    }

    fn insert(&mut self, name: String, value: String) {
        let entry_size = name.len() + value.len() + 32;
        if entry_size > self.max_size {
            self.dynamic.clear();
            self.size = 0;
            return;
        }
        self.dynamic.push_front((name, value));
        self.size += entry_size;
        self.evict();
    }

    fn evict(&mut self) {
        while self.size > self.max_size {
            let Some((k, v)) = self.dynamic.pop_back() else {
                self.size = 0;
                break;
            };
            self.size = self.size.saturating_sub(k.len() + v.len() + 32);
        }
    }

    /// Decode an HPACK header block fragment into `(name, value)` pairs.
    pub fn decode_block(&mut self, block: &[u8]) -> Result<Vec<(String, String)>, String> {
        let mut headers = Vec::new();
        let mut pos = 0usize;
        let mut saw_header = false;
        while pos < block.len() {
            let first = block[pos];
            if first & 0x80 != 0 {
                // Indexed Header Field Representation (RFC 7541 §6.1).
                let idx = hpack_decode_int(block, &mut pos, 7)?;
                let (k, v) = self.lookup(idx)?;
                headers.push((k, v));
                saw_header = true;
            } else if first & 0xc0 == 0x40 {
                // Literal Header Field with Incremental Indexing (RFC 7541 §6.2.1).
                let idx = hpack_decode_int(block, &mut pos, 6)?;
                let name = if idx == 0 {
                    hpack_decode_string(block, &mut pos)?
                } else {
                    self.lookup(idx)?.0
                };
                let value = hpack_decode_string(block, &mut pos)?;
                self.insert(name.clone(), value.clone());
                headers.push((name, value));
                saw_header = true;
            } else if first & 0xe0 == 0x20 {
                // Dynamic Table Size Update (RFC 7541 §6.3).
                if saw_header {
                    return Err("HPACK dynamic table size update after header field".into());
                }
                let new_max = hpack_decode_int(block, &mut pos, 5)?;
                if new_max > self.protocol_max_size {
                    return Err(format!(
                        "HPACK dynamic table size {new_max} exceeds limit {}",
                        self.protocol_max_size
                    ));
                }
                self.max_size = new_max;
                self.evict();
            } else {
                // Literal Header Field without Indexing (§6.2.2) or Never Indexed (§6.2.3).
                let idx = hpack_decode_int(block, &mut pos, 4)?;
                let name = if idx == 0 {
                    hpack_decode_string(block, &mut pos)?
                } else {
                    self.lookup(idx)?.0
                };
                let value = hpack_decode_string(block, &mut pos)?;
                headers.push((name, value));
                saw_header = true;
            }
            if headers.len() > 512 {
                return Err("HTTP/2 header list exceeds 512 entries".into());
            }
        }
        Ok(headers)
    }
}

/// Stateless RFC 7541 HPACK encoder using static-table exact/name indexing + literal fields.
#[derive(Debug, Default, Clone)]
pub struct HpackEncoder;

impl HpackEncoder {
    pub fn new() -> Self {
        Self
    }

    /// Encode header `(name, value)` pairs into an RFC 7541 header block.
    pub fn encode_block(&self, headers: &[(String, String)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(headers.len() * 24);
        for (name, value) in headers {
            let lower = name.to_ascii_lowercase();
            // Exact static match -> Indexed Header Field (1xxxxxxx).
            if let Some(pos) = HPACK_STATIC_TABLE
                .iter()
                .position(|&(k, v)| k == lower && v == value.as_str())
            {
                hpack_encode_int(&mut out, 7, 0x80, pos + 1);
                continue;
            }
            let never_index = matches!(
                lower.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
            );
            let prefix_flag = if never_index { 0x10 } else { 0x00 };
            if let Some(pos) = HPACK_STATIC_TABLE.iter().position(|&(k, _)| k == lower) {
                hpack_encode_int(&mut out, 4, prefix_flag, pos + 1);
                hpack_encode_string(&mut out, value);
            } else {
                out.push(prefix_flag);
                hpack_encode_string(&mut out, &lower);
                hpack_encode_string(&mut out, value);
            }
        }
        out
    }
}
