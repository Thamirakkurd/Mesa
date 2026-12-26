//! The small commands in Ubuntu that lead to the programs in Debian.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::{catalog, debian};
use crate::build::TOOLS_SCRIPT;
use crate::shell::SHARE;

const BIN: &str = "usr/local/bin";
/// Mesa works with these itself, and gets them for Ubuntu when they are missing.
const MESAS: [&str; 2] = ["ffmpeg", "ffprobe"];
/// The second line of each door. Nothing without it is ever changed or deleted.
const SIGN: &str = "# Mesa: a door.";
const APT: &str = include_str!("guest/apt.sh");
const RUN: &str = include_str!("guest/mesa-run");
const GET: &str = include_str!("guest/mesa-get");
const GUIDE: &str = include_str!("guest/programs.md");
const MODELS: &str = include_str!("guest/mesa3d.py");
const MODELS_DOOR: &str = include_str!("guest/mesa-3d");
const GAME_DOOR: &str = include_str!("guest/mesa-game");
const CHIP_DOOR: &str = include_str!("guest/mesa-chip");
const BOB_SH: &str = include_str!("guest/bob.sh");
const TURNIP_SH: &str = include_str!("guest/turnip.sh");
/// Tells programs that use Vulkan where the driver is.
const CHIP: &str = r#"{"file_format_version": "1.0.1", "ICD": {"api_version": "1.4.0",
"library_path": "/usr/local/share/mesa/libturnip.so"}}
"#;
/// The game that `mesa-game new` begins with.
const START: [(&str, &str); 11] = [
    ("coin.gd", include_str!("guest/start/coin.gd")),
    ("coin.tscn", include_str!("guest/start/coin.tscn")),
    ("font.tres", include_str!("guest/start/font.tres")),
    ("hero.gd", include_str!("guest/start/hero.gd")),
    ("hero.tscn", include_str!("guest/start/hero.tscn")),
    ("hud.gd", include_str!("guest/start/hud.gd")),
    ("hud.tscn", include_str!("guest/start/hud.tscn")),
    ("icon.svg", include_str!("guest/start/icon.svg")),
    ("main.gd", include_str!("guest/start/main.gd")),
    ("main.tscn", include_str!("guest/start/main.tscn")),
    ("project.godot", include_str!("guest/start/project.godot")),
];
/// What `mesa-game` reads, and how Godot becomes a package.
const GAME: [(&str, &str); 9] = [
    ("godot.sh", include_str!("guest/godot.sh")),
    ("godot_fix.sh", include_str!("guest/godot_fix.sh")),
    ("game_app.py", include_str!("guest/game_app.py")),
    ("game_new.py", include_str!("guest/game_new.py")),
    ("game.md", include_str!("guest/game.md")),
    ("game_check.gd", include_str!("guest/game_check.gd")),
    ("game_play.gd", include_str!("guest/game_play.gd")),
    ("game_sheet.gd", include_str!("guest/game_sheet.gd")),
    ("game_tune.gd", include_str!("guest/game_tune.gd")),
];

/// What the AIs are told about the programs.
pub fn guide() -> &'static str {
    GUIDE
}

/// Bring the doors in Ubuntu up to date: after Mesa has started, and whenever a program came or
/// went. `port` and `token` are those of the bridge.
pub fn write(data: &Path, ubuntu: &Path, port: u16, token: &str) -> io::Result<()> {
    let share = ubuntu.join(SHARE);
    fs::create_dir_all(&share)?;
    fs::write(share.join("tools.sh"), TOOLS_SCRIPT)?;
    fs::write(share.join("apt.sh"), APT)?;
    fs::write(share.join("programs.md"), GUIDE)?;
    let bin = ubuntu.join(BIN);
    fs::create_dir_all(&bin)?;
    let run = RUN.replace("@PORT@", &port.to_string());
    door(&bin.join("mesa-run"), &run.replace("@TOKEN@", token))?;
    door(&bin.join("mesa-get"), GET)?;
    chip(&share, &bin)?;

    let mut names = BTreeSet::new();
    let own = |name: &str| {
        MESAS.contains(&name)
            || ["usr/bin", "usr/sbin"]
                .iter()
                // A link may lead to a place in Ubuntu, which cannot be followed from here.
                .any(|at| ubuntu.join(at).join(name).symlink_metadata().is_ok())
    };
    for command in catalog::known().iter().flat_map(|entry| entry.commands) {
        // What Ubuntu has itself stays, until the user installs a newer one.
        if debian::is_there(data, command) || !own(command) {
            names.insert((*command).to_owned());
        }
    }
    for kept in debian::Kept::read(data) {
        let brought = commands(data, &kept.id);
        let shared = shared_names(data, &brought);
        names.extend(shared.into_iter().filter(|name| !own(name)));
        names.extend(brought);
    }
    for entry in fs::read_dir(&bin)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_own = matches!(name.as_str(), "mesa-run" | "mesa-get" | "mesa-chip");
        if !is_own && !names.contains(&name) && is_door(&entry.path()) {
            fs::remove_file(entry.path())?;
        }
    }
    for name in &names {
        let path = bin.join(name);
        // A program that the user put there is not ours.
        if path.symlink_metadata().is_err() || is_door(&path) {
            let text = format!("#!/bin/bash\n{SIGN}\nexec /usr/local/bin/mesa-run {name} \"$@\"\n");
            door(&path, &text)?;
        }
    }
    Ok(())
}

