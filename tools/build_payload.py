#!/usr/bin/env python3
"""Build the diff-from-stock LZMA payload store for ArcInstaller.

Embedded blob: assets/payload.xz (arc, dark-grey, arc-symbolic overrides)
plus assets/payload_index.bin. Sidecars assets/pack-neutral-brown.xz and
assets/pack-neutral-grey.xz use: u64le index_len || index || xz blob.

Index format: magic b'ARCX1', u32le count, entries
{u8 variant_idx, u8 name_idx, u8 kind, u32le id, u32le lang, u64le off, u64le len}
Offsets are into the decompressed concatenation of override datas.
Override = theme RT_ICON bytes differ from pinned stock at same
(type,id,lang) or absent in stock. Every RT_GROUP_ICON is always kept.
"""
import hashlib, lzma, struct, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VARIANTS = ["arc", "dark-grey", "arc-symbolic", "neutral-brown", "neutral-grey"]
NAMES = ["zipfldr.dll.mun", "imagesp1.dll.mun", "imageres.dll.mun"]
EMBEDDED = {"arc", "dark-grey", "arc-symbolic", "neutral-brown", "neutral-grey"}
RT_ICON, RT_GROUP = 3, 14

def sha(b): return hashlib.sha256(b).hexdigest()

def u16(b,o): return struct.unpack_from("<H", b, o)[0]
def u32(b,o): return struct.unpack_from("<I", b, o)[0]

def resources(b):
    if b[:2] != b"MZ": raise ValueError("not MZ")
    lf = u32(b, 0x3C)
    if b[lf:lf+4] != b"PE\0\0": raise ValueError("no PE")
    nsec, optsz = u16(b, lf+6), u16(b, lf+20)
    opt = lf+24
    magic = u16(b, opt)
    dd = opt + (112 if magic == 0x20B else 96)
    res_rva, res_size = u32(b, dd+16), u32(b, dd+20)
    secs = []
    sh = opt+optsz
    for i in range(nsec):
        o = sh+i*40
        secs.append((u32(b,o+12), u32(b,o+8), u32(b,o+16), u32(b,o+20)))
    def rva_off(rva, ln):
        for va, vs, rs, rp in secs:
            span = max(vs, rs)
            if va <= rva < va+span:
                off = rp + (rva-va)
                if off+ln > len(b): raise ValueError("oob")
                return off
        raise ValueError("rva")
    base = rva_off(res_rva, res_size)
    def entries(off_rel):
        off = base+off_rel
        n = u16(b,off+12)+u16(b,off+14)
        return [(u32(b,off+16+i*8), u32(b,off+20+i*8)) for i in range(n)]
    def form(name):
        if not name & 0x80000000: return (True, name & 0xFFFF)
        p = base+(name & 0x7FFFFFFF)
        ln = u16(b,p)
        s = "".join(chr(u16(b,p+2+i*2)) for i in range(ln))
        return (False, s)
    out = []
    for tname, tod in entries(0):
        if not tod & 0x80000000: continue
        tis, tf = form(tname)
        for nname, nod in entries(tod & 0x7FFFFFFF):
            if not nod & 0x80000000: continue
            nis, nf = form(nname)
            for lname, lod in entries(nod & 0x7FFFFFFF):
                if lod & 0x80000000: continue
                de = base+(lod & 0x7FFFFFFF)
                drva, size = u32(b,de), u32(b,de+4)
                off = rva_off(drva, size)
                out.append((3 if tf=="#3" else 14 if tf=="#14" else tf,
                            tis, tf, nis, nf, lname & 0xFFFF, b[off:off+size]))
    return out

def theme_path(variant, name):
    folder = {"arc": "", "dark-grey": "Arc Dark Grey", "arc-symbolic": "ARC Symbolic",
              "neutral-brown": "Arc Neutral Brown", "neutral-grey": "Arc Neutral Grey"}[variant]
    base = ROOT/"theme"/folder/"Windhawk Resources" if folder else ROOT/"theme"/"Windhawk Resources"
    return base/(name[:-4] if name.endswith(".mun") else name)

