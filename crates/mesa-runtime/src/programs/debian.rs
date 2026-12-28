//! Debian's newest beside Ubuntu: where it comes from, and what is installed in it.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::catalog;
use crate::rootfs::{extract_rootfs_with, ROOTFS_MARKER};
use crate::shape;
use crate::ubuntu::{download_with_resume, ensure_guest_network, forget_download, PAUSES};

/// The files that Docker's official Debian is made of.
const BASE: &str = "https://raw.githubusercontent.com/debuerreotype/docker-debian-artifacts/\
                    dist-arm64v8/sid/slim/oci/blobs";
/// Debian's own list of what is in which release.
const MADISON: &str = "https://api.ftp-master.debian.org/madison";
/// Any newer one is updated from here, so this never needs to change.
const RELEASE: &str = "sid";
const PATIENCE: Duration = Duration::from_secs(1200);
/// What the user has installed, with the words that the page shows for it.
const KEPT: &str = ".mesa-programs";

pub fn folder(data: &Path) -> PathBuf {
    data.join("programs")
}

/// A program that the user has installed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub id: String,
    /// Empty for programs of the catalog, which know this themselves.
    pub about: String,
    pub size_mb: u32,
}

impl Kept {
    pub fn read(data: &Path) -> Vec<Self> {
        let text = fs::read_to_string(folder(data).join(KEPT)).unwrap_or_default();
        let mut kept: Vec<Self> = serde_json::from_str(&text).unwrap_or_default();
        // Earlier versions could record both "bob" and "mesa-bob". Keep
        // the catalog record when present, or adopt the package record.
        let mut ids: std::collections::HashSet<String> = kept
            .iter()
            .filter(|one| catalog::by_id(&one.id).is_some())
            .map(|one| one.id.clone())
            .collect();
        kept.retain_mut(|one| {
            let id = catalog::program_id(&one.id);
            if id == one.id {
                return true;
            }
            one.id = id.to_owned();
            ids.insert(one.id.clone())
        });
        kept
    }

    pub fn write(data: &Path, kept: &[Self]) -> io::Result<()> {
        fs::write(folder(data).join(KEPT), serde_json::to_vec(kept)?)
    }
}

fn is_ready(data: &Path) -> bool {
    let home = folder(data);
    home.join(ROOTFS_MARKER).is_file() && validate(&home).is_ok()
}

fn validate(root: &Path) -> io::Result<()> {
    let needed = ["usr/bin/bash", "usr/bin/apt-get", "etc/debian_version"];
    match needed.iter().find(|file| !root.join(file).exists()) {
        Some(file) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Debian has no {file}"),
        )),
        None => Ok(()),
    }
}

/// Get Debian, if it is not there yet. `tell` hears how much of it has come, of 100.
pub async fn ensure_debian(data: &Path, mut tell: impl FnMut(u8)) -> Result<(), String> {
    if is_ready(data) {
        ensure_guest_network(&folder(data));
        return Ok(());
    }
    let mut pauses = PAUSES.into_iter();
    let archive = loop {
        match download(data, &mut tell).await {
            Ok(archive) => break archive,
            Err(err) => log::warn!("the start of Debian: {err}"),
        }
        let pause = pauses.next();
        let pause = pause.ok_or("Debian could not be downloaded. Is the phone online?")?;
        tokio::time::sleep(pause).await;
    };
    let home = folder(data);
    let unpacked = tokio::task::spawn_blocking(move || {
        extract_rootfs_with(&archive, &home, RELEASE, validate)?;
        fs::create_dir_all(home.join("workspace"))?;
        // An old list of programs comes with it, but with the date of today. Debian would say
        // that there is nothing newer.
        fs::remove_dir_all(home.join("var/lib/apt/lists"))?;
        ensure_guest_network(&home);
        forget_download(&archive);
        Ok(())
    });
    let unpacked = unpacked
        .await
        .map_err(io::Error::other)
        .and_then(|done| done);
    unpacked.map_err(|err| format!("Debian could not be unpacked: {err}"))
}

