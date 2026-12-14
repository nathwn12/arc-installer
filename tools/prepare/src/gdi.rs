use std::ffi::c_void;
use std::ptr;
use std::sync::Once;

const PF_24BPP_RGB: i32 = 0x00021808;
const PF_32BPP_ARGB: i32 = 0x0026200A;
const IMAGE_LOCK_READ: i32 = 1;
const IMAGE_LOCK_WRITE: i32 = 2;
const GMEM_MOVEABLE: u32 = 0x0002;
const OK: i32 = 0;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const CLSID_PNG: Guid = Guid {
    data1: 0x557c_f406,
    data2: 0x1a04,
    data3: 0x11d3,
    data4: [0x9a, 0x73, 0x00, 0x00, 0xf8, 0x1e, 0xf3, 0x2e],
};

#[repr(C)]
struct GpRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[repr(C)]
struct BitmapData {
    width: u32,
    height: u32,
    stride: i32,
    pixel_format: i32,
    scan0: *mut c_void,
    reserved: usize,
}

#[repr(C)]
struct GdiplusStartupInput {
    version: u32,
    debug_event_callback: *mut c_void,
    suppress_background_thread: i32,
    skip_gdiplus_external_startup: i32,
}

#[link(name = "gdiplus")]
extern "system" {
    fn GdiplusStartup(
        token: *mut usize,
        input: *const GdiplusStartupInput,
        output: *mut c_void,
    ) -> i32;
    fn GdipLoadImageFromStream(stream: *mut c_void, image: *mut *mut c_void) -> i32;
    fn GdipGetImagePixelFormat(image: *mut c_void, format: *mut i32) -> i32;
    fn GdipGetImageWidth(image: *mut c_void, width: *mut u32) -> i32;
    fn GdipGetImageHeight(image: *mut c_void, height: *mut u32) -> i32;
    fn GdipCloneBitmapAreaI(
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: i32,
        src: *mut c_void,
        dst: *mut *mut c_void,
    ) -> i32;
    fn GdipBitmapLockBits(
        image: *mut c_void,
        rect: *const GpRect,
        flags: i32,
        format: i32,
        locked: *mut BitmapData,
    ) -> i32;
    fn GdipBitmapUnlockBits(image: *mut c_void, locked: *mut BitmapData) -> i32;
    fn GdipSaveImageToStream(
        image: *mut c_void,
        stream: *mut c_void,
        clsid: *const Guid,
        params: *const c_void,
    ) -> i32;
    fn GdipDisposeImage(image: *mut c_void) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CreateStreamOnHGlobal(
        hglobal: *mut c_void,
        delete_on_release: i32,
        stream: *mut *mut c_void,
    ) -> i32;
    fn GetHGlobalFromStream(stream: *mut c_void, hglobal: *mut *mut c_void) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalLock(h: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(h: *mut c_void) -> i32;
    fn GlobalSize(h: *mut c_void) -> usize;
}

static START: Once = Once::new();

fn ensure_startup() {
    START.call_once(|| {
        let input = GdiplusStartupInput {
            version: 1,
            debug_event_callback: ptr::null_mut(),
            suppress_background_thread: 0,
            skip_gdiplus_external_startup: 0,
        };
        let mut token = 0usize;
        let st = unsafe { GdiplusStartup(&mut token, &input, ptr::null_mut()) };
        if st != OK {
            panic!("GdiplusStartup failed with status {}", st);
        }
        let _ = token;
    });
}

unsafe fn release_stream(stream: *mut c_void) {
    if stream.is_null() {
        return;
    }
    let vtbl = *(stream as *const *const usize);
    let release: unsafe extern "system" fn(*mut c_void) -> u32 =
        std::mem::transmute(vtbl.add(2).read());
    release(stream);
}

unsafe fn stream_from_bytes(data: &[u8]) -> Result<*mut c_void, String> {
    let hg = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1));
    if hg.is_null() {
        return Err("GlobalAlloc failed".to_string());
    }
    let p = GlobalLock(hg);
    if p.is_null() {
        GlobalFree(hg);
        return Err("GlobalLock failed".to_string());
    }
    if !data.is_empty() {
        ptr::copy_nonoverlapping(data.as_ptr(), p as *mut u8, data.len());
    }
    GlobalUnlock(hg);
    let mut stream: *mut c_void = ptr::null_mut();
    if CreateStreamOnHGlobal(hg, 1, &mut stream) != OK {
        GlobalFree(hg);
        return Err("CreateStreamOnHGlobal failed".to_string());
    }
    Ok(stream)
}

