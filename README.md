<p align="center">
  <img src="assets/icon.svg" width="120" height="120" alt="ArcInstaller icon" />
</p>
<h1 align="center">ArcInstaller</h1>
<p align="center"><strong>Install, remove, and repair the ARC icon theme on Windows 10 and 11.</strong></p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Windows--64bit-2b3137?logo=Windows&logoColor=white" alt="Platform" />
  <img src="https://img.shields.io/badge/variants-5-brightgreen" alt="5 variants" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green" alt="MIT" /></a>
</p>

<p align="center">
  <img src="docs/screenshots/rust-main.png" width="520" alt="The ArcInstaller main window as the shipped exe opens it." />
</p>

## Why ArcInstaller

Installing the ARC icon theme on Windows means replacing protected files in the system resources directory. Doing that by hand is easy to get wrong, and a bad replace leaves the shell with broken icons.

- **One portable exe.** No package manager, no installer framework, no runtime to fetch. The theme payload is embedded in the exe.
- **Pinned payloads.** The upstream packs are checked against SHA-256 before anything is merged.
- **Safe by default.** Install, remove and repair keep a pristine copy of the stock files. Repair refuses an unknown payload instead of overwriting it.
- **Icons update at once.** Every live change refreshes the icon cache and restarts Explorer for you, so the new icons show immediately with no second step.

## Install

