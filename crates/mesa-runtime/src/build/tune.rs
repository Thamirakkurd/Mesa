//! Numbers of a game that the user has found with the sliders in its test app
//! (`programs/guest/game_tune.gd`) go into the project: into the script that has the number, and
//! into the scenes that give it a value of their own.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::Path;

use serde::Deserialize;

use super::{game, installed};
use crate::files::tree::safe_join;
use crate::ubuntu::ubuntu_rootfs_dir;
use crate::util::walk::each_file;

/// Enough for a large game.
const MOST_LOOKED: usize = 30_000;
const RES: &str = "res://";

/// One number, as the game tells it.
#[derive(Debug, Deserialize)]
struct Number {
    /// The script that has it comes last. Those before are made from it.
    scripts: Vec<String>,
    name: String,
    from: String,
    to: String,
}

impl Number {
    fn is_old(&self, value: &str) -> bool {
        let read = |text: &str| text.replace('_', "").parse::<f64>().ok();
        match (read(value), read(&self.from)) {
            // As exact as Godot writes them.
            (Some(value), Some(from)) => (value - from).abs() <= from.abs().max(1.0) * 1e-5,
            _ => false,
        }
    }

    fn is_fine(&self) -> bool {
        let is_name = |c: char| c.is_alphanumeric() || c == '_';
        let is_number = |text: &str| text.parse::<f64>().is_ok_and(f64::is_finite);
        !self.name.is_empty()
            && self.name.chars().all(is_name)
            && is_number(&self.from)
            && is_number(&self.to)
    }
}

/// Write the numbers of the test app `app` into its project. All of them, or none.
pub fn keep(data: &Path, app: &str, words: &str) -> Result<(), String> {
    let numbers: Vec<Number> = serde_json::from_str(words).map_err(|err| err.to_string())?;
    let rootfs = ubuntu_rootfs_dir(data);
    let workspace = data.join("workspace");
    let folder = fs::read_dir(&workspace)
        .map_err(|err| err.to_string())?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| installed(&rootfs, name).is_some_and(|(id, _)| id == app))
        .ok_or("no project has this test app")?;
    let root = game::find(&workspace.join(folder)).ok_or("the game is gone")?;

    let mut files = Files::read(&root);
    for number in &numbers {
        if !number.is_fine() || !files.change(number) {
            return Err(format!("{} is not a plain number there", number.name));
        }
    }
    files.save(&root)
}

/// The scripts and scenes of a game, by their address in it.
struct Files {
    texts: HashMap<String, String>,
    changed: HashSet<String>,
}

impl Files {
    fn read(root: &Path) -> Self {
        let mut texts = HashMap::new();
        each_file(root, MOST_LOOKED, |path, entry| {
            if path.ends_with(".gd") || path.ends_with(".tscn") {
                if let Ok(text) = fs::read_to_string(entry.path()) {
                    texts.insert(format!("{RES}{path}"), text);
                }
            }
            true
        });
        Self {
            texts,
            changed: HashSet::new(),
        }
    }

    /// Whether the number was found somewhere.
    fn change(&mut self, number: &Number) -> bool {
        let with = self.scenes_with(&number.scripts);
        let mut new = Vec::new();
        for (address, text) in &self.texts {
            let changed = if address.ends_with(".tscn") {
                change_scene(text, number, &with)
            } else if number.scripts.last() == Some(address) {
                change_script(text, number)
            } else {
                None
            };
            new.extend(changed.map(|text| (address.clone(), text)));
        }
        let found = !new.is_empty();
        for (address, text) in new {
            self.changed.insert(address.clone());
            self.texts.insert(address, text);
        }
        found
    }

    /// The scenes whose first node has one of the scripts, also when it comes from another scene.
    fn scenes_with(&self, scripts: &[String]) -> HashSet<String> {
        let mut with: HashSet<String> = scripts.iter().cloned().collect();
        loop {
            let more: Vec<String> = self
                .texts
                .iter()
                .filter(|(address, _)| address.ends_with(".tscn") && !with.contains(*address))
                .filter(|(_, text)| {
                    let used = used_files(text);
                    parts(text)
                        .find(|part| part.starts_with("[node "))
                        .is_some_and(|node| is_one_of(node, &used, &with))
                })
                .map(|(address, _)| address.clone())
                .collect();
            if more.is_empty() {
                return with;
            }
            with.extend(more);
        }
    }

