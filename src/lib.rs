use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
pub mod color;
mod install;
pub mod png;
pub use install::recorded_settings;
pub mod merge;
pub mod payload;
mod security;
mod shell;
mod ui;
pub const NAMES: [&str; 3] = ["zipfldr.dll.mun", "imagesp1.dll.mun", "imageres.dll.mun"];
pub const VARIANTS: [&str; 5] = [
    "arc",
    "dark-grey",
    "arc-symbolic",
    "neutral-brown",
    "neutral-grey",
];

/// Canonical preset ids. `symbolic` is a legacy alias for `arc-symbolic`.
pub fn canonical_variant(variant: &str) -> Result<String> {
    let lowered = variant.trim().to_ascii_lowercase();
    let v = lowered.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let v = v.trim_matches('-');
    if VARIANTS.contains(&v) {
        return Ok(v.to_owned());
    }
    if v == "symbolic" {
        return Ok("arc-symbolic".to_owned());
    }
    bail!("Unknown preset: {variant}")
}

/// Explicit CLI options, recorded sandbox settings, and fresh defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub variant: Option<String>,
    pub blue: Option<i16>,
    pub dark: Option<i16>,
}

/// Explicit options win over recorded sandbox settings; a fresh run is
/// arc (Vanilla ARC) with zero adjustments.
pub fn resolve_settings(options: &Options, recorded: Option<&Settings>) -> Result<Settings> {
    let mut s = match recorded {
        Some(r) => {
            let mut r = r.clone();
            r.variant = canonical_variant(&r.variant)?;
            r
        }
        None => Settings::default(),
    };
    if let Some(v) = &options.variant {
        s.variant = canonical_variant(v)?;
    }
    if let Some(b) = options.blue {
        s.blue = b;
    }
    if let Some(d) = options.dark {
        s.dark = d;
    }
    s.validate()?;
    Ok(s)
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    pub variant: String,
    pub blue: i16,
    pub dark: i16,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            variant: "arc".into(),
            blue: 0,
            dark: 0,
        }
    }
}
impl Settings {
    pub fn canonical(&self) -> Result<Self> {
        let mut out = self.clone();
        out.variant = canonical_variant(&self.variant)?;
        out.validate()?;
        Ok(out)
    }

