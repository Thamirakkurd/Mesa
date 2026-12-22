//! Whether there is room for a model without pushing out the user's other apps.

use std::path::Path;

/// What has to stay free for everything else, in megabytes. Android starts closing apps
/// well before the memory is really full.
const SPARE_MB: u64 = 2048;

/// Whether the model fits into the memory that is free now.
pub fn fits_beside_other_apps(model: &Path) -> bool {
    has_room(std::fs::metadata(model).map_or(0, |file| file.len() >> 20))
}

/// Whether so many megabytes are free without closing other apps. `true` if nobody can
/// tell.
pub fn has_room(megabytes: u64) -> bool {
    let memory = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    available_mb(&memory).is_none_or(|free| free >= megabytes + SPARE_MB)
}

/// `MemAvailable` out of `/proc/meminfo`: free memory and what can be freed at once.
fn available_mb(meminfo: &str) -> Option<u64> {
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?;
    let kilobytes: u64 = line.split_whitespace().next()?.parse().ok()?;
    Some(kilobytes >> 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_memory_is_read_in_megabytes() {
        let text = "MemTotal:  15728640 kB\nMemFree: 1024 kB\nMemAvailable:   6291456 kB\n";
        assert_eq!(available_mb(text), Some(6144));
        assert_eq!(available_mb("MemTotal: 5 kB\n"), None);
        assert_eq!(available_mb(""), None);
    }

    #[test]
    fn a_missing_file_does_not_hold_anything_up() {
        assert!(fits_beside_other_apps(Path::new("/no/such/model.gguf")));
    }
}
