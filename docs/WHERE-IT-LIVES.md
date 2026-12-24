# Where the tooling lives

`ArcInstaller.exe` is self-contained. It keeps its state under `%ProgramData%\ArcIcons`. Nothing else is installed and no registry key is written.

| Path | Role |
| --- | --- |
| `%ProgramData%\ArcIcons` | Install root: `theme\`, `originals\`, `state.json`, `installed-manifest.json`, `logs\` |
| `%ProgramData%\ArcIcons\originals` | Pristine payloads captured before the first write. **This is what revert restores — never edit or delete it.** |
| `%ProgramData%\ArcIcons\state.json` | Live install state: `installed`, `original`, `partial` or `drifted` |
| `%ProgramData%\ArcIcons\installed-manifest.json` | Per-file record of what was merged, plus variant provenance |
| `%ProgramData%\ArcIcons\logs` | Apply and restore journals, plus per-user refresh receipts |

The files it changes are `%SystemRoot%\SystemResources\imageres.dll.mun`, `imagesp1.dll.mun` and `zipfldr.dll.mun`. Ownership stays `NT SERVICE\TrustedInstaller`; the WinSxS component-store copies are never modified. See [REPAIR-MANUAL.md](REPAIR-MANUAL.md) for the mechanism and recovery commands.
