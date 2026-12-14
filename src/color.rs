//! Pure colour transforms for ARC icon resources.
//!
//! `adjust` works on packed RGBA8 bytes (R,G,B,A). `recolor` handles one
//! RT_ICON blob: a PNG or a BITMAPINFOHEADER DIB at 32/24/1/4/8 bpp.
//!
//! Two independent, smooth brightness curves, both signed -100..100 with
//! 0 == identity and positive == lighten:
//! * `blue`  - applied to blue-dominant pixels, weighted by a smooth affinity
//!             derived from the original RGB. Neutral greys get none of it.
//! * `dark`  - applied with the complementary weight, so saturated ARC blues
//!             are left alone while neutral/dark greys are darkened/lightened.
//! Both curves scale luminance only, preserving hue, saturation and alpha.
//! With no adjustment the bytes are returned exactly unchanged.

use anyhow::{anyhow, Result};

const WR: f32 = 0.2126;
const WG: f32 = 0.7152;
const WB: f32 = 0.0722;

struct Xform {
    blue_active: bool,
    dark_active: bool,
    gamma_blue: f32,
    gamma_dark: f32,
}

fn gamma(v: i16) -> f32 {
    let t = (v as f32 / 100.0).clamp(-1.0, 1.0);
    if t >= 0.0 {
        1.0 - 0.45 * t
    } else {
        1.0 - 0.70 * t
    }
}

