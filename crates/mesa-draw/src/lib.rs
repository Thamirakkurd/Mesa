//! Draws an app from its code: no compiler, no model, no network.
//!
//! The code is read into a tree ([`ast`]) and run just far enough to know what is on the
//! screen ([`run`]). What cannot be known is left out or shown as a box with its name.

mod android;
mod app;
pub mod ast;
mod examples;
pub mod kotlin;
mod lex;
mod look;
pub mod program;
pub mod run;
pub mod rust;
mod seen;

/// Code is run by going down into it, and parts of an interface are nested deeply. A thread that
/// draws needs this much.
pub const STACK_BYTES: usize = 64 * 1024 * 1024;

pub use android::facts::AndroidApp;
pub use app::{App, NoApp};
pub use seen::{Piece, Unclear};
