use arc_installer::{
    canonical_variant, color, merge, payload, recorded_settings, resolve_settings, Options,
    Settings, NAMES, VARIANTS,
};
fn theme_imageres(variant: &str) -> anyhow::Result<Vec<u8>> {
    let stock = payload::stock_bytes(NAMES[2])?;
    payload::theme_pe(variant, NAMES[2], &stock)
}

#[test]
fn real_presets_and_controls() -> anyhow::Result<()> {
    // Diff-store design: only 3 variants (9 packs) are embedded; neutral
    // variants need a sidecar pack. Count reflects packs present.
    assert_eq!(payload::verify()?, 15);
    for variant in VARIANTS {
        let mut s = Settings {
            variant: variant.into(),
            ..Default::default()
        };
        let theme = match theme_imageres(variant) {
            Ok(t) => t,
            Err(e) => {
                assert!(format!("{e:#}").contains("pack.xz"), "{variant}: {e:#}");
                continue;
            }
        };
        let original = merge::preview(&theme)?;
        let mut zero = original.clone();
        color::adjust(zero.as_mut(), &s);
        assert!(zero.as_raw() == original.as_raw());
        if !matches!(variant, "arc" | "dark-grey") {
            continue;
        }
        let mut sums = Vec::new();
        for v in [-80, 0, 80] {
            if variant == "arc" {
                s.blue = v
            } else {
                s.dark = v
            }
            let mut adjusted = original.clone();
            color::adjust(adjusted.as_mut(), &s);
            assert!(original
                .pixels()
                .zip(adjusted.pixels())
                .all(|(a, b)| a[3] == b[3]));
            sums.push(
                adjusted
                    .pixels()
                    .map(|p| {
                        p.0[..3]
                            .iter()
                            .map(|x| u64::from(*x) * u64::from(p[3]))
                            .sum::<u64>()
                    })
                    .sum::<u64>(),
            );
        }
        println!("{variant}: {sums:?}");
        assert!(sums[0] < sums[1] && sums[1] < sums[2]);
    }
    Ok(())
}

#[test]
fn isolated_roundtrip() -> anyhow::Result<()> {
    use arc_installer::{live_paths, run};
    use sha2::{Digest, Sha256};
    use std::fs;
    let sandbox = tempfile::tempdir_in(std::env::temp_dir().join("opencode"))?;
    let state = sandbox.path().join("state");
    let resources = sandbox.path().join("resources");
    fs::create_dir(&state)?;
    fs::create_dir(&resources)?;
    let (_, system) = live_paths();
    for name in NAMES {
        fs::write(resources.join(name), fs::read(system.join(name))?)?;
    }
    let hashes = || NAMES.map(|name| Sha256::digest(fs::read(resources.join(name)).unwrap()));
    let original = hashes();
    // Blue adjustments are an explicit arc-preset scenario on the fresh
    // arc default.
    let mut s = Settings {
        variant: "arc".into(),
        ..Default::default()
    };
    let act = |a: &str, s: &Settings| run(a, s, &state, &resources, false);
    println!("{}", act("install", &s)?);
    let stock = hashes();
    assert_ne!(stock, original);
    s.blue = -65;
    println!("{}", act("install", &s)?);
    assert_ne!(hashes(), stock);
    println!("{}", act("verify", &s)?);
    println!("{}", act("revert", &s)?);
    assert_eq!(hashes(), original);
    Ok(())
}

#[test]
fn sandbox_button_actions_run_isolated() -> anyhow::Result<()> {
    use arc_installer::{live_paths, run};
    use std::fs;
    let sandbox = tempfile::tempdir_in(std::env::temp_dir().join("opencode"))?;
    let state = sandbox.path().join("state");
    let resources = sandbox.path().join("resources");
    fs::create_dir(&state)?;
    fs::create_dir(&resources)?;
    let (_, system) = live_paths();
    for name in NAMES {
        fs::copy(system.join(name), resources.join(name))?;
        let mut p = resources.join(name).metadata()?.permissions();
        p.set_readonly(false);
        fs::set_permissions(resources.join(name), p)?;
    }
    let s = Settings {
        variant: "arc".into(),
        blue: -60,
        dark: -60,
        glow: 35,
    };
    // Every GUI sandbox action must reach the real engine and succeed in
    // isolation (merge builds the stage apply/repair need).
    for action in [
        "install",
        "merge",
        "apply",
        "status",
        "verify",
        "refresh",
        "task-on",
        "task-off",
        "refresh-worker",
        "repair",
    ] {
        let out = run(action, &s, &state, &resources, false)?;
        assert!(!out.is_empty(), "{action} produced no output");
        println!("{action}: {out}");
    }
    println!("{}", run("uninstall", &s, &state, &resources, false)?);
    Ok(())
}

#[test]
fn five_canonical_presets_are_loadable() -> anyhow::Result<()> {
    assert_eq!(
        VARIANTS,
        [
            "arc",
            "dark-grey",
            "arc-symbolic",
            "neutral-brown",
            "neutral-grey"
        ]
    );
    assert_eq!(payload::verify()?, 15);
    for variant in payload::EMBEDDED_VARIANTS {
        let preview = merge::preview(&theme_imageres(variant)?)?;
        assert!(
            preview.pixels().any(|p| p[3] > 0),
            "Empty preview: {variant}"
        );
    }
    // Neutrals are embedded too: every variant yields a non-empty preview
    // with no sidecar beside the exe.
    assert_eq!(payload::EMBEDDED_VARIANTS, VARIANTS);
    for variant in VARIANTS {
        let preview = merge::preview(&theme_imageres(variant)?)?;
        assert!(preview.pixels().any(|p| p[3] > 0), "Empty preview: {variant}");
    }
    Ok(())
}

