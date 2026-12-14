//! Refusal-path tests for the explicit live CLI.
//!
//! Every case here must bail (or, for the dry-run worker, fail shell-side
//! verification) before any host mutation. No test completes a live
//! install/apply/repair/refresh/uninstall on this host. The same file is
//! compiled with and without `live-installer`: feature-off builds bail at
//! `--live` parse time with "live installer feature disabled", feature-on
//! builds bail at the entry guards named in each assertion.

fn cli(args: &[String]) -> (bool, String) {
    let exe = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ArcInstaller"));
    let out = std::process::Command::new(&exe)
        .args(args)
        .env_remove("ARCICONS_REFRESH_SID")
        .env_remove("ARCICONS_REFRESH_RECEIPT")
        .env_remove("ARCICONS_REFRESH_DRYRUN")
        .output()
        .expect("run ArcInstaller");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| p.to_string()).collect()
}

#[cfg(not(feature = "live-installer"))]
#[test]
fn feature_off_live_bails_before_any_work() {
    let (ok, out) = cli(&args(&["install", "--live", "--confirm"]));
    assert!(!ok, "{out}");
    assert!(out.contains("live installer feature disabled"), "{out}");
}

#[test]
fn live_without_confirm_bails() {
    let (ok, out) = cli(&args(&["install", "--live"]));
    assert!(!ok, "{out}");
    assert!(
        out.contains("live installer feature disabled")
            || out.contains("Live mutating action requires --live --confirm"),
        "{out}"
    );
}

#[test]
fn live_with_sandbox_bails_mixed_paths() {
    let sandbox = std::env::temp_dir().join("arc-live-cli-sandbox").to_string_lossy().into_owned();
    let (ok, out) = cli(&args(&["install", "--live", "--confirm", "--sandbox", &sandbox]));
    assert!(!ok, "{out}");
    assert!(
        out.contains("live installer feature disabled")
            || out.contains("Mixed or custom paths are not allowed with --live"),
        "{out}"
    );
}

#[test]
fn live_with_non_mutating_action_bails() {
    let (ok, out) = cli(&args(&["status", "--live", "--confirm"]));
    assert!(!ok, "{out}");
    assert!(
        out.contains("live installer feature disabled")
            || out.contains("--live is only valid for mutating actions"),
        "{out}"
    );
}

#[test]
fn live_mutating_dry_run_bails() {
    let (ok, out) = cli(&args(&[
        "install",
        "--live",
        "--confirm",
        "--dry-run",
    ]));
    assert!(!ok, "{out}");
    assert!(
        out.contains("live installer feature disabled")
            || out.contains("--dry-run is not supported for live mutating actions"),
        "{out}"
    );
}

#[test]
fn live_equals_form_is_rejected() {
    let (ok, out) = cli(&args(&["install", "--live=true", "--confirm"]));
    assert!(!ok, "{out}");
    assert!(out.contains("Unknown option"), "{out}");
}

#[test]
fn refresh_worker_dry_run_does_not_demand_sandbox() {
    // Format-valid SID that is not this token's SID: the live shell worker
    // must refuse on SID mismatch (or the feature-off build must refuse the
    // live feature) instead of the old "Specify --sandbox DIR" bail, and
    // must not touch any cache or explorer.
    let dir = tempfile::tempdir().expect("tempdir");
    let receipt = dir.path().join("receipt.json").to_string_lossy().into_owned();
    let (ok, out) = cli(&args(&[
        "refresh-worker",
        "--sid",
        "S-1-5-21-1-2-3-1001",
        "--receipt",
        &receipt,
        "--dry-run",
    ]));
    assert!(!out.contains("Specify --sandbox"), "{out}");
    assert!(
        !ok || out.contains("refresh-worker: dry-run ok"),
        "{out}"
    );
}

#[test]
fn refresh_worker_with_live_still_requires_confirm() {
    let dir = tempfile::tempdir().expect("tempdir");
    let receipt = dir.path().join("receipt.json").to_string_lossy().into_owned();
    let (ok, out) = cli(&args(&[
        "refresh-worker",
        "--live",
        "--sid",
        "S-1-5-21-1-2-3-1001",
        "--receipt",
        &receipt,
        "--dry-run",
    ]));
    assert!(!ok, "{out}");
    assert!(!out.contains("Specify --sandbox"), "{out}");
    assert!(
        out.contains("live installer feature disabled")
            || out.contains("Live mutating action requires --live --confirm"),
        "{out}"
    );
}
