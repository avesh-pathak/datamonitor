//! Byte/rate formatting. Port of `app/format.js` (bits, not bytes).

#[derive(Debug, Clone, PartialEq)]
pub struct RateText {
    pub text: String,
    pub unit: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BytesText {
    pub text: String,
    pub unit: &'static str,
}

fn fixed(value: f64, decimals: usize) -> String {
    // JS `toFixed` rounds half up on the decimal representation; Rust's
    // float formatting rounds to nearest (ties to even) on the exact binary
    // value. The two agree except on exact .x5 ties, which adapter counters
    // essentially never land on. Pre-rounding with f64::round matches JS
    // behaviour for the common cases.
    let factor = 10f64.powi(decimals as i32);
    let rounded = (value * factor).round() / factor;
    if decimals == 0 {
        format!("{}", rounded.round() as i64)
    } else {
        format!("{rounded:.1}")
    }
}

pub fn format_rate(bytes_per_second: f64) -> RateText {
    let bits = if bytes_per_second.is_finite() && bytes_per_second > 0.0 {
        bytes_per_second * 8.0
    } else {
        0.0
    };
    let (value, unit) = if bits >= 1e6 {
        (bits / 1e6, "Mbps")
    } else if bits >= 1e3 {
        (bits / 1e3, "Kbps")
    } else {
        (0.0, "Kbps")
    };
    let decimals = if value >= 100.0 { 0 } else { 1 };
    RateText {
        text: fixed(value, decimals),
        unit,
    }
}

pub fn format_bytes(bytes: f64) -> BytesText {
    let n = if bytes.is_finite() && bytes > 0.0 { bytes } else { 0.0 };
    if n >= 1e9 {
        BytesText {
            text: format!("{:.2}", n / 1e9),
            unit: "GB",
        }
    } else if n >= 1e6 {
        BytesText {
            text: format!("{:.1}", n / 1e6),
            unit: "MB",
        }
    } else {
        BytesText {
            text: format!("{}", (n / 1e3).round() as i64),
            unit: "KB",
        }
    }
}

/// Dashboard/popover byte formatting (`bytes()` in dashboard.html/popover.html).
pub fn format_bytes_long(bytes: f64) -> String {
    if !bytes.is_finite() || bytes <= 0.0 {
        return "0 B".to_string();
    }
    if bytes >= 1e9 {
        format!("{:.2} GB", bytes / 1e9)
    } else if bytes >= 1e6 {
        format!("{:.1} MB", bytes / 1e6)
    } else if bytes >= 1e3 {
        format!("{:.0} KB", bytes / 1e3)
    } else {
        format!("{} B", bytes.round() as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_basics() {
        assert_eq!(format_rate(0.0), RateText { text: "0.0".into(), unit: "Kbps" });
        assert_eq!(format_rate(-50.0).text, "0.0");
        // 30_000 B/s = 240 Kbps
        assert_eq!(format_rate(30_000.0), RateText { text: "240".into(), unit: "Kbps" });
        // 4_612_500 B/s = 36.9 Mbps
        let r = format_rate(4_612_500.0);
        assert_eq!((r.text.as_str(), r.unit), ("36.9", "Mbps"));
        // >= 100 Mbps drops the decimal
        let r = format_rate(20_000_000.0);
        assert_eq!((r.text.as_str(), r.unit), ("160", "Mbps"));
        // boundary: exactly 1 Mbps in bits
        let r = format_rate(125_000.0);
        assert_eq!((r.text.as_str(), r.unit), ("1.0", "Mbps"));
        // just below 1 Mbps stays Kbps with 1 decimal under 100... 999.9 Kbps
        let r = format_rate(124_987.5);
        assert_eq!(r.unit, "Kbps");
    }

    #[test]
    fn bytes_basics() {
        assert_eq!(format_bytes(0.0), BytesText { text: "0".into(), unit: "KB" });
        assert_eq!(format_bytes(500_000.0), BytesText { text: "500".into(), unit: "KB" });
        assert_eq!(format_bytes(2_500_000.0).text, "2.5");
        assert_eq!(format_bytes(2_500_000.0).unit, "MB");
        assert_eq!(format_bytes(1_234_000_000.0).text, "1.23");
        assert_eq!(format_bytes(1_234_000_000.0).unit, "GB");
    }

    #[test]
    fn bytes_long_basics() {
        assert_eq!(format_bytes_long(0.0), "0 B");
        assert_eq!(format_bytes_long(f64::NAN), "0 B");
        assert_eq!(format_bytes_long(512.0), "512 B");
        assert_eq!(format_bytes_long(1_500.0), "2 KB");
        assert_eq!(format_bytes_long(1_500_000.0), "1.5 MB");
        assert_eq!(format_bytes_long(6_380_000_000.0), "6.38 GB");
    }
}
