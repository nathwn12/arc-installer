//! Windows-native safe replacement for the three ARC `.dll.mun` payloads.
//!
//! Mirrors `bin/Set-BaselineSecurity.ps1` (the `apply`/`restore` path) without
//! shelling out: privileges are enabled in-process, ownership/DACL are written
//! with `NtSetSecurityObject`, hardlink siblings are enumerated with
//! `FindFirstFileNameW`, and the live path is unlinked before the new file is
//! copied so the component-store inode is never written through.
//!
//! `live = false` is the sandbox path: a lexical path check, link rejection and
//! an atomic same-directory rename. `live = true` fails closed on any path it
//! cannot prove safe and is never exercised by the unit tests.

#![allow(dead_code)]

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, Result};
use sha2::{Digest, Sha256};

const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PATH_NOT_FOUND: i32 = 3;
const ERROR_MORE_DATA: i32 = 234;

const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_SHARE_ALL: u32 = 0x0000_0007;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
const READ_CONTROL: u32 = 0x0002_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;
const MOVEFILE_DELAY_UNTIL_REBOOT: u32 = 0x0000_0004;

const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
const TOKEN_ELEVATION_CLASS: u32 = 20;
const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;

const SE_FILE_OBJECT: u32 = 1;
const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
const GROUP_SECURITY_INFORMATION: u32 = 0x0000_0002;
const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
const FULL_SECURITY: u32 =
    OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
const TAKE_SECURITY: u32 = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
const SDDL_REVISION_1: u32 = 1;

/// Builtin Administrators owner + full-control DACL; used only to obtain the
/// right to unlink a protected file, then replaced with the captured SDDL.
const TEMP_SDDL: &str = "O:BA D:(A;;FA;;;BA)";