#[test]
fn symbolic_alias_maps_to_canonical_id() -> anyhow::Result<()> {
    assert_eq!(canonical_variant("symbolic")?, "arc-symbolic");
    assert_eq!(canonical_variant("ARC Symbolic")?, "arc-symbolic");
    assert_eq!(canonical_variant("arc-symbolic")?, "arc-symbolic");
    assert!(canonical_variant("bogus").is_err());
    Ok(())
}

#[test]
fn settings_precedence_explicit_recorded_fresh() -> anyhow::Result<()> {
    // Fresh: Vanilla ARC with zero adjustments.
    let fresh = resolve_settings(&Options::default(), None)?;
    assert_eq!(
        fresh,
        Settings {
            variant: "arc".into(),
            blue: 0,
            dark: 0,
            glow: 35
        }
    );

    // Unspecified options reuse the recorded Rust sandbox variant + sliders.
    let recorded = Settings {
        variant: "arc-symbolic".into(),
        blue: 24,
        dark: -13,
        glow: 20,
    };
    assert_eq!(
        resolve_settings(&Options::default(), Some(&recorded))?,
        recorded
    );

    // Explicit options win, per field, and the alias canonicalizes.
    let explicit = Options {
        variant: Some("symbolic".into()),
        blue: Some(7),
        dark: None,
        glow: Some(80),
    };
    let mixed = resolve_settings(&explicit, Some(&recorded))?;
    assert_eq!(mixed.variant, "arc-symbolic");
    assert_eq!(mixed.blue, 7);
    assert_eq!(mixed.dark, -13);
    assert_eq!(mixed.glow, 80);

    let bad = Options {
        blue: Some(101),
        ..Default::default()
    };
    assert!(resolve_settings(&bad, None).is_err());
    let bad_glow = Options {
        glow: Some(101),
        ..Default::default()
    };
    assert!(resolve_settings(&bad_glow, None).is_err());
    Ok(())
}

#[test]
fn recorded_settings_reads_rust_sandbox_state() -> anyhow::Result<()> {
    use serde_json::json;
    let base = std::env::temp_dir().join("opencode");
    std::fs::create_dir_all(&base)?;
    let dir = tempfile::tempdir_in(&base)?;
    std::fs::write(
        dir.path().join("state.json"),
        json!({
            "engine": "rust",
            "version": 1,
            "mode": "installed",
            "variant": "symbolic",
            "blue": 11,
            "dark": -9,
            "glow": 48,
            "files": [],
            "error": ""
        })
        .to_string(),
    )?;
    let got = recorded_settings(dir.path()).expect("recorded sandbox settings");
    assert_eq!(got.variant, "arc-symbolic");
    assert_eq!(got.blue, 11);
    assert_eq!(got.dark, -9);
    assert_eq!(got.glow, 48);
    // Legacy state without glow parses with the default.
    let legacy_dir = tempfile::tempdir_in(&base)?;
    std::fs::write(
        legacy_dir.path().join("state.json"),
        json!({
            "engine": "rust",
            "version": 1,
            "mode": "installed",
            "variant": "arc",
            "blue": 1,
            "dark": 2,
            "files": [],
            "error": ""
        })
        .to_string(),
    )?;
    assert_eq!(recorded_settings(legacy_dir.path()).unwrap().glow, 35);
    assert!(recorded_settings(dir.path().parent().unwrap()).is_none());
    Ok(())
}

#[test]
fn cli_selftest_and_help_expose_canonical_presets() -> anyhow::Result<()> {
    let exe = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ArcInstaller"));
    let selftest = std::process::Command::new(&exe)
        .arg("--selftest")
        .output()?;
    assert!(selftest.status.success(), "{selftest:?}");
    let out = String::from_utf8_lossy(&selftest.stdout);
    // 9 embedded packs (3 variants x 3 names), 3 previews: neutral packs
    // are sidecars and are absent beside the test exe by design.
    assert!(out.contains("15 verified resources, 5 previews"), "{out}");

    let help = std::process::Command::new(&exe).arg("--help").output()?;
    assert!(help.status.success(), "{help:?}");
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("arc-symbolic"), "{text}");
    assert!(text.contains("[--glow N]"), "{text}");
    assert!(text.contains("fresh default is arc (Vanilla ARC)"), "{text}");
    assert!(text.contains("menu"), "{text}");
    Ok(())
}

#[test]
fn recorded_settings_reads_manifest_before_state() -> anyhow::Result<()> {
    use serde_json::json;
    let base = std::env::temp_dir().join("opencode");
    std::fs::create_dir_all(&base)?;
    let dir = tempfile::tempdir_in(&base)?;
    let files: Vec<_> = NAMES
        .iter()
        .map(|name| {
            json!({
                "name": name,
                "stage": format!("stage/{name}"),
                "originalSha256": "0".repeat(64),
                "mergedSha256": "0".repeat(64),
                "mergedSize": 1
            })
        })
        .collect();
    std::fs::write(
        dir.path().join("installed-manifest.json"),
        json!({
            "engine": "rust",
            "version": 1,
            "variant": "symbolic",
            "blue": 3,
            "dark": -4,
            "glow": 73,
            "files": files
        })
        .to_string(),
    )?;
    let got = recorded_settings(dir.path()).expect("recorded manifest settings");
    assert_eq!(got.variant, "arc-symbolic");
    assert_eq!(got.blue, 3);
    assert_eq!(got.dark, -4);
    assert_eq!(got.glow, 73);
    Ok(())
}

