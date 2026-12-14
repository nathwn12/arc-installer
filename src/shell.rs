//! Native Windows shell integration for ArcInstaller.
//!
//! Port of the shell-facing behaviour of `ARC-Icons.ps1`,
//! `bin/ArcIcons-UserRefresh.ps1`, `bin/Refresh-UserIconCache.ps1` and the
//! `scripts/*autorepair*` scripts. No legacy PowerShell script is ever invoked:
//! session/profile discovery uses WTS + `ProfileList` through raw FFI, cache
//! drops and explorer restarts use the filesystem and native utilities, and the
//! scheduled tasks are managed with `schtasks.exe`.
//!
//! `run` is the single entry point. With `live == false` it only builds a
//! deterministic plan string and never reads or writes the host, starts a
//! process, or registers a task. With `live == true` it performs the real
//! operation; live execution is never exercised by the unit tests.
//!
//! Worker transport: the one-shot Interactive task launches
//! `ArcInstaller.exe refresh-worker --sid <SID> --receipt <PATH> [--dry-run]`.
//! The coordinator's `main.rs` must forward those tokens to `run` (the whole
//! action string is accepted, or the `ARCICONS_REFRESH_SID` /
//! `ARCICONS_REFRESH_RECEIPT` / `ARCICONS_REFRESH_DRYRUN` environment variables
//! may be used instead). `main.rs` must also accept `repair --live --confirm`,
//! which is the command line registered by `task-on`.
//!
//! Limitations: session-to-profile matching uses the WTS user/domain name and
//! the profile directory leaf (no SID-to-account translation); `schtasks.exe`
//! cannot set the "Hidden" task flag or the exact battery settings of the
//! original Task Scheduler COM registration; explorer restart in a foreign
//! session is delegated to the Interactive worker and therefore needs that user
//! to be logged on. All live paths are Windows x64 only.