Download `ArcInstaller.exe` from the [latest release](https://github.com/nathwn12/arc-installer/releases/latest) and run it. One portable exe; its manifest requires Administrator, so Windows asks once at launch. Running it with no arguments opens the window.

To install the theme from the command line, name the action first and confirm the live write:

```powershell
.\ArcInstaller.exe install --live --confirm --variant neutral-brown
```

The default build is the live installer (`live-installer` feature), so `--live --confirm` writes to this PC for real. The install captures the pristine stock payloads on a fresh machine, merges the chosen variant, records the install, refreshes the icon cache, restarts Explorer, and verifies the result.

### Build it yourself

The shipping product is the Rust exe in `src\main.rs`. Build it with Cargo:

```powershell
git clone https://github.com/nathwn12/arc-installer.git
cd arc-installer
cargo build --release
```

A Rust toolchain is required to build; that is the only build requirement. The theme payload is already embedded in the repository (`assets\payload.xz`) with no fetch step and no PowerShell or .NET build involved, and an install needs no network. The result is `target\release\ArcInstaller.exe`. To pin an exact release, check out that release's tag before building; the released versions and their dates are the headings in [CHANGELOG.md](CHANGELOG.md).

## Use it

Run `ArcInstaller.exe` with no arguments and the window opens:

- **Install ARC** (primary) installs the selected theme, records the install, then refreshes the icon cache and restarts Explorer so the icons change at once. Pick a theme in the list and set the brightness slider (and the Glow slider under it, which adds a halo behind the icons) first; the preview shows the result before anything is written.
- **Restore original icons** appears after an install. It puts the stock Windows payloads back and removes ARC.
- **Advanced** holds the rest: *Check status* and *Verify* (read-only diagnostics), *Refresh icons*, recovery (*Revert*, *Repair*, *Uninstall*), and preview-only tinkering buttons that change nothing on this PC.
- A failure is never silent: the status line turns red and the first error is shown, so a refusal is never mistaken for success.

Remove the theme with one command. It puts the stock Windows payloads back, refreshes every logged-on profile, and verifies the original state:

```powershell
.\ArcInstaller.exe uninstall --live --confirm
```

If the icons look unchanged, the shell kept its old cache for a user who is signed out: sign that user in and run `refresh --live --confirm`, or sign out and back in. [The repair manual](docs/REPAIR-MANUAL.md) carries the recovery ladder and the rest of the failure modes.

## Configure it

Variant ids for `--variant`; `arc` (Vanilla ARC) is the default:

| `--variant` | Name | Source |
| --- | --- | --- |
| `arc` | ARC | niivu's upstream ARC pack |
| `dark-grey` | Arc Dark Grey | derived locally from Arc Neutral Grey |
| `arc-symbolic` | ARC Symbolic | niivu's upstream symbolic pack |
| `neutral-brown` | Arc Neutral Brown | niivu's upstream pack |
| `neutral-grey` | Arc Neutral Grey | niivu's upstream pack |

`dark-grey` is a complete variant: all three payloads are recolored, one factor per icon group, with a group luminance floor of 64. The derivation and the measured hashes are in [docs/arc-dark-grey-variant.md](docs/arc-dark-grey-variant.md).

| Option | Effect |
| --- | --- |
| `ACTION` | `install`, `apply`, `merge`, `repair`, `uninstall`, `revert`, `verify`, `status`, `refresh`, `task-on`, `task-off`, or `refresh-worker` (positional, first argument) |
| `--variant` | Variant id; default `arc` |
| `--blue`, `--dark` | Brightness adjustment, -100 to 100; the GUI exposes one brightness slider, -100 darker, 0 original, +100 brighter |
| `--glow` | Halo strength behind icons, 0 (off) to 100 (strongest); default 35, independent of brightness |
| `--live --confirm` | Required together for any action that writes to this PC; without them an action runs on a copy only |

One recipe — install directly with a brighter arc, then switch back:

```powershell
.\ArcInstaller.exe install --live --confirm --variant arc-symbolic --dark 20
.\ArcInstaller.exe install --live --confirm --variant arc
```

`status` and `verify` are read-only: use the GUI's Advanced diagnostics, or pass `--sandbox DIR` to run them against a copy on the command line.

Every verb runs through the same exe: `install`, `uninstall` and `status` are the normal path, while `repair`, `refresh`, `merge`, `apply`, `revert`, `task-on` and `task-off` are for recovery and diagnostics. Each is documented under [Commands](docs/REPAIR-MANUAL.md#commands) in the repair manual, along with the files the tool owns.

## Requirements

- Windows 10 or 11, x64.
- Administrator rights. The exe manifest requires elevation in the default (live-installer) build.
- A Rust toolchain, only if you build from source. Running the released exe needs nothing extra: no PowerShell, no .NET, no network.

### Known limits

- Windows 10 needs all three payloads. A Windows 10 build that ships no `imagesp1.dll.mun` cannot install: capture stops with `imagesp1.dll.mun not found`. Windows 11 x64 English is the tested target; every other build is unverified.
- English theme resources only: a theme icon missing from the stock payload is added as language 1033, so a non-English Windows may keep some stock glyphs.
- A Windows Update that replaces a payload blocks a reinstall until a rebase or re-merge, and `install` and `repair` refuse an unknown payload rather than overwriting it. Do not run `revert` or `uninstall` before that rebase: both put the pre-update originals back and roll the update back.
- A hard crash or power loss mid-apply can leave a payload missing and the `SystemResources` directory ACL granted to Administrators. `apply.journal.jsonl` names the last operation in flight, and recovery is uninstall, then install.
- Uninstall restores new files copied from `originals\`, not the original WinSxS hardlinks, and leaves the auto-repair scheduled task and `%ProgramData%\ArcIcons` behind.
- No ARM64 build.

## Development

The root `VERSION` file is the single version cell; it matches the newest released heading in [CHANGELOG.md](CHANGELOG.md) and that release's `v`-prefixed tag. Build and test with Cargo — both feature configurations must pass:

```powershell
cargo build --release
cargo test
cargo test --no-default-features
```

`cargo test` runs the default live-installer build; `cargo test --no-default-features` runs the sandbox-only build, whose manifest stays `asInvoker` so previews never prompt for UAC. The theme payload ships embedded in the repository, so a clone builds with no fetch step.

Prove the built artefact with the embedded self-check; exit 0 means every payload resource verifies and every variant preview renders:

```powershell
.\target\release\ArcInstaller.exe --selftest
```

The remaining host checks need a built exe, an installed host or elevation; their exact commands and prerequisites are in [AGENTS.md](AGENTS.md#checks).

## Status

**Tested.** Both Cargo test configurations pass, and the live install and uninstall lifecycle is proven on Windows 11.

## License

MIT — see [LICENSE](LICENSE) for the full text.

## Links

- [Issues](https://github.com/nathwn12/arc-installer/issues)
- [Releases](https://github.com/nathwn12/arc-installer/releases)
- [Repair manual](docs/REPAIR-MANUAL.md)
- [Install map](docs/WHERE-IT-LIVES.md)
- [Arc Dark Grey derivation](docs/arc-dark-grey-variant.md)
- [Upstream theme packs](https://github.com/niivu/resource-redirect-icon-themes)
- [MIT licence](LICENSE)

<p align="center"><sub>Built by nathwn12</sub></p>
