//! Draws an app from its code: no compiler, no model, no network.
//!
//! The code is read into a tree ([`ast`]) and run just far enough to know what is on the
//! screen ([`run`]). What cannot be known is left out or shown as a box with its name.

mod app;
pub mod ast;
mod lex;
mod look;
pub mod program;
pub mod run;
pub mod rust;
mod seen;

pub use app::{App, NoApp, Unclear};
pub use seen::Piece;
