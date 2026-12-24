//! Builds the Android app of a project on the phone itself, as a test app with a name of its
//! own that stands beside the real one.
//!
//! [`Plan`] reads what the project needs. `guest/build.sh` does the work inside of Ubuntu, and
//! [`build`] runs it and tells how far it is.

mod plan;
mod run;

pub use plan::{heap_mb, Buildable, Plan};
pub use run::{build, Build, News, Place};

/// Where everything for building lies in Ubuntu.
pub const TOOLS: &str = "/opt/mesa-android";
