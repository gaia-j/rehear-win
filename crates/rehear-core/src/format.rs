//! Display helpers (pt-BR).

/// "4:05" / "1:02:03".
pub fn duration(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// "30 s" / "5 min" / "60 min".
pub fn buffer_length(seconds: f64) -> String {
    if seconds < 60.0 {
        return format!("{} s", seconds as i64);
    }
    if seconds >= 3600.0 {
        return "60 min".into();
    }
    let minutes = seconds / 60.0;
    if minutes == minutes.round() {
        format!("{} min", minutes as i64)
    } else {
        format!("{:.1} min", minutes).replace('.', ",")
    }
}

/// "12,3 MB" (binary units, like the macOS memory style).
pub fn bytes(count: usize) -> String {
    let c = count as f64;
    let (v, unit) = if c >= 1024.0 * 1024.0 * 1024.0 {
        (c / (1024.0 * 1024.0 * 1024.0), "GB")
    } else if c >= 1024.0 * 1024.0 {
        (c / (1024.0 * 1024.0), "MB")
    } else if c >= 1024.0 {
        (c / 1024.0, "KB")
    } else {
        return format!("{count} bytes");
    };
    format!("{v:.1} {unit}").replace('.', ",")
}

/// Base file name of a save: `rehear AAAA-MM-DD HH-mm-ss` (same as the macOS version).
pub fn export_base_name(year: u16, month: u16, day: u16, hour: u16, minute: u16, second: u16) -> String {
    format!("rehear {year:04}-{month:02}-{day:02} {hour:02}-{minute:02}-{second:02}")
}

/// "100%" for a gain of 1.0.
pub fn percent(gain: f64) -> String {
    format!("{}%", (gain * 100.0).round() as i64)
}
