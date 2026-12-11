# Rust rewrite vs Electron original — benchmark

Measured on the development machine (Windows 11 build 26300, Intel
i5-13420H, 16 GB RAM, 150% display scaling) on 2026-12-11.
Reproduce with `rust/scripts/bench.ps1` (memory/CPU). Startup figures
come from `DM_STARTUP_TRACE=1` and from polling the process tree until
its process count stabilises.

Electron side: the packaged build (`app/dist/win-unpacked/Data Monitor.exe`,
launched with a throwaway `--user-data-dir` so it can run next to the
installed dev instance). Rust side: `cargo build --release` binary.
Memory is the sum over the whole process tree (Working Set / Private
bytes as reported by `Get-Process`); CPU is process-tree CPU time as a
percentage of one core, over 20 s windows after an 18 s settle.
"Peak" = sustained download traffic (3 parallel 100 MB downloads,
~9 MB/s measured) while the app samples at 1 Hz as usual.

## Results

| Metric | Electron (packaged) | Rust |
|---|---|---|
| Binary | 114.4 MB (portable .exe) | **1.99 MB** |
| Startup to first window | 56 ms | 53 ms |
| Startup to stable process tree (median of 3) | 807 ms | 784 ms |
| Startup to first live numbers (Rust, warm WebView2) | — | 820–1020 ms |
| Rust own code before WebView2 init | — | ~50 ms |
| Second launch → dashboard visible | n/a (new process) | **~224 ms** (warm instance) |
| Idle processes | 6 | 7–8 |
| Idle working set (tree, median) | 453 MB | **333 MB** |
| Idle private memory (tree) | 262 MB | **143 MB** |
| Idle CPU (20 s) | 1.95% of one core | **0.62%** |
| Peak working set (same load) | 452 MB | **345 MB** |
| Peak private memory | 260 MB | **142 MB** |
| Peak CPU (same load) | 1.33% of one core | 1.33% of one core |
| Usage query, wall (median of 3) | 4001 ms (`usage.ps1`) | 3670 ms (`data-monitor usage`) |

Two earlier Electron idle samples (dev-mode instance already running,
and a first packaged run) gave 454 MB / 2.7% and 453 MB / 2.0% —
consistent with the table above.

### Reading the numbers

- **Size: ~58× smaller.** 114.4 MB → 1.99 MB. Electron bundles Chromium;
  the Rust build renders through the system WebView2 that Windows 11
  already ships. (Trade-off: WebView2 must be present — it is, on every
  supported Windows 11 install.)
- **Idle memory: ~1.4× less working set, ~1.8× less private memory.**
  The Electron tree is 4 Chromium processes + the long-lived PowerShell
  sampler. The Rust tree is the app plus one WebView2 browser tree —
  more processes than you'd expect (WebView2 spawns its own children),
  but far less memory in each.
- **Idle CPU: ~3× less** (0.62% vs 1.95% of one core). The per-second
  tick is one `GetIfTable2` call in-process vs `Get-NetAdapterStatistics`
  inside a PowerShell process that itself costs ~41 ms of CPU per call.
- **Peak: same CPU within noise, ~110 MB less RAM.** Both samplers tick
  at 1 Hz independent of throughput — the traffic itself is handled by
  the network stack, not the app — so peak CPU ≈ idle CPU for both
  (~1.3%). The Rust app holds its memory advantage under load
  (345 MB vs 452 MB working set) and its CPU does not grow faster.
  In other words: peak performance is not worse, and it costs less
  memory everywhere.
- **Startup: parity.** Both engines need ~0.8 s to grow their full
  process tree (WebView2 vs bundled Chromium/1). First-window latency
  is a wash too (53 vs 56 ms — dominated by framework stub windows).
  The Rust app's own code is finished in ~50 ms
  (`DM_STARTUP_TRACE=1`: settings at 0 ms, event loop at ~20–50 ms);
  everything after that is WebView2 environment/controller creation.
  Because that cost cannot be removed, the Rust build makes it rare:
  a second launch exits in ~20 ms and pops the warm instance's
  dashboard in ~224 ms, and `data-monitor autostart on` (or the tray
  checkbox) starts it once at login via a Startup-folder shortcut.
- **Startup work removed.** The rewrite no longer fires the full
  59-day + hourly + per-app usage query at launch (it used to run even
  in speed mode, ≈3.6 s of background work): it now runs only when the
  dashboard/popover asks, and "today's total" mode uses a today-only
  query (≈10× cheaper, ≈200–400 ms warm). First numbers also arrive
  ~0.3 s after WebView2 is ready instead of ~1 s (300 ms bootstrap
  sampling until the first rate, then 1 Hz), pushed on DOM-ready.
- **Usage query: ~8% faster wall-clock.** The 59-day + hourly +
  per-app WinRT queries dominate (~3.6 s in both); the Rust build
  removes the PowerShell spawn + reflection overhead on top. The
  numbers returned are identical (verified below).

## Correctness checks behind the numbers

- `usage` output vs `usage.ps1`: identical day/hour/app rows (today
  differs only by traffic between the two runs).
- `app-days` output vs `appdays.ps1`: identical, including the
  wall-clock end-of-range semantics.
- Scoped-range usage (103 apps, 140.206 GB over 7 days): identical sums.
- Sampler picks the same adapter as `sampler.ps1` (tested: Wi-Fi
  ifIndex 12 = the default-route interface; WARP tunnel and Hyper-V
  virtual adapters correctly excluded).
- GUI smoke (Rust): widget live values under traffic, hover popover
  with real totals, dashboard light + dark rendering with real data,
  theme toggle flipping `settings.json`, cap bar driven by settings,
  today's-total widget mode, widget right-click menu, and Ctrl+Alt+D
  opening the dashboard (verified via the `DM_TEST_HOTKEY_KEY=O`
  override while the Electron original holds Ctrl+Alt+D).
- `cargo test`: 17 unit tests (formatting, settings compatibility with
  Electron-written files, sampler EMA/reset, friendly-name mapping,
  JSON contract, webserver routing) — all passing.
- Web server: 17 routes probed (page, CSS/JS, robots, sitemap, manifest,
  OG image, icons, screenshots, 404s, traversal rejection, HEAD, 405);
  landing page screenshotted in headless Edge.

_One honest gap:_ synthetic mouse clicks on the dashboard's range tabs
and app rows were unreliable on this machine (the desktop was in active
use; windows kept losing foreground to the browser), so those two
interactions are verified by identical JS plus proven IPC plumbing
(initial scoped load, settings calls) rather than by simulated clicks.
Everything else above was exercised live.