/// Older releases installed this forwarder instead of the Debian package.
/// Match only the original regular file, never a user's executable or symlink.
pub(super) fn legacy_bob(path: &Path) -> bool {
    const OLD: &str =
        "#!/bin/bash\n# Mesa: a door.\nexec -a bob /usr/local/share/mesa/libbob.so \"$@\"\n";
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == OLD.len() as u64)
        && fs::read(path).is_ok_and(|bytes| bytes == OLD.as_bytes())
}

/// Mesa's own files in Debian.
pub fn furnish(data: &Path) -> io::Result<()> {
    let home = debian::folder(data);
    let share = home.join(SHARE);
    fs::create_dir_all(&share)?;
    fs::write(share.join("tools.sh"), TOOLS_SCRIPT)?;
    fs::write(share.join("apt.sh"), APT)?;
    fs::write(share.join("bob.sh"), BOB_SH)?;
    fs::write(share.join("turnip.sh"), TURNIP_SH)?;
    fs::write(share.join("mesa3d.py"), MODELS)?;
    for (name, text) in GAME {
        fs::write(share.join(name), text)?;
    }
    let start = share.join("start");
    fs::create_dir_all(&start)?;
    for (name, text) in START {
        fs::write(start.join(name), text)?;
    }
    let bin = home.join(BIN);
    fs::create_dir_all(&bin)?;
    // An older build placed a Mesa door for Bob here, which would shadow `/usr/bin/bob`
    // after installing `mesa-bob`. Only remove it if it is Mesa's own door.
    let stale_bob = bin.join("bob");
    if legacy_bob(&stale_bob) {
        fs::remove_file(&stale_bob)?;
    }
    door(&bin.join("mesa-3d"), MODELS_DOOR)?;
    door(&bin.join("mesa-game"), GAME_DOOR)?;
    chip(&share, &bin)
}

fn chip(share: &Path, bin: &Path) -> io::Result<()> {
    fs::write(share.join("turnip.json"), CHIP)?;
    door(&bin.join("mesa-chip"), CHIP_DOOR)
}

fn is_door(path: &Path) -> bool {
    let text = fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&text[..text.len().min(200)]).contains(SIGN)
}

fn door(path: &Path, text: &str) -> io::Result<()> {
    // A program that reads it now keeps the old one.
    let new = path.with_extension("mesa-new");
    fs::write(&new, text)?;
    // Only Mesa's own user may read the token.
    fs::set_permissions(&new, fs::Permissions::from_mode(0o700))?;
    fs::rename(&new, path)
}

/// The commands that a package brought.
fn commands(data: &Path, package: &str) -> Vec<String> {
    let info = debian::folder(data).join("var/lib/dpkg/info");
    let lists = [format!("{package}.list"), format!("{package}:arm64.list")];
    let list = lists
        .iter()
        .find_map(|name| fs::read_to_string(info.join(name)).ok());
    let is_name = |name: &&str| !name.is_empty() && !name.contains('/');
    let list = list.unwrap_or_default();
    let found = list.lines().filter_map(|line| {
        let name = line
            .strip_prefix("/usr/bin/")
            .or_else(|| line.strip_prefix("/usr/games/"))?;
        Some(name).filter(is_name)
    });
    found.map(str::to_owned).collect()
}

/// Names such as `figlet`, behind which Debian puts one of several programs: `figlet-figlet`.
fn shared_names(data: &Path, commands: &[String]) -> Vec<String> {
    let folder = debian::folder(data).join("var/lib/dpkg/alternatives");
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    let names = files.filter_map(|file| {
        let about = fs::read_to_string(file.path()).ok()?;
        // The first line is "auto" or "manual", then comes the name, and later the programs.
        let mut programs = about
            .lines()
            .filter_map(|line| line.strip_prefix("/usr/bin/"));
        let name = programs.next()?.to_owned();
        let is_ours = programs.any(|program| commands.iter().any(|one| one == program));
        is_ours.then_some(name)
    });
    names.collect()
}
