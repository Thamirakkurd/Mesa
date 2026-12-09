//! In-app APK self-updater: release parsing, bounded download and verification.

mod fetch;
mod release;

pub use fetch::{download_apk, fetch_latest, fetch_sums, verify};
pub use release::{is_newer, parse_release, parse_sha256sums, ReleaseInfo};