/// The small Debian from which all others are made. What came already is not loaded again.
async fn download(data: &Path, tell: &mut impl FnMut(u8)) -> Result<PathBuf, String> {
    #[derive(Deserialize)]
    struct Layer {
        digest: String,
    }
    #[derive(Deserialize)]
    struct Manifest {
        layers: Vec<Layer>,
    }
    let client = reqwest::Client::builder().timeout(PATIENCE).build();
    let client = client.map_err(|err| err.to_string())?;
    let manifest = client.get(format!("{BASE}/image-manifest.json")).send();
    let manifest = async { manifest.await?.error_for_status()?.bytes().await };
    let manifest = manifest.await.map_err(|err| err.to_string())?;
    let manifest: Manifest = serde_json::from_slice(&manifest).map_err(|err| err.to_string())?;
    let layer = manifest.layers.first();
    let sum = layer.and_then(|layer| layer.digest.strip_prefix("sha256:"));
    let sum = sum.ok_or("Debian's list of files cannot be read")?;

    let archive = data.join("debian-base-arm64.tar.gz");
    let url = format!("{BASE}/rootfs.tar.gz");
    let mut told = 0;
    download_with_resume(&client, &url, &archive, sum, sum, |done, total| {
        let percent = crate::ubuntu::percent(done, total);
        if percent != told {
            told = percent;
            tell(percent);
        }
    })
    .await?;
    Ok(archive)
}

/// Every package that is installed, with its version, and the 3D maker.
pub fn installed(data: &Path) -> HashMap<String, String> {
    let status = fs::read_to_string(folder(data).join("var/lib/dpkg/status"));
    let mut found = read_status(&status.unwrap_or_default());
    if shape::is_there(data) {
        found.insert(shape::COMMAND.to_owned(), shape::VERSION.to_owned());
    }
    found
}

pub(super) fn read_status(status: &str) -> HashMap<String, String> {
    let mut found = HashMap::new();
    for part in status.split("\n\n") {
        let field = |name: &str| {
            let mut lines = part.lines();
            lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
        };
        if field("Status") != Some("install ok installed") {
            continue;
        }
        if let (Some(name), Some(version)) = (field("Package"), field("Version")) {
            found.insert(name.to_owned(), version.to_owned());
        }
    }
    found
}

/// Whether Debian has this command. Names with a path in them are none.
pub fn is_there(data: &Path, command: &str) -> bool {
    let places = ["usr/bin", "usr/games", "usr/local/bin"];
    let is_name = !command.is_empty() && !command.contains('/') && !command.starts_with('.');
    // Links lead to places in Debian, which cannot be followed from here.
    let is_in = |place: &&str| {
        let path = folder(data).join(place).join(command);
        // The first install check may run before Debian has been furnished.
        path.symlink_metadata().is_ok()
            && !(command == "bob" && *place == "usr/local/bin" && super::doors::legacy_bob(&path))
    };
    is_name && places.iter().any(is_in)
}

/// The newest versions of these packages that Debian has, those of external makers,
/// and Mesa's own tagged releases (`mesa-bob`, `mesa-turnip`).
///
/// Each source is queried independently so an outage in one (e.g. Debian Madison) never hides
/// updates from the others.
pub async fn newest(packages: &[String]) -> Result<HashMap<String, String>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("Mesa-Android")
        .build()
        .map_err(|err| err.to_string())?;
    let mut found = HashMap::new();
    let mut any_ok = false;
    let mut last_err: Option<String> = None;

    let debian_packages: Vec<&str> = packages
        .iter()
        .map(String::as_str)
        .filter(|pkg| {
            *pkg != shape::COMMAND
                && !catalog::MAKERS.iter().any(|(name, _)| name == pkg)
                && !catalog::MESA_PACKAGES.iter().any(|(name, _)| name == pkg)
        })
        .collect();
    if !debian_packages.is_empty() {
        let query = [
            ("package", debian_packages.join(" ")),
            ("s", "unstable".to_owned()),
            ("a", "arm64,all".to_owned()),
            ("f", "json".to_owned()),
        ];
        match async {
            let answer = client.get(MADISON).query(&query).send().await?;
            answer.error_for_status()?.json::<serde_json::Value>().await
        }
        .await
        {
            Ok(json) => {
                found.extend(read_madison(&json));
                any_ok = true;
            }
            Err(err) => {
                log::warn!("Debian madison: {err}");
                last_err = Some(err.to_string());
            }
        }
    }

    for (package, page) in catalog::MAKERS {
        let answer = client.head(page).send().await;
        match answer {
            Ok(answer) => {
                any_ok = true;
                match version_in(answer.url().path()) {
                    Some(version) => {
                        found.insert(package.to_owned(), version);
                    }
                    None => log::warn!("{page} leads to no version"),
                }
            }
            Err(err) => {
                log::warn!("{package}: {err}");
                last_err = Some(err.to_string());
            }
        }
    }

    match async {
        let answer = client.get(catalog::MESA_REFS).send().await?;
        answer.error_for_status()?.bytes().await
    }
    .await
    {
        Ok(body) => {
            found.extend(versions_from_refs(&body, &catalog::MESA_PACKAGES));
            any_ok = true;
        }
        Err(err) => {
            log::warn!("Mesa release tags: {err}");
            last_err = Some(err.to_string());
        }
    }

    if any_ok {
        Ok(found)
    } else {
        Err(last_err.unwrap_or_else(|| "Could not check for updates".to_owned()))
    }
}

