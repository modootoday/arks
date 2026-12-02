//! Pure-Rust ISO/IEC 18004 QR Code encoder (Byte mode `0100`, Versions 1–10,
//! Error Correction Level M) and strict-CSP inline SVG renderer (zero external
//! dependencies, zero inline `style="..."` attributes).

use std::fmt::Write as _;

/// Maximum Byte-mode payload length for Version 10 Error Correction Level M.
pub const MAX_QR_M_BYTES: usize = 213;

/// Encoded QR symbol matrix (`size = 17 + 4 * version`, row-major).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub version: u8,
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// Return module darkness at column `x`, row `y` (`false` if out of bounds).
    pub fn get(&self, x: usize, y: usize) -> bool {
        x < self.size && y < self.size && self.modules[y * self.size + x]
    }
}

/// `(version, ec_per_block, g1_blocks, g1_data, g2_blocks, g2_data)` (ISO/IEC 18004 Table 9, Level M).
#[derive(Clone, Copy)]
struct VersionSpec(u8, usize, usize, usize, usize, usize);

impl VersionSpec {
    const fn size(self) -> usize {
        17 + 4 * (self.0 as usize)
    }

    const fn total_data_cw(self) -> usize {
        self.2 * self.3 + self.4 * self.5
    }

    const fn total_cw(self) -> usize {
        self.total_data_cw() + (self.2 + self.4) * self.1
    }

    const fn char_count_bits(self) -> usize {
        if self.0 >= 10 { 16 } else { 8 }
    }

    const fn max_byte_capacity(self) -> usize {
        (self.total_data_cw() * 8 - 4 - self.char_count_bits()) / 8
    }
}

const VERSION_SPECS_M: [VersionSpec; 10] = [
    VersionSpec(1, 10, 1, 16, 0, 0),
    VersionSpec(2, 16, 1, 28, 0, 0),
    VersionSpec(3, 26, 1, 44, 0, 0),
    VersionSpec(4, 18, 2, 32, 0, 0),
    VersionSpec(5, 24, 2, 43, 0, 0),
    VersionSpec(6, 16, 4, 27, 0, 0),
    VersionSpec(7, 18, 4, 31, 0, 0),
    VersionSpec(8, 22, 2, 38, 2, 39),
    VersionSpec(9, 22, 3, 36, 2, 37),
    VersionSpec(10, 26, 4, 43, 1, 44),
];

/// ISO/IEC 18004 Annex E alignment pattern center coordinates (Versions 1–10).
fn alignment_centers(version: u8) -> &'static [usize] {
    match version {
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        10 => &[6, 28, 50],
        _ => &[],
    }
}

/// Multiply in GF(256) modulo `0x11d` (`x^8 + x^4 + x^3 + x^2 + 1`).
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    res
}

