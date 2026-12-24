//! The ports of servers on this phone that a program names in the terminal.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_url_ports_parse_and_bound() {
        let text = "  ➜  Local:   http://localhost:5173/\nServing at \
http://127.0.0.1:8000 and 0.0.0.0:99999";
        assert_eq!(parse_loopback_url_ports(text), vec![5173, 8000]);
        assert!(parse_loopback_url_ports("no urls here").is_empty());
        assert_eq!(parse_loopback_url_ports("LOCALHOST:3000 again"), vec![3000]);
    }
}