    fn save(&self, root: &Path) -> Result<(), String> {
        for address in &self.changed {
            let path = safe_join(root, address.trim_start_matches(RES))?;
            let time = fs::metadata(&path).and_then(|about| about.modified());
            fs::write(&path, &self.texts[address]).map_err(|err| err.to_string())?;
            // The game that runs has these numbers already. A newer time would make Mesa build it
            // again, and stop it while the user plays.
            if let Ok(time) = time {
                let kept = File::options().write(true).open(&path);
                if let Err(err) = kept.and_then(|file| file.set_modified(time)) {
                    log::warn!("the time of {address} could not be kept: {err}");
                }
            }
        }
        Ok(())
    }
}

/// `var speed := 6.0`, exported in the same line or in the one before.
fn change_script(text: &str, number: &Number) -> Option<String> {
    let mut before = "";
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let is_ours = line.starts_with("@export") || before.trim_end().starts_with("@export");
        if let Some(place) = is_ours.then(|| value_in(line, number)).flatten() {
            return Some(replaced(text, at + place.0, at + place.1, number));
        }
        before = line;
        at += line.len();
    }
    None
}

/// Where in this line the old number stands.
fn value_in(line: &str, number: &Number) -> Option<(usize, usize)> {
    let head = format!("var {}", number.name);
    let start = line.find(&head)? + head.len();
    let rest = &line[start..];
    if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let code = rest.split('#').next().unwrap_or(rest);
    let sign = code.find('=')? + 1;
    let value = code[sign..].trim_start();
    let begin = start + sign + code[sign..].len() - value.len();
    // A colon begins what happens when it is set.
    let value = value.split(':').next().unwrap_or(value).trim_end();
    number.is_old(value).then_some((begin, begin + value.len()))
}

/// The nodes of a scene that have the script, or come from a scene with it, may have a number of
/// their own.
fn change_scene(text: &str, number: &Number, with: &HashSet<String>) -> Option<String> {
    let used = used_files(text);
    let head = format!("{} = ", number.name);
    let mut new = String::with_capacity(text.len());
    for part in parts(text) {
        if !part.starts_with("[node ") || !is_one_of(part, &used, with) {
            new.push_str(part);
            continue;
        }
        for line in part.split_inclusive('\n') {
            match line.strip_prefix(&head) {
                Some(value) if number.is_old(value.trim_end()) => {
                    let end = head.len() + value.trim_end().len();
                    new.push_str(&replaced(line, head.len(), end, number));
                }
                _ => new.push_str(line),
            }
        }
    }
    (new != text).then_some(new)
}

fn replaced(text: &str, from: usize, to: usize, number: &Number) -> String {
    format!("{}{}{}", &text[..from], number.to, &text[to..])
}

/// The parts of a scene, each from its `[node ...]` or the like to the next one.
fn parts(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let next = rest.match_indices("\n[").find(|(at, _)| {
            // Lists can go over several lines, but they never begin with a word.
            rest[at + 2..].starts_with(|c: char| c.is_ascii_lowercase())
        });
        let end = next.map_or(rest.len(), |(at, _)| at + 1);
        let (part, others) = rest.split_at(end);
        rest = others;
        Some(part)
    })
}

/// The files that a scene uses, by the name that it gives them.
fn used_files(text: &str) -> HashMap<&str, &str> {
    let heads = parts(text).filter(|part| part.starts_with("[ext_resource "));
    heads
        .filter_map(|head| {
            Some((
                between(head, " id=\"", "\"")?,
                between(head, " path=\"", "\"")?,
            ))
        })
        .collect()
}

/// Whether the node has one of these scripts, or comes from one of these scenes.
fn is_one_of(node: &str, used: &HashMap<&str, &str>, with: &HashSet<String>) -> bool {
    [" instance=ExtResource(\"", "\nscript = ExtResource(\""]
        .iter()
        .filter_map(|head| used.get(between(node, head, "\"")?))
        .any(|address| with.contains(*address))
}

