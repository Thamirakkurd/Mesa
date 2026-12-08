//! Descendant-tree summaries over a snapshot of `/proc/<pid>/stat` records.

use std::collections::{HashMap, HashSet, VecDeque};

use super::stat::ProcStat;

/// Aggregates for the daemon root and all of its descendants.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TreeSummary {
    pub descendants: u32,
    pub tracers: u32,
    pub tracees: u32,
    pub zombies: u32,
    pub cpu_ticks: u64,
}

/// Breadth-first list of descendant PIDs, excluding `root` itself.
pub fn descendants_of(stats: &[ProcStat], root: u32) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for stat in stats {
        children.entry(stat.ppid).or_default().push(stat.pid);
    }

    let mut seen: HashSet<u32> = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    let mut out = Vec::new();
    while let Some(pid) = queue.pop_front() {
        let Some(kids) = children.get(&pid) else {
            continue;
        };
        for &kid in kids {
            if kid == root || !seen.insert(kid) {
                continue;
            }
            out.push(kid);
            queue.push_back(kid);
        }
    }
    out
}

/// PIDs sharing the given session id.
pub fn session_members(stats: &[ProcStat], sid: i32) -> Vec<u32> {
    stats
        .iter()
        .filter(|s| s.session == sid)
        .map(|s| s.pid)
        .collect()
}

/// PRoot's tracer executable names; every other descendant is a tracee.
pub fn is_tracer(comm: &str) -> bool {
    comm.starts_with("libproot") || comm == "proot"
}

/// Count descendants, tracer/tracee split, zombies and combined CPU ticks.
pub fn summarize(stats: &[ProcStat], root: u32) -> TreeSummary {
    let descendants = descendants_of(stats, root);
    let included: HashSet<u32> = descendants.iter().copied().collect();
    let mut out = TreeSummary {
        descendants: descendants.len() as u32,
        ..TreeSummary::default()
    };

    for stat in stats {
        if stat.pid != root && !included.contains(&stat.pid) {
            continue;
        }
        out.cpu_ticks = out
            .cpu_ticks
            .saturating_add(stat.utime.saturating_add(stat.stime));
        if stat.pid == root {
            continue;
        }
        if is_tracer(&stat.comm) {
            out.tracers += 1;
        } else {
            out.tracees += 1;
        }
        if stat.state == b'Z' {
            out.zombies += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{descendants_of, is_tracer, session_members, summarize, ProcStat, TreeSummary};

    fn stat(pid: u32, ppid: u32, sid: i32, state: u8, comm: &str) -> ProcStat {
        ProcStat {
            pid,
            ppid,
            session: sid,
            state,
            comm: comm.to_owned(),
            utime: u64::from(pid),
            stime: 1,
            ..ProcStat::default()
        }
    }

    fn tree() -> Vec<ProcStat> {
        vec![
            stat(1, 0, 10, b'S', "mesa"),
            stat(2, 1, 10, b'S', "libproot.so"),
            stat(3, 2, 10, b'S', "sh"),
            stat(9, 0, 20, b'S', "unrelated"),
            stat(10, 9, 20, b'S', "unrelated-child"),
        ]
    }

    #[test]
    fn walks_three_levels_and_excludes_unrelated_processes() {
        let stats = tree();
        assert_eq!(descendants_of(&stats, 1), vec![2, 3]);
        let sum = summarize(&stats, 1);
        assert_eq!(sum.descendants, 2);
        // root (1+1) + tracer (2+1) + tracee (3+1) = 9.
        assert_eq!(sum.cpu_ticks, 9);
        assert_eq!(sum.tracers, 1);
        assert_eq!(sum.tracees, 1);
        assert_eq!(sum.zombies, 0);
    }

    #[test]
    fn counts_zombie_descendants() {
        let mut stats = tree();
        stats[2].state = b'Z';
        let sum = summarize(&stats, 1);
        assert_eq!(sum.zombies, 1);
        assert_eq!(sum.tracees, 1);
    }

    #[test]
    fn splits_proot_tracers_from_guest_tracees() {
        assert!(is_tracer("libproot.so"));
        assert!(is_tracer("libproot_loader.so"));
        assert!(is_tracer("proot"));
        assert!(!is_tracer("prootish"));
        assert!(!is_tracer("sh"));
    }

    #[test]
    fn filters_descendants_by_session() {
        let stats = tree();
        assert_eq!(session_members(&stats, 10), vec![1, 2, 3]);
        assert_eq!(session_members(&stats, 20), vec![9, 10]);
        assert_eq!(session_members(&stats, 99), Vec::<u32>::new());
        assert_eq!(TreeSummary::default().descendants, 0);
    }
}
