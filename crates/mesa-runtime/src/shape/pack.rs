//! What the 3D maker needs, and the app does not bring: the networks of TripoSG, made ready for
//! the Snapdragon 8 Elite by Spotnack, and the libraries that they were made for.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;

use crate::resources::storage::check_room;
use crate::ubuntu::download_with_resume;

/// About this much to download, and as much on the phone.
pub const MEGABYTES: u32 = 5_630;
/// One certain state, so that nobody can change the files later.
const NETWORKS: &str = "https://huggingface.co/spotnack/spotnackgen-sm8750-qnn/resolve/26c6e64469da70372225049cb4f846310efee4c8/v3-fp32-padded-50step";
const LIST: &str = "models_manifest.json";
const MAVEN: &str = "https://repo1.maven.org/maven2";
/// Written at the end, with the state that is there.
const READY: &str = "ready";
/// The chip that the networks were made for.
const CHIP: &str = "SM8750";

struct Package {
    path: &'static str,
    sha1: &'static str,
    libraries: &'static [&'static str],
}

/// `scripts/build-shape.sh` looks at the same two.
const PACKAGES: [Package; 2] = [
    Package {
        path: "com/microsoft/onnxruntime/onnxruntime-android-qnn/1.29.0/onnxruntime-android-qnn-1.29.0.aar",
        sha1: "1a09d294a9df7603aa01a54fb381aaa409323d24",
        libraries: &["libonnxruntime.so"],
    },
    Package {
        path: "com/qualcomm/qti/qnn-runtime/2.50.0/qnn-runtime-2.50.0.aar",
        sha1: "d97fcc57fcdaee76dd2ddec4de2ab2b1d83667cb",
        libraries: &[
            "libQnnHtp.so",
            "libQnnSystem.so",
            "libQnnHtpV79Stub.so",
            "libQnnHtpV79Skel.so",
        ],
    },
];

#[derive(Deserialize)]
struct List {
    files: Vec<Part>,
}

#[derive(Deserialize)]
struct Part {
    path: String,
    bytes: u64,
    sha256: String,
}

pub fn folder(data: &Path) -> PathBuf {
    data.join("shape-maker")
}

pub fn is_there(data: &Path) -> bool {
    fs::read_to_string(folder(data).join(READY)).is_ok_and(|state| state == NETWORKS)
}

pub async fn remove(data: &Path) -> Result<(), String> {
    match tokio::fs::remove_dir_all(folder(data)).await {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err.to_string()),
        _ => Ok(()),
    }
}

/// Download everything. What is there already stays, also after an interruption.
pub async fn install(data: &Path, mut tell: impl FnMut(u8)) -> Result<(), String> {
    if let Some(other) = chip().filter(|chip| !chip.starts_with(CHIP)) {
        return Err(format!(
            "The 3D maker needs a Snapdragon 8 Elite ({CHIP}). This phone has {other}."
        ));
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .https_only(true)
        .build()
        .map_err(|err| err.to_string())?;
    let folder = folder(data);
    make_folder(&folder)?;
    let _ = fs::remove_file(folder.join(READY));
    for package in PACKAGES {
        bring_libraries(&client, &folder, &package).await?;
    }

    let list = client.get(format!("{NETWORKS}/{LIST}")).send();
    let list = async { list.await?.error_for_status()?.json::<List>().await };
    let list = list.await.map_err(|err| err.to_string())?;
    let is_done = |part: &Part| {
        let file = folder.join(&part.path).metadata();
        file.is_ok_and(|file| file.len() == part.bytes)
    };
    let all: u64 = list.files.iter().map(|part| part.bytes).sum();
    let missing = list.files.iter().filter(|part| !is_done(part));
    check_room(&folder, missing.map(|part| part.bytes).sum())?;
    let mut before = 0;
    let mut told = 0;
    for part in &list.files {
        let is_plain = Path::new(&part.path)
            .components()
            .all(|step| matches!(step, Component::Normal(_)));
        if !is_plain {
            return Err(format!("{} is no name of a file", part.path));
        }
        if !is_done(part) {
            let file = folder.join(&part.path);
            make_folder(file.parent().unwrap_or(&folder))?;
            let url = format!("{NETWORKS}/{}", part.path);
            let sum = &part.sha256;
            download_with_resume(&client, &url, &file, sum, sum, |done, _| {
                let percent = crate::ubuntu::percent(before + done, all);
                if percent != told {
                    told = percent;
                    tell(percent);
                }
            })
            .await
            .map_err(|err| format!("{}: {err}", part.path))?;
        }
        before += part.bytes;
    }
    fs::write(folder.join(READY), NETWORKS).map_err(|err| err.to_string())
}

fn make_folder(folder: &Path) -> Result<(), String> {
    fs::create_dir_all(folder).map_err(|err| format!("{}: {err}", folder.display()))
}

async fn bring_libraries(
    client: &reqwest::Client,
    folder: &Path,
    package: &Package,
) -> Result<(), String> {
    let mark = folder.join(format!("{}.ok", package.sha1));
    if mark.exists() {
        return Ok(());
    }
    let archive = folder.join(format!("{}.aar", package.sha1));
    let get = async {
        let answer = client.get(format!("{MAVEN}/{}", package.path)).send();
        let mut answer = answer.await?.error_for_status()?;
        let mut sum = Sha1::new();
        let mut file = tokio::fs::File::create(&archive).await?;
        while let Some(bytes) = answer.chunk().await? {
            sum.update(&bytes);
            file.write_all(&bytes).await?;
        }
        file.flush().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(format!("{:x}", sum.finalize()))
    };
    let sum = get.await.map_err(|err| err.to_string())?;
    if sum != package.sha1 {
        return Err("The libraries for the AI chip arrived damaged. Try again.".to_owned());
    }
    for library in package.libraries {
        unpack(&archive, library, &folder.join(library))
            .map_err(|err| format!("{library}: {err}"))?;
    }
    let _ = fs::remove_file(&archive);
    fs::write(mark, "").map_err(|err| err.to_string())
}

fn unpack(archive: &Path, library: &str, to: &Path) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(File::open(archive)?).map_err(io::Error::other)?;
    let from = archive.by_name(&format!("jni/arm64-v8a/{library}"));
    let mut from = from.map_err(io::Error::other)?;
    // An older one cannot be written to.
    let _ = fs::remove_file(to);
    io::copy(&mut from, &mut File::create(to)?)?;
    // Android wants code that is loaded later to be read only.
    fs::set_permissions(to, fs::Permissions::from_mode(0o555))
}

/// The phone's chip, such as "SM8750". `None`: it does not say.
#[cfg(target_os = "android")]
fn chip() -> Option<String> {
    let mut value = [0_u8; libc::PROP_VALUE_MAX as usize];
    // SAFETY: the name ends with a zero, and `value` has the size that the system asks for.
    let length =
        unsafe { libc::__system_property_get(c"ro.soc.model".as_ptr(), value.as_mut_ptr().cast()) };
    let length = usize::try_from(length).ok()?;
    let name = String::from_utf8_lossy(value.get(..length)?).into_owned();
    (!name.is_empty()).then_some(name)
}

#[cfg(not(target_os = "android"))]
fn chip() -> Option<String> {
    None
}
