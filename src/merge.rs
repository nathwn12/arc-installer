//! PE RT_ICON / RT_GROUP_ICON merge for the ARC icon theme.
//!
//! Faithful port of `bin/Merge-IconTheme.ps1` to native Rust. Resources are
//! read by parsing the PE resource directory directly from bytes: no DLL is
//! ever loaded or executed. The merged file is written by applying the native
//! Win32 resource updater to a fresh copy of the original, so every non-icon
//! resource (MUI, version, string, ...) is preserved verbatim.
//!
//! Safety: `merge` never mutates the original or the theme bytes; it writes a
//! new output file and refuses paths under the live Windows directory.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

const RT_ICON: &str = "#3";
const RT_GROUP_ICON: &str = "#14";
const MUI: &str = "MUI";
const MAX_OPS_PER_SESSION: usize = 1200;
const MAX_BYTES_PER_SESSION: usize = 8 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Minimal PE + resource-directory reader (pure data, no LoadLibrary)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Section {
    va: u32,
    vsize: u32,
    raw_size: u32,
    raw_ptr: u32,
}

struct PeInfo {
    sections: Vec<Section>,
    res_rva: u32,
    res_size: u32,
}

fn rd_u16(b: &[u8], o: usize) -> Result<u16> {
    let s = b
        .get(o..o + 2)
        .ok_or_else(|| anyhow!("PE truncated at {o}"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn rd_u32(b: &[u8], o: usize) -> Result<u32> {
    let s = b
        .get(o..o + 4)
        .ok_or_else(|| anyhow!("PE truncated at {o}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn parse_pe(b: &[u8]) -> Result<PeInfo> {
    if b.len() < 64 || b[0] != b'M' || b[1] != b'Z' {
        bail!("not an MZ/PE image");
    }
    let lf = rd_u32(b, 0x3c)? as usize;
    if lf + 24 > b.len() || b.get(lf..lf + 4) != Some(b"PE\0\0".as_slice()) {
        bail!("missing PE signature");
    }
    let nsec = rd_u16(b, lf + 6)? as usize;
    let optsz = rd_u16(b, lf + 20)? as usize;
    let opt = lf + 24;
    let magic = rd_u16(b, opt)?;
    let (dd_off, nrva_off) = if magic == 0x20b {
        (112usize, 108usize)
    } else {
        (96usize, 92usize)
    };
    let dd = opt + dd_off;
    if dd + 32 > b.len() || opt + nrva_off + 4 > b.len() {
        bail!("truncated optional header");
    }
    if rd_u32(b, opt + nrva_off)? < 3 {
        bail!("no resource data directory");
    }
    let res_rva = rd_u32(b, dd + 16)?;
    let res_size = rd_u32(b, dd + 20)?;
    let sh = opt + optsz;
    let mut sections = Vec::with_capacity(nsec);
    for i in 0..nsec {
        let o = sh + i.saturating_mul(40);
        if o + 40 > b.len() {
            bail!("truncated section table");
        }
        sections.push(Section {
            va: rd_u32(b, o + 12)?,
            vsize: rd_u32(b, o + 8)?,
            raw_size: rd_u32(b, o + 16)?,
            raw_ptr: rd_u32(b, o + 20)?,
        });
    }
    Ok(PeInfo {
        sections,
        res_rva,
        res_size,
    })
}

fn rva_to_off(info: &PeInfo, b: &[u8], rva: u32, len: usize) -> Result<usize> {
    for s in &info.sections {
        let span = s.vsize.max(s.raw_size) as u64;
        if rva >= s.va {
            let d = (rva as u64) - (s.va as u64);
            if d < span {
                let off = (s.raw_ptr as usize)
                    .checked_add(d as usize)
                    .ok_or_else(|| anyhow!("RVA overflow"))?;
                if off <= b.len() && len <= b.len() - off {
                    return Ok(off);
                }
                bail!("resource data out of file bounds");
            }
        }
    }
    bail!("RVA {rva:#x} not in any section");
}

#[derive(Clone, Debug)]
struct ResEntry {
    type_is_int: bool,
    type_int: u32,
    type_form: String,
    name_is_int: bool,
    name_int: u32,
    name_form: String,
    lang: u16,
    data: Vec<u8>,
}

// returns (name, offsetToData, isSubdirectory)
fn dir_entries(b: &[u8], base: usize, dir_off: u32) -> Result<Vec<(u32, u32, bool)>> {
    let off = base
        .checked_add(dir_off as usize)
        .ok_or_else(|| anyhow!("directory offset overflow"))?;
    let named = rd_u16(b, off + 12)? as usize;
    let ids = rd_u16(b, off + 14)? as usize;
    let n = named + ids;
    if off + 16 + n.saturating_mul(8) > b.len() {
        bail!("resource directory out of bounds");
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let e = off + 16 + i * 8;
        let name = rd_u32(b, e)?;
        let od = rd_u32(b, e + 4)?;
        // IMAGE_RESOURCE_DIRECTORY_ENTRY.OffsetToData: bit 31 set => offset
        // to a subdirectory (relative to the resource base); clear => offset
        // to an IMAGE_RESOURCE_DATA_ENTRY.
        out.push((name, od, od & 0x8000_0000 != 0));
    }
    Ok(out)
}

fn form_of(b: &[u8], base: usize, name: u32) -> Result<(bool, u32, String)> {
    if name & 0x8000_0000 == 0 {
        let id = name & 0xffff;
        Ok((true, id, format!("#{id}")))
    } else {
        let p = base + (name & 0x7fff_ffff) as usize;
        let len = rd_u16(b, p)? as usize;
        if p + 2 + len.saturating_mul(2) > b.len() {
            bail!("resource name string out of bounds");
        }
        let mut s = String::with_capacity(len);
        for i in 0..len {
            let u = rd_u16(b, p + 2 + i * 2)?;
            s.push(char::from_u32(u as u32).unwrap_or('\u{fffd}'));
        }
        Ok((false, 0, s))
    }
}

fn read_resources(b: &[u8]) -> Result<Vec<ResEntry>> {
    let info = parse_pe(b)?;
    if info.res_rva == 0 || info.res_size == 0 {
        bail!("image has no resources");
    }
    let base = rva_to_off(&info, b, info.res_rva, info.res_size as usize)?;
    let mut out = Vec::new();
    for (tname, tod, t_is_dir) in dir_entries(b, base, 0)? {
        if !t_is_dir {
            continue;
        }
        let (tis, tid, tf) = form_of(b, base, tname)?;
        for (nname, nod, n_is_dir) in dir_entries(b, base, tod & 0x7fff_ffff)? {
            if !n_is_dir {
                continue;
            }
            let (nis, nid, nf) = form_of(b, base, nname)?;
            for (lname, lod, l_is_dir) in dir_entries(b, base, nod & 0x7fff_ffff)? {
                if l_is_dir {
                    continue;
                }
                let lang = (lname & 0xffff) as u16;
                let de = base + (lod & 0x7fff_ffff) as usize;
                let drva = rd_u32(b, de)?;
                let size = rd_u32(b, de + 4)? as usize;
                let off = rva_to_off(&info, b, drva, size)?;
                out.push(ResEntry {
                    type_is_int: tis,
                    type_int: tid,
                    type_form: tf.clone(),
                    name_is_int: nis,
                    name_int: nid,
                    name_form: nf.clone(),
                    lang,
                    data: b[off..off + size].to_vec(),
                });
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// RT_GROUP_ICON directory helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct GrpEntry {
    #[allow(dead_code)]
    w: u8,
    #[allow(dead_code)]
    h: u8,
    #[allow(dead_code)]
    colors: u8,
    #[allow(dead_code)]
    reserved: u8,
    #[allow(dead_code)]
    planes: u16,
    #[allow(dead_code)]
    bits: u16,
    bytes: u32,
    id: u16,
}

fn grp_entries(b: &[u8]) -> Result<Vec<GrpEntry>> {
    if b.len() < 6 {
        return Ok(Vec::new());
    }
    let count = rd_u16(b, 4)? as usize;
    let mut v = Vec::with_capacity(count);
    for i in 0..count {
        let o = 6 + i * 14;
        if o + 14 > b.len() {
            break;
        }
        v.push(GrpEntry {
            w: b[o],
            h: b[o + 1],
            colors: b[o + 2],
            reserved: b[o + 3],
            planes: rd_u16(b, o + 4)?,
            bits: rd_u16(b, o + 6)?,
            bytes: rd_u32(b, o + 8)?,
            id: rd_u16(b, o + 12)?,
        });
    }
    Ok(v)
}

fn set_grp_icon_id(b: &mut [u8], old: u32, new: u32) {
    if b.len() < 6 {
        return;
    }
    let count = rd_u16(b, 4).unwrap_or(0) as usize;
    let nb = (new as u16).to_le_bytes();
    for i in 0..count {
        let o = 6 + i * 14 + 12;
        if o + 2 <= b.len() && u16::from_le_bytes([b[o], b[o + 1]]) == old as u16 {
            b[o] = nb[0];
            b[o + 1] = nb[1];
        }
    }
}

fn set_grp_icon_bytes(b: &mut [u8], id: u32, new_len: u32) {
    if b.len() < 6 {
        return;
    }
    let count = rd_u16(b, 4).unwrap_or(0) as usize;
    let nb = new_len.to_le_bytes();
    for i in 0..count {
        let o = 6 + i * 14;
        if o + 14 <= b.len() && u16::from_le_bytes([b[o + 12], b[o + 13]]) == id as u16 {
            b[o + 8] = nb[0];
            b[o + 9] = nb[1];
            b[o + 10] = nb[2];
            b[o + 11] = nb[3];
        }
    }
}

fn key(tf: &str, nf: &str) -> String {
    format!("{tf}|{nf}")
}

fn sort_rebuild_entries(entries: &[ResEntry]) -> Vec<&ResEntry> {
    let mut str_order: HashMap<String, usize> = HashMap::new();
    let mut next = 0usize;
    for e in entries {
        if !e.type_is_int && !str_order.contains_key(&e.type_form) {
            str_order.insert(e.type_form.clone(), next);
            next += 1;
        }
    }
    let mut decorated: Vec<(usize, &ResEntry, i64)> = Vec::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        let sord = if e.type_is_int {
            -1
        } else {
            *str_order.get(&e.type_form).unwrap() as i64
        };
        decorated.push((i, e, sord));
    }
    decorated.sort_by_key(|x| {
        let primary = if x.1.type_is_int { 0 } else { 1 };
        let secondary = if x.1.type_is_int {
            x.1.type_int as i64
        } else {
            x.2
        };
        (primary, secondary, x.0)
    });
    decorated.into_iter().map(|x| x.1).collect()
}

// ---------------------------------------------------------------------------
// Native Win32 resource updater (writes ONLY to a fresh output copy)
// ---------------------------------------------------------------------------

#[link(name = "kernel32")]
extern "system" {
    fn BeginUpdateResourceW(
        p_file_name: *const u16,
        b_delete_existing_resources: i32,
    ) -> *mut c_void;
    #[allow(clippy::too_many_arguments)]
    fn UpdateResourceW(
        h_update: *mut c_void,
        p_resource_type: *const u16,
        p_resource_name: *const u16,
        w_language: u16,
        lp_data: *const c_void,
        cb_data: u32,
    ) -> i32;
    fn EndUpdateResourceW(h_update: *mut c_void, f_discard: i32) -> i32;
}

#[derive(Clone, Debug)]
struct Op {
    type_form: String,
    type_is_int: bool,
    type_int: u32,
    name_form: String,
    name_is_int: bool,
    name_int: u32,
    lang: u16,
    data: Vec<u8>,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn res_ptr(is_int: bool, id: u32, form: &str, keep: &mut Option<Vec<u16>>) -> *const u16 {
    if is_int {
        id as usize as *const u16
    } else {
        let w = to_wide(form);
        let p = w.as_ptr();
        *keep = Some(w);
        p
    }
}

fn apply_ops(path: &Path, ops: &[Op]) -> Result<()> {
    apply_ops_mode(path, ops, true)
}

fn apply_ops_mode(path: &Path, ops: &[Op], delete_existing_first: bool) -> Result<()> {
    let wp = wide_path(path);
    let mut i = 0usize;
    let mut first = true;
    while i < ops.len() {
        let mut j = i;
        let mut bytes = 0usize;
        while j < ops.len()
            && j - i < MAX_OPS_PER_SESSION
            && bytes.saturating_add(ops[j].data.len()) <= MAX_BYTES_PER_SESSION
        {
            bytes += ops[j].data.len();
            j += 1;
        }
        let h = unsafe {
            BeginUpdateResourceW(
                wp.as_ptr(),
                if first && delete_existing_first { 1 } else { 0 },
            )
        };
        if h.is_null() {
            return Err(std::io::Error::last_os_error()).context("BeginUpdateResource failed");
        }
        let mut failed: Option<String> = None;
        for op in &ops[i..j] {
            let mut tb = None;
            let mut nb = None;
            let tp = res_ptr(op.type_is_int, op.type_int, &op.type_form, &mut tb);
            let np = res_ptr(op.name_is_int, op.name_int, &op.name_form, &mut nb);
            let dp = if op.data.is_empty() {
                std::ptr::null()
            } else {
                op.data.as_ptr() as *const c_void
            };
            let r = unsafe { UpdateResourceW(h, tp, np, op.lang, dp, op.data.len() as u32) };
            if r == 0 {
                failed = Some(format!(
                    "UpdateResource {} {} lang {}",
                    op.type_form, op.name_form, op.lang
                ));
                break;
            }
        }
        let discard = if failed.is_some() { 1 } else { 0 };
        let ended = unsafe { EndUpdateResourceW(h, discard) };
        if let Some(f) = failed {
            bail!("{f}: {}", std::io::Error::last_os_error());
        }
        if ended == 0 {
            bail!(
                "EndUpdateResource failed: {}",
                std::io::Error::last_os_error()
            );
        }
        i = j;
        first = false;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Invariants (verified against the merged file on disk)
// ---------------------------------------------------------------------------

struct Plan {
    dest_group_names: HashSet<String>,
    theme_group_names: HashSet<String>,
    expected_groups: HashMap<String, Vec<u8>>,
}

fn nonicon_map(entries: &[ResEntry]) -> HashMap<(String, String, u16), &[u8]> {
    let mut m = HashMap::new();
    for e in entries {
        if e.type_form != RT_ICON && e.type_form != RT_GROUP_ICON {
            m.insert(
                (e.type_form.clone(), e.name_form.clone(), e.lang),
                e.data.as_slice(),
            );
        }
    }
    m
}

fn verify(merged: &[u8], dest_res: &[ResEntry], plan: &Plan) -> Result<()> {
    let mres =
        read_resources(merged).context("merged image does not parse as a PE resource data file")?;

    let mut mgroups: HashMap<String, (Vec<u8>, u16)> = HashMap::new();
    let mut micon_len: HashMap<(String, u16), u32> = HashMap::new();
    for e in &mres {
        if e.type_form == RT_GROUP_ICON {
            mgroups
                .entry(e.name_form.clone())
                .or_insert_with(|| (e.data.clone(), e.lang));
        }
        if e.type_form == RT_ICON {
            micon_len.insert((e.name_form.clone(), e.lang), e.data.len() as u32);
        }
    }

    // group-superset
    let missing: Vec<&String> = plan
        .dest_group_names
        .iter()
        .filter(|n| !mgroups.contains_key(*n))
        .collect();
    if !missing.is_empty() {
        bail!("invariant group-superset FAIL: missing {missing:?}");
    }

    // original-groups-preserved: stock groups byte-identical
    let dest_groups: HashMap<String, &[u8]> = dest_res
        .iter()
        .filter(|e| e.type_form == RT_GROUP_ICON)
        .map(|e| (e.name_form.clone(), e.data.as_slice()))
        .collect();
    let mut bad = Vec::new();
    for (n, d) in &dest_groups {
        if plan.theme_group_names.contains(n) {
            continue;
        }
        if mgroups.get(n).map(|m| m.0.as_slice()) != Some(*d) {
            bad.push(n.clone());
        }
    }
    if !bad.is_empty() {
        bail!("invariant original-groups-preserved FAIL: {bad:?}");
    }

    // theme-groups-identical: each theme group matches the recolor+remap plan
    let mut bad = Vec::new();
    for (n, expected) in &plan.expected_groups {
        if mgroups.get(n).map(|m| m.0.as_slice()) != Some(expected.as_slice()) {
            bad.push(n.clone());
        }
    }
    if !bad.is_empty() {
        bail!("invariant theme-groups-identical FAIL: {bad:?}");
    }

    // stock-group-sizes: non-theme group directory entries declare actual icon length
    let mut checked = 0usize;
    let mut size_bad = Vec::new();
    for (n, (data, lang)) in &mgroups {
        if plan.theme_group_names.contains(n) {
            continue;
        }
        for ent in grp_entries(data)? {
            let k = (format!("#{}", ent.id), *lang);
            if let Some(actual) = micon_len.get(&k) {
                checked += 1;
                if ent.bytes != *actual {
                    size_bad.push(format!("{n}#{}({}/{})", ent.id, ent.bytes, actual));
                }
            }
        }
    }
    if !size_bad.is_empty() {
        bail!("invariant stock-group-sizes FAIL ({checked} checked): {size_bad:?}");
    }

    // nonicon preservation: every stock non-icon resource survives unchanged
    let dn = nonicon_map(dest_res);
    let mn = nonicon_map(&mres);
    if dn != mn {
        bail!("invariant nonicon-preservation FAIL: stock non-icon resources changed");
    }

    Ok(())
}

fn under_windows(p: &Path) -> bool {
    std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .map(|r| p.starts_with(r))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Merge the theme's icon resources into a fresh copy of `original`.
///
/// `theme` is the raw `.dll.mun` payload bytes; `original` is the pristine
/// stock payload. Each theme `RT_ICON` is passed through
/// `crate::color::recolor`, and the corresponding `RT_GROUP_ICON` directory
/// entries have their declared icon lengths refreshed. Icon ordinals that
/// collide with icons referenced by preserved stock groups are remapped to
/// fresh unused ordinals. Every non-icon resource is preserved verbatim.
/// Writes only `out` (a new file); all invariants are verified before return.
pub fn merge(original: &Path, theme: &[u8], out: &Path, s: &crate::Settings) -> Result<()> {
    if out == original {
        bail!("merge output must not be the original payload");
    }
    if under_windows(out) {
        bail!("refusing to write merge output under the live Windows directory");
    }
    let orig_bytes =
        fs::read(original).with_context(|| format!("reading original {}", original.display()))?;
    let dest_res = read_resources(&orig_bytes).context("parsing original resources")?;
    let theme_res = read_resources(theme).context("parsing theme resources")?;

    let mut dest_lang: HashMap<String, u16> = HashMap::new();
    let mut dest_groups: HashMap<String, Vec<u8>> = HashMap::new();
    let mut icon_ords: HashSet<u32> = HashSet::new();
    for e in &dest_res {
        if e.type_form == RT_ICON || e.type_form == RT_GROUP_ICON {
            dest_lang
                .entry(key(&e.type_form, &e.name_form))
                .or_insert(e.lang);
        }
        if e.type_form == RT_GROUP_ICON {
            dest_groups
                .entry(e.name_form.clone())
                .or_insert_with(|| e.data.clone());
        }
        if e.type_form == RT_ICON && e.name_is_int {
            icon_ords.insert(e.name_int);
        }
    }

    let theme_icons: Vec<&ResEntry> = theme_res
        .iter()
        .filter(|e| e.type_form == RT_ICON)
        .collect();
    let theme_groups: Vec<&ResEntry> = theme_res
        .iter()
        .filter(|e| e.type_form == RT_GROUP_ICON)
        .collect();
    let theme_group_names: HashSet<String> =
        theme_groups.iter().map(|e| e.name_form.clone()).collect();

    // Fail closed: an empty parse (or a theme with no icons/groups) would
    // otherwise write an unchanged copy and report success.
    if dest_res.is_empty() {
        bail!("original {} has no resources", original.display());
    }
    if theme_icons.is_empty() || theme_groups.is_empty() {
        bail!(
            "theme payload has {} icons and {} groups - refusing a no-op merge",
            theme_icons.len(),
            theme_groups.len()
        );
    }

    // Icons referenced by stock groups that we keep: their ordinals may not be
    // overwritten by a differently-sized theme icon.
    let mut protected: HashSet<u32> = HashSet::new();
    for (n, data) in &dest_groups {
        if theme_group_names.contains(n) {
            continue;
        }
        for ent in grp_entries(data)? {
            protected.insert(ent.id as u32);
        }
    }
    let mut dest_icon_len: HashMap<u32, usize> = HashMap::new();
    for e in &dest_res {
        if e.type_form == RT_ICON && e.name_is_int {
            dest_icon_len.insert(e.name_int, e.data.len());
        }
    }

    let mut used: HashSet<u32> = icon_ords;
    for e in &theme_icons {
        if e.name_is_int {
            used.insert(e.name_int);
        }
    }
    let mut max_used = used.iter().copied().max().unwrap_or(0);

    // Recolor every theme icon once, then derive the group directory sizes.
    let mut recolored: HashMap<usize, Vec<u8>> = HashMap::new();
    for (i, e) in theme_icons.iter().enumerate() {
        let c = crate::color::recolor(&e.data, s)
            .with_context(|| format!("recoloring RT_ICON {}", e.name_form))?;
        recolored.insert(i, c);
    }

    let mut remap: HashMap<u32, u32> = HashMap::new();
    for (i, e) in theme_icons.iter().enumerate() {
        if !e.name_is_int {
            continue;
        }
        let id = e.name_int;
        if !protected.contains(&id) || remap.contains_key(&id) {
            continue;
        }
        if dest_icon_len.get(&id).copied() == Some(recolored[&i].len()) {
            continue;
        }
        loop {
            max_used += 1;
            if max_used > 65535 {
                bail!("ordinal space exhausted while remapping icon #{id}");
            }
            if !used.contains(&max_used) {
                break;
            }
        }
        used.insert(max_used);
        remap.insert(id, max_used);
    }

    let mut final_icon_len: HashMap<u32, u32> = HashMap::new();
    for (i, e) in theme_icons.iter().enumerate() {
        if e.name_is_int {
            let id = remap.get(&e.name_int).copied().unwrap_or(e.name_int);
            final_icon_len.insert(id, recolored[&i].len() as u32);
        }
    }

    let mut expected_groups: HashMap<String, Vec<u8>> = HashMap::new();
    for ge in &theme_groups {
        let mut data = ge.data.clone();
        for (old, new) in &remap {
            set_grp_icon_id(&mut data, *old, *new);
        }
        for ent in grp_entries(&data)? {
            if let Some(len) = final_icon_len.get(&(ent.id as u32)) {
                set_grp_icon_bytes(&mut data, ent.id as u32, *len);
            }
        }
        expected_groups.insert(ge.name_form.clone(), data);
    }

    // Theme overlay keyed by *final* resource name: remapped icons land under a
    // fresh ordinal so a preserved stock icon keeps its own ID.
    let mut overlay: HashMap<String, Op> = HashMap::new();
    for (i, e) in theme_icons.iter().enumerate() {
        let name_form = if e.name_is_int {
            format!("#{}", remap.get(&e.name_int).copied().unwrap_or(e.name_int))
        } else {
            e.name_form.clone()
        };
        let op = Op {
            type_form: RT_ICON.to_string(),
            type_is_int: true,
            type_int: 3,
            name_form: name_form.clone(),
            name_is_int: e.name_is_int,
            name_int: *remap.get(&e.name_int).unwrap_or(&e.name_int),
            lang: e.lang,
            data: recolored[&i].clone(),
        };
        overlay.insert(key(RT_ICON, &name_form), op);
    }
    for ge in &theme_groups {
        let data = expected_groups
            .get(&ge.name_form)
            .cloned()
            .unwrap_or_else(|| ge.data.clone());
        let op = Op {
            type_form: RT_GROUP_ICON.to_string(),
            type_is_int: true,
            type_int: 14,
            name_form: ge.name_form.clone(),
            name_is_int: ge.name_is_int,
            name_int: ge.name_int,
            lang: ge.lang,
            data,
        };
        overlay.insert(key(RT_GROUP_ICON, &ge.name_form), op);
    }

    let rebuild = sort_rebuild_entries(&dest_res);
    let mut ops: Vec<Op> = Vec::with_capacity(rebuild.len() + overlay.len());
    let mut mui_ops: Vec<Op> = Vec::new();
    let mut covered: HashSet<String> = HashSet::new();
    for e in &rebuild {
        let tn = key(&e.type_form, &e.name_form);
        if (e.type_form == RT_ICON || e.type_form == RT_GROUP_ICON) && overlay.contains_key(&tn) {
            let ov = &overlay[&tn];
            covered.insert(tn);
            ops.push(Op {
                lang: e.lang,
                ..ov.clone()
            });
        } else if e.type_form == MUI {
            mui_ops.push(Op {
                type_form: e.type_form.clone(),
                type_is_int: e.type_is_int,
                type_int: e.type_int,
                name_form: e.name_form.clone(),
                name_is_int: e.name_is_int,
                name_int: e.name_int,
                lang: e.lang,
                data: e.data.clone(),
            });
        } else {
            ops.push(Op {
                type_form: e.type_form.clone(),
                type_is_int: e.type_is_int,
                type_int: e.type_int,
                name_form: e.name_form.clone(),
                name_is_int: e.name_is_int,
                name_int: e.name_int,
                lang: e.lang,
                data: e.data.clone(),
            });
        }
    }
    for (tn, ov) in &overlay {
        if covered.contains(tn) {
            continue;
        }
        let lang = dest_lang.get(tn).copied().unwrap_or(ov.lang);
        ops.push(Op { lang, ..ov.clone() });
    }
    ops.extend(mui_ops);
    if ops.is_empty() {
        bail!("merge produced no resource operations - refusing an unchanged copy");
    }

    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(out, &orig_bytes).with_context(|| format!("writing {}", out.display()))?;
    apply_ops(out, &ops)?;

    let merged = fs::read(out).with_context(|| format!("reading back {}", out.display()))?;
    verify(
        &merged,
        &dest_res,
        &Plan {
            dest_group_names: dest_groups.keys().cloned().collect(),
            theme_group_names,
            expected_groups,
        },
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Preview: representative colorful large icon from imageres RT_ICON
// ---------------------------------------------------------------------------

fn decode_icon(data: &[u8]) -> Option<RgbaImage> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (w, h, px) = crate::png::decode(data)?;
        return Some(RgbaImage::new(w, h, px));
    }
    decode_dib(data)
}

/// Direct BITMAPINFOHEADER DIB decode (icon XOR + AND mask layout).
fn decode_dib(b: &[u8]) -> Option<RgbaImage> {
    if b.len() < 40 {
        return None;
    }
    let hdr = rd_u32(b, 0).ok()? as usize;
    if hdr < 40 || hdr > b.len() {
        return None;
    }
    let width = rd_u32(b, 4).ok()? as i32;
    let raw_h = rd_u32(b, 8).ok()? as i32;
    let bpp = rd_u16(b, 14).ok()?;
    let comp = rd_u32(b, 16).ok()?;
    let clr_used = rd_u32(b, 32).ok()? as usize;
    if comp != 0 || width <= 0 || !matches!(bpp, 1 | 4 | 8 | 24 | 32) {
        return None;
    }
    let w = width as usize;
    let abs_h = raw_h.unsigned_abs() as usize;
    // Icon DIBs store height = 2*actual (XOR+AND). Prefer that reading when
    // the buffer is large enough; else treat abs_h as the actual height.
    let pal_count = if bpp <= 8 {
        if clr_used > 0 { clr_used } else { 1usize << bpp }
    } else {
        0
    };
    let pix_off = hdr + pal_count * 4;
    let stride = (w * bpp as usize + 31) / 32 * 4;
    let mask_stride = (w + 31) / 32 * 4;
    let pick = |h: usize| -> Option<(usize, Option<usize>)> {
        let need = pix_off.checked_add(stride.checked_mul(h)?)?;
        if need <= b.len() {
            // Mask present when the remaining bytes cover h mask rows.
            let m = if need + mask_stride * h <= b.len() { Some(need) } else { None };
            Some((h, m))
        } else {
            None
        }
    };
    let (h, mask_off) = if abs_h % 2 == 0 {
        pick(abs_h / 2).or_else(|| pick(abs_h))?
    } else {
        pick(abs_h)?
    };
    if h == 0 || w > 4096 || h > 4096 {
        return None;
    }
    let bottom_up = raw_h > 0;
    let masked_bit = |x: usize, y: usize| -> bool {
        let Some(m) = mask_off else { return false };
        // AND-mask rows are stored in file order (bottom-up with XOR data).
        let my = if bottom_up { h - 1 - y } else { y };
        let i = m + my * mask_stride + (x >> 3);
        i < b.len() && ((b[i] >> (7 - (x & 7))) & 1) == 1
    };
    let mut px = vec![0u8; w * h * 4];
    let mut any_alpha32 = false;
    for row in 0..h {
        let y = if bottom_up { h - 1 - row } else { row };
        for x in 0..w {
            let o = (y * w + x) * 4;
            let src_row = pix_off + row * stride;
            let (r, g, bl, a): (u8, u8, u8, u8) = match bpp {
                32 => {
                    let p = src_row + x * 4;
                    if p + 4 > b.len() { return None; }
                    if b[p + 3] != 0 { any_alpha32 = true; }
                    (b[p + 2], b[p + 1], b[p], b[p + 3])
                }
                24 => {
                    let p = src_row + x * 3;
                    if p + 3 > b.len() { return None; }
                    (b[p + 2], b[p + 1], b[p], 255)
                }
                8 | 4 | 1 => {
                    let idx = match bpp {
                        8 => {
                            let p = src_row + x;
                            if p >= b.len() { return None; }
                            b[p] as usize
                        }
                        4 => {
                            let p = src_row + x / 2;
                            if p >= b.len() { return None; }
                            if x % 2 == 0 { (b[p] >> 4) as usize } else { (b[p] & 0xF) as usize }
                        }
                        _ => {
                            let p = src_row + x / 8;
                            if p >= b.len() { return None; }
                            ((b[p] >> (7 - (x % 8))) & 1) as usize
                        }
                    };
                    let ep = hdr + idx * 4;
                    if ep + 4 > b.len() { return None; }
                    (b[ep + 2], b[ep + 1], b[ep], 255)
                }
                _ => return None,
            };
            px[o] = r;
            px[o + 1] = g;
            px[o + 2] = bl;
            px[o + 3] = a;
        }
    }
    // The AND mask always wins: masked pixels are transparent even when
    // the 32bpp XOR alpha byte is nonzero there.
    if mask_off.is_some() {
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4 + 3;
                if masked_bit(x, y) {
                    px[i] = 0;
                } else if bpp == 32 && !any_alpha32 {
                    px[i] = 255;
                }
            }
        }
    } else if bpp == 32 && !any_alpha32 {
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
    }
    Some(RgbaImage::new(w as u32, h as u32, px))
}

/// Select the preview icon deterministically: the ARC folder group (`#3`)
/// first, including every member size, with the largest decodable member
/// winning. Other themes with no `#3` group fall back to the lowest integer
/// group, then named groups in lexical order. No DLL is loaded or executed.
fn select_preview_icon(theme: &[u8]) -> Result<(String, u16, RgbaImage)> {
    let res = read_resources(theme).context("parsing theme resources for preview")?;
    let mut icons: HashMap<String, Vec<(u16, &[u8])>> = HashMap::new();
    for e in res.iter().filter(|e| e.type_form == RT_ICON) {
        icons
            .entry(e.name_form.clone())
            .or_default()
            .push((e.lang, &e.data));
    }
    let mut groups: Vec<&ResEntry> = res
        .iter()
        .filter(|e| e.type_form == RT_GROUP_ICON)
        .collect();
    if groups.is_empty() {
        bail!("no RT_GROUP_ICON found in theme payload");
    }
    // #3 is the folder group in the pinned blue and dark-grey payloads.
    groups.sort_by_key(|e| {
        let preferred = if e.name_form == "#3" { 0 } else { 1 };
        let kind = if e.name_is_int { 0 } else { 1 };
        (preferred, kind, e.name_int, e.name_form.clone())
    });
    for group in groups {
        let entries = match grp_entries(&group.data) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let mut best: Option<(u32, u16, RgbaImage)> = None;
        for ent in entries {
            let k = format!("#{}", ent.id);
            let Some(list) = icons.get(&k) else { continue };
            let Some(bytes) = list
                .iter()
                .find(|(lang, _)| *lang == group.lang)
                .or_else(|| list.first())
                .map(|(_, b)| *b)
            else {
                continue;
            };
            let Some(img) = decode_icon(bytes) else {
                continue;
            };
            let dim = img.width().saturating_mul(img.height());
            let better = best
                .as_ref()
                .map(|b| dim > b.0 || (dim == b.0 && ent.id < b.1))
                .unwrap_or(true);
            if better {
                best = Some((dim, ent.id, img));
            }
        }
        if let Some((_, id, img)) = best {
            return Ok((group.name_form.clone(), id, img));
        }
    }
    bail!("no decodable RT_ICON found in a theme group");
}

/// Preview the representative ARC folder icon (group `#3`, largest member)
/// as RGBA. No DLL is loaded or executed.
pub fn preview(theme: &[u8]) -> Result<RgbaImage> {
    Ok(select_preview_icon(theme)?.2)
}

/// Crate-local RGBA8 image (replaces RgbaImage).
#[derive(Clone, Debug, PartialEq)]
pub struct RgbaImage {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Px(pub [u8; 4]);
impl std::ops::Index<usize> for Px {
    type Output = u8;
    fn index(&self, i: usize) -> &u8 { &self.0[i] }
}
impl RgbaImage {
    pub fn new(w: u32, h: u32, px: Vec<u8>) -> Self { Self { w, h, px } }
    pub fn width(&self) -> u32 { self.w }
    pub fn height(&self) -> u32 { self.h }
    pub fn as_raw(&self) -> &[u8] { &self.px }
    pub fn as_mut(&mut self) -> &mut [u8] { &mut self.px }
    pub fn pixels(&self) -> impl Iterator<Item = Px> + '_ {
        self.px.chunks_exact(4).map(|c| Px([c[0], c[1], c[2], c[3]]))
    }
}

/// Apply resource overrides onto a copy of `stock` bytes; returns the new
/// PE bytes. Each override is (kind 3=RT_ICON|14=RT_GROUP_ICON, name_form
/// ("#22" or a named resource), lang, data).
pub fn transplant(stock: &[u8], overrides: &[(u32, String, u32, Vec<u8>)]) -> Result<Vec<u8>> {
    if overrides.is_empty() {
        return Ok(stock.to_vec());
    }
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "arc-transplant-{}-{}.mun",
        std::process::id(),
        n
    ));
    let ops: Vec<Op> = overrides
        .iter()
        .map(|(kind, name_form, lang, data)| {
            let (name_is_int, name_int) = match name_form.strip_prefix('#') {
                Some(rest) => (true, rest.parse::<u32>().unwrap_or(0)),
                None => (false, 0),
            };
            Op {
                type_form: format!("#{kind}"),
                type_is_int: true,
                type_int: *kind,
                name_form: name_form.clone(),
                name_is_int,
                name_int,
                lang: *lang as u16,
                data: data.clone(),
            }
        })
        .collect();
    let run = (|| -> Result<Vec<u8>> {
        fs::write(&path, stock).context("writing transplant stock copy")?;
        // In-place UpdateResource on stock MUI packages fails, so rebuild
        // the way merge() does: every stock resource (overrides applied)
        // is rewritten in a delete-existing first session.
        let stock_res = read_resources(stock).context("parsing stock for transplant")?;
        let mut ov_map: HashMap<String, Vec<u8>> = HashMap::new();
        for (kind, name_form, lang, data) in overrides {
            ov_map.insert(key(&format!("#{kind}"), name_form), {
                let _ = lang;
                data.clone()
            });
            ov_map.insert(
                format!("{}|{}|{}", kind, name_form, lang),
                data.clone(),
            );
        }
        let mut covered: HashSet<String> = HashSet::new();
        let mut all_ops: Vec<Op> = Vec::with_capacity(stock_res.len() + ops.len());
        let mut mui_ops: Vec<Op> = Vec::new();
        for e in sort_rebuild_entries(&stock_res) {
            let k = format!(
                "{}|{}|{}",
                e.type_int,
                e.name_form,
                e.lang
            );
            let data = if ov_map.contains_key(&k) {
                covered.insert(k);
                ov_map[&format!("{}|{}|{}", e.type_int, e.name_form, e.lang)].clone()
            } else {
                e.data.clone()
            };
            let built = Op {
                type_form: e.type_form.clone(),
                type_is_int: e.type_is_int,
                type_int: e.type_int,
                name_form: e.name_form.clone(),
                name_is_int: e.name_is_int,
                name_int: e.name_int,
                lang: e.lang,
                data,
            };
            // Mirror merge(): MUI resources ride in a trailing group.
            if e.type_form == MUI {
                mui_ops.push(built);
            } else {
                all_ops.push(built);
            }
        }
        for (i, op) in ops.iter().enumerate() {
            let (kind, name_form, lang, _) = &overrides[i];
            let k = format!("{}|{}|{}", kind, name_form, lang);
            if !covered.contains(&k) {
                all_ops.push(op.clone());
            }
        }
        all_ops.extend(mui_ops);
        apply_ops(&path, &all_ops)?;
        fs::read(&path).context("reading transplant result")
    })();
    let _ = fs::remove_file(&path);
    run
}

// ---------------------------------------------------------------------------
// Focused tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn group_bytes(ids: &[(u16, u32)]) -> Vec<u8> {
        let mut b = vec![0u8; 6 + ids.len() * 14];
        b[4..6].copy_from_slice(&(ids.len() as u16).to_le_bytes());
        for (i, (id, len)) in ids.iter().enumerate() {
            let o = 6 + i * 14;
            b[o] = 48;
            b[o + 1] = 48;
            b[o + 4..o + 6].copy_from_slice(&1u16.to_le_bytes());
            b[o + 6..o + 8].copy_from_slice(&32u16.to_le_bytes());
            b[o + 8..o + 12].copy_from_slice(&len.to_le_bytes());
            b[o + 12..o + 14].copy_from_slice(&id.to_le_bytes());
        }
        b
    }

    #[test]
    fn group_directory_helpers() {
        let mut b = group_bytes(&[(7, 100), (9, 200)]);
        let e = grp_entries(&b).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].id, 7);
        assert_eq!(e[1].bytes, 200);
        set_grp_icon_id(&mut b, 7, 42);
        assert_eq!(grp_entries(&b).unwrap()[0].id, 42);
        assert_eq!(grp_entries(&b).unwrap()[1].id, 9);
        set_grp_icon_bytes(&mut b, 9, 333);
        assert_eq!(grp_entries(&b).unwrap()[1].bytes, 333);
        assert_eq!(grp_entries(&b).unwrap()[0].bytes, 100);
    }

    #[test]
    fn sort_puts_integer_types_before_named() {
        let e = |t: &str, is_int: bool, ti: u32| ResEntry {
            type_is_int: is_int,
            type_int: ti,
            type_form: t.to_string(),
            name_is_int: true,
            name_int: 1,
            name_form: "#1".into(),
            lang: 0,
            data: Vec::new(),
        };
        let entries = vec![e("MUI", false, 0), e("#3", true, 3), e("#14", true, 14)];
        let sorted = sort_rebuild_entries(&entries);
        assert_eq!(sorted[0].type_form, "#3");
        assert_eq!(sorted[1].type_form, "#14");
        assert_eq!(sorted[2].type_form, "MUI");
    }

    #[test]
    fn nonicon_map_ignores_icons() {
        let e = |t: &str| ResEntry {
            type_is_int: true,
            type_int: 0,
            type_form: t.to_string(),
            name_is_int: true,
            name_int: 1,
            name_form: "#1".into(),
            lang: 0x409,
            data: vec![1, 2, 3],
        };
        let entries = vec![e(RT_ICON), e(RT_GROUP_ICON), e("MUI"), e("#16")];
        let m = nonicon_map(&entries);
        assert_eq!(m.len(), 2);
        assert!(m.contains_key(&("MUI".into(), "#1".into(), 0x409)));
    }

    #[test]
    fn real_theme_resources_and_preview() {
        // Uses the checked-out theme when present; otherwise nothing to assert.
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        let p = std::path::Path::new(&root).join("theme/Windhawk Resources/imageres.dll");
        let Ok(theme) = fs::read(&p) else { return };
        let res = read_resources(&theme).unwrap();
        assert!(res.iter().any(|e| e.type_form == RT_ICON), "no RT_ICON");
        assert!(
            res.iter().any(|e| e.type_form == RT_GROUP_ICON),
            "no RT_GROUP_ICON"
        );
        let img = preview(&theme).unwrap();
        assert!(img.width() >= 16 && img.height() >= 16);
    }

    #[test]
    fn transplant_preserves_stock_and_applies_override() {
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        let stock_path = std::path::Path::new(&root).join("assets/stock/imageres.dll.mun");
        let theme_path =
            std::path::Path::new(&root).join("theme/Windhawk Resources/imageres.dll");
        let (Ok(stock), Ok(theme)) = (fs::read(&stock_path), fs::read(&theme_path)) else {
            return;
        };
        assert_eq!(transplant(&stock, &[]).unwrap(), stock);
        let tres = read_resources(&theme).unwrap();
        let icon = tres
            .iter()
            .find(|e| e.type_form == RT_ICON && e.name_is_int && e.name_int == 22)
            .expect("arc icon 22");
        let out = transplant(
            &stock,
            &[(3, icon.name_form.clone(), icon.lang as u32, icon.data.clone())],
        )
        .unwrap();
        let ores = read_resources(&out).unwrap();
        // Stock resources survive (transplant must not delete-existing).
        let sres = read_resources(&stock).unwrap();
        assert!(ores.len() >= sres.len(), "transplant lost resources");
        let got = ores
            .iter()
            .find(|e| e.type_form == RT_ICON && e.name_int == 22 && e.lang == icon.lang)
            .expect("override present");
        assert_eq!(got.data, icon.data);
    }

    #[test]
    fn preview_uses_arc_folder_group_on_actual_payloads() {
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        // Pinned payloads: group #3 is the folder, and its 256px member is the
        // largest. Blue uses icon #22 (PNG); dark-grey uses #26 (DIB).
        for (sub, expected_icon) in [
            ("Windhawk Resources", 22u16),
            ("Arc Dark Grey/Windhawk Resources", 26u16),
        ] {
            let p = std::path::Path::new(&root)
                .join("theme")
                .join(sub)
                .join("imageres.dll");
            let Ok(theme) = fs::read(&p) else { continue };
            let (group, icon, img) = select_preview_icon(&theme).unwrap();
            assert_eq!(group, "#3", "{sub}: expected the ARC folder group");
            assert_eq!(icon, expected_icon, "{sub}: expected largest group member");
            assert_eq!((img.width(), img.height()), (256, 256), "{sub}");
            let public = preview(&theme).unwrap();
            assert_eq!(
                public.as_raw(),
                img.as_raw(),
                "{sub}: public preview mismatch"
            );
        }
    }
}
