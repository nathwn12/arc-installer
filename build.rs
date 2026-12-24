use std::{env, fs, path::PathBuf};
fn main() {
    let version = include_str!("VERSION").trim();
    assert_eq!(
        version,
        env!("CARGO_PKG_VERSION"),
        "sync Cargo.toml with VERSION"
    );
    for path in [
        "VERSION",
        "icon/ArcInstaller.ico",
        "src/app.manifest",
        "assets/theme.sha256",
        "assets/payload.xz",
        "assets/payload_index.bin",
        "assets/stock.sha256",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    let raw_manifest = include_str!("src/app.manifest");
    let manifest = if env::var_os("CARGO_FEATURE_LIVE_INSTALLER").is_some() {
        raw_manifest.to_string()
    } else {
        raw_manifest.replace("requireAdministrator", "asInvoker")
    };
    let file_version = format!("{version}.0");
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("icon/ArcInstaller.ico")
        .set_manifest(&manifest)
        .set("FileVersion", &file_version)
        .set("ProductVersion", &file_version)
        .set("FileDescription", "ArcInstaller")
        .set("ProductName", "ArcInstaller");
    resource
        .compile()
        .expect("Windows SDK resource compiler");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for name in ["payload.xz", "payload_index.bin"] {
        let src = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("assets")
            .join(name);
        assert!(src.exists(), "missing {src:?}; run tools/build_payload.py");
        fs::copy(&src, out.join(name)).expect("copy payload asset");
    }
}
