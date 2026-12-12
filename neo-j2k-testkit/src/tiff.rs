// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Anne Skydancer (neo-j2k)

//! Minimal baseline TIFF reader (`tests/common/tiff_ref.cpp`) for the ISO/IEC 15444-4 Annex G JP2
//! reference images (`openjpeg-data/baseline/conformance/jp2_1.tif .. jp2_9.tif`): 8-bit chunky RGB
//! strips, big- or little-endian (`MM`/`II`), uncompressed (`Compression = 1`) or MSB-first TIFF
//! LZW (`Compression = 5`) with optional horizontal differencing (`Predictor = 2`).

use std::path::Path;

/// An 8-bit interleaved RGB image decoded from a baseline TIFF reference file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TiffRgb8 {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// `width * height * 3` interleaved RGB bytes, top row first.
    pub rgb: Vec<u8>,
}

/// Reads an 8-bit RGB baseline TIFF file from `path`.
pub fn read_tiff_rgb8(path: &Path) -> Result<TiffRgb8, &'static str> {
    let bytes = std::fs::read(path).map_err(|_| "cannot read the file")?;
    parse_tiff_rgb8(&bytes)
}

/// Reads a 16-bit integer at `off` using big-endian (`be = true`) or little-endian byte order.
fn rd16(b: &[u8], off: usize, be: bool) -> u16 {
    let pair = [b[off], b[off + 1]];
    if be {
        u16::from_be_bytes(pair)
    } else {
        u16::from_le_bytes(pair)
    }
}

/// Reads a 32-bit integer at `off` using big-endian (`be = true`) or little-endian byte order.
fn rd32(b: &[u8], off: usize, be: bool) -> u32 {
    let quad = [b[off], b[off + 1], b[off + 2], b[off + 3]];
    if be {
        u32::from_be_bytes(quad)
    } else {
        u32::from_le_bytes(quad)
    }
}

/// Extracts `BYTE` (`1`), `SHORT` (`3`), or `LONG` (`4`) values from one 12-byte IFD entry.
fn read_tag_u32s(b: &[u8], entry_off: usize, be: bool) -> Option<Vec<u32>> {
    let ty = rd16(b, entry_off + 2, be);
    let count = usize::try_from(rd32(b, entry_off + 4, be)).ok()?;
    let elem_size: usize = match ty {
        1 => 1,
        3 => 2,
        4 => 4,
        _ => return None,
    };
    if count == 0 || count > (1 << 20) {
        return None;
    }
    let total = elem_size.checked_mul(count)?;
    let val_off = if total <= 4 {
        entry_off + 8
    } else {
        usize::try_from(rd32(b, entry_off + 8, be)).ok()?
    };
    if val_off > b.len() || b.len() - val_off < total {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let p = val_off + i * elem_size;
        let v = match elem_size {
            1 => u32::from(b[p]),
            2 => u32::from(rd16(b, p, be)),
            _ => rd32(b, p, be),
        };
        out.push(v);
    }
    Some(out)
}

