//! Hand-rolled PNG decode (non-interlaced) + filter-0 encode on flate2.
//! Supports color types 0 (gray), 2 (RGB), 3 (palette), 4 (gray+alpha),
//! 6 (RGBA) at bit depths 1/2/4/8 (16-bit truncates to 8). Interlaced
//! images return None so callers try the next icon.

use anyhow::{bail, Result};
use std::io::Read;

fn crc32(data: &[u8]) -> u32 {
    let mut table = [[0u32; 256]; 1];
    for (i, e) in table[0].iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB88320 ^ (c >> 1) } else { c >> 1 };
        }
        *e = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[0][((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encode RGBA8 as PNG (filter 0 per row, zlib via flate2).
pub fn encode(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    if rgba.len() != width as usize * height as usize * 4 {
        bail!("PNG encode size mismatch");
    }
    let mut raw = Vec::with_capacity((width as usize * 4 + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0u8);
        raw.extend_from_slice(&rgba[y * width as usize * 4..(y + 1) * width as usize * 4]);
    }
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    std::io::Write::write_all(&mut enc, &raw)?;
    let compressed = enc.finish()?;
    let mut out = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &compressed);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn paeth(a: i32, b: i32, c: i32) -> u8 {
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn scale_sample(v: u32, depth: u32) -> u8 {
    match depth {
        8 => v as u8,
        16 => (v >> 8) as u8,
        1 => if v == 0 { 0 } else { 255 },
        2 => (v * 85) as u8,
        4 => (v * 17) as u8,
        _ => v as u8,
    }
}

/// Decode PNG to RGBA8. Returns None for interlaced/unsupported images.
pub fn decode(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let (mut w, mut h, mut depth, mut ctype, mut palette) = (0u32, 0u32, 0u32, 0u8, Vec::<[u8; 3]>::new());
    let mut idat: Vec<u8> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut pos = 8usize;
    let mut seen_idat_end = false;
    while pos + 8 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let name = &data[pos + 4..pos + 8];
        let start = pos + 8;
        if start + len + 4 > data.len() {
            return None;
        }
        let body = &data[start..start + len];
        match name {
            b"IHDR" => {
                if len < 13 { return None; }
                w = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                h = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                depth = body[8] as u32;
                ctype = body[9];
                if body[12] != 0 { return None; } // interlace unsupported
            }
            b"PLTE" => {
                for c in body.chunks_exact(3) { palette.push([c[0], c[1], c[2]]); }
            }
            b"tRNS" => trns = body.to_vec(),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => { seen_idat_end = true; break; }
            _ => {}
        }
        pos = start + len + 4;
    }
    let _ = seen_idat_end;
    if w == 0 || h == 0 || w > 4096 || h > 4096 { return None; }
    let channels: usize = match ctype { 0 => 1, 2 => 3, 3 => 1, 4 => 2, 6 => 4, _ => return None };
    if !matches!(depth, 1 | 2 | 4 | 8 | 16) { return None; }
    if depth < 8 && channels != 1 { return None; }
    let bits_per_pixel = channels * depth as usize;
    let row_bytes = (w as usize * bits_per_pixel + 7) / 8;
    let bpp = (bits_per_pixel + 7) / 8; // filter bpp (ceil)
    let mut raw = Vec::new();
    let want = ((row_bytes + 1) * h as usize) as u64 + 1;
    flate2::read::ZlibDecoder::new(&idat[..])
        .take(want)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() < (row_bytes + 1) * h as usize { return None; }
    // Unfilter.
    let mut rows: Vec<u8> = vec![0u8; row_bytes * h as usize];
    let mut prev_row: Vec<u8> = Vec::new();
    for y in 0..h as usize {
        let f = raw[y * (row_bytes + 1)];
        let src = &raw[y * (row_bytes + 1) + 1..(y + 1) * (row_bytes + 1)];
        let dst = &mut rows[y * row_bytes..(y + 1) * row_bytes];
        let prev: &[u8] = &prev_row;
        for x in 0..row_bytes {
            let a = if x >= bpp { dst[x - bpp] } else { 0 };
            let b = if prev.is_empty() { 0 } else { prev[x] };
            let c = if x >= bpp && !prev.is_empty() { prev[x - bpp] } else { 0 };
            let v = src[x];
            dst[x] = match f {
                0 => v,
                1 => v.wrapping_add(a),
                2 => v.wrapping_add(b),
                3 => v.wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => v.wrapping_add(paeth(a as i32, b as i32, c as i32)),
                _ => return None,
            };
        }
        prev_row = dst.to_vec();
    }
    // Expand to RGBA8.
    let mut out = vec![0u8; w as usize * h as usize * 4];
    let sample = |row: &[u8], px: usize, ch: usize| -> u32 {
        if depth == 16 {
            let i = (px * channels + ch) * 2;
            ((row[i] as u32) << 8) | row[i + 1] as u32
        } else if depth == 8 {
            row[px * channels + ch] as u32
        } else {
            let bit = px * channels * depth as usize + ch * depth as usize;
            let byte = row[bit / 8];
            let shift = 8 - depth as usize - (bit % 8);
            ((byte >> shift) as u16 & ((1u16 << depth) - 1)) as u32
        }
    };
    for y in 0..h as usize {
        let row = &rows[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w as usize {
            let o = (y * w as usize + x) * 4;
            match ctype {
                0 => {
                    let g = scale_sample(sample(row, x, 0), depth);
                    out[o] = g; out[o + 1] = g; out[o + 2] = g; out[o + 3] = 255;
                }
                2 => {
                    out[o] = scale_sample(sample(row, x, 0), depth);
                    out[o + 1] = scale_sample(sample(row, x, 1), depth);
                    out[o + 2] = scale_sample(sample(row, x, 2), depth);
                    out[o + 3] = 255;
                }
                3 => {
                    let idx = sample(row, x, 0) as usize;
                    let [r, g, b] = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                    out[o] = r; out[o + 1] = g; out[o + 2] = b;
                    out[o + 3] = trns.get(idx).copied().unwrap_or(255);
                }
                4 => {
                    let g = scale_sample(sample(row, x, 0), depth);
                    out[o] = g; out[o + 1] = g; out[o + 2] = g;
                    out[o + 3] = scale_sample(sample(row, x, 1), depth);
                }
                6 => {
                    for ch in 0..4 { out[o + ch] = scale_sample(sample(row, x, ch), depth); }
                }
                _ => return None,
            }
        }
    }
    Some((w, h, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_round_trip() {
        let px: Vec<u8> = (0..4 * 3 * 4).map(|i| (i * 37 % 256) as u8).collect();
        let enc = encode(4, 3, &px).unwrap();
        let (w, h, dec) = decode(&enc).expect("decode own png");
        assert_eq!((w, h), (4, 3));
        assert_eq!(dec, px);
    }
    #[test]
    fn crc_known() {
        assert_eq!(crc32(b"123456789"), 0xCBF43926);
        assert!(decode(b"not png").is_none());
        assert!(encode(2, 2, &[0u8; 3]).is_err());
    }
    #[test]
    fn decode_rejects_interlaced() {
        let mut png = encode(1, 1, &[9, 8, 7, 255]).unwrap();
        // IHDR is first chunk: data starts at 8+4+4=16, interlace byte at +12
        png[16 + 12] = 1;
        // fix CRC not needed: our decoder ignores CRC bytes
        assert!(decode(&png).is_none());
    }
    #[allow(dead_code)]
    fn _err(_: anyhow::Error) {}
}