fn between<'a>(text: &'a str, head: &str, end: &str) -> Option<&'a str> {
    let rest = &text[text.find(head)? + head.len()..];
    rest.find(end).map(|at| &rest[..at])
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::super::note_installed;
    use super::*;

    const HERO: &str = "extends Node3D\n\n\
        @export_range(1, 15, 0.1) var speed := 6.0 # metres a second\n\
        @export_range(1, 20)\nvar jump: float = 9.0:\n\tset(value):\n\t\tjump = value\n\
        @export var speed_up := 6.0\nvar plain := 6.0\n\
        @export_range(1, 9) var half := BASE * 0.5\n";
    const HERO_SCENE: &str = "[gd_scene format=3]\n\n\
        [ext_resource type=\"Script\" uid=\"uid://b1\" path=\"res://hero.gd\" id=\"1_a\"]\n\n\
        [node name=\"Hero\" type=\"Node3D\"]\nscript = ExtResource(\"1_a\")\njump = 9.0\n";
    const MAIN: &str = "[gd_scene format=3]\n\n\
        [ext_resource type=\"PackedScene\" path=\"res://hero.tscn\" id=\"2\"]\n\n\
        [node name=\"Main\" type=\"Node3D\"]\nspeed = 6.0\n\n\
        [node name=\"Hero\" parent=\".\" instance=ExtResource(\"2\")]\nspeed = 6.0\n\n\
        [node name=\"Slow\" parent=\".\" instance=ExtResource(\"2\")]\nspeed = 2.0\n";

    fn number(name: &str, from: &str, to: &str) -> String {
        format!(r#"[{{"scripts":["res://hero.gd"],"name":"{name}","from":"{from}","to":"{to}"}}]"#)
    }

    #[test]
    fn numbers_go_into_the_script_and_the_scenes() {
        let dir = tempfile::tempdir().expect("a folder");
        let game = dir.path().join("workspace/akre/game");
        let work = dir.path().join("ubuntu/opt/mesa-android/work/akre");
        for folder in [&game, &work] {
            fs::create_dir_all(folder).expect("folders");
        }
        let write = |name: &str, text: &str| fs::write(game.join(name), text).expect("a file");
        write("project.godot", "config_version=5\n");
        write("hero.gd", HERO);
        write("hero.tscn", HERO_SCENE);
        write("main.tscn", MAIN);
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let file = File::options().write(true).open(game.join("hero.gd"));
        file.and_then(|file| file.set_modified(old))
            .expect("an old file");
        note_installed(
            &dir.path().join("ubuntu"),
            "akre",
            "com.mesa.akre.mesatest",
            old,
        );

        let keep = |app: &str, words: &str| keep(dir.path(), app, words);
        let text = |name: &str| fs::read_to_string(game.join(name)).expect("a file");
        assert!(keep("com.other.mesatest", &number("speed", "6.0", "7.5")).is_err());
        assert!(keep("com.mesa.akre.mesatest", &number("speed", "5.0", "7.5")).is_err());
        assert!(keep("com.mesa.akre.mesatest", &number("half", "3.0", "7.5")).is_err());
        assert!(keep("com.mesa.akre.mesatest", &number("speed", "6.0", "7.5\\nx")).is_err());
        assert_eq!(text("hero.gd"), HERO);

        keep("com.mesa.akre.mesatest", &number("speed", "6.0", "7.5")).expect("it is kept");
        keep("com.mesa.akre.mesatest", &number("jump", "9.0", "8.5")).expect("it is kept");
        let hero = HERO
            .replace("speed := 6.0", "speed := 7.5")
            .replace("= 9.0:", "= 8.5:");
        assert_eq!(text("hero.gd"), hero);
        assert_eq!(text("hero.tscn"), HERO_SCENE.replace("9.0", "8.5"));
        let main = MAIN.replace("(\"2\")]\nspeed = 6.0", "(\"2\")]\nspeed = 7.5");
        assert_eq!(text("main.tscn"), main);
        let time = fs::metadata(game.join("hero.gd")).and_then(|about| about.modified());
        assert_eq!(time.expect("a time"), old);
    }
}
