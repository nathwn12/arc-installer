//! Diff-from-stock LZMA payload store.
//!
//! Embedded: assets/payload.xz + assets/payload_index.bin (all five
//! variants). A sidecar pack beside the exe
//! (ArcInstaller-{variant}.pack.xz = u64le index_len || index || xz blob)
//! remains as a fallback for builds without that variant embedded.
//! Index: magic "ARCX1", u32 count, entries {u8 variant, u8 name, u8 kind,
//! u32 id, u32 lang, u64 offset, u64 len} into the decompressed concat.
//! `theme_pe` transplants the overrides onto the caller's stock bytes, so
//! icons a theme never customized keep the target machine's stock bytes.

use anyhow::{ensure, Context, Result};
use std::path::PathBuf;
use std::sync::OnceLock;

static EMBEDDED_XZ: &[u8] = include_bytes!("../assets/payload.xz");
static EMBEDDED_INDEX: &[u8] = include_bytes!("../assets/payload_index.bin");

pub const EMBEDDED_VARIANTS: [&str; 5] = [
    "arc",
    "dark-grey",
    "arc-symbolic",
    "neutral-brown",
    "neutral-grey",
];

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    variant: u8,
    name: u8,
    kind: u8,
    name_form: String,
    lang: u32,
    offset: u64,
    len: u64,
}

fn parse_index(bytes: &[u8]) -> Result<Vec<Entry>> {
    ensure!(bytes.len() >= 9 && &bytes[..5] == b"ARCX1", "bad payload index");
    let count = u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]) as usize;
    let mut out = Vec::with_capacity(count);
    let mut o = 9usize;
    for _ in 0..count {
        ensure!(o + 27 <= bytes.len(), "payload index truncated");
        let g = |at: usize, n: usize| &bytes[at..at + n];
        let id = u32::from_le_bytes(g(o + 3, 4).try_into().unwrap());
        let entry = Entry {
            variant: bytes[o],
            name: bytes[o + 1],
            kind: bytes[o + 2],
            name_form: format!("#{id}"),
            lang: u32::from_le_bytes(g(o + 7, 4).try_into().unwrap()),
            offset: u64::from_le_bytes(g(o + 11, 8).try_into().unwrap()),
            len: u64::from_le_bytes(g(o + 19, 8).try_into().unwrap()),
        };
        o += 27;
        // Sentinel id: named resource, name follows as u16le len + utf8.
        let entry = if id == u32::MAX {
            ensure!(o + 2 <= bytes.len(), "payload index truncated");
            let nlen = u16::from_le_bytes(g(o, 2).try_into().unwrap()) as usize;
            ensure!(o + 2 + nlen <= bytes.len(), "payload index truncated");
            o += 2;
            let s = String::from_utf8_lossy(&bytes[o..o + nlen]).into_owned();
            o += nlen;
            Entry { name_form: s, ..entry }
        } else {
            entry
        };
        out.push(entry);
    }
    Ok(out)
}

fn decompress(xz: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    lzma_rs::xz_decompress(&mut std::io::Cursor::new(xz), &mut out)?;
    Ok(out)
}

fn embedded() -> Result<&'static (Vec<Entry>, Vec<u8>)> {
    static CACHE: OnceLock<(Vec<Entry>, Vec<u8>)> = OnceLock::new();
    if let Some(v) = CACHE.get() {
        return Ok(v);
    }
    let entries = parse_index(EMBEDDED_INDEX)?;
    let raw = decompress(EMBEDDED_XZ).context("decompressing embedded payload")?;
    Ok(CACHE.get_or_init(|| (entries, raw)))
}

fn sidecar_path(variant: &str) -> Result<PathBuf> {
    let exe = std::env::current_exe().context("current exe path")?;
    let dir = exe.parent().context("exe has no parent directory")?;
    Ok(dir.join(format!("ArcInstaller-{variant}.pack.xz")))
}

fn sidecar(variant: &str) -> Result<(Vec<Entry>, Vec<u8>)> {
    let path = sidecar_path(variant)?;
    let bytes = std::fs::read(&path).with_context(|| {
        format!(
            "Variant {variant} is not included in this build. Place ArcInstaller-{variant}.pack.xz beside ArcInstaller.exe, or choose ARC Dark Grey, Vanilla ARC or ARC Symbolic."
        )
    })?;
    ensure!(bytes.len() >= 8, "sidecar pack too small: {variant}");
    let idx_len = u64::from_le_bytes(bytes[..8].try_into().unwrap()) as usize;
    ensure!(bytes.len() >= 8 + idx_len, "sidecar pack truncated: {variant}");
    let entries = parse_index(&bytes[8..8 + idx_len])?;
    let raw = decompress(&bytes[8 + idx_len..])
        .with_context(|| format!("decompressing sidecar pack {variant}"))?;
    Ok((entries, raw))
}