/// Reed-Solomon generator polynomial coefficients (excluding leading `1`) for `ec_len`.
fn rs_generator_poly(ec_len: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..ec_len {
        let mut next = vec![0u8; poly.len() + 1];
        for (j, &coef) in poly.iter().enumerate() {
            next[j] ^= coef;
            next[j + 1] ^= gf_mul(coef, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly.split_off(1)
}

fn rs_compute_ec(data: &[u8], gen_poly: &[u8]) -> Vec<u8> {
    let ec_len = gen_poly.len();
    let mut rem = vec![0u8; ec_len];
    if ec_len == 0 {
        return rem;
    }
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for (r, &g) in rem.iter_mut().zip(gen_poly.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn encode_data_codewords(data: &[u8], spec: VersionSpec) -> Vec<u8> {
    let total_data = spec.total_data_cw();
    let total_bits = total_data * 8;
    let mut bits = Vec::with_capacity(total_bits);
    let push = |out: &mut Vec<bool>, val: u32, n: usize| {
        for s in (0..n).rev() {
            out.push(((val >> s) & 1) != 0);
        }
    };
    push(&mut bits, 0b0100, 4);
    push(&mut bits, data.len() as u32, spec.char_count_bits());
    for &b in data {
        push(&mut bits, u32::from(b), 8);
    }
    bits.resize(
        bits.len() + total_bits.saturating_sub(bits.len()).min(4),
        false,
    );
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut cw: Vec<u8> = bits
        .as_chunks::<8>()
        .0
        .iter()
        .map(|c| c.iter().fold(0u8, |acc, &bit| (acc << 1) | u8::from(bit)))
        .collect();
    let mut pad = 0usize;
    while cw.len() < total_data {
        cw.push(if pad.is_multiple_of(2) { 0xec } else { 0x11 });
        pad += 1;
    }
    cw
}

fn interleave_blocks(data_cw: &[u8], spec: VersionSpec) -> Vec<u8> {
    let mut d_blks = Vec::with_capacity(spec.2 + spec.4);
    let mut off = 0usize;
    for &(cnt, len) in &[(spec.2, spec.3), (spec.4, spec.5)] {
        for _ in 0..cnt {
            d_blks.push(&data_cw[off..off + len]);
            off += len;
        }
    }
    let gen_poly = rs_generator_poly(spec.1);
    let e_blks: Vec<Vec<u8>> = d_blks.iter().map(|b| rs_compute_ec(b, &gen_poly)).collect();
    let mut out = Vec::with_capacity(spec.total_cw());
    for col in 0..spec.3.max(spec.5) {
        for blk in &d_blks {
            if let Some(&b) = blk.get(col) {
                out.push(b);
            }
        }
    }
    for col in 0..spec.1 {
        for ec in &e_blks {
            if let Some(&b) = ec.get(col) {
                out.push(b);
            }
        }
    }
    out
}

type FormatCoords = [(usize, usize); 15];

fn format_coords(size: usize) -> (FormatCoords, FormatCoords) {
    let mut c1 = [(0usize, 0usize); 15];
    let mut c2 = [(0usize, 0usize); 15];
    for i in 0..6 {
        c1[i] = (i, 8);
        c1[9 + i] = (8, 5 - i);
    }
    (c1[6], c1[7], c1[8]) = ((7, 8), (8, 8), (8, 7));
    for (i, slot) in c2[..7].iter_mut().enumerate() {
        *slot = (8, size - 1 - i);
    }
    for (i, slot) in c2[7..].iter_mut().enumerate() {
        *slot = (size - 8 + i, 8);
    }
    (c1, c2)
}

fn bch_rem(mut val: u32, poly: u32, deg: u32, top: u32) -> u32 {
    for i in (deg..=top).rev() {
        if (val & (1 << i)) != 0 {
            val ^= poly << (i - deg);
        }
    }
    val
}

/// 15-bit BCH(15,5) format info for EC Level M (`00`) and mask `0..8`, XOR `0x5412`.
fn compute_format_bits_m(mask: u8) -> u16 {
    let d = u32::from(mask & 0x07) << 10;
    ((d | bch_rem(d, 0x537, 10, 14)) as u16) ^ 0x5412
}

/// 18-bit Golay(18,6) version info for Versions `7..=10`.
fn compute_version_bits(version: u8) -> u32 {
    let d = u32::from(version) << 12;
    d | bch_rem(d, 0x1f25, 12, 17)
}

fn write_format_bits(modules: &mut [bool], mut reserved: Option<&mut [bool]>, size: usize, b: u16) {
    let (c1, c2) = format_coords(size);
    for (idx, (&(x1, y1), &(x2, y2))) in c1.iter().zip(c2.iter()).enumerate() {
        let dark = ((b >> (14 - idx)) & 1) != 0;
        modules[y1 * size + x1] = dark;
        modules[y2 * size + x2] = dark;
        if let Some(ref mut res) = reserved {
            res[y1 * size + x1] = true;
            res[y2 * size + x2] = true;
        }
    }
}

fn build_function_template(version: u8, size: usize) -> (Vec<bool>, Vec<bool>) {
    let mut modules = vec![false; size * size];
    let mut reserved = vec![false; size * size];
    let s = size as isize;
    let set = |m: &mut [bool], r: &mut [bool], x: usize, y: usize, d: bool| {
        m[y * size + x] = d;
        r[y * size + x] = true;
    };

    for &(ox, oy) in &[(0isize, 0isize), (s - 7, 0), (0, s - 7)] {
        for dy in -1..=7isize {
            let y = oy + dy;
            if !(0..s).contains(&y) {
                continue;
            }
            for dx in -1..=7isize {
                let x = ox + dx;
                if !(0..s).contains(&x) {
                    continue;
                }
                let in_box = (0..=6).contains(&dx) && (0..=6).contains(&dy);
                let dark = in_box
                    && (dx == 0
                        || dx == 6
                        || dy == 0
                        || dy == 6
                        || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
                set(&mut modules, &mut reserved, x as usize, y as usize, dark);
            }
        }
    }

    let centers = alignment_centers(version);
    for &cy in centers {
        for &cx in centers {
            if !reserved[cy * size + cx] {
                for dy in -2..=2isize {
                    for dx in -2..=2isize {
                        set(
                            &mut modules,
                            &mut reserved,
                            (cx as isize + dx) as usize,
                            (cy as isize + dy) as usize,
                            dx.abs().max(dy.abs()) != 1,
                        );
                    }
                }
            }
        }
    }
    for i in 8..(size - 8) {
        let dark = i.is_multiple_of(2);
        set(&mut modules, &mut reserved, i, 6, dark);
        set(&mut modules, &mut reserved, 6, i, dark);
    }
    set(&mut modules, &mut reserved, 8, size - 8, true);
    write_format_bits(&mut modules, Some(&mut reserved), size, 0);
    if version >= 7 {
        let bits = compute_version_bits(version);
        for k in 0..18usize {
            let dark = ((bits >> k) & 1) != 0;
            let (a, b) = (k / 3, size - 11 + (k % 3));
            set(&mut modules, &mut reserved, b, a, dark);
            set(&mut modules, &mut reserved, a, b, dark);
        }
    }
    (modules, reserved)
}

fn data_module_coords(size: usize, reserved: &[bool]) -> Vec<(usize, usize)> {
    let mut coords = Vec::with_capacity(size * size);
    let mut right = size as isize - 1;
    let mut upward = true;
    while right > 0 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for off in 0..2isize {
                let x = (right - off) as usize;
                if !reserved[y * size + x] {
                    coords.push((x, y));
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
    coords
}

fn mask_condition(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (y + x).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (y + x).is_multiple_of(3),
        4 => ((y / 2) + (x / 3)).is_multiple_of(2),
        5 => (y * x).is_multiple_of(2) && (y * x).is_multiple_of(3),
        6 => (((y * x) % 2) + ((y * x) % 3)).is_multiple_of(2),
        7 => (((y + x) % 2) + ((y * x) % 3)).is_multiple_of(2),
        _ => false,
    }
}

fn line_penalty_n1_n3(line: &[bool]) -> usize {
    const PAT_A: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const PAT_B: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    let (mut pen, mut run, mut prev) = (0usize, 0usize, false);
    for &cell in line {
        if run == 0 || cell != prev {
            if run >= 5 {
                pen += run - 2;
            }
            (prev, run) = (cell, 1);
        } else {
            run += 1;
        }
    }
    if run >= 5 {
        pen += run - 2;
    }
    pen + line
        .windows(11)
        .filter(|&w| w == PAT_A || w == PAT_B)
        .count()
        * 40
}

fn evaluate_penalty(modules: &[bool], size: usize) -> usize {
    let mut pen = 0usize;
    let mut col = vec![false; size];
    for row in modules.chunks_exact(size) {
        pen += line_penalty_n1_n3(row);
    }
    for x in 0..size {
        for (y, slot) in col.iter_mut().enumerate() {
            *slot = modules[y * size + x];
        }
        pen += line_penalty_n1_n3(&col);
    }
    for y in 0..(size - 1) {
        let (r0, r1) = (
            &modules[y * size..(y + 1) * size],
            &modules[(y + 1) * size..(y + 2) * size],
        );
        for x in 0..(size - 1) {
            if r0[x] == r0[x + 1] && r0[x] == r1[x] && r0[x] == r1[x + 1] {
                pen += 3;
            }
        }
    }
    let dark = modules.iter().filter(|&&m| m).count();
    let total = size * size;
    pen + ((dark * 20).abs_diff(total * 10) / total) * 10
}

/// Encode `data` as an ISO/IEC 18004 QR Code matrix in Byte mode (`0100`),
/// Error Correction Level M, selecting the smallest fitting Version `1..=10`.
pub fn encode_qr_m(data: &[u8]) -> Result<QrMatrix, String> {
    let Some(spec) = VERSION_SPECS_M
        .iter()
        .copied()
        .find(|s| data.len() <= s.max_byte_capacity())
    else {
        return Err(format!(
            "QR payload length {} exceeds Version 10-M capacity ({MAX_QR_M_BYTES} bytes)",
            data.len()
        ));
    };
    let final_cw = interleave_blocks(&encode_data_codewords(data, spec), spec);
    let size = spec.size();
    let (mut base, reserved) = build_function_template(spec.0, size);
    let coords = data_module_coords(size, &reserved);
    let stream_bits = final_cw.len() * 8;
    for (idx, &(x, y)) in coords.iter().enumerate() {
        base[y * size + x] = idx < stream_bits && ((final_cw[idx / 8] >> (7 - (idx % 8))) & 1) != 0;
    }
    let (mut best_modules, mut best_pen) = (Vec::new(), usize::MAX);
    for mask in 0..8u8 {
        let mut cand = base.clone();
        for &(x, y) in &coords {
            if mask_condition(mask, x, y) {
                cand[y * size + x] = !cand[y * size + x];
            }
        }
        write_format_bits(&mut cand, None, size, compute_format_bits_m(mask));
        let pen = evaluate_penalty(&cand, size);
        if pen < best_pen {
            (best_pen, best_modules) = (pen, cand);
        }
    }
    Ok(QrMatrix {
        version: spec.0,
        size,
        modules: best_modules,
    })
}

/// Render a [`QrMatrix`] as a strict-CSP single `<svg>` with zero inline `style="..."`
/// attributes, merging horizontal dark runs into one compact `<path>`.
pub fn render_qr_svg(matrix: &QrMatrix, quiet_zone: usize) -> String {
    let total = matrix.size.saturating_add(quiet_zone.saturating_mul(2));
    let mut path_d = String::with_capacity(matrix.size * matrix.size * 2);
    for y in 0..matrix.size {
        let row = &matrix.modules[y * matrix.size..(y + 1) * matrix.size];
        let mut x = 0usize;
        while x < matrix.size {
            if !row[x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < matrix.size && row[x] {
                x += 1;
            }
            let len = x - start;
            let _ = write!(
                &mut path_d,
                "M{} {}h{len}v1h-{len}z",
                start.saturating_add(quiet_zone),
                y.saturating_add(quiet_zone)
            );
        }
    }
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total} {total}\" width=\"160\" height=\"160\" class=\"qr-box\" role=\"img\" aria-label=\"TOTP QR Code\"><rect width=\"{total}\" height=\"{total}\" fill=\"#fff\"/><path d=\"{path_d}\" fill=\"#000\"/></svg>"
    )
}

/// Encode UTF-8 text (such as an `otpauth://totp/...` URI) as an ISO/IEC 18004 Level M
/// QR SVG with a standard 4-module quiet zone.
pub fn encode_qr_svg_m(data: &str) -> String {
    let bounded = if data.len() <= MAX_QR_M_BYTES {
        data.as_bytes()
    } else {
        let mut cut = MAX_QR_M_BYTES;
        while cut > 0 && !data.is_char_boundary(cut) {
            cut -= 1;
        }
        &data.as_bytes()[..cut]
    };
    match encode_qr_m(bounded) {
        Ok(m) => render_qr_svg(&m, 4),
        Err(_) => "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 29 29\" width=\"160\" height=\"160\" class=\"qr-box\" role=\"img\" aria-label=\"TOTP QR Code\"><rect width=\"29\" height=\"29\" fill=\"#fff\"/><path d=\"\" fill=\"#000\"/></svg>".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reverse_decode_byte_payload(m: &QrMatrix) -> Vec<u8> {
        let spec = VERSION_SPECS_M[(m.version - 1) as usize];
        let (c1, c2) = format_coords(m.size);
        let read_fmt = |cs: &[(usize, usize); 15]| {
            cs.iter()
                .fold(0u16, |a, &(x, y)| (a << 1) | u16::from(m.get(x, y)))
        };
        let (f1, f2) = (read_fmt(&c1), read_fmt(&c2));
        assert_eq!(f1, f2, "both format copies must match");
        let unmasked = u32::from(f1 ^ 0x5412);
        assert_eq!(
            bch_rem(unmasked, 0x537, 10, 14),
            0,
            "BCH syndrome must be 0"
        );
        assert_eq!((unmasked >> 13) & 3, 0, "EC Level M indicator must be 00");
        let mask = ((unmasked >> 10) & 7) as u8;

        let (_, reserved) = build_function_template(m.version, m.size);
        let coords = data_module_coords(m.size, &reserved);
        assert_eq!(coords.len() / 8, spec.total_cw());
        let stream_cw: Vec<u8> = (0..spec.total_cw())
            .map(|cw| {
                (0..8).fold(0u8, |a, bit| {
                    let (x, y) = coords[cw * 8 + bit];
                    (a << 1) | u8::from(m.get(x, y) ^ mask_condition(mask, x, y))
                })
            })
            .collect();

        let lens: Vec<usize> = std::iter::repeat_n(spec.3, spec.2)
            .chain(std::iter::repeat_n(spec.5, spec.4))
            .collect();
        let mut d_blks: Vec<Vec<u8>> = lens.iter().map(|&l| Vec::with_capacity(l)).collect();
        let mut e_blks: Vec<Vec<u8>> = vec![Vec::with_capacity(spec.1); lens.len()];
        let mut cur = 0usize;
        for col in 0..spec.3.max(spec.5) {
            for (bi, &bl) in lens.iter().enumerate() {
                if col < bl {
                    d_blks[bi].push(stream_cw[cur]);
                    cur += 1;
                }
            }
        }
        for _ in 0..spec.1 {
            for eb in &mut e_blks {
                eb.push(stream_cw[cur]);
                cur += 1;
            }
        }
        for (db, eb) in d_blks.iter().zip(e_blks.iter()) {
            let mut root = 1u8;
            for _ in 0..spec.1 {
                let syn = db
                    .iter()
                    .chain(eb.iter())
                    .fold(0u8, |a, &x| gf_mul(a, root) ^ x);
                assert_eq!(syn, 0, "RS syndrome must be zero");
                root = gf_mul(root, 2);
            }
        }

        let bits: Vec<bool> = d_blks
            .iter()
            .flatten()
            .flat_map(|&b| (0..8).rev().map(move |s| ((b >> s) & 1) != 0))
            .collect();
        let mut pos = 0usize;
        let mut read_n = |n: usize| {
            let v = bits[pos..pos + n]
                .iter()
                .fold(0u32, |a, &b| (a << 1) | u32::from(b));
            pos += n;
            v
        };
        assert_eq!(read_n(4), 0b0100, "Byte mode indicator expected");
        let len = read_n(spec.char_count_bits()) as usize;
        (0..len).map(|_| read_n(8) as u8).collect()
    }

    #[test]
    fn versions_1_4_7_10_sizes_and_geometry_match_iso_18004() {
        for (len, v, sz) in [(10, 1u8, 21), (50, 4, 33), (110, 7, 45), (200, 10, 57)] {
            let m = encode_qr_m(&vec![b'A'; len]).expect("valid payload must encode");
            assert_eq!((m.version, m.size, m.modules.len()), (v, sz, sz * sz));
            for &(ox, oy) in &[(0, 0), (sz - 7, 0), (0, sz - 7)] {
                for dy in 0..7 {
                    for dx in 0..7 {
                        let d = dx == 0
                            || dx == 6
                            || dy == 0
                            || dy == 6
                            || ((2..=4).contains(&dx) && (2..=4).contains(&dy));
                        assert_eq!(m.get(ox + dx, oy + dy), d);
                    }
                }
            }
            assert!(m.get(8, sz - 8), "fixed dark module must be dark");
            for i in 8..(sz - 8) {
                let even = i.is_multiple_of(2);
                assert_eq!((m.get(i, 6), m.get(6, i)), (even, even));
            }
            if v >= 7 {
                let want = compute_version_bits(v);
                let (mut tr, mut bl) = (0u32, 0u32);
                for k in 0..18usize {
                    let (a, b) = (k / 3, sz - 11 + (k % 3));
                    tr |= u32::from(m.get(b, a)) << k;
                    bl |= u32::from(m.get(a, b)) << k;
                }
                assert_eq!((tr, bl), (want, want));
            }
        }
        assert!(encode_qr_m(&[b'x'; 214]).is_err());
    }

    #[test]
    fn reverse_extractor_decodes_exact_totp_uri_and_v10_multigroup_payload() {
        let uri =
            "otpauth://totp/arks:operator?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=arks";
        let m = encode_qr_m(uri.as_bytes()).expect("totp uri must encode");
        assert_eq!(
            String::from_utf8(reverse_decode_byte_payload(&m)).unwrap(),
            uri
        );

        let long_uri = format!(
            "otpauth://totp/arks:enterprise-op?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=arks-selfhost&algorithm=SHA1&digits=6&period=30&label={}",
            "k".repeat(65)
        );
        let m10 = encode_qr_m(long_uri.as_bytes()).expect("v10 payload must encode");
        assert_eq!((m10.version, m10.size), (10, 57));
        assert_eq!(
            String::from_utf8(reverse_decode_byte_payload(&m10)).unwrap(),
            long_uri
        );
    }

    #[test]
    fn render_qr_svg_is_strict_csp_without_inline_style() {
        let svg = encode_qr_svg_m("otpauth://totp/arks:dev?secret=JBSWY3DPEHPK3PXP&issuer=arks");
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 "));
        assert!(svg.contains("role=\"img\"") && svg.contains("aria-label=\"TOTP QR Code\""));
        assert!(svg.contains("<rect width=\"") && svg.contains("<path d=\"M"));
        assert!(svg.ends_with("</svg>") && !svg.contains("style=") && !svg.contains("<script"));
        let sat = render_qr_svg(
            &QrMatrix {
                version: 1,
                size: 1,
                modules: vec![true],
            },
            usize::MAX,
        );
        assert!(sat.contains(&format!("viewBox=\"0 0 {} {}\"", usize::MAX, usize::MAX)));
    }
}
