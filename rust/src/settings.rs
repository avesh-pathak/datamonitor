//! Settings persistence. Same file, same JSON schema as the Electron app:
//! `%APPDATA%\taskbar-data-monitor\settings.json`
//! (override the directory with `DM_DATA_DIR` for tests).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Dark,
    Light,
}

impl Theme {
    pub fn parse(s: &str) -> Option<Theme> {
        match s {
            "system" => Some(Theme::System),
            "dark" => Some(Theme::Dark),
            "light" => Some(Theme::Light),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Dark => "dark",
            Theme::Light => "light",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WidgetMode {
    Speed,
    Today,
}

impl WidgetMode {
    pub fn parse(s: &str) -> Option<WidgetMode> {
        match s {
            "speed" => Some(WidgetMode::Speed),
            "today" => Some(WidgetMode::Today),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            WidgetMode::Speed => "speed",
            WidgetMode::Today => "today",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_theme")]
    pub theme: Theme,
    #[serde(rename = "widgetMode", default = "default_mode")]
    pub widget_mode: WidgetMode,
    #[serde(default)]
    pub compact: bool,
    #[serde(default)]
    pub thresholds: bool,
    #[serde(rename = "capGb", default)]
    pub cap_gb: f64,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub ignored: Vec<String>,
}

fn default_theme() -> Theme {
    Theme::System
}
fn default_mode() -> WidgetMode {
    WidgetMode::Speed
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: Theme::System,
            widget_mode: WidgetMode::Speed,
            compact: false,
            thresholds: false,
            cap_gb: 0.0,
            aliases: BTreeMap::new(),
            ignored: Vec::new(),
        }
    }
}

impl Settings {
    pub fn data_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("DM_DATA_DIR") {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir);
            }
        }
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("AppData").join("Roaming")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("taskbar-data-monitor")
    }

    pub fn path() -> PathBuf {
        Self::data_dir().join("settings.json")
    }

    pub fn load() -> Settings {
        let path = Self::path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Settings::default();
        };
        // Validate field-by-field like the JS loader: unknown values fall
        // back to defaults instead of failing the whole file. Serde with
        // defaults already does most of this; enum mismatches reject the
        // file, so fall through a forgiving Value parse first.
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return Settings::default();
        };
        let mut s = Settings::default();
        if let Some(obj) = value.as_object() {
            if let Some(t) = obj.get("theme").and_then(|v| v.as_str()).and_then(Theme::parse) {
                s.theme = t;
            }
            if let Some(m) = obj.get("widgetMode").and_then(|v| v.as_str()).and_then(WidgetMode::parse) {
                s.widget_mode = m;
            }
            if let Some(b) = obj.get("compact").and_then(|v| v.as_bool()) {
                s.compact = b;
            }
            if let Some(b) = obj.get("thresholds").and_then(|v| v.as_bool()) {
                s.thresholds = b;
            }
            if let Some(n) = obj.get("capGb").and_then(|v| v.as_f64()) {
                if n.is_finite() {
                    s.cap_gb = n;
                }
            }
            if let Some(a) = obj.get("aliases").and_then(|v| v.as_object()) {
                s.aliases = a
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                    .collect();
            }
            if let Some(list) = obj.get("ignored").and_then(|v| v.as_array()) {
                s.ignored = list.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
            }
        }
        s
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(mut text) = serde_json::to_string_pretty(self) else {
            return;
        };
        text.push('\n');
        // Write to a temp file then rename so a crash cannot truncate settings.
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// Apply a partial update coming from a renderer (patch JSON object).
    /// Mirrors `updateSettings` in main.js: shallow merge of known fields.
    pub fn apply_patch(&mut self, patch: &serde_json::Value) {
        let Some(obj) = patch.as_object() else { return };
        if let Some(t) = obj.get("theme").and_then(|v| v.as_str()).and_then(Theme::parse) {
            self.theme = t;
        }
        if let Some(m) = obj.get("widgetMode").and_then(|v| v.as_str()).and_then(WidgetMode::parse) {
            self.widget_mode = m;
        }
        if let Some(b) = obj.get("compact").and_then(|v| v.as_bool()) {
            self.compact = b;
        }
        if let Some(b) = obj.get("thresholds").and_then(|v| v.as_bool()) {
            self.thresholds = b;
        }
        if let Some(n) = obj.get("capGb").and_then(|v| v.as_f64()) {
            if n.is_finite() {
                self.cap_gb = n;
            }
        }
        if let Some(a) = obj.get("aliases").and_then(|v| v.as_object()) {
            self.aliases = a
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect();
        }
        if let Some(list) = obj.get("ignored").and_then(|v| v.as_array()) {
            self.ignored = list.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
        }
    }

    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn defaults_match_js() {
        let s = Settings::default();
        assert_eq!(s.theme, Theme::System);
        assert_eq!(s.widget_mode, WidgetMode::Speed);
        assert!(!s.compact && !s.thresholds);
        assert_eq!(s.cap_gb, 0.0);
        assert!(s.aliases.is_empty() && s.ignored.is_empty());
    }

    #[test]
    fn roundtrip_and_patch() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("dm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("DM_DATA_DIR", &dir);

        let mut s = Settings::default();
        s.theme = Theme::Dark;
        s.widget_mode = WidgetMode::Today;
        s.compact = true;
        s.thresholds = true;
        s.cap_gb = 250.0;
        s.aliases.insert("brave.exe".into(), "Brave Browser".into());
        s.ignored.push("node.exe".into());
        s.save();

        let loaded = Settings::load();
        assert_eq!(loaded.theme, Theme::Dark);
        assert_eq!(loaded.widget_mode, WidgetMode::Today);
        assert!(loaded.compact && loaded.thresholds);
        assert_eq!(loaded.cap_gb, 250.0);
        assert_eq!(loaded.aliases.get("brave.exe").map(|v| v.as_str()), Some("Brave Browser"));
        assert_eq!(loaded.ignored, vec!["node.exe".to_string()]);

        // JSON on disk uses the JS field names.
        let text = std::fs::read_to_string(Settings::path()).unwrap();
        assert!(text.contains("\"widgetMode\": \"today\""), "{text}");
        assert!(text.contains("\"capGb\": 250.0"), "{text}");

        // Patch: partial, invalid enum ignored.
        let mut s2 = Settings::load();
        s2.apply_patch(&serde_json::json!({"theme": "light", "compact": false, "widgetMode": "bogus", "capGb": 100}));
        assert_eq!(s2.theme, Theme::Light);
        assert!(!s2.compact);
        assert_eq!(s2.widget_mode, WidgetMode::Today);
        assert_eq!(s2.cap_gb, 100.0);

        // Loads the original Electron-written file shape.
        std::fs::write(
            Settings::path(),
            r#"{"theme":"dark","widgetMode":"today","compact":true,"thresholds":false,"capGb":500,"aliases":{"a":"A"},"ignored":["x"]}"#,
        )
        .unwrap();
        let l3 = Settings::load();
        assert_eq!(l3.theme, Theme::Dark);
        assert_eq!(l3.cap_gb, 500.0);
        assert_eq!(l3.aliases.get("a").map(|v| v.as_str()), Some("A"));

        std::env::remove_var("DM_DATA_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_file_falls_back_to_defaults() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("dm-test-garbage-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::env::set_var("DM_DATA_DIR", &dir);
        std::fs::write(Settings::path(), "not json at all").unwrap();
        let s = Settings::load();
        assert_eq!(s.theme, Theme::System);
        std::env::remove_var("DM_DATA_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