fn variant_index(variant: &str) -> Result<u8> {
    crate::VARIANTS
        .iter()
        .position(|v| *v == variant)
        .map(|p| p as u8)
        .with_context(|| format!("unknown theme or resource: {variant}"))
}

/// Overrides for (variant, name): (kind, name_form, lang, data) tuples.
pub fn overrides(variant: &str, name: &str) -> Result<Vec<(u32, String, u32, Vec<u8>)>> {
    let vi = variant_index(variant)?;
    let ni = crate::NAMES
        .iter()
        .position(|n| *n == name)
        .with_context(|| format!("unknown theme or resource: {name}"))? as u8;
    let (entries, raw): &(Vec<Entry>, Vec<u8>) = if EMBEDDED_VARIANTS.contains(&variant) {
        embedded()?
    } else {
        // Leak-free bulk load: decompress per call is acceptable for the
        // rare sidecar path; embedded is the cached hot path.
        let (es, rs) = sidecar(variant)?;
        let picked: Vec<(u32, String, u32, Vec<u8>)> = es
            .iter()
            .filter(|e| e.variant == vi && e.name == ni)
            .map(|e| {
                let s = e.offset as usize;
                (
                    e.kind as u32,
                    e.name_form.clone(),
                    e.lang,
                    rs[s..s + e.len as usize].to_vec(),
                )
            })
            .collect();
        return Ok(picked);
    };
    Ok(entries
        .iter()
        .filter(|e| e.variant == vi && e.name == ni)
        .map(|e| {
            let s = e.offset as usize;
            (
                e.kind as u32,
                e.name_form.clone(),
                e.lang,
                raw[s..s + e.len as usize].to_vec(),
            )
        })
        .collect())
}

/// Build the full theme PE for (variant, name) by transplanting its
/// overrides onto `stock` (the target machine's pristine stock bytes).
pub fn theme_pe(variant: &str, name: &str, stock: &[u8]) -> Result<Vec<u8>> {
    let ovs = overrides(variant, name)?;
    crate::merge::transplant(stock, &ovs)
}

/// Stock bytes for `name`: live SystemResources first, demo sandbox copy
/// as fallback. Used by preview/selftest paths.
pub fn stock_bytes(name: &str) -> Result<Vec<u8>> {
    let (_, system) = crate::live_paths();
    if let Ok(b) = std::fs::read(system.join(name)) {
        return Ok(b);
    }
    let (_, resources) = crate::demo_paths()?;
    std::fs::read(resources.join(name)).context("reading sandbox stock resources")
}

pub fn embedded_count() -> usize {
    EMBEDDED_VARIANTS.len() * crate::NAMES.len()
}

/// Verify every embedded pack (and any sidecar packs present) reconstructs
/// to an MZ image. Returns the number of packs verified.
pub fn verify() -> Result<usize> {
    let (entries, _) = embedded()?;
    ensure!(!entries.is_empty(), "empty embedded payload index");
    let mut count = 0usize;
    for variant in EMBEDDED_VARIANTS {
        for name in crate::NAMES {
            let stock = stock_bytes(name)?;
            let theme = theme_pe(variant, name, &stock)?;
            ensure!(theme.starts_with(b"MZ"), "invalid image {variant}/{name}");
            count += 1;
        }
    }
    for variant in crate::VARIANTS {
        if EMBEDDED_VARIANTS.contains(&variant) {
            continue;
        }
        if sidecar_path(variant).map(|p| p.exists()).unwrap_or(false) {
            for name in crate::NAMES {
                let stock = stock_bytes(name)?;
                let theme = theme_pe(variant, name, &stock)?;
                ensure!(theme.starts_with(b"MZ"), "invalid image {variant}/{name}");
                count += 1;
            }
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_index_parses_and_decompresses() {
        let (entries, raw) = embedded().unwrap();
        assert!(!entries.is_empty());
        for e in entries {
            assert!((e.offset + e.len) as usize <= raw.len());
        }
        assert_eq!(overrides("dark-grey", "imageres.dll.mun").unwrap().len() > 0, true);
    }
    #[test]
    fn all_five_variants_are_embedded() {
        assert_eq!(EMBEDDED_VARIANTS, crate::VARIANTS);
        for v in EMBEDDED_VARIANTS {
            assert!(
                !overrides(v, "imageres.dll.mun").unwrap().is_empty(),
                "{v} has no embedded overrides"
            );
        }
    }
    #[test]
    fn unknown_variant_errors() {
        assert!(overrides("bogus", "imageres.dll.mun").is_err());
    }
}
