//! In-app APK self-updater: release parsing, bounded download and verification.

mod fetch;
mod release;

pub use fetch::{download_apk, fetch_release, fetch_sums, verify, ReleaseLookup, REPO_API};
pub use release::{is_newer, parse_release, parse_release_list, parse_sha256sums, ReleaseInfo};
