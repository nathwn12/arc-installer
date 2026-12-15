//! Transaction engine for the pure-Rust ARC icon-theme installer.
//!
//! This module owns the whole state machine and never shells out to the legacy
//! PowerShell tooling. It mutates only the caller-supplied `root` and `system`
//! directories; it never starts explorer, registers tasks, or touches the live
//! host paths unless the caller explicitly passes them together with `live`.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const ENGINE: &str = "rust";
const VERSION: u32 = 1;
const STATE: &str = "state.json";
const INSTALLED: &str = "installed-manifest.json";
const ORIGINALS: &str = "originals";
const ORIG_MANIFEST: &str = "originals/manifest.json";
const STAGE: &str = "stage";
const LOGS: &str = "logs";
const MODES: [&str; 4] = ["installed", "original", "partial", "drifted"];

static BUILD_SEQ: AtomicUsize = AtomicUsize::new(0);

fn build_seq() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        BUILD_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

// ---------------------------------------------------------------------------
// On-disk truth files. A marker (`engine`/`version`) makes legacy state
// fail closed instead of being interpreted as ours.
// ---------------------------------------------------------------------------

/// Variant and adjustments recorded by an earlier Rust sandbox run.
/// Foreign, legacy or invalid state is treated as "nothing recorded".
pub fn recorded_settings(root: &Path) -> Option<crate::Settings> {
    if let Some(state) = load_state(root).ok().flatten() {
        let (blue, dark, glow) = load_installed(root)
            .map(|m| (m.blue, m.dark, m.glow))
            .unwrap_or((state.blue, state.dark, state.glow));
        return crate::Settings {
            variant: state.variant,
            blue,
            dark,
            glow,
        }
        .canonical()
        .ok();
    }
    // A 'merge' run records the manifest before any state.json exists.
    let inst = load_installed(root).ok()?;
    crate::Settings {
        variant: inst.variant,
        blue: inst.blue,
        dark: inst.dark,
        glow: inst.glow,
    }
    .canonical()
    .ok()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginalEntry {
    name: String,
    source: String,
    sha256: String,
    size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginalManifest {
    #[serde(default)]
    engine: String,
    #[serde(default)]
    version: u32,
    variant: String,
    generated: String,
    #[serde(default)]
    files: Vec<OriginalEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstalledEntry {
    name: String,
    stage: String,
    original_sha256: String,
    merged_sha256: String,
    merged_size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstalledManifest {
    #[serde(default)]
    engine: String,
    #[serde(default)]
    version: u32,
    variant: String,
    #[serde(default)]
    blue: i16,
    #[serde(default)]
    dark: i16,
    #[serde(default = "crate::default_glow")]
    glow: i16,
    #[serde(default)]
    files: Vec<InstalledEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateEntry {
    name: String,
    live_sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    #[serde(default)]
    engine: String,
    #[serde(default)]
    version: u32,
    mode: String,
    variant: String,
    #[serde(default)]
    blue: i16,
    #[serde(default)]
    dark: i16,
    #[serde(default = "crate::default_glow")]
    glow: i16,
    #[serde(default)]
    files: Vec<StateEntry>,
    #[serde(default)]
    error: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyStateEntry {
    name: String,
    live_sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
struct LegacyState {
    mode: String,
    files: Vec<LegacyStateEntry>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyInstalledEntry {
    name: String,
    stage_path: String,
    original_sha256: String,
    merged_sha256: String,
    merged_size: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyInstalled {
    variant_id: String,
    files: Vec<LegacyInstalledEntry>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyOriginalEntry {
    name: String,
    original_path: String,
    original_sha256: String,
    original_size: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct LegacyOriginals {
    #[serde(default)]
    generated: Option<String>,
    files: Vec<LegacyOriginalEntry>,
}

fn legacy_variant(root: &Path) -> String {
    let p = root.join(INSTALLED);
    let txt = match read_json_text(&p, INSTALLED) {
        Ok(t) => t,
        Err(_) => return String::new(),
    };
    let v: serde_json::Value = match serde_json::from_str(&txt) {
        Ok(v) => v,
        Err(_) => return String::new(),
    };
    let raw = v
        .get("variantId")
        .and_then(|x| x.as_str())
        .or_else(|| v.get("variant").and_then(|x| x.as_str()))
        .unwrap_or_default();
    crate::canonical_variant(raw).unwrap_or_default()
}

fn backup_once(root: &Path, rel: &str, backup_rel: &str) -> Result<()> {
    let src = safe_child(root, rel)?;
    let dst = safe_child(root, backup_rel)?;
    let src_md = match fs::symlink_metadata(&src) {
        Ok(md) => md,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("backing up legacy {}", rel)),
    };
    if src_md.file_type().is_symlink() {
        bail!("refusing to back up symlinked legacy {} (fail closed)", rel);
    }
    if !src_md.is_file() {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::symlink_metadata(&dst) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::copy(&src, &dst).with_context(|| format!("backing up legacy {}", rel))?;
        }
        Err(e) => {
            return Err(e).with_context(|| format!("backing up legacy {}", rel));
        }
        Ok(md) => {
            let ft = md.file_type();
            if ft.is_symlink() {
                bail!(
                    "refusing symlinked legacy backup destination {} (fail closed)",
                    backup_rel
                );
            }
            if ft.is_dir() {
                fs::remove_dir_all(&dst)
                    .with_context(|| format!("replacing poisoned legacy backup {}", backup_rel))?;
                fs::copy(&src, &dst).with_context(|| format!("backing up legacy {}", rel))?;
            } else if ft.is_file() {
                let poisoned = md.len() == 0
                    || match fs::read_to_string(&dst) {
                        Ok(txt) => {
                            let t = txt.strip_prefix('\u{feff}').unwrap_or(&txt);
                            serde_json::from_str::<serde_json::Value>(t).is_err()
                        }
                        Err(_) => true,
                    };
                if poisoned {
                    fs::copy(&src, &dst)
                        .with_context(|| format!("backing up legacy {}", rel))?;
                }
            } else {
                bail!(
                    "refusing non-regular legacy backup destination {} (fail closed)",
                    backup_rel
                );
            }
        }
    }
    Ok(())
}

/// Migrate predecessor (PowerShell-era) truth files to the current format.
/// Legacy bytes are kept in a `*.legacy-backup.json` copy (never overwritten);
/// every synthesized file is validated through its normal loader before any
/// write, and a second run is a no-op.
fn migrate_legacy(root: &Path) -> Result<String> {
    let mut notes = Vec::new();
    let has_engine = |rel: &str| -> bool {
        let p = match safe_child(root, rel) {
            Ok(p) => p,
            Err(_) => return false,
        };
        read_json_text(&p, rel)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .map(|v| v.get("engine").is_some())
            .unwrap_or(false)
    };
    let state_path = safe_child(root, STATE)?;
    let inst_path = safe_child(root, INSTALLED)?;
    let orig_path = safe_child(root, ORIG_MANIFEST)?;
    let new_state = if state_path.is_file() && !has_engine(STATE) {
        match load_state(root)? {
            Some(st) => Some(st),
            None => bail!(
                "{} vanished between check and load during migration; refusing to act (fail closed)",
                STATE
            ),
        }
    } else {
        None
    };
    let new_inst = if inst_path.is_file() && !has_engine(INSTALLED) {
        Some(load_installed(root)?)
    } else {
        None
    };
    let new_orig = if orig_path.is_file() && !has_engine(ORIG_MANIFEST) {
        Some(load_orig(root)?)
    } else {
        None
    };
    if let Some(st) = &new_state {
        backup_once(root, STATE, "state.legacy-backup.json")?;
        write_json(&state_path, st)?;
        notes.push("migrated state.json (legacy backup kept)".to_string());
    }
    if let Some(inst) = &new_inst {
        backup_once(root, INSTALLED, "installed-manifest.legacy-backup.json")?;
        write_json(&inst_path, inst)?;
        notes.push("migrated installed-manifest.json (legacy backup kept)".to_string());
    }
    if let Some(orig) = &new_orig {
        backup_once(root, ORIG_MANIFEST, "originals/manifest.legacy-backup.json")?;
        write_json(&orig_path, orig)?;
        notes.push("migrated originals/manifest.json (legacy backup kept)".to_string());
    }
    Ok(notes.join("\n"))
}

fn check_marker(engine: &str, version: u32, label: &str) -> Result<()> {
    if engine != ENGINE {
        bail!(
            "{}: legacy or foreign state (engine='{}'); refusing to act (fail closed)",
            label,
            engine
        );
    }
    if version != VERSION {
        bail!(
            "{}: unsupported state version {}; refusing to act",
            label,
            version
        );
    }
    Ok(())
}

fn validate_entries(names: &[String], label: &str) -> Result<()> {
    if names.len() != 3 {
        bail!(
            "{}: expected exactly three payload entries, found {}",
            label,
            names.len()
        );
    }
    let mut seen = BTreeSet::new();
    for n in names {
        allowed_name(n)?;
        if !seen.insert(n.to_ascii_lowercase()) {
            bail!("{}: duplicate payload name '{}'", label, n);
        }
    }
    for n in crate::NAMES {
        if !seen.contains(&n.to_ascii_lowercase()) {
            bail!("{}: missing allowlisted payload name '{}'", label, n);
        }
    }
    Ok(())
}

fn reject_legacy_version(v: &serde_json::Value, label: &str) -> Result<()> {
    if v.get("version").is_some() {
        bail!(
            "{}: legacy file carries a 'version' key; unsupported (fail closed)",
            label
        );
    }
    Ok(())
}

fn validate_legacy_state_entries(files: &[StateEntry]) -> Result<()> {
    for f in files {
        allowed_name(&f.name)
            .with_context(|| format!("{}: legacy state entry '{}'", STATE, f.name))?;
        if !is_hex64(&f.live_sha256.to_ascii_lowercase()) {
            bail!(
                "{}: legacy state entry '{}' liveSha256 is not a SHA-256 digest (fail closed)",
                STATE,
                f.name
            );
        }
    }
    Ok(())
}

fn validate_legacy_orig_entries(root: &Path, files: &[OriginalEntry]) -> Result<()> {
    for f in files {
        if !is_hex64(&f.sha256) {
            bail!(
                "{}: legacy entry '{}' originalSha256 is not a SHA-256 digest (fail closed)",
                ORIG_MANIFEST,
                f.name
            );
        }
        safe_child(root, &f.source).with_context(|| {
            format!("{}: legacy entry '{}' source refused", ORIG_MANIFEST, f.name)
        })?;
    }
    Ok(())
}

fn validate_legacy_inst_entries(root: &Path, files: &[InstalledEntry]) -> Result<()> {
    for f in files {
        if !is_hex64(&f.original_sha256) || !is_hex64(&f.merged_sha256) {
            bail!(
                "{}: legacy entry '{}' hashes are not SHA-256 digests (fail closed)",
                INSTALLED,
                f.name
            );
        }
        safe_child(root, &f.stage).with_context(|| {
            format!("{}: legacy entry '{}' stage refused", INSTALLED, f.name)
        })?;
    }
    Ok(())
}

fn read_json_text(p: &Path, label: &str) -> Result<String> {
    let txt = fs::read_to_string(p).with_context(|| format!("reading {}", label))?;
    Ok(txt
        .strip_prefix('\u{feff}')
        .map(str::to_string)
        .unwrap_or(txt))
}

fn load_orig(root: &Path) -> Result<OriginalManifest> {
    let p = root.join(ORIG_MANIFEST);
    if !p.is_file() {
        bail!(
            "{} not found; nothing has been captured by this engine",
            ORIG_MANIFEST
        );
    }
    let txt = read_json_text(&p, ORIG_MANIFEST)?;
    let v: serde_json::Value = serde_json::from_str(&txt)
        .with_context(|| "parsing originals manifest (legacy or corrupt)")?;
    let m: OriginalManifest = if v.get("engine").is_some() {
        serde_json::from_value(v).with_context(|| "parsing originals manifest (legacy or corrupt)")?
    } else {
        reject_legacy_version(&v, ORIG_MANIFEST)?;
        let leg: LegacyOriginals =
            serde_json::from_value(v).with_context(|| "parsing originals manifest (legacy or corrupt)")?;
        let synth = OriginalManifest {
            engine: ENGINE.to_string(),
            version: VERSION,
            variant: String::new(),
            generated: leg.generated.unwrap_or_default(),
            files: leg
                .files
                .into_iter()
                .map(|e| OriginalEntry {
                    name: e.name,
                    source: e.original_path.replace('\\', "/"),
                    sha256: e.original_sha256.to_ascii_lowercase(),
                    size: e.original_size,
                })
                .collect(),
        };
        validate_legacy_orig_entries(root, &synth.files)?;
        synth
    };
    check_marker(&m.engine, m.version, ORIG_MANIFEST)?;
    validate_entries(
        &m.files.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
        ORIG_MANIFEST,
    )?;
    Ok(m)
}

fn load_installed(root: &Path) -> Result<InstalledManifest> {
    let p = root.join(INSTALLED);
    if !p.is_file() {
        bail!(
            "{} not found; build the stage first (action 'merge' or 'install')",
            INSTALLED
        );
    }
    let txt = read_json_text(&p, INSTALLED)?;
    let v: serde_json::Value = serde_json::from_str(&txt)
        .with_context(|| "parsing installed manifest (legacy or corrupt)")?;
    let m: InstalledManifest = if v.get("engine").is_some() {
        serde_json::from_value(v).with_context(|| "parsing installed manifest (legacy or corrupt)")?
    } else {
        reject_legacy_version(&v, INSTALLED)?;
        let leg: LegacyInstalled =
            serde_json::from_value(v).with_context(|| "parsing installed manifest (legacy or corrupt)")?;
        let raw_variant = leg.variant_id.clone();
        let variant = crate::canonical_variant(&raw_variant).with_context(|| {
            format!(
                "{}: legacy variant '{}' does not canonicalize; refusing to act (fail closed)",
                INSTALLED, raw_variant
            )
        })?;
        let synth = InstalledManifest {
            engine: ENGINE.to_string(),
            version: VERSION,
            variant,
            blue: 0,
            dark: 0,
            glow: crate::DEFAULT_GLOW,
            files: leg
                .files
                .into_iter()
                .map(|e| InstalledEntry {
                    name: e.name,
                    stage: e.stage_path.replace('\\', "/"),
                    original_sha256: e.original_sha256.to_ascii_lowercase(),
                    merged_sha256: e.merged_sha256.to_ascii_lowercase(),
                    merged_size: e.merged_size,
                })
                .collect(),
        };
        validate_legacy_inst_entries(root, &synth.files)?;
        synth
    };
    check_marker(&m.engine, m.version, INSTALLED)?;
    validate_entries(
        &m.files.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
        INSTALLED,
    )?;
    Ok(m)
}

fn load_state(root: &Path) -> Result<Option<State>> {
    let p = root.join(STATE);
    match fs::symlink_metadata(&p) {
        Ok(md) => {
            let ft = md.file_type();
            if ft.is_symlink() || !ft.is_file() {
                bail!(
                    "{}: exists but is not a regular file; refusing to act (fail closed)",
                    STATE
                );
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", STATE)),
    }
    let txt = read_json_text(&p, STATE)?;
    let v: serde_json::Value =
        serde_json::from_str(&txt).with_context(|| "parsing state.json (legacy or corrupt)")?;
    let st: State = if v.get("engine").is_some() {
        serde_json::from_value(v).with_context(|| "parsing state.json (legacy or corrupt)")?
    } else {
        reject_legacy_version(&v, STATE)?;
        let leg: LegacyState =
            serde_json::from_value(v).with_context(|| "parsing state.json (legacy or corrupt)")?;
        let synth = State {
            engine: ENGINE.to_string(),
            version: VERSION,
            mode: leg.mode,
            variant: legacy_variant(root),
            blue: 0,
            dark: 0,
            glow: crate::DEFAULT_GLOW,
            files: leg
                .files
                .into_iter()
                .map(|e| StateEntry {
                    name: e.name,
                    live_sha256: e.live_sha256.to_ascii_lowercase(),
                })
                .collect(),
            error: String::new(),
        };
        validate_legacy_state_entries(&synth.files)?;
        synth
    };
    check_marker(&st.engine, st.version, STATE)?;
    if !MODES.contains(&st.mode.as_str()) {
        bail!(
            "state.json: unknown mode '{}'; refusing to act (fail closed)",
            st.mode
        );
    }
    Ok(Some(st))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let txt = serde_json::to_string_pretty(value)?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state.json".to_string());
    let tmp = parent.join(format!("{}.tmp-{}", file_name, build_seq()));
    let write_outcome = (|| -> Result<()> {
        fs::write(&tmp, txt.as_bytes()).with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    })();
    if write_outcome.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_outcome
}

// ---------------------------------------------------------------------------
// Path confinement and hashing.
// ---------------------------------------------------------------------------

fn lex_normalize(p: &Path) -> Result<PathBuf> {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()?.join(p)
    };
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(std::path::MAIN_SEPARATOR.to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    bail!("path normalizes above its root: {}", p.display());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Ok(out)
}

fn norm_key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

fn eq_path(a: &Path, b: &Path) -> bool {
    norm_key(a) == norm_key(b)
}

fn inside(child: &Path, parent: &Path) -> bool {
    let c = norm_key(child);
    let p = norm_key(parent);
    let p = p.trim_end_matches(std::path::MAIN_SEPARATOR);
    c == p || c.starts_with(&format!("{}{}", p, std::path::MAIN_SEPARATOR))
}

fn allowed_name(name: &str) -> Result<()> {
    if Path::new(name)
        .file_name()
        .map(|f| f == std::ffi::OsStr::new(name))
        .unwrap_or(false)
        && crate::NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
    {
        return Ok(());
    }
    bail!(
        "refused payload name '{}': not a bare allowlisted basename {:?}",
        name,
        crate::NAMES
    );
}

fn safe_child(root: &Path, rel: &str) -> Result<PathBuf> {
    if rel.trim().is_empty() {
        bail!("refused empty relative path; a manifest row must name a path under root");
    }
    let r = Path::new(rel);
    for c in r.components() {
        if matches!(c, Component::Prefix(_) | Component::RootDir) {
            bail!(
                "refused absolute/UNC path '{}': must be relative to root",
                rel
            );
        }
    }
    let full = lex_normalize(&root.join(r))?;
    if eq_path(&full, root) {
        bail!("refused '{}': resolves to root itself, not a child", rel);
    }
    if !inside(&full, root) {
        bail!(
            "refused '{}': resolves to '{}', which escapes root",
            rel,
            full.display()
        );
    }
    assert_no_system_write(&full, "manifest path")?;
    Ok(full)
}

fn assert_no_system_write(path: &Path, label: &str) -> Result<()> {
    let (_, live_system) = crate::live_paths();
    let live_system = lex_normalize(&live_system)?;
    if inside(path, &live_system) {
        bail!(
            "refused {} '{}': resolves inside the live SystemResources directory",
            label,
            path.display()
        );
    }
    Ok(())
}

fn validate_paths(root: &Path, system: &Path, live: bool) -> Result<(PathBuf, PathBuf)> {
    let r = lex_normalize(root)?;
    let s = lex_normalize(system)?;
    if eq_path(&r, &s) {
        bail!("refused: root and system must be different directories");
    }
    if inside(&r, &s) {
        bail!("refused: root is inside system; the engine never writes system-owned paths");
    }
    if !live {
        let (live_root, live_system) = crate::live_paths();
        let lr = lex_normalize(&live_root)?;
        let ls = lex_normalize(&live_system)?;
        if eq_path(&r, &lr) || inside(&r, &lr) {
            bail!("refused: non-live run may not use the live installer root");
        }
        if eq_path(&s, &ls) || inside(&s, &ls) {
            bail!("refused: non-live run may not use the live SystemResources directory");
        }
    }
    Ok((r, s))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(sha256_hex(&bytes))
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn hash_eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

// ---------------------------------------------------------------------------
// Lock, journal, live classification.
// ---------------------------------------------------------------------------

struct LockGuard {
    path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_lock(root: &Path) -> Result<LockGuard> {
    let logs = root.join(LOGS);
    fs::create_dir_all(&logs)?;
    let path = logs.join("ArcIcons.lock");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let _ = writeln!(f, "engine={} pid={}", ENGINE, std::process::id());
                return Ok(LockGuard { path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(md) = fs::metadata(&path) {
                    if let Ok(mtime) = md.modified() {
                        if let Ok(age) = mtime.elapsed() {
                            if age > Duration::from_secs(600) {
                                let _ = fs::remove_file(&path);
                                continue;
                            }
                        }
                    }
                }
                if Instant::now() >= deadline {
                    bail!(
                        "could not acquire {} within 30s (another run holds the lock)",
                        path.display()
                    );
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn stamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

fn journal(root: &Path, file: &str, line: &str) {
    let logs = root.join(LOGS);
    if fs::create_dir_all(&logs).is_err() {
        return;
    }
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join(file))
    {
        let _ = writeln!(f, "ts={} {}", stamp(), line);
    }
}

#[derive(Clone, Debug)]
enum Live {
    Missing,
    Unreadable,
    Hash(String),
}

impl Live {
    fn read(path: &Path) -> Live {
        if !path.is_file() {
            return Live::Missing;
        }
        match fs::read(path) {
            Ok(b) => Live::Hash(sha256_hex(&b)),
            Err(_) => Live::Unreadable,
        }
    }

    fn class(&self, original: &str, merged: Option<&str>) -> &'static str {
        match self {
            Live::Hash(h) if hash_eq(h, original) => "original",
            Live::Hash(h) if merged.map(|m| hash_eq(h, m)).unwrap_or(false) => "merged",
            Live::Hash(_) => "unknown",
            Live::Missing => "missing",
            Live::Unreadable => "unreadable",
        }
    }

    fn display(&self) -> String {
        match self {
            Live::Missing => "<missing>".to_string(),
            Live::Unreadable => "<unreadable>".to_string(),
            Live::Hash(h) => h.clone(),
        }
    }
}

fn live_path(system: &Path, name: &str) -> Result<PathBuf> {
    allowed_name(name)?;
    let p = lex_normalize(&system.join(name))?;
    if !inside(&p, system) {
        bail!("live path '{}' escapes system directory", name);
    }
    Ok(p)
}

// ---------------------------------------------------------------------------
// Immutable-original capture and stage build.
// ---------------------------------------------------------------------------

fn mark_readonly(path: &Path) {
    if let Ok(md) = fs::metadata(path) {
        let mut perms = md.permissions();
        perms.set_readonly(true);
        let _ = fs::set_permissions(path, perms);
    }
}

fn capture_originals(root: &Path, system: &Path) -> Result<String> {
    let dir = safe_child(root, ORIGINALS)?;
    fs::create_dir_all(&dir)?;
    let mut files = Vec::new();
    let mut lines = vec!["ARC-INSTALLER-CAPTURE: begin".to_string()];
    for name in crate::NAMES {
        let src = live_path(system, name)?;
        if !src.is_file() {
            bail!(
                "capture: {} not found in system directory; cannot back up pristine originals",
                name
            );
        }
        let bytes = fs::read(&src)?;
        let sha = sha256_hex(&bytes);
        let size = bytes.len() as u64;
        let rel = format!("{}/{}", ORIGINALS, name);
        let dst = safe_child(root, &rel)?;
        if dst.exists() {
            bail!(
                "capture: pristine backup '{}' already exists; refusing to overwrite",
                rel
            );
        }
        fs::write(&dst, &bytes)?;
        if sha256_file(&dst)? != sha {
            bail!("capture: backup hash mismatch for {}", name);
        }
        mark_readonly(&dst);
        files.push(OriginalEntry {
            name: name.to_string(),
            source: rel,
            sha256: sha.clone(),
            size,
        });
        lines.push(format!("  capture {} sha256={} size={}", name, sha, size));
    }
    let manifest = OriginalManifest {
        engine: ENGINE.to_string(),
        version: VERSION,
        variant: String::new(),
        generated: stamp(),
        files,
    };
    write_json(&safe_child(root, ORIG_MANIFEST)?, &manifest)?;
    lines.push("ARC-INSTALLER-CAPTURE: OK".to_string());
    Ok(lines.join("\n"))
}

/// Adopt a changed live stock file as the new pristine original.
///
/// Windows updates routinely replace the .mun payloads, which makes the
/// live hash differ from both recorded hashes (class `unknown`) and used
/// to brick every action with no in-engine remedy. Re-capture is the
/// safe form of that remedy: the live bytes must still parse and accept
/// the theme transplant, the previous backup is preserved beside the new
/// one (never overwritten or deleted), and the originals manifest moves
/// to the new hash so build/apply/verify all see one consistent record.
fn recapture_stock_file(
    root: &Path,
    system: &Path,
    orig: &mut OriginalManifest,
    name: &str,
) -> Result<String> {
    let dst = live_path(system, name)?;
    let bytes = fs::read(&dst)
        .with_context(|| format!("re-capturing {}: reading live stock file", name))?;
    // Structural proof the bytes are still a stock PE this engine can
    // transplant onto. arc is always embedded, so it serves as the
    // probe regardless of the variant being installed.
    let themed = crate::payload::theme_pe("arc", name, &bytes)
        .with_context(|| format!("re-capturing {}: live file is not a usable stock PE", name))?;
    if themed.is_empty() {
        bail!("re-capturing {}: theme transplant produced an empty file", name);
    }
    let sha = sha256_hex(&bytes);
    let entry = orig
        .files
        .iter_mut()
        .find(|f| f.name == name)
        .ok_or_else(|| anyhow::anyhow!("re-capturing {}: no originals entry", name))?;
    let backup = safe_child(root, &entry.source.clone())?;
    let mut preserved = String::new();
    if backup.exists() {
        let old_name = format!("{}.pre-recapture-{}.bak", name, &entry.sha256[..8]);
        let old_path = backup.with_file_name(&old_name);
        if old_path.exists() {
            bail!(
                "re-capturing {}: previous-stock preservation '{}' already exists; refusing to overwrite",
                name,
                old_name
            );
        }
        fs::rename(&backup, &old_path).with_context(|| {
            format!("re-capturing {}: preserving previous stock backup", name)
        })?;
        preserved = old_name;
    }
    fs::write(&backup, &bytes)
        .with_context(|| format!("re-capturing {}: writing new pristine backup", name))?;
    if sha256_file(&backup)? != sha {
        bail!("re-capturing {}: backup hash mismatch", name);
    }
    mark_readonly(&backup);
    entry.sha256 = sha.clone();
    entry.size = bytes.len() as u64;
    orig.generated = stamp();
    write_json(&safe_child(root, ORIG_MANIFEST)?, orig)?;
    Ok(format!(
        "  re-capture {} sha256={} size={} (live stock changed; previous backup preserved as {})",
        name,
        sha,
        bytes.len(),
        if preserved.is_empty() {
            "none existed".to_string()
        } else {
            preserved
        }
    ))
}

fn promote_stage(
    root: &Path,
    new_stage_rel: &str,
    new_manifest_rel: &str,
    seq: &str,
) -> Result<()> {
    let stage = safe_child(root, STAGE)?;
    let manifest = safe_child(root, INSTALLED)?;
    let new_stage = safe_child(root, new_stage_rel)?;
    let new_manifest = safe_child(root, new_manifest_rel)?;
    let old_stage = safe_child(root, &format!("{}.old-{}", STAGE, seq))?;
    let old_manifest = safe_child(root, &format!("{}.old-{}", INSTALLED, seq))?;

    let mut moved_stage = false;
    let mut moved_manifest = false;
    let mut placed_stage = false;
    let mut placed_manifest = false;
    let outcome = (|| -> Result<()> {
        if stage.exists() {
            fs::rename(&stage, &old_stage)?;
            moved_stage = true;
        }
        if manifest.exists() {
            fs::rename(&manifest, &old_manifest)?;
            moved_manifest = true;
        }
        fs::rename(&new_stage, &stage)?;
        placed_stage = true;
        fs::rename(&new_manifest, &manifest)?;
        placed_manifest = true;
        Ok(())
    })();
    if let Err(err) = outcome {
        if placed_manifest {
            let _ = fs::rename(&manifest, &new_manifest);
        }
        if placed_stage {
            let _ = fs::rename(&stage, &new_stage);
        }
        if moved_manifest {
            let _ = fs::rename(&old_manifest, &manifest);
        }
        if moved_stage {
            let _ = fs::rename(&old_stage, &stage);
        }
        return Err(err.context("stage promotion failed; previous stage and manifest restored"));
    }
    let _ = fs::remove_dir_all(&old_stage);
    let _ = fs::remove_file(&old_manifest);
    Ok(())
}

fn build_stage(root: &Path, s: &crate::Settings) -> Result<String> {
    validate_variant(&s.variant)?;
    let orig = load_orig(root)?;
    let seq = build_seq();
    let stage_rel = format!("{}.build-{}", STAGE, seq);
    let manifest_rel = format!("{}.build-{}", INSTALLED, seq);
    let stage_dir = safe_child(root, &stage_rel)?;
    fs::create_dir_all(&stage_dir)?;
    let mut files = Vec::new();
    let mut lines = vec![format!(
        "ARC-INSTALLER-MERGE: variant={} blue={} dark={} glow={} (staged separately)",
        s.variant, s.blue, s.dark, s.glow
    )];
    for e in &orig.files {
        if !is_hex64(&e.sha256) {
            bail!("{}: originalSha256 is not a SHA-256 digest", e.name);
        }
        let original = safe_child(root, &e.source)?;
        if sha256_file(&original)? != e.sha256 {
            bail!(
                "{}: pristine backup drifted from recorded hash (fail closed)",
                e.name
            );
        }
        let stock_bytes = fs::read(&original)?;
        let theme = crate::payload::theme_pe(&s.variant, &e.name, &stock_bytes)?;
        let row_rel = format!("{}/{}", STAGE, e.name);
        let out = safe_child(root, &format!("{}/{}", stage_rel, e.name))?;
        if out.exists() {
            bail!(
                "{}: merge target already exists in the fresh build directory",
                e.name
            );
        }
        crate::merge::merge(&original, &theme, &out, s)?;
        let merged_sha = sha256_file(&out)?;
        let merged_size = fs::metadata(&out)?.len();
        if merged_size == 0 {
            bail!("{}: merge produced an empty stage file", e.name);
        }
        lines.push(format!(
            "  merge {} -> {} sha256={}",
            e.name, row_rel, merged_sha
        ));
        files.push(InstalledEntry {
            name: e.name.clone(),
            stage: row_rel,
            original_sha256: e.sha256.clone(),
            merged_sha256: merged_sha,
            merged_size,
        });
    }
    let manifest_path = safe_child(root, &manifest_rel)?;
    let manifest = InstalledManifest {
        engine: ENGINE.to_string(),
        version: VERSION,
        variant: s.variant.clone(),
        blue: s.blue,
        dark: s.dark,
        glow: s.glow,
        files,
    };
    write_json(&manifest_path, &manifest)?;
    let rebuilt: InstalledManifest = serde_json::from_str(&fs::read_to_string(&manifest_path)?)
        .context("re-reading the freshly built installed manifest")?;
    check_marker(&rebuilt.engine, rebuilt.version, &manifest_rel)?;
    validate_entries(
        &rebuilt
            .files
            .iter()
            .map(|f| f.name.clone())
            .collect::<Vec<_>>(),
        &manifest_rel,
    )?;
    for f in &rebuilt.files {
        let p = safe_child(root, &format!("{}/{}", stage_rel, f.name))?;
        if sha256_file(&p)? != f.merged_sha256 {
            bail!(
                "{}: freshly built stage hash does not match the new manifest",
                f.name
            );
        }
    }
    promote_stage(root, &stage_rel, &manifest_rel, &seq)?;
    lines.push("ARC-INSTALLER-MERGE: OK".to_string());
    Ok(lines.join("\n"))
}

fn validate_variant(v: &str) -> Result<()> {
    crate::canonical_variant(v)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// State writes and consistency helpers.
// ---------------------------------------------------------------------------

fn write_state(
    root: &Path,
    mode: &str,
    variant: &str,
    files: Vec<StateEntry>,
    error: &str,
) -> Result<()> {
    let (blue, dark, glow) = load_installed(root)
        .ok()
        .map(|m| (m.blue, m.dark, m.glow))
        .unwrap_or((0, 0, crate::DEFAULT_GLOW));
    let st = State {
        engine: ENGINE.to_string(),
        version: VERSION,
        mode: mode.to_string(),
        variant: variant.to_string(),
        blue,
        dark,
        glow,
        files,
        error: error.to_string(),
    };
    write_json(&safe_child(root, STATE)?, &st)
}

fn stage_and_backup(
    root: &Path,
    orig: &OriginalManifest,
    inst: &InstalledManifest,
) -> Result<Vec<(InstalledEntry, PathBuf, PathBuf)>> {
    let mut out = Vec::new();
    for f in &inst.files {
        let source = orig
            .files
            .iter()
            .find(|o| o.name == f.name)
            .map(|o| o.source.as_str())
            .ok_or_else(|| anyhow!("no originals row for {}", f.name))?;
        let backup = safe_child(root, source)?;
        let stage = safe_child(root, &f.stage)?;
        if sha256_file(&backup)? != f.original_sha256 {
            bail!(
                "{}: pristine backup drifted from recorded hash (fail closed)",
                f.name
            );
        }
        if sha256_file(&stage)? != f.merged_sha256 {
            bail!(
                "{}: staged file drifted from recorded merged hash (stale stage)",
                f.name
            );
        }
        out.push((f.clone(), stage, backup));
    }
    Ok(out)
}

fn abort_with_rollback(
    root: &Path,
    system: &Path,
    live: bool,
    mutated: &[(InstalledEntry, PathBuf, PathBuf)],
    variant: &str,
    err: anyhow::Error,
) -> anyhow::Error {
    let mut failures = Vec::new();
    for (entry, _, backup) in mutated.iter().rev() {
        let dst = match live_path(system, &entry.name) {
            Ok(p) => p,
            Err(e) => {
                failures.push(format!("{}: {}", entry.name, e));
                continue;
            }
        };
        match crate::security::replace(backup, &dst, live) {
            Ok(()) => match sha256_file(&dst) {
                Ok(h) if hash_eq(&h, &entry.original_sha256) => {}
                Ok(h) => failures.push(format!(
                    "{}: rollback hash {} != original {}",
                    entry.name, h, entry.original_sha256
                )),
                Err(e) => failures.push(format!("{}: rollback hash unreadable: {}", entry.name, e)),
            },
            Err(e) => failures.push(format!("{}: rollback replace failed: {}", entry.name, e)),
        }
        journal(
            root,
            "transaction.journal.jsonl",
            &format!("op=rollback name={}", entry.name),
        );
    }
    let files = mutated
        .iter()
        .map(|(e, _, _)| StateEntry {
            name: e.name.clone(),
            live_sha256: "<rolled-back>".to_string(),
        })
        .collect();
    let detail = if failures.is_empty() {
        format!("{}", err)
    } else {
        format!("{}\n  ROLLBACK FAILURES: {}", err, failures.join("; "))
    };
    let _ = write_state(root, "partial", variant, files, &detail);
    journal(
        root,
        "transaction.journal.jsonl",
        &format!("op=partial error={}", detail.replace('\n', " ")),
    );
    anyhow!(
        "ARC-INSTALLER: FAIL {}\n  Rolled back {} file(s); state.json mode=partial.",
        detail,
        mutated.len()
    )
}

// ---------------------------------------------------------------------------
// Mutating transactions.
// ---------------------------------------------------------------------------

fn apply_merged(root: &Path, system: &Path, live: bool) -> Result<String> {
    let orig = load_orig(root)?;
    let inst = load_installed(root)?;
    let rows = stage_and_backup(root, &orig, &inst)?;
    let mut lines = vec!["ARC-INSTALLER-APPLY: begin".to_string()];
    for (entry, _, _) in &rows {
        let dst = live_path(system, &entry.name)?;
        let live_now = Live::read(&dst);
        let class = live_now.class(&entry.original_sha256, Some(&entry.merged_sha256));
        if class == "unknown" || class == "unreadable" || class == "missing" {
            bail!(
                "{}: live payload is {} (fail closed; run Install to re-capture changed stock files, then Apply)",
                entry.name,
                class
            );
        }
    }
    let _lock = acquire_lock(root)?;
    let mut mutated: Vec<(InstalledEntry, PathBuf, PathBuf)> = Vec::new();
    for (entry, stage, backup) in &rows {
        let dst = live_path(system, &entry.name)?;
        journal(
            root,
            "transaction.journal.jsonl",
            &format!(
                "op=apply-begin name={} src={} dst={}",
                entry.name,
                stage.display(),
                dst.display()
            ),
        );
        if let Err(e) = crate::security::replace(stage, &dst, live) {
            journal(
                root,
                "transaction.journal.jsonl",
                &format!("op=apply-fail name={} error={}", entry.name, e),
            );
            return Err(abort_with_rollback(
                root,
                system,
                live,
                &mutated,
                &inst.variant,
                e,
            ));
        }
        match sha256_file(&dst) {
            Ok(h) if hash_eq(&h, &entry.merged_sha256) => {}
            Ok(h) => {
                mutated.push((entry.clone(), stage.clone(), backup.clone()));
                return Err(abort_with_rollback(
                    root,
                    system,
                    live,
                    &mutated,
                    &inst.variant,
                    anyhow!(
                        "{}: live hash {} != merged {}",
                        entry.name,
                        h,
                        entry.merged_sha256
                    ),
                ));
            }
            Err(e) => {
                mutated.push((entry.clone(), stage.clone(), backup.clone()));
                return Err(abort_with_rollback(
                    root,
                    system,
                    live,
                    &mutated,
                    &inst.variant,
                    e,
                ));
            }
        }
        mutated.push((entry.clone(), stage.clone(), backup.clone()));
        journal(
            root,
            "transaction.journal.jsonl",
            &format!(
                "op=apply-end name={} hash={}",
                entry.name, entry.merged_sha256
            ),
        );
        lines.push(format!("  {} -> {}", entry.name, entry.merged_sha256));
    }
    let state_files = rows
        .iter()
        .map(|(e, _, _)| StateEntry {
            name: e.name.clone(),
            live_sha256: e.merged_sha256.clone(),
        })
        .collect();
    write_state(root, "installed", &inst.variant, state_files, "")?;
    journal(
        root,
        "transaction.journal.jsonl",
        "op=apply mode=installed result=ok",
    );
    lines.push("ARC-INSTALLER-APPLY: OK".to_string());
    Ok(lines.join("\n"))
}

fn restore_originals(root: &Path, system: &Path, live: bool, verb: &str) -> Result<String> {
    let orig = load_orig(root)?;
    let mut rows = Vec::new();
    let mut lines = vec![format!("ARC-INSTALLER-{}: begin", verb.to_uppercase())];
    for e in &orig.files {
        if !is_hex64(&e.sha256) {
            bail!("{}: originalSha256 is not a SHA-256 digest", e.name);
        }
        let backup = safe_child(root, &e.source)?;
        if sha256_file(&backup)? != e.sha256 {
            bail!(
                "{}: pristine backup drifted from recorded hash (fail closed)",
                e.name
            );
        }
        let dst = live_path(system, &e.name)?;
        let merged = load_installed(root).ok().and_then(|m| {
            m.files
                .iter()
                .find(|f| f.name == e.name)
                .map(|f| f.merged_sha256.clone())
        });
        let live_now = Live::read(&dst);
        let class = live_now.class(&e.sha256, merged.as_deref());
        if class == "unknown" || class == "unreadable" {
            bail!(
                "{}: live hash {} is neither original nor a recorded merge; refusing (fail closed)",
                e.name,
                live_now.display()
            );
        }
        rows.push((e.clone(), backup, dst));
    }
    let variant = load_state(root)?.map(|s| s.variant).unwrap_or_default();
    let _lock = acquire_lock(root)?;
    let mut mutated: Vec<(InstalledEntry, PathBuf, PathBuf)> = Vec::new();
    for (e, backup, dst) in &rows {
        journal(
            root,
            "transaction.journal.jsonl",
            &format!(
                "op=restore-begin name={} src={} dst={}",
                e.name,
                backup.display(),
                dst.display()
            ),
        );
        let partial = || InstalledEntry {
            name: e.name.clone(),
            stage: e.source.clone(),
            original_sha256: e.sha256.clone(),
            merged_sha256: e.sha256.clone(),
            merged_size: e.size,
        };
        if let Err(err) = crate::security::replace(backup, dst, live) {
            mutated.push((partial(), backup.clone(), backup.clone()));
            return Err(abort_with_rollback(
                root, system, live, &mutated, &variant, err,
            ));
        }
        match sha256_file(dst) {
            Ok(h) if hash_eq(&h, &e.sha256) => {}
            Ok(h) => {
                mutated.push((partial(), backup.clone(), backup.clone()));
                return Err(abort_with_rollback(
                    root,
                    system,
                    live,
                    &mutated,
                    &variant,
                    anyhow!("{}: restored hash {} != original {}", e.name, h, e.sha256),
                ));
            }
            Err(err) => {
                mutated.push((partial(), backup.clone(), backup.clone()));
                return Err(abort_with_rollback(
                    root, system, live, &mutated, &variant, err,
                ));
            }
        }
        journal(
            root,
            "transaction.journal.jsonl",
            &format!("op=restore-end name={} hash={}", e.name, e.sha256),
        );
        lines.push(format!("  {} -> {}", e.name, e.sha256));
    }
    let state_files = rows
        .iter()
        .map(|(e, _, _)| StateEntry {
            name: e.name.clone(),
            live_sha256: e.sha256.clone(),
        })
        .collect();
    write_state(root, "original", &variant, state_files, "")?;
    journal(
        root,
        "transaction.journal.jsonl",
        "op=restore mode=original result=ok",
    );
    lines.push(format!(
        "ARC-INSTALLER-{}: OK (mode=original)",
        verb.to_uppercase()
    ));
    Ok(lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Read-only verification and status.
// ---------------------------------------------------------------------------

fn verify_check(root: &Path, system: &Path) -> Result<String> {
    let orig = load_orig(root)?;
    let mut failures = Vec::new();
    let mut notes = Vec::new();
    let state = load_state(root)?;
    let mode = match state {
        Some(ref st) => st.mode.clone(),
        None => {
            if root.join(INSTALLED).is_file() {
                bail!("installed-manifest.json present but state.json declares no mode; inconsistent legacy state (fail closed)");
            }
            "original".to_string()
        }
    };
    if !MODES.contains(&mode.as_str()) {
        bail!("verify: unknown mode '{}'", mode);
    }
    if mode == "partial" {
        failures.push("mode=partial: the last transaction did not complete".to_string());
    }
    if mode == "drifted" {
        failures.push("mode=drifted: a live payload is unknown; re-merge required".to_string());
    }
    let inst = if mode == "installed" {
        Some(load_installed(root)?)
    } else {
        None
    };
    let mut report = vec![format!("ARC-INSTALLER-VERIFY: mode={}", mode)];
    for e in &orig.files {
        report.push(format!("--- {}", e.name));
        if !is_hex64(&e.sha256) {
            failures.push(format!("{}: malformed originalSha256", e.name));
        }
        let backup = match safe_child(root, &e.source) {
            Ok(p) => p,
            Err(err) => {
                failures.push(format!("{}: originalPath refused: {}", e.name, err));
                continue;
            }
        };
        match sha256_file(&backup) {
            Ok(h) if hash_eq(&h, &e.sha256) => report.push(format!("  [backup] OK {}", h)),
            Ok(h) => failures.push(format!(
                "{}: backup hash {} != recorded {}",
                e.name, h, e.sha256
            )),
            Err(err) => failures.push(format!("{}: backup unreadable: {}", e.name, err)),
        }
        let dst = match live_path(system, &e.name) {
            Ok(p) => p,
            Err(err) => {
                failures.push(format!("{}: live path refused: {}", e.name, err));
                continue;
            }
        };
        let live_now = Live::read(&dst);
        let expected = if let Some(ref m) = inst {
            m.files
                .iter()
                .find(|f| f.name == e.name)
                .map(|f| f.merged_sha256.clone())
        } else if mode == "original" {
            Some(e.sha256.clone())
        } else {
            None
        };
        match expected {
            Some(want) => match &live_now {
                Live::Hash(h) if hash_eq(h, &want) => report.push(format!(
                    "  [hash] OK {} ({})",
                    h,
                    if inst.is_some() { "merged" } else { "original" }
                )),
                Live::Hash(h) => {
                    failures.push(format!(
                        "{}: live hash {} != recorded {} (mode={})",
                        e.name, h, want, mode
                    ));
                    report.push(format!("  [hash] MISMATCH live={} want={}", h, want));
                }
                other => {
                    failures.push(format!(
                        "{}: live {} != recorded {}",
                        e.name,
                        other.display(),
                        want
                    ));
                    report.push(format!("  [hash] {}", other.display()));
                }
            },
            None => {
                let class = live_now.class(&e.sha256, None);
                notes.push(format!(
                    "{}: live {} class={} (mode={}; no single expected hash)",
                    e.name,
                    live_now.display(),
                    class,
                    mode
                ));
            }
        }
        if let Some(ref m) = inst {
            if let Some(row) = m.files.iter().find(|f| f.name == e.name) {
                let stage = match safe_child(root, &row.stage) {
                    Ok(p) => p,
                    Err(err) => {
                        failures.push(format!("{}: stagePath refused: {}", e.name, err));
                        continue;
                    }
                };
                match sha256_file(&stage) {
                    Ok(h) if hash_eq(&h, &row.merged_sha256) => {
                        report.push(format!("  [stage] OK {}", h))
                    }
                    Ok(h) => failures.push(format!(
                        "{}: stage hash {} != manifest {}",
                        e.name, h, row.merged_sha256
                    )),
                    Err(err) => failures.push(format!("{}: stage unreadable: {}", e.name, err)),
                }
            } else {
                failures.push(format!("{}: installed manifest has no row", e.name));
            }
        }
    }
    for n in &notes {
        report.push(format!("note: {}", n));
    }
    if failures.is_empty() {
        report.push("ARC-INSTALLER-VERIFY: PASS".to_string());
        Ok(report.join("\n"))
    } else {
        report.push("ARC-INSTALLER-VERIFY: FAIL".to_string());
        for f in &failures {
            report.push(format!("  FAIL: {}", f));
        }
        Err(anyhow!("{}", report.join("\n")))
    }
}

// ---------------------------------------------------------------------------
// Action dispatch.
// ---------------------------------------------------------------------------

fn action_install(root: &Path, system: &Path, s: &crate::Settings, live: bool) -> Result<String> {
    validate_variant(&s.variant)?;
    let (root, system) = validate_paths(root, system, live)?;
    let fresh = !root.join(STATE).exists()
        && !root.join(INSTALLED).exists()
        && !root.join(ORIGINALS).exists();
    let mut out = Vec::new();
    if fresh {
        out.push(capture_originals(&root, &system)?);
        out.push(build_stage(&root, s)?);
        out.push(apply_merged(&root, &system, live)?);
    } else {
        let recorded_variant = load_state(&root)?
            .and_then(|st| crate::canonical_variant(&st.variant).ok())
            .unwrap_or_default();
        let mut orig = load_orig(&root)?;
        let old_inst = load_installed(&root)?;
        let mut need_restore = recorded_variant != s.variant
            || old_inst.blue != s.blue
            || old_inst.dark != s.dark
            || old_inst.glow != s.glow;
        // Classify and restore while the OLD manifest is still authoritative:
        // it is the only record of the merged hashes currently on disk.
        for idx in 0..orig.files.len() {
            let e = orig.files[idx].clone();
            let dst = live_path(&system, &e.name)?;
            let merged = old_inst
                .files
                .iter()
                .find(|f| f.name == e.name)
                .map(|f| f.merged_sha256.clone());
            let class = Live::read(&dst).class(&e.sha256, merged.as_deref());
            match class {
                // A Windows update replaced the stock file. Adopt the new
                // stock bytes as the pristine original (previous backup
                // preserved) and continue; build_stage then merges the
                // theme onto the new stock instead of the stale record.
                "unknown" => {
                    out.push(recapture_stock_file(&root, &system, &mut orig, &e.name)?);
                }
                "missing" => bail!(
                    "{}: live payload is missing (fail closed; run Revert to recreate it from the pristine backup, then Install)",
                    e.name
                ),
                "unreadable" => bail!(
                    "{}: live payload is unreadable (fail closed; fix the live file access, then retry Install)",
                    e.name
                ),
                _ => {}
            }
            if class == "merged" {
                need_restore = true;
            }
        }
        if need_restore {
            out.push(restore_originals(&root, &system, live, "restore")?);
        }
        // build_stage writes to a fresh stage and manifest, then promotes them
        // only after full validation; an earlier build failure leaves the old
        // known hashes and stage intact.
        out.push(build_stage(&root, s)?);
        out.push(apply_merged(&root, &system, live)?);
    }
    out.push(verify_check(&root, &system)?);
    Ok(out.join("\n"))
}

fn action_repair(root: &Path, system: &Path, live: bool) -> Result<String> {
    let (root, system) = validate_paths(root, system, live)?;
    let state = load_state(&root)?;
    match state {
        None => return Ok("ARC-INSTALLER-REPAIR: no-action (no state.json)".to_string()),
        Some(ref st) if st.mode != "installed" => {
            return Ok(format!(
                "ARC-INSTALLER-REPAIR: no-action (mode={})",
                st.mode
            ));
        }
        Some(_) => {}
    }
    let orig = load_orig(&root)?;
    let inst = load_installed(&root)?;
    let mut safe_drift = Vec::new();
    let mut unknown = Vec::new();
    for e in &orig.files {
        let dst = live_path(&system, &e.name)?;
        let merged = inst
            .files
            .iter()
            .find(|f| f.name == e.name)
            .map(|f| f.merged_sha256.clone());
        let live_now = Live::read(&dst);
        let class = live_now.class(&e.sha256, merged.as_deref());
        match class {
            "merged" => {}
            "original" => safe_drift.push(e.name.clone()),
            _ => unknown.push(format!("{}: {}", e.name, live_now.display())),
        }
    }
    if !unknown.is_empty() {
        let files = orig
            .files
            .iter()
            .map(|e| StateEntry {
                name: e.name.clone(),
                live_sha256: "<unknown>".to_string(),
            })
            .collect();
        write_state(
            &root,
            "drifted",
            &inst.variant,
            files,
            "live payload matches neither original nor merge",
        )?;
        bail!(
            "ARC-INSTALLER-REPAIR: drift-unknown-payload ({}); system untouched, state.json mode=drifted",
            unknown.join("; ")
        );
    }
    if safe_drift.is_empty() {
        return Ok("ARC-INSTALLER-REPAIR: no-action (live files match merged theme)".to_string());
    }
    let mut out = vec![format!(
        "ARC-INSTALLER-REPAIR: safe re-apply for {}",
        safe_drift.join(", ")
    )];
    out.push(apply_merged(&root, &system, live)?);
    out.push(verify_check(&root, &system)?);
    Ok(out.join("\n"))
}

fn action_status(root: &Path, system: &Path, s: &crate::Settings, live: bool) -> Result<String> {
    let (root, system) = validate_paths(root, system, live)?;
    let state = load_state(&root)?;
    // Truth files are parsed, not swallowed: a corrupt manifest is a failure,
    // while a sandbox with no truth files at all is truthfully "not installed".
    let inst = if root.join(INSTALLED).is_file() {
        Some(load_installed(&root)?)
    } else {
        None
    };
    let has_orig = root.join(ORIG_MANIFEST).is_file();
    if state.is_none() && inst.is_none() && !has_orig {
        return Ok([
            "ARC-INSTALLER-STATUS".to_string(),
            format!("  folder  : {}", root.display()),
            "  state   : none".to_string(),
            format!("  variant : {}  built: none (no recorded merge)", s.variant),
            "  status  : NOT-INSTALLED (empty sandbox; build an install preview first)".to_string(),
        ]
        .join("\n"));
    }
    let mode = state
        .as_ref()
        .map(|st| st.mode.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let built = inst.as_ref().map(|m| m.variant.clone()).unwrap_or_default();
    let mark = if built.is_empty() {
        "unknown"
    } else if built == s.variant {
        "ok"
    } else {
        "MISMATCH"
    };
    let mut report = vec![
        "ARC-INSTALLER-STATUS".to_string(),
        format!("  folder  : {}", root.display()),
        format!("  state   : {}", mode),
        format!(
            "  variant : {}  built: {}  ({})",
            s.variant,
            if built.is_empty() {
                "none"
            } else {
                built.as_str()
            },
            mark
        ),
    ];
    let orig = if has_orig {
        Some(load_orig(&root)?)
    } else {
        None
    };
    if let Some(ref o) = orig {
        for e in &o.files {
            let dst = live_path(&system, &e.name)?;
            let merged = inst.as_ref().and_then(|m| {
                m.files
                    .iter()
                    .find(|f| f.name == e.name)
                    .map(|f| f.merged_sha256.clone())
            });
            let class = Live::read(&dst).class(&e.sha256, merged.as_deref());
            report.push(format!("    {:<18} {}", e.name, class));
        }
    }
    match verify_check(&root, &system) {
        Ok(v) => {
            report.push("  status  : PASS".to_string());
            report.push(v);
            Ok(report.join("\n"))
        }
        Err(v) => {
            report.push("  status  : FAIL".to_string());
            report.push(v.to_string());
            Err(anyhow!("{}", report.join("\n")))
        }
    }
}

pub fn run(
    action: &str,
    s: &crate::Settings,
    root: &Path,
    system: &Path,
    live: bool,
) -> anyhow::Result<String> {
    if matches!(
        action,
        "install" | "uninstall" | "revert" | "apply" | "merge" | "repair"
    ) {
        let (r, _) = validate_paths(root, system, live)?;
        migrate_legacy(&r)?;
    }
    match action {
        "install" => action_install(root, system, s, live),
        "uninstall" => {
            let (r, sy) = validate_paths(root, system, live)?;
            let out = restore_originals(&r, &sy, live, "uninstall")?;
            Ok(format!("{}\n{}", out, verify_check(&r, &sy)?))
        }
        "revert" => {
            let (r, sy) = validate_paths(root, system, live)?;
            let out = restore_originals(&r, &sy, live, "revert")?;
            Ok(format!("{}\n{}", out, verify_check(&r, &sy)?))
        }
        "apply" => {
            let (r, sy) = validate_paths(root, system, live)?;
            let out = apply_merged(&r, &sy, live)?;
            Ok(format!("{}\n{}", out, verify_check(&r, &sy)?))
        }
        "merge" => {
            let (r, _) = validate_paths(root, system, live)?;
            build_stage(&r, s)
        }
        "repair" => action_repair(root, system, live),
        "status" => action_status(root, system, s, live),
        "verify" => {
            let (r, sy) = validate_paths(root, system, live)?;
            verify_check(&r, &sy)
        }
        "refresh" | "task-on" | "task-off" => Ok(format!(
            "ARC-INSTALLER: action '{}' is handled by the coordinator; this engine never touches explorer, scheduled tasks, or the host.",
            action
        )),
        other => bail!("ARC-INSTALLER: unknown action '{}'", other),
    }
}

// ---------------------------------------------------------------------------
// Focused tests. These exercise the read-only and drift-guard paths with
// hand-crafted truth files, so they depend on no other leaf implementation.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Sandbox {
        root: PathBuf,
        system: PathBuf,
    }

    impl Sandbox {
        fn new() -> Sandbox {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir().join(format!(
                "arc-installer-test-{}-{}-{}",
                std::process::id(),
                stamp(),
                n
            ));
            let root = base.join("root");
            let system = base.join("system");
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(&system).unwrap();
            Sandbox { root, system }
        }

        fn cleanup(&self) {
            let _ = fs::remove_dir_all(self.root.parent().unwrap());
        }
    }

    fn write_bytes(p: &Path, bytes: &[u8]) {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, bytes).unwrap();
    }

    fn seed() -> (Sandbox, crate::Settings) {
        let sb = Sandbox::new();
        let settings = crate::Settings {
            variant: "dark-grey".to_string(),
            blue: 0,
            dark: 0,
            glow: 0,
        };
        let mut orig_files = Vec::new();
        let mut inst_files = Vec::new();
        for name in crate::NAMES {
            // Real PE payloads: merge::merge parses RT_ICON/RT_GROUP_ICON and
            // refuses fake bytes. Reconstructed from the embedded diff-store
            // over this host's pinned stock bytes via payload::theme_pe.
            let stock = crate::payload::stock_bytes(name).unwrap();
            let original = crate::payload::theme_pe("dark-grey", name, &stock).unwrap();
            let merged = crate::payload::theme_pe("arc", name, &stock).unwrap();
            let oh = sha256_hex(&original);
            let mh = sha256_hex(&merged);
            let orel = format!("originals/{}", name);
            let srel = format!("stage/{}", name);
            write_bytes(&sb.root.join(&orel), &original);
            write_bytes(&sb.root.join(&srel), &merged);
            write_bytes(&sb.system.join(name), &merged);
            orig_files.push(OriginalEntry {
                name: name.to_string(),
                source: orel,
                sha256: oh.clone(),
                size: original.len() as u64,
            });
            inst_files.push(InstalledEntry {
                name: name.to_string(),
                stage: srel,
                original_sha256: oh.clone(),
                merged_sha256: mh.clone(),
                merged_size: merged.len() as u64,
            });
        }
        write_json(
            &sb.root.join(ORIG_MANIFEST),
            &OriginalManifest {
                engine: ENGINE.to_string(),
                version: VERSION,
                variant: settings.variant.clone(),
                generated: stamp(),
                files: orig_files.clone(),
            },
        )
        .unwrap();
        write_json(
            &sb.root.join(INSTALLED),
            &InstalledManifest {
                engine: ENGINE.to_string(),
                version: VERSION,
                variant: settings.variant.clone(),
                blue: settings.blue,
                dark: settings.dark,
                glow: settings.glow,
                files: inst_files.clone(),
            },
        )
        .unwrap();
        let state_files = inst_files
            .iter()
            .map(|f| StateEntry {
                name: f.name.clone(),
                live_sha256: f.merged_sha256.clone(),
            })
            .collect();
        write_json(
            &sb.root.join(STATE),
            &State {
                engine: ENGINE.to_string(),
                version: VERSION,
                mode: "installed".to_string(),
                variant: settings.variant.clone(),
                blue: settings.blue,
                dark: settings.dark,
                glow: settings.glow,
                files: state_files,
                error: String::new(),
            },
        )
        .unwrap();
        (sb, settings)
    }

    #[test]
    fn status_on_empty_sandbox_is_not_installed_not_a_failure() {
        let sb = Sandbox::new();
        let s = crate::Settings::default();
        let out = run("status", &s, &sb.root, &sb.system, false).unwrap();
        assert!(out.contains("NOT-INSTALLED"), "{}", out);
        assert!(!out.contains("FAIL"), "{}", out);
        assert!(!out.contains("Last action failed"), "{}", out);
        sb.cleanup();
    }

    #[test]
    fn status_does_not_hide_corrupt_truth_files() {
        let sb = Sandbox::new();
        fs::create_dir_all(sb.root.join(ORIGINALS)).unwrap();
        fs::write(sb.root.join(ORIG_MANIFEST), r#"{"files":[]}"#).unwrap();
        let s = crate::Settings::default();
        assert!(run("status", &s, &sb.root, &sb.system, false).is_err());
        sb.cleanup();
    }

    #[test]
    fn status_does_not_hide_corrupt_installed_manifest() {
        let sb = Sandbox::new();
        fs::write(sb.root.join(INSTALLED), r#"{"variant":"arc"}"#).unwrap();
        let s = crate::Settings::default();
        assert!(run("status", &s, &sb.root, &sb.system, false).is_err());
        sb.cleanup();
    }

    #[test]
    fn sha256_matches_known_digest() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(is_hex64(&sha256_hex(b"abc")));
    }

    #[test]
    fn path_confinement_rejects_traversal_and_live_paths() {
        let sb = Sandbox::new();
        let root = lex_normalize(&sb.root).unwrap();
        assert!(safe_child(&root, "originals/imageres.dll.mun").is_ok());
        assert!(safe_child(&root, "../escape.dll.mun").is_err());
        assert!(safe_child(&root, "C:\\Windows\\System32\\x").is_err());
        assert!(safe_child(&root, "\\\\server\\share\\x").is_err());
        assert!(validate_paths(&sb.root, &sb.system, false).is_ok());
        let (_, live_system) = crate::live_paths();
        assert!(validate_paths(&sb.root, &live_system, false).is_err());
        sb.cleanup();
    }

    #[test]
    fn allowlist_rejects_non_basename() {
        assert!(allowed_name(crate::NAMES[0]).is_ok());
        assert!(allowed_name("..\\System32\\kernel32.dll").is_err());
        assert!(allowed_name("evil.dll.mun").is_err());
    }

    #[test]
    fn legacy_truth_files_migrate_with_backups() {
        let sb = Sandbox::new();
        let h = sha256_hex(b"x");
        let files_state: Vec<String> = crate::NAMES
            .iter()
            .map(|n| {
                format!(
                    r#"{{"name":"{}","liveSha256":"{}","owner":"NT SERVICE\\TrustedInstaller"}}"#,
                    n,
                    h.to_uppercase()
                )
            })
            .collect();
        fs::write(
            sb.root.join(STATE),
            format!(
                r#"{{"mode":"installed","appliedAt":"2026-11-07T00:10:24Z","files":[{}]}}"#,
                files_state.join(",")
            ),
        )
        .unwrap();
        let files_inst: Vec<String> = crate::NAMES
            .iter()
            .map(|n| {
                format!(
                    r#"{{"name":"{}","stagePath":"stage\\{}","originalSha256":"{}","mergedSha256":"{}","mergedSize":123}}"#,
                    n, n, h, h
                )
            })
            .collect();
        fs::write(
            sb.root.join(INSTALLED),
            format!(
                r#"{{"theme":"Arc Dark Grey","variantId":"dark-grey","files":[{}]}}"#,
                files_inst.join(",")
            ),
        )
        .unwrap();
        fs::create_dir_all(sb.root.join(ORIGINALS)).unwrap();
        let files_orig: Vec<String> = crate::NAMES
            .iter()
            .map(|n| {
                format!(
                    r#"{{"name":"{}","originalPath":"originals\\{}","originalSha256":"{}","originalSize":456}}"#,
                    n, n, h
                )
            })
            .collect();
        fs::write(
            sb.root.join(ORIG_MANIFEST),
            format!(
                r#"{{"generated":"2026-10-11T07:02:19Z","files":[{}]}}"#,
                files_orig.join(",")
            ),
        )
        .unwrap();

        // Predecessor installed-manifest.json carries a UTF-8 BOM.
        let inst_bom = format!(
            "\u{feff}{}",
            fs::read_to_string(sb.root.join(INSTALLED)).unwrap()
        );
        fs::write(sb.root.join(INSTALLED), inst_bom).unwrap();

        let note = migrate_legacy(&sb.root).unwrap();
        assert!(note.contains("state.json"), "{}", note);
        let st = load_state(&sb.root).unwrap().expect("state");
        assert_eq!(st.variant, "dark-grey");
        assert_eq!(st.files.len(), 3);
        assert_eq!(st.files[0].live_sha256, h, "legacy hashes normalized to lowercase");
        let inst = load_installed(&sb.root).unwrap();
        assert_eq!(inst.variant, "dark-grey");
        assert_eq!(inst.files[0].stage, format!("stage/{}", crate::NAMES[0]));
        let orig = load_orig(&sb.root).unwrap();
        assert_eq!(orig.files.len(), 3);
        assert_eq!(
            orig.files[0].source,
            format!("originals/{}", crate::NAMES[0])
        );
        let bak = fs::read_to_string(sb.root.join("state.legacy-backup.json")).unwrap();
        assert!(bak.contains("appliedAt"), "{}", bak);
        let before = fs::read_to_string(sb.root.join(STATE)).unwrap();
        assert!(before.contains("\"engine\""), "{}", before);
        let note2 = migrate_legacy(&sb.root).unwrap();
        assert!(note2.is_empty(), "{}", note2);
        assert_eq!(fs::read_to_string(sb.root.join(STATE)).unwrap(), before);
        sb.cleanup();
    }

    #[test]
    fn legacy_install_completes_in_sandbox() {
        let (sb, settings) = seed();
        let readj = |p: &Path| -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
        };
        let st = readj(&sb.root.join(STATE));
        let legacy_state = serde_json::json!({
            "mode": st["mode"],
            "appliedAt": "2026-11-07T00:10:24Z",
            "files": st["files"].as_array().unwrap().iter().map(|f| serde_json::json!({
                "name": f["name"], "liveSha256": f["liveSha256"], "owner": "NT SERVICE\\TrustedInstaller"
            })).collect::<Vec<_>>(),
        });
        fs::write(sb.root.join(STATE), legacy_state.to_string()).unwrap();
        let inst = readj(&sb.root.join(INSTALLED));
        let legacy_inst = serde_json::json!({
            "theme": "Arc Dark Grey",
            "variantId": inst["variant"],
            "files": inst["files"].as_array().unwrap().iter().map(|f| serde_json::json!({
                "name": f["name"],
                "stagePath": f["stage"].as_str().unwrap().replace('/', "\\"),
                "originalSha256": f["originalSha256"],
                "mergedSha256": f["mergedSha256"],
                "mergedSize": f["mergedSize"],
            })).collect::<Vec<_>>(),
        });
        fs::write(sb.root.join(INSTALLED), legacy_inst.to_string()).unwrap();
        let orig = readj(&sb.root.join(ORIG_MANIFEST));
        let legacy_orig = serde_json::json!({
            "generated": orig["generated"],
            "files": orig["files"].as_array().unwrap().iter().map(|f| serde_json::json!({
                "name": f["name"],
                "originalPath": f["source"].as_str().unwrap().replace('/', "\\"),
                "originalSha256": f["sha256"],
                "originalSize": f["size"],
            })).collect::<Vec<_>>(),
        });
        fs::write(sb.root.join(ORIG_MANIFEST), legacy_orig.to_string()).unwrap();

        let out = run("install", &settings, &sb.root, &sb.system, false).unwrap();
        assert!(!out.contains("FAIL"), "{}", out);
        let after = load_state(&sb.root).unwrap().expect("state after install");
        assert_eq!(after.mode, "installed");
        assert_eq!(after.variant, "dark-grey");
        assert!(sb.root.join("state.legacy-backup.json").is_file());
        sb.cleanup();
    }

    #[test]
    fn legacy_state_fails_closed() {
        let sb = Sandbox::new();
        fs::write(sb.root.join(STATE), r#"{"mode":"installed"}"#).unwrap();
        assert!(load_state(&sb.root).is_err());
        fs::create_dir_all(sb.root.join(ORIGINALS)).unwrap();
        fs::write(sb.root.join(ORIG_MANIFEST), r#"{"files":[]}"#).unwrap();
        assert!(load_orig(&sb.root).is_err());
        sb.cleanup();
    }

    #[test]
    fn verify_passes_on_consistent_state() {
        let (sb, s) = seed();
        let out = run("verify", &s, &sb.root, &sb.system, false).unwrap();
        assert!(out.contains("PASS"), "{}", out);
        sb.cleanup();
    }

    #[test]
    fn drift_guard_fails_closed_and_status_reports_fail() {
        let (sb, s) = seed();
        write_bytes(&sb.system.join(crate::NAMES[0]), b"windows-update-payload");
        let err = run("verify", &s, &sb.root, &sb.system, false).unwrap_err();
        assert!(err.to_string().contains("MISMATCH"), "{}", err);
        assert!(run("status", &s, &sb.root, &sb.system, false).is_err());
        sb.cleanup();
    }

    #[test]
    fn repair_refuses_unknown_payload_without_touching_system() {
        let (sb, s) = seed();
        let target = sb.system.join(crate::NAMES[1]);
        write_bytes(&target, b"unknown-payload");
        let before = fs::read(&target).unwrap();
        let err = run("repair", &s, &sb.root, &sb.system, false).unwrap_err();
        assert!(err.to_string().contains("drift-unknown-payload"), "{}", err);
        assert_eq!(fs::read(&target).unwrap(), before);
        let st: State =
            serde_json::from_str(&fs::read_to_string(sb.root.join(STATE)).unwrap()).unwrap();
        assert_eq!(st.mode, "drifted");
        sb.cleanup();
    }

    #[test]
    fn coordinator_actions_are_no_ops_here() {
        let sb = Sandbox::new();
        let s = crate::Settings::default();
        for a in ["refresh", "task-on", "task-off"] {
            let out = run(a, &s, &sb.root, &sb.system, false).unwrap();
            assert!(out.contains("handled by the coordinator"), "{}", out);
        }
        sb.cleanup();
    }

    #[test]
    fn build_stage_persists_slider_values() {
        let (sb, mut s) = seed();
        s.blue = 17;
        s.dark = -23;
        s.glow = 62;
        build_stage(&sb.root, &s).unwrap();
        let inst = load_installed(&sb.root).unwrap();
        assert_eq!(inst.blue, 17);
        assert_eq!(inst.dark, -23);
        assert_eq!(inst.glow, 62);
        assert_eq!(recorded_settings(&sb.root).unwrap().glow, 62);
        for f in &inst.files {
            let p = safe_child(&sb.root, &f.stage).unwrap();
            assert_eq!(sha256_file(&p).unwrap(), f.merged_sha256);
        }
        sb.cleanup();
    }

    fn manifest_files() -> Vec<serde_json::Value> {
        crate::NAMES
            .iter()
            .map(|name| {
                serde_json::json!({
                    "name": name,
                    "stage": format!("stage/{name}"),
                    "originalSha256": "0".repeat(64),
                    "mergedSha256": "0".repeat(64),
                    "mergedSize": 1
                })
            })
            .collect()
    }

    #[test]
    fn legacy_state_and_manifest_default_glow() {
        let sb = Sandbox::new();
        fs::write(
            sb.root.join(STATE),
            r#"{"engine":"rust","version":1,"mode":"installed","variant":"arc","blue":5,"dark":-7,"files":[],"error":""}"#,
        )
        .unwrap();
        fs::write(
            sb.root.join(INSTALLED),
            serde_json::json!({
                "engine": "rust",
                "version": 1,
                "variant": "arc",
                "blue": 5,
                "dark": -7,
                "files": manifest_files()
            })
            .to_string(),
        )
        .unwrap();
        let got = recorded_settings(&sb.root).expect("legacy glow defaults");
        assert_eq!(got.glow, crate::DEFAULT_GLOW);
        assert_eq!((got.blue, got.dark), (5, -7));
        // Merge-only legacy manifest (no state.json) also defaults.
        let sb2 = Sandbox::new();
        fs::write(
            sb2.root.join(INSTALLED),
            serde_json::json!({
                "engine": "rust",
                "version": 1,
                "variant": "dark-grey",
                "blue": 1,
                "dark": 2,
                "files": manifest_files()
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(recorded_settings(&sb2.root).unwrap().glow, 35);
        sb.cleanup();
        sb2.cleanup();
    }

    #[test]
    fn recorded_settings_prefers_manifest_glow() {
        let sb = Sandbox::new();
        fs::write(
            sb.root.join(STATE),
            r#"{"engine":"rust","version":1,"mode":"installed","variant":"arc","blue":0,"dark":0,"glow":11,"files":[],"error":""}"#,
        )
        .unwrap();
        fs::write(
            sb.root.join(INSTALLED),
            serde_json::json!({
                "engine": "rust",
                "version": 1,
                "variant": "arc",
                "blue": 0,
                "dark": 0,
                "glow": 62,
                "files": manifest_files()
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(recorded_settings(&sb.root).unwrap().glow, 62);
        // State-only fallback when no manifest exists.
        let sb2 = Sandbox::new();
        fs::write(
            sb2.root.join(STATE),
            r#"{"engine":"rust","version":1,"mode":"installed","variant":"arc","blue":0,"dark":0,"glow":44,"files":[],"error":""}"#,
        )
        .unwrap();
        assert_eq!(recorded_settings(&sb2.root).unwrap().glow, 44);
        sb.cleanup();
        sb2.cleanup();
    }

    #[test]
    fn failed_rebuild_keeps_previous_manifest_and_stage() {
        let (sb, mut s) = seed();
        s.blue = 40;
        let old_manifest = fs::read(sb.root.join(INSTALLED)).unwrap();
        let old_inst: InstalledManifest = serde_json::from_slice(&old_manifest).unwrap();
        let old_stage: std::collections::BTreeMap<String, String> = old_inst
            .files
            .iter()
            .map(|f| {
                (
                    f.name.clone(),
                    sha256_file(&safe_child(&sb.root, &f.stage).unwrap()).unwrap(),
                )
            })
            .collect();
        write_bytes(
            &sb.root.join(ORIGINALS).join(crate::NAMES[0]),
            b"drifted-backup",
        );
        assert!(build_stage(&sb.root, &s).is_err());
        assert_eq!(fs::read(sb.root.join(INSTALLED)).unwrap(), old_manifest);
        for (name, hash) in old_stage {
            let p = safe_child(&sb.root, &format!("{}/{}", STAGE, name)).unwrap();
            assert_eq!(sha256_file(&p).unwrap(), hash);
        }
        sb.cleanup();
    }

    #[test]
    fn backup_once_replaces_poisoned_destination() {
        let src_content = r#"{"mode":"installed","files":[]}"#;
        // Empty destination is replaced with a fresh copy.
        {
            let sb = Sandbox::new();
            fs::write(sb.root.join(STATE), src_content).unwrap();
            fs::write(sb.root.join("state.legacy-backup.json"), "").unwrap();
            backup_once(&sb.root, STATE, "state.legacy-backup.json").unwrap();
            assert_eq!(
                fs::read_to_string(sb.root.join("state.legacy-backup.json")).unwrap(),
                src_content
            );
            sb.cleanup();
        }
        // Unparseable destination is replaced.
        {
            let sb = Sandbox::new();
            fs::write(sb.root.join(STATE), src_content).unwrap();
            fs::write(sb.root.join("state.legacy-backup.json"), "not-json{{{").unwrap();
            backup_once(&sb.root, STATE, "state.legacy-backup.json").unwrap();
            assert_eq!(
                fs::read_to_string(sb.root.join("state.legacy-backup.json")).unwrap(),
                src_content
            );
            sb.cleanup();
        }
        // Directory destination is replaced with a regular file copy.
        {
            let sb = Sandbox::new();
            fs::write(sb.root.join(STATE), src_content).unwrap();
            fs::create_dir_all(sb.root.join("state.legacy-backup.json")).unwrap();
            backup_once(&sb.root, STATE, "state.legacy-backup.json").unwrap();
            assert!(sb.root.join("state.legacy-backup.json").is_file());
            assert_eq!(
                fs::read_to_string(sb.root.join("state.legacy-backup.json")).unwrap(),
                src_content
            );
            sb.cleanup();
        }
        // A valid existing backup is kept (once semantics).
        {
            let sb = Sandbox::new();
            fs::write(sb.root.join(STATE), src_content).unwrap();
            fs::write(sb.root.join("state.legacy-backup.json"), r#"{"older":true}"#).unwrap();
            backup_once(&sb.root, STATE, "state.legacy-backup.json").unwrap();
            assert_eq!(
                fs::read_to_string(sb.root.join("state.legacy-backup.json")).unwrap(),
                r#"{"older":true}"#
            );
            sb.cleanup();
        }
        // Symlink destination is refused and its target stays untouched.
        #[cfg(windows)]
        {
            let sb = Sandbox::new();
            fs::write(sb.root.join(STATE), src_content).unwrap();
            let victim = sb.root.join("victim.txt");
            fs::write(&victim, "victim-bytes").unwrap();
            let dst = sb.root.join("state.legacy-backup.json");
            if std::os::windows::fs::symlink_file(&victim, &dst).is_ok() {
                assert!(backup_once(&sb.root, STATE, "state.legacy-backup.json").is_err());
                assert_eq!(fs::read_to_string(&victim).unwrap(), "victim-bytes");
            }
            sb.cleanup();
        }
    }

    #[test]
    fn legacy_installed_unknown_variant_fails_closed_no_writes() {
        let sb = Sandbox::new();
        let h = sha256_hex(b"x");
        let files_inst: Vec<String> = crate::NAMES
            .iter()
            .map(|n| {
                format!(
                    r#"{{"name":"{}","stagePath":"stage\\{}","originalSha256":"{}","mergedSha256":"{}","mergedSize":123}}"#,
                    n, n, h, h
                )
            })
            .collect();
        let inst_body = format!(
            r#"{{"variantId":"bogus-variant-xyz","files":[{}]}}"#,
            files_inst.join(",")
        );
        fs::write(sb.root.join(INSTALLED), &inst_body).unwrap();
        let files_state: Vec<String> = crate::NAMES
            .iter()
            .map(|n| format!(r#"{{"name":"{}","liveSha256":"{}"}}"#, n, h))
            .collect();
        let state_body = format!(
            r#"{{"mode":"installed","files":[{}]}}"#,
            files_state.join(",")
        );
        fs::write(sb.root.join(STATE), &state_body).unwrap();
        assert!(load_installed(&sb.root).is_err());
        assert!(migrate_legacy(&sb.root).is_err());
        assert_eq!(
            fs::read_to_string(sb.root.join(INSTALLED)).unwrap(),
            inst_body
        );
        assert_eq!(fs::read_to_string(sb.root.join(STATE)).unwrap(), state_body);
        assert!(!sb.root.join("installed-manifest.legacy-backup.json").exists());
        assert!(!sb.root.join("state.legacy-backup.json").exists());
        sb.cleanup();
    }

    #[test]
    fn legacy_version_key_fails_closed() {
        let h = sha256_hex(b"x");
        // state branch
        {
            let sb = Sandbox::new();
            let files: Vec<String> = crate::NAMES
                .iter()
                .map(|n| format!(r#"{{"name":"{}","liveSha256":"{}"}}"#, n, h))
                .collect();
            let body = format!(
                r#"{{"version":1,"mode":"installed","files":[{}]}}"#,
                files.join(",")
            );
            fs::write(sb.root.join(STATE), &body).unwrap();
            assert!(load_state(&sb.root).is_err());
            assert!(migrate_legacy(&sb.root).is_err());
            assert_eq!(fs::read_to_string(sb.root.join(STATE)).unwrap(), body);
            assert!(!sb.root.join("state.legacy-backup.json").exists());
            sb.cleanup();
        }
        // installed branch
        {
            let sb = Sandbox::new();
            let files: Vec<String> = crate::NAMES
                .iter()
                .map(|n| {
                    format!(
                        r#"{{"name":"{}","stagePath":"stage\\{}","originalSha256":"{}","mergedSha256":"{}","mergedSize":123}}"#,
                        n, n, h, h
                    )
                })
                .collect();
            let body = format!(
                r#"{{"version":1,"variantId":"dark-grey","files":[{}]}}"#,
                files.join(",")
            );
            fs::write(sb.root.join(INSTALLED), &body).unwrap();
            assert!(load_installed(&sb.root).is_err());
            sb.cleanup();
        }
        // originals branch
        {
            let sb = Sandbox::new();
            fs::create_dir_all(sb.root.join(ORIGINALS)).unwrap();
            let files: Vec<String> = crate::NAMES
                .iter()
                .map(|n| {
                    format!(
                        r#"{{"name":"{}","originalPath":"originals\\{}","originalSha256":"{}","originalSize":456}}"#,
                        n, n, h
                    )
                })
                .collect();
            let body = format!(
                r#"{{"version":1,"generated":"2026-10-11T07:02:19Z","files":[{}]}}"#,
                files.join(",")
            );
            fs::write(sb.root.join(ORIG_MANIFEST), &body).unwrap();
            assert!(load_orig(&sb.root).is_err());
            sb.cleanup();
        }
    }

    #[test]
    fn legacy_entries_are_validated_before_migration() {
        let h = sha256_hex(b"x");
        // state: non-hex live hash rejected
        {
            let sb = Sandbox::new();
            let files: Vec<String> = crate::NAMES
                .iter()
                .map(|n| format!(r#"{{"name":"{}","liveSha256":"not-a-hash"}}"#, n))
                .collect();
            fs::write(
                sb.root.join(STATE),
                format!(r#"{{"mode":"installed","files":[{}]}}"#, files.join(",")),
            )
            .unwrap();
            assert!(load_state(&sb.root).is_err());
            assert!(migrate_legacy(&sb.root).is_err());
            sb.cleanup();
        }
        // originals: escaping source rejected
        {
            let sb = Sandbox::new();
            fs::create_dir_all(sb.root.join(ORIGINALS)).unwrap();
            let files: Vec<String> = crate::NAMES
                .iter()
                .map(|n| {
                    format!(
                        r#"{{"name":"{}","originalPath":"..\\escape\\{}","originalSha256":"{}","originalSize":456}}"#,
                        n, n, h
                    )
                })
                .collect();
            fs::write(
                sb.root.join(ORIG_MANIFEST),
                format!(r#"{{"generated":"t","files":[{}]}}"#, files.join(",")),
            )
            .unwrap();
            assert!(load_orig(&sb.root).is_err());
            sb.cleanup();
        }
        // installed: escaping stage rejected
        {
            let sb = Sandbox::new();
            let files: Vec<String> = crate::NAMES
                .iter()
                .map(|n| {
                    format!(
                        r#"{{"name":"{}","stagePath":"..\\escape\\{}","originalSha256":"{}","mergedSha256":"{}","mergedSize":1}}"#,
                        n, n, h, h
                    )
                })
                .collect();
            fs::write(
                sb.root.join(INSTALLED),
                format!(r#"{{"variantId":"dark-grey","files":[{}]}}"#, files.join(",")),
            )
            .unwrap();
            assert!(load_installed(&sb.root).is_err());
            sb.cleanup();
        }
    }

    #[test]
    fn load_state_directory_path_bails_not_none() {
        let sb = Sandbox::new();
        fs::create_dir_all(sb.root.join(STATE)).unwrap();
        assert!(load_state(&sb.root).is_err());
        sb.cleanup();
    }

    #[test]
    fn install_recaptures_changed_stock_and_completes() {
        let (sb, settings) = seed();
        // Simulate a Windows update replacing one stock file: the live
        // bytes become a different valid PE (another theme over the same
        // stock), so the hash matches neither recorded original nor merge.
        // imageres is the file whose themes actually differ; zipfldr's
        // overrides are identical across variants, so it cannot drift here.
        let name = "imageres.dll.mun";
        let stock = crate::payload::stock_bytes(name).unwrap();
        let updated_stock = crate::payload::theme_pe("arc-symbolic", name, &stock).unwrap();
        let updated_sha = sha256_hex(&updated_stock);
        let old_orig_sha = load_orig(&sb.root)
            .unwrap()
            .files
            .iter()
            .find(|f| f.name == name)
            .unwrap()
            .sha256
            .clone();
        assert_ne!(updated_sha, old_orig_sha);
        write_bytes(&sb.system.join(name), &updated_stock);

        let out = action_install(&sb.root, &sb.system, &settings, false).unwrap();
        assert!(out.contains("re-capture"), "{}", out);
        // The originals record adopted the new stock hash, and the previous
        // backup bytes survive under the preservation name.
        let orig = load_orig(&sb.root).unwrap();
        assert_eq!(
            orig.files.iter().find(|f| f.name == name).unwrap().sha256,
            updated_sha
        );
        let preserved = sb
            .root
            .join(ORIGINALS)
            .read_dir()
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{}.pre-recapture-", name))
            });
        assert!(preserved, "previous stock backup must be preserved");
        // And the install now verifies clean against the new record.
        assert!(verify_check(&sb.root, &sb.system).is_ok());
        sb.cleanup();
    }
}
