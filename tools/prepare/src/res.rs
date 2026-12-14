#![allow(non_camel_case_types)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

pub type HMODULE = *mut c_void;
pub type HANDLE = *mut c_void;
pub type HRSRC = *mut c_void;
pub type HGLOBAL = *mut c_void;
pub type LONG_PTR = isize;
pub type BOOL = i32;
pub type WORD = u16;
pub type DWORD = u32;

type CbType = unsafe extern "system" fn(HMODULE, *mut c_void, LONG_PTR) -> BOOL;
type CbName = unsafe extern "system" fn(HMODULE, *const c_void, *mut c_void, LONG_PTR) -> BOOL;
type CbLang = unsafe extern "system" fn(HMODULE, *const c_void, *const c_void, WORD, LONG_PTR) -> BOOL;

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> DWORD;
    fn LoadLibraryExW(file: *const u16, hfile: HANDLE, flags: DWORD) -> HMODULE;
    fn FreeLibrary(h: HMODULE) -> BOOL;
    fn EnumResourceTypesW(h: HMODULE, cb: Option<CbType>, lparam: LONG_PTR) -> BOOL;
    fn EnumResourceNamesW(h: HMODULE, typ: *const c_void, cb: Option<CbName>, lparam: LONG_PTR) -> BOOL;
    fn EnumResourceLanguagesW(
        h: HMODULE,
        typ: *const c_void,
        name: *const c_void,
        cb: Option<CbLang>,
        lparam: LONG_PTR,
    ) -> BOOL;
    fn FindResourceExW(h: HMODULE, typ: *const c_void, name: *const c_void, lang: WORD) -> HRSRC;
    fn LoadResource(h: HMODULE, res: HRSRC) -> HGLOBAL;
    fn LockResource(data: HGLOBAL) -> *mut c_void;
    fn SizeofResource(h: HMODULE, res: HRSRC) -> DWORD;
    fn BeginUpdateResourceW(file: *const u16, delete_existing: BOOL) -> HANDLE;
    fn UpdateResourceW(
        h: HANDLE,
        typ: *const c_void,
        name: *const c_void,
        lang: WORD,
        data: *const c_void,
        size: DWORD,
    ) -> BOOL;
    fn EndUpdateResourceW(h: HANDLE, discard: BOOL) -> BOOL;
}

pub fn last_error() -> DWORD {
    unsafe { GetLastError() }
}

fn is_int(p: *const c_void) -> bool {
    ((p as i64) >> 16) == 0
}

unsafe fn exact_str(p: *const c_void) -> String {
    let base = p as *const u16;
    let len = ptr::read_unaligned(base.offset(-1)) as i16;
    if len > 0 && len <= 512 {
        let mut v = Vec::with_capacity(len as usize);
        for i in 0..(len as usize) {
            v.push(ptr::read_unaligned(base.add(i)));
        }
        String::from_utf16_lossy(&v)
    } else {
        let mut v = Vec::new();
        for i in 0..4096usize {
            let c = ptr::read_unaligned(base.add(i));
            if c == 0 {
                break;
            }
            v.push(c);
        }
        String::from_utf16_lossy(&v)
    }
}

fn form_of(p: *const c_void) -> String {
    if is_int(p) {
        format!("#{}", p as i64 as i32)
    } else {
        unsafe { exact_str(p) }
    }
}

#[derive(Clone, Debug)]
pub struct ResEntry {
    pub name_is_int: bool,
    pub name_int: i32,
    pub name_form: String,
    pub lang: u16,
    pub data: Vec<u8>,
}

struct ReadCtx {
    want: i32,
    out: Vec<ResEntry>,
}

unsafe extern "system" fn cb_type(h: HMODULE, tp: *mut c_void, lp: LONG_PTR) -> BOOL {
    let ctx = &mut *(lp as *mut ReadCtx);
    if is_int(tp) && (tp as i64) == ctx.want as i64 {
        EnumResourceNamesW(h, tp, Some(cb_name), lp)
    } else {
        1
    }
}

unsafe extern "system" fn cb_name(h: HMODULE, tp: *const c_void, np: *mut c_void, lp: LONG_PTR) -> BOOL {
    EnumResourceLanguagesW(h, tp, np, Some(cb_lang), lp)
}

