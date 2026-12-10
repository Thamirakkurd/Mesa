//! Files explorer + local preview support (Section 8).
//!
//! Directory walks, reads and writes run host-side against
//! `<data_dir>/workspace/<project>` with `std::fs` (never PRoot); only the
//! git-status badges come from the guest git runner, resolved by the session
//! actor once per listing. Listening ports are read from the host
//! `/proc/net/tcp{,6}` (PRoot shares the host network namespace), and the
//! preview WebView may load cleartext solely for `localhost`/`127.0.0.1`
//! (the one scoped `network_security_config` exception, documented in
//! Section 12).

pub mod ignore;
pub mod ports;
pub mod tree;

pub use ports::{list_local_ports, parse_proc_net_tcp};
pub use tree::{clean_rel, list_dir, parse_porcelain, read_file, safe_join, write_file};