use anyhow::{anyhow, bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const TASK_NAME: &str = "ArcIcons-Repair";
const REFRESH_PREFIX: &str = "ArcIcons-Refresh-";
const ENV_SID: &str = "ARCICONS_REFRESH_SID";
const ENV_RECEIPT: &str = "ARCICONS_REFRESH_RECEIPT";
const ENV_DRYRUN: &str = "ARCICONS_REFRESH_DRYRUN";
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerSpec {
    pub sid: Option<String>,
    pub receipt: Option<PathBuf>,
    pub dry_run: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedAction {
    Refresh,
    TaskOn,
    TaskOff,
    Worker(WorkerSpec),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheKind {
    Icon,
    Thumb,
    Legacy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WinSession {
    id: u32,
    state: i32,
    user: String,
    domain: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Profile {
    sid: String,
    path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LoggedOnProfile {
    sid: String,
    account: String,
    path: PathBuf,
    session_id: u32,
    resolved: bool,
}

impl WorkerSpec {
    fn from_env() -> Self {
        Self {
            sid: std::env::var(ENV_SID).ok().filter(|s| !s.is_empty()),
            receipt: std::env::var(ENV_RECEIPT)
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            dry_run: std::env::var(ENV_DRYRUN)
                .ok()
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        }
    }
}

fn normalize_head(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('-', "_")
}

fn apply_worker_tokens(spec: &mut WorkerSpec, tokens: &[&str]) {
    let mut i = 0usize;
    while i < tokens.len() {
        let t = tokens[i];
        if t == "--dry-run" {
            spec.dry_run = true;
        } else if t == "--live" || t == "--confirm" {
            // handled by the CLI layer; accepted here for tolerance
        } else if let Some(v) = t.strip_prefix("--sid=") {
            spec.sid = Some(v.to_string());
        } else if t == "--sid" && i + 1 < tokens.len() {
            i += 1;
            spec.sid = Some(tokens[i].to_string());
        } else if let Some(v) = t.strip_prefix("--receipt=") {
            spec.receipt = Some(PathBuf::from(v));
        } else if t == "--receipt" && i + 1 < tokens.len() {
            i += 1;
            spec.receipt = Some(PathBuf::from(tokens[i]));
        }
        i += 1;
    }
}

fn parse_action(raw: &str) -> Result<ParsedAction> {
    let mut it = raw.split_whitespace();
    let head_raw = it.next().unwrap_or("");
    let rest: Vec<&str> = it.collect();
    match normalize_head(head_raw).as_str() {
        "refresh" => Ok(ParsedAction::Refresh),
        "task_on" | "taskon" => Ok(ParsedAction::TaskOn),
        "task_off" | "taskoff" => Ok(ParsedAction::TaskOff),
        "refresh_worker" | "worker" | "__refresh_worker" => {
            let mut spec = WorkerSpec::from_env();
            apply_worker_tokens(&mut spec, &rest);
            Ok(ParsedAction::Worker(spec))
        }
        _ => Err(anyhow!(
            "arc-installer shell: unsupported action '{}'",
            raw.trim()
        )),
    }
}

fn is_interactive_state(state: i32) -> bool {
    matches!(state, 0 | 1 | 4)
}

fn is_user_sid(sid: &str) -> bool {
    let up = sid.to_ascii_uppercase();
    (up.starts_with("S-1-5-21-") || up.starts_with("S-1-12-1-")) && up.len() > 9
}

fn is_special_account_sid(sid: &str) -> bool {
    let up = sid.to_ascii_uppercase();
    up.starts_with("S-1-5-18") || up.starts_with("S-1-5-19") || up.starts_with("S-1-5-20")
}

fn path_key(p: &Path) -> String {
    let mut s = p.to_string_lossy().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s.to_ascii_lowercase()
}

fn safe_join(base: &Path, leaf: &str) -> Option<PathBuf> {
    if leaf.is_empty() || Path::new(leaf).is_absolute() {
        return None;
    }
    if leaf.split(['\\', '/']).any(|c| c == "..") {
        return None;
    }
    Some(base.join(leaf))
}

fn profile_leaf(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn combine_profiles(
    sessions: &[WinSession],
    profiles: &[Profile],
    my_session: u32,
    my_sid: &str,
) -> Vec<LoggedOnProfile> {
    let mut out: Vec<LoggedOnProfile> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for s in sessions {
        if s.id == 0 || !is_interactive_state(s.state) || s.user.is_empty() {
            continue;
        }
        let account = if s.domain.is_empty() {
            s.user.clone()
        } else {
            format!("{}\\{}", s.domain, s.user)
        };
        let matched = profiles
            .iter()
            .find(|p| profile_leaf(&p.path).eq_ignore_ascii_case(&s.user));
        let entry = LoggedOnProfile {
            sid: String::new(),
            account: account.clone(),
            path: PathBuf::new(),
            session_id: s.id,
            resolved: false,
        };
        if let Some(p) = matched {
            if seen.iter().any(|x| x.eq_ignore_ascii_case(&p.sid)) {
                continue;
            }
            seen.push(p.sid.clone());
            let mut e = entry;
            e.sid = p.sid.clone();
            e.path = p.path.clone();
            e.resolved = true;
            out.push(e);
        } else {
            out.push(entry);
        }
    }
    if my_session != 0
        && !is_special_account_sid(my_sid)
        && !seen.iter().any(|x| x.eq_ignore_ascii_case(my_sid))
    {
        if let Some(p) = profiles.iter().find(|p| p.sid.eq_ignore_ascii_case(my_sid)) {
            out.push(LoggedOnProfile {
                sid: p.sid.clone(),
                account: my_sid.to_string(),
                path: p.path.clone(),
                session_id: my_session,
                resolved: true,
            });
        }
    }
    out.sort_by_key(|p| p.session_id);
    out
}

fn cache_file_match(name: &str, kind: CacheKind) -> bool {
    let lower = name.to_ascii_lowercase();
    match kind {
        CacheKind::Icon => lower.starts_with("iconcache") && lower.ends_with(".db"),
        CacheKind::Thumb => lower.starts_with("thumbcache") && lower.ends_with(".db"),
        CacheKind::Legacy => lower == "iconcache.db",
    }
}

fn native_exe_path(name: &str) -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    Path::new(&root).join("System32").join(name)
}

fn drop_caches(profile: &Path) -> Vec<String> {
    let mut deleted = Vec::new();
    let explorer = profile
        .join("AppData")
        .join("Local")
        .join("Microsoft")
        .join("Windows")
        .join("Explorer");
    let local = profile.join("AppData").join("Local");
    for (dir, kind) in [
        (explorer.clone(), CacheKind::Icon),
        (explorer, CacheKind::Thumb),
        (local, CacheKind::Legacy),
    ] {
        if !dir.is_dir() {
            continue;
        }
        if let Ok(rd) = fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !cache_file_match(&name, kind) {
                    continue;
                }
                let p = entry.path();
                if p.is_file() && fs::remove_file(&p).is_ok() {
                    deleted.push(name);
                }
            }
        }
    }
    let _ = Command::new(native_exe_path("ie4uinit.exe"))
        .arg("-show")
        .output();
    deleted
}

fn run_schtasks(args: &[&str]) -> Result<(i32, String)> {
    let out = Command::new(native_exe_path("schtasks.exe"))
        .args(args)
        .output()
        .context("spawn schtasks.exe")?;
    let mut text = out.stdout;
    text.extend_from_slice(&out.stderr);
    Ok((
        out.status.code().unwrap_or(1),
        String::from_utf8_lossy(&text).into_owned(),
    ))
}

fn installed_exe(root: &Path) -> Result<PathBuf> {
    let candidate = root.join("ArcInstaller.exe");
    if candidate.is_file() {
        return Ok(candidate);
    }
    std::env::current_exe().context("resolve installed ArcInstaller.exe")
}

fn task_target(root: &Path) -> Result<String> {
    let exe = installed_exe(root)?;
    Ok(format!(
        "\"{}\" repair --live --confirm",
        exe.to_string_lossy()
    ))
}

fn safe_data_root(root: &Path) -> Result<()> {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let lossy = canon.to_string_lossy().to_ascii_lowercase();
    if lossy.len() <= 3 && lossy.ends_with('\\') {
        bail!("refused drive-root data root: {}", root.display());
    }
    for var in ["SYSTEMROOT", "PROGRAMFILES", "PROGRAMFILES(X86)"] {
        if let Ok(g) = std::env::var(var) {
            if !g.is_empty() && path_key(&canon).starts_with(&path_key(Path::new(&g))) {
                bail!("refused data root inside system tree: {}", root.display());
            }
        }
    }
    Ok(())
}

fn stamp() -> String {
    let nanos = Instant::now().elapsed().as_nanos();
    let pid = std::process::id() as u64;
    format!("{:08x}", ((nanos as u64) ^ (pid << 32)) as u32)
}

fn refresh_plan() -> String {
    "SANDBOX refresh: no host touched; would enumerate WTS sessions + ProfileList, drop iconcache*/thumbcache* per logged-on profile and restart explorer (live requires --live).".to_string()
}

fn task_on_plan(root: &Path) -> String {
    format!(
        "SANDBOX task-on: no host touched; would register task '{}' ONSTART +2m as SYSTEM with target '<{}> repair --live --confirm'.",
        TASK_NAME,
        root.join("ArcInstaller.exe").to_string_lossy()
    )
}

fn task_off_plan() -> String {
    format!(
        "SANDBOX task-off: no host touched; would delete task '{}' via schtasks.exe.",
        TASK_NAME
    )
}

fn worker_plan(spec: &WorkerSpec) -> String {
    format!(
        "SANDBOX refresh-worker: no host touched; would verify token SID against {:?} and receipt {:?}, drop caches and restart explorer (live requires --live).",
        spec.sid.as_deref().unwrap_or("<unset>"),
        spec.receipt
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "<unset>".to_string())
    )
}

/// Native port entry point. `live == false` is a sandbox plan (no host I/O).
pub fn run(action: &str, root: &Path, live: bool) -> Result<String> {
    match parse_action(action)? {
        ParsedAction::Refresh => {
            if live {
                refresh_all_live(root)
            } else {
                Ok(refresh_plan())
            }
        }
        ParsedAction::TaskOn => {
            if live {
                task_on_live(root)
            } else {
                Ok(task_on_plan(root))
            }
        }
        ParsedAction::TaskOff => {
            if live {
                task_off_live()
            } else {
                Ok(task_off_plan())
            }
        }
        ParsedAction::Worker(spec) => {
            if live {
                refresh_worker_live(root, &spec)
            } else {
                Ok(worker_plan(&spec))
            }
        }
    }
}

#[cfg(not(windows))]
fn refresh_all_live(_root: &Path) -> Result<String> {
    bail!("arc-installer shell: live refresh requires Windows x64")
}
#[cfg(not(windows))]
fn task_on_live(_root: &Path) -> Result<String> {
    bail!("arc-installer shell: live task-on requires Windows x64")
}
#[cfg(not(windows))]
fn task_off_live() -> Result<String> {
    bail!("arc-installer shell: live task-off requires Windows x64")
}
#[cfg(not(windows))]
fn refresh_worker_live(_root: &Path, _spec: &WorkerSpec) -> Result<String> {
    bail!("arc-installer shell: live refresh-worker requires Windows x64")
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::core::{PCWSTR, PWSTR};
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        ProcessIdToSessionId, WTSDomainName, WTSEnumerateSessionsW, WTSFreeMemory,
        WTSQuerySessionInformationW, WTSUserName, WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, TerminateProcess,
        PROCESS_TERMINATE,
    };

    fn wstr(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn pwstr_to_string(p: PWSTR) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0usize;
        while *p.add(n) != 0 && n < 65536 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, n))
    }

    unsafe fn query_wts_string(session: u32, class: i32) -> String {
        let mut buf: PWSTR = std::ptr::null_mut();
        let mut bytes: u32 = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            session,
            class,
            &mut buf,
            &mut bytes,
        ) == 0
            || buf.is_null()
        {
            return String::new();
        }
        let s = pwstr_to_string(buf);
        WTSFreeMemory(buf as *mut c_void);
        s
    }

    pub(crate) fn enumerate_sessions() -> Result<Vec<WinSession>> {
        unsafe {
            let mut pp: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
            let mut count: u32 = 0;
            if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut pp, &mut count) == 0
                || pp.is_null()
            {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            for i in 0..count as usize {
                let si = &*pp.add(i);
                out.push(WinSession {
                    id: si.SessionId,
                    state: si.State,
                    user: query_wts_string(si.SessionId, WTSUserName),
                    domain: query_wts_string(si.SessionId, WTSDomainName),
                });
            }
            WTSFreeMemory(pp as *mut c_void);
            Ok(out)
        }
    }

    pub(crate) unsafe fn query_reg_sz(full_key: &str, value: &str) -> String {
        let k = wstr(full_key);
        let mut h: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            k.as_ptr() as PCWSTR,
            0,
            KEY_READ,
            &mut h,
        ) != 0
        {
            return String::new();
        }
        let v = wstr(value);
        let mut ty: u32 = 0;
        let mut size: u32 = 0;
        if RegQueryValueExW(
            h,
            v.as_ptr() as PCWSTR,
            std::ptr::null(),
            &mut ty,
            std::ptr::null_mut(),
            &mut size,
        ) != 0
        {
            RegCloseKey(h);
            return String::new();
        }
        let mut buf = vec![0u8; size as usize + 2];
        if RegQueryValueExW(
            h,
            v.as_ptr() as PCWSTR,
            std::ptr::null(),
            &mut ty,
            buf.as_mut_ptr(),
            &mut size,
        ) != 0
        {
            RegCloseKey(h);
            return String::new();
        }
        RegCloseKey(h);
        let words: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = words.iter().position(|&x| x == 0).unwrap_or(words.len());
        String::from_utf16_lossy(&words[..end])
    }

    pub(crate) fn profile_list() -> Result<Vec<Profile>> {
        unsafe {
            const BASE: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList";
            let k = wstr(BASE);
            let mut h: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                k.as_ptr() as PCWSTR,
                0,
                KEY_READ,
                &mut h,
            ) != 0
            {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            let mut idx: u32 = 0;
            loop {
                let mut name = [0u16; 256];
                let mut nlen = name.len() as u32;
                let rc = RegEnumKeyExW(
                    h,
                    idx,
                    name.as_mut_ptr(),
                    &mut nlen,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                if rc != 0 || nlen as usize >= name.len() {
                    break;
                }
                idx += 1;
                let sid = String::from_utf16_lossy(&name[..nlen as usize]);
                if !is_user_sid(&sid) {
                    continue;
                }
                let full = format!("{}\\{}", BASE, sid);
                let path = query_reg_sz(&full, "ProfileImagePath");
                if path.is_empty() {
                    continue;
                }
                let pb = PathBuf::from(&path);
                if pb.to_string_lossy().contains("..") {
                    continue;
                }
                out.push(Profile { sid, path: pb });
            }
            RegCloseKey(h);
            Ok(out)
        }
    }

    pub(crate) fn profile_path_by_sid(sid: &str) -> String {
        if !is_user_sid(sid) {
            return String::new();
        }
        unsafe {
            let full = format!(
                "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList\\{}",
                sid
            );
            query_reg_sz(&full, "ProfileImagePath")
        }
    }

    pub(crate) fn current_session() -> Result<u32> {
        unsafe {
            let mut s: u32 = 0;
            if ProcessIdToSessionId(GetCurrentProcessId(), &mut s) == 0 {
                return Ok(0);
            }
            Ok(s)
        }
    }

    pub(crate) fn current_user_sid() -> Result<String> {
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                bail!("cannot open current process token");
            }
            let mut needed: u32 = 0;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
            if needed == 0 {
                CloseHandle(token);
                bail!("cannot size token user information");
            }
            let mut buf = vec![0u8; needed as usize];
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            );
            CloseHandle(token);
            if ok == 0 {
                bail!("cannot read token user information");
            }
            let tu = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut ps: PWSTR = std::ptr::null_mut();
            if ConvertSidToStringSidW(tu.User.Sid, &mut ps) == 0 || ps.is_null() {
                bail!("cannot convert token SID to string");
            }
            let s = pwstr_to_string(ps);
            LocalFree(ps as HLOCAL);
            Ok(s)
        }
    }

    pub(crate) fn explorer_pids(session: u32) -> Vec<u32> {
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return Vec::new();
            }
            let mut pe = PROCESSENTRY32W::default();
            pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut pids = Vec::new();
            if Process32FirstW(snap, &mut pe) != 0 {
                loop {
                    let end = pe.szExeFile.iter().position(|&x| x == 0).unwrap_or(260);
                    let name = String::from_utf16_lossy(&pe.szExeFile[..end]);
                    if name.eq_ignore_ascii_case("explorer.exe") {
                        let mut ps: u32 = 0;
                        if ProcessIdToSessionId(pe.th32ProcessID, &mut ps) != 0 && ps == session {
                            pids.push(pe.th32ProcessID);
                        }
                    }
                    if Process32NextW(snap, &mut pe) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
            pids.sort_unstable();
            pids.dedup();
            pids
        }
    }

    pub(crate) fn stop_explorer(session: u32) -> Vec<u32> {
        unsafe {
            let mut stopped = Vec::new();
            for pid in explorer_pids(session) {
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if h.is_null() || h == INVALID_HANDLE_VALUE {
                    continue;
                }
                if TerminateProcess(h, 0) != 0 {
                    stopped.push(pid);
                }
                CloseHandle(h);
            }
            stopped
        }
    }

    pub(crate) fn start_explorer(session: u32) -> Result<(bool, Vec<u32>, String)> {
        let me = current_session()?;
        if session != me {
            return Ok((
                false,
                Vec::new(),
                format!(
                    "cannot start explorer in session {} from session {}",
                    session, me
                ),
            ));
        }
        for _ in 0..2u32 {
            if !explorer_pids(session).is_empty() {
                break;
            }
            let _ = Command::new("explorer.exe").spawn();
            let deadline = Instant::now() + Duration::from_secs(20);
            while explorer_pids(session).is_empty() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        let pids = explorer_pids(session);
        let note = if pids.is_empty() {
            format!(
                "explorer.exe NOT running in session {} after 2 x 20s",
                session
            )
        } else {
            format!(
                "explorer running in session {} pid(s)={}",
                session,
                pids.iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        Ok((!pids.is_empty(), pids, note))
    }
}

#[cfg(windows)]
use win::{
    current_session, current_user_sid, enumerate_sessions, explorer_pids, profile_list,
    profile_path_by_sid, start_explorer, stop_explorer,
};

#[cfg(windows)]
fn write_receipt(path: &Path, value: serde_json::Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_string_pretty(&value)?)?;
    Ok(())
}

#[cfg(windows)]
fn refuse_worker(
    receipt: &Path,
    rec: &mut serde_json::Value,
    reason: String,
    code: i32,
) -> Result<String> {
    rec["reason"] = serde_json::json!(reason.clone());
    let _ = write_receipt(receipt, rec.clone());
    bail!("refresh-worker: {} (exit {})", reason, code)
}

#[cfg(windows)]
fn schedule_worker(root: &Path, profile: &LoggedOnProfile) -> Result<(bool, String)> {
    let sid = profile.sid.trim();
    if sid.is_empty() {
        return Ok((
            false,
            format!(
                "{} (session {}): no profile row",
                profile.account, profile.session_id
            ),
        ));
    }
    let tag = sid
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect::<String>();
    let s = stamp();
    let task = format!("{}{}", REFRESH_PREFIX, s);
    let receipt = root
        .join("logs")
        .join("refresh")
        .join(format!("refresh-{}-{}.json", tag, s));
    let exe = installed_exe(root)?;
    let target = format!(
        "\"{}\" refresh-worker --sid {} --receipt \"{}\"",
        exe.to_string_lossy(),
        sid,
        receipt.to_string_lossy()
    );
    let user = if profile.account.is_empty() {
        sid.to_string()
    } else {
        profile.account.clone()
    };
    let create_args = [
        "/Create", "/TN", &task, "/TR", &target, "/SC", "ONCE", "/ST", "00:00", "/RU", &user,
        "/IT", "/RL", "LIMITED", "/F",
    ];
    let (code, out) = run_schtasks(&create_args)?;
    if code != 0 {
        return Ok((
            false,
            format!(
                "scheduled-task registration failed (exit {}): {}",
                code,
                out.trim()
            ),
        ));
    }
    let result = (|| -> Result<(bool, String)> {
        let (rc, out) = run_schtasks(&["/Run", "/TN", &task])?;
        if rc != 0 {
            return Ok((
                false,
                format!("scheduled-task run failed (exit {}): {}", rc, out.trim()),
            ));
        }
        let deadline = Instant::now() + RECEIPT_TIMEOUT;
        let mut receipt_value: Option<serde_json::Value> = None;
        while Instant::now() < deadline {
            if let Ok(bytes) = fs::read(&receipt) {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                    receipt_value = Some(v);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(350));
        }
        let rv = match receipt_value {
            Some(v) => v,
            None => {
                return Ok((
                    false,
                    format!(
                        "no receipt within {:?} for {}",
                        RECEIPT_TIMEOUT, profile.account
                    ),
                ))
            }
        };
        if rv.get("ok").and_then(|x| x.as_bool()) != Some(true) {
            let reason = rv
                .get("reason")
                .and_then(|x| x.as_str())
                .unwrap_or("worker refused");
            return Ok((false, format!("worker refused: {}", reason)));
        }
        let r_sid = rv.get("sid").and_then(|x| x.as_str()).unwrap_or("");
        let r_session = rv.get("sessionId").and_then(|x| x.as_i64()).unwrap_or(-1);
        if !r_sid.eq_ignore_ascii_case(sid) || r_session != profile.session_id as i64 {
            return Ok((
                false,
                format!(
                    "receipt mismatch: sid={} session={}, expected sid={} session={}",
                    r_sid, r_session, sid, profile.session_id
                ),
            ));
        }
        let pids = explorer_pids(profile.session_id);
        if pids.is_empty() {
            return Ok((
                false,
                format!(
                    "worker receipt ok but no explorer in session {}",
                    profile.session_id
                ),
            ));
        }
        let count = rv
            .get("deleted")
            .and_then(|x| x.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        Ok((
            true,
            format!(
                "scheduled-task; session {}; explorer pid(s)={}; cache files={}",
                profile.session_id,
                pids.iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                count
            ),
        ))
    })();
    let _ = run_schtasks(&["/Delete", "/TN", &task, "/F"]);
    result
}

#[cfg(windows)]
fn refresh_all_live(root: &Path) -> Result<String> {
    let my_session = current_session()?;
    let my_sid = current_user_sid().unwrap_or_default();
    let sessions = enumerate_sessions()?;
    let profiles = profile_list()?;
    let logged = combine_profiles(&sessions, &profiles, my_session, &my_sid);
    if logged.is_empty() {
        return Ok(
            "ARC-ICONS-REFRESH: no logged-on interactive profile found (nothing to refresh)."
                .to_string(),
        );
    }
    let mut rows = Vec::new();
    let mut failures = Vec::new();
    let mut parts = Vec::new();
    for p in &logged {
        if !p.resolved {
            let note = format!("no profile row (session {})", p.session_id);
            rows.push(format!(
                "session {} {} [unresolved] FAIL {}",
                p.session_id, p.account, note
            ));
            failures.push(format!(
                "{} (session {}): no profile row",
                p.account, p.session_id
            ));
            continue;
        }
        if p.session_id == my_session && p.sid.eq_ignore_ascii_case(&my_sid) && my_session != 0 {
            let deleted = drop_caches(&p.path);
            let stopped = stop_explorer(my_session);
            if !stopped.is_empty() {
                std::thread::sleep(Duration::from_millis(1500));
            }
            let (running, _pids, note) = start_explorer(my_session)?;
            if running {
                rows.push(format!(
                    "session {} {} [in-process] ok {}",
                    p.session_id, p.account, note
                ));
                parts.push(format!(
                    "session {} {} [in-process; {} cache files]",
                    p.session_id,
                    p.account,
                    deleted.len()
                ));
            } else {
                rows.push(format!(
                    "session {} {} [in-process] FAIL {}",
                    p.session_id, p.account, note
                ));
                failures.push(format!(
                    "{} (session {}): {}",
                    p.account, p.session_id, note
                ));
            }
        } else {
            let (ok, note) = schedule_worker(root, p)?;
            if ok {
                rows.push(format!(
                    "session {} {} [scheduled-task] ok {}",
                    p.session_id, p.account, note
                ));
                parts.push(format!("session {} {} [{}]", p.session_id, p.account, note));
            } else {
                rows.push(format!(
                    "session {} {} [scheduled-task] FAIL {}",
                    p.session_id, p.account, note
                ));
                failures.push(format!(
                    "{} (session {}): {}",
                    p.account, p.session_id, note
                ));
            }
        }
    }
    let head = format!(
        "ARC-ICONS-REFRESH: multi-user refresh: {} profile(s)",
        logged.len()
    );
    let mut report = format!("{}; {}", head, parts.join("; "));
    report.push_str("\n  profiles:\n    ");
    report.push_str(&rows.join("\n    "));
    if !failures.is_empty() {
        bail!("{}; FAILED: {}", head, failures.join("; "));
    }
    Ok(report)
}

#[cfg(windows)]
fn task_on_live(root: &Path) -> Result<String> {
    safe_data_root(root)?;
    let target = task_target(root)?;
    let (code, out) = run_schtasks(&[
        "/Create",
        "/TN",
        TASK_NAME,
        "/TR",
        &target,
        "/SC",
        "ONSTART",
        "/DELAY",
        "0002:00",
        "/RU",
        "NT AUTHORITY\\SYSTEM",
        "/RL",
        "HIGHEST",
        "/F",
    ])?;
    if code != 0 {
        bail!(
            "ARC-ICONS-TASK: FAILED registering '{}' (exit {}): {}",
            TASK_NAME,
            code,
            out.trim()
        );
    }
    let (qcode, qout) = run_schtasks(&["/Query", "/TN", TASK_NAME, "/V", "/FO", "LIST"])?;
    if qcode != 0 {
        bail!(
            "ARC-ICONS-TASK: FAILED verifying '{}' after registration: {}",
            TASK_NAME,
            qout.trim()
        );
    }
    Ok(format!(
        "ARC-ICONS-TASK: enabled '{}' (ONSTART +2m, SYSTEM/HIGHEST); target: {}",
        TASK_NAME, target
    ))
}

#[cfg(windows)]
fn task_off_live() -> Result<String> {
    let (code, out) = run_schtasks(&["/Delete", "/TN", TASK_NAME, "/F"])?;
    if code != 0 && !out.to_ascii_lowercase().contains("not found") {
        bail!(
            "ARC-ICONS-TASK: FAILED deleting '{}' (exit {}): {}",
            TASK_NAME,
            code,
            out.trim()
        );
    }
    let (qcode, _) = run_schtasks(&["/Query", "/TN", TASK_NAME])?;
    if qcode == 0 {
        bail!(
            "ARC-ICONS-TASK: FAILED '{}' still registered after removal",
            TASK_NAME
        );
    }
    Ok(format!(
        "ARC-ICONS-TASK: disabled '{}'; confirmed absent.",
        TASK_NAME
    ))
}

#[cfg(windows)]
fn refresh_worker_live(root: &Path, spec: &WorkerSpec) -> Result<String> {
    let sid = spec
        .sid
        .as_deref()
        .ok_or_else(|| anyhow!("refresh-worker: missing --sid"))?;
    let receipt = spec
        .receipt
        .as_ref()
        .ok_or_else(|| anyhow!("refresh-worker: missing --receipt"))?;
    let _ = root;
    let my_sid = current_user_sid()?;
    let my_session = current_session()?;
    let profile_path = profile_path_by_sid(sid);
    let userprofile = std::env::var("USERPROFILE").unwrap_or_default();
    let mut rec = serde_json::json!({
        "sid": my_sid,
        "requestedSid": sid,
        "sessionId": my_session,
        "account": std::env::var("USERNAME").unwrap_or_default(),
        "profilePath": profile_path,
        "dryRun": spec.dry_run,
        "deleted": [],
        "ok": false,
        "reason": ""
    });
    if !my_sid.eq_ignore_ascii_case(sid) {
        return refuse_worker(
            receipt,
            &mut rec,
            format!(
                "token SID {} != requested {}; refusing to touch another profile",
                my_sid, sid
            ),
            2,
        );
    }
    if my_session == 0 {
        return refuse_worker(
            receipt,
            &mut rec,
            "session 0: cannot restart an interactive shell from a service session".to_string(),
            3,
        );
    }
    if profile_path.is_empty() {
        return refuse_worker(
            receipt,
            &mut rec,
            format!("no ProfileList ProfileImagePath for {}", sid),
            5,
        );
    }
    if userprofile.is_empty()
        || path_key(Path::new(&userprofile)) != path_key(Path::new(&profile_path))
    {
        return refuse_worker(
            receipt,
            &mut rec,
            format!(
                "USERPROFILE {} != requested profile {}; refusing (wrong token)",
                userprofile, profile_path
            ),
            2,
        );
    }
    if spec.dry_run {
        rec["ok"] = serde_json::json!(true);
        rec["reason"] = serde_json::json!("dry-run");
        write_receipt(receipt, rec)?;
        return Ok(format!(
            "refresh-worker: dry-run ok in session {} as {}",
            my_session, sid
        ));
    }
    let deleted = drop_caches(Path::new(&profile_path));
    let (running, pids, note) = start_explorer(my_session)?;
    rec["deleted"] = serde_json::json!(deleted);
    rec["explorerPids"] = serde_json::json!(pids);
    if !running {
        rec["reason"] = serde_json::json!("explorer did NOT come back in this session");
        write_receipt(receipt, rec)?;
        bail!(
            "refresh-worker: explorer did NOT come back in session {}",
            my_session
        );
    }
    rec["ok"] = serde_json::json!(true);
    rec["reason"] = serde_json::json!("explorer running after cache drop");
    write_receipt(receipt, rec)?;
    Ok(format!(
        "refresh-worker: ok in session {}; {}",
        my_session, note
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn parse_actions() {
        assert_eq!(parse_action("refresh").unwrap(), ParsedAction::Refresh);
        assert_eq!(parse_action("REFRESH").unwrap(), ParsedAction::Refresh);
        assert_eq!(parse_action("task-on").unwrap(), ParsedAction::TaskOn);
        assert_eq!(parse_action(" task_off ").unwrap(), ParsedAction::TaskOff);
        assert!(parse_action("install").is_err());
    }

    #[test]
    fn parse_worker_tokens() {
        let parsed = parse_action(
            "refresh-worker --sid S-1-5-21-1-2-3 --receipt C:\\logs\\r.json --dry-run",
        )
        .unwrap();
        match parsed {
            ParsedAction::Worker(spec) => {
                assert_eq!(spec.sid.as_deref(), Some("S-1-5-21-1-2-3"));
                assert_eq!(spec.receipt, Some(p("C:\\logs\\r.json")));
                assert!(spec.dry_run);
            }
            _ => panic!("expected worker"),
        }
        let parsed = parse_action("worker --sid=S-1-12-1-9 --receipt=D:\\r.json").unwrap();
        match parsed {
            ParsedAction::Worker(spec) => {
                assert_eq!(spec.sid.as_deref(), Some("S-1-12-1-9"));
                assert!(!spec.dry_run);
            }
            _ => panic!("expected worker"),
        }
    }

    #[test]
    fn state_and_sid_helpers() {
        assert!(is_interactive_state(0));
        assert!(is_interactive_state(1));
        assert!(is_interactive_state(4));
        assert!(!is_interactive_state(6));
        assert!(!is_interactive_state(8));
        assert!(is_user_sid("S-1-5-21-100-200-300-1000"));
        assert!(is_user_sid("S-1-12-1-1234567890"));
        assert!(!is_user_sid("S-1-5-18"));
        assert!(is_special_account_sid("S-1-5-19"));
    }

    #[test]
    fn path_and_join_helpers() {
        assert_eq!(
            path_key(Path::new("C:/Users/Alice\\")),
            "c:\\users\\alice".to_string()
        );
        assert_eq!(
            safe_join(&p("C:\\root"), "logs\\refresh"),
            Some(p("C:\\root\\logs\\refresh"))
        );
        assert_eq!(safe_join(&p("C:\\root"), "..\\evil"), None);
        assert_eq!(safe_join(&p("C:\\root"), "C:\\abs"), None);
    }

    #[test]
    fn cache_name_matching() {
        assert!(cache_file_match("iconcache_1.db", CacheKind::Icon));
        assert!(cache_file_match("ICONCACHE.DB", CacheKind::Icon));
        assert!(cache_file_match("thumbcache_32.db", CacheKind::Thumb));
        assert!(cache_file_match("iconcache.db", CacheKind::Legacy));
        assert!(!cache_file_match("iconcache.db.bak", CacheKind::Icon));
        assert!(!cache_file_match("notes.txt", CacheKind::Thumb));
    }

    #[test]
    fn combine_skips_noninteractive_and_dedups() {
        let sessions = vec![
            WinSession {
                id: 1,
                state: 0,
                user: "alice".into(),
                domain: "DOM".into(),
            },
            WinSession {
                id: 0,
                state: 0,
                user: "SYSTEM".into(),
                domain: "NT AUTHORITY".into(),
            },
            WinSession {
                id: 2,
                state: 6,
                user: "bob".into(),
                domain: "DOM".into(),
            },
            WinSession {
                id: 3,
                state: 8,
                user: "carol".into(),
                domain: "DOM".into(),
            },
        ];
        let profiles = vec![
            Profile {
                sid: "S-1-5-21-1".into(),
                path: p("C:\\Users\\alice"),
            },
            Profile {
                sid: "S-1-5-21-2".into(),
                path: p("C:\\Users\\bob"),
            },
        ];
        let rows = combine_profiles(&sessions, &profiles, 1, "S-1-5-21-1");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id, 1);
        assert!(rows[0].resolved);
        assert_eq!(rows[0].sid, "S-1-5-21-1");
    }

    #[test]
    fn sandbox_run_touches_no_host() {
        let root = std::env::temp_dir().join(format!("arc-shell-sandbox-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let refresh = run("refresh", &root, false).unwrap();
        assert!(refresh.starts_with("SANDBOX"));
        assert!(refresh.contains("no host touched"));
        let on = run("task-on", &root, false).unwrap();
        assert!(on.contains("ArcIcons-Repair"));
        assert!(on.contains("repair --live --confirm"));
        let off = run("task-off", &root, false).unwrap();
        assert!(off.contains("no host touched"));
        let worker = run("refresh-worker --sid S-1-5-21-9", &root, false).unwrap();
        assert!(worker.contains("no host touched"));
        assert!(run("unknown", &root, false).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