unsafe extern "system" fn cb_lang(
    h: HMODULE,
    tp: *const c_void,
    np: *const c_void,
    lang: WORD,
    lp: LONG_PTR,
) -> BOOL {
    let ctx = &mut *(lp as *mut ReadCtx);
    let hi = FindResourceExW(h, tp, np, lang);
    if !hi.is_null() {
        let hd = LoadResource(h, hi);
        if !hd.is_null() {
            let src = LockResource(hd);
            let sz = SizeofResource(h, hi) as usize;
            let mut buf = vec![0u8; sz];
            if sz > 0 && !src.is_null() {
                ptr::copy_nonoverlapping(src as *const u8, buf.as_mut_ptr(), sz);
            }
            let ni = is_int(np);
            ctx.out.push(ResEntry {
                name_is_int: ni,
                name_int: if ni { np as i64 as i32 } else { -1 },
                name_form: form_of(np),
                lang,
                data: buf,
            });
        }
    }
    1
}

pub fn read_type(path: &Path, want: i32) -> Result<Vec<ResEntry>, String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let h = LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), 2);
        if h.is_null() {
            return Err(format!(
                "LoadLibraryEx failed (Win32 {}) for {}",
                last_error(),
                path.display()
            ));
        }
        let mut ctx = ReadCtx {
            want,
            out: Vec::new(),
        };
        let ok = EnumResourceTypesW(h, Some(cb_type), &mut ctx as *mut _ as LONG_PTR);
        FreeLibrary(h);
        if ok == 0 {
            return Err(format!("EnumResourceTypes failed (Win32 {})", last_error()));
        }
        Ok(ctx.out)
    }
}

#[derive(Clone, Debug)]
pub struct UpdateOp {
    pub typ: i32,
    pub name_form: String,
    pub name_is_int: bool,
    pub lang: u16,
    pub data: Vec<u8>,
}

struct ResPtr {
    ptr: *mut c_void,
    _wide: Option<Vec<u16>>,
}

fn res_ptr(form: &str, is_int_name: bool) -> ResPtr {
    if is_int_name {
        let n: i32 = form
            .strip_prefix('#')
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(-1);
        ResPtr {
            ptr: n as usize as *mut c_void,
            _wide: None,
        }
    } else {
        let wide: Vec<u16> = form.encode_utf16().chain(std::iter::once(0)).collect();
        let ptr = wide.as_ptr() as *mut c_void;
        ResPtr {
            ptr,
            _wide: Some(wide),
        }
    }
}

fn write_chunk(dest: &Path, chunk: &[&UpdateOp]) -> Result<(), String> {
    let wide: Vec<u16> = dest.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let h = BeginUpdateResourceW(wide.as_ptr(), 0);
        if h.is_null() {
            return Err(format!(
                "BeginUpdateResource failed (Win32 {}) on {}",
                last_error(),
                dest.display()
            ));
        }
        let mut failed: Option<String> = None;
        for op in chunk {
            let tp = op.typ as usize as *const c_void;
            let np = res_ptr(&op.name_form, op.name_is_int);
            let ok = UpdateResourceW(
                h,
                tp,
                np.ptr,
                op.lang,
                op.data.as_ptr() as *const c_void,
                op.data.len() as DWORD,
            );
            if ok == 0 {
                failed = Some(format!(
                    "UpdateResource type {} {} lang {} failed (Win32 {})",
                    op.typ,
                    op.name_form,
                    op.lang,
                    last_error()
                ));
                break;
            }
        }
        if let Some(e) = failed {
            EndUpdateResourceW(h, 1);
            return Err(e);
        }
        if EndUpdateResourceW(h, 0) == 0 {
            return Err(format!(
                "EndUpdateResource failed (Win32 {}) on {}",
                last_error(),
                dest.display()
            ));
        }
        Ok(())
    }
}

/// Mirrors the PowerShell recolor script's session chunking: close a chunk
/// before adding an op when it already holds `max_ops` ops, or when the added
/// op would push its byte total past `max_bytes`.
pub fn write_ops(
    dest: &Path,
    ops: &[UpdateOp],
    max_ops: usize,
    max_bytes: usize,
) -> Result<(), String> {
    let mut chunks: Vec<Vec<&UpdateOp>> = Vec::new();
    let mut cur: Vec<&UpdateOp> = Vec::new();
    let mut bytes = 0usize;
    for op in ops {
        if !cur.is_empty() && (cur.len() >= max_ops || bytes + op.data.len() > max_bytes) {
            chunks.push(std::mem::take(&mut cur));
            bytes = 0;
        }
        bytes += op.data.len();
        cur.push(op);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    for (i, chunk) in chunks.iter().enumerate() {
        write_chunk(dest, chunk).map_err(|e| format!("session {}: {}", i, e))?;
    }
    Ok(())
}