unsafe fn read_stream(stream: *mut c_void) -> Result<Vec<u8>, String> {
    let mut hg: *mut c_void = ptr::null_mut();
    if GetHGlobalFromStream(stream, &mut hg) != OK || hg.is_null() {
        return Err("GetHGlobalFromStream failed".to_string());
    }
    let size = GlobalSize(hg);
    let p = GlobalLock(hg);
    if p.is_null() {
        return Err("GlobalLock failed on saved stream".to_string());
    }
    let out = std::slice::from_raw_parts(p as *const u8, size).to_vec();
    GlobalUnlock(hg);
    Ok(out)
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalFree(h: *mut c_void) -> *mut c_void;
}

struct PngImage {
    img: *mut c_void,
    clone: *mut c_void,
    fmt: i32,
    width: usize,
    height: usize,
}

impl PngImage {
    fn open(data: &[u8]) -> Result<Self, String> {
        ensure_startup();
        unsafe {
            let stream = stream_from_bytes(data)?;
            let mut img: *mut c_void = ptr::null_mut();
            let st = GdipLoadImageFromStream(stream, &mut img);
            release_stream(stream);
            if st != OK || img.is_null() {
                return Err(format!("GdipLoadImageFromStream failed ({})", st));
            }
            let mut fmt = 0i32;
            let mut w = 0u32;
            let mut h = 0u32;
            GdipGetImagePixelFormat(img, &mut fmt);
            GdipGetImageWidth(img, &mut w);
            GdipGetImageHeight(img, &mut h);
            let mut clone: *mut c_void = ptr::null_mut();
            if fmt != PF_32BPP_ARGB && fmt != PF_24BPP_RGB {
                let st = GdipCloneBitmapAreaI(
                    0,
                    0,
                    w as i32,
                    h as i32,
                    PF_32BPP_ARGB,
                    img,
                    &mut clone,
                );
                if st != OK || clone.is_null() {
                    GdipDisposeImage(img);
                    return Err(format!("GdipCloneBitmapAreaI failed ({})", st));
                }
                fmt = PF_32BPP_ARGB;
            }
            Ok(PngImage {
                img,
                clone,
                fmt,
                width: w as usize,
                height: h as usize,
            })
        }
    }

    fn target(&self) -> *mut c_void {
        if self.clone.is_null() {
            self.img
        } else {
            self.clone
        }
    }

    fn lock(&self, write: bool) -> Result<BitmapData, String> {
        let rect = GpRect {
            x: 0,
            y: 0,
            width: self.width as i32,
            height: self.height as i32,
        };
        let flags = if write {
            IMAGE_LOCK_READ | IMAGE_LOCK_WRITE
        } else {
            IMAGE_LOCK_READ
        };
        let mut bd = BitmapData {
            width: 0,
            height: 0,
            stride: 0,
            pixel_format: 0,
            scan0: ptr::null_mut(),
            reserved: 0,
        };
        let st = unsafe { GdipBitmapLockBits(self.target(), &rect, flags, self.fmt, &mut bd) };
        if st != OK || bd.scan0.is_null() {
            return Err(format!("GdipBitmapLockBits failed ({})", st));
        }
        Ok(bd)
    }

    fn unlock(&self, bd: &mut BitmapData) {
        unsafe {
            GdipBitmapUnlockBits(self.target(), bd as *mut BitmapData);
        }
    }
}

