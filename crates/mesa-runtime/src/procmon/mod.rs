//! Host-testable `/proc` parsing, tree summary, scanning and CPU metering.
//!
//! Everything in this module is either pure or reads `/proc` through the
//! standard library. No Tokio, JNI, SQLite or PRoot dependency leaks in here.

pub mod cpu;
pub mod scanner;
pub mod stat;
pub mod sys;
pub mod tree;

pub use cpu::CpuMeter;
pub use scanner::ProcScanner;
pub use stat::{parse_stat, ProcStat};
pub use sys::{clk_tck, daemon_pid, host_page_size, online_cpus};
pub use tree::{descendants_of, is_tracer, session_members, summarize, TreeSummary};
