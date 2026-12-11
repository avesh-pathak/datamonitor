//! Windows usage history via WinRT — native replacement for `usage.ps1` /
//! `appdays.ps1`. Same queries, same JSON shape, same caching policy
//! (30 s for usage, 5 min for per-app days — the cache lives here).

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, TimeZone};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize)]
pub struct DayUsage {
    pub date: String,
    pub rx: f64,
    pub tx: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HourUsage {
    pub hour: u32,
    pub rx: f64,
    pub tx: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HourBucket {
    pub rx: f64,
    pub tx: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppUsage {
    pub name: String,
    pub id: String,
    pub rx: f64,
    pub tx: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageData {
    pub profile: String,
    #[serde(rename = "generatedAt")]
    pub generated_at: String,
    pub days: Vec<DayUsage>,
    pub hours: Vec<HourUsage>,
    #[serde(rename = "hoursFrom")]
    pub hours_from: String,
    #[serde(rename = "hoursAll")]
    pub hours_all: Vec<HourBucket>,
    pub apps: Vec<AppUsage>,
}

// WinRT `IAsyncOperation<T>` is awaited synchronously via
// `windows_future::IAsyncOperation::get()` (blocks on a completion event) —
// these queries run on worker threads, never the UI thread.

// ---------------------------------------------------------------------------
// WinRT date conversion (ticks: 100 ns since 1601-01-01 UTC)
// ---------------------------------------------------------------------------

const EPOCH_DIFF_SECS: i64 = 11_644_473_600;

fn ticks_from_unix_secs(secs: i64, nanos: u32) -> i64 {
    (secs + EPOCH_DIFF_SECS) * 10_000_000 + (nanos / 100) as i64
}

fn local_midnight(date: NaiveDate) -> DateTime<Local> {
    let naive = date.and_hms_opt(0, 0, 0).unwrap();
    Local
        .from_local_datetime(&naive)
        .earliest()
        .unwrap_or_else(|| Local.timestamp_opt(0, 0).unwrap())
}

fn ticks_from_local(dt: &DateTime<Local>) -> i64 {
    let secs = dt.timestamp();
    let nanos = dt.timestamp_subsec_nanos();
    ticks_from_unix_secs(secs, nanos)
}

fn parse_wall_datetime(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim();
    // Accept JS `Date.toISOString()`, offset RFC3339, and naive local strings.
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.naive_local());
    }
    if let Ok(n) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(n);
    }
    if let Ok(d) = NaiveDate::parse_from_str(&s[..10.min(s.len())], "%Y-%m-%d") {
        return Some(d.and_hms_opt(0, 0, 0).unwrap());
    }
    None
}

fn wall_to_local_ticks(wall: NaiveDateTime) -> i64 {
    let dt = Local
        .from_local_datetime(&wall)
        .earliest()
        .unwrap_or_else(|| Local.timestamp_opt(0, 0).unwrap());
    ticks_from_local(&dt)
}

// ---------------------------------------------------------------------------
// friendly names (port of Get-FriendlyName in usage.ps1)
// ---------------------------------------------------------------------------

pub fn friendly_name(id: &str) -> String {
    if id.trim().is_empty() {
        return "System / unattributed".to_string();
    }
    let file = id.rsplit('\\').next().unwrap_or(id);
    let base = file.rsplit_once('.').map(|(b, _)| b).unwrap_or(file);
    match base.to_lowercase().as_str() {
        "brave" => "Brave",
        "chrome" => "Chrome",
        "msedge" => "Edge",
        "firefox" => "Firefox",
        "code" => "VS Code",
        "node" => "Node.js",
        "curl" => "curl",
        "git-remote-https" => "Git",
        "opencode" => "OpenCode",
        "discord" => "Discord",
        "spotify" => "Spotify",
        "explorer" => "Explorer",
        "svchost" => "Windows services",
        "backgroundtaskhost" => "Windows background",
        _ => return base.to_string(),
    }
    .to_string()
}

// ---------------------------------------------------------------------------
// WinRT queries (Windows only)
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod win {
    use windows::core::HSTRING;
    use windows::Foundation::DateTime as WinRtDateTime;
    use windows::Networking::Connectivity::*;

    pub fn init_com() {
        unsafe {
            use windows::Win32::System::Com::*;
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
    }

    pub fn connection_profile() -> Option<ConnectionProfile> {
        init_com();
        if let Ok(p) = NetworkInformation::GetInternetConnectionProfile() {
            return Some(p);
        }
        if let Ok(profiles) = NetworkInformation::GetConnectionProfiles() {
            if let Ok(count) = profiles.Size() {
                for i in 0..count {
                    if let Ok(p) = profiles.GetAt(i) {
                        if let Ok(level) = p.GetNetworkConnectivityLevel() {
                            if level != NetworkConnectivityLevel::None {
                                return Some(p);
                            }
                        }
                    }
                }
            }
        }
        None
    }

    fn states() -> NetworkUsageStates {
        NetworkUsageStates {
            Roaming: TriStates::DoNotCare,
            Shared: TriStates::DoNotCare,
        }
    }

    fn dt(ticks: i64) -> WinRtDateTime {
        WinRtDateTime { UniversalTime: ticks }
    }

    pub struct RawUsage {
        pub rx: f64,
        pub tx: f64,
    }

    pub fn network_usage(
        profile: &ConnectionProfile,
        start_ticks: i64,
        end_ticks: i64,
        per_day: bool,
    ) -> Vec<RawUsage> {
        let granularity = if per_day {
            DataUsageGranularity::PerDay
        } else {
            DataUsageGranularity::PerHour
        };
        let op = match profile.GetNetworkUsageAsync(
            dt(start_ticks),
            dt(end_ticks),
            granularity,
            states(),
        ) {
            Ok(op) => op,
            Err(_) => return Vec::new(),
        };
        let results = match op.get() {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        if let Ok(count) = results.Size() {
            for i in 0..count {
                if let Ok(u) = results.GetAt(i) {
                    out.push(RawUsage {
                        rx: u.BytesReceived().unwrap_or(0) as f64,
                        tx: u.BytesSent().unwrap_or(0) as f64,
                    });
                }
            }
        }
        out
    }

    pub struct RawApp {
        pub name: String,
        pub id: String,
        pub rx: f64,
        pub tx: f64,
    }

    pub fn attributed(
        profile: &ConnectionProfile,
        start_ticks: i64,
        end_ticks: i64,
    ) -> Vec<RawApp> {
        let op = match profile.GetAttributedNetworkUsageAsync(
            dt(start_ticks),
            dt(end_ticks),
            states(),
        ) {
            Ok(op) => op,
            Err(_) => return Vec::new(),
        };
        let results = match op.get() {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        if let Ok(count) = results.Size() {
            for i in 0..count {
                if let Ok(a) = results.GetAt(i) {
                    let raw_name: HSTRING = a.AttributionName().unwrap_or_default();
                    let id: HSTRING = a.AttributionId().unwrap_or_default();
                    let id_s = id.to_string();
                    let name_s = raw_name.to_string();
                    let name = if name_s.trim().is_empty() {
                        super::friendly_name(&id_s)
                    } else {
                        name_s
                    };
                    out.push(RawApp {
                        name,
                        id: id_s,
                        rx: a.BytesReceived().unwrap_or(0) as f64,
                        tx: a.BytesSent().unwrap_or(0) as f64,
                    });
                }
            }
        }
        out
    }

    pub fn profile_name(profile: &ConnectionProfile) -> String {
        profile.ProfileName().map(|h| h.to_string()).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// public queries (port of usage.ps1 / appdays.ps1)
// ---------------------------------------------------------------------------

pub fn read_usage(apps_start: &str, apps_end: &str) -> Option<UsageData> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (apps_start, apps_end);
        None
    }
    #[cfg(target_os = "windows")]
    {
        let profile = win::connection_profile()?;
        let now_local: DateTime<Local> = Local::now();
        let today = now_local.date_naive();
        let window_start_date = today - Duration::days(58);
        let window_start = local_midnight(window_start_date);
        let today_start = local_midnight(today);
        let now_ticks = ticks_from_local(&now_local);

        let day_usage = win::network_usage(
            &profile,
            ticks_from_local(&window_start),
            now_ticks,
            true,
        );
        let days: Vec<DayUsage> = day_usage
            .iter()
            .enumerate()
            .map(|(i, u)| DayUsage {
                date: (window_start_date + Duration::days(i as i64)).format("%Y-%m-%d").to_string(),
                rx: u.rx,
                tx: u.tx,
            })
            .collect();

        let hour_usage = win::network_usage(&profile, ticks_from_local(&today_start), now_ticks, false);
        let hours: Vec<HourUsage> = hour_usage
            .iter()
            .enumerate()
            .map(|(i, u)| HourUsage {
                hour: i as u32,
                rx: u.rx,
                tx: u.tx,
            })
            .collect();

        let hour_all = win::network_usage(
            &profile,
            ticks_from_local(&window_start),
            now_ticks,
            false,
        );
        let hours_all: Vec<HourBucket> = hour_all
            .iter()
            .map(|u| HourBucket { rx: u.rx, tx: u.tx })
            .collect();

        // Per-app window: explicit range or today.
        let (attr_start_ticks, attr_end_ticks) =
            match (parse_wall_datetime(apps_start), parse_wall_datetime(apps_end)) {
                (Some(s), Some(e)) if !apps_start.is_empty() && !apps_end.is_empty() => {
                    // JS sends full ISO instants for the scoped range; the PS
                    // script parses them as DateTimeOffset (absolute), so
                    // convert the wall time *with its offset* to an instant.
                    let s_inst = instant_ticks(apps_start).unwrap_or_else(|| wall_to_local_ticks(s));
                    let e_inst = instant_ticks(apps_end).unwrap_or_else(|| wall_to_local_ticks(e));
                    (s_inst, e_inst)
                }
                _ => (ticks_from_local(&today_start), now_ticks),
            };

        let attributed = win::attributed(&profile, attr_start_ticks, attr_end_ticks);
        let apps: Vec<AppUsage> = attributed
            .into_iter()
            .map(|a| AppUsage {
                name: a.name,
                id: a.id,
                rx: a.rx,
                tx: a.tx,
            })
            .collect();

        Some(UsageData {
            profile: win::profile_name(&profile),
            generated_at: now_local.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            days,
            hours,
            hours_from: window_start.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            hours_all,
            apps,
        })
    }
}

/// Fast path for the widget's "today's total" mode: one per-day query for
/// today only, instead of the full 59-day + hourly + per-app read. ~10x
/// cheaper, which matters at launch and on the 60 s refresh.
pub fn read_today_total() -> Option<f64> {
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
    #[cfg(target_os = "windows")]
    {
        let profile = win::connection_profile()?;
        let now = Local::now();
        let start = local_midnight(now.date_naive());
        let usage = win::network_usage(
            &profile,
            ticks_from_local(&start),
            ticks_from_local(&now),
            true,
        );
        Some(usage.iter().map(|u| u.rx + u.tx).sum())
    }
}

/// Parse an ISO instant (with offset/Z) to WinRT ticks; naive strings -> local.
fn instant_ticks(s: &str) -> Option<i64> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s.trim()) {
        return Some(ticks_from_unix_secs(dt.timestamp(), dt.timestamp_subsec_nanos()));
    }
    None
}

pub fn read_app_days(app_id: &str, start: &str, end: &str) -> Option<Vec<DayUsage>> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app_id, start, end);
        None
    }
    #[cfg(target_os = "windows")]
    {
        let profile = win::connection_profile()?;
        // Mirrors appdays.ps1 wall-clock semantics (see module docs in README).
        let from_wall = parse_wall_datetime(start)?;
        let to_wall = parse_wall_datetime(end)?;
        let mut cursor = from_wall.date().and_hms_opt(0, 0, 0).unwrap();
        let mut days = Vec::new();
        while cursor < to_wall {
            let mut next = cursor + Duration::days(1);
            if next > to_wall {
                next = to_wall;
            }
            let records = win::attributed(
                &profile,
                wall_to_local_ticks(cursor),
                wall_to_local_ticks(next),
            );
            let (mut rx, mut tx) = (0.0f64, 0.0f64);
            for r in &records {
                if r.id == app_id {
                    rx += r.rx;
                    tx += r.tx;
                }
            }
            days.push(DayUsage {
                date: cursor.date().format("%Y-%m-%d").to_string(),
                rx,
                tx,
            });
            cursor = next;
        }
        Some(days)
    }
}