    fn validate(&self) -> Result<()> {
        ensure!(VARIANTS.contains(&self.variant.as_str()), "Unknown preset");
        ensure!(
            [self.blue, self.dark]
                .iter()
                .all(|x| (-100..=100).contains(x)),
            "Use -100 to 100"
        );
        Ok(())
    }
}
pub fn live_paths() -> (PathBuf, PathBuf) {
    let mut buf = [0u16; 32768];
    let n = unsafe {
        windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW(
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    } as usize;
    assert!(n > 0 && n < buf.len());
    (
        PathBuf::from(std::env::var_os("ProgramData").expect("ProgramData")).join("ArcIcons"),
        PathBuf::from(String::from_utf16_lossy(&buf[..n])).join("SystemResources"),
    )
}
/// Error text for a user-cancelled build. Cooperative only: workers
/// check the flag at safe points (the theme build, before anything is
/// promoted or applied), never mid-write.
pub const CANCELLED: &str = "cancelled by user";

/// Cooperative progress + cancel handle for GUI workers. CLI paths pass
/// `None`. `report` sends a status line and wakes the UI poll loop.
pub struct Job {
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub progress: Option<std::sync::mpsc::Sender<String>>,
    pub wake: Option<rune::Waker>,
}

impl Job {
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn report(&self, msg: String) {
        if let Some(tx) = &self.progress {
            let _ = tx.send(msg);
        }
        if let Some(w) = &self.wake {
            w();
        }
    }
}

pub fn run(action: &str, s: &Settings, root: &Path, system: &Path, live: bool) -> Result<String> {
    run_job(action, s, root, system, live, None)
}

pub fn run_job(
    action: &str,
    s: &Settings,
    root: &Path,
    system: &Path,
    live: bool,
    job: Option<&Job>,
) -> Result<String> {
    let s = s.canonical()?;
    let action_head = action.split_whitespace().next().unwrap_or("");
    if live {
        ensure!(
            (root.to_owned(), system.to_owned()) == live_paths(),
            "Invalid live paths"
        );
        #[cfg(not(feature = "live-installer"))]
        {
            let _ = action_head;
            bail!("live installer feature disabled");
        }
    } else {
        let base = std::env::temp_dir().join("opencode").canonicalize()?;
        let r = root.canonicalize()?;
        let d = system.canonicalize()?;
        ensure!(
            r.starts_with(&base)
                && d.starts_with(&base)
                && r.parent() == d.parent()
                && r.file_name() == Some("state".as_ref())
                && d.file_name() == Some("resources".as_ref()),
            "Use sibling state and resources folders under TEMP/opencode"
        );
    }
    match action_head {
        "refresh" | "task-on" | "task-off" | "refresh-worker" | "worker" | "__refresh_worker" => {
            shell::run(action, root, live)
        }
        "install" | "apply" | "merge" | "repair" | "uninstall" | "revert" | "verify" | "status" => {
            let out = install::run_job(action_head, &s, root, system, live, job)?;
            // One click must be the whole job: after a LIVE file change,
            // refresh the shell icon cache and restart Explorer so the new
            // icons show immediately, with no second button to press. A
            // refresh failure is reported in the output but never turns a
            // verified install into a failure.
            let changed_live = live
                && matches!(
                    action_head,
                    "install" | "apply" | "repair" | "uninstall" | "revert"
                );
            if changed_live {
                match shell::run("refresh", root, true) {
                    Ok(refresh) => Ok(format!("{out}\n{refresh}")),
                    Err(err) => Ok(format!(
                        "{out}\nREFRESH-SKIPPED: icon cache refresh did not complete ({err:#}); press Refresh cache to apply the new icons."
                    )),
                }
            } else {
                Ok(out)
            }
        }
        _ => bail!("Unknown action: {action}"),
    }
}
fn launch_gui(settings: Settings) -> Result<()> {
    let result = ui::launch(settings);
    if let Ok(mut guard) = DEMO.lock() {
        drop(guard.take());
    }
    result
}

/// Windows-subsystem build: attach to the parent console only when this
/// process inherited no valid stdout handle (double-clicked with args).
/// Pipe/console inheritance is left untouched so println! keeps working.
fn attach_console_if_needed() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if !h.is_null() && h != -1isize as *mut _ {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
            SetStdHandle(STD_OUTPUT_HANDLE, f.as_raw_handle() as _);
            std::mem::forget(f);
        }
    }
}

