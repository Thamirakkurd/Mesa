//! The phone's graphics chip, as the user sees it on the page of a program.

use std::fs;
use std::path::Path;

use super::debian;
use crate::shell::{CHIP, SHARE};
use crate::ubuntu::ubuntu_rootfs_dir;

/// These draw with the chip. `mesa-game` asks for it itself.
pub(super) const DRAW: [&str; 2] = ["blender", "godot"];
/// The user has switched it off with `mesa-chip off`. Both Linux systems have the same home.
const OFF: &str = "root/.config/mesa-chip-off";
const NOT_USED: &str = "Not used";
const SWITCHED_OFF: &str = "Switched off";

/// Which chip draws for this program. Empty when it never draws, or when that is not known yet.
pub fn of(data: &Path, id: &str) -> String {
    if !DRAW.contains(&id) {
        return String::new();
    }
    let driver = debian::folder(data).join("usr/lib/mesa-turnip/libturnip.so");
    if !Path::new(CHIP).exists() || !driver.is_file() {
        return NOT_USED.to_owned();
    }
    if ubuntu_rootfs_dir(data).join(OFF).exists() {
        return SWITCHED_OFF.to_owned();
    }
    let said = debian::folder(data).join(SHARE).join("chip");
    read(&fs::read_to_string(said).unwrap_or_default())
}

/// What `mesa-chip` has written down when it tried the chip.
pub(super) fn read(said: &str) -> String {
    let Some(said) = said.lines().nth(1) else {
        return String::new();
    };
    match said.strip_prefix("ready ") {
        // "Turnip Adreno (TM) 830": the driver's name says nothing to the user.
        Some(name) => {
            let words = name.split_whitespace();
            let words = words.filter(|word| !matches!(*word, "Turnip" | "(TM)"));
            words.collect::<Vec<_>>().join(" ")
        }
        None => NOT_USED.to_owned(),
    }
}
