<p align="center">
  <img src="docs/screenshots/rust-main.png" width="520" alt="The ArcInstaller main window." />
</p>

<h1 align="center">ArcInstaller</h1>

<p align="center"><strong>Install, remove, and repair the ARC icon theme on Windows 10 and 11 — one portable exe with the theme payload embedded, no runtime or network needed to run it.</strong></p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green" alt="MIT licence" /></a>
  <img src="https://img.shields.io/badge/language-Rust-orange?logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/platform-Windows%2010%2F11-2b3137?logo=windows&logoColor=white" alt="Windows 10 and 11" />
  <a href="https://github.com/nathwn12/arc-installer/actions/workflows/ci.yml"><img src="https://github.com/nathwn12/arc-installer/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
</p>

<p align="center"><a href="#quick-start">Quick Start</a> · <a href="#why-arcinstaller">Why</a> · <a href="#features">Features</a> · <a href="#how-it-works">How it works</a> · <a href="#usage">Usage</a> · <a href="#requirements">Requirements</a> · <a href="#development">Development</a> · <a href="#troubleshooting">Troubleshooting</a> · <a href="#license">License</a></p>

## Quick Start

Download `ArcInstaller.exe` from the [latest release](https://github.com/nathwn12/arc-installer/releases/latest) and run it. Administrator rights are required, so Windows asks once at launch. With no arguments the window opens:

1. Pick a **variant** and set the **brightness** slider.
2. Choose **Install ARC**.
3. To undo, choose **Restore original icons**.

From the command line, a live write needs both flags together:

```powershell
.\ArcInstaller.exe install --live --confirm --variant neutral-brown
.\ArcInstaller.exe uninstall --live --confirm
```

Prove a built artefact verifies before trusting it:

```powershell
.\target\release\ArcInstaller.exe --selftest
```

Exit 0 means every payload verifies and every variant preview renders.

## Why ArcInstaller

| Problem | Solution |
| --- | --- |
| Stock Windows icons, with no easy themed swap | One portable exe: pick a variant, adjust brightness, click **Install ARC** |
| Theme tools that need a runtime, downloads, or a separate installer | Theme payload is embedded; no runtime or network needed to run it |
| A bad apply with no way back | Pristine stock files are kept, **Restore original icons** puts them back, and an unknown live payload is refused rather than overwritten |
| Manually refreshing icons and restarting Explorer after every change | Every live change refreshes the icon cache and restarts Explorer in the same run |

## Features

- **Five variants:** `arc` (default), `dark-grey`, `arc-symbolic`, `neutral-brown`, `neutral-grey`.
- **Brightness adjustment:** `--blue` / `--dark`, from -100 to 100, or the slider in the window.
- **Full lifecycle:** install, apply, merge, repair, uninstall, revert, verify, status, refresh.
- **Scheduled auto-repair:** `task-on` / `task-off` / `refresh-worker` manage the background refresh task.
- **Guarded live writes:** `--live --confirm` are required together for any action that writes to this PC.
- **Diagnostics:** the **Advanced** panel holds read-only diagnostics and recovery actions.

## How it works

- The theme payload is committed (`assets\payload.xz`), so a clone builds with no fetch step and the shipped exe carries everything it needs.
- Install, remove and repair keep a pristine copy of the stock files; an unknown live payload is refused rather than overwritten.
- Every live change refreshes the icon cache and restarts Explorer in the same run.
- See the [repair manual](docs/REPAIR-MANUAL.md) for the recovery ladder and failure modes, and [WHERE-IT-LIVES.md](docs/WHERE-IT-LIVES.md) for the files the tool owns.

## Usage

| Option | Effect |
| --- | --- |
| `ACTION` | `install`, `apply`, `merge`, `repair`, `uninstall`, `revert`, `verify`, `status`, `refresh`, `task-on`, `task-off`, `refresh-worker` (first argument) |
| `--variant` | `arc` (default), `dark-grey`, `arc-symbolic`, `neutral-brown`, `neutral-grey` |
| `--blue`, `--dark` | Brightness adjustment, -100 to 100 |
| `--live --confirm` | Required together for any action that writes to this PC |
| `--dry-run` | Preview a mutating action without writing |
| `--selftest` | Verify every payload and render every variant preview |
| `--help` | Print the usage text |

GUI first: launch with no arguments, pick a variant, set the brightness slider, then choose **Install ARC**. After an install, **Restore original icons** puts the stock icons back.

## Requirements

- Windows 10 or 11, x64. No ARM64 build.
- A Windows 10 build without `imagesp1.dll.mun` cannot install. English theme resources only; non-English Windows may keep some stock glyphs.
- A Windows Update that replaces a payload blocks reinstall until a rebase or re-merge. Do not run `revert` or `uninstall` before that rebase: both roll the update back.
- An interrupted apply can leave a payload missing; `apply.journal.jsonl` names the last operation, and recovery is uninstall, then install.
- Uninstall restores new files copied from `originals\`, not the original hardlinks, and leaves the auto-repair scheduled task and `%ProgramData%\ArcIcons` behind.

## Development

A Rust toolchain is required to build; that is the only build requirement.

```powershell
git clone https://github.com/nathwn12/arc-installer.git
cd arc-installer
cargo build --release
cargo test
cargo test --no-default-features
```

> **Optional — Whizzler:** `whizzler build --release` also works and is verified here; whizzler is a drop-in cargo replacement (same `Cargo.toml`/`Cargo.lock`, with per-build revert via `--codegen llvm` or plain `cargo`).

The result is `target\release\ArcInstaller.exe`. Prove the artefact with `.\target\release\ArcInstaller.exe --selftest` (exit 0 means every payload verifies and every variant preview renders).

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| Reinstall is blocked after a Windows Update | Wait for a rebase or re-merge; do not run `revert` or `uninstall` first, both roll the update back |
| An apply was interrupted and a payload is missing | Check `apply.journal.jsonl` for the last operation, then uninstall and install again |
| Some stock glyphs remain on non-English Windows | Expected: English theme resources only |
| Live command refuses to run | Live writes need `--live --confirm` together, plus administrator rights |

## License

MIT. See [LICENSE](LICENSE).

## Status

**Unverified** — as-is, use at your own risk.

## Links

- [Issues](https://github.com/nathwn12/arc-installer/issues)
- [Releases](https://github.com/nathwn12/arc-installer/releases)
- [Repair manual](docs/REPAIR-MANUAL.md)
- [MIT licence](LICENSE)