/// Decompresses one MSB-first TIFF LZW strip (`Compression = 5`, early code-size change).
fn decode_tiff_lzw(src: &[u8], expected_len: usize) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(expected_len);
    let mut table: Vec<Vec<u8>> = Vec::with_capacity(4096);
    let reset_table = |t: &mut Vec<Vec<u8>>| {
        t.clear();
        for i in 0..=255u8 {
            t.push(vec![i]);
        }
        t.push(Vec::new()); // 256: CLEAR
        t.push(Vec::new()); // 257: EOI
    };
    reset_table(&mut table);

    let mut pos = 0usize;
    let mut bit_buf = 0u32;
    let mut bit_cnt = 0u32;
    let mut code_bits = 9u32;
    let mut old_seq: Option<Vec<u8>> = None;

    while out.len() < expected_len {
        while bit_cnt < code_bits && pos < src.len() {
            bit_buf = (bit_buf << 8) | u32::from(src[pos]);
            pos += 1;
            bit_cnt += 8;
        }
        if bit_cnt < code_bits {
            break;
        }
        bit_cnt -= code_bits;
        let code = ((bit_buf >> bit_cnt) & ((1u32 << code_bits) - 1)) as usize;
        if code == 257 {
            break;
        }
        if code == 256 {
            reset_table(&mut table);
            code_bits = 9;
            old_seq = None;
            continue;
        }
        let Some(prev) = old_seq.as_ref() else {
            let entry = table.get(code).ok_or("TIFF LZW code out of range")?.clone();
            out.extend_from_slice(&entry);
            old_seq = Some(entry);
            continue;
        };
        let seq = if let Some(existing) = table.get(code) {
            let s = existing.clone();
            out.extend_from_slice(&s);
            if table.len() < 4096
                && let Some(&first) = s.first()
            {
                let mut next = prev.clone();
                next.push(first);
                table.push(next);
            }
            s
        } else if code == table.len() && !prev.is_empty() {
            let mut s = prev.clone();
            s.push(prev[0]);
            out.extend_from_slice(&s);
            if table.len() < 4096 {
                table.push(s.clone());
            }
            s
        } else {
            return Err("TIFF LZW code out of range");
        };
        old_seq = Some(seq);
        match table.len() {
            511 => code_bits = 10,
            1023 => code_bits = 11,
            2047 => code_bits = 12,
            _ => {}
        }
    }
    if out.len() < expected_len {
        return Err("TIFF LZW strip truncated");
    }
    out.truncate(expected_len);
    Ok(out)
}

