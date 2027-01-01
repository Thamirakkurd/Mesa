//! Files explorer (Section 8).
//!
//! Directory walks, reads and writes run host-side against
//! `<data_dir>/workspace/<project>` with `std::fs` (never vroot); only the
//! git-status badges come from the guest git runner, resolved by the session
//! actor once per listing.

pub mod assets;
pub mod ignore;
pub(crate) mod outputs;
pub mod pack;
pub mod ports;
pub mod tree;
pub mod work;

pub use ports::parse_loopback_url_ports;
pub use tree::{clean_rel, list_dir, parse_porcelain, read_file, safe_join, write_file};