// ---------------------------------------------------------------------------
// caches (30 s usage / 5 min app-days, as in usage.js / main.js)
// ---------------------------------------------------------------------------

pub struct UsageCache {
    usage: Mutex<HashMap<String, (Instant, Arc<UsageData>)>>,
    app_days: Mutex<HashMap<String, (Instant, Arc<Vec<DayUsage>>)>>,
}

impl Default for UsageCache {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageCache {
    pub fn new() -> Self {
        UsageCache {
            usage: Mutex::new(HashMap::new()),
            app_days: Mutex::new(HashMap::new()),
        }
    }

    /// Cache-only lookups for the UI thread (never blocks on WinRT).
    pub fn peek_usage(&self, apps_start: &str, apps_end: &str) -> Option<Arc<UsageData>> {
        let key = format!("{apps_start}|{apps_end}");
        if let Ok(map) = self.usage.lock() {
            if let Some((at, data)) = map.get(&key) {
                if at.elapsed() < std::time::Duration::from_secs(30) {
                    return Some(Arc::clone(data));
                }
            }
        }
        None
    }

    pub fn peek_app_days(&self, app_id: &str, start: &str, end: &str) -> Option<Arc<Vec<DayUsage>>> {
        let end_date = if end.len() >= 10 { &end[..10] } else { end };
        let key = format!("{app_id}|{start}|{end_date}");
        if let Ok(map) = self.app_days.lock() {
            if let Some((at, days)) = map.get(&key) {
                if at.elapsed() < std::time::Duration::from_secs(5 * 60) {
                    return Some(Arc::clone(days));
                }
            }
        }
        None
    }

