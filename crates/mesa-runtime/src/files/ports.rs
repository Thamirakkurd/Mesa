//! Listening-loopback-port detection for the local preview sheet.
//!
//! PRoot shares the host network namespace, so a dev server bound inside the
//! guest shows up in the host `/proc/net/tcp{,6}` exactly like a host process.
//! On Android 10+ SELinux denies `untrusted_app` reads of those tables, so
//! discovery runs as a three-tier pipeline (see [`discover_local_ports`]):
//! direct `/proc/net/tcp{,6}` read, the same tables through Shizuku
//! (`uid=2000`, filtered to Mesa's own UID), then fast loopback connect
//! probes over common dev ports plus URL ports hinted by recent PTY output.

use std::sync::Arc;
use std::time::Duration;

use crate::pilot::PilotService;

/// Fixed Shizuku command for the Tier 2 table dump (never interpolated).
const SHIZUKU_PROC_CMD: &str = "cat /proc/net/tcp /proc/net/tcp6 2>/dev/null";
/// Common loopback dev-server ports probed by Tier 3.
pub const COMMON_DEV_PORTS: [u16; 12] = [
    3000, 3001, 4173, 4200, 5000, 5173, 5174, 8000, 8080, 8081, 8888, 9000,
];

/// Parse `/proc/net/tcp{,6}` text into `(port, uid)` pairs for `LISTEN`
/// (`st == 0A`) loopback or any-address rows. Rows without a parseable uid
/// column (`fields[7]`) are skipped.
pub fn parse_proc_net_listeners(text: &str) -> Vec<(u16, u32)> {
    let mut rows: Vec<(u16, u32)> = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 8 || fields[3] != "0A" {
            continue;
        }
        let Some((addr, port_hex)) = fields[1].rsplit_once(':') else {
            continue;
        };
        if !is_loopback_or_any(addr) {
            continue;
        }
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        let Ok(uid) = fields[7].parse::<u32>() else {
            continue;
        };
        if port != 0 {
            rows.push((port, uid));
        }
    }
    rows
}

/// Whether a `/proc/net/tcp{,6}` local address is loopback or any-address.
fn is_loopback_or_any(addr: &str) -> bool {
    addr == "0100007F"
        || addr == "00000000"
        || addr == "00000000000000000000000001000000"
        || addr == "0000000000000000FFFF00000100007F"
        || (!addr.is_empty() && addr.bytes().all(|byte| byte == b'0'))
}

/// Parse `/proc/net/tcp{,6}` text into sorted, de-duplicated loopback ports.
pub fn parse_proc_net_tcp(text: &str) -> Vec<u16> {
    ports_for_uid(text, None)
}

/// Sorted, de-duplicated listener ports for one uid (`None` keeps every uid).
pub fn ports_for_uid(text: &str, uid: Option<u32>) -> Vec<u16> {
    let mut ports: Vec<u16> = parse_proc_net_listeners(text)
        .into_iter()
        .filter(|(_, row_uid)| uid.is_none_or(|want| *row_uid == want))
        .map(|(port, _)| port)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Whether `text` holds at least one data row (8+ fields, not the header).
fn has_data_row(text: &str) -> bool {
    text.lines().any(|line| {
        let mut fields = line.split_whitespace();
        matches!(fields.next(), Some(first) if first != "sl" && first.ends_with(':'))
            && fields.count() >= 7
    })
}

/// Read the real uid from `/proc/self/status` content (`Uid:` line).
pub fn parse_status_uid(status: &str) -> Option<u32> {
    status.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("Uid:") {
            return None;
        }
        fields.next()?.parse().ok()
    })
}

/// This process's uid from `/proc/self/status`, when readable.
pub fn own_uid() -> Option<u32> {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| parse_status_uid(&text))
}

/// Tier 1: direct `/proc/net/tcp{,6}` read through an injectable reader.
/// `Some(ports)` only when a table was readable and held a data row.
pub fn direct_tier<R>(read: R, uid: Option<u32>) -> Option<Vec<u16>>
where
    R: Fn(&str) -> std::io::Result<String>,
{
    let mut any_row = false;
    let mut ports: Vec<u16> = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(text) = read(path) {
            any_row = any_row || has_data_row(&text);
            ports.extend(ports_for_uid(&text, uid));
        }
    }
    if !any_row {
        return None;
    }
    ports.sort_unstable();
    ports.dedup();
    Some(ports)
}