def main():
    # verify theme hashes
    for line in (ROOT/"assets/theme.sha256").read_text().splitlines():
        if not line.strip(): continue
        digest, rel = line.split("  ", 1)
        data = (ROOT/"theme"/rel).read_bytes()
        assert sha(data) == digest, f"theme hash mismatch {rel}"
    # pin stock from this machine
    stockdir = ROOT/"assets/stock"; stockdir.mkdir(parents=True, exist_ok=True)
    import platform
    lines = [f"# pinned stock; source OS build 26300 (10.0.26300); python platform={platform.platform()}"]
    stock_res = {}
    for name in NAMES:
        src = Path(r"C:\Windows\SystemResources")/name
        data = src.read_bytes()
        (stockdir/name).write_bytes(data)
        lines.append(f"{sha(data)}  {name}")
        stock_res[name] = resources(data)
        print(f"stock {name}: {len(data)} bytes, {len(stock_res[name])} resources")
    (ROOT/"assets/stock.sha256").write_text("\n".join(lines)+"\n")

    def collect(variants):
        items = []  # (vidx,nidx,kind,id,lang,data)
        for v in variants:
            vi = VARIANTS.index(v)
            for ni, name in enumerate(NAMES):
                theme = theme_path(v, name).read_bytes()
                tres = resources(theme)
                smap = {}
                for (kind,tis,tf,nis,nf,lang,data) in stock_res[name]:
                    smap[(kind,nf,lang)] = data
                for (kind,tis,tf,nis,nf,lang,data) in tres:
                    if kind == RT_GROUP:
                        items.append((vi,ni,kind,nf,lang,data))
                    elif kind == RT_ICON:
                        if smap.get((kind,nf,lang)) != data:
                            items.append((vi,ni,kind,nf,lang,data))
        def keyf(it):
            vidx,nidx,kind,nf,lang,_ = it
            nid = int(nf[1:]) if isinstance(nf,str) and nf.startswith("#") else 0
            return (vidx,nidx,kind,nid,0 if isinstance(nf,str) and nf.startswith("#") else 1,lang)
        items.sort(key=keyf)
        return items

    def build(items):
        concat = bytearray(); ents = []  # (entry_tuple, name_bytes_or_None)
        for vi,ni,kind,nf,lang,data in items:
            if not isinstance(nf, str):
                nid, nb = int(nf), None  # integer resource name
            elif nf.startswith("#"):
                nid, nb = int(nf[1:]), None
            else:
                # Named resource (e.g. SHIDI_FLIP3D groups): sentinel id,
                # name follows the fixed entry as u16le len + utf8 bytes.
                nid, nb = 0xFFFFFFFF, str(nf).encode("utf-8")
            ents.append(((vi,ni,kind,nid,lang,len(concat),len(data)), nb))
            concat += data
        idx = bytearray(b"ARCX1"); idx += struct.pack("<I", len(ents))
        for e, nb in ents:
            idx += struct.pack("<BBBIIQQ", *e)
            if nb is not None:
                idx += struct.pack("<H", len(nb)) + nb
        xz = lzma.compress(bytes(concat), format=lzma.FORMAT_XZ, preset=9)
        return bytes(idx), xz, bytes(concat)

    emb = collect(sorted(EMBEDDED, key=VARIANTS.index))
    idx, xz, concat = build(emb)
    (ROOT/"assets/payload_index.bin").write_bytes(idx)
    (ROOT/"assets/payload.xz").write_bytes(xz)
    print(f"embedded: {len(emb)} overrides, raw concat {len(concat)}, index {len(idx)}, xz {len(xz)}")
    assert lzma.decompress(xz) == concat, "xz roundtrip mismatch"
    if len(xz) > 3500000:
        print("GATE FAIL: embedded xz over 3500000", file=sys.stderr); sys.exit(3)
    for v in ["neutral-brown","neutral-grey"]:
        items = collect([v]); sidx, sxz, sconcat = build(items)
        out = ROOT/f"assets/pack-{v}.xz"
        out.write_bytes(struct.pack("<Q", len(sidx)) + sidx + sxz)
        assert lzma.decompress(sxz) == sconcat
        print(f"sidecar-compat {v}: {len(items)} overrides, xz {len(sxz)}, file {out.stat().st_size}")
    print("OK")

if __name__ == "__main__":
    main()