    pub fn usage(&self, apps_start: &str, apps_end: &str) -> Option<Arc<UsageData>> {
        let key = format!("{apps_start}|{apps_end}");
        if let Ok(map) = self.usage.lock() {
            if let Some((at, data)) = map.get(&key) {
                if at.elapsed() < std::time::Duration::from_secs(30) {
                    return Some(Arc::clone(data));
                }
            }
        }
        let data = Arc::new(read_usage(apps_start, apps_end)?);
        if let Ok(mut map) = self.usage.lock() {
            map.insert(key, (Instant::now(), Arc::clone(&data)));
        }
        Some(data)
    }

    pub fn app_days(&self, app_id: &str, start: &str, end: &str) -> Option<Arc<Vec<DayUsage>>> {
        let end_date = if end.len() >= 10 { &end[..10] } else { end };
        let key = format!("{app_id}|{start}|{end_date}");
        if let Ok(map) = self.app_days.lock() {
            if let Some((at, days)) = map.get(&key) {
                if at.elapsed() < std::time::Duration::from_secs(5 * 60) {
                    return Some(Arc::clone(days));
                }
            }
        }
        let days = Arc::new(read_app_days(app_id, start, end)?);
        if let Ok(mut map) = self.app_days.lock() {
            map.insert(key, (Instant::now(), Arc::clone(&days)));
        }
        Some(days)
    }
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_names() {
        assert_eq!(friendly_name(""), "System / unattributed");
        assert_eq!(friendly_name("   "), "System / unattributed");
        assert_eq!(
            friendly_name(r"\device\harddiskvolume3\program files\bravesoftware\brave.exe"),
            "Brave"
        );
        assert_eq!(friendly_name(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), "Chrome");
        assert_eq!(friendly_name("msedge.exe"), "Edge");
        assert_eq!(friendly_name(r"C:\x\Code.exe"), "VS Code");
        assert_eq!(friendly_name(r"C:\x\git-remote-https.exe"), "Git");
        assert_eq!(friendly_name(r"C:\x\svchost.exe"), "Windows services");
        assert_eq!(friendly_name(r"C:\x\backgroundTaskHost.exe"), "Windows background");
        assert_eq!(friendly_name(r"C:\x\mytool.exe"), "mytool");
        assert_eq!(friendly_name("noext"), "noext");
    }

