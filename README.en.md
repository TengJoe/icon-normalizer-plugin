<div align="center">

<img src="extension/icons/icon-normalizer-symbolic.svg" alt="Icon Normalizer project mark" width="56" height="56">

# Icon Normalizer

**Consistent icon coverage. Original design preserved.**

Icon normalization, custom profiles, and automatic maintenance for GNOME.

[![Release 1.3.11](https://img.shields.io/badge/release-1.3.11-3584e4?style=flat-square)](https://github.com/TengJoe/icon-normalizer-plugin/releases/tag/v1.3.11)
[![Verified GNOME Shell 51](https://img.shields.io/badge/GNOME_Shell-51-4a86cf?style=flat-square)](#compatibility-and-dependencies)
[![Chinese / English](https://img.shields.io/badge/UI-Chinese%20%2F%20English-813e9e?style=flat-square)](README.md)
[![GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-77767b?style=flat-square)](LICENSE)


</div>

**In one sentence:** icons in the dock and the app grid come from different design systems, so some hug the edges while others carry a lot of padding. Icon Normalizer brings each icon to a balanced optical weight via convex-hull area compensation (presets 78% / 83% / 88%) and adds a backplate to bare glyphs that lack one — **without touching the original artwork**.

<details>
<summary>How does this relate to Dash to Dock?</summary>

They complement each other and can run together. Dash to Dock manages **the dock itself** (position, autohide, appearance, blur); Icon Normalizer manages **the icon content** (coverage, backplate, nine sizes from 16 to 512 px).

No system icon file is modified: new artwork is generated in a dedicated theme named `DockNormalized`, originals stay read-only, and everything can be reverted.

</details>

## Architecture

GJS handles the GNOME panel, theme events and preferences. An on-demand Python worker uses Pillow, NumPy and GTK 3 icon lookup to render away from the Shell process. All writes share the same lock and recovery journal.

## Preview

![Icon Normalizer preview: ChatGPT, Cursor, Discord, Telegram, Chrome and Firefox on equal canvases, original versus normalized, plus four common actions](docs/assets/icon-normalizer-overview-actual.png)

*Real PNG layout, no AI re-rendering. Default standard preset is now 83% / ±2% / 70% with AOSP-style convex-hull optical area balancing.*

<details>
<summary>How are circles, squares, and irregular icons balanced to feel visually equal?</summary>

Rather than normalizing the bounding-box longest edge alone, the planner measures each icon's **convex-hull fill fraction** anchored to a standard squircle (~92.7% fill) and compensates by `sqrt(ref / fill)`: under the `83%` standard preset, sharp squares sit near `80%`, squircles stay at `83%`, and circles scale smoothly up to `~90%` so every silhouette carries balanced visual weight. Inner padding inside existing backplates is preserved.

</details>

## Features

<table>
<tr>
<td width="50%" valign="top"><strong>Icon normalization</strong><br>Adjusts body coverage, adds backplates (including rounded plates), and generates nine sizes from 16 to 512 px.</td>
<td width="50%" valign="top"><strong>Custom profiles</strong><br>Tune target, deadband and inner coverage; store up to 50 named profiles.</td>
</tr>
<tr>
<td valign="top"><strong>Per-app management</strong><br>Search, filter, compare previews, and set skip or classification rules per icon.</td>
<td valign="top"><strong>Automatic maintenance and theme following</strong><br>Detects desktop entry changes; keeps parameters and per-icon rules when the source theme changes.</td>
</tr>
<tr>
<td valign="top"><strong>Visible, repairable rule states</strong><br>Every icon reports its classification origin (automatic / user rule / reviewed); stale rules raise warnings and reset in one click, and rules follow apps across size directories.</td>
<td valign="top"><strong>Concurrency safety and responsiveness</strong><br>Cross-process flock serialization plus journal-based safe rollback; bulk rendering is idle-sliced so the desktop never freezes.</td>
</tr>
<tr>
<td valign="top"><strong>Health diagnostics and safe recovery</strong><br>Shows faults with localized details; restores managed changes and stops rather than overwriting external edits.</td>
<td valign="top"><strong>Adaptive Chinese/English UI</strong><br>Fits narrow and wide windows; switching language keeps the page, search and unsaved drafts.</td>
</tr>
</table>

## Quick start

Requires GNOME Shell 51, system Python with Pillow, NumPy and PyGObject/GTK 3, and a systemd user session.

```bash
python3 tools/install.py
```

For an upgrade from the in-process GJS version, first disable Icon Normalizer. After installation, log out and back in, then enable it. The current release is documented in [1.3.11 notes](docs/RELEASE-1.3.11.md).

## Usage

| Page | What you can do |
| --- | --- |
| **Rules** | Tune parameters, pick presets or named profiles; view and edit per-icon rules (change class / reset to automatic) |
| **App icons** | Search, filter (including "has rule"), compare original and candidate previews, manage per-icon skip rules |
| **Maintenance** | Check status, apply and activate now, toggle automatic maintenance, theme following, language and the panel button |

**Suggested order: preview → tune → save and apply.** The standard preset is **83% / ±2 points / 70%** (Compact `78% / 68%`, Full `88% / 72%`), with output sizes `16 / 24 / 32 / 48 / 64 / 96 / 128 / 256 / 512 px`.

<details>
<summary>How do custom profiles take effect?</summary>

"Save as custom profile" stores the current parameters; "Use profile" only fills the draft. Parameters become the effective configuration only after "Save" or "Save and apply". Named profiles are not bound to an icon theme.

</details>

<details>
<summary>What happens when I switch themes, install apps, or close the window?</summary>

"Maintenance → Follow icon theme" is on by default. After the first apply, with automatic maintenance and theme following enabled, choosing any installed icon theme rebuilds and activates `DockNormalized` with that theme as the source, keeping parameters and per-icon rules. This also syncs the selected theme at login. To use the original icons, turn off theme following before switching, or choose Restore original. Applying manually after a restore resumes maintenance.

While the extension is enabled, the standard Yaru GTK theme follows the system light/dark style and accent color; custom GTK themes stay manual. When `DockNormalized` is active with theme following enabled, the standard Yaru icon source follows the accent color and light/dark style too, choosing only installed variants.

Automatic maintenance detects desktop entry changes and refreshes incrementally; regeneration only touches icons that changed, reusing everything already generated.

</details>

<details>
<summary>An app changed its icon and my rule went stale — now what?</summary>

Rules are bound to the source artwork fingerprint. When an app updates its icon, the rule goes stale and falls back to automatic classification — **never silently**:

- The maintenance page shows "N icon rules have gone stale", with per-icon details and a one-click reset to automatic;
- The panel indicator (when enabled) sends one desktop notification, controllable via "Notify me about stale rules"; the same issue is not repeated;
- Apps that merely moved their artwork to another size directory keep their rules automatically;
- Square full-bleed plates can be switched to `plate-rounded` (the preview dialog suggests it).

Command-line checks: `rules_health` in `status`, `checks.rules` in `doctor`; see [docs/MAINTENANCE.md](docs/MAINTENANCE.md).

</details>

<details>
<summary>Where are the UI language and panel entry?</summary>

Pick "Follow system", "简体中文" or "English" under "Maintenance → UI language". The panel and settings share the language preference; switching updates both immediately.

The panel button is off by default. Enable "Show panel button" under "Maintenance" to check status, apply icons and open settings from a monochrome icon.

</details>

## Compatibility and dependencies

Only **GNOME Shell 51** is declared, as runtime-verified; other versions need separate validation.

| Component | Dependencies |
| --- | --- |
| Extension (panel and preferences) | GNOME 51, GJS, GTK 4 / Libadwaita |
| Settings window | GTK 4, Libadwaita and their GI typelibs |
| Rendering and maintenance | Python 3.10+, Pillow, NumPy, PyGObject / GTK 3, systemd user session |
| Build and install | `gtk-update-icon-cache`, `glib-compile-schemas` |

- Tray/AppIndicator icons, and window icons drawn or loaded directly by apps, may bypass icon themes.
- A non-default `XDG_DATA_HOME` is not supported; the install check refuses that environment.
- Downloading from GitHub or installing locally does not imply GNOME Extensions approval; the review scope is described in [docs/SUBMISSION.md](docs/SUBMISSION.md).

## Quality and safety

- **21 quality gates** in one command (`bash tools/verify.sh`): 261 backend tests, 5 frontend suites, **tests for the GJS reference engine**, a **UI payload contract suite** (Q20: every operation the interface invokes must have a test case written with the exact payload the UI constructs, so implementation and tests can no longer be wrong together), and cross-implementation parity — **144 render + 69 analysis** pixel comparisons against the Python reference.
- **No network, no telemetry**: the tree contains no networking code; release artifacts are readable GJS/SVG/CSS — no binaries, no minification.
- **Privacy audit**: `tools/privacy_audit.py` deny-by-default scans every `git`-tracked file and release archive member (secrets, personal paths, emails, image metadata, tar headers) with zero findings.
- **Reproducible builds**: fixed timestamps and permissions; consecutive builds are byte-identical to the published assets.

## Recovery and removal

Click "Restore" under "Maintenance → Restore desktop icons" and confirm to revert managed changes and the most recently selected source theme. Managed launchers untouched by external edits are restored byte-for-byte; on conflict the external change is kept and the failure reported.

From the complete package or a source checkout:

```bash
# Restore managed changes first, then remove the extension and the worker.
python3 tools/uninstall.py

# Remove only the extension, keep the worker and automation.
python3 tools/uninstall.py --keep-backend
```

Backups are kept in `~/.local/state/icon-normalizer/backups/`. If a restore fails, state files and managed directories are preserved; follow the [acceptance and recovery notes](docs/CHECKLIST.md).

## Developer documentation

| Document | Contents |
| --- | --- |
| [Architecture](ARCHITECTURE.md) | Module responsibilities, process isolation, transactions and data flow |
| [ADR-0008](docs/adr/0008-gjs-only-engine.md) | Pure-GJS engine and the 1.3.8 switch back to the Python worker |
| [Protocol](PROTOCOL.md) | JSON requests, error codes and concurrency control |
| [Contributing](CONTRIBUTING.md) | Development checks, feedback requirements, bilingual writing rules |
| [Release checklist](docs/CHECKLIST.md) | Automated checks, desktop acceptance and recovery steps |
| [Changelog](CHANGELOG.md) | Version history; [v1.3.11 notes](docs/RELEASE-1.3.11.md) |

More material is indexed in the [documentation index](docs/README.md). When reporting an issue, include system and component versions and reproduction steps, and strip private information from logs and screenshots first.

## Author

Developed by **[TengJoe](https://github.com/TengJoe)** under the [GPL-3.0-or-later](LICENSE) license. All features are free to use.

[Report an issue](https://github.com/TengJoe/icon-normalizer-plugin/issues) · [Contribute](CONTRIBUTING.md)
