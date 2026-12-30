//! Linux programs that the user installs one by one: Blender, GIMP, LibreOffice and thousands more.
//!
//! They live in a Linux of their own beside Ubuntu, Debian's newest ("sid"). It always has the
//! newest programs, and one that breaks can never harm Ubuntu, where the CLIs and the projects
//! are worked on. In Ubuntu each of them has a door: a small command with the same name, which
//! asks Mesa to run the program over there. Behind the door of a program that is not installed
//! yet stands the question to the user whether to install it.

mod catalog;
mod chip;
mod debian;
mod doors;
mod runner;
mod work;

pub use catalog::{by_command, by_id, known, program_id, Entry};
pub use chip::of as chip_of;
pub use debian::{
    ensure_debian, folder, installed, is_there, newest, packages, Kept, VersionCheck,
};
pub use doors::{furnish, guide, write as write_doors};
pub use runner::{serve, ProgramNeed, ProgramsPort};
pub use work::{run as run_work, News, Work};

#[cfg(test)]
mod tests;
