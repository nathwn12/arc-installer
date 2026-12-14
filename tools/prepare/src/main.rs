mod gdi;
mod recolor;
mod res;
mod sha;

use flate2::read::DeflateDecoder;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const PACKS_URL: &str =
    "https://raw.githubusercontent.com/niivu/resource-redirect-icon-themes/main/Resource%20Redirect%20themes";
const DLLS: [&str; 3] = ["imageres.dll", "imagesp1.dll", "zipfldr.dll"];

struct Pack {
    name: &'static str,
    url: &'static str,
    inner: &'static str,
    dest_sub: &'static str,
    sha256: &'static str,
}

fn packs() -> Vec<Pack> {
    vec![
        Pack {
            name: "ARC.zip",
            url: "ARC.zip",
            inner: "ARC",
            dest_sub: "",
            sha256: "9C696FE24AA6216B23CBED91767474DDA91AE28D8D2A06E9E79D60C739EE4CE0",
        },
        Pack {
            name: "ARC Symbolic.zip",
            url: "ARC%20Symbolic.zip",
            inner: "ARC Symbolic",
            dest_sub: "ARC Symbolic",
            sha256: "78C0981740DBBCD5224EFFBA1085C8D5195EC9BB4AC6FEC2598577567FD76AD7",
        },
        Pack {
            name: "arc-neutral-brown.zip",
            url: "arc-neutral%20brown.zip",
            inner: "arc-neutral brown",
            dest_sub: "Arc Neutral Brown",
            sha256: "D9F7C6D72C030A3847CDF646789B28C632D64216A643A7E8A096E1FC222DA112",
        },
        Pack {
            name: "arc-neutral-grey.zip",
            url: "arc-neutral%20grey.zip",
            inner: "arc-neutral grey",
            dest_sub: "Arc Neutral Grey",
            sha256: "2887D18111CC8BC70FE89CC35B89EF24448576E553DD5AB47CA9EAE91D42DB8E",
        },
    ]
}

// Documented dark-grey hashes from docs/arc-dark-grey-variant.md.
const DARK_DOC: [(&str, &str); 3] = [
    (
        "imageres.dll",
        "85558A15AAFBDAEB6FF2881F680B9EB5426866E3072D4817B359AE636396F693",
    ),
    (
        "imagesp1.dll",
        "82F3ACC48C6886B45A9F574A92DA944CCA32CE3242E409BDD1DF7144ED758BFD",
    ),
    (
        "zipfldr.dll",
        "0F3D177FB765C9866DC2126D332849B87ABCA7C85180810B0083AA9F4F2251ED",
    ),
];

const K: f64 = 0.55;
const FLOOR: f64 = 64.0;

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn zip_entry(archive: &[u8], wanted: &str) -> Result<Vec<u8>, String> {
    if archive.len() < 22 {
        return Err("archive shorter than EOCD".to_string());
    }
    let mut eocd = None;
    let min = archive.len().saturating_sub(65557);
    for i in (min..archive.len() - 21).rev() {
        if u32le(archive, i) == 0x06054b50 {
            eocd = Some(i);
            break;
        }
    }
    let e = eocd.ok_or_else(|| "ZIP EOCD not found".to_string())?;
    let count = u16le(archive, e + 10) as usize;
    let cd_off = u32le(archive, e + 16) as usize;
    let mut p = cd_off;
    for _ in 0..count {
        if p + 46 > archive.len() || u32le(archive, p) != 0x02014b50 {
            break;
        }
        let method = u16le(archive, p + 10);
        let comp_size = u32le(archive, p + 20) as usize;
        let name_len = u16le(archive, p + 28) as usize;
        let extra_len = u16le(archive, p + 30) as usize;
        let comment_len = u16le(archive, p + 32) as usize;
        let local = u32le(archive, p + 42) as usize;
        let name_start = p + 46;
        let name_end = name_start + name_len;
        if name_end > archive.len() {
            break;
        }
        let name = std::str::from_utf8(&archive[name_start..name_end]).unwrap_or("");
        if name == wanted {
            if local + 30 > archive.len() || u32le(archive, local) != 0x04034b50 {
                return Err(format!("bad local header for {}", wanted));
            }
            let lname = u16le(archive, local + 26) as usize;
            let lextra = u16le(archive, local + 28) as usize;
            let start = local + 30 + lname + lextra;
            let end = start + comp_size;
            if end > archive.len() {
                return Err(format!("compressed data out of range for {}", wanted));
            }
            let raw = &archive[start..end];
            return match method {
                0 => Ok(raw.to_vec()),
                8 => {
                    let mut d = DeflateDecoder::new(raw);
                    let mut out = Vec::new();
                    d.read_to_end(&mut out)
                        .map_err(|x| format!("deflate failed for {}: {}", wanted, x))?;
                    Ok(out)
                }
                m => Err(format!("unsupported ZIP method {} for {}", m, wanted)),
            };
        }
        p = name_end + extra_len + comment_len;
    }
    Err(format!("ZIP entry not found: {}", wanted))
}

