//! In-app APK self-updater: release parsing, bounded download and verification.

mod fetch;
mod release;

pub use fetch::{
    build_update_client, download_apk, fetch_release, fetch_sums, verify, ReleaseLookup, REPO_API,
};
pub use release::{
    apk_name_for, is_newer, is_newer_for, parse_release, parse_release_list_for, parse_sha256sums,
    ReleaseInfo, DEV_APK_NAME, PROD_APK_NAME, SUMS_NAME,
};
