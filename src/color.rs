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
//!
//! Halo strength is independent of brightness: `glow` (0..=100) scales the
//! halo alphas directly, so brightness 0 with glow on still halos, and
//! glow 0 never halos at any brightness.

use anyhow::{anyhow, Result};

const WR: f32 = 0.2126;
const WG: f32 = 0.7152;
const WB: f32 = 0.0722;

struct Xform {
    blue_active: bool,
    dark_active: bool,
    gamma_blue: f32,
    gamma_dark: f32,
    exp_blue: f32,
    exp_dark: f32,
    glow_scale: f32,
}

fn gamma(v: i16) -> f32 {
    let t = (v as f32 / 100.0).clamp(-1.0, 1.0);
    if t >= 0.0 {
        1.0 - 0.45 * t
    } else {
        1.0 - 0.70 * t
    }
}

// Dark-end exposure: below 0 the pow curve fixes white at 255, so highlights
// barely move. An extra multiplier (1.0 at 0 to 0.25 at -100) crushes the
// whole range toward near-black.
fn exposure(v: i16) -> f32 {
    let t = (v as f32 / 100.0).clamp(-1.0, 1.0);
    if t < 0.0 {
        1.0 + 0.75 * t
    } else {
        1.0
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

fn curve(lum: f32, g: f32, exp: f32) -> f32 {
    (255.0 * (lum / 255.0).powf(g) * exp).clamp(0.0, 255.0)
}

impl Xform {
    fn new(s: &crate::Settings) -> Self {
        Self {
            blue_active: s.blue != 0,
            dark_active: s.dark != 0,
            gamma_blue: gamma(s.blue),
            gamma_dark: gamma(s.dark),
            exp_blue: exposure(s.blue),
            exp_dark: exposure(s.dark),
            glow_scale: s.glow.clamp(0, 100) as f32 / 100.0,
        }
    }

    fn brightness_active(&self) -> bool {
        self.blue_active || self.dark_active
    }

    fn active(&self) -> bool {
        self.brightness_active() || self.glow_scale > 0.0
    }

    fn pixel(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        if !self.brightness_active() {
            return [r, g, b];
        }
        let lum = WR * r as f32 + WG * g as f32 + WB * b as f32;
        if lum <= 0.0 {
            return [r, g, b];
        }
        let aff = blue_affinity(r, g, b);
        let blue_lum = if self.blue_active {
            curve(lum, self.gamma_blue, self.exp_blue)
        } else {
            lum
        };
        let dark_lum = if self.dark_active {
            curve(lum, self.gamma_dark, self.exp_dark)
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

    // Crush, then add an AMOLED halo: originally-transparent pixels at
    // Chebyshev distance 1 (alpha 56*glow_scale) or 2 (16*glow_scale) from
    // the silhouette take the mean crushed colour of neighbouring shape
    // pixels. Halo strength depends only on glow, never on the brightness
    // sign or magnitude. Original alpha of every non-zero-alpha pixel is
    // preserved exactly; glow 0 writes no halo.
    fn rgba_sized(&self, buf: &mut [u8], w: usize, h: usize) {
        if buf.len() < w * h * 4 {
            return;
        }
        let mut alphas = vec![0u8; w * h];
        for (i, px) in buf.chunks_exact(4).take(w * h).enumerate() {
            alphas[i] = px[3];
        }
        self.rgba(buf);
        if self.glow_scale <= 0.0 {
            return;
        }
        let crushed = buf[..w * h * 4].to_vec();
        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                if alphas[idx] != 0 {
                    continue;
                }
                let ring = |dist: i32| -> Option<[f32; 3]> {
                    let mut sum = [0f32; 3];
                    let mut n = 0usize;
                    for dy in -dist..=dist {
                        for dx in -dist..=dist {
                            if dx.abs() != dist && dy.abs() != dist {
                                continue;
                            }
                            let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                            if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                                continue;
                            }
                            let ni = ny as usize * w + nx as usize;
                            if alphas[ni] == 0 {
                                continue;
                            }
                            let o = ni * 4;
                            sum[0] += crushed[o] as f32;
                            sum[1] += crushed[o + 1] as f32;
                            sum[2] += crushed[o + 2] as f32;
                            n += 1;
                        }
                    }
                    (n > 0).then(|| [sum[0] / n as f32, sum[1] / n as f32, sum[2] / n as f32])
                };
                let o = idx * 4;
                if let Some(mean) = ring(1) {
                    buf[o] = mean[0].round() as u8;
                    buf[o + 1] = mean[1].round() as u8;
                    buf[o + 2] = mean[2].round() as u8;
                    buf[o + 3] = (56.0 * self.glow_scale).round().clamp(0.0, 255.0) as u8;
                } else if let Some(mean) = ring(2) {
                    buf[o] = mean[0].round() as u8;
                    buf[o + 1] = mean[1].round() as u8;
                    buf[o + 2] = mean[2].round() as u8;
                    buf[o + 3] = (16.0 * self.glow_scale).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// In-place transform of packed RGBA8 (R,G,B,A) pixels. Alpha is never
/// touched. Glow alone is the identity here: the unsized form has no
/// neighbour geometry to halo.
pub fn adjust(rgba: &mut [u8], s: &crate::Settings) {
    let xf = Xform::new(s);
    if xf.brightness_active() {
        xf.rgba(rgba);
    }
}

/// Sized transform: crush plus AMOLED halo on transparent neighbours.
/// Alpha of originally-opaque pixels is preserved exactly.
pub fn adjust_sized(rgba: &mut [u8], w: usize, h: usize, s: &crate::Settings) {
    let xf = Xform::new(s);
    if xf.active() {
        if rgba.len() >= w * h * 4 {
            xf.rgba_sized(rgba, w, h);
        } else {
            xf.rgba(rgba);
        }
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
    xf.rgba_sized(&mut raw, w as usize, h as usize);
    crate::png::encode(w, h, &raw)
}

fn recolor_dib(bytes: &[u8], xf: &Xform) -> Result<Vec<u8>> {
    let plan = parse_plan(bytes).ok_or_else(|| anyhow!("unsupported RT_ICON DIB"))?;
    let mut out = bytes.to_vec();
    match plan.kind {
        Kind::Dib32 => {
            // Build an RGBA view for the sized halo pass. Silhouette is the
            // alpha byte when any is set, else the AND mask (unmasked =
            // visible). All-zero-alpha maskless DIBs get crush only.
            let (w, h) = (plan.width, plan.height);
            let mut rgba = vec![0u8; w * h * 4];
            let mut orig_alpha = vec![0u8; w * h];
            let mut any_alpha = false;
            for y in 0..h {
                for x in 0..w {
                    let p = plan.pixel_offset + y * plan.stride + x * 4;
                    if p + 3 >= bytes.len() {
                        continue;
                    }
                    let i = y * w + x;
                    let a = bytes[p + 3];
                    orig_alpha[i] = a;
                    any_alpha |= a != 0;
                    let synth_a = if a != 0 || plan.mask_offset.is_none() {
                        a
                    } else if masked(bytes, plan.mask_offset.unwrap(), plan.mask_stride, x, y) {
                        0
                    } else if any_alpha {
                        a
                    } else {
                        255
                    };
                    rgba[i * 4] = bytes[p + 2];
                    rgba[i * 4 + 1] = bytes[p + 1];
                    rgba[i * 4 + 2] = bytes[p];
                    rgba[i * 4 + 3] = synth_a;
                }
            }
            // A second pass fixes synthetic alpha when no alpha byte is set
            // anywhere but a mask exists: unmasked pixels are the shape.
            if !any_alpha {
                if let Some(m) = plan.mask_offset {
                    for y in 0..h {
                        for x in 0..w {
                            let i = y * w + x;
                            rgba[i * 4 + 3] = if masked(bytes, m, plan.mask_stride, x, y) {
                                0
                            } else {
                                255
                            };
                        }
                    }
                }
            }
            let before = rgba.clone();
            xf.rgba_sized(&mut rgba, w, h);
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    let p = plan.pixel_offset + y * plan.stride + x * 4;
                    if p + 3 >= out.len() {
                        continue;
                    }
                    let is_halo = before[i * 4 + 3] == 0 && rgba[i * 4 + 3] != 0;
                    out[p] = rgba[i * 4 + 2];
                    out[p + 1] = rgba[i * 4 + 1];
                    out[p + 2] = rgba[i * 4];
                    if is_halo {
                        out[p + 3] = rgba[i * 4 + 3];
                        if let Some(m) = plan.mask_offset {
                            let mi = m + y * plan.mask_stride + (x >> 3);
                            if mi < out.len() {
                                out[mi] &= !(1u8 << (7 - (x & 7)));
                            }
                        }
                    } else {
                        out[p + 3] = orig_alpha[i];
                    }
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

/// Recolor one RT_ICON resource blob (PNG or DIB). Zero brightness with
/// glow 0 is exact; glow alone still halos the sized formats (PNG, DIB32).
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
        set_glow(blue, dark, 0)
    }

    fn set_glow(blue: i16, dark: i16, glow: i16) -> crate::Settings {
        crate::Settings {
            blue,
            dark,
            glow,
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
        let out = recolor(&png, &set_glow(-50, 0, 35)).unwrap();
        assert_ne!(out, png);
        let (_, _, decoded) = crate::png::decode(&out).unwrap();
        let alphas: Vec<u8> = decoded.chunks_exact(4).map(|p| p[3]).collect();
        // Opaque/semi alphas preserved; the transparent pixel next to the
        // shape gains a halo scaled by glow (56 * 35/100 = 20).
        assert_eq!(alphas[0], 255);
        assert_eq!(alphas[2], 128);
        assert_eq!(alphas[3], 255);
        assert_eq!(alphas[1], 20, "halo alpha {}", alphas[1]);
    }

    fn sized_fixture() -> Vec<u8> {
        // 9x9: centre 3x3 grey 200 opaque at (3..6,3..6), rest transparent.
        let mut v = vec![0u8; 9 * 9 * 4];
        for y in 3..6 {
            for x in 3..6 {
                let o = (y * 9 + x) * 4;
                v[o] = 200;
                v[o + 1] = 200;
                v[o + 2] = 200;
                v[o + 3] = 255;
            }
        }
        v
    }

    #[test]
    fn glow_at_minus_100() {
        // Full glow (100) preserves the original 56/16 ring alphas.
        let mut v = sized_fixture();
        adjust_sized(&mut v, 9, 9, &set_glow(-100, -100, 100));
        let a = |x: usize, y: usize| v[(y * 9 + x) * 4 + 3];
        assert_eq!(a(4, 4), 255);
        assert_eq!(a(4, 2), 56);
        assert_eq!(a(4, 1), 16);
        assert_eq!(a(0, 0), 0);
        assert!(v[(2 * 9 + 4) * 4] > 0);
    }

    #[test]
    fn glow_off_writes_no_halo_at_any_brightness() {
        for (blue, dark) in [(-100, -100), (0, 0), (100, 100)] {
            let orig = sized_fixture();
            let mut v = orig.clone();
            adjust_sized(&mut v, 9, 9, &set_glow(blue, dark, 0));
            for y in 0..9 {
                for x in 0..9 {
                    let o = (y * 9 + x) * 4;
                    assert_eq!(
                        v[o + 3], orig[o + 3],
                        "alpha at {x},{y} glow 0 blue {blue} dark {dark}"
                    );
                }
            }
        }
        // Opaque pixels still darken with glow off.
        let mut v = sized_fixture();
        adjust_sized(&mut v, 9, 9, &set_glow(-100, -100, 0));
        assert!(v[(4 * 9 + 4) * 4] < 200);
    }

    #[test]
    fn glow_on_halos_at_zero_and_positive_brightness() {
        for (blue, dark) in [(0, 0), (100, 100)] {
            let mut v = sized_fixture();
            adjust_sized(&mut v, 9, 9, &set_glow(blue, dark, 100));
            let a = |x: usize, y: usize| v[(y * 9 + x) * 4 + 3];
            assert_eq!(a(4, 4), 255);
            assert_eq!(a(4, 2), 56, "blue {blue} dark {dark} ring 1");
            assert_eq!(a(4, 1), 16, "blue {blue} dark {dark} ring 2");
            assert_eq!(a(0, 0), 0);
        }
    }

    #[test]
    fn glow_scales_monotonically() {
        let mut prev1 = 0u8;
        let mut prev2 = 0u8;
        for (glow, want1, want2) in [
            (0i16, 0u8, 0u8),
            (25, 14, 4),
            (50, 28, 8),
            (75, 42, 12),
            (100, 56, 16),
        ] {
            // Brightness 0 throughout: halo strength is glow-only.
            let mut v = sized_fixture();
            adjust_sized(&mut v, 9, 9, &set_glow(0, 0, glow));
            let a1 = v[(2 * 9 + 4) * 4 + 3];
            let a2 = v[(1 * 9 + 4) * 4 + 3];
            assert_eq!(a1, want1, "glow {glow} ring 1");
            assert_eq!(a2, want2, "glow {glow} ring 2");
            assert!(a1 >= prev1 && a2 >= prev2, "glow {glow} not monotonic");
            prev1 = a1;
            prev2 = a2;
        }
        // The default glow (35) scales the inner ring to 20.
        let mut v = sized_fixture();
        adjust_sized(&mut v, 9, 9, &crate::Settings::default());
        assert_eq!(v[(2 * 9 + 4) * 4 + 3], 20);
    }

    #[test]
    fn opaque_darkens_monotonically_exact() {
        let cases: [(i16, [u8; 5]); 2] = [(-100, [1, 3, 9, 20, 42]), (-60, [3, 10, 27, 53, 99])];
        for (val, want) in cases {
            for (i, g) in [16u8, 40, 80, 128, 200].iter().enumerate() {
                let out = changed(&[*g, *g, *g, 255], &set(val, val));
                assert_eq!(out[0], want[i], "grey {g} at {val}");
                assert_eq!([out[0], out[1], out[2]], [want[i]; 3]);
                assert_eq!(out[3], 255);
            }
        }
        let at = |val: i16| changed(&[128, 128, 128, 128], &set(val, val))[0];
        assert!(at(-100) < at(-60));
        assert_eq!(at(-60), 53);
        assert_eq!(at(0), 128);
        assert_eq!(changed(&[128, 128, 128, 128], &set(-100, -100))[3], 128);
    }

    #[test]
    fn recolor_png_glow_ring() {
        let buf = sized_fixture();
        let png = crate::png::encode(9, 9, &buf).unwrap();
        let out = recolor(&png, &set_glow(-100, -100, 100)).unwrap();
        let (_, _, decoded) = crate::png::decode(&out).unwrap();
        let a = |x: usize, y: usize| decoded[(y * 9 + x) * 4 + 3];
        assert_eq!(a(4, 4), 255);
        assert_eq!(a(4, 2), 56);
        assert_eq!(a(4, 1), 16);
        assert_eq!(a(0, 0), 0);
    }

    #[test]
    fn recolor_halos_png_at_zero_brightness_when_glow_on() {
        let png = crate::png::encode(9, 9, &sized_fixture()).unwrap();
        let out = recolor(&png, &set_glow(0, 0, 100)).unwrap();
        let (_, _, decoded) = crate::png::decode(&out).unwrap();
        assert_eq!(decoded[(2 * 9 + 4) * 4 + 3], 56);
        assert_eq!(decoded[(1 * 9 + 4) * 4 + 3], 16);
        // Centre colour is untouched at brightness 0.
        assert_eq!(decoded[(4 * 9 + 4) * 4], 200);
    }

    #[test]
    fn recolor_dib32_glow() {
        let mut b = vec![0u8; 40 + 196 + 28];
        b[0..4].copy_from_slice(&40u32.to_le_bytes());
        b[4..8].copy_from_slice(&7i32.to_le_bytes());
        b[8..12].copy_from_slice(&14i32.to_le_bytes());
        b[14..16].copy_from_slice(&32u16.to_le_bytes());
        for y in 2..5 {
            for x in 2..5 {
                let o = 40 + (y * 7 + x) * 4;
                b[o] = 200;
                b[o + 1] = 200;
                b[o + 2] = 200;
                b[o + 3] = 255;
            }
        }
        for i in 236..264 {
            b[i] = 0xFF;
        }
        let out = recolor(&b, &set_glow(-100, -100, 100)).unwrap();
        let a = |x: usize, y: usize| out[40 + (y * 7 + x) * 4 + 3];
        assert_eq!(a(3, 3), 255);
        assert_eq!(a(3, 1), 56);
        assert_eq!(a(3, 0), 16);
        assert_eq!(out[236 + 4] & 0b0001_0000, 0);
        assert_ne!(out[236 + 12] & 0b0001_0000, 0);
        assert_eq!(recolor(&b, &set(0, 0)).unwrap(), b);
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
