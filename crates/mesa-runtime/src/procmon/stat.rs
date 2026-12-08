//! Parser for a single `/proc/<pid>/stat` line.
//!
//! `comm` may itself contain spaces and parentheses, so it is delimited by the
//! **first** `(` and the **last** `)` on the line (proc(5) field 2). Every
//! numeric field is then indexed relative to that closing delimiter.

/// One parsed `/proc/<pid>/stat` record (proc(5) fields 1–15).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcStat {
    pub pid: u32,
    pub comm: String,
    pub state: u8,
    pub ppid: u32,
    pub pgrp: i32,
    pub session: i32,
    pub utime: u64,
    pub stime: u64,
}

/// Parse a `stat` line, returning `None` for any malformed or truncated input.
pub fn parse_stat(line: &str) -> Option<ProcStat> {
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    if close <= open {
        return None;
    }

    let pid = line.get(..open)?.trim().parse::<u32>().ok()?;
    let comm = line.get(open + 1..close)?.to_owned();
    let tail = line.get(close + 1..)?;
    let fields: Vec<&str> = tail.split_ascii_whitespace().collect();
    if fields.len() <= 12 {
        return None;
    }

    let state = fields[0].as_bytes();
    if state.len() != 1 {
        return None;
    }

    Some(ProcStat {
        pid,
        comm,
        state: state[0],
        ppid: fields[1].parse().ok()?,
        pgrp: fields[2].parse().ok()?,
        session: fields[3].parse().ok()?,
        utime: fields[11].parse().ok()?,
        stime: fields[12].parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_stat, ProcStat};

    /// Canonical line carrying proc(5) fields 1–22. After `comm`, `utime` is
    /// field 14 (index 11) and `stime` is field 15 (index 12).
    fn line(comm: &str, state: &str) -> String {
        format!(
            "4242 ({comm}) {state} 1000 4242 4242 0 -1 4194560 1 2 3 4 123 456 7 8 9 10 11 12 13"
        )
    }

    #[test]
    fn parses_a_normal_line() {
        let parsed = parse_stat(&line("sh", "S")).expect("normal stat parses");
        assert_eq!(
            parsed,
            ProcStat {
                pid: 4242,
                comm: "sh".to_owned(),
                state: b'S',
                ppid: 1000,
                pgrp: 4242,
                session: 4242,
                utime: 123,
                stime: 456,
            }
        );
    }

    #[test]
    fn keeps_comm_with_spaces_and_parentheses() {
        let parsed = parse_stat(&line("my (weird) name", "S")).expect("spaced comm parses");
        assert_eq!(parsed.comm, "my (weird) name");

        let parsed = parse_stat(&line("a b) c", "R")).expect("parenthesised comm parses");
        assert_eq!(parsed.comm, "a b) c");
        assert_eq!(parsed.state, b'R');
    }

    #[test]
    fn parses_a_zombie_state() {
        let parsed = parse_stat(&line("sh", "Z")).expect("zombie stat parses");
        assert_eq!(parsed.state, b'Z');
    }

    #[test]
    fn parses_negative_pgrp_and_session() {
        let parsed = parse_stat("4242 (sh) S 1000 -1 -1 0 -1 4194560 1 2 3 4 5 6 7 8")
            .expect("negative ids parse");
        assert_eq!(parsed.pgrp, -1);
        assert_eq!(parsed.session, -1);
    }

    #[test]
    fn rejects_truncated_and_malformed_lines() {
        assert!(parse_stat("4242 (sh) S 1000 4242 4242 0 -1").is_none());
        assert!(parse_stat("4242 sh S 1000 4242 4242 0 -1 4194560 1 2 3 4 5 6 7 8").is_none());
        assert!(parse_stat("4242 (sh)").is_none());
        assert!(parse_stat("").is_none());
    }
}