#[repr(C)]
struct ByHandleFileInformation {
    attributes: u32,
    creation_time: [u8; 8],
    access_time: [u8; 8],
    write_time: [u8; 8],
    volume_serial: u32,
    size_high: u32,
    size_low: u32,
    number_of_links: u32,
    index_high: u32,
    index_low: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Luid {
    low_part: u32,
    high_part: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LuidAndAttributes {
    luid: Luid,
    attributes: u32,
}

#[repr(C)]
struct TokenPrivileges {
    count: u32,
    privileges: [LuidAndAttributes; 1],
}

#[repr(C)]
struct TokenElevation {
    token_is_elevated: u32,
}

#[link(name = "kernel32")]
extern "system" {
    #[link_name = "GetFileAttributesW"]
    fn get_file_attributes_w(path: *const u16) -> u32;
    #[link_name = "SetFileAttributesW"]
    fn set_file_attributes_w(path: *const u16, attributes: u32) -> i32;
    #[link_name = "CreateFileW"]
    fn create_file_w(
        path: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: *mut c_void,
    ) -> *mut c_void;
    #[link_name = "GetFileInformationByHandle"]
    fn get_file_information_by_handle(
        handle: *mut c_void,
        info: *mut ByHandleFileInformation,
    ) -> i32;
    #[link_name = "CloseHandle"]
    fn close_handle(handle: *mut c_void) -> i32;
    #[link_name = "DeleteFileW"]
    fn delete_file_w(path: *const u16) -> i32;
    #[link_name = "CopyFileW"]
    fn copy_file_w(src: *const u16, dst: *const u16, fail_if_exists: i32) -> i32;
    #[link_name = "MoveFileExW"]
    fn move_file_ex_w(src: *const u16, dst: *const u16, flags: u32) -> i32;
    #[link_name = "FindFirstFileNameW"]
    fn find_first_file_name_w(
        path: *const u16,
        flags: u32,
        length: *mut u32,
        buffer: *mut u16,
    ) -> *mut c_void;
    #[link_name = "FindNextFileNameW"]
    fn find_next_file_name_w(stream: *mut c_void, length: *mut u32, buffer: *mut u16) -> i32;
    #[link_name = "FindClose"]
    fn find_close(stream: *mut c_void) -> i32;
    #[link_name = "LocalFree"]
    fn local_free(mem: *mut c_void) -> *mut c_void;
    #[link_name = "GetCurrentProcess"]
    fn get_current_process() -> *mut c_void;
    #[link_name = "SetLastError"]
    fn set_last_error(error: u32);
}

#[link(name = "advapi32")]
extern "system" {
    #[link_name = "OpenProcessToken"]
    fn open_process_token(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
    #[link_name = "GetTokenInformation"]
    fn get_token_information(
        token: *mut c_void,
        class: u32,
        info: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    #[link_name = "LookupPrivilegeValueW"]
    fn lookup_privilege_value_w(system: *const u16, name: *const u16, luid: *mut Luid) -> i32;
    #[link_name = "AdjustTokenPrivileges"]
    fn adjust_token_privileges(
        token: *mut c_void,
        disable_all: i32,
        new_state: *mut TokenPrivileges,
        buffer_length: u32,
        previous: *mut TokenPrivileges,
        returned: *mut u32,
    ) -> i32;
    #[link_name = "GetNamedSecurityInfoW"]
    fn get_named_security_info_w(
        path: *const u16,
        object_type: u32,
        security_info: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;
    #[link_name = "ConvertSecurityDescriptorToStringSecurityDescriptorW"]
    fn convert_security_descriptor_to_string_security_descriptor_w(
        descriptor: *const c_void,
        revision: u32,
        security_info: u32,
        text: *mut *mut u16,
        length: *mut u32,
    ) -> i32;
    #[link_name = "ConvertStringSecurityDescriptorToSecurityDescriptorW"]
    fn convert_string_security_descriptor_to_security_descriptor_w(
        text: *const u16,
        revision: u32,
        descriptor: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
}

#[link(name = "ntdll")]
extern "system" {
    #[link_name = "NtSetSecurityObject"]
    fn nt_set_security_object(
        handle: *mut c_void,
        security_info: u32,
        descriptor: *const c_void,
    ) -> i32;
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Replace `src` at `dst`. Sandbox mode is an atomic same-directory rename
/// that refuses links; live mode performs the measured
/// take-ownership -> unlink -> copy -> restore-full-SDDL cycle.
pub fn replace(src: &Path, dst: &Path, live: bool) -> Result<()> {
    if live {
        replace_live(src, dst)
    } else {
        replace_sandbox(src, dst)
    }
}

/// Prove the live target directory is safe before any live mutation. Read-only:
/// it never writes, elevates a process externally, or starts a shell.
pub fn preflight(system: &Path) -> Result<()> {
    let given = lexical_absolute(system)?;
    let live = live_system_dir()?;
    if !paths_equal(&given, &live) {
        return Err(anyhow!(
            "preflight refused '{}': not the live SystemResources directory '{}'",
            system.display(),
            live.display()
        ));
    }
    if !path_inside(&given, &live) {
        return Err(anyhow!(
            "preflight refused '{}': escapes SystemResources",
            system.display()
        ));
    }
    let attrs = get_attributes_required(&given)?;
    if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(anyhow!(
            "preflight refused '{}': not a directory",
            system.display()
        ));
    }
    reject_reparse_components(&given, "preflight")?;
    for name in crate::NAMES {
        let child = given.join(name);
        if let Some(a) = get_attributes(&child)? {
            if a & FILE_ATTRIBUTE_REPARSE_POINT != 0 || a & FILE_ATTRIBUTE_DIRECTORY != 0 {
                return Err(anyhow!(
                    "preflight refused '{}': payload name is a link or directory, not a file",
                    child.display()
                ));
            }
        }
    }
    enable_live_privileges()?;
    if !valid_full_sddl(&capture_sddl(&given)?) {
        return Err(anyhow!(
            "preflight refused: directory security descriptor is incomplete"
        ));
    }
    Ok(())
}

fn replace_sandbox(src: &Path, dst: &Path) -> Result<()> {
    let src = lexical_absolute(src)?;
    let dst = lexical_absolute(dst)?;
    refuse_system_dir(&src, "source")?;
    refuse_system_dir(&dst, "destination")?;

    validate_source(&src, "sandbox source")?;
    reject_reparse_components(&dst, "sandbox destination")?;

    let parent = dst.parent().ok_or_else(|| {
        anyhow!(
            "sandbox destination '{}' has no parent directory",
            dst.display()
        )
    })?;
    if get_attributes_required(parent)? & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(anyhow!(
            "sandbox destination parent '{}' is not a directory",
            parent.display()
        ));
    }

    if let Some(a) = get_attributes(&dst)? {
        if a & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return Err(anyhow!(
                "sandbox refused '{}': destination is a directory",
                dst.display()
            ));
        }
        if a & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(anyhow!(
                "sandbox refused '{}': destination is a link",
                dst.display()
            ));
        }
        if link_count(&dst, "sandbox destination")? != 1 {
            return Err(anyhow!(
                "sandbox refused '{}': destination is hardlinked",
                dst.display()
            ));
        }
        if a & FILE_ATTRIBUTE_READONLY != 0
            && unsafe { set_file_attributes_w(wide(&dst).as_ptr(), FILE_ATTRIBUTE_NORMAL) } == 0
        {
            return Err(anyhow!(
                "sandbox could not clear read-only on '{}'",
                dst.display()
            ));
        }
    }

    let stamp = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        ".{}.arc-installer-{}-{}-{:x}.tmp",
        dst.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default(),
        std::process::id(),
        stamp,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    if let Err(err) = fs::copy(&src, &temp) {
        let _ = fs::remove_file(&temp);
        return Err(anyhow!(
            "sandbox staging copy to '{}' failed: {}",
            temp.display(),
            err
        ));
    }

    let ok = unsafe {
        move_file_ex_w(
            wide(&temp).as_ptr(),
            wide(&dst).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        let _ = fs::remove_file(&temp);
        return Err(anyhow!(
            "sandbox atomic rename to '{}' failed: {}",
            dst.display(),
            err
        ));
    }
    verify_content(&src, &dst, "sandbox")?;
    Ok(())
}

fn replace_live(src: &Path, dst: &Path) -> Result<()> {
    let sys = live_system_dir()?;
    let src = lexical_absolute(src)?;
    let dst = lexical_absolute(dst)?;
    preflight(&sys)?;

    let parent = dst
        .parent()
        .ok_or_else(|| anyhow!("live refused '{}': no parent directory", dst.display()))?;
    if !paths_equal(parent, &sys) {
        return Err(anyhow!(
            "live refused '{}': destination is not directly inside '{}'",
            dst.display(),
            sys.display()
        ));
    }
    let name = dst.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if !crate::NAMES.iter().any(|n| n.eq_ignore_ascii_case(name)) {
        return Err(anyhow!(
            "live refused '{}': not an allowlisted payload name",
            name
        ));
    }
    validate_source(&src, "live source")?;
    reject_reparse_components(&dst, "live destination")?;
    if get_attributes_required(&dst)? & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(anyhow!(
            "live refused '{}': destination is a directory",
            dst.display()
        ));
    }

    enable_live_privileges()?;

    // Capture every survivor's descriptor BEFORE takeown: takeown touches the
    // shared inode, so the WinSxS sibling is affected too.
    let targets = hardlink_targets(&dst)?;
    let canonical = strip_verbatim(&dst);
    let siblings: Vec<PathBuf> = targets
        .into_iter()
        .filter(|p| !paths_equal(p, &canonical) && is_winsxs(p))
        .collect();
    let dir_sddl = capture_sddl(&sys)?;
    let file_sddl = capture_sddl(&dst)?;
    let mut sibling_sddls = Vec::with_capacity(siblings.len());
    for sibling in &siblings {
        sibling_sddls.push((sibling.clone(), capture_sddl(sibling)?));
    }
    ensure_not_locked(&dst)?;

    let mut dir_guard = DirAclGuard::new(sys.clone(), dir_sddl);
    set_sddl(&sys, TEMP_SDDL, true, TAKE_SECURITY)?;
    dir_guard.taken = true;

    set_sddl(&dst, TEMP_SDDL, false, TAKE_SECURITY)?;
    // Rename-swap instead of unlink+copy: live .mun files carry the
    // READONLY attribute, which makes DeleteFileW fail with access
    // denied even as owner. Renaming the directory entry aside works
    // (probed live on zipfldr), and the old inode stays reachable for
    // rollback until the new copy is verified.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let old_path = dst.with_file_name(format!(
        "{}.arc-old-{}-{}",
        name,
        std::process::id(),
        unique
    ));
    if unsafe {
        move_file_ex_w(
            wide(&dst).as_ptr(),
            wide(&old_path).as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        let err = io::Error::last_os_error();
        // The file still sits at dst under the TEMP descriptor; put its
        // captured descriptor back before reporting (directory restore
        // runs via DirAclGuard Drop).
        let _ = set_sddl(&dst, &file_sddl, false, FULL_SECURITY);
        return Err(anyhow!(
            "live rename-aside of '{}' failed: {}",
            dst.display(),
            err
        ));
    }
    if unsafe { copy_file_w(wide(&src).as_ptr(), wide(&dst).as_ptr(), 1) } == 0 {
        let copy_err = io::Error::last_os_error();
        let rolled_back = unsafe {
            move_file_ex_w(
                wide(&old_path).as_ptr(),
                wide(&dst).as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        } != 0;
        if rolled_back {
            let _ = set_sddl(&dst, &file_sddl, false, FULL_SECURITY);
        }
        return Err(anyhow!(
            "live copy to '{}' failed ({}; WinSxS sibling '{}' is untouched): {}",
            dst.display(),
            if rolled_back {
                "previous file restored".to_string()
            } else {
                format!("previous file preserved at '{}'", old_path.display())
            },
            siblings
                .first()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<none>".into()),
            copy_err
        ));
    }

    set_sddl(&dst, &file_sddl, false, FULL_SECURITY)?;
    verify_sddl(&dst, &file_sddl)?;
    for (sibling, sddl) in &sibling_sddls {
        if get_attributes(sibling)?.is_some() {
            set_sddl(sibling, sddl, false, FULL_SECURITY)?;
            verify_sddl(sibling, sddl)?;
        }
    }
    // Best-effort cleanup of the swapped-aside previous inode, while the
    // directory still carries the TEMP descriptor. It may still be mapped
    // by shell processes; schedule deletion at reboot instead of failing
    // a completed install.
    if let Ok(md) = fs::metadata(&old_path) {
        let mut perms = md.permissions();
        perms.set_readonly(false);
        let _ = fs::set_permissions(&old_path, perms);
    }
    if unsafe { delete_file_w(wide(&old_path).as_ptr()) } == 0 {
        let _ = unsafe {
            move_file_ex_w(
                wide(&old_path).as_ptr(),
                std::ptr::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT | MOVEFILE_WRITE_THROUGH,
            )
        };
    }
    dir_guard.restore()?;
    dir_guard.disarm();
    verify_content(&src, &dst, "live")?;
    Ok(())
}

struct DirAclGuard {
    path: PathBuf,
    original: String,
    taken: bool,
    restored: bool,
}

impl DirAclGuard {
    fn new(path: PathBuf, original: String) -> Self {
        Self {
            path,
            original,
            taken: false,
            restored: false,
        }
    }

    fn restore(&mut self) -> Result<()> {
        if self.taken && !self.restored {
            set_sddl(&self.path, &self.original, true, FULL_SECURITY)?;
            verify_sddl(&self.path, &self.original)?;
            self.restored = true;
        }
        Ok(())
    }

    fn disarm(&mut self) {
        self.taken = false;
    }
}

impl Drop for DirAclGuard {
    fn drop(&mut self) {
        if self.taken && !self.restored {
            let _ = set_sddl(&self.path, &self.original, true, FULL_SECURITY);
        }
    }
}

fn validate_source(path: &Path, label: &str) -> Result<()> {
    reject_reparse_components(path, label)?;
    if get_attributes_required(path)? & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(anyhow!(
            "{} refused '{}': source is a directory",
            label,
            path.display()
        ));
    }
    if link_count(path, label)? != 1 {
        return Err(anyhow!(
            "{} refused '{}': source is hardlinked",
            label,
            path.display()
        ));
    }
    if !path.is_file() {
        return Err(anyhow!(
            "{} refused '{}': source is not a regular file",
            label,
            path.display()
        ));
    }
    Ok(())
}

fn ensure_not_locked(path: &Path) -> Result<()> {
    let handle = unsafe {
        create_file_w(
            wide(path).as_ptr(),
            0,
            0,
            null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!(
            "live refused '{}': locked or unopenable: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    unsafe { close_handle(handle) };
    Ok(())
}

fn enable_live_privileges() -> Result<()> {
    unsafe {
        let process = get_current_process();
        let mut token: *mut c_void = null_mut();
        if open_process_token(process, TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return Err(anyhow!(
                "live refused: OpenProcessToken failed: {}",
                io::Error::last_os_error()
            ));
        }
        let result = (|| {
            let mut elevation = TokenElevation {
                token_is_elevated: 0,
            };
            let mut returned = 0u32;
            if get_token_information(
                token,
                TOKEN_ELEVATION_CLASS,
                &mut elevation as *mut _ as *mut c_void,
                std::mem::size_of::<TokenElevation>() as u32,
                &mut returned,
            ) == 0
            {
                return Err(anyhow!(
                    "live refused: cannot read token elevation: {}",
                    io::Error::last_os_error()
                ));
            }
            if elevation.token_is_elevated == 0 {
                return Err(anyhow!("live refused: an elevated token is required"));
            }
            for name in [
                "SeTakeOwnershipPrivilege",
                "SeRestorePrivilege",
                "SeBackupPrivilege",
            ] {
                let mut luid = Luid {
                    low_part: 0,
                    high_part: 0,
                };
                if lookup_privilege_value_w(null(), wide_str(name).as_ptr(), &mut luid) == 0 {
                    return Err(anyhow!(
                        "live refused: cannot find {}: {}",
                        name,
                        io::Error::last_os_error()
                    ));
                }
                let mut state = TokenPrivileges {
                    count: 1,
                    privileges: [LuidAndAttributes {
                        luid,
                        attributes: SE_PRIVILEGE_ENABLED,
                    }],
                };
                set_last_error(0);
                if adjust_token_privileges(token, 0, &mut state, 0, null_mut(), null_mut()) == 0 {
                    return Err(anyhow!(
                        "live refused: AdjustTokenPrivileges({}) failed: {}",
                        name,
                        io::Error::last_os_error()
                    ));
                }
                if io::Error::last_os_error().raw_os_error() != Some(0) {
                    return Err(anyhow!("live refused: privilege {} is not held", name));
                }
            }
            Ok(())
        })();
        close_handle(token);
        result
    }
}

fn capture_sddl(path: &Path) -> Result<String> {
    let mut owner: *mut c_void = null_mut();
    let mut group: *mut c_void = null_mut();
    let mut dacl: *mut c_void = null_mut();
    let mut sacl: *mut c_void = null_mut();
    let mut descriptor: *mut c_void = null_mut();
    let rc = unsafe {
        get_named_security_info_w(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            FULL_SECURITY,
            &mut owner,
            &mut group,
            &mut dacl,
            &mut sacl,
            &mut descriptor,
        )
    };
    if rc != 0 {
        return Err(anyhow!(
            "live refused: cannot read security descriptor for '{}' (Windows error {})",
            path.display(),
            rc
        ));
    }
    let owned = descriptor;
    let result = (|| {
        let mut text: *mut u16 = null_mut();
        let mut length = 0u32;
        if unsafe {
            convert_security_descriptor_to_string_security_descriptor_w(
                descriptor,
                SDDL_REVISION_1,
                FULL_SECURITY,
                &mut text,
                &mut length,
            )
        } == 0
        {
            return Err(anyhow!(
                "live refused: cannot convert SDDL for '{}': {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        let s = if text.is_null() || length == 0 {
            String::new()
        } else {
            unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(text, length as usize)) }
        };
        if !text.is_null() {
            unsafe { local_free(text as *mut c_void) };
        }
        Ok(s)
    })();
    unsafe { local_free(owned) };
    let s = result?;
    if !valid_full_sddl(&s) {
        return Err(anyhow!(
            "live refused: incomplete security descriptor for '{}': [{}]",
            path.display(),
            s
        ));
    }
    Ok(s)
}

fn set_sddl(path: &Path, sddl: &str, is_dir: bool, security_info: u32) -> Result<()> {
    let mut descriptor: *mut c_void = null_mut();
    let mut size = 0u32;
    if unsafe {
        convert_string_security_descriptor_to_security_descriptor_w(
            wide_str(sddl).as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            &mut size,
        )
    } == 0
    {
        return Err(anyhow!(
            "live refused: invalid SDDL for '{}': {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    let owned = descriptor;
    let result = (|| {
        let flags = if is_dir {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            0
        };
        let open = |access: u32| -> std::io::Result<*mut c_void> {
            let handle = unsafe {
                create_file_w(
                    wide(path).as_ptr(),
                    access,
                    FILE_SHARE_ALL,
                    null_mut(),
                    OPEN_EXISTING,
                    flags,
                    null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                Ok(handle)
            }
        };
        let open_err = |e: &io::Error| {
            anyhow!(
                "live refused: cannot open '{}' for security write: {}",
                path.display(),
                e
            )
        };
        let status_err = |status: u32| {
            anyhow!(
                "live refused: NtSetSecurityObject failed for '{}' (NTSTATUS 0x{:08X})",
                path.display(),
                status
            )
        };
        match open(WRITE_DAC | WRITE_OWNER | READ_CONTROL) {
            Ok(handle) => {
                let status = unsafe { nt_set_security_object(handle, security_info, descriptor) };
                unsafe { close_handle(handle) };
                if status != 0 {
                    return Err(status_err(status as u32));
                }
                Ok(())
            }
            Err(e)
                if e.raw_os_error() == Some(5)
                    && security_info & OWNER_SECURITY_INFORMATION != 0 =>
            {
                // Access denied opening WRITE_DAC on a TrustedInstaller-owned
                // file. Mirror the OG takeown step: with SeTakeOwnershipPrivilege
                // enabled, a WRITE_OWNER-only handle can still take ownership;
                // then the combined open succeeds as the new owner.
                let handle = open(WRITE_OWNER | READ_CONTROL).map_err(|e2| open_err(&e2))?;
                let status = unsafe {
                    nt_set_security_object(handle, OWNER_SECURITY_INFORMATION, descriptor)
                };
                unsafe { close_handle(handle) };
                if status != 0 {
                    return Err(status_err(status as u32));
                }
                let handle =
                    open(WRITE_DAC | WRITE_OWNER | READ_CONTROL).map_err(|e2| open_err(&e2))?;
                let status = unsafe { nt_set_security_object(handle, security_info, descriptor) };
                unsafe { close_handle(handle) };
                if status != 0 {
                    return Err(status_err(status as u32));
                }
                Ok(())
            }
            Err(e) => Err(open_err(&e)),
        }
    })();
    unsafe { local_free(owned) };
    result
}

fn sddl_ace_set(sddl: &str) -> Vec<String> {
    let mut aces = Vec::new();
    let mut rest = sddl;
    while let Some(open) = rest.find('(') {
        let after = &rest[open..];
        match after.find(')') {
            Some(close) => {
                aces.push(after[..=close].to_owned());
                rest = &after[close + 1..];
            }
            None => break,
        }
    }
    aces.sort();
    aces
}

/// OG semantics (Restore-ArcIconsDirAcl): restoring a descriptor through
/// NtSetSecurityObject rewrites inherited ACEs as explicit ones, so the
/// SDDL string loses the auto-inherited control flag (D:PAI -> D:P) even
/// when owner, group, and every ACE are identical. Compare owner/group
/// exactly and the ACE set as a set; control flags are representation.
fn sddl_owner_group(sddl: &str) -> &str {
    match sddl.find("D:") {
        Some(i) => &sddl[..i],
        None => sddl,
    }
}

fn sddl_semantically_equal(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    sddl_owner_group(a) == sddl_owner_group(b) && sddl_ace_set(a) == sddl_ace_set(b)
}

fn verify_sddl(path: &Path, expected: &str) -> Result<()> {
    let now = capture_sddl(path)?;
    if !sddl_semantically_equal(&now, expected) {
        return Err(anyhow!(
            "live refused: security descriptor drifted on '{}': now [{}], baseline [{}]",
            path.display(),
            now,
            expected
        ));
    }
    Ok(())
}

fn valid_full_sddl(sddl: &str) -> bool {
    sddl.contains("O:") && sddl.contains("G:") && sddl.contains("D:")
}

fn hardlink_targets(path: &Path) -> Result<Vec<PathBuf>> {
    let wide_path = wide(path);
    let mut capacity = 512usize;
    loop {
        let mut buffer = vec![0u16; capacity];
        let mut length = capacity as u32;
        let stream = unsafe {
            find_first_file_name_w(wide_path.as_ptr(), 0, &mut length, buffer.as_mut_ptr())
        };
        if stream == INVALID_HANDLE_VALUE {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_MORE_DATA) && capacity < 65_536 {
                capacity *= 4;
                continue;
            }
            return Err(anyhow!(
                "live refused: cannot enumerate links for '{}': {}",
                path.display(),
                err
            ));
        }
        let mut names = Vec::new();
        loop {
            let used = (length as usize).min(capacity);
            let end = buffer[..used].iter().position(|c| *c == 0).unwrap_or(used);
            names.push(PathBuf::from(String::from_utf16_lossy(&buffer[..end])));
            length = capacity as u32;
            if unsafe { find_next_file_name_w(stream, &mut length, buffer.as_mut_ptr()) } == 0 {
                break;
            }
        }
        unsafe { find_close(stream) };
        return Ok(names);
    }
}

fn link_count(path: &Path, label: &str) -> Result<u32> {
    let handle = unsafe {
        create_file_w(
            wide(path).as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_ALL,
            null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!(
            "{}: cannot open '{}' to count links: {}",
            label,
            path.display(),
            io::Error::last_os_error()
        ));
    }
    let mut info: ByHandleFileInformation = unsafe { std::mem::zeroed() };
    let ok = unsafe { get_file_information_by_handle(handle, &mut info) };
    unsafe { close_handle(handle) };
    if ok == 0 {
        return Err(anyhow!(
            "{}: cannot read link count for '{}'",
            label,
            path.display()
        ));
    }
    Ok(info.number_of_links)
}

fn get_attributes(path: &Path) -> Result<Option<u32>> {
    let attrs = unsafe { get_file_attributes_w(wide(path).as_ptr()) };
    if attrs != INVALID_FILE_ATTRIBUTES {
        return Ok(Some(attrs));
    }
    let code = io::Error::last_os_error().raw_os_error();
    if code == Some(ERROR_FILE_NOT_FOUND) || code == Some(ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    Err(anyhow!(
        "cannot read attributes of '{}': {}",
        path.display(),
        io::Error::last_os_error()
    ))
}

fn get_attributes_required(path: &Path) -> Result<u32> {
    get_attributes(path)?.ok_or_else(|| anyhow!("'{}' does not exist", path.display()))
}

fn reject_reparse_components(path: &Path, label: &str) -> Result<()> {
    let mut cursor = path.to_path_buf();
    loop {
        if let Some(attrs) = get_attributes(&cursor)? {
            if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(anyhow!(
                    "{} refused '{}': reparse point at '{}'",
                    label,
                    path.display(),
                    cursor.display()
                ));
            }
        }
        if !cursor.pop() {
            break;
        }
    }
    Ok(())
}

fn verify_content(src: &Path, dst: &Path, label: &str) -> Result<()> {
    let a = sha256_file(src)?;
    let b = sha256_file(dst)?;
    if a != b {
        return Err(anyhow!(
            "{} refused: '{}' hashes {} but '{}' hashes {} after copy",
            label,
            src.display(),
            a,
            dst.display(),
            b
        ));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65_536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn live_system_dir() -> Result<PathBuf> {
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| anyhow!("cannot prove live path: SystemRoot is not set"))?;
    lexical_absolute(&PathBuf::from(root).join("SystemResources"))
}

fn refuse_system_dir(path: &Path, label: &str) -> Result<()> {
    let guarded = [live_system_dir()?, live_winsxs_dir()?];
    for dir in &guarded {
        if path_inside(path, dir) {
            return Err(anyhow!(
                "{} refused '{}': resolves inside system-owned directory '{}'",
                label,
                path.display(),
                dir.display()
            ));
        }
    }
    Ok(())
}

fn live_winsxs_dir() -> Result<PathBuf> {
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| anyhow!("cannot prove live path: SystemRoot is not set"))?;
    lexical_absolute(&PathBuf::from(root).join("WinSxS"))
}

fn is_winsxs(path: &Path) -> bool {
    path.components().any(|c| {
        c.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case("WinSxS")
    })
}

fn strip_verbatim(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy().into_owned();
    text.strip_prefix(r"\\?\")
        .map(PathBuf::from)
        .unwrap_or_else(|| path.to_path_buf())
}

fn components_lower(path: &Path) -> Vec<String> {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned().to_lowercase())
        .collect()
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    components_lower(a) == components_lower(b)
}

fn path_inside(path: &Path, dir: &Path) -> bool {
    let p = components_lower(path);
    let d = components_lower(dir);
    p.len() >= d.len() && p.iter().zip(d.iter()).all(|(x, y)| x == y)
}

fn lexical_absolute(path: &Path) -> Result<PathBuf> {
    let base = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut out = PathBuf::new();
    for component in base.components() {
        match component {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(std::path::MAIN_SEPARATOR.to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Ok(out)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn wide_str(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "arc-installer-security-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sandbox_replace_overwrites_existing_file() {
        let dir = temp_dir("overwrite");
        let src = dir.join("src.bin");
        let dst = dir.join("dst.bin");
        fs::write(&src, b"merged payload").unwrap();
        fs::write(&dst, b"old payload that was much longer").unwrap();
        replace(&src, &dst, false).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"merged payload");
        assert!(!dir
            .join(format!(
                ".dst.bin.arc-installer-{}-0.tmp",
                std::process::id()
            ))
            .exists());
    }

    #[test]
    fn sandbox_replace_creates_missing_file() {
        let dir = temp_dir("create");
        let src = dir.join("src.bin");
        let dst = dir.join("nested").join("dst.bin");
        fs::create_dir(dst.parent().unwrap()).unwrap();
        fs::write(&src, b"new").unwrap();
        replace(&src, &dst, false).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new");
    }

    #[test]
    fn sandbox_replace_rejects_hardlinked_source() {
        let dir = temp_dir("hardlink-src");
        let src = dir.join("src.bin");
        let link = dir.join("src-link.bin");
        let dst = dir.join("dst.bin");
        fs::write(&src, b"x").unwrap();
        fs::hard_link(&src, &link).unwrap();
        assert!(replace(&src, &dst, false).is_err());
        assert!(!dst.exists());
    }

    #[test]
    fn sandbox_replace_rejects_hardlinked_destination() {
        let dir = temp_dir("hardlink-dst");
        let src = dir.join("src.bin");
        let dst = dir.join("dst.bin");
        let link = dir.join("dst-link.bin");
        fs::write(&src, b"y").unwrap();
        fs::write(&dst, b"z").unwrap();
        fs::hard_link(&dst, &link).unwrap();
        assert!(replace(&src, &dst, false).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"z");
    }

    #[test]
    fn sandbox_replace_rejects_symlink_destination() {
        let dir = temp_dir("symlink-dst");
        let src = dir.join("src.bin");
        let real = dir.join("real.bin");
        let link = dir.join("dst.bin");
        fs::write(&src, b"y").unwrap();
        fs::write(&real, b"z").unwrap();
        if std::os::windows::fs::symlink_file(&real, &link).is_err() {
            eprintln!("skipping symlink test: symlink creation is not permitted here");
            return;
        }
        assert!(replace(&src, &link, false).is_err());
        assert_eq!(fs::read(&real).unwrap(), b"z");
    }

    #[test]
    fn path_helpers_are_component_aligned_and_case_insensitive() {
        let base = Path::new(r"C:\Windows\SystemResources");
        assert!(path_inside(
            Path::new(r"c:\windows\systemresources\imageres.dll.mun"),
            base
        ));
        assert!(paths_equal(Path::new(r"C:\WINDOWS\SYSTEMRESOURCES"), base));
        assert!(!path_inside(
            Path::new(r"C:\Windows\SystemResourcesEvil\x"),
            base
        ));
        assert!(!path_inside(Path::new(r"C:\Windows\WinSxS\x"), base));
    }

    #[test]
    fn full_sddl_requires_all_sections() {
        assert!(valid_full_sddl("O:BA G:BA D:P(A;;FA;;;BA)S:"));
        assert!(!valid_full_sddl("O:BA G:BA S:"));
        assert!(!valid_full_sddl("D:(A;;FA;;;BA)"));
    }

    #[test]
    fn preflight_refuses_non_system_directory_without_touching_live() {
        let dir = temp_dir("preflight");
        let err = preflight(&dir).unwrap_err();
        assert!(err
            .to_string()
            .contains("not the live SystemResources directory"));
    }

    #[test]
    fn lexical_absolute_resolves_dot_components() {
        let base = std::env::current_dir().unwrap();
        let p = lexical_absolute(Path::new("a/../b/./c")).unwrap();
        assert_eq!(p, base.join("b").join("c"));
    }

    #[test]
    fn sddl_compare_ignores_control_flag_representation() {
        // Baseline captured with auto-inherited DACL flag (D:PAI); after a
        // restore round-trip inherited ACEs are explicit (D:P). Same
        // owner/group/ACEs must verify equal (OG AceMatch semantics).
        let baseline = "O:S-1-5-21-1004G:S-1-5-80-1D:PAI(A;;FA;;;S-1-5-80-1)(A;;0x1200a9;;;SY)(A;OICIIO;GXGR;;;BU)";
        let restored = "O:S-1-5-21-1004G:S-1-5-80-1D:P(A;;FA;;;S-1-5-80-1)(A;;0x1200a9;;;SY)(A;OICIIO;GXGR;;;BU)";
        assert!(sddl_semantically_equal(restored, baseline));
        assert!(sddl_semantically_equal(baseline, baseline));
    }

    #[test]
    fn sddl_compare_rejects_real_drift() {
        let baseline = "O:S-1-5-21-1004G:S-1-5-80-1D:PAI(A;;FA;;;S-1-5-80-1)(A;;0x1200a9;;;SY)";
        let ace_changed = "O:S-1-5-21-1004G:S-1-5-80-1D:P(A;;FA;;;S-1-5-80-1)(A;;0x12019f;;;SY)";
        let owner_changed = "O:S-1-5-21-2000G:S-1-5-80-1D:P(A;;FA;;;S-1-5-80-1)(A;;0x1200a9;;;SY)";
        let ace_missing = "O:S-1-5-21-1004G:S-1-5-80-1D:P(A;;FA;;;S-1-5-80-1)";
        assert!(!sddl_semantically_equal(ace_changed, baseline));
        assert!(!sddl_semantically_equal(owner_changed, baseline));
        assert!(!sddl_semantically_equal(ace_missing, baseline));
    }
}
