//! cimx: Immich tags as a folder tree.
//!
//! A declaration names the folders at the root and, for each, the kind of tag of every level below it. The layout
//! engine turns the pictures' tags and the albums into that tree; the mount shows it, and the `cimx` command checks
//! the declaration, creates its tags and hunts the pictures and albums whose tags keep them out of the tree.

pub mod case;
pub mod classify;
pub mod declaration;
pub mod describe;
pub mod drive;
pub mod filenames;
pub mod gallery;
pub mod keep;
pub mod layout;
pub mod logging;
pub mod meter;
pub mod rename;
pub mod retire;
pub mod stack;
pub mod status;
pub mod themes;