/// Parses an 8-bit chunky RGB baseline TIFF from `b`.
pub fn parse_tiff_rgb8(b: &[u8]) -> Result<TiffRgb8, &'static str> {
    if b.len() < 8 {
        return Err("not a TIFF file");
    }
    let be = b[0] == b'M' && b[1] == b'M';
    if !be && !(b[0] == b'I' && b[1] == b'I') {
        return Err("bad TIFF byte order");
    }
    if rd16(b, 2, be) != 42 {
        return Err("bad TIFF magic");
    }
    let ifd = usize::try_from(rd32(b, 4, be)).map_err(|_| "IFD out of bounds")?;
    if ifd > b.len() || b.len() - ifd < 2 {
        return Err("IFD out of bounds");
    }
    let num_entries = usize::from(rd16(b, ifd, be));
    if b.len() - (ifd + 2) < num_entries * 12 {
        return Err("IFD entries truncated");
    }

    let (mut width, mut height) = (0u32, 0u32);
    let (mut compression, mut photo, mut spp, mut rps, mut planar, mut predictor) =
        (1u32, 0u32, 1u32, 0u32, 1u32, 1u32);
    let (mut bps, mut strip_offsets, mut strip_counts) = (Vec::new(), Vec::new(), Vec::new());

    for i in 0..num_entries {
        let e = ifd + 2 + i * 12;
        let tag = rd16(b, e, be);
        let Some(vals) = read_tag_u32s(b, e, be) else {
            continue;
        };
        match tag {
            256 => width = vals[0],
            257 => height = vals[0],
            258 => bps = vals,
            259 => compression = vals[0],
            262 => photo = vals[0],
            273 => strip_offsets = vals,
            277 => spp = vals[0],
            278 => rps = vals[0],
            279 => strip_counts = vals,
            284 => planar = vals[0],
            317 => predictor = vals[0],
            _ => {}
        }
    }
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return Err("invalid TIFF dimensions");
    }
    if photo != 2 || spp != 3 || planar != 1 || bps.as_slice() != [8, 8, 8] {
        return Err("unsupported TIFF pixel layout");
    }
    if !matches!(compression, 1 | 5) || !matches!(predictor, 1 | 2) {
        return Err("unsupported TIFF compression or predictor");
    }
    if rps == 0 {
        rps = height;
    }
    if strip_offsets.is_empty() || strip_offsets.len() != strip_counts.len() {
        return Err("missing TIFF strip tables");
    }

    let w_usize = width as usize;
    let h_usize = height as usize;
    let rps_usize = rps as usize;
    let mut rgb = Vec::with_capacity(w_usize * h_usize * 3);

    for (s, (&off_u32, &cnt_u32)) in strip_offsets.iter().zip(&strip_counts).enumerate() {
        let row0 = s * rps_usize;
        if row0 >= h_usize {
            break;
        }
        let rows = rps_usize.min(h_usize - row0);
        let raw_len = rows * w_usize * 3;
        let off = off_u32 as usize;
        let cnt = cnt_u32 as usize;
        if off > b.len() || b.len() - off < cnt {
            return Err("TIFF strip out of bounds");
        }
        let mut strip = if compression == 1 {
            if cnt < raw_len {
                return Err("uncompressed TIFF strip truncated");
            }
            b[off..off + raw_len].to_vec()
        } else {
            decode_tiff_lzw(&b[off..off + cnt], raw_len)?
        };
        if predictor == 2 {
            let row_bytes = w_usize * 3;
            for r in 0..rows {
                let row = &mut strip[r * row_bytes..(r + 1) * row_bytes];
                for x in 3..row_bytes {
                    row[x] = row[x].wrapping_add(row[x - 3]);
                }
            }
        }
        rgb.extend_from_slice(&strip);
    }
    if rgb.len() != w_usize * h_usize * 3 {
        return Err("TIFF decoded row count mismatch");
    }
    Ok(TiffRgb8 { width, height, rgb })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uncompressed_and_lzw_predicted_rgb_strips() {
        // Build a minimal big-endian 2x1 RGB TIFF with Predictor=2 and LZW stream:
        // CLEAR (256), 10, 20, 30, 5 (+10=15), 6 (+20=26), 7 (+30=37), EOI (257) packed MSB-first in 9-bit codes.
        let codes = [256u32, 10, 20, 30, 5, 6, 7, 257];
        let mut bit_buf = 0u64;
        let mut bits = 0u32;
        let mut lzw = Vec::new();
        for c in codes {
            bit_buf = (bit_buf << 9) | u64::from(c);
            bits += 9;
            while bits >= 8 {
                bits -= 8;
                lzw.push(((bit_buf >> bits) & 0xFF) as u8);
            }
        }
        if bits > 0 {
            lzw.push(((bit_buf << (8 - bits)) & 0xFF) as u8);
        }

        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"MM\x00\x2a\x00\x00\x00\x08"); // IFD at offset 8
        let entries: &[(u16, u16, u32, u32)] = &[
            (256, 4, 1, 2),   // ImageWidth = 2
            (257, 4, 1, 1),   // ImageLength = 1
            (258, 3, 3, 150), // BitsPerSample -> offset 150
            (259, 3, 1, 5),   // Compression = 5 (LZW)
            (262, 3, 1, 2),   // Photometric = RGB
            (273, 4, 1, 156), // StripOffsets = 156
            (277, 3, 1, 3),   // SamplesPerPixel = 3
            (278, 4, 1, 1),   // RowsPerStrip = 1
            (279, 4, 1, u32::try_from(lzw.len()).unwrap()),
            (284, 3, 1, 1), // PlanarConfiguration = 1
            (317, 3, 1, 2), // Predictor = 2
        ];
        tiff.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_be_bytes());
        for &(tag, ty, cnt, val) in entries {
            tiff.extend_from_slice(&tag.to_be_bytes());
            tiff.extend_from_slice(&ty.to_be_bytes());
            tiff.extend_from_slice(&cnt.to_be_bytes());
            if ty == 3 && cnt == 1 {
                tiff.extend_from_slice(&u16::try_from(val).unwrap().to_be_bytes());
                tiff.extend_from_slice(&0u16.to_be_bytes());
            } else {
                tiff.extend_from_slice(&val.to_be_bytes());
            }
        }
        tiff.extend_from_slice(&0u32.to_be_bytes()); // next IFD = 0
        assert!(tiff.len() <= 150);
        tiff.resize(150, 0);
        tiff.extend_from_slice(&[0, 8, 0, 8, 0, 8]); // BitsPerSample (8,8,8) at 150..156
        tiff.extend_from_slice(&lzw); // strip at 156

        let decoded = parse_tiff_rgb8(&tiff).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.rgb, vec![10, 20, 30, 15, 26, 37]);
    }
}
