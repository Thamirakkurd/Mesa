//! Pure, I/O-free decisions for the resumable Ubuntu rootfs download.

/// What the downloader should do with an existing `.part` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagingPlan {
    /// Append to the existing prefix, starting at this byte offset.
    Resume { from: u64 },
    /// Discard the partial file and download from zero.
    Restart,
    /// The prefix is complete; only the checksum still needs checking.
    VerifyOnly,
}

/// Decide how to continue a download from local staging metadata.
///
/// A changed expected checksum invalidates the cached bytes, and a server that
/// ignored `Range` returned 200, so appending would produce a corrupt tar.
pub fn decide_staging(
    part_len: u64,
    expected_sha: &str,
    meta_sha: &str,
    range_accepted: bool,
    total: u64,
) -> StagingPlan {
    if expected_sha != meta_sha {
        return StagingPlan::Restart;
    }
    if part_len == 0 {
        return StagingPlan::Resume { from: 0 };
    }
    if total > 0 && part_len >= total {
        return StagingPlan::VerifyOnly;
    }
    if !range_accepted {
        return StagingPlan::Restart;
    }
    StagingPlan::Resume { from: part_len }
}

/// Integer percentage, saturating at 100 and safe for huge byte counts.
pub fn percent(done: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let value = done.saturating_mul(100) / total;
    value.min(100) as u8
}

/// Pick the newest Ubuntu Base arm64 tarball from an official `SHA256SUMS`.
///
/// Ubuntu's directory keeps only the latest point release, so the filename is
/// discovered rather than hard-coded.
pub fn pick_ubuntu_entry(sha256sums: &str) -> Option<(String, String)> {
    let mut best: Option<(u64, String, String)> = None;
    for line in sha256sums.lines() {
        let mut fields = line.split_whitespace();
        let Some(sha) = fields.next() else {
            continue;
        };
        let Some(file) = fields.next() else {
            continue;
        };
        let file = file.trim_start_matches('*');
        if sha.len() != 64 || !is_ubuntu_base(file) {
            continue;
        }
        let point = point_release(file);
        if best.as_ref().is_none_or(|(current, _, _)| point > *current) {
            best = Some((point, sha.to_owned(), file.to_owned()));
        }
    }
    best.map(|(_, sha, file)| (sha, file))
}

fn is_ubuntu_base(file: &str) -> bool {
    file.starts_with("ubuntu-base-24.04")
        && file.contains("-base-arm64.tar.gz")
        && !file.contains('/')
}

/// Point-release number: `24.04` is 0, `24.04.3` is 3.
fn point_release(file: &str) -> u64 {
    let rest = file.strip_prefix("ubuntu-base-24.04").unwrap_or("");
    let digits: String = rest
        .trim_start_matches('.')
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    digits.parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{decide_staging, percent, pick_ubuntu_entry, StagingPlan};

    #[test]
    fn resumes_and_restarts_from_staging_metadata() {
        assert_eq!(
            decide_staging(512, "abc", "abc", true, 1024),
            StagingPlan::Resume { from: 512 }
        );
        assert_eq!(
            decide_staging(0, "abc", "abc", false, 1024),
            StagingPlan::Resume { from: 0 }
        );
        assert_eq!(
            decide_staging(512, "new", "old", true, 1024),
            StagingPlan::Restart
        );
        assert_eq!(
            decide_staging(512, "abc", "abc", false, 1024),
            StagingPlan::Restart
        );
        assert_eq!(
            decide_staging(1024, "abc", "abc", true, 1024),
            StagingPlan::VerifyOnly
        );
    }

    #[test]
    fn percent_is_bounded() {
        assert_eq!(percent(42, 100), 42);
        assert_eq!(percent(200, 100), 100);
        assert_eq!(percent(1, 0), 0);
    }

    #[test]
    fn picks_the_highest_point_release() {
        let sums = concat!(
            "\n   \n",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ",
            "ubuntu-base-24.04-base-arm64.tar.gz\n",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *",
            "ubuntu-base-24.04.1-base-arm64.tar.gz\n",
            "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc  ",
            "ubuntu-base-24.04-base-amd64.tar.gz\n",
        );
        let (sha, file) = pick_ubuntu_entry(sums).expect("an arm64 entry");
        assert_eq!(sha, "b".repeat(64));
        assert_eq!(file, "ubuntu-base-24.04.1-base-arm64.tar.gz");
        assert!(pick_ubuntu_entry("\n  \nnonsense\n").is_none());
    }
}
