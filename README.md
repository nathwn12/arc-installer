# ArcInstaller

Install, remove, and repair the ARC icon theme on Windows 10 and 11. One portable exe with the theme payload embedded; no runtime or network needed to run it.

<p align="center">
  <img src="docs/screenshots/rust-main.png" width="520" alt="The ArcInstaller main window." />
</p>

## Install

Download `ArcInstaller.exe` from the [latest release](https://github.com/nathwn12/arc-installer/releases/latest) and run it (Administrator rights are required, so Windows asks once at launch). With no arguments the window opens: pick a variant, set the brightness slider, then choose **Install ARC**. After an install, **Restore original icons** puts the stock icons back. **Advanced** holds read-only diagnostics and recovery actions.

From the command line, a live write needs both flags:

```powershell
.\ArcInstaller.exe install --live --confirm --variant neutral-brown
.\ArcInstaller.exe uninstall --live --confirm
```

| Option | Effect |
| --- | --- |
| `ACTION` | `install`, `apply`, `merge`, `repair`, `uninstall`, `revert`, `verify`, `status`, `refresh`, `task-on`, `task-off`, `refresh-worker` (first argument) |
| `--variant` | `arc` (default), `dark-grey`, `arc-symbolic`, `neutral-brown`, `neutral-grey` |
| `--blue`, `--dark` | Brightness adjustment, -100 to 100 |
| `--live --confirm` | Required together for any action that writes to this PC |

Every live change refreshes the icon cache and restarts Explorer in the same run. Install, remove and repair keep a pristine copy of the stock files, and an unknown live payload is refused rather than overwritten.

See the [repair manual](docs/REPAIR-MANUAL.md) for the recovery ladder and failure modes, and [WHERE-IT-LIVES.md](docs/WHERE-IT-LIVES.md) for the files the tool owns.

## Requirements

- Windows 10 or 11, x64. No ARM64 build.
- A Windows 10 build without `imagesp1.dll.mun` cannot install. English theme resources only; non-English Windows may keep some stock glyphs.
- A Windows Update that replaces a payload blocks reinstall until a rebase or re-merge. Do not run `revert` or `uninstall` before that rebase: both roll the update back.
- An interrupted apply can leave a payload missing; `apply.journal.jsonl` names the last operation, and recovery is uninstall, then install.
- Uninstall restores new files copied from `originals\`, not the original hardlinks, and leaves the auto-repair scheduled task and `%ProgramData%\ArcIcons` behind.

## Development

```powershell
git clone https://github.com/nathwn12/arc-installer.git
cd arc-installer
cargo build --release
cargo test
cargo test --no-default-features
```

A Rust toolchain is required to build; that is the only build requirement. The payload is committed (`assets\payload.xz`), so a clone builds with no fetch step. The result is `target\release\ArcInstaller.exe`. Prove the artefact with `.\target\release\ArcInstaller.exe --selftest` (exit 0 means every payload verifies and every variant preview renders).

## Status

**Unverified** — as-is, use at your own risk.

## Links

- [Issues](https://github.com/nathwn12/arc-installer/issues)
- [Releases](https://github.com/nathwn12/arc-installer/releases)
- [Repair manual](docs/REPAIR-MANUAL.md)
- [MIT licence](LICENSE)