/// Tier 2: read both tables through the connected Shizuku shell and keep
/// only Mesa's own uid's listeners. Errs when the runner fails or the dump
/// holds no data row at all.
pub async fn shizuku_tier(pilot: &Arc<PilotService>, uid: Option<u32>) -> Result<Vec<u16>, String> {
    let call = pilot.begin_call();
    let output = pilot
        .run_with_timeout(&call, SHIZUKU_PROC_CMD, Duration::from_secs(4))
        .await?;
    let text = output.stdout_text();
    if !has_data_row(&text) {
        return Err("no /proc/net/tcp rows via shizuku".to_owned());
    }
    Ok(ports_for_uid(&text, uid))
}

/// Tier 3: parallel 120 ms loopback connect probes over the common dev
/// ports plus any non-zero hint ports from recent PTY output.
pub async fn connect_probe_tier(hints: &[u16]) -> Vec<u16> {
    let mut candidates: Vec<u16> = COMMON_DEV_PORTS.to_vec();
    candidates.extend(hints.iter().copied().filter(|port| *port != 0));
    candidates.sort_unstable();
    candidates.dedup();
    let mut set = tokio::task::JoinSet::new();
    for port in candidates {
        set.spawn(async move {
            let open = tokio::time::timeout(
                Duration::from_millis(120),
                tokio::net::TcpStream::connect(("127.0.0.1", port)),
            )
            .await
            .is_ok_and(|result| result.is_ok());
            (port, open)
        });
    }
    let mut ports: Vec<u16> = Vec::new();
    while let Some(joined) = set.join_next().await {
        if let Ok((port, true)) = joined {
            ports.push(port);
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Extract loopback URL ports (`127.0.0.1:`, `localhost:`, `0.0.0.0:`)
/// mentioned in `text`, sorted and de-duplicated. Plain string scanning.
pub fn parse_loopback_url_ports(text: &str) -> Vec<u16> {
    let lower = text.to_ascii_lowercase();
    let mut ports: Vec<u16> = Vec::new();
    for needle in ["127.0.0.1:", "localhost:", "0.0.0.0:"] {
        let mut start = 0usize;
        while let Some(index) = lower[start..].find(needle) {
            let pos = start + index + needle.len();
            let digits: String = lower[pos..]
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect();
            if let Ok(value) = digits.parse::<u32>() {
                if (1..=65535).contains(&value) {
                    ports.push(value as u16);
                }
            }
            start = pos;
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Which discovery tier produced a [`PortDiscovery`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortTier {
    /// Direct host `/proc/net/tcp{,6}` read.
    ProcNetDirect,
    /// `/proc/net/tcp{,6}` through Shizuku (`uid=2000`), own-uid filtered.
    ShizukuProcNet,
    /// Loopback connect probes (no readable table, no Shizuku).
    ConnectProbe,
}

impl PortTier {
    /// Short label used in self-test details and logs.
    pub fn label(self) -> &'static str {
        match self {
            Self::ProcNetDirect => "proc-net-direct",
            Self::ShizukuProcNet => "shizuku-proc-net",
            Self::ConnectProbe => "connect-probe",
        }
    }
}

/// One discovery result: the ports, the tier that found them, and the
/// own-uid filter that was applied (`None` when unreadable).
#[derive(Debug, Clone)]
pub struct PortDiscovery {
    pub ports: Vec<u16>,
    pub tier: PortTier,
    pub uid: Option<u32>,
}

impl PortDiscovery {
    /// Human-readable provenance, e.g. `shizuku-proc-net (uid=10234)`.
    pub fn describe(&self) -> String {
        match self.uid {
            Some(uid) => format!("{} (uid={uid})", self.tier.label()),
            None => format!("{} (uid=unknown)", self.tier.label()),
        }
    }
}

/// Three-tier local-port discovery shared by the Preview sheet and the
/// Full Device Self-Test. Tier 1 wins whenever the tables are readable
/// (even when empty); Tier 2 runs only over a connected Shizuku and its
/// `Ok` is final; Tier 3 is the last resort.
pub async fn discover_local_ports(
    pilot: Option<&Arc<PilotService>>,
    hints: &[u16],
) -> PortDiscovery {
    let uid = own_uid();
    if let Some(ports) = direct_tier(|path| std::fs::read_to_string(path), uid) {
        return PortDiscovery {
            ports,
            tier: PortTier::ProcNetDirect,
            uid,
        };
    }
    let shizuku_ports = match pilot {
        Some(pilot) if pilot.status().state.connected() => shizuku_tier(pilot, uid).await.ok(),
        _ => None,
    };
    if let Some(ports) = shizuku_ports {
        return PortDiscovery {
            ports,
            tier: PortTier::ShizukuProcNet,
            uid,
        };
    }
    let ports = connect_probe_tier(hints).await;
    PortDiscovery {
        ports,
        tier: PortTier::ConnectProbe,
        uid,
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;

    use mesa_proto::{normalize_preview_url, ShizukuState, ShizukuStatus};
    use tokio_util::sync::CancellationToken;

    use super::{
        connect_probe_tier, direct_tier, parse_loopback_url_ports, parse_proc_net_tcp,
        parse_status_uid, ports_for_uid, shizuku_tier,
    };
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
    use crate::pilot::PilotService;

    const TCP: &str = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1 1\
 2 3\n\
   1: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 2 1 2\
 3 4\n\
   2: 0100007F:1F90 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 3 1 3\
 4 5\n\
   3: 0200007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4 1 4\
 5 6\n\
   4: 0100007F:0035 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5 1 5\
 6 7\n";

    /// Two uids: 10234 owns 8080, uid 1000 owns 80 and 53 (plus noise rows).
    const TCP_TWO_UIDS: &str = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000 10234        0 1 1 1\
 2 3\n\
   1: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 2 1 2\
 3 4\n\
   2: 0100007F:0035 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 3 1 3\
 4 5\n";

    #[test]
    fn proc_net_tcp_keeps_loopback_and_any_listeners_only() {
        // 0x1F90 = 8080 (127.0.0.1 LISTEN), 0x0050 = 80 (any LISTEN),
        // 0x0035 = 53. The ESTABLISHED duplicate of 8080 and the 127.0.0.2
        // listener (0x0BB8) are excluded; duplicates collapse.
        assert_eq!(parse_proc_net_tcp(TCP), vec![53, 80, 8080]);
    }

    #[test]
    fn ports_filter_to_one_uid_when_given() {
        assert_eq!(ports_for_uid(TCP_TWO_UIDS, Some(10234)), vec![8080]);
        assert_eq!(ports_for_uid(TCP_TWO_UIDS, Some(1000)), vec![53, 80]);
        assert_eq!(ports_for_uid(TCP_TWO_UIDS, None), vec![53, 80, 8080]);
    }

    #[test]
    fn proc_net_tcp6_accepts_loopback_and_any_forms() {
        let text = "\
  sl  local_address                         rem_address                        st tx_queue \
rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000 0A \
00000000:00000000 00:00000000 00000000  1000        0 1 1 1 2 3\n\
   1: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A \
00000000:00000000 00:00000000 00000000  1000        0 2 1 2 3 4\n\
   2: 0000000000000000FFFF00000100007F:0BB8 00000000000000000000000000000000:0000 0A \
00000000:00000000 00:00000000 00000000  1000        0 3 1 3 4 5\n\
   3: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 01 \
00000000:00000000 00:00000000 00000000  1000        0 4 1 4 5 6\n";
        // 8080 loopback, 80 any, 3000 IPv4-mapped loopback; the ESTABLISHED
        // 3000 duplicate is excluded.
        assert_eq!(parse_proc_net_tcp(text), vec![80, 3000, 8080]);
    }

    #[test]
    fn proc_net_tcp_tolerates_garbage_lines() {
        assert!(parse_proc_net_tcp("").is_empty());
        assert!(parse_proc_net_tcp("not a proc line\n:::zz 0A\n").is_empty());
        assert!(parse_proc_net_tcp("0: 0100007F:ZZZZ x 0A\n").is_empty());
    }

    #[test]
    fn status_uid_reads_the_first_uid_column() {
        assert_eq!(
            parse_status_uid("Name:\tx\nUid:\t10234\t10234\t10234\t10234\n"),
            Some(10234)
        );
        assert_eq!(parse_status_uid("Uid: 1000 1000\n"), Some(1000));
        assert_eq!(parse_status_uid("Name:\tx\n"), None);
    }

    #[test]
    fn direct_tier_denied_read_yields_none() {
        let denied = direct_tier(
            |_| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            Some(10234),
        );
        assert!(denied.is_none());
        let canned = direct_tier(|_| Ok(TCP_TWO_UIDS.to_owned()), Some(10234));
        assert_eq!(canned, Some(vec![8080]));
        let header_only = direct_tier(
            |_| {
                Ok(
                    "  sl  local_address rem_address st tx_queue rx_queue tr tm retrnsmt \
uid timeout inode\n"
                        .to_owned(),
                )
            },
            None,
        );
        assert!(header_only.is_none());
    }

    #[test]
    fn loopback_url_ports_parse_and_bound() {
        let text = "  ➜  Local:   http://localhost:5173/\nServing at \
http://127.0.0.1:8000 and 0.0.0.0:99999";
        assert_eq!(parse_loopback_url_ports(text), vec![5173, 8000]);
        assert!(parse_loopback_url_ports("no urls here").is_empty());
        assert_eq!(parse_loopback_url_ports("LOCALHOST:3000 again"), vec![3000]);
    }

    #[tokio::test]
    async fn connect_probe_finds_a_live_hinted_listener_only() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind loopback");
        let port = listener.local_addr().expect("addr").port();
        let found = connect_probe_tier(&[port]).await;
        assert!(
            found.contains(&port),
            "live port {port} missing from {found:?}"
        );
        drop(listener);
        let missed = connect_probe_tier(&[port]).await;
        assert!(!missed.contains(&port), "closed port {port} reported open");
    }

    struct ProcRunner {
        dump: String,
    }

    impl RishRunner for ProcRunner {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            let dump = self.dump.clone();
            Box::pin(async move {
                Ok(RishOutput {
                    code: 0,
                    stdout: dump.into_bytes(),
                    stderr: String::new(),
                })
            })
        }

        fn warm_up<'a>(
            &'a self,
            _cancel: &'a CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
            Box::pin(async move { Ok(2000) })
        }
    }

    #[tokio::test]
    async fn shizuku_tier_filters_to_the_own_uid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(ProcRunner {
                dump: TCP_TWO_UIDS.to_owned(),
            }),
        ));
        service.set_status(ShizukuStatus {
            state: ShizukuState::Connected,
            uid: 2000,
            message: "uid=2000".to_owned(),
            rish_path: String::new(),
            dex_path: String::new(),
        });
        let ports = shizuku_tier(&service, Some(10234)).await.expect("tier 2");
        assert_eq!(ports, vec![8080]);
    }

    #[test]
    fn preview_url_normalisation_is_loopback_http_only() {
        let ok = |input: &str| normalize_preview_url(input);
        assert_eq!(
            ok("http://127.0.0.1:5173"),
            Some("http://127.0.0.1:5173/".to_owned())
        );
        assert_eq!(
            ok("http://localhost:3000/app?x=1"),
            Some("http://localhost:3000/app?x=1".to_owned())
        );
        assert_eq!(
            ok("HTTP://LOCALHOST:8080"),
            Some("http://localhost:8080/".to_owned())
        );
        assert_eq!(ok("https://127.0.0.1:5173/"), None);
        assert_eq!(ok("http://example.com:5173/"), None);
        assert_eq!(ok("http://127.0.0.1/"), None);
        assert_eq!(ok("http://127.0.0.1:0/"), None);
        assert_eq!(ok("http://127.0.0.1:65536/"), None);
        assert_eq!(ok("http://user@127.0.0.1:5173/"), None);
        assert_eq!(ok("http://127.0.0.1:5173/a b"), None);
        assert_eq!(ok("localhost:5173"), None);
        assert_eq!(ok(""), None);
    }
}
