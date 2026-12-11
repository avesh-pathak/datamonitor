# Data Monitor — Rust rewrite

A from-scratch Rust implementation of everything in this repository:

- **`../app/` (Electron)** → `src/main.rs` + `src/lib.rs` modules:
  taskbar widget, dashboard, hover popover, tray icon, live sampler,
  WinRT usage history, settings.
- **`../web/` (Next.js)** → `webroot/` (static HTML/CSS/JS) served by a
  dependency-free Rust HTTP server (`src/webserver.rs`,
  `src/bin/data-monitor-web.rs`).

The original Electron/Next.js code is untouched alongside this crate —
it is the baseline the Rust build was measured against
(see `../docs/RUST-BENCHMARK.md`). Nothing was pushed anywhere.

## Run

```powershell
cd rust
cargo build --release
.\target\release\data-monitor.exe          # tray app (widget in taskbar)
.\target\release\data-monitor-web.exe      # landing page on http://127.0.0.1:3000
```

Requires Rust **1.88+** (`rustup update stable`) and Windows 11 with the
WebView2 runtime (preinstalled). No Node.js, no PowerShell, no bundled
Chromium — the binary is ~2 MB and renders through the system WebView2.

Settings are **the same file** the Electron build used
(`%APPDATA%\taskbar-data-monitor\settings.json`, same JSON schema), so
theme/mode/cap/aliases carry over unchanged.

## Starting up fast

Measured on the development machine (`DM_STARTUP_TRACE=1`):

| Milestone | Time from process start |
|---|---|
| Settings loaded | 0 ms |
| Event loop ready | ~20–50 ms |
| Widget window built (WebView2) | ~700–870 ms |
| Widget visible | ~720–890 ms |
| First live numbers on screen | ~820–1020 ms |

All of the remaining time is WebView2 environment creation — our own
code is done in ~50 ms. So the app is built to make that cost rare:

- **It is a tray app.** Closing the dashboard hides it; the process (and
  its warm WebView2) keeps running, so reopening is instant.
- **Launching the exe again is instant.** A second instance exits in
  ~20 ms and tells the running one to open its dashboard (~0.2 s, no
  cold start) instead of starting a second copy.
- **Start at login** (tray → *Start at login*, or
  `data-monitor autostart on`) creates a shortcut in your Startup
  folder (no registry writes) so the cold start happens once, at login,
  invisibly. Toggle it off with the same menu item or
  `data-monitor autostart off`.
- **Nothing heavy runs at launch.** The 59-day + hourly + per-app usage
  read (≈3.6 s) only runs when the dashboard or popover needs it. The
  widget's "today's total" mode uses a separate today-only query
  (≈10× cheaper), refreshed every 60 s.
- **First numbers arrive ~0.3 s after WebView2 is ready** (bootstrap
  samples at 300 ms until the first rate exists, then 1 Hz), and the
  initial state is pushed on DOM-ready instead of racing page load.

CLI (headless equivalents of the old scripts):

| Command | Replaces |
|---|---|
| `data-monitor sample [--seconds N \| --once]` | `sampler.ps1` + `sampler.js` |
| `data-monitor usage [--apps-start ISO --apps-end ISO]` | `usage.ps1` |
| `data-monitor app-days --app-id ID --start ISO --end ISO` | `appdays.ps1` |
| `data-monitor serve-web [--addr HOST:PORT]` | `next dev` / `next start` |
| `data-monitor autostart [on\|off\|status]` | Startup-folder shortcut |
| `data-monitor smoke` | self-check (settings, geometry, sampler, WinRT, today total) |
| `data-monitor --version` / `--help` | — |

## How it maps to the original

| Electron original | Rust |
|---|---|
| `main.js` (windows, tray, IPC, hotkey) | `src/main.rs` (tao event loop) |
| `taskbar.js` (koffi Win32) | `src/taskbar.rs` (`windows` crate) |
| `sampler.js` + `sampler.ps1` | `src/sampler.rs` (IP Helper `GetIfTable2`, same adapter choice + EMA) |
| `usage.js` + `usage.ps1` / `appdays.ps1` | `src/usage.rs` (WinRT `NetworkInformation`, same caches: 30 s / 5 min) |
| `format.js` | `src/format.rs` |
| `preload.js` (`window.api`) | `assets/shim.js` embedded in each HTML `<head>` |
| `widget/dash​board/popover.html` | `assets/*.html` (copies; light theme keyed off a `.light` class instead of `prefers-color-scheme`, since WebView2 has no Electron `nativeTheme`) |
| `web/` Next.js site | `webroot/` static site + `src/webserver.rs` |

Notes on intentional differences:

- **Dashboard close hides instead of destroying** (reopen is instant and
  state is kept); visually identical.
- **Tray left-click opens the dashboard** (the Electron tray only had a
  context menu on Windows). Right-click menu is unchanged.
- **Sampler fallback**: if no default-route physical adapter is found,
  the fastest up non-loopback/tunnel interface is used (the PowerShell
  version strictly preferred physical adapters via `Get-NetAdapter`).
- **Web page**: Lenis smooth-scroll and React hydration are gone; plain
  CSS smooth scrolling + vanilla JS replace them. The generated
  Open Graph image is a pre-rendered 1200×630 PNG instead of being
  generated per-request. Content, SEO meta and JSON-LD match the
  Next.js version; the tech-stack section now describes the Rust stack.

## Dev / test flags

| Variable | Effect |
|---|---|
| `WIDGET_PREVIEW=1` | Pin the widget at (800, 500) instead of the taskbar |
| `DM_TEST_OPEN_DASHBOARD=1` | Open the dashboard once at startup |
| `DM_TEST_HOVER=1` | Show the hover popover once at startup |
| `DM_TEST_HOTKEY_KEY=O` | Register Ctrl+Alt+O instead of Ctrl+Alt+D (e.g. while the Electron original, which owns Ctrl+Alt+D, is running) |
| `DM_DATA_DIR=<dir>` | Settings directory override (tests) |
| `DM_WEB_ADDR=HOST:PORT` | Default listen address for `serve-web` |
| `DM_STARTUP_TRACE=1` | Print startup milestones (ms since process start) to stderr |

## Tests

```powershell
cargo test            # format, settings (incl. Electron-file compatibility),
                      # sampler EMA/reset, WinRT name mapping, JSON contract,
                      # webserver routing
cargo run -- smoke    # live hardware self-check
```

## Layout

```text
rust/
  Cargo.toml / Cargo.lock
  build.rs                 embeds webroot/ into the web binary
  src/lib.rs               format, sampler, settings, taskbar, usage, webserver
  src/main.rs              GUI app + CLI subcommands
  src/bin/data-monitor-web.rs
  assets/                  widget/dashboard/popover HTML + shim.js
  scripts/embed-shim.cjs   re-embed shim.js after editing it
  scripts/bench.ps1        startup/idle/peak benchmark vs the packaged Electron build
  webroot/                 the landing page (index.html, style.css, app.js, assets)
```