impl Drop for PngImage {
    fn drop(&mut self) {
        unsafe {
            if !self.clone.is_null() {
                GdipDisposeImage(self.clone);
            }
            if !self.img.is_null() {
                GdipDisposeImage(self.img);
            }
        }
    }
}

fn pack(r: f64, g: f64, b: f64, n: usize) -> [f64; 4] {
    if n == 0 {
        [0.0, 0.0, 0.0, 0.0]
    } else {
        let d = n as f64;
        [r / d, g / d, b / d, n as f64]
    }
}

fn stats_rgba32(buf: &[u8], stride: usize, w: usize, h: usize) -> [f64; 4] {
    let (mut r, mut g, mut b, mut n) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    for y in 0..h {
        let row = y * stride;
        for x in 0..w {
            let i = row + x * 4;
            if buf[i + 3] < 128 {
                continue;
            }
            b += buf[i] as f64;
            g += buf[i + 1] as f64;
            r += buf[i + 2] as f64;
            n += 1;
        }
    }
    pack(r, g, b, n)
}

fn stats_rgb24(buf: &[u8], stride: usize, w: usize, h: usize) -> [f64; 4] {
    let (mut r, mut g, mut b, mut n) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    for y in 0..h {
        let row = y * stride;
        for x in 0..w {
            let i = row + x * 3;
            b += buf[i] as f64;
            g += buf[i + 1] as f64;
            r += buf[i + 2] as f64;
            n += 1;
        }
    }
    pack(r, g, b, n)
}

fn mul_pixels(buf: &mut [u8], step: usize, k: f64) -> i64 {
    let mut changed = 0i64;
    for i in (0..buf.len()).step_by(step) {
        if i + step > buf.len() {
            break;
        }
        for c in 0..3 {
            let v = buf[i + c];
            let nv = (v as f64 * k).round() as u8;
            if nv != v {
                buf[i + c] = nv;
                changed += 1;
            }
        }
    }
    changed
}

pub fn png_stats(data: &[u8]) -> Result<[f64; 4], String> {
    let img = PngImage::open(data)?;
    let mut bd = img.lock(false)?;
    let len = (bd.stride as usize) * img.height;
    let buf = unsafe { std::slice::from_raw_parts(bd.scan0 as *const u8, len) }.to_vec();
    let st = if img.fmt == PF_32BPP_ARGB {
        stats_rgba32(&buf, bd.stride as usize, img.width, img.height)
    } else {
        stats_rgb24(&buf, bd.stride as usize, img.width, img.height)
    };
    img.unlock(&mut bd);
    Ok(st)
}

pub fn png_recolored(data: &[u8], k: f64) -> Result<(Vec<u8>, [f64; 4], i64), String> {
    let img = PngImage::open(data)?;
    let mut bd = img.lock(true)?;
    let len = (bd.stride as usize) * img.height;
    let mut buf = unsafe { std::slice::from_raw_parts(bd.scan0 as *const u8, len) }.to_vec();
    let step = if img.fmt == PF_32BPP_ARGB { 4 } else { 3 };
    let changed = mul_pixels(&mut buf, step, k);
    let st = if img.fmt == PF_32BPP_ARGB {
        stats_rgba32(&buf, bd.stride as usize, img.width, img.height)
    } else {
        stats_rgb24(&buf, bd.stride as usize, img.width, img.height)
    };
    unsafe {
        ptr::copy_nonoverlapping(buf.as_ptr(), bd.scan0 as *mut u8, len);
    }
    img.unlock(&mut bd);

    unsafe {
        let stream = stream_from_bytes(&[])?;
        let st_save = GdipSaveImageToStream(
            img.target(),
            stream,
            &CLSID_PNG,
            ptr::null(),
        );
        if st_save != OK {
            release_stream(stream);
            return Err(format!("GdipSaveImageToStream failed ({})", st_save));
        }
        let out = read_stream(stream);
        release_stream(stream);
        out.map(|v| (v, st, changed))
    }
}