//! Data Monitor — Rust rewrite of the Electron app in `../app`.
//!
//! One Win32 process, three WebView2 surfaces (taskbar widget, dashboard,
//! hover popover) reusing the original HTML/JS logic through a small
//! `window.api` shim, a native tray icon, IP Helper adapter sampling, and
//! WinRT usage history. No PowerShell, no Node, no bundled Chromium.
//!
//! CLI modes (no GUI): `--version`, `sample`, `usage`, `app-days`,
//! `serve-web`, `smoke`. With no arguments the GUI tray app starts.

use data_monitor::format::{format_bytes, format_rate, RateText};
use data_monitor::sampler::{Counters, RateSmoother};
use data_monitor::settings::{Settings, Theme, WidgetMode};
use data_monitor::taskbar;
use data_monitor::usage::{DayUsage, UsageCache, UsageData};
use data_monitor::webserver;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const WIDGET_WIDTH: u32 = 210;
const WIDGET_HEIGHT: u32 = 34;
const GAP_DIP: f64 = 10.0;
const POPOVER_WIDTH: u32 = 320;
const POPOVER_HEIGHT: u32 = 196;

const WIDGET_HTML: &str = include_str!("../assets/widget.html");
const POPOVER_HTML: &str = include_str!("../assets/popover.html");
const DASHBOARD_HTML: &str = include_str!("../assets/dashboard.html");

// Startup instrumentation, enabled with DM_STARTUP_TRACE=1: prints
// milliseconds since process start for each launch milestone.
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn mark_start() {
    let _ = START.set(Instant::now());
}

fn trace(msg: &str) {
    if std::env::var_os("DM_STARTUP_TRACE").is_some_and(|v| v == "1") {
        let ms = START.get().map(|t| t.elapsed().as_millis()).unwrap_or(0);
        eprintln!("[startup] {ms:>4} ms  {msg}");
    }
}

// The `window.api` bridge shim (same surface as Electron's preload.js) is
// embedded directly in each HTML surface's <head> — see assets/shim.js and
// scripts/embed-shim.cjs. (wry initialization scripts proved unreliable
// for the widget webview on this Windows/WebView2 combination.)

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

const HELP: &str = "\
Data Monitor (Rust) — local-only Windows 11 taskbar network monitor

USAGE:
  data-monitor                Start the tray app (taskbar widget + dashboard)
  data-monitor sample [--seconds N | --once]
                              Print live adapter rates (honours the same
                              adapter selection + EMA as the GUI sampler)
  data-monitor usage [--apps-start ISO --apps-end ISO]
                              Print Windows usage history as JSON (usage.ps1)
  data-monitor app-days --app-id ID --start ISO --end ISO
                              Print one app's daily usage as JSON (appdays.ps1)
  data-monitor serve-web [--addr HOST:PORT]
                              Serve the landing page (default 127.0.0.1:3000)
  data-monitor autostart [on|off|status]
                              Startup-folder shortcut (no registry writes)
  data-monitor smoke          Headless self-check: sampler + usage + settings
  data-monitor --version

ENV:
  DM_DATA_DIR                 Settings directory (default %APPDATA%\\taskbar-data-monitor)
  WIDGET_PREVIEW=1            Pin the widget at (800,500) instead of the taskbar
";

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn cli_sample(args: &[String]) -> i32 {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = args;
        eprintln!("sampling is Windows-only");
        1
    }
    #[cfg(target_os = "windows")]
    {
        use data_monitor::sampler::read_active_counters;
        if args.iter().any(|a| a == "--once") {
            return match read_active_counters() {
                Some(c) => {
                    println!(
                        "{}",
                        json!({"index": c.index, "rx": c.rx, "tx": c.tx})
                    );
                    0
                }
                None => {
                    eprintln!("no active adapter found");
                    1
                }
            };
        }
        let seconds: u64 = arg_value(args, "--seconds")
            .and_then(|v| v.parse().ok())
            .unwrap_or(5);
        let mut smoother = RateSmoother::new();
        let mut last_index: Option<u32> = None;
        let deadline = Instant::now() + Duration::from_secs(seconds);
        loop {
            if let Some(c) = read_active_counters() {
                if last_index != Some(c.index) {
                    smoother.reset();
                    last_index = Some(c.index);
                }
                if let Some((down, up)) = smoother.push(data_monitor::usage::now_unix_ms(), c.rx, c.tx) {
                    println!(
                        "{}",
                        json!({"index": c.index, "down_bps": down, "up_bps": up})
                    );
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        0
    }
}

fn cli_usage(args: &[String]) -> i32 {
    let start = arg_value(args, "--apps-start").unwrap_or_default();
    let end = arg_value(args, "--apps-end").unwrap_or_default();
    match data_monitor::usage::read_usage(&start, &end) {
        Some(data) => {
            println!("{}", serde_json::to_string(&data).unwrap());
            0
        }
        None => {
            eprintln!("Windows usage data unavailable (no connection profile?)");
            1
        }
    }
}

fn cli_app_days(args: &[String]) -> i32 {
    let (Some(app_id), Some(start), Some(end)) = (
        arg_value(args, "--app-id"),
        arg_value(args, "--start"),
        arg_value(args, "--end"),
    ) else {
        eprintln!("usage: data-monitor app-days --app-id ID --start ISO --end ISO");
        return 2;
    };
    match data_monitor::usage::read_app_days(&app_id, &start, &end) {
        Some(days) => {
            println!("{}", json!({"appId": app_id, "days": days}));
            0
        }
        None => {
            eprintln!("Windows usage data unavailable (no connection profile?)");
            1
        }
    }
}

fn cli_smoke() -> i32 {
    let mut ok = true;
    let mut report = serde_json::Map::new();

    // settings roundtrip in a temp dir
    let tmp = std::env::temp_dir().join(format!("dm-smoke-{}", std::process::id()));
    std::env::set_var("DM_DATA_DIR", &tmp);
    let mut s = Settings::default();
    s.theme = Theme::Dark;
    s.cap_gb = 123.0;
    s.save();
    let loaded = Settings::load();
    let settings_ok = loaded.theme == Theme::Dark && loaded.cap_gb == 123.0;
    report.insert("settings_roundtrip".into(), json!(settings_ok));
    ok &= settings_ok;
    std::env::remove_var("DM_DATA_DIR");
    let _ = std::fs::remove_dir_all(&tmp);

    // taskbar geometry
    let geo = taskbar::get_taskbar_geometry();
    report.insert(
        "taskbar_geometry".into(),
        geo.as_ref()
            .map(|g| json!({"width": g.width, "height": g.height}))
            .unwrap_or(serde_json::Value::Null),
    );
    ok &= geo.is_some();
    report.insert("fullscreen_hide".into(), json!(taskbar::should_hide_for_fullscreen()));
    report.insert("system_dark".into(), json!(taskbar::system_dark()));

    // sampler: two reads 1.1s apart must yield a rate
    #[cfg(target_os = "windows")]
    {
        use data_monitor::sampler::read_active_counters;
        let mut smoother = RateSmoother::new();
        let mut rate: Option<(f64, f64)> = None;
        let mut counters: Option<Counters> = None;
        for _ in 0..3 {
            if let Some(c) = read_active_counters() {
                counters = Some(c.clone());
                if let Some(r) = smoother.push(data_monitor::usage::now_unix_ms(), c.rx, c.tx) {
                    rate = Some(r);
                }
            }
            std::thread::sleep(Duration::from_millis(1100));
        }
        report.insert(
            "sampler".into(),
            json!({
                "index": counters.as_ref().map(|c| c.index),
                "down_bps": rate.map(|r| r.0),
                "up_bps": rate.map(|r| r.1),
            }),
        );
        ok &= rate.is_some();
    }

    // WinRT usage (this is the slow one, ~1-2s)
    match data_monitor::usage::read_usage("", "") {
        Some(u) => {
            report.insert("usage_profile".into(), json!(u.profile));
            report.insert("usage_days".into(), json!(u.days.len()));
            report.insert("usage_hours".into(), json!(u.hours.len()));
            report.insert("usage_apps".into(), json!(u.apps.len()));
            if let Some(today) = u.days.last() {
                report.insert(
                    "today_bytes".into(),
                    json!((today.rx + today.tx) as u64),
                );
            }
            // app-days for the top app, last 3 days
            if let Some(top) = u.apps.first() {
                let end = chrono_now_iso();
                let start = chrono_days_ago_iso(3);
                match data_monitor::usage::read_app_days(&top.id, &start, &end) {
                    Some(days) => {
                        report.insert("app_days_top".into(), json!(top.name));
                        report.insert("app_days_len".into(), json!(days.len()));
                        ok &= !days.is_empty();
                    }
                    None => {
                        report.insert("app_days".into(), json!("unavailable"));
                        ok = false;
                    }
                }
            }
        }
        None => {
            report.insert("usage".into(), json!("unavailable"));
            ok = false;
        }
    }

    // Fast widget path: today-only query, timed.
    let t = Instant::now();
    match data_monitor::usage::read_today_total() {
        Some(total) => {
            report.insert("today_total".into(), json!(total as u64));
            report.insert("today_total_ms".into(), json!(t.elapsed().as_millis() as u64));
            // Must agree with the last day bucket of the full read.
            if let Some(day_total) = report.get("today_bytes").and_then(|v| v.as_u64()) {
                let tight = (day_total as f64 - total).abs() <= day_total as f64 * 0.05 + 1.0;
                report.insert("today_total_matches".into(), json!(tight));
                ok &= tight;
            }
        }
        None => {
            report.insert("today_total".into(), json!("unavailable"));
            ok = false;
        }
    }

    println!("{}", json!({"ok": ok, "checks": report}));
    if ok { 0 } else { 1 }
}

fn chrono_now_iso() -> String {
    chrono::Local::now().to_rfc3339()
}
fn chrono_days_ago_iso(days: i64) -> String {
    (chrono::Local::now() - chrono::Duration::days(days))
        .format("%Y-%m-%dT00:00:00")
        .to_string()
}

fn serve_web(args: &[String]) -> i32 {
    let addr = arg_value(args, "--addr")
        .or_else(|| arg_value(args, "--port").map(|p| format!("127.0.0.1:{p}")))
        .or_else(|| std::env::var("DM_WEB_ADDR").ok())
        .unwrap_or_else(|| "127.0.0.1:3000".to_string());
    match webserver::serve(&addr) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("serve-web failed: {e}");
            1
        }
    }
}

fn cli_autostart(args: &[String]) -> i32 {
    match args.first().map(|s| s.as_str()) {
        Some("on") | Some("enable") => {
            let ok = data_monitor::autostart::set(true);
            println!(
                "{}",
                json!({"enabled": data_monitor::autostart::enabled(), "ok": ok})
            );
            if ok { 0 } else { 1 }
        }
        Some("off") | Some("disable") => {
            let ok = data_monitor::autostart::set(false);
            println!(
                "{}",
                json!({"enabled": data_monitor::autostart::enabled(), "ok": ok})
            );
            if ok { 0 } else { 1 }
        }
        _ => {
            println!(
                "{}",
                json!({
                    "enabled": data_monitor::autostart::enabled(),
                    "path": data_monitor::autostart::shortcut_path()
                        .map(|p| p.to_string_lossy().to_string()),
                })
            );
            0
        }
    }
}

fn main() {
    mark_start();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = if args.is_empty() {
        gui::run()
    } else {
        match args[0].as_str() {
            "--help" | "-h" | "help" => {
                print!("{HELP}");
                0
            }
            "--version" | "-V" | "version" => {
                println!("data-monitor {}", data_monitor::VERSION);
                0
            }
            "sample" => cli_sample(&args[1..]),
            "usage" => cli_usage(&args[1..]),
            "app-days" => cli_app_days(&args[1..]),
            "serve-web" | "web" => serve_web(&args[1..]),
            "autostart" => cli_autostart(&args[1..]),
            "smoke" => cli_smoke(),
            other => {
                eprintln!("unknown command '{other}'\n\n{HELP}");
                2
            }
        }
    };
    std::process::exit(code);
}

// ---------------------------------------------------------------------------
// GUI
// ---------------------------------------------------------------------------
mod gui {
    use super::*;
    use tao::event::{Event, StartCause, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
    use tao::window::{Window, WindowBuilder, WindowId};
    use tray_icon::{menu::*, Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum SurfaceKind {
        Widget,
        Dashboard,
        Popover,
    }

    #[derive(Clone, Debug)]
    enum UsageTarget {
        Dashboard,
        Popover(u64),
    }

    enum WorkerTask {
        Usage {
            key: String,
            apps_start: String,
            apps_end: String,
        },
        AppDays {
            id: u32,
            app_id: String,
            start: String,
            end: String,
        },
        TodayTotal,
    }

    enum UserEvent {
        Sample { down: f64, up: f64 },
        Tick,
        Ipc { kind: SurfaceKind, msg: String },
        Menu(MenuEvent),
        Tray(TrayIconEvent),
        OpenDashboard,
        PageReady(SurfaceKind),
        UsageDone { key: String, data: Option<Arc<UsageData>> },
        AppDaysDone { id: u32, days: Option<Arc<Vec<DayUsage>>> },
        TodayTotalDone(Option<f64>),
    }

    type Proxy = EventLoopProxy<UserEvent>;

    struct Surface {
        window: Window,
        webview: wry::WebView,
    }

    impl Surface {
        fn id(&self) -> WindowId {
            self.window.id()
        }
    }

    struct App {
        settings: Settings,
        paused: Arc<AtomicBool>,
        latest_down: RateText,
        latest_up: RateText,
        latest_mbps: f64,
        today_bytes: f64,
        recent_mbps: Vec<f64>,
        tray: Option<TrayIcon>,
        widget: Option<Surface>,
        dashboard: Option<Surface>,
        popover: Option<Surface>,
        popover_token: u64,
        last_raise: Instant,
        last_today_refresh: Instant,
        cache: Arc<UsageCache>,
        web_context: wry::WebContext,
        worker_tx: mpsc::Sender<WorkerTask>,
        pending_usage: HashMap<String, Vec<UsageTarget>>,
        pending_app_days: HashMap<u32, u32>, // call id -> (only dashboard calls)
        widget_visible: bool,
        pending_open: bool,
        pending_hover: bool,
        pending_quit: bool,
        trace_first_rate: bool,
    }

    pub fn run() -> i32 {
        let Some(activation) = acquire_single_instance() else {
            eprintln!("Data Monitor is already running — opening its dashboard.");
            return 0;
        };

        let settings = Settings::load();
        trace("settings loaded");
        let paused = Arc::new(AtomicBool::new(false));
        let cache = Arc::new(UsageCache::new());
        let (worker_tx, worker_rx) = mpsc::channel::<WorkerTask>();

        let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
        trace("event loop built");
        let proxy = event_loop.create_proxy();

        // Menu + tray click events -> event loop
        {
            let p = proxy.clone();
            MenuEvent::set_event_handler(Some(move |e| {
                let _ = p.send_event(UserEvent::Menu(e));
            }));
        }
        // A second launch wakes this instance instead of cold-starting.
        spawn_activation_watcher(activation.0 as usize, proxy.clone());
        {
            let p = proxy.clone();
            TrayIconEvent::set_event_handler(Some(move |e| {
                let _ = p.send_event(UserEvent::Tray(e));
            }));
        }

        // Worker thread: WinRT queries off the UI thread, FIFO.
        {
            let p = proxy.clone();
            let cache = Arc::clone(&cache);
            std::thread::spawn(move || {
                while let Ok(task) = worker_rx.recv() {
                    match task {
                        WorkerTask::Usage { key, apps_start, apps_end } => {
                            let data = cache.usage(&apps_start, &apps_end);
                            let _ = p.send_event(UserEvent::UsageDone { key, data });
                        }
                        WorkerTask::AppDays { id, app_id, start, end } => {
                            let days = cache.app_days(&app_id, &start, &end);
                            let _ = p.send_event(UserEvent::AppDaysDone { id, days });
                        }
                        WorkerTask::TodayTotal => {
                            let total = data_monitor::usage::read_today_total();
                            let _ = p.send_event(UserEvent::TodayTotalDone(total));
                        }
                    }
                }
            });
        }

        // Sampler thread (1 Hz, IP Helper counters + EMA).
        {
            let p = proxy.clone();
            let paused = Arc::clone(&paused);
            std::thread::spawn(move || sampler_thread(p, paused));
        }

        // 150 ms geometry ticker (port of the setInterval in main.js).
        {
            let p = proxy.clone();
            std::thread::spawn(move || loop {
                let _ = p.send_event(UserEvent::Tick);
                std::thread::sleep(Duration::from_millis(150));
            });
        }

        // Ctrl+Alt+D global shortcut. The manager MUST be created on this
        // (the tao/event-loop) thread: its hidden window receives WM_HOTKEY
        // only while this thread pumps messages in the event loop.
        let _hotkey_manager = register_hotkey(proxy.clone());

        let mut app = App {
            settings,
            paused,
            latest_down: format_rate(0.0),
            latest_up: format_rate(0.0),
            latest_mbps: 0.0,
            today_bytes: 0.0,
            recent_mbps: Vec::new(),
            tray: None,
            widget: None,
            dashboard: None,
            popover: None,
            popover_token: 0,
            last_raise: Instant::now(),
            last_today_refresh: Instant::now(),
            cache,
            web_context: wry::WebContext::new(Some(webview_data_dir())),
            worker_tx,
            pending_usage: HashMap::new(),
            pending_app_days: HashMap::new(),
            widget_visible: false,
            pending_open: false,
            pending_hover: false,
            pending_quit: false,
            trace_first_rate: false,
        };

        event_loop.run(move |event, target, control_flow| {
            *control_flow = ControlFlow::Wait;
            match event {
                Event::NewEvents(StartCause::Init) => {
                    app.start(target, &proxy);
                }
                Event::WindowEvent { window_id, event, .. } => {
                    app.on_window_event(target, window_id, event);
                }
                Event::UserEvent(UserEvent::PageReady(kind)) => {
                    app.on_page_ready(kind);
                }
                Event::UserEvent(UserEvent::Sample { down, up }) => {
                    app.on_sample(down, up);
                }
                Event::UserEvent(UserEvent::Tick) => {
                    if app.pending_quit {
                        *control_flow = ControlFlow::Exit;
                    }
                    app.process_pending(target, &proxy);
                    app.position_widget(target);
                    if app.settings.widget_mode == WidgetMode::Today
                        && app.last_today_refresh.elapsed() >= Duration::from_secs(60)
                    {
                        app.last_today_refresh = Instant::now();
                        app.refresh_today_total();
                    }
                }
                Event::UserEvent(UserEvent::Ipc { kind, msg }) => {
                    app.on_ipc(kind, &msg);
                }
                Event::UserEvent(UserEvent::Menu(e)) => {
                    app.on_menu(&e);
                }
                Event::UserEvent(UserEvent::Tray(e)) => {
                    app.on_tray(&e);
                }
                Event::UserEvent(UserEvent::OpenDashboard) => {
                    app.open_dashboard(target, &proxy);
                }
                Event::UserEvent(UserEvent::UsageDone { key, data }) => {
                    app.on_usage_done(&key, data);
                }
                Event::UserEvent(UserEvent::AppDaysDone { id, days }) => {
                    app.on_app_days_done(id, days);
                }
                Event::UserEvent(UserEvent::TodayTotalDone(total)) => {
                    app.on_today_total_done(total);
                }
                _ => {}
            }
        });
        #[allow(unreachable_code)]
        0
    }

    /// Single-instance guard. Returns the activation event handle when this
    /// process is the primary instance; `None` means another instance is
    /// already running and has been asked to show its dashboard.
    #[cfg(target_os = "windows")]
    fn acquire_single_instance() -> Option<windows::Win32::Foundation::HANDLE> {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent};

        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }
        let mutex_name = wide("Local\\DataMonitorRustSingleInstance");
        let event_name = wide("Local\\DataMonitorActivate");

        unsafe {
            // Leaked on purpose: both handles must live for the process
            // lifetime (the mutex is the lock, the event wakes the primary).
            let Ok(mutex) = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())) else {
                return Some(std::mem::zeroed()); // can't tell: start anyway
            };
            let already = GetLastError() == ERROR_ALREADY_EXISTS;
            let Ok(event) = CreateEventW(None, false, false, PCWSTR(event_name.as_ptr())) else {
                return Some(std::mem::zeroed());
            };
            if already {
                // Warm instance exists: pop its dashboard (instant, no
                // WebView2 cold start) and let this process exit.
                let _ = SetEvent(event);
                return None;
            }
            let _ = mutex; // leaked
            Some(event)
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn acquire_single_instance() -> Option<()> {
        Some(())
    }

    /// Wake the primary instance's dashboard whenever someone double-clicks
    /// the exe again (Event::OpenDashboard handles it on the UI thread).
    /// Takes the raw handle value because HANDLE itself is not `Send`.
    #[cfg(target_os = "windows")]
    fn spawn_activation_watcher(event: usize, proxy: Proxy) {
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::WaitForSingleObject;
        std::thread::spawn(move || {
            let event = HANDLE(event as *mut _);
            unsafe {
                loop {
                    match WaitForSingleObject(event, 60_000) {
                        WAIT_OBJECT_0 => {
                            let _ = proxy.send_event(UserEvent::OpenDashboard);
                        }
                        WAIT_TIMEOUT => continue,
                        _ => break,
                    }
                }
            }
        });
    }

    #[cfg(not(target_os = "windows"))]
    fn spawn_activation_watcher(_event: usize, _proxy: Proxy) {}

    fn register_hotkey(proxy: Proxy) -> Option<global_hotkey::GlobalHotKeyManager> {
        use global_hotkey::{
            hotkey::{Code, HotKey, Modifiers},
            GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
        };
        let manager = match GlobalHotKeyManager::new() {
            Ok(m) => m,
            Err(e) => {
                eprintln!("[hotkey] unavailable: {e}");
                return None;
            }
        };
        let result = (|| -> global_hotkey::Result<()> {
            // Dev/test override: DM_TEST_HOTKEY_KEY=O registers Ctrl+Alt+O
            // instead of Ctrl+Alt+D (useful when the Electron original —
            // which owns Ctrl+Alt+D — is running alongside during testing).
            let key = match std::env::var("DM_TEST_HOTKEY_KEY")
                .ok()
                .as_deref()
                .map(|s| s.to_ascii_uppercase())
                .as_deref()
            {
                Some("A") => Code::KeyA,
                Some("B") => Code::KeyB,
                Some("C") => Code::KeyC,
                Some("E") => Code::KeyE,
                Some("F") => Code::KeyF,
                Some("G") => Code::KeyG,
                Some("H") => Code::KeyH,
                Some("I") => Code::KeyI,
                Some("J") => Code::KeyJ,
                Some("K") => Code::KeyK,
                Some("L") => Code::KeyL,
                Some("M") => Code::KeyM,
                Some("N") => Code::KeyN,
                Some("O") => Code::KeyO,
                Some("P") => Code::KeyP,
                Some("Q") => Code::KeyQ,
                Some("R") => Code::KeyR,
                Some("S") => Code::KeyS,
                Some("T") => Code::KeyT,
                Some("U") => Code::KeyU,
                Some("V") => Code::KeyV,
                Some("W") => Code::KeyW,
                Some("X") => Code::KeyX,
                Some("Y") => Code::KeyY,
                Some("Z") => Code::KeyZ,
                _ => Code::KeyD,
            };
            let hotkey = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), key);
            manager.register(hotkey)?;
            eprintln!("[hotkey] registered Ctrl+Alt+{key:?} id={}", hotkey.id);
            let hotkey_id = hotkey.id;
            std::thread::spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                loop {
                    match receiver.recv() {
                        Ok(event) => {
                            if event.state == HotKeyState::Pressed && event.id == hotkey_id {
                                let _ = proxy.send_event(UserEvent::OpenDashboard);
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
            Ok(())
        })();
        match result {
            Ok(()) => Some(manager),
            Err(e) => {
                eprintln!("[hotkey] registration failed: {e}");
                None
            }
        }
    }

    fn sampler_thread(proxy: Proxy, paused: Arc<AtomicBool>) {
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (proxy, paused);
        }
        #[cfg(target_os = "windows")]
        {
            use data_monitor::sampler::read_active_counters;
            use data_monitor::usage::now_unix_ms;
            let mut smoother = RateSmoother::new();
            let mut last_index: Option<u32> = None;
            let mut have_rate = false;
            loop {
                if paused.load(Ordering::Relaxed) {
                    smoother.reset();
                    last_index = None;
                    have_rate = false;
                } else if let Some(c) = read_active_counters() {
                    if last_index != Some(c.index) {
                        smoother.reset();
                        last_index = Some(c.index);
                    }
                    if let Some((down, up)) = smoother.push(now_unix_ms(), c.rx, c.tx) {
                        have_rate = true;
                        let _ = proxy.send_event(UserEvent::Sample { down, up });
                    }
                }
                // Until the first rate exists, poll at 300 ms so real numbers
                // land ~0.3 s after launch instead of ~1 s. The smoother's
                // 0.2 s minimum interval is still satisfied; after that the
                // cadence is the normal 1 Hz.
                let delay = if have_rate { 1000 } else { 300 };
                std::thread::sleep(Duration::from_millis(delay));
            }
        }
    }

    // -- tray icon artwork ---------------------------------------------------

    fn tray_icon_rgba() -> (Vec<u8>, u32, u32) {
        let (w, h) = (32u32, 32u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        let mut set = |x: i32, y: i32, c: [u8; 4]| {
            if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                let i = ((y as u32 * w + x as u32) * 4) as usize;
                px[i..i + 4].copy_from_slice(&c);
            }
        };
        // rounded-square tile
        let bg = [27u8, 27, 31, 255];
        let r = 7i32;
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let dx = std::cmp::max(r - x, x - (w as i32 - 1 - r)).max(0);
                let dy = std::cmp::max(r - y, y - (h as i32 - 1 - r)).max(0);
                if dx * dx + dy * dy <= r * r || (x >= r && x < w as i32 - r) || (y >= r && y < h as i32 - r) {
                    set(x, y, bg);
                }
            }
        }
        // down arrow (blue) left, up arrow (green) right
        let down = [124u8, 196, 255, 255];
        let up = [127u8, 214, 164, 255];
        for y in 8..20 {
            for x in 9..13 {
                set(x, y, down);
            }
        }
        for (i, y) in (20..26).enumerate() {
            for x in (7 - i as i32)..=(14 + i as i32) {
                if x >= 7 && x <= 14 {
                    set(x, y, down);
                }
            }
        }
        for y in 12..24 {
            for x in 20..24 {
                set(x, y, up);
            }
        }
        for (i, y) in (6..12).rev().enumerate() {
            for x in (18 + i as i32)..=(25 - i as i32) {
                if x >= 18 && x <= 25 {
                    set(x, y, up);
                }
            }
        }
        (px, w, h)
    }

    // -- menus ----------------------------------------------------------------

    fn readout_submenu(s: &Settings) -> Submenu {
        let sub = Submenu::new("Readout", true);
        let speed = CheckMenuItem::with_id(
            "mode-speed",
            "Live speed",
            true,
            s.widget_mode == WidgetMode::Speed,
            None,
        );
        let today = CheckMenuItem::with_id(
            "mode-today",
            "Today's total",
            true,
            s.widget_mode == WidgetMode::Today,
            None,
        );
        let compact =
            CheckMenuItem::with_id("compact", "Compact (no units)", true, s.compact, None);
        let thresholds =
            CheckMenuItem::with_id("thresholds", "Colour by speed", true, s.thresholds, None);
        let _ = sub.append_items(&[
            &speed,
            &today,
            &PredefinedMenuItem::separator(),
            &compact,
            &thresholds,
        ]);
        sub
    }

    fn theme_submenu(s: &Settings) -> Submenu {
        let sub = Submenu::new("Theme", true);
        let sys = CheckMenuItem::with_id("theme-system", "Match Windows", true, s.theme == Theme::System, None);
        let dark = CheckMenuItem::with_id("theme-dark", "Dark", true, s.theme == Theme::Dark, None);
        let light = CheckMenuItem::with_id("theme-light", "Light", true, s.theme == Theme::Light, None);
        let _ = sub.append_items(&[&sys, &dark, &light]);
        sub
    }

    fn build_tray_menu(s: &Settings, paused: bool) -> Menu {
        let menu = Menu::new();
        let open = MenuItem::with_id("open-dashboard", "Open dashboard", true, None);
        let readout = readout_submenu(s);
        let theme = theme_submenu(s);
        let autostart = CheckMenuItem::with_id(
            "autostart",
            "Start at login",
            true,
            data_monitor::autostart::enabled(),
            None,
        );
        let pause = CheckMenuItem::with_id("pause", "Pause collection", true, paused, None);
        let quit = MenuItem::with_id("quit", "Quit", true, None);
        let _ = menu.append_items(&[
            &open,
            &PredefinedMenuItem::separator(),
            &readout,
            &theme,
            &autostart,
            &PredefinedMenuItem::separator(),
            &pause,
            &PredefinedMenuItem::separator(),
            &quit,
        ]);
        menu
    }

    fn build_widget_menu(s: &Settings) -> Menu {
        let menu = Menu::new();
        let readout = readout_submenu(s);
        let open = MenuItem::with_id("open-dashboard", "Open dashboard", true, None);
        let quit = MenuItem::with_id("quit", "Quit", true, None);
        let _ = menu.append_items(&[
            &readout,
            &PredefinedMenuItem::separator(),
            &open,
            &PredefinedMenuItem::separator(),
            &quit,
        ]);
        menu
    }

    // -- App impl ---------------------------------------------------------------

    impl App {
        fn start(&mut self, target: &EventLoopWindowTarget<UserEvent>, proxy: &Proxy) {
            // Widget window first (hidden; positioned by position_widget).
            self.widget = Some(self.create_surface(target, proxy, SurfaceKind::Widget));
            trace("widget webview built");
            // Show the widget before anything else so it paints first.
            self.position_widget(target);
            self.push_widget();
            trace("widget shown");
            // Tray icon (created after Init per tray-icon docs).
            let (rgba, w, h) = tray_icon_rgba();
            if let Ok(icon) = Icon::from_rgba(rgba, w, h) {
                let menu = build_tray_menu(&self.settings, self.paused.load(Ordering::Relaxed));
                match TrayIconBuilder::new()
                    .with_menu(Box::new(menu))
                    .with_tooltip("Data monitor")
                    .with_icon(icon)
                    .build()
                {
                    Ok(tray) => self.tray = Some(tray),
                    Err(e) => eprintln!("[tray] failed: {e}"),
                }
            }
            trace("tray created");
            self.broadcast_settings();
            self.deliver_paused();
            self.last_today_refresh = Instant::now();
            // Only the widget's today mode needs usage data at launch, and
            // then only the fast today-only query — the full 59-day read is
            // deferred until the dashboard or popover actually asks for it.
            if self.settings.widget_mode == WidgetMode::Today {
                self.refresh_today_total();
            }
            // Dev/test hooks (mirrors the Electron app's env-flag extras):
            // DM_TEST_OPEN_DASHBOARD=1 opens the dashboard once at startup,
            // DM_TEST_HOVER=1 shows the hover popover once at startup.
            if std::env::var_os("DM_TEST_OPEN_DASHBOARD").is_some_and(|v| v == "1") {
                self.pending_open = true;
            }
            if std::env::var_os("DM_TEST_HOVER").is_some_and(|v| v == "1") {
                self.pending_hover = true;
            }
        }

        fn on_page_ready(&mut self, kind: SurfaceKind) {
            let value = self.settings.to_json_value();
            let dark = taskbar::effective_dark(self.settings.theme.as_str());
            match kind {
                SurfaceKind::Widget => {
                    trace("widget page finished");
                    if let Some(w) = &self.widget {
                        Self::deliver_theme(w, dark);
                        Self::deliver(w, "settings", &value);
                        Self::deliver(
                            w,
                            "paused",
                            &json!(self.paused.load(Ordering::Relaxed)),
                        );
                    }
                    self.push_widget();
                }
                SurfaceKind::Dashboard => {
                    if let Some(d) = &self.dashboard {
                        Self::deliver_theme(d, dark);
                        Self::deliver(d, "settings", &value);
                    }
                }
                SurfaceKind::Popover => {
                    if let Some(p) = &self.popover {
                        Self::deliver_theme(p, dark);
                    }
                }
            }
        }

        fn make_webview(
            &mut self,
            window: &Window,
            proxy: &Proxy,
            kind: SurfaceKind,
            html: &'static str,
            file: &'static str,
        ) -> wry::WebView {
            let theme = if taskbar::effective_dark(self.settings.theme.as_str()) {
                "dark"
            } else {
                "light"
            };
            let p = proxy.clone();
            let p_load = proxy.clone();
            let mut builder = wry::WebViewBuilder::new_with_web_context(&mut self.web_context)
                .with_custom_protocol("datamonitor".to_string(), move |_id, _req| {
                    wry::http::Response::builder()
                        .header("Content-Type", "text/html; charset=utf-8")
                        .body(std::borrow::Cow::Borrowed(html.as_bytes()))
                        .expect("protocol response")
                })
                .with_url(format!("datamonitor://localhost/{file}?theme={theme}"))
                .with_transparent(kind != SurfaceKind::Dashboard)
                // Initial state is pushed on DOM-ready, not from the shell:
                // evaluate_script can race the page script and be lost.
                .with_on_page_load_handler(move |event, _url| {
                    if matches!(event, wry::PageLoadEvent::Finished) {
                        let _ = p_load.send_event(UserEvent::PageReady(kind));
                    }
                })
                .with_ipc_handler(move |req: wry::http::Request<String>| {
                    let _ = p.send_event(UserEvent::Ipc {
                        kind,
                        msg: req.body().clone(),
                    });
                });
            // Startup-oriented browser flags (keep wry's defaults, then stop
            // WebView2 doing background update/sync network work at launch).
            #[cfg(target_os = "windows")]
            {
                use wry::WebViewBuilderExtWindows as _;
                builder = builder.with_additional_browser_args(
                    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
                     --disable-component-update --disable-background-networking \
                     --no-first-run --disable-sync --disable-domain-reliability",
                );
            }
            builder.build(window).expect("webview")
        }

        fn create_surface(
            &mut self,
            target: &EventLoopWindowTarget<UserEvent>,
            proxy: &Proxy,
            kind: SurfaceKind,
        ) -> Surface {
            #[cfg(target_os = "windows")]
            use tao::platform::windows::WindowBuilderExtWindows as _;
            let (rgba, iw, ih) = tray_icon_rgba();
            let icon = tao::window::Icon::from_rgba(rgba, iw, ih).ok();
            let mut builder = WindowBuilder::new();
            builder = match kind {
                SurfaceKind::Widget => builder
                    .with_title("Data Monitor")
                    .with_inner_size(tao::dpi::LogicalSize::new(WIDGET_WIDTH, WIDGET_HEIGHT))
                    .with_decorations(false)
                    .with_transparent(true)
                    .with_always_on_top(true)
                    .with_focusable(false)
                    .with_resizable(false)
                    .with_minimizable(false)
                    .with_maximizable(false)
                    .with_skip_taskbar(true)
                    .with_visible(false)
                    .with_window_icon(icon),
                SurfaceKind::Popover => builder
                    .with_title("Data Monitor")
                    .with_inner_size(tao::dpi::LogicalSize::new(POPOVER_WIDTH, POPOVER_HEIGHT))
                    .with_decorations(false)
                    .with_transparent(true)
                    .with_always_on_top(true)
                    .with_focusable(false)
                    .with_resizable(false)
                    .with_minimizable(false)
                    .with_maximizable(false)
                    .with_skip_taskbar(true)
                    .with_visible(false)
                    .with_window_icon(icon),
                SurfaceKind::Dashboard => builder
                    .with_title("Data Monitor")
                    .with_inner_size(tao::dpi::LogicalSize::new(980, 760))
                    .with_min_inner_size(tao::dpi::LogicalSize::new(560, 600))
                    .with_visible(false)
                    .with_skip_taskbar(true)
                    .with_window_icon(icon),
            };
            #[cfg(target_os = "windows")]
            {
                builder = builder.with_undecorated_shadow(false);
            }
            let window = builder.build(target).expect("window");

            let (html, file) = match kind {
                SurfaceKind::Widget => (WIDGET_HTML, "widget.html"),
                SurfaceKind::Popover => (POPOVER_HTML, "popover.html"),
                SurfaceKind::Dashboard => (DASHBOARD_HTML, "dashboard.html"),
            };
            let webview = self.make_webview(&window, proxy, kind, html, file);
            if kind == SurfaceKind::Popover {
                let _ = window.set_ignore_cursor_events(true);
            }
            Surface { window, webview }
        }

        fn open_dashboard(&mut self, target: &EventLoopWindowTarget<UserEvent>, proxy: &Proxy) {
            if let Some(d) = &self.dashboard {
                d.window.set_visible(true);
                d.window.set_focus();
                return;
            }
            let surface = self.create_surface(target, proxy, SurfaceKind::Dashboard);
            surface.window.set_visible(true);
            surface.window.set_focus();
            self.dashboard = Some(surface);
            self.broadcast_settings();
        }

        fn on_window_event(
            &mut self,
            _target: &EventLoopWindowTarget<UserEvent>,
            window_id: WindowId,
            event: WindowEvent,
        ) {
            // Dashboard close hides (reopen reuses the loaded page).
            if matches!(event, WindowEvent::CloseRequested) {
                if let Some(d) = &self.dashboard {
                    if d.id() == window_id {
                        d.window.set_visible(false);
                        return;
                    }
                }
            }
            if let WindowEvent::Resized(size) = event {
                for surf in [&self.dashboard, &self.popover] {
                    if let Some(s) = surf {
                        if s.id() == window_id {
                            let _ = s.webview.set_bounds(wry::Rect {
                                position: tao::dpi::PhysicalPosition::new(0, 0).into(),
                                size: tao::dpi::PhysicalSize::new(size.width, size.height).into(),
                            });
                        }
                    }
                }
            }
        }

        // -- geometry -----------------------------------------------------------

        fn position_widget(&mut self, _target: &EventLoopWindowTarget<UserEvent>) {
            let Some(widget) = &self.widget else { return };
            let window = &widget.window;

            if std::env::var_os("WIDGET_PREVIEW").is_some_and(|v| v == "1") {
                window.set_outer_position(tao::dpi::PhysicalPosition::new(800, 500));
                if !self.widget_visible {
                    window.set_visible(true);
                    self.widget_visible = true;
                }
                return;
            }

            let scale = window.scale_factor();
            let Some(geo) = taskbar::get_taskbar_geometry() else {
                if self.widget_visible {
                    window.set_visible(false);
                    self.widget_visible = false;
                }
                return;
            };

            // Screen physical height of the primary display.
            let screen_height_px = primary_screen_height_px(window);

            let bar_hidden = (geo.top as f64) > screen_height_px - 20.0;
            if bar_hidden || taskbar::should_hide_for_fullscreen() {
                if self.widget_visible {
                    window.set_visible(false);
                    self.widget_visible = false;
                }
                return;
            }

            let width_px = (WIDGET_WIDTH as f64 * scale).round() as i32;
            let height_px = (WIDGET_HEIGHT as f64 * scale).round() as i32;
            let notify_left = geo
                .notify_left
                .unwrap_or_else(|| geo.right - (120.0 * scale).round() as i32);

            let mut x_px_opt: Option<i32> = None;
            if let Some(start_left) = geo.start_left {
                x_px_opt = Some(start_left - width_px - (18.0 * scale).round() as i32);
            }
            let x_px = match x_px_opt {
                Some(x) if x >= geo.left + 8 => x,
                _ => notify_left - width_px - (GAP_DIP * scale).round() as i32,
            };
            let y_px = geo.top + (geo.height - height_px) / 2;

            window.set_outer_position(tao::dpi::PhysicalPosition::new(x_px, y_px));
            if !self.widget_visible {
                window.set_visible(true);
                self.widget_visible = true;
            }
            if self.last_raise.elapsed() >= Duration::from_millis(500) {
                window.set_always_on_top(true);
                self.last_raise = Instant::now();
            }
        }

        // -- pushes to renderers --------------------------------------------------

        fn deliver(surface: &Surface, channel: &str, value: &Value) {
            let js = format!(
                "window.__deliver({}, {})",
                serde_json::to_string(channel).unwrap(),
                serde_json::to_string(value).unwrap()
            );
            if let Err(e) = surface.webview.evaluate_script(&js) {
                eprintln!("[deliver:{channel}] evaluate failed: {e}");
            }
        }

        fn deliver_theme(surface: &Surface, dark: bool) {
            let mode = if dark { "dark" } else { "light" };
            let _ = surface.webview.evaluate_script(&format!("window.__setTheme('{mode}')"));
        }

        fn resolve(surface: &Surface, id: u32, value: Value) {
            Self::deliver(surface, "resolve", &json!({"id": id, "value": value}));
        }

        fn push_widget(&self) {
            let Some(w) = &self.widget else { return };
            let payload = if self.settings.widget_mode == WidgetMode::Today {
                let total = format_bytes(self.today_bytes);
                json!({"kind": "total", "text": total.text, "unit": total.unit, "compact": self.settings.compact})
            } else {
                json!({
                    "kind": "speed",
                    "down": {"text": self.latest_down.text, "unit": self.latest_down.unit},
                    "up": {"text": self.latest_up.text, "unit": self.latest_up.unit},
                    "compact": self.settings.compact,
                    "thresholds": self.settings.thresholds,
                    "mbps": self.latest_mbps,
                })
            };
            Self::deliver(w, "widget", &payload);
        }

        fn deliver_paused(&self) {
            if let Some(w) = &self.widget {
                Self::deliver(w, "paused", &json!(self.paused.load(Ordering::Relaxed)));
            }
        }

        fn broadcast_settings(&self) {
            let value = self.settings.to_json_value();
            let dark = taskbar::effective_dark(self.settings.theme.as_str());
            if let Some(w) = &self.widget {
                Self::deliver(w, "settings", &value);
                Self::deliver_theme(w, dark);
            }
            if let Some(d) = &self.dashboard {
                Self::deliver(d, "settings", &value);
                Self::deliver_theme(d, dark);
            }
            if let Some(p) = &self.popover {
                Self::deliver_theme(p, dark);
            }
        }

        fn refresh_tray_menu(&self) {
            if let Some(tray) = &self.tray {
                let menu = build_tray_menu(&self.settings, self.paused.load(Ordering::Relaxed));
                tray.set_menu(Some(Box::new(menu)));
            }
        }

        // -- sampler ---------------------------------------------------------------

        fn on_sample(&mut self, down_bps: f64, up_bps: f64) {
            if self.paused.load(Ordering::Relaxed) {
                return;
            }
            if !self.trace_first_rate {
                self.trace_first_rate = true;
                trace(&format!(
                    "first rate event: {:.1} / {:.1} B/s",
                    down_bps, up_bps
                ));
            }
            self.latest_down = format_rate(down_bps);
            self.latest_up = format_rate(up_bps);
            self.latest_mbps = (down_bps + up_bps) * 8.0 / 1e6;

            self.recent_mbps.push(self.latest_mbps);
            if self.recent_mbps.len() > 60 {
                self.recent_mbps.remove(0);
            }

            if let Some(d) = &self.dashboard {
                if window_visible(&d.window) {
                    Self::deliver(
                        d,
                        "sample",
                        &json!({
                            "down": {"text": self.latest_down.text, "unit": self.latest_down.unit},
                            "up": {"text": self.latest_up.text, "unit": self.latest_up.unit},
                        }),
                    );
                }
            }
            self.push_widget();

            if let Some(tray) = &self.tray {
                let tail: Vec<f64> = self.recent_mbps.iter().rev().take(40).rev().cloned().collect();
                let tip = format!(
                    "↓ {} {}   ↑ {} {}\n{}",
                    self.latest_down.text,
                    self.latest_down.unit,
                    self.latest_up.text,
                    self.latest_up.unit,
                    sparkline(&tail)
                );
                let tip: String = tip.chars().take(120).collect();
                let _ = tray.set_tooltip(Some(tip));
            }
        }

        // -- usage plumbing -----------------------------------------------------------

        fn enqueue_usage(&mut self, target: UsageTarget, apps_start: &str, apps_end: &str) {
            let key = format!("{apps_start}|{apps_end}");
            if let Some(data) = self.cache.peek_usage(apps_start, apps_end) {
                self.deliver_usage_target(&target, Some(&data));
                return;
            }
            if let Some(list) = self.pending_usage.get_mut(&key) {
                list.push(target);
                return;
            }
            self.pending_usage.insert(key.clone(), vec![target]);
            let _ = self.worker_tx.send(WorkerTask::Usage {
                key,
                apps_start: apps_start.to_string(),
                apps_end: apps_end.to_string(),
            });
        }

        fn on_usage_done(&mut self, key: &str, data: Option<Arc<UsageData>>) {
            let Some(targets) = self.pending_usage.remove(key) else {
                return;
            };
            for t in &targets {
                self.deliver_usage_target(t, data.as_deref());
                // `data` moved into Arc clone semantics: deliver borrows.
            }
        }

        fn deliver_usage_target(&mut self, target: &UsageTarget, data: Option<&UsageData>) {
            match target {
                UsageTarget::Dashboard => {
                    // The full response already contains today's bucket —
                    // refresh the widget total from it for free.
                    if let Some(u) = data {
                        if let Some(today) = u.days.last() {
                            self.today_bytes = today.rx + today.tx;
                        }
                    }
                    if let Some(d) = &self.dashboard {
                        let value = data.map(|u| serde_json::to_value(u).unwrap_or(Value::Null)).unwrap_or(Value::Null);
                        Self::deliver(d, "usage", &value);
                    }
                    if self.settings.widget_mode == WidgetMode::Today {
                        self.push_widget();
                    }
                }
                UsageTarget::Popover(token) => {
                    if *token != self.popover_token {
                        return;
                    }
                    if let Some(p) = &self.popover {
                        let value = data.map(|u| serde_json::to_value(u).unwrap_or(Value::Null)).unwrap_or(Value::Null);
                        Self::deliver(p, "popover", &value);
                        p.window.set_visible(true);
                    }
                }
            }
        }

        /// Fast today-only refresh (one per-day WinRT query, ~10x cheaper
        /// than the full history read). Used at launch and every 60 s.
        fn refresh_today_total(&mut self) {
            let _ = self.worker_tx.send(WorkerTask::TodayTotal);
        }

        fn on_today_total_done(&mut self, total: Option<f64>) {
            if let Some(total) = total {
                self.today_bytes = total;
                if self.settings.widget_mode == WidgetMode::Today {
                    self.push_widget();
                }
            }
        }

        fn on_app_days_done(&mut self, id: u32, days: Option<Arc<Vec<DayUsage>>>) {
            let Some(_surface_tag) = self.pending_app_days.remove(&id) else {
                return;
            };
            if let Some(d) = &self.dashboard {
                let value: Value = match &days {
                    Some(days) => serde_json::to_value(&**days).unwrap_or(Value::Null),
                    None => Value::Null,
                };
                Self::resolve(d, id, value);
            }
        }

        // -- settings -------------------------------------------------------------------

        fn apply_theme(&mut self, theme: Theme) {
            self.settings.theme = theme;
            self.settings.save();
            self.refresh_tray_menu();
            self.broadcast_settings();
        }

        fn update_settings(&mut self, patch: &Value) -> Value {
            self.settings.apply_patch(patch);
            self.settings.save();
            self.refresh_tray_menu();
            self.broadcast_settings();
            self.push_widget();
            if self.settings.widget_mode == WidgetMode::Today {
                self.refresh_today_total();
            }
            self.settings.to_json_value()
        }

        fn set_paused(&mut self, paused: bool) {
            self.paused.store(paused, Ordering::Relaxed);
            self.deliver_paused();
            self.refresh_tray_menu();
        }

        // -- IPC ---------------------------------------------------------------------------

        fn on_ipc(&mut self, kind: SurfaceKind, msg: &str) {
            let Ok(value) = serde_json::from_str::<Value>(msg) else {
                return;
            };
            match value.get("kind").and_then(|v| v.as_str()) {
                Some("call") => self.on_call(kind, &value),
                Some("event") => self.on_event(kind, &value),
                _ => {}
            }
        }

        fn on_call(&mut self, kind: SurfaceKind, value: &Value) {
            let Some(id) = value.get("id").and_then(|v| v.as_u64()).map(|v| v as u32) else {
                return;
            };
            let method = value.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let payload = value.get("payload").cloned().unwrap_or(Value::Null);
            match (kind, method) {
                (_, "get-settings") => {
                    if kind == SurfaceKind::Dashboard {
                        if let Some(d) = &self.dashboard {
                            let v = self.settings.to_json_value();
                            Self::resolve(d, id, v);
                        }
                    }
                }
                (_, "update-settings") => {
                    let v = self.update_settings(&payload);
                    if kind == SurfaceKind::Dashboard {
                        if let Some(d) = &self.dashboard {
                            Self::resolve(d, id, v);
                        }
                    }
                }
                (SurfaceKind::Dashboard, "app-days") => {
                    let app_id = payload.get("appId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let start = payload.get("start").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let end = payload.get("end").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if app_id.is_empty() || start.is_empty() || end.is_empty() {
                        if let Some(d) = &self.dashboard {
                            Self::resolve(d, id, Value::Null);
                        }
                        return;
                    }
                    if let Some(days) = self.cache.peek_app_days(&app_id, &start, &end) {
                        if let Some(d) = &self.dashboard {
                            let v = serde_json::to_value(&*days).unwrap_or(Value::Null);
                            Self::resolve(d, id, v);
                        }
                        return;
                    }
                    self.pending_app_days.insert(id, 0);
                    let _ = self.worker_tx.send(WorkerTask::AppDays { id, app_id, start, end });
                }
                _ => {}
            }
        }

        fn on_event(&mut self, kind: SurfaceKind, value: &Value) {
            let name = value.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let payload = value.get("payload").cloned().unwrap_or(Value::Null);
            match name {
                "open-dashboard" => {
                    // Need the event-loop target + proxy; stash a request and
                    // let the Tick handler open it on the next pass (<=150ms).
                    // Simpler: handled via a pending flag processed in Tick.
                    self.pending_open = true;
                }
                "request-usage" => {
                    let start = payload.get("appsStart").and_then(|v| v.as_str()).unwrap_or("");
                    let end = payload.get("appsEnd").and_then(|v| v.as_str()).unwrap_or("");
                    self.enqueue_usage(UsageTarget::Dashboard, start, end);
                }
                "widget-hover-start" => {
                    if kind == SurfaceKind::Widget {
                        self.pending_hover = true;
                    }
                }
                "widget-hover-end" => {
                    if kind == SurfaceKind::Widget {
                        self.hide_popover();
                    }
                }
                "set-theme" => {
                    if let Some(t) = payload.as_str().and_then(Theme::parse) {
                        self.apply_theme(t);
                    }
                }
                "widget-context" => {
                    if kind == SurfaceKind::Widget {
                        self.show_widget_menu();
                    }
                }
                _ => {}
            }
        }

        fn hide_popover(&mut self) {
            self.popover_token += 1;
            if let Some(p) = &self.popover {
                p.window.set_visible(false);
            }
        }

        fn show_widget_menu(&self) {
            // Menu popups need the widget HWND; performed on the next Tick
            // via pending flag would lose the cursor position, so show here
            // using the stored window handle (direct Win32 call is safe from
            // the UI thread — IPC is dispatched on it).
            if let Some(w) = &self.widget {
                let menu = build_widget_menu(&self.settings);
                show_menu_at_window(&menu, &w.window);
            }
        }

        // -- menu / tray ---------------------------------------------------------------------

        fn on_menu(&mut self, event: &MenuEvent) {
            match event.id.0.as_str() {
                "open-dashboard" => {
                    self.pending_open = true;
                }
                "mode-speed" => {
                    self.update_settings(&json!({"widgetMode": "speed"}));
                }
                "mode-today" => {
                    self.update_settings(&json!({"widgetMode": "today"}));
                    self.refresh_today_total();
                }
                "compact" => {
                    let v = !self.settings.compact;
                    self.update_settings(&json!({"compact": v}));
                }
                "thresholds" => {
                    let v = !self.settings.thresholds;
                    self.update_settings(&json!({"thresholds": v}));
                }
                "theme-system" => self.apply_theme(Theme::System),
                "theme-dark" => self.apply_theme(Theme::Dark),
                "theme-light" => self.apply_theme(Theme::Light),
                "autostart" => {
                    let want = !data_monitor::autostart::enabled();
                    if !data_monitor::autostart::set(want) {
                        eprintln!("[autostart] failed to update Startup shortcut");
                    }
                    self.refresh_tray_menu();
                }
                "pause" => {
                    let v = !self.paused.load(Ordering::Relaxed);
                    self.set_paused(v);
                }
                "quit" => {
                    self.pending_quit = true;
                }
                _ => {}
            }
        }

        fn on_tray(&mut self, event: &TrayIconEvent) {
            // Left click opens the dashboard (right click shows the menu,
            // handled natively by tray-icon/muda on Windows).
            if let TrayIconEvent::Click { button, button_state, .. } = event {
                use tray_icon::{MouseButton, MouseButtonState};
                if *button == MouseButton::Left && *button_state == MouseButtonState::Up {
                    self.pending_open = true;
                }
            }
        }
    }

    /// WebView2 data dir: %LOCALAPPDATA%\taskbar-data-monitor\WebView2.
    /// (The wry default sits beside the exe, which breaks read-only installs.)
    fn webview_data_dir() -> std::path::PathBuf {
        let dir = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir())
            .join("taskbar-data-monitor")
            .join("WebView2");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn window_visible(window: &Window) -> bool {
        window.is_visible()
    }

    fn sparkline(values: &[f64]) -> String {
        const GLYPHS: &[char] = &[' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        let max = values.iter().cloned().fold(0.0001f64, f64::max);
        values
            .iter()
            .map(|v| {
                let idx = ((v / max) * (GLYPHS.len() - 1) as f64).round() as usize;
                GLYPHS[idx.min(GLYPHS.len() - 1)]
            })
            .collect()
    }

    fn primary_screen_height_px(window: &Window) -> f64 {
        if let Some(m) = window.current_monitor() {
            return m.size().height as f64;
        }
        1080.0
    }

    #[cfg(target_os = "windows")]
    fn show_menu_at_window(menu: &Menu, window: &Window) {
        use tao::platform::windows::WindowExtWindows;
        #[allow(unsafe_code)]
        unsafe {
            menu.show_context_menu_for_hwnd(window.hwnd() as _, None);
        }
    }
    #[cfg(not(target_os = "windows"))]
    fn show_menu_at_window(_menu: &Menu, _window: &Window) {}

    // Fields used by pending-flag handlers (open dashboard / hover) that run
    // on Tick where the event-loop target is available.
    impl App {
        fn process_pending(
            &mut self,
            target: &EventLoopWindowTarget<UserEvent>,
            proxy: &Proxy,
        ) {
            if self.pending_open {
                self.pending_open = false;
                self.open_dashboard(target, proxy);
            }
            if self.pending_hover {
                self.pending_hover = false;
                self.show_popover(target, proxy);
            }
        }

        fn show_popover(&mut self, target: &EventLoopWindowTarget<UserEvent>, proxy: &Proxy) {
            if self.widget.is_none() || !self.widget_visible {
                return;
            }
            self.popover_token += 1;
            let token = self.popover_token;

            if self.popover.is_none() {
                self.popover = Some(self.create_surface(target, proxy, SurfaceKind::Popover));
                let dark = taskbar::effective_dark(self.settings.theme.as_str());
                if let Some(p) = &self.popover {
                    Self::deliver_theme(p, dark);
                }
            }

            // Position: centred over the widget, above it (below if no room).
            // Snapshot plain values first: create_surface above needed &mut self.
            let (wpos, wsize, scale, work) = {
                let widget = self.widget.as_ref().expect("widget checked above");
                (
                    widget.window.outer_position().unwrap_or_else(|_| {
                        tao::dpi::PhysicalPosition::new(0, 0)
                    }),
                    widget.window.inner_size(),
                    widget.window.scale_factor(),
                    work_area_of(&widget.window),
                )
            };
            let (area_x, area_y, area_w, _area_h) = work;
            let (mut x, mut y) = (
                wpos.x + (wsize.width as i32) / 2 - (POPOVER_WIDTH as f64 * scale) as i32 / 2,
                wpos.y - (POPOVER_HEIGHT as f64 * scale) as i32 - (10.0 * scale) as i32,
            );
            let pw = (POPOVER_WIDTH as f64 * scale) as i32;
            let _ph = (POPOVER_HEIGHT as f64 * scale) as i32;
            x = x.clamp(area_x + 8, (area_x + area_w - pw - 8).max(area_x + 8));
            if y < area_y + 8 {
                y = wpos.y + wsize.height as i32 + (10.0 * scale) as i32;
            }
            if let Some(p) = &self.popover {
                p.window.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));
            }
            self.enqueue_usage(UsageTarget::Popover(token), "", "");
        }
    }

    fn work_area_of(window: &Window) -> (i32, i32, i32, i32) {
        // tao's MonitorHandle has no work area; ask Win32 (rcWork excludes
        // the taskbar) for the monitor nearest the widget.
        #[cfg(target_os = "windows")]
        {
            use tao::platform::windows::WindowExtWindows;
            use windows::Win32::Foundation::HWND;
            use windows::Win32::Graphics::Gdi::*;

            let hwnd = HWND(window.hwnd() as *mut _);
            unsafe {
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFOEXW::default();
                info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
                if GetMonitorInfoW(mon, &mut info.monitorInfo).as_bool() {
                    let r = info.monitorInfo.rcWork;
                    return (r.left, r.top, r.right - r.left, r.bottom - r.top);
                }
            }
        }
        if let Some(m) = window.current_monitor() {
            let p = m.position();
            let s = m.size();
            return (p.x, p.y, s.width as i32, s.height as i32);
        }
        (0, 0, 1920, 1040)
    }
}