fn obtain_archive(pack: &Pack, cache: &Path, force: bool, offline: bool) -> Result<Vec<u8>, String> {
    fs::create_dir_all(cache).map_err(|e| format!("create cache dir: {}", e))?;
    let path = cache.join(pack.name);
    if !force && path.is_file() {
        let data = fs::read(&path).map_err(|e| format!("read cache: {}", e))?;
        let got = sha::sha256_bytes(&data);
        if got.eq_ignore_ascii_case(pack.sha256) {
            println!("cached   {} sha256={} OK", pack.name, got);
            return Ok(data);
        }
        println!("cached   {} sha256={} MISMATCH (re-verifying)", pack.name, got);
    }
    if offline {
        return Err(format!("{} not available in cache and --offline was set", pack.name));
    }
    let url = format!("{}/{}", PACKS_URL, pack.url);
    println!("download {}", url);
    let resp = ureq::get(&url)
        .call()
        .map_err(|e| format!("download failed: {}", e))?;
    let mut reader = resp.into_reader();
    let mut data = Vec::new();
    reader
        .read_to_end(&mut data)
        .map_err(|e| format!("read download: {}", e))?;
    let got = sha::sha256_bytes(&data);
    if !got.eq_ignore_ascii_case(pack.sha256) {
        return Err(format!(
            "{}: SHA-256 mismatch - expected {}, got {}. Upstream may have changed; re-pin deliberately, do not skip the check.",
            pack.name, pack.sha256, got
        ));
    }
    fs::write(&path, &data).map_err(|e| format!("write cache: {}", e))?;
    println!("verified {} sha256={} OK", pack.name, got);
    Ok(data)
}

struct Args {
    root: PathBuf,
    cache: PathBuf,
    dest: PathBuf,
    force: bool,
    offline: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut root = env::current_dir().map_err(|e| format!("current dir: {}", e))?;
    let mut cache: Option<PathBuf> = None;
    let mut dest: Option<PathBuf> = None;
    let mut force = false;
    let mut offline = false;
    let mut it = env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--force" => force = true,
            "--offline" => offline = true,
            "-h" | "--help" => {
                println!("usage: arc-prepare [--root <dir>] [--cache <dir>] [--dest <dir>] [--force] [--offline]");
                println!("  writes 12 base DLLs plus 3 derived Arc Dark Grey DLLs under <dest>/");
                println!("  default root = cwd, cache = <root>/staging/theme-cache, dest = <root>/theme");
                println!("  ARC_PREPARE_VERBOSE=1 prints full per-icon recolor plan lines");
                std::process::exit(0);
            }
            "--root" | "--cache" | "--dest" => {
                let v = it.next().ok_or_else(|| format!("{} needs a path", a))?;
                let p = PathBuf::from(v);
                match a.as_str() {
                    "--root" => root = p,
                    "--cache" => cache = Some(p),
                    _ => dest = Some(p),
                }
            }
            other => return Err(format!("unknown argument: {}", other)),
        }
    }
    let root = fs::canonicalize(&root).unwrap_or(root);
    let cache = cache.unwrap_or_else(|| root.join("staging").join("theme-cache"));
    let dest = dest.unwrap_or_else(|| root.join("theme"));
    Ok(Args {
        root,
        cache,
        dest,
        force,
        offline,
    })
}

fn run() -> Result<bool, String> {
    let args = parse_args()?;
    println!("ARC-PREPARE root={}", args.root.display());
    println!("ARC-PREPARE cache={}", args.cache.display());
    println!("ARC-PREPARE dest={}", args.dest.display());

    for pack in packs() {
        let data = obtain_archive(&pack, &args.cache, args.force, args.offline)?;
        let out_dir = if pack.dest_sub.is_empty() {
            args.dest.clone()
        } else {
            args.dest.join(pack.dest_sub)
        }
        .join("Windhawk Resources");
        fs::create_dir_all(&out_dir).map_err(|e| format!("create out dir: {}", e))?;
        for dll in DLLS {
            let entry = format!("{}/Windhawk Resources/{}", pack.inner, dll);
            let bytes = zip_entry(&data, &entry)?;
            let out = out_dir.join(dll);
            fs::write(&out, &bytes).map_err(|e| format!("write {}: {}", out.display(), e))?;
            println!(
                "extract  {} -> {}/Windhawk Resources/{} ({} B) sha256={}",
                pack.name,
                if pack.dest_sub.is_empty() { "." } else { pack.dest_sub },
                dll,
                bytes.len(),
                sha::sha256_bytes(&bytes)
            );
        }
    }

    let grey_dir = args.dest.join("Arc Neutral Grey").join("Windhawk Resources");
    let dark_dir = args.dest.join("Arc Dark Grey").join("Windhawk Resources");
    fs::create_dir_all(&dark_dir).map_err(|e| format!("create dark dir: {}", e))?;

    for dll in DLLS {
        let src = grey_dir.join(dll);
        let dst = dark_dir.join(dll);
        let report = recolor::recolor_file(&src, &dst, K, FLOOR)?;
        for line in report.lines() {
            println!("  {}", line);
        }
    }

    println!("");
    println!("Arc Dark Grey vs docs/arc-dark-grey-variant.md:");
    let mut all_match = true;
    for (dll, expected) in DARK_DOC.iter() {
        let p = dark_dir.join(dll);
        let got = sha::sha256_file(&p)?;
        let size = fs::metadata(&p).map_err(|e| format!("stat {}: {}", p.display(), e))?.len();
        let ok = got.eq_ignore_ascii_case(expected);
        if !ok {
            all_match = false;
        }
        println!(
            "  {:<14} {:<8} size={:<10} doc={} actual={}",
            dll,
            if ok { "MATCH" } else { "DIFF" },
            size,
            expected,
            got
        );
    }
    if all_match {
        println!("ARC-PREPARE: PASS (3/3 Arc Dark Grey hashes match docs)");
        Ok(true)
    } else {
        println!("ARC-PREPARE: DIFF (see table above)");
        Ok(false)
    }
}

fn main() {
    match run() {
        Ok(pass) => {
            if !pass {
                std::process::exit(2);
            }
        }
        Err(e) => {
            eprintln!("ARC-PREPARE: ERROR {}", e);
            std::process::exit(1);
        }
    }
}