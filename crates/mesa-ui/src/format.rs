//! Shared display formatting for the Mesa WebView UI.

/// Human-readable byte size (`512 B`, `12.4 KiB`, `1.9 GiB`, …).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 60 * MINUTE_MS;
const DAY_MS: u64 = 24 * HOUR_MS;

/// `now`, `5m`, `3h` or `2d`: how long ago a chat was touched.
pub fn relative_time(now_ms: u64, then_ms: u64) -> String {
    let age = now_ms.saturating_sub(then_ms);
    if age < MINUTE_MS {
        "now".to_owned()
    } else if age < HOUR_MS {
        format!("{}m", age / MINUTE_MS)
    } else if age < DAY_MS {
        format!("{}h", age / HOUR_MS)
    } else {
        format!("{}d", age / DAY_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::{format_size, relative_time, DAY_MS, HOUR_MS};

    #[test]
    fn relative_time_picks_the_largest_unit() {
        assert_eq!(relative_time(1_000_000, 1_000_000), "now");
        assert_eq!(relative_time(10 * 60_000, 5 * 60_000), "5m");
        assert_eq!(relative_time(5 * HOUR_MS, 2 * HOUR_MS), "3h");
        assert_eq!(relative_time(5 * DAY_MS, 2 * DAY_MS), "3d");
    }

    #[test]
    fn byte_size_ladder_uses_one_decimal() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(12_345), "12.1 KiB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MiB");
    }
}
