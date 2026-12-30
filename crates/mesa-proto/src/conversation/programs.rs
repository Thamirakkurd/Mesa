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
    /// Results of a manual check, including any sources that could not be reached.
    #[serde(default)]
    pub check_note: String,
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

/// Plain release numbers ignore trailing zero components. Debian packages also
/// have epochs, revisions and prerelease markers that must survive comparison.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    if a.bytes()
        .chain(b.bytes())
        .all(|c| c.is_ascii_digit() || c == b'.')
    {
        let mut a = a.split('.');
        let mut b = b.split('.');
        loop {
            match (a.next(), b.next()) {
                (None, None) => return Ordering::Equal,
                (x, y) => {
                    let order = digits_cmp(x.unwrap_or(""), y.unwrap_or(""));
                    if !order.is_eq() {
                        return order;
                    }
                }
            }
        }
    }
    // deb-version(7): compare the epoch, upstream version, then Debian revision.
    fn parts(s: &str) -> (&str, &str, &str) {
        let (epoch, rest) = s.split_once(':').unwrap_or(("0", s));
        let (upstream, revision) = rest.rsplit_once('-').unwrap_or((rest, "0"));
        (epoch, upstream, revision)
    }
    let (ae, av, ar) = parts(a);
    let (be, bv, br) = parts(b);
    digits_cmp(ae, be)
        .then_with(|| part_cmp(av, bv))
        .then_with(|| part_cmp(ar, br))
}

fn digits_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn part_cmp(mut a: &str, mut b: &str) -> Ordering {
    // Tilde sorts before the end of a part. Letters precede punctuation.
    fn weight(c: Option<u8>) -> i16 {
        match c {
            Some(b'~') => -1,
            None | Some(b'0'..=b'9') => 0,
            Some(c) if c.is_ascii_alphabetic() => i16::from(c),
            Some(c) => i16::from(c) + 256,
        }
    }
    fn digits(s: &str) -> (&str, &str) {
        s.split_at(s.bytes().take_while(u8::is_ascii_digit).count())
    }
    while !a.is_empty() || !b.is_empty() {
        let x = weight(a.bytes().next());
        let y = weight(b.bytes().next());
        if x != y {
            return x.cmp(&y);
        }
        if x != 0 {
            a = &a[a.chars().next().unwrap().len_utf8()..];
            b = &b[b.chars().next().unwrap().len_utf8()..];
            continue;
        }
        let (left, rest_a) = digits(a);
        let (right, rest_b) = digits(b);
        let order = digits_cmp(left, right);
        if !order.is_eq() {
            return order;
        }
        (a, b) = (rest_a, rest_b);
    }
    Ordering::Equal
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
    fn package_revisions_epochs_and_prereleases_count() {
        for (old, new) in [
            ("1.3.3", "1.4"),
            ("5.3.1+dfsg-1", "5.3.1+dfsg-2"),
            ("7:9.1-3+b9", "7:9.1-3+b10"),
            ("1:10.0-1", "2:1.0-1"),
            ("2.0~rc1-1", "2.0-1"),
            ("2.0-1~bpo1", "2.0-1"),
        ] {
            assert_eq!(compare_versions(new, old), Ordering::Greater);
            assert_eq!(compare_versions(old, new), Ordering::Less);
        }
        assert_eq!(compare_versions("0:1.0-0", "1.0"), Ordering::Equal);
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
