use crate::gdi;
use crate::res::{self, ResEntry, UpdateOp};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

const RT_ICON: i32 = 3;
const RT_GROUP_ICON: i32 = 14;
const MAX_OPS: usize = 1200;
const MAX_SESSION_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Dib32,
    Dib24,
    Indexed,
    Png,
}

#[derive(Clone, Debug)]
struct BitmapPlan {
    ok: bool,
    kind: Kind,
    width: usize,
    height: usize,
    bpp: u16,
    stride: usize,
    pixel_offset: usize,
    pixel_bytes: usize,
    palette_offset: usize,
    palette_count: usize,
    mask_offset: isize,
    mask_stride: usize,
}

impl Default for BitmapPlan {
    fn default() -> Self {
        BitmapPlan {
            ok: false,
            kind: Kind::Indexed,
            width: 0,
            height: 0,
            bpp: 0,
            stride: 0,
            pixel_offset: 0,
            pixel_bytes: 0,
            palette_offset: 0,
            palette_count: 0,
            mask_offset: -1,
            mask_stride: 0,
        }
    }
}

fn u16le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn i32le(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn lum(r: f64, g: f64, b: f64) -> f64 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn effective_factor(mean: f64, visible: i32, k: f64, floor: f64) -> f64 {
    let mut eff = k;
    if visible > 0 && mean > 0.0 {
        let need = floor / mean;
        if need >= 1.0 {
            eff = 1.0;
        } else if need > k {
            eff = need;
        }
    }
    eff
}

fn masked(b: &[u8], mask_off: usize, mask_stride: usize, x: usize, y: usize) -> bool {
    let i = mask_off + y * mask_stride + (x >> 3);
    ((b[i] >> (7 - (x & 7))) & 1) == 1
}

fn index_at(b: &[u8], off: usize, stride: usize, bpp: u16, x: usize, y: usize) -> usize {
    let row = off + y * stride;
    match bpp {
        8 => b[row + x] as usize,
        4 => {
            let v = b[row + (x >> 1)];
            if (x & 1) == 0 {
                (v >> 4) as usize
            } else {
                (v & 0xF) as usize
            }
        }
        _ => ((b[row + (x >> 3)] >> (7 - (x & 7))) & 1) as usize,
    }
}

fn get_bitmap_plan(b: &[u8]) -> BitmapPlan {
    let mut r = BitmapPlan::default();
    if b.len() < 40 {
        return r;
    }
    let bi_size = u32le(b, 0) as usize;
    if bi_size < 40 || bi_size > b.len() {
        return r;
    }
    let w = i32le(b, 4);
    let hdr_h = i32le(b, 8);
    let bpp = u16le(b, 14);
    let comp = u32le(b, 16);
    let clr_used = u32le(b, 32);
    if comp != 0 || ![1u16, 4, 8, 24, 32].contains(&bpp) || w <= 0 || hdr_h <= 0 {
        return r;
    }
    let w = w as usize;
    let hdr_h = hdr_h as usize;
    let pal_count = if bpp <= 8 {
        if clr_used > 0 {
            clr_used as usize
        } else {
            1usize << bpp
        }
    } else {
        0
    };
    let pal_off = bi_size;
    let stride = (w * bpp as usize + 31) / 32 * 4;
    let mask_stride = (w + 31) / 32 * 4;
    let pixels_at = pal_off + pal_count * 4;
    for h in [hdr_h / 2, hdr_h] {
        if h == 0 {
            continue;
        }
        let icon_format = hdr_h == 2 * h;
        let mut need = pixels_at + stride * h;
        if icon_format {
            need += mask_stride * h;
        }
        if need <= b.len() {
            r.ok = true;
            r.width = w;
            r.height = h;
            r.bpp = bpp;
            r.stride = stride;
            r.pixel_offset = pixels_at;
            r.pixel_bytes = stride * h;
            r.palette_offset = pal_off;
            r.palette_count = pal_count;
            r.mask_stride = mask_stride;
            r.mask_offset = if icon_format {
                (pixels_at + stride * h) as isize
            } else {
                -1
            };
            r.kind = if bpp == 32 {
                Kind::Dib32
            } else if bpp == 24 {
                Kind::Dib24
            } else {
                Kind::Indexed
            };
            return r;
        }
    }
    r
}

fn pack(r: f64, g: f64, b: f64, n: i32) -> [f64; 4] {
    if n == 0 {
        [0.0, 0.0, 0.0, 0.0]
    } else {
        let d = n as f64;
        [r / d, g / d, b / d, n as f64]
    }
}

fn stats32(b: &[u8], off: usize, pixel_bytes: usize) -> [f64; 4] {
    let (mut r, mut g, mut bl, mut n) = (0.0f64, 0.0f64, 0.0f64, 0i32);
    let mut i = 0usize;
    while i < pixel_bytes {
        if b[off + i + 3] >= 128 {
            bl += b[off + i] as f64;
            g += b[off + i + 1] as f64;
            r += b[off + i + 2] as f64;
            n += 1;
        }
        i += 4;
    }
    pack(r, g, bl, n)
}

fn stats24(
    b: &[u8],
    off: usize,
    stride: usize,
    w: usize,
    h: usize,
    mask_off: isize,
    mask_stride: usize,
) -> [f64; 4] {
    let (mut r, mut g, mut bl, mut n) = (0.0f64, 0.0f64, 0.0f64, 0i32);
    for y in 0..h {
        let row = off + y * stride;
        for x in 0..w {
            if mask_off >= 0 && masked(b, mask_off as usize, mask_stride, x, y) {
                continue;
            }
            let p = row + x * 3;
            bl += b[p] as f64;
            g += b[p + 1] as f64;
            r += b[p + 2] as f64;
            n += 1;
        }
    }
    pack(r, g, bl, n)
}

fn stats_indexed(
    b: &[u8],
    pal_off: usize,
    pal_count: usize,
    pix_off: usize,
    stride: usize,
    w: usize,
    h: usize,
    bpp: u16,
    mask_off: isize,
    mask_stride: usize,
) -> [f64; 4] {
    let (mut r, mut g, mut bl, mut n) = (0.0f64, 0.0f64, 0.0f64, 0i32);
    for y in 0..h {
        for x in 0..w {
            if mask_off >= 0 && masked(b, mask_off as usize, mask_stride, x, y) {
                continue;
            }
            let idx = index_at(b, pix_off, stride, bpp, x, y);
            if idx >= pal_count {
                continue;
            }
            let p = pal_off + idx * 4;
            bl += b[p] as f64;
            g += b[p + 1] as f64;
            r += b[p + 2] as f64;
            n += 1;
        }
    }
    pack(r, g, bl, n)
}

fn get_stats(b: &[u8], p: &BitmapPlan) -> [f64; 4] {
    match p.kind {
        Kind::Dib32 => stats32(b, p.pixel_offset, p.pixel_bytes),
        Kind::Dib24 => stats24(
            b,
            p.pixel_offset,
            p.stride,
            p.width,
            p.height,
            p.mask_offset,
            p.mask_stride,
        ),
        Kind::Indexed => stats_indexed(
            b,
            p.palette_offset,
            p.palette_count,
            p.pixel_offset,
            p.stride,
            p.width,
            p.height,
            p.bpp,
            p.mask_offset,
            p.mask_stride,
        ),
        Kind::Png => unreachable!(),
    }
}

fn mul_channel(v: u8, k: f64) -> u8 {
    (v as f64 * k).round() as u8
}

fn mul32(s: &[u8], d: &mut [u8], off: usize, pixel_bytes: usize, k: f64) -> i64 {
    let mut ch = 0i64;
    let mut i = 0usize;
    while i < pixel_bytes {
        for c in 0..3 {
            let v = s[off + i + c];
            let nv = mul_channel(v, k);
            if nv != v {
                d[off + i + c] = nv;
                ch += 1;
            }
        }
        i += 4;
    }
    ch
}

fn mul24(
    s: &[u8],
    d: &mut [u8],
    off: usize,
    stride: usize,
    w: usize,
    h: usize,
    k: f64,
) -> i64 {
    let mut ch = 0i64;
    for y in 0..h {
        let row = off + y * stride;
        for x in 0..w {
            for c in 0..3 {
                let v = s[row + x * 3 + c];
                let nv = mul_channel(v, k);
                if nv != v {
                    d[row + x * 3 + c] = nv;
                    ch += 1;
                }
            }
        }
    }
    ch
}

fn mul_palette(s: &[u8], d: &mut [u8], pal_off: usize, pal_count: usize, k: f64) -> i64 {
    let mut ch = 0i64;
    for i in 0..pal_count {
        let p = pal_off + i * 4;
        for c in 0..3 {
            let v = s[p + c];
            let nv = mul_channel(v, k);
            if nv != v {
                d[p + c] = nv;
                ch += 1;
            }
        }
    }
    ch
}

fn bitmap_recolored(b: &[u8], p: &BitmapPlan, k: f64) -> (Vec<u8>, [f64; 4], i64) {
    let mut out = b.to_vec();
    let changed = match p.kind {
        Kind::Dib32 => mul32(b, &mut out, p.pixel_offset, p.pixel_bytes, k),
        Kind::Dib24 => mul24(b, &mut out, p.pixel_offset, p.stride, p.width, p.height, k),
        Kind::Indexed => mul_palette(b, &mut out, p.palette_offset, p.palette_count, k),
        Kind::Png => unreachable!(),
    };
    let st = get_stats(&out, p);
    (out, st, changed)
}

struct Analysis {
    entry: ResEntry,
    kind: Kind,
    plan: Option<BitmapPlan>,
    is_png: bool,
    r: f64,
    g: f64,
    b: f64,
    visible: i32,
    lum: f64,
    spread: f64,
    neutral: bool,
    keff: f64,
    group_key: String,
    ungrouped: bool,
}

struct GroupInfo {
    keff: f64,
}

struct Planned {
    idx: usize,
    new: Vec<u8>,
    changed: i64,
    floor_clamped: bool,
    floor_held: bool,
}

fn spread_of(st: [f64; 4]) -> f64 {
    let hi = st[0].max(st[1]).max(st[2]);
    let lo = st[0].min(st[1]).min(st[2]);
    hi - lo
}

fn ekey(e: &ResEntry) -> String {
    format!("{}|{}", e.name_form, e.lang)
}

pub fn recolor_file(src: &Path, dest: &Path, k: f64, floor: f64) -> Result<String, String> {
    let verbose = std::env::var_os("ARC_PREPARE_VERBOSE").is_some();
    let mut lines: Vec<String> = Vec::new();

    let mut icons = res::read_type(src, RT_ICON)?;
    icons.sort_by_key(|e| e.name_int);
    let source_sha = crate::sha::sha256_file(src)?;
    lines.push(format!(
        "SOURCE {} size={} sha256={} RT_ICON={}",
        src.file_name().unwrap_or_default().to_string_lossy(),
        fs::metadata(src).map_err(|e| format!("stat source: {}", e))?.len(),
        source_sha,
        icons.len()
    ));

    let mut analysis: Vec<Analysis> = Vec::new();
    let mut unsupported: Vec<(String, usize)> = Vec::new();
    for e in icons {
        let is_png = e.data.len() >= 4
            && e.data[0] == 0x89
            && e.data[1] == 0x50
            && e.data[2] == 0x4E
            && e.data[3] == 0x47;
        let (st, plan, kind) = if is_png {
            (gdi::png_stats(&e.data)?, None, Kind::Png)
        } else {
            let p = get_bitmap_plan(&e.data);
            if !p.ok {
                unsupported.push((e.name_form.clone(), e.data.len()));
                continue;
            }
            let kind = p.kind;
            let st = get_stats(&e.data, &p);
            (st, Some(p), kind)
        };
        let spread = spread_of(st);
        analysis.push(Analysis {
            entry: e,
            kind,
            plan,
            is_png,
            r: st[0],
            g: st[1],
            b: st[2],
            visible: st[3] as i32,
            lum: lum(st[0], st[1], st[2]),
            spread,
            neutral: spread <= 6.0,
            keff: 0.0,
            group_key: String::new(),
            ungrouped: false,
        });
    }
    for (name, len) in &unsupported {
        lines.push(format!("UNSUPPORTED {} {} B", name, len));
    }

    let mut by_nid: HashMap<String, usize> = HashMap::new();
    for (i, a) in analysis.iter().enumerate() {
        by_nid.entry(a.entry.name_form.clone()).or_insert(i);
    }

    let mut groups = res::read_type(src, RT_GROUP_ICON)?;
    groups.sort_by_key(|e| e.name_int);
    let mut group_info: HashMap<String, GroupInfo> = HashMap::new();
    let mut icon_groups: HashMap<String, Vec<String>> = HashMap::new();
    let mut group_order: Vec<String> = Vec::new();
    for g in &groups {
        if g.data.len() < 6 {
            continue;
        }
        let count = u16le(&g.data, 4) as usize;
        let mut seen: HashSet<String> = HashSet::new();
        let mut members: Vec<usize> = Vec::new();
        for i in 0..count {
            let off = 6 + i * 14;
            if off + 14 > g.data.len() {
                continue;
            }
            let nid = format!("#{}", u16le(&g.data, off + 12));
            if !seen.insert(nid.clone()) {
                continue;
            }
            if let Some(&idx) = by_nid.get(&nid) {
                members.push(idx);
            }
        }
        if members.is_empty() {
            continue;
        }
        let mut vis = 0i32;
        let (mut sr, mut sg, mut sb) = (0.0f64, 0.0f64, 0.0f64);
        for &m in &members {
            let a = &analysis[m];
            if a.visible <= 0 {
                continue;
            }
            vis += a.visible;
            sr += a.r * a.visible as f64;
            sg += a.g * a.visible as f64;
            sb += a.b * a.visible as f64;
        }
        let mean_lum = if vis > 0 {
            lum(sr / vis as f64, sg / vis as f64, sb / vis as f64)
        } else {
            0.0
        };
        let eff = effective_factor(mean_lum, vis, k, floor);
        let gk = format!("{}|{}", g.name_form, g.lang);
        if verbose {
            lines.push(format!(
                "GROUP {} lang={} members={} meanLum={:.2} visible={} kEff={:.4}",
                g.name_form,
                g.lang,
                members.len(),
                mean_lum,
                vis,
                eff
            ));
        }
        for &m in &members {
            icon_groups
                .entry(ekey(&analysis[m].entry))
                .or_default()
                .push(gk.clone());
        }
        group_info.insert(gk.clone(), GroupInfo { keff: eff });
        group_order.push(gk.clone());
    }

    let mut group_conflicts = 0usize;
    for a in &mut analysis {
        let ik = ekey(&a.entry);
        if let Some(gks) = icon_groups.get(&ik) {
            a.group_key = gks[0].clone();
            a.keff = group_info[&gks[0]].keff;
            for other in gks {
                if other != &gks[0] && (group_info[other].keff - a.keff).abs() > 0.0001 {
                    group_conflicts += 1;
                }
            }
        } else {
            a.ungrouped = true;
            a.keff = effective_factor(a.lum, a.visible, k, floor);
        }
    }

    let mut planned: Vec<Planned> = Vec::new();
    let mut violations: Vec<String> = Vec::new();
    let mut skipped_transparent = 0usize;
    let (mut guard_neutral, mut guard_chromatic) = (0usize, 0usize);
    for (idx, a) in analysis.iter().enumerate() {
        if a.visible == 0 {
            skipped_transparent += 1;
            continue;
        }
        let eff = a.keff;
        let (new_bytes, out_st, changed) = if a.is_png {
            gdi::png_recolored(&a.entry.data, eff)?
        } else {
            bitmap_recolored(&a.entry.data, a.plan.as_ref().unwrap(), eff)
        };
        let out_spread = spread_of(out_st);
        let dev = (out_st[0] - a.r * eff)
            .abs()
            .max((out_st[1] - a.g * eff).abs())
            .max((out_st[2] - a.b * eff).abs());
        let bad = if dev > 1.0 {
            Some(format!("off neutral axis: channel mean deviation {:.2}", dev))
        } else if a.neutral && out_spread > 6.0 {
            Some(format!(
                "dyed grey: neutral group output spread {:.2} > 6",
                out_spread
            ))
        } else if !a.neutral && (out_spread - a.spread * eff).abs() > 2.0 {
            Some(format!(
                "chroma drift: output spread {:.2} != source*{:.2}",
                out_spread, eff
            ))
        } else {
            None
        };
        if let Some(reason) = bad {
            violations.push(format!(
                "{} [{}] {:?} - {}",
                a.entry.name_form, a.group_key, a.kind, reason
            ));
            continue;
        }
        if a.neutral {
            guard_neutral += 1;
        } else {
            guard_chromatic += 1;
        }
        if verbose {
            lines.push(format!(
                "PLAN {} kEff={:.4} outSpread={:.2} changed={} B",
                a.entry.name_form, eff, out_spread, changed
            ));
        }
        planned.push(Planned {
            idx,
            new: new_bytes,
            changed,
            floor_clamped: eff > k,
            floor_held: eff >= 1.0,
        });
    }
    for v in &violations {
        lines.push(format!("GUARD-REJECT {}", v));
    }
    if !violations.is_empty() {
        return Err(format!(
            "Nothing written: {} entr(y/ies) failed the neutral-axis guard",
            violations.len()
        ));
    }
    let _ = &group_order;

    let mut icon_len: HashMap<String, usize> = HashMap::new();
    for p in &planned {
        icon_len.insert(ekey(&analysis[p.idx].entry), p.new.len());
    }
    let mut group_plans: Vec<(ResEntry, Vec<u8>)> = Vec::new();
    for g in &groups {
        let mut nb = g.data.clone();
        if nb.len() < 6 {
            continue;
        }
        let count = u16le(&nb, 4) as usize;
        let mut touched = 0usize;
        for i in 0..count {
            let off = 6 + i * 14;
            if off + 14 > nb.len() {
                continue;
            }
            let nid = u16le(&nb, off + 12);
            let key = format!("#{}|{}", nid, g.lang);
            if let Some(&new_len) = icon_len.get(&key) {
                if u32le(&nb, off + 8) as usize != new_len {
                    nb[off + 8..off + 12].copy_from_slice(&(new_len as u32).to_le_bytes());
                    touched += 1;
                }
            }
        }
        if touched > 0 {
            group_plans.push((g.clone(), nb));
        }
    }

    let counts = (
        planned.iter().filter(|p| analysis[p.idx].kind == Kind::Dib32).count(),
        planned.iter().filter(|p| analysis[p.idx].kind == Kind::Dib24).count(),
        planned.iter().filter(|p| analysis[p.idx].kind == Kind::Indexed).count(),
        planned.iter().filter(|p| analysis[p.idx].kind == Kind::Png).count(),
    );
    let total_changed: i64 = planned.iter().map(|p| p.changed).sum();
    let clamped = planned.iter().filter(|p| p.floor_clamped).count();
    let held = planned.iter().filter(|p| p.floor_held).count();
    let ungrouped = analysis.iter().filter(|a| a.ungrouped).count();
    lines.push(format!(
        "RECOLOR-PLAN file={} entries={} dib32={} dib24={} dib_indexed={} png={} unsupported={} groups={} ungrouped={} floorClamped={} floorHeld={} skippedTransparent={} guardNeutral={} guardChromatic={} guardViolations={} groupConflicts={} groupsResized={} changedBytes={} k={} floor={}",
        src.file_name().unwrap_or_default().to_string_lossy(),
        analysis.len() + unsupported.len(),
        counts.0,
        counts.1,
        counts.2,
        counts.3,
        unsupported.len(),
        group_info.len(),
        ungrouped,
        clamped,
        held,
        skipped_transparent,
        guard_neutral,
        guard_chromatic,
        violations.len(),
        group_conflicts,
        group_plans.len(),
        total_changed,
        k,
        floor
    ));

    let mut ops: Vec<UpdateOp> = Vec::with_capacity(planned.len() + group_plans.len());
    for p in &planned {
        let a = &analysis[p.idx];
        ops.push(UpdateOp {
            typ: RT_ICON,
            name_form: a.entry.name_form.clone(),
            name_is_int: a.entry.name_is_int,
            lang: a.entry.lang,
            data: p.new.clone(),
        });
    }
    for (g, nb) in &group_plans {
        ops.push(UpdateOp {
            typ: RT_GROUP_ICON,
            name_form: g.name_form.clone(),
            name_is_int: g.name_is_int,
            lang: g.lang,
            data: nb.clone(),
        });
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dest dir: {}", e))?;
    }
    fs::copy(src, dest).map_err(|e| format!("copy source to dest: {}", e))?;
    if let Err(e) = res::write_ops(dest, &ops, MAX_OPS, MAX_SESSION_BYTES) {
        let _ = fs::remove_file(dest);
        return Err(e);
    }

    let dest_icons = res::read_type(dest, RT_ICON)?;
    let mut back: HashMap<String, &[u8]> = HashMap::new();
    for e in &dest_icons {
        back.insert(ekey(e), &e.data);
    }
    let mut bad: Vec<String> = Vec::new();
    for p in &planned {
        let key = ekey(&analysis[p.idx].entry);
        match back.get(&key) {
            None => bad.push(format!("{}(absent)", key)),
            Some(v) if *v != p.new.as_slice() => bad.push(format!("{}(differs)", key)),
            _ => {}
        }
    }
    let dest_groups = res::read_type(dest, RT_GROUP_ICON)?;
    let mut back_groups: HashMap<String, &[u8]> = HashMap::new();
    for g in &dest_groups {
        back_groups.insert(ekey(g), &g.data);
    }
    for (g, nb) in &group_plans {
        let key = ekey(g);
        match back_groups.get(&key) {
            None => bad.push(format!("{}(group absent)", key)),
            Some(v) if *v != nb.as_slice() => bad.push(format!("{}(group differs)", key)),
            _ => {}
        }
    }
    let mut dest_len: HashMap<String, usize> = HashMap::new();
    for e in &dest_icons {
        dest_len.insert(ekey(e), e.data.len());
    }
    let mut size_checked = 0usize;
    let mut size_bad = 0usize;
    for g in &dest_groups {
        let gb = &g.data;
        if gb.len() < 6 {
            continue;
        }
        let count = u16le(gb, 4) as usize;
        for i in 0..count {
            let off = 6 + i * 14;
            if off + 14 > gb.len() {
                continue;
            }
            let nid = u16le(gb, off + 12);
            let key = format!("#{}|{}", nid, g.lang);
            if let Some(&len) = dest_len.get(&key) {
                size_checked += 1;
                if u32le(gb, off + 8) as usize != len {
                    size_bad += 1;
                }
            }
        }
    }
    let dest_size = fs::metadata(dest).map_err(|e| format!("stat dest: {}", e))?.len();
    let dest_sha = crate::sha::sha256_file(dest)?;
    lines.push(format!(
        "DEST {} size={} sha256={}",
        dest.file_name().unwrap_or_default().to_string_lossy(),
        dest_size,
        dest_sha
    ));
    lines.push(format!(
        "CHECK group-sizes: {}/{} directory entries declare the RT_ICON length they name ({} bad)",
        size_checked - size_bad,
        size_checked,
        size_bad
    ));
    if !bad.is_empty() || size_bad > 0 {
        return Err(format!("RECOLOR: FAIL readback mismatches: {}", bad.join(",")));
    }
    lines.push(format!(
        "RECOLOR: PASS entries={} recolored={} unsupported={} floorClamped={} floorHeld={} changedBytes={} groupsResized={} size {}->{} k={} floor={}",
        analysis.len() + unsupported.len(),
        planned.len(),
        unsupported.len(),
        clamped,
        held,
        total_changed,
        group_plans.len(),
        fs::metadata(src).map_err(|e| format!("stat source: {}", e))?.len(),
        dest_size,
        k,
        floor
    ));
    Ok(lines.join("\n"))
}