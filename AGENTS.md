# AGENTS.md

ArcInstaller puts the ARC icon theme on Windows 10/11 x64 by replacing three merged payloads in the live SystemResources directory (`%SystemRoot%\SystemResources`; exact path and ACL mechanism in [docs/REPAIR-MANUAL.md](docs/REPAIR-MANUAL.md)), and puts the stock payloads back on revert. The shipping product is the Rust exe (`src\main.rs` → `arc_installer::entry()` in `src\lib.rs`, built with Cargo; theme payload embedded from committed `assets\`). The C# WinForms exe (`src\ArcInstaller.cs`) and the PowerShell tree (`ARC-Icons.ps1`, `scripts\`, `bin\`) are the legacy OG product: kept for reference, not built by Cargo, and not where new work goes.

## Build

- `cargo build --release` is the build. A Rust toolchain is required; nothing else — no fetch step, no PowerShell, no .NET. The payload (`assets\payload.xz`, `assets\payload_index.bin`) is committed and copied into `OUT_DIR` by `build.rs` for `include_bytes!`; regenerate it only with `tools\build_payload.py`.
- The default feature config is `live-installer` (Cargo `[features] default = ["live-installer"]`): the manifest keeps `requireAdministrator`, and `--live --confirm` writes to this PC. `cargo build --release --no-default-features` is the sandbox-only build: `build.rs` swaps the manifest to `asInvoker` so previews never prompt for UAC, and live actions bail with `live installer feature disabled`. Keep that swap logic; do not hardcode the level in `src\app.manifest`.
- `build.rs` asserts `VERSION` equals `CARGO_PKG_VERSION`, sets the exe version resources (`FileVersion`/`ProductVersion` = `<VERSION>.0`, `FileDescription`/`ProductName` = `ArcInstaller`) via winresource `.set(...)`, and embeds `src\app.manifest` (assemblyIdentity `nathwn12.ArcInstaller` version `1.0.0.0`). The root `VERSION` file is the one version cell: it must equal the newest released `CHANGELOG.md` heading and that release's `v`-prefixed tag.
- Legacy OG build (reference only): `pwsh -File .\scripts\fetch-theme.ps1` then `powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build.ps1` produced `dist\ArcInstaller.exe` from `src\ArcInstaller.cs`. `theme\`, `staging\` and `dist\` are gitignored, but untracked does not mean disposable: `theme\` costs a network fetch to rebuild.

## Checks

- `cargo test` (default config) and `cargo test --no-default-features` (sandbox config) must both pass. `cargo check` in both configs must stay at zero warnings; fix warnings at the root (cfg-gate feature-only code), never by deleting behavior.
- `ArcInstaller --selftest` verifies every embedded payload resource and renders every variant preview; exit 0 is the artefact gate. The default build's manifest is `requireAdministrator`, so run it elevated. From PowerShell 7, `&` returns before this GUI-subsystem exe finishes and `$LASTEXITCODE` stays empty: use `Start-Process -Wait -PassThru` and read `.ExitCode`.
- Legacy OG checks (PowerShell `tests\` scripts such as `Test-ActionParity.ps1`, `Test-VariantParity.ps1`, `Test-DefaultIconVariant.ps1`, and `scripts\verify.ps1` against the installed host) cover the C#/PowerShell product only. They are not gates for Rust changes; do not run them as proof the Rust exe works.

## Live-install safety

- Live writes happen only through the Rust exe: CLI `install --live --confirm` (and the other mutating actions), or the GUI's **Install ARC** confirm. Every live change then refreshes the shell icon cache and restarts Explorer inside the same run (`src\lib.rs` `run()`), as the logged-on user — never an elevated Explorer. Treat a live run as host-mutating acceptance, never as a test; recover with `uninstall` or `revert`.
- `security::preflight` runs before any live path is touched. `%ProgramData%\ArcIcons\originals` is the only pristine copy; never edit or delete it. Never force a stale merge over a payload replaced by Windows Update: the tool refuses an unknown payload by design — re-merge instead (see `docs\REPAIR-MANUAL.md`).
- Descriptor verification compares ACE sets, not SDDL strings (`src\security.rs`); keep it semantic when touching ACL code.

## Architecture

- `src\main.rs` is a thin `#![windows_subsystem = "windows"]` shim over `src\lib.rs`. `entry()` parses the positional CLI (`ACTION [--variant ID] [--blue N] [--dark N] [--live --confirm] [--sandbox DIR] ...`), opens the GUI with no args, and dispatches: shell actions (`refresh`, `task-on`, `task-off`, `refresh-worker`) to `src\shell.rs`, install actions to `src\install.rs` with automatic cache refresh + Explorer restart after every live change.
- `VARIANTS` lives once in `src\lib.rs` (`arc`, `dark-grey`, `arc-symbolic`, `neutral-brown`, `neutral-grey`); fresh default is `arc` (Vanilla ARC). Brightness is one slider (-100..100) in the GUI (`src\ui.rs`), applied with AMOLED glow over PNG/Dib32 resources in `src\color.rs`. The GUI is Rune on a lean explicit feature set (see `Cargo.toml`): one **Install ARC** action, **Restore original icons** when installed, and Advanced holding diagnostics, recovery and preview-only tinkering. The slider is Tab-focusable and steps by keyboard (`El::on_step`); theme builds report per-payload/icon progress over `crate::Job` and honour its cooperative cancel flag during the build only, before anything is promoted or applied.
- `src\payload.rs` reads the embedded payload; `src\merge.rs` merges variants into the three `.mun` payloads (`zipfldr.dll.mun`, `imagesp1.dll.mun`, `imageres.dll.mun`); `src\png.rs` encodes previews. Sandbox runs are confined to sibling `state`/`resources` folders under `%TEMP%\opencode`.
- Legacy OG architecture (reference): `src\ArcInstaller.cs` was the whole WinForms app wrapping a PowerShell payload extracted to `%ProgramData%\ArcIcons`; `ARC-Icons.ps1` was the action controller over `scripts\`/`bin\` helpers. The variant table was duplicated three times there; in Rust it exists once.

## Docs

- `README.md` is user-facing and ends in the house footer; leave the footer alone. It documents the Rust exe only.
- `docs\REPAIR-MANUAL.md` is the measured mechanism and recovery ladder; `docs\WHERE-IT-LIVES.md` maps the install root; `docs\arc-dark-grey-variant.md` is the recolor proof. Some manual sections still describe the OG PowerShell commands — update them when you touch the mechanism they describe.