// Smooth blue dominance over R/G: 0 for neutral greys (and non-blue hues),
// 1 for saturated blues. The deadzone covers the ARC neutral spread (<= 6/255).
fn blue_affinity(r: u8, g: u8, b: u8) -> f32 {
    let dom = b as f32 / 255.0 - (r as f32 + g as f32) / 510.0;
    if dom <= 0.03 {
        return 0.0;
    }
    let t = ((dom - 0.03) / 0.17).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn curve(lum: f32, g: f32) -> f32 {
    255.0 * (lum / 255.0).powf(g)
}

impl Xform {
    fn new(s: &crate::Settings) -> Self {
        Self {
            blue_active: s.blue != 0,
            dark_active: s.dark != 0,
            gamma_blue: gamma(s.blue),
            gamma_dark: gamma(s.dark),
        }
    }

    fn active(&self) -> bool {
        self.blue_active || self.dark_active
    }

    fn pixel(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        if !self.active() {
            return [r, g, b];
        }
        let lum = WR * r as f32 + WG * g as f32 + WB * b as f32;
        if lum <= 0.0 {
            return [r, g, b];
        }
        let aff = blue_affinity(r, g, b);
        let blue_lum = if self.blue_active {
            curve(lum, self.gamma_blue)
        } else {
            lum
        };
        let dark_lum = if self.dark_active {
            curve(lum, self.gamma_dark)
        } else {
            lum
        };
        let target = aff * blue_lum + (1.0 - aff) * dark_lum;
        let k = target / lum;
        [
            (r as f32 * k).round().clamp(0.0, 255.0) as u8,
            (g as f32 * k).round().clamp(0.0, 255.0) as u8,
            (b as f32 * k).round().clamp(0.0, 255.0) as u8,
        ]
    }

    fn rgba(&self, buf: &mut [u8]) {
        for px in buf.chunks_exact_mut(4) {
            let [r, g, b] = self.pixel(px[0], px[1], px[2]);
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
    }
}

/// In-place transform of packed RGBA8 (R,G,B,A) pixels. Alpha is never touched.
pub fn adjust(rgba: &mut [u8], s: &crate::Settings) {
    let xf = Xform::new(s);
    if xf.active() {
        xf.rgba(rgba);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dib32,
    Dib24,
    Indexed,
}

struct Plan {
    width: usize,
    height: usize,
    stride: usize,
    pixel_offset: usize,
    palette_offset: usize,
    palette_count: usize,
    mask_offset: Option<usize>,
    mask_stride: usize,
    kind: Kind,
}

fn le_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le_i32(b: &[u8], at: usize) -> i32 {
    i32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn parse_plan(b: &[u8]) -> Option<Plan> {
    if b.len() < 40 {
        return None;
    }
    let size = le_u32(b, 0) as usize;
    if size < 40 || size > b.len() {
        return None;
    }
    let width = le_i32(b, 4);
    let raw_h = le_i32(b, 8);
    let bpp = le_u16(b, 14);
    let comp = le_u32(b, 16);
    let clr_used = le_u32(b, 32);
    if comp != 0 || width <= 0 || !matches!(bpp, 1 | 4 | 8 | 24 | 32) {
        return None;
    }
    let w = width as usize;
    let abs_h = raw_h.unsigned_abs() as usize;
    if abs_h == 0 {
        return None;
    }
    let pal_count = if bpp <= 8 {
        if clr_used > 0 {
            clr_used as usize
        } else {
            1usize << bpp
        }
    } else {
        0
    };
    let stride = (w * bpp as usize + 31) / 32 * 4;
    let mask_stride = (w + 31) / 32 * 4;
    let pix_off = size + pal_count * 4;
    let kind = match bpp {
        32 => Kind::Dib32,
        24 => Kind::Dib24,
        _ => Kind::Indexed,
    };
    for h in [abs_h / 2, abs_h] {
        if h == 0 {
            continue;
        }
        let icon = raw_h > 0 && abs_h == 2 * h;
        let need = pix_off
            .checked_add(stride.checked_mul(h)?)
            .and_then(|v| v.checked_add(if icon { mask_stride * h } else { 0 }))?;
        if need <= b.len() {
            return Some(Plan {
                width: w,
                height: h,
                stride,
                pixel_offset: pix_off,
                palette_offset: size,
                palette_count: pal_count,
                mask_offset: if icon {
                    Some(pix_off + stride * h)
                } else {
                    None
                },
                mask_stride,
                kind,
            });
        }
    }
    None
}

fn masked(b: &[u8], mask_off: usize, mask_stride: usize, x: usize, y: usize) -> bool {
    let i = mask_off + y * mask_stride + (x >> 3);
    i < b.len() && ((b[i] >> (7 - (x & 7))) & 1) == 1
}

fn is_png(b: &[u8]) -> bool {
    b.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])
}

fn recolor_png(bytes: &[u8], xf: &Xform) -> Result<Vec<u8>> {
    let (w, h, mut raw) = crate::png::decode(bytes)
        .ok_or_else(|| anyhow!("unsupported PNG icon"))?;
    xf.rgba(&mut raw);
    crate::png::encode(w, h, &raw)
}

fn recolor_dib(bytes: &[u8], xf: &Xform) -> Result<Vec<u8>> {
    let plan = parse_plan(bytes).ok_or_else(|| anyhow!("unsupported RT_ICON DIB"))?;
    let mut out = bytes.to_vec();
    match plan.kind {
        Kind::Dib32 => {
            for y in 0..plan.height {
                for x in 0..plan.width {
                    let p = plan.pixel_offset + y * plan.stride + x * 4 + 3;
                    if p >= out.len() {
                        continue;
                    }
                    let [r, g, b] = xf.pixel(out[p - 1], out[p - 2], out[p - 3]);
                    out[p - 3] = b;
                    out[p - 2] = g;
                    out[p - 1] = r;
                }
            }
        }
        Kind::Dib24 => {
            for y in 0..plan.height {
                for x in 0..plan.width {
                    if let Some(m) = plan.mask_offset {
                        if masked(bytes, m, plan.mask_stride, x, y) {
                            continue;
                        }
                    }
                    let p = plan.pixel_offset + y * plan.stride + x * 3 + 2;
                    if p >= out.len() {
                        continue;
                    }
                    let [r, g, b] = xf.pixel(out[p], out[p - 1], out[p - 2]);
                    out[p - 2] = b;
                    out[p - 1] = g;
                    out[p] = r;
                }
            }
        }
        Kind::Indexed => {
            for i in 0..plan.palette_count {
                let p = plan.palette_offset + i * 4 + 2;
                if p >= out.len() {
                    break;
                }
                let [r, g, b] = xf.pixel(out[p], out[p - 1], out[p - 2]);
                out[p - 2] = b;
                out[p - 1] = g;
                out[p] = r;
            }
        }
    }
    Ok(out)
}

/// Recolor one RT_ICON resource blob (PNG or DIB). Zero adjustment is exact.
pub fn recolor(bytes: &[u8], s: &crate::Settings) -> Result<Vec<u8>> {
    let xf = Xform::new(s);
    if !xf.active() {
        return Ok(bytes.to_vec());
    }
    if is_png(bytes) {
        recolor_png(bytes, &xf)
    } else {
        recolor_dib(bytes, &xf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLUE: [u8; 4] = [40, 90, 200, 255];
    const GREY: [u8; 4] = [128, 128, 128, 255];

    fn set(blue: i16, dark: i16) -> crate::Settings {
        crate::Settings {
            blue,
            dark,
            ..Default::default()
        }
    }

    fn lum(p: [u8; 4]) -> f32 {
        WR * p[0] as f32 + WG * p[1] as f32 + WB * p[2] as f32
    }

    fn changed(v: &[u8; 4], s: &crate::Settings) -> [u8; 4] {
        let mut c = *v;
        adjust(&mut c, s);
        c
    }

    fn dib32() -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(&40u32.to_le_bytes());
        b[4..8].copy_from_slice(&2i32.to_le_bytes());
        b[8..12].copy_from_slice(&4i32.to_le_bytes());
        b[14..16].copy_from_slice(&32u16.to_le_bytes());
        for i in 0..4 {
            let o = 40 + i * 4;
            b[o] = 40;
            b[o + 1] = 90;
            b[o + 2] = 160;
            b[o + 3] = 255;
        }
        b
    }

    #[test]
    fn zero_adjust_is_exact() {
        for p in [BLUE, GREY] {
            assert_eq!(changed(&p, &set(0, 0)), p);
        }
    }

    #[test]
    fn zero_recolor_is_exact() {
        let b = dib32();
        assert_eq!(recolor(&b, &set(0, 0)).unwrap(), b);
    }

    #[test]
    fn alpha_is_untouched() {
        let mut v = [12, 34, 56, 255];
        adjust(&mut v, &set(-100, -100));
        assert_eq!(v[3], 255);
        let mut w = [200, 100, 50, 0];
        adjust(&mut w, &set(100, 100));
        assert_eq!(w[3], 0);
    }

    #[test]
    fn neutral_greys_are_unaffected_by_blue() {
        assert_eq!(changed(&GREY, &set(100, 0)), GREY);
        assert_eq!(changed(&GREY, &set(-100, 0)), GREY);
        assert_eq!(
            changed(&[128, 128, 132, 255], &set(100, 0)),
            [128, 128, 132, 255]
        );
    }

    #[test]
    fn saturated_arc_blues_are_unaffected_by_dark() {
        assert_eq!(changed(&BLUE, &set(0, 100)), BLUE);
        assert_eq!(changed(&BLUE, &set(0, -100)), BLUE);
    }

    #[test]
    fn blue_controls_blue_brightness_both_ways() {
        let dark = changed(&BLUE, &set(-100, 0));
        let light = changed(&BLUE, &set(100, 0));
        assert!(lum(dark) < lum(BLUE));
        assert!(lum(light) > lum(BLUE));
    }

    #[test]
    fn dark_controls_neutral_brightness_both_ways() {
        let dark = changed(&GREY, &set(0, -100));
        let light = changed(&GREY, &set(0, 100));
        assert!(lum(dark) < lum(GREY));
        assert!(lum(light) > lum(GREY));
    }

    #[test]
    fn blue_preserves_hue() {
        let out = changed(&BLUE, &set(-60, 0));
        let r0 = BLUE[0] as f32 / BLUE[2] as f32;
        let r1 = out[0] as f32 / out[2] as f32;
        assert!((r0 - r1).abs() < 0.02, "R/B ratio changed: {r0} -> {r1}");
    }

    #[test]
    fn dark_preserves_hue() {
        let base = [180u8, 90, 45, 255];
        let out = changed(&base, &set(0, -50));
        let r0 = base[0] as f32 / base[2] as f32;
        let r1 = out[0] as f32 / out[2] as f32;
        assert!((r0 - r1).abs() < 0.05, "R/B ratio changed: {r0} -> {r1}");
    }

    #[test]
    fn axes_are_independent() {
        assert_eq!(changed(&GREY, &set(-60, 0)), GREY);
        assert_eq!(changed(&BLUE, &set(0, -60)), BLUE);
        assert_ne!(changed(&GREY, &set(0, -60)), GREY);
        assert_ne!(changed(&BLUE, &set(-60, 0)), BLUE);
    }

    #[test]
    fn recolor_dib32_keeps_alpha_and_mask() {
        let b = dib32();
        let out = recolor(&b, &set(0, -50)).unwrap();
        assert_eq!(out.len(), b.len());
        for i in [3usize, 7, 11, 15] {
            assert_eq!(out[i], b[i]);
        }
        assert_eq!(&out[56..64], &b[56..64]);
        assert_ne!(&out[40..52], &b[40..52]);
    }

    #[test]
    fn recolor_dib24_respects_and_mask() {
        // 2x2 icon DIB, 24bpp: row stride is DWORD-aligned to 8 bytes, so the
        // visible pixels sit at 40..43 and 43..46, not at 4-byte steps.
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(&40u32.to_le_bytes());
        b[4..8].copy_from_slice(&2i32.to_le_bytes());
        b[8..12].copy_from_slice(&4i32.to_le_bytes());
        b[14..16].copy_from_slice(&24u16.to_le_bytes());
        for o in [40usize, 43, 48, 51] {
            b[o] = 200;
            b[o + 1] = 90;
            b[o + 2] = 40;
        }
        b[56] = 0x80; // AND mask bit for pixel (0,0)
        let out = recolor(&b, &set(-100, 0)).unwrap();
        assert_eq!(&out[40..43], &b[40..43]); // masked pixel untouched
        assert_ne!(&out[43..46], &b[43..46]); // blue pixel darkened
        assert_ne!(&out[48..51], &b[48..51]);
        assert_eq!(&out[56..64], &b[56..64]); // mask untouched
    }

    #[test]
    fn recolor_indexed_only_touches_palette_rgb() {
        // 4bpp icon DIB with clrUsed=2: 8-byte palette at 40..48, XOR at 48,
        // AND mask at 56. Index byte 0x01 makes pixel (1,0) use palette[1].
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(&40u32.to_le_bytes());
        b[4..8].copy_from_slice(&2i32.to_le_bytes());
        b[8..12].copy_from_slice(&4i32.to_le_bytes());
        b[14..16].copy_from_slice(&4u16.to_le_bytes());
        b[32..36].copy_from_slice(&2u32.to_le_bytes());
        b[40] = 128;
        b[41] = 128;
        b[42] = 128; // palette[0] grey
        b[44] = 200;
        b[45] = 90;
        b[46] = 40; // palette[1] blue
        b[47] = 0xFF; // reserved byte
        b[48] = 0x01; // XOR indices
        let out = recolor(&b, &set(-50, 0)).unwrap();
        assert_eq!(&out[40..44], &b[40..44]); // grey palette entry untouched
        assert_ne!(&out[44..47], &b[44..47]); // blue palette entry darkened
        assert_eq!(out[47], 0xFF);
        assert_eq!(out[48], 0x01); // indices untouched
        assert_eq!(&out[56..64], &b[56..64]); // mask untouched
    }

    #[test]
    fn recolor_png_zero_exact_and_changes() {
        // Uses crate::png (hand codec) instead of the removed image crate;
        // same assertions: zero adjustment is byte-exact, alpha preserved.
        let buf = vec![
            200, 90, 40, 255, 40, 50, 60, 0, 128, 128, 128, 128, 10, 20, 30, 255,
        ];
        let png = crate::png::encode(2, 2, &buf).unwrap();
        assert_eq!(recolor(&png, &set(0, 0)).unwrap(), png);
        let out = recolor(&png, &set(-50, 0)).unwrap();
        assert_ne!(out, png);
        let (_, _, decoded) = crate::png::decode(&out).unwrap();
        let alphas: Vec<u8> = decoded.chunks_exact(4).map(|p| p[3]).collect();
        assert_eq!(alphas, vec![255, 0, 128, 255]);
    }

    #[test]
    fn unsupported_bpp_errors() {
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(&40u32.to_le_bytes());
        b[4..8].copy_from_slice(&2i32.to_le_bytes());
        b[8..12].copy_from_slice(&2i32.to_le_bytes());
        b[14..16].copy_from_slice(&2u16.to_le_bytes());
        assert!(recolor(&b, &set(0, -10)).is_err());
    }
}
