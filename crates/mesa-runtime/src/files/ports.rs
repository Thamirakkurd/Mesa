//! Listening-loopback-port detection for the local preview sheet.
//!
//! PRoot shares the host network namespace, so a dev server bound inside the
//! guest shows up in the host `/proc/net/tcp{,6}` exactly like a host process;
//! reading it here needs no guest round-trip.

/// Parse `/proc/net/tcp{,6}` text into sorted, de-duplicated loopback ports.
///
/// Only `LISTEN` sockets (`st == 0A`) bound to `0100007F` (127.0.0.1),
/// `00000000` (0.0.0.0 — includes the loopback route PRoot guests use), the
/// tcp6 loopback form, or the tcp6 any-address form qualify.
pub fn parse_proc_net_tcp(text: &str) -> Vec<u16> {
    let mut ports: Vec<u16> = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || fields[3] != "0A" {
            continue;
        }
        let Some((addr, port_hex)) = fields[1].rsplit_once(':') else {
            continue;
        };
        if !is_loopback_or_any(addr) {
            continue;
        }
        if let Ok(port) = u16::from_str_radix(port_hex, 16) {
            if port != 0 {
                ports.push(port);
            }
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Whether a `/proc/net/tcp{,6}` local address is loopback or any-address.
fn is_loopback_or_any(addr: &str) -> bool {
    addr == "0100007F"
        || addr == "00000000"
        || addr == "00000000000000000000000001000000"
        || (!addr.is_empty() && addr.bytes().all(|byte| byte == b'0'))
}

/// Read both proc tables host-side and merge their loopback listeners.
pub fn list_local_ports() -> Vec<u16> {
    let mut ports = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            ports.extend(parse_proc_net_tcp(&text));
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[cfg(test)]
mod tests {
    use mesa_proto::normalize_preview_url;

    use super::parse_proc_net_tcp;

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

    #[test]
    fn proc_net_tcp_keeps_loopback_and_any_listeners_only() {
        // 0x1F90 = 8080 (127.0.0.1 LISTEN), 0x0050 = 80 (any LISTEN),
        // 0x0035 = 53. The ESTABLISHED duplicate of 8080 and the 127.0.0.2
        // listener (0x0BB8) are excluded; duplicates collapse.
        assert_eq!(parse_proc_net_tcp(TCP), vec![53, 80, 8080]);
    }

    #[test]
    fn proc_net_tcp6_accepts_loopback_and_any_forms() {
        let text = "\
  sl  local_address                         rem_address                        st tx_queue\n\
   0: 00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000 0A 1\n\
   1: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A 1\n\
   2: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 01 1\n";
        assert_eq!(parse_proc_net_tcp(text), vec![80, 8080]);
    }

    #[test]
    fn proc_net_tcp_tolerates_garbage_lines() {
        assert!(parse_proc_net_tcp("").is_empty());
        assert!(parse_proc_net_tcp("not a proc line\n:::zz 0A\n").is_empty());
        assert!(parse_proc_net_tcp("0: 0100007F:ZZZZ x 0A\n").is_empty());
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
