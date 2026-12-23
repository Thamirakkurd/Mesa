//! Which of Mesa's processes hold how much memory, and whether there is room for more.

use std::path::Path;

use mesa_proto::ResourcePart;

/// What has to stay free for everything else, in megabytes. Android starts closing apps
/// well before the memory is really full.
const SPARE_MB: u64 = 2048;
/// With less than this, Android is already closing other apps.
const TIGHT_MB: u64 = 1024;

/// Whether the model fits into the memory that is free now.
pub fn fits_beside_other_apps(model: &Path) -> bool {
    has_room(std::fs::metadata(model).map_or(0, |file| file.len() >> 20))
}

/// Whether so many megabytes are free without closing other apps. `true` if nobody can
/// tell.
pub fn has_room(megabytes: u64) -> bool {
    free_and_total().is_none_or(|(free, _)| free >> 20 >= megabytes + SPARE_MB)
}

/// Whether the phone is running out of memory. Android no longer tells apps about it.
pub fn is_tight() -> bool {
    free_and_total().is_some_and(|(free, _)| free >> 20 < TIGHT_MB)
}

/// Free memory, with what can be freed at once, and all of it.
pub fn free_and_total() -> Option<(u64, u64)> {
    let memory = std::fs::read_to_string("/proc/meminfo").ok()?;
    Some((
        bytes(&memory, "MemAvailable:")?,
        bytes(&memory, "MemTotal:")?,
    ))
}

/// The value in a line such as `MemFree: 1024 kB`.
fn bytes(text: &str, name: &str) -> Option<u64> {
    let line = text.lines().find_map(|line| line.strip_prefix(name))?;
    let kilobytes: u64 = line.split_whitespace().next()?.parse().ok()?;
    Some(kilobytes << 10)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Model,
    Speech,
    Mesa,
    Ubuntu,
}

fn kind(command: &str, is_daemon: bool) -> Kind {
    let program = command.split('\0').next().unwrap_or_default();
    match () {
        () if program.ends_with("libmesa_compute.so") => Kind::Model,
        () if program.ends_with(":speech") => Kind::Speech,
        () if is_daemon || program.starts_with("com.thamir.mesa") => Kind::Mesa,
        () => Kind::Ubuntu,
    }
}

/// How much memory a process holds, out of its `/proc/<pid>/status`.
fn held(kind: Kind, status: &str) -> u64 {
    if kind == Kind::Model {
        // Most of a model on the processor is its file, which is mapped into memory.
        return bytes(status, "VmRSS:").unwrap_or(0);
    }
    // Android's own code is in the memory once and counts in every app.
    let own = ["RssAnon:", "RssShmem:"].map(|name| bytes(status, name).unwrap_or(0));
    own.iter().sum()
}

/// What is in memory now. `model` says which one is loaded, and where.
pub fn in_memory(model: &str) -> Vec<ResourcePart> {
    let mut held_by = [
        (Kind::Model, "AI model", model, 0),
        (Kind::Speech, "Speech recognition", "", 0),
        (Kind::Ubuntu, "Ubuntu", "Terminals and tools", 0),
        (Kind::Mesa, "Mesa itself", "", 0),
    ];
    let processes = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    for process in processes {
        let name = process.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let read = |file: &str| std::fs::read_to_string(process.path().join(file));
        let (Ok(command), Ok(status)) = (read("cmdline"), read("status")) else {
            continue;
        };
        let kind = kind(&command, pid == std::process::id());
        if let Some(part) = held_by.iter_mut().find(|part| part.0 == kind) {
            part.3 += held(kind, &status);
        }
    }
    let used = held_by.into_iter().filter(|(.., bytes)| *bytes > 0);
    used.map(|(_, name, about, bytes)| ResourcePart {
        name: name.to_owned(),
        about: about.to_owned(),
        bytes,
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_in_bytes() {
        let text = "MemTotal:  15728640 kB\nMemFree: 1024 kB\nMemAvailable:   6291456 kB\n";
        assert_eq!(bytes(text, "MemAvailable:"), Some(6 << 30));
        assert_eq!(bytes(text, "MemFree:"), Some(1 << 20));
        assert_eq!(bytes("MemTotal: 5 kB\n", "MemAvailable:"), None);
        assert_eq!(bytes("MemAvailable:\n", "MemAvailable:"), None);
    }

    #[test]
    fn a_missing_file_does_not_hold_anything_up() {
        assert_eq!(
            fits_beside_other_apps(Path::new("/no/such/model.gguf")),
            has_room(0)
        );
    }

    #[test]
    fn every_process_belongs_to_one_part() {
        let engine = "/data/app/x/lib/arm64/libmesa_compute.so\0-m\0a.gguf\0";
        assert_eq!(kind(engine, false), Kind::Model);
        assert_eq!(kind("com.thamir.mesa:speech\0", false), Kind::Speech);
        assert_eq!(kind("com.thamir.mesa\0", true), Kind::Mesa);
        assert_eq!(kind("bash\0-l\0", false), Kind::Ubuntu);
    }

    #[test]
    fn a_model_counts_with_its_file_and_an_app_without_androids_code() {
        let status = "VmRSS: 900 kB\nRssAnon: 200 kB\nRssFile: 690 kB\nRssShmem: 10 kB\n";
        assert_eq!(held(Kind::Model, status), 900 << 10);
        assert_eq!(held(Kind::Mesa, status), 210 << 10);
    }

    #[test]
    fn this_very_process_is_in_memory() {
        let parts = in_memory("");
        assert!(parts.iter().any(|part| part.name == "Mesa itself"));
    }
}
