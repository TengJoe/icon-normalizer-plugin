<div align="center">

<img src="extension/icons/icon-normalizer-symbolic.svg" alt="Icon Normalizer project mark" width="60" height="60">

# Icon Normalizer

**Consistent optical coverage. Original artwork preserved.**

Optical icon normalization, per-icon rules, and automatic maintenance for GNOME.

[![Release 1.3.11](https://img.shields.io/badge/release-1.3.11-3584e4?style=flat-square)](https://github.com/TengJoe/icon-normalizer-plugin/releases/tag/v1.3.11)
[![GNOME Shell 51](https://img.shields.io/badge/GNOME_Shell-51-4a86cf?style=flat-square)](#compatibility-and-dependencies)
[![Rust + GJS](https://img.shields.io/badge/backend-Rust%20%2F%20Python-dea584?style=flat-square)](#architecture-and-performance)
[![中文 / English](https://img.shields.io/badge/UI-Chinese%20%2F%20English-813e9e?style=flat-square)](README.md)
[![GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-77767b?style=flat-square)](LICENSE)

</div>

Application icons in the GNOME dock and app grid follow different design systems: some push right up to the canvas edge, others carry heavy padding, and bare glyphs lack a uniform tile. **Icon Normalizer** balances every icon's perceived size via convex-hull optical area compensation (presets `78% / 83% / 88%`), adds backplates only where needed, and generates crisp nine-size bitmaps from `16` to `512 px` — **leaving original system icons untouched and fully reversible**.

![Icon Normalizer preview: ChatGPT, Cursor, Discord, Telegram, Chrome and Firefox on equal canvases, original versus normalized, plus four common actions](docs/assets/icon-normalizer-overview-actual.png)

*Real PNG output layout, no AI re-rendering. Default standard preset is `83% / ±2% / 70%` with convex-hull optical area balancing (rendering core v5).*

<details>
<summary>How are circles, squares, squircles, and bare glyphs balanced to feel visually equal?</summary>

Normalizing strictly by the bounding-box longest edge makes full-bleed squares look oversized and circles look small. Icon Normalizer measures each silhouette's **convex-hull fill fraction**, anchors to a standard squircle (`~92.7%` fill), and applies bounded optical compensation `target × (ref / fill)^0.28`:

- **Full-bleed squares**: gently pulled in so sharp corners do not overpower neighboring icons;
- **Rounded plates / squircles**: land cleanly on the target coverage (default `83%`) while preserving internal padding;
- **Circles and irregular shapes**: gently scaled up to match visual weight across the dock;
- **Bare glyphs**: automatically receive a cohesive backplate (and square plates can opt into `plate-rounded`).

</details>

<details>
<summary>How does this relate to Dash to Dock?</summary>

They complement each other and work great together. **Dash to Dock** controls the dock container (position, autohide, appearance, blur); **Icon Normalizer** normalizes the icon artwork itself (optical coverage, backplates, nine output sizes).

All generated icons live inside a dedicated user theme (`~/.local/share/icons/DockNormalized/`). System icon files remain strictly read-only.

</details>

## Key features

<table>
<tr>
<td width="50%" valign="top"><strong>Optical area balancing</strong><br>Measures convex-hull fill to equalize visual weight across shapes, adds backplates or <code>plate-rounded</code> masks on demand, and renders nine sizes (<code>16–512 px</code>).</td>
<td width="50%" valign="top"><strong>Native Rust backend</strong><br>Runs out-of-process with pure-Rust XDG icon resolution, <code>resvg</code> SVG rasterization, and <code>rayon</code> parallel rendering — automatically falling back to Python when Cargo is unavailable.</td>
</tr>
<tr>
<td valign="top"><strong>Per-icon rules &amp; staleness checks</strong><br>Search, filter, compare side-by-side previews, and override class or skip per app. Rules bind to source SHA-256 hashes, warn when artwork changes, reset in one click, and follow apps across size folders.</td>
<td valign="top"><strong>Theme &amp; accent following</strong><br>Switching to any installed icon theme rebuilds and keeps <code>DockNormalized</code> active with your parameters and per-icon rules intact, including Yaru light/dark and accent-color tracking.</td>
</tr>
<tr>
<td valign="top"><strong>Custom named profiles</strong><br>Tune target coverage, tolerance, and inner logo size; switch between Compact / Standard / Full presets or store up to 50 independent named profiles.</td>
<td valign="top"><strong>Transactional rollback &amp; lock safety</strong><br>Cross-process <code>flock</code> serialization with write-ahead recovery journals and atomic swaps. Stops rather than overwriting externally edited launchers.</td>
</tr>
<tr>
<td valign="top"><strong>Adaptive Libadwaita bilingual UI</strong><br>Clean three-page preferences (Rules, App icons, Maintenance) tuned for narrow and wide windows; live English / Simplified Chinese switching preserves drafts and filters.</td>
<td valign="top"><strong>Offline, zero telemetry, reproducible</strong><br>No network calls or analytics anywhere in the tree; deny-by-default privacy audit with zero findings and byte-reproducible release archives.</td>
</tr>
</table>

## Architecture and performance

The GNOME Shell extension (`GJS / St`) and Libadwaita preferences window (`GJS / GTK 4`) never run heavy image processing in-process. Interactive requests spawn a short-lived worker over single-line JSON stdin/stdout, while user-level `systemd` `path` and `timer` units handle background maintenance on demand and exit immediately — **zero resident daemon memory**.

```text
GNOME Shell (GJS / St)          Preferences (GJS / GTK 4 / Libadwaita)
         │                                     │
         └──────── shared/backendClient.js ────┘
                         │ Fixed argv + JSON stdin/stdout
                         ▼
   Native Rust backend (~/.local/libexec/icon-normalizer/control, ~5.8 MB)
   [Automatically falls back to Python control.py if Rust is not built]
                         │
   sync.lock → policy/rules/revision → parallel analysis & 9-size render → atomic commit
                         │
                         ▼
   ~/.local/share/icons/DockNormalized  +  ~/.local/state/icon-normalizer
```

Starting with **v1.3.11**, the installer compiles and deploys the native Rust backend (`backend-rs/`, zero runtime Python or GTK 3 dependency) by default, verified with 0-diff field parity across 88 live desktop apps against the Python reference implementation. Real same-machine A/B measurements (full report in [Rust Backend Benchmark](docs/PERF-RUST-2026-12-01.md)):

| Benchmark (`os.wait4` harness) | Python (optimized) Wall / CPU / RSS | Native Rust Wall / CPU / RSS | Speedup / Savings |
| :--- | :--- | :--- | :--- |
| `--scheduled` (fast-stamp no-op) | `67.5 ms` / `63.6 ms` / `23.1 MB` | `37.5 ms` / `13.1 ms` / `15.8 MB`* | **4.9×** CPU (`systemd` live: **17 ms / 3.0 MB**) |
| `--json doctor` (full diagnostics) | `151.9 ms` / `156.8 ms` / `65.3 MB` | `21.8 ms` / `6.6 ms` / `15.8 MB`* | **7.0×** wall, **23.7×** CPU, **-75.8%** RSS |
| `--json scan` (88 apps cold) | `1751.1 ms` / `5758.6 ms` / `230.7 MB` | `479.3 ms` / `1138.4 ms` / `103.0 MB` | **3.7×** wall, **5.1×** CPU, **-55.3%** RSS |
| `--json preview` (256 px cold) | `135.8 ms` / `136.0 ms` / `49.4 MB` | `14.7 ms` / `6.7 ms` / `16.3 MB` | **9.2×** wall, **20.4×** CPU, **-67.0%** RSS |
| `--json apply` (86 icons × 9 sizes) | `2842.3 ms` / `6044.4 ms` / `231.5 MB` | `576.9 ms` / `1221.5 ms` / `98.3 MB` | **4.9×** wall, **4.9×** CPU, **-57.5%** RSS |

*\*Note: `os.wait4` inherits ~15.8 MB page-table overhead from the Python benchmark parent. Standalone `/usr/bin/time` measures `7.7–7.8 MB` peak RSS for lightweight Rust commands, and live `systemd` cgroup accounting records `3.0 MB` peak / `17 ms` CPU.*

## Quick start

Everything installs **per-user without root**. When the Rust toolchain (`cargo`) is available, the installer builds and deploys the native Rust backend automatically; otherwise it falls back seamlessly to the Python backend.

### Install or upgrade from source

```bash
git clone https://github.com/TengJoe/icon-normalizer-plugin.git
cd icon-normalizer-plugin
python3 tools/install.py
```

### One-line install from the latest release

```bash
curl -fsSL https://raw.githubusercontent.com/TengJoe/icon-normalizer-plugin/main/install.sh | bash
```

> When upgrading from an older in-process GJS release, disable the existing Icon Normalizer extension first. After installation, **log out and back in**, then enable the extension. See [v1.3.11 release notes](docs/RELEASE-1.3.11.md) for full details.

## Usage

| Page | What you can do |
| :--- | :--- |
| **Rules** | Pick built-in presets or named profiles, tune visual parameters, and inspect or reset per-icon classification rules |
| **App icons** | Search and filter all apps by status, inspect multi-size light/dark comparison previews, and set per-icon overrides or skip rules |
| **Maintenance** | Review status and last-run breakdown, regenerate or apply to desktop, toggle automatic maintenance, theme following, language, top-bar menu, and diagnostics |

**Recommended flow: preview → tune → save and apply.** The standard preset is **83% / ±2 points / 70%** (Compact `78% / 68%`, Full `88% / 72%`), producing `16 / 24 / 32 / 48 / 64 / 96 / 128 / 256 / 512 px`.

<details>
<summary>How do custom profiles take effect?</summary>

"Save as custom profile" stores the three visual parameters. "Use" loads them into the draft controls without touching active icons until you click "Save" or "Save and apply". Named profiles are decoupled from icon themes and work across any source theme.

</details>

<details>
<summary>What happens when I switch themes, install apps, or close the window?</summary>

- **Theme following**: enabled by default. After your first apply, switching to any installed icon theme rebuilds and keeps `DockNormalized` active from that source theme while preserving parameters and per-icon rules. Theme state is also synced on login.
- **Yaru light/dark & accent tracking**: while enabled, standard Yaru GTK and icon themes follow the system color scheme and accent color using installed variants only; custom GTK themes remain manual.
- **Background automation**: driven by `systemd` `path` (desktop entry changes) and `timer` (hourly fallback) units. Closing preferences or hiding the panel button does not stop automation, and `fast-stamp.json` no-op checks exit in milliseconds.

</details>

<details>
<summary>An app changed its icon and my rule went stale — now what?</summary>

Manual rules bind to the source icon's SHA-256 fingerprint. When an app ships new artwork, the rule falls back to automatic classification — **never silently**:

- The Maintenance page surfaces a "N icon rules have gone stale" banner with per-icon details and one-click reset to automatic;
- When the panel button and notifications are enabled, a single deduplicated desktop notification is sent;
- Identical artwork moved to a different size directory rebinds automatically by unique filename;
- Square full-bleed plates can be switched to `plate-rounded` directly from the preview dialog.

CLI inspection is available via `rules_health` in `status` and `checks.rules` in `doctor`; see [docs/MAINTENANCE.md](docs/MAINTENANCE.md).

</details>

<details>
<summary>Where are UI language and the panel button?</summary>

Choose "Follow system", "简体中文", or "English" under "Maintenance → UI language". Both the panel menu and preferences update immediately.

The top-bar button is off by default. Turn on "Show panel button" under Maintenance for quick status checks, apply actions, and settings access.

</details>

## Compatibility and dependencies

Only **GNOME Shell 51** is declared, matching full runtime acceptance; other Shell versions require separate testing.

| Component | Requirements |
| :--- | :--- |
| Extension & preferences | GNOME Shell 51, GJS, GTK 4, Libadwaita, and their GI typelibs |
| Native Rust backend (recommended) | Rust toolchain (`cargo`, edition 2024) at build time; **no Python / GTK 3 runtime dependency** |
| Python fallback backend | Python 3.10+, Pillow, NumPy, PyGObject / GTK 3 (used automatically if `cargo` is absent) |
| Install & system tools | `systemd` user session, `gtk-update-icon-cache`, `glib-compile-schemas` |

**Known limits**:

- System tray / AppIndicator icons, and window icons drawn or loaded directly from hardcoded paths by apps, may bypass icon themes.
- Non-default `XDG_DATA_HOME` is not supported and is rejected by the install precheck.
- Downloading from GitHub or installing locally does not imply GNOME Extensions store approval; see [docs/SUBMISSION.md](docs/SUBMISSION.md).

## Quality and safety

- **21 quality gates** in one command (`bash tools/verify.sh`): strict `mypy`, **272 Python backend tests**, **36 Rust unit tests** + zero-warning `cargo clippy --all-targets -- -D warnings` + **16 Rust black-box CLI contract suites**, 5 frontend suites, GJS reference engine tests, UI payload contract gate (Q20), 144 render + 69 analysis cross-implementation parity checks, GTK 4 responsive runtime tests (Q8), and isolated GNOME Shell 51 acceptance (Q10).
- **Offline & zero telemetry**: no networking or analytics code anywhere in the repository. The extension ZIP ships readable GJS, SVG, and CSS only — no binaries, no minification.
- **Privacy audit**: `tools/privacy_audit.py` scans every Git-tracked file and release archive member in deny-by-default mode (keys, personal paths, emails, image EXIF metadata, tar account headers) with zero findings.
- **Reproducible builds**: `tools/build.py` normalizes timestamps and file modes so repeated builds from the same source produce byte-identical ZIP and tarball checksums.

## Recovery and removal

Use "Maintenance → Restore original icons" to revert managed overlays and switch back to the original icon theme. Managed launchers untouched by external edits are restored byte-for-byte; external edits are preserved and reported as conflicts.

From a source checkout or extracted release archive:

```bash
# Restore desktop icons and theme first, then remove extension, backend, and systemd units
python3 tools/uninstall.py

# Remove only the GNOME extension, keeping the backend and automatic maintenance
python3 tools/uninstall.py --keep-backend
```

Install and uninstall snapshots are kept under `~/.local/state/icon-normalizer/backups/`. If recovery reports a conflict, retain state files and follow [docs/CHECKLIST.md](docs/CHECKLIST.md).

## Documentation

| Document | Contents |
| :--- | :--- |
| [Architecture](ARCHITECTURE.md) | Process isolation, Rust/Python backend layout, transactions, and data flow |
| [Protocol](PROTOCOL.md) | Protocol v1 JSON operations, error codes, and lock ordering |
| [Rust Backend Benchmark](docs/PERF-RUST-2026-12-01.md) | End-to-end Rust vs Python A/B performance and parity measurements |
| [Release Checklist](docs/CHECKLIST.md) | 21 quality gates, desktop acceptance, and recovery steps |
| [Contributing](CONTRIBUTING.md) | Local checks, contribution workflow, and bilingual writing rules |
| [Changelog](CHANGELOG.md) | Full release history; latest in [v1.3.11 notes](docs/RELEASE-1.3.11.md) |

Additional specifications and ADRs are listed in the [documentation index](docs/README.md). When reporting an issue, include your distribution, GNOME Shell and component versions, reproduction steps, and redact any personal data from logs or screenshots.

## Author and license

Developed by **[TengJoe](https://github.com/TengJoe)** under the [GPL-3.0-or-later](LICENSE) license. Free and open source.

[Report an issue](https://github.com/TengJoe/icon-normalizer-plugin/issues) · [Contribute](CONTRIBUTING.md) · [简体中文 README](README.md)