/// `/godotengine/godot-builds/releases/tag/4.8-stable` is 4.8.
pub(super) fn version_in(path: &str) -> Option<String> {
    let version = path.rsplit('/').next()?.strip_suffix("-stable")?;
    is_plain_version(version).then(|| version.to_owned())
}

/// Extract the highest version tag for each `(package, tag_prefix)` from git smart-HTTP
/// `info/refs?service=git-upload-pack` output (ignoring peeled `^{}` refs and pre-releases).
pub(super) fn versions_from_refs(
    refs_body: &[u8],
    packages: &[(&str, &str)],
) -> HashMap<String, String> {
    let mut found: HashMap<String, String> = HashMap::new();
    let text = String::from_utf8_lossy(refs_body);
    for line in text.split(['\n', '\r', '\0']) {
        let Some((_, tag)) = line.split_once(" refs/tags/") else {
            continue;
        };
        if tag.ends_with("^{}") {
            continue;
        }
        for (package, prefix) in packages {
            let Some(version) = tag.strip_prefix(prefix) else {
                continue;
            };
            if !is_plain_version(version) {
                continue;
            }
            let replace = found.get(*package).is_none_or(|prev| {
                mesa_proto::compare_versions(version, prev) == std::cmp::Ordering::Greater
            });
            if replace {
                found.insert((*package).to_owned(), version.to_owned());
            }
        }
    }
    found
}

fn is_plain_version(version: &str) -> bool {
    !version.is_empty()
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `[{"blender": {"unstable": {"5.3.1+dfsg-1": {…}}}}]`
pub(super) fn read_madison(answer: &serde_json::Value) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let lists = answer.as_array().into_iter().flatten();
    for (package, releases) in lists.filter_map(|list| list.as_object()).flatten() {
        let versions = releases
            .as_object()
            .into_iter()
            .flat_map(|all| all.values());
        let versions = versions.filter_map(|release| release.as_object());
        // Pick the highest version numerically (`serde_json::Map` keys are sorted alphabetically,
        // so `"9.1-1"` would otherwise beat `"10.0-1"`).
        let highest = versions
            .flat_map(|release| release.keys())
            .max_by(|a, b| mesa_proto::compare_versions(short(a), short(b)).then_with(|| a.cmp(b)));
        if let Some(version) = highest {
            found.insert(package.clone(), version.clone());
        }
    }
    found
}

/// What people call the version: `7:9.1-3+b1` is 9.1.
pub fn short(version: &str) -> &str {
    let version = version.split_once(':').map_or(version, |(_, rest)| rest);
    let end = version.find(['-', '+', '~']).unwrap_or(version.len());
    &version[..end]
}

/// Which packages belong to a program. Those that are not in the catalog have its own name.
pub fn packages(id: &str) -> Vec<String> {
    match catalog::by_id(id) {
        Some(entry) => entry.packages.iter().map(|&name| name.to_owned()).collect(),
        None => vec![id.to_owned()],
    }
}
