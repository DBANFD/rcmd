//! Rust Command core.
//!
//! Everything in this crate is independent of the user interface, so the
//! terminal front end (and a possible GUI later) share the same logic.

mod drives;
mod entry;
pub mod location;
pub mod archive;
pub mod clipboard;
pub mod meta;
pub mod ops;
mod pane;
pub mod search;
#[cfg(windows)]
pub mod shares;
pub mod state;
pub mod ftp;
pub mod remote;
pub mod sftp;
pub mod vfs;
pub mod view;

pub use drives::drives;
pub use entry::{read_dir, sort_entries, Entry, Sort, SortKey};
pub use pane::{Nav, Pane, Request};
