//! The words of a chat as blocks that can be shown while they still arrive.

mod blocks;
mod links;

pub use self::blocks::{Block, StreamingDoc, TailView};
pub use self::links::asset_html;
