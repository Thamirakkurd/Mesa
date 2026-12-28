//! Linux programs that the user installs one by one, and the Linux systems below them.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// All that the page of programs shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Programs {
    pub list: Vec<Program>,
    /// What Debian has for the words in the search box.
    pub found: Vec<Program>,
    /// What is being installed, updated or removed now.
    pub work: Option<ProgramWork>,
    /// Those whose turn comes after it, by their id.
    pub waiting: Vec<String>,
    /// An AI needs a program that is not on the phone.
    pub ask: Option<ProgramAsk>,
    /// Why the last work did not succeed.
    pub problem: String,
    pub free_bytes: u64,
    pub ubuntu: UbuntuState,
    /// Currently checking upstream registries for newer versions.
    #[serde(default)]
    pub checking: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    pub id: String,
    pub name: String,
    /// What it is good for, in a few words.
    pub about: String,
    pub group: ProgramGroup,
    /// The version on the phone; empty when it is not there.
    pub version: String,
    /// The newest one that can be had; empty when that is not known.
    pub newest: String,
    pub download_mb: u32,
    /// Its room on the phone. Before it is installed this is a guess.
    pub size_mb: u32,
    /// The graphics chip that draws for it, or that none does. Empty when there is nothing to say.
    pub chip: String,
}

impl Program {
    pub fn is_there(&self) -> bool {
        !self.version.is_empty()
    }

    pub fn has_update(&self) -> bool {
        self.is_there()
            && !self.newest.is_empty()
            && compare_versions(&self.newest, &self.version) == Ordering::Greater
    }
}

/// Compare two short version strings (e.g. `"5.3.10"` vs `"5.3.9"`, `"4.8.1"` vs `"4.8"`).
/// Dot-separated numeric parts are compared numerically with missing trailing zeros treated as 0.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let mut a_parts = a.split('.');
    let mut b_parts = b.split('.');
    loop {
        match (a_parts.next(), b_parts.next()) {
            (None, None) => return Ordering::Equal,
            (lhs, rhs) => {
                let lhs = lhs.unwrap_or("0");
                let rhs = rhs.unwrap_or("0");
                let ord = match (lhs.parse::<u64>(), rhs.parse::<u64>()) {
                    (Ok(l), Ok(r)) => l.cmp(&r),
                    _ => compare_alnum(lhs, rhs),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn compare_alnum(a: &str, b: &str) -> Ordering {
    let mut a = a;
    let mut b = b;
    while !a.is_empty() || !b.is_empty() {
        let (a_num, a_rest) = split_digits(a);
        let (b_num, b_rest) = split_digits(b);
        if !a_num.is_empty() || !b_num.is_empty() {
            let ord = match (a_num.parse::<u64>(), b_num.parse::<u64>()) {
                (Ok(l), Ok(r)) => l.cmp(&r),
                _ => a_num.cmp(b_num),
            };
            if ord != Ordering::Equal {
                return ord;
            }
            a = a_rest;
            b = b_rest;
            continue;
        }
        let (a_txt, a_rest) = split_non_digits(a);
        let (b_txt, b_rest) = split_non_digits(b);
        let ord = a_txt.cmp(b_txt);
        if ord != Ordering::Equal {
            return ord;
        }
        a = a_rest;
        b = b_rest;
    }
    Ordering::Equal
}

fn split_digits(s: &str) -> (&str, &str) {
    let idx = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s.split_at(idx)
}

fn split_non_digits(s: &str) -> (&str, &str) {
    let idx = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
    s.split_at(idx)
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use super::{compare_versions, Program};

    #[test]
    fn compare_versions_orders_numerically() {
        assert_eq!(compare_versions("1.3.3", "1.3.1"), Ordering::Greater);
        assert_eq!(compare_versions("1.3.10", "1.3.9"), Ordering::Greater);
        assert_eq!(compare_versions("10.0.9", "9.0.1"), Ordering::Greater);
        assert_eq!(compare_versions("4.8.1", "4.8"), Ordering::Greater);
        assert_eq!(compare_versions("4.8", "4.8.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.3.1", "1.3.3"), Ordering::Less);
        assert_eq!(compare_versions("26.3.3", "26.3.3"), Ordering::Equal);
    }

    #[test]
    fn has_update_only_triggers_for_newer_versions() {
        let mut bob = Program {
            id: "bob".to_owned(),
            version: "1.3.1".to_owned(),
            newest: "1.3.3".to_owned(),
            ..Program::default()
        };
        assert!(bob.has_update());
        bob.newest = "1.3.1".to_owned();
        assert!(!bob.has_update());
        bob.newest = "1.3.0".to_owned();
        assert!(!bob.has_update());
        bob.version.clear();
        bob.newest = "1.3.3".to_owned();
        assert!(!bob.has_update());
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgramGroup {
    Pictures,
    Sound,
    Office,
    Making,
    Maps,
    #[default]
    Other,
}

impl ProgramGroup {
    pub const ALL: [Self; 6] = [
        Self::Making,
        Self::Pictures,
        Self::Sound,
        Self::Office,
        Self::Maps,
        Self::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Pictures => "Pictures and design",
            Self::Sound => "Sound and video",
            Self::Office => "Documents",
            Self::Making => "3D and games",
            Self::Maps => "Maps and technology",
            Self::Other => "More",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramWork {
    /// The program, or [`ProgramWork::UBUNTU`].
    pub id: String,
    /// "Installing", "Removing" and so on.
    pub what: String,
    /// Of 100. 0 when that is not known.
    pub percent: u8,
}

impl ProgramWork {
    pub const UBUNTU: &str = "ubuntu";
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramAsk {
    pub number: u32,
    pub program: Program,
}

/// Mesa's Ubuntu, where the chats and the terminal are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UbuntuState {
    /// Such as "24.04.3". Empty: there is none yet.
    pub version: String,
    /// A newer release that Mesa can move to; empty when there is none.
    pub next: String,
    /// The one before, which is kept for the way back; empty when there is none.
    pub before: String,
    pub before_mb: u32,
    /// When its programs were last brought up to date, in milliseconds since 1970. 0: never.
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgramsOp {
    /// Say how it is, and look for newer versions if the cache is stale.
    Look,
    /// Force a fresh check for newer versions right now.
    CheckUpdates,
    /// Look for these words among all programs of Debian.
    Find(String),
    Install(String),
    Remove(String),
    /// Stop what is being done with this one, or take it out of those that wait.
    Stop(String),
    /// The user's answer to a [`ProgramAsk`].
    Answer {
        number: u32,
        install: bool,
    },
    /// Bring all that is in Ubuntu up to date.
    UpdateUbuntu,
    /// Put the next release of Ubuntu beside this one, and go on there.
    MoveUbuntu,
    /// Go back to the Ubuntu before.
    MoveBack,
    /// Delete the Ubuntu before.
    RemoveBefore,
    /// Make a 3D model from this picture of a project, beside it.
    MakeShape {
        project_id: String,
        rel: String,
    },
}