    #[test]
    fn json_keys_match_dashboard_contract() {
        // dashboard.html reads exactly these keys (camelCase from usage.ps1).
        let u = UsageData {
            profile: "Wi-Fi".into(),
            generated_at: "2026-12-11T12:00:00.000+05:30".into(),
            days: vec![DayUsage { date: "2026-12-11".into(), rx: 1.0, tx: 2.0 }],
            hours: vec![HourUsage { hour: 3, rx: 4.0, tx: 5.0 }],
            hours_from: "2026-10-14T00:00:00.000+05:30".into(),
            hours_all: vec![HourBucket { rx: 6.0, tx: 7.0 }],
            apps: vec![AppUsage { name: "Brave".into(), id: "brave.exe".into(), rx: 8.0, tx: 9.0 }],
        };
        let v = serde_json::to_value(&u).unwrap();
        let obj = v.as_object().unwrap();
        for key in ["profile", "generatedAt", "days", "hours", "hoursFrom", "hoursAll", "apps"] {
            assert!(obj.contains_key(key), "missing key {key} in {obj:?}");
        }
        assert!(!obj.contains_key("generated_at"));
        assert!(!obj.contains_key("hours_from"));
        assert!(!obj.contains_key("hours_all"));
        assert_eq!(obj["days"][0]["date"], "2026-12-11");
        assert_eq!(obj["apps"][0]["name"], "Brave");
    }

    #[test]
    fn ticks_epoch_conversion() {
        // Unix epoch 1970-01-01T00:00:00Z -> 116444736000000000 ticks.
        assert_eq!(ticks_from_unix_secs(0, 0), 116_444_736_000_000_000);
        assert_eq!(ticks_from_unix_secs(1, 0), 116_444_736_010_000_000);
    }

    #[test]
    fn parse_wall_variants() {
        let w = parse_wall_datetime("2026-10-29T00:00:00").unwrap();
        assert_eq!(w.format("%Y-%m-%d %H:%M").to_string(), "2026-10-29 00:00");
        let w2 = parse_wall_datetime("2026-10-29T12:34:56.789Z").unwrap();
        assert_eq!(w2.format("%Y-%m-%d %H:%M:%S").to_string(), "2026-10-29 12:34:56");
        let w3 = parse_wall_datetime("2026-10-29").unwrap();
        assert_eq!(w3.format("%Y-%m-%d").to_string(), "2026-10-29");
    }

}