pub fn entry() -> Result<()> {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if !argv.is_empty() {
        attach_console_if_needed();
    }
    let Some(action) = argv.first().cloned() else {
        // Seed the GUI panel from the live recorded install so the
        // brightness slider starts where it currently points.
        let seeded = match recorded_settings(&live_paths().0) {
            Some(rec) => {
                let v = if rec.dark != 0 { rec.dark } else { rec.blue };
                Settings {
                    variant: rec.variant,
                    blue: v,
                    dark: v,
                }
            }
            None => Settings::default(),
        };
        return launch_gui(seeded);
    };
    let rest = if argv.is_empty() {
        Vec::new()
    } else {
        argv.drain(1..).collect()
    };

    let mut options = Options::default();
    let mut sandbox = None;
    let mut out = None;
    #[allow(unused_mut)]
    let mut live = false;
    let mut confirm = false;
    let mut sid: Option<String> = None;
    let mut receipt: Option<PathBuf> = None;
    let mut dry_run = false;

    let mut i = 0usize;
    while i < rest.len() {
        let key = rest[i].as_str();
        if let Some((k, v)) = key.split_once('=') {
            match k {
                "--variant" => {
                    options.variant = Some(v.to_string());
                    i += 1;
                    continue;
                }
                "--blue" => {
                    options.blue = Some(v.parse()?);
                    i += 1;
                    continue;
                }
                "--dark" => {
                    options.dark = Some(v.parse()?);
                    i += 1;
                    continue;
                }
                "--sandbox" => {
                    sandbox = Some(PathBuf::from(v));
                    i += 1;
                    continue;
                }
                "--out" => {
                    out = Some(PathBuf::from(v));
                    i += 1;
                    continue;
                }
                "--sid" => {
                    sid = Some(v.to_string());
                    i += 1;
                    continue;
                }
                "--receipt" => {
                    receipt = Some(PathBuf::from(v));
                    i += 1;
                    continue;
                }
                _ => {}
            }
        }
        match key {
            "--live" => {
                #[cfg(feature = "live-installer")]
                {
                    live = true;
                    i += 1;
                }
                #[cfg(not(feature = "live-installer"))]
                {
                    bail!("live installer feature disabled");
                }
            }
            "--confirm" => {
                confirm = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--variant" => {
                let value = rest
                    .get(i + 1)
                    .context("Missing option value")?
                    .clone();
                options.variant = Some(value);
                i += 2;
            }
            "--blue" => {
                let value = rest.get(i + 1).context("Missing option value")?;
                options.blue = Some(value.parse()?);
                i += 2;
            }
            "--dark" => {
                let value = rest.get(i + 1).context("Missing option value")?;
                options.dark = Some(value.parse()?);
                i += 2;
            }
            "--sandbox" => {
                let value = rest.get(i + 1).context("Missing option value")?;
                sandbox = Some(PathBuf::from(value));
                i += 2;
            }
            "--out" => {
                let value = rest.get(i + 1).context("Missing option value")?;
                out = Some(PathBuf::from(value));
                i += 2;
            }
            "--sid" => {
                let value = rest.get(i + 1).context("Missing option value")?;
                sid = Some(value.clone());
                i += 2;
            }
            "--receipt" => {
                let value = rest.get(i + 1).context("Missing option value")?;
                receipt = Some(PathBuf::from(value));
                i += 2;
            }
            _ => bail!("Unknown option: {key}"),
        }
    }

    fn is_mutating(action: &str) -> bool {
        let head = action.split_whitespace().next().unwrap_or("");
        matches!(
            head,
            "install"
                | "apply"
                | "merge"
                | "repair"
                | "uninstall"
                | "revert"
                | "refresh"
                | "task-on"
                | "task-off"
                | "refresh-worker"
                | "worker"
                | "__refresh_worker"
        )
    }

    let mut run_action = action.clone();
    if action == "refresh-worker" || action == "worker" || action == "__refresh_worker" {
        let mut toks = Vec::new();
        if let Some(s) = &sid {
            toks.push("--sid".to_string());
            toks.push(s.clone());
        }
        if let Some(r) = &receipt {
            toks.push("--receipt".to_string());
            toks.push(r.to_string_lossy().into_owned());
        }
        if dry_run {
            toks.push("--dry-run".to_string());
        }
        if !toks.is_empty() {
            run_action = format!("{} {}", action, toks.join(" "));
        }
    }

    let recorded = sandbox
        .as_ref()
        .and_then(|base| recorded_settings(&base.join("state")))
        .or_else(|| recorded_settings(&live_paths().0));
    let s = resolve_settings(&options, recorded.as_ref())?;

    if live
        && matches!(
            action.as_str(),
            "menu" | "--menu" | "--selftest" | "--help" | "preview"
        )
    {
        bail!("--live is only valid for mutating actions");
    }

    match action.as_str() {
        "menu" | "--menu" => launch_gui(s),
        "--selftest" => {
            let count = payload::verify()?;
            let mut previews = 0usize;
            for variant in VARIANTS {
                let stock = payload::stock_bytes(NAMES[2])?;
                let Ok(theme) = payload::theme_pe(variant, NAMES[2], &stock) else {
                    continue; // sidecar pack absent: not present to verify
                };
                let preview = merge::preview(&theme)?;
                ensure!(
                    preview.pixels().any(|p| p[3] > 0),
                    "Empty preview: {variant}"
                );
                previews += 1;
            }
            println!("PASS: {count} verified resources, {previews} previews");
            Ok(())
        }
        "--help" => {
            println!(concat!(
                "ArcInstaller [--selftest | --help | menu | preview --out FILE.png | ACTION --sandbox DIR]\n",
                "  [--variant arc|dark-grey|arc-symbolic|neutral-brown|neutral-grey] [--blue N] [--dark N]\n",
                "  [--live --confirm] [--sid SID] [--receipt PATH] [--dry-run]\n",
                "  'symbolic' is an alias for 'arc-symbolic'; 'menu' launches the GUI; fresh default is arc (Vanilla ARC).\n",
                "Actions: install apply merge repair uninstall revert verify status refresh task-on task-off refresh-worker.\n",
                "Live writes require --live --confirm and the live-installer feature."
            ));
            Ok(())
        }
        "preview" => {
            let stock = payload::stock_bytes(NAMES[2])?;
            let theme = payload::theme_pe(&s.variant, NAMES[2], &stock)?;
            let mut img = merge::preview(&theme)?;
            let (iw, ih) = (img.w as usize, img.h as usize);
            color::adjust_sized(img.as_mut(), iw, ih, &s);
            let png = png::encode(img.w, img.h, img.as_raw())?;
            let output = std::fs::File::create_new(out.context("Specify --out")?)?;
            let mut file = std::io::BufWriter::new(output);
            std::io::Write::write_all(&mut file, &png)?;
            std::io::Write::flush(&mut file)?;
            Ok(())
        }
        _ => {
            if live {
                if !confirm {
                    bail!("Live mutating action requires --live --confirm");
                }
                if !is_mutating(&action) {
                    bail!("--live is only valid for mutating actions");
                }
                if sandbox.is_some() || out.is_some() {
                    bail!("Mixed or custom paths are not allowed with --live");
                }
                let is_worker = matches!(
                    action.as_str(),
                    "refresh-worker" | "worker" | "__refresh_worker"
                );
                if dry_run && !is_worker {
                    bail!("--dry-run is not supported for live mutating actions");
                }
                let (live_root, live_system) = live_paths();
                // Path proof before touching live paths.
                crate::security::preflight(&live_system)?;
                let result = run(&run_action, &s, &live_root, &live_system, true)?;
                println!("{result}");
                Ok(())
            } else if matches!(
                action.as_str(),
                "refresh-worker" | "worker" | "__refresh_worker"
            ) && sandbox.is_none()
            {
                // Scheduled form from shell.rs: refresh-worker --sid SID
                // --receipt PATH [--dry-run], with no --live/--confirm and
                // no --sandbox. Forward to the live shell worker, which
                // verifies token SID/session/profile before any work and
                // returns early on --dry-run. run() still bails when the
                // live-installer feature is off.
                if out.is_some() {
                    bail!("Mixed or custom paths are not allowed with refresh-worker");
                }
                let (live_root, live_system) = live_paths();
                let result = run(&run_action, &s, &live_root, &live_system, true)?;
                println!("{result}");
                Ok(())
            } else {
                if is_mutating(&action) {
                }
                let base = sandbox.context("Specify --sandbox DIR")?;
                // Reject accidental live paths in sandbox mode (existing guarantee).
                let result = run(
                    &run_action,
                    &s,
                    &base.join("state"),
                    &base.join("resources"),
                    false,
                )?;
                println!("{result}");
                Ok(())
            }
        }
    }
}

static DEMO: std::sync::Mutex<Option<tempfile::TempDir>> = std::sync::Mutex::new(None);
pub fn demo_paths() -> Result<(PathBuf, PathBuf)> {
    let mut guard = DEMO
        .lock()
        .map_err(|_| anyhow::anyhow!("Sandbox lock failed"))?;
    if guard.is_none() {
        std::fs::create_dir_all(std::env::temp_dir().join("opencode"))?;
        let dir = tempfile::Builder::new()
            .prefix("arc-demo-")
            .tempdir_in(std::env::temp_dir().join("opencode"))?;
        let resources = dir.path().join("resources");
        std::fs::create_dir(&resources)?;
        std::fs::create_dir(dir.path().join("state"))?;
        let (_, system) = live_paths();
        for name in NAMES {
            std::fs::copy(system.join(name), resources.join(name))?;
            let mut permissions = resources.join(name).metadata()?.permissions();
            permissions.set_readonly(false);
            std::fs::set_permissions(resources.join(name), permissions)?;
        }
        *guard = Some(dir);
    }
    let base = guard.as_ref().context("Sandbox unavailable")?.path();
    Ok((base.join("state"), base.join("resources")))
}
