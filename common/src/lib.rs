//! What every duscape viewer shares, with no user interface: the disk-usage model
//! ([`FileTree`]), the squarified treemap and its selection ([`Board`]), the protocol a scanner
//! delivers ([`scan`]), deleting from disk ([`delete`]), reading a file for a preview
//! ([`preview`]), the native clipboard ([`clipboard`]), handing an entry to the desktop
//! ([`launch`]), formatting, and what every viewer says about duscape itself ([`about`]: the
//! version, the copyrights, the licences).
//!
//! The walkers are in `duscape-scan`, which depends on this crate. `docs/features.md` has the
//! whole map, and which viewer offers what.

// The feature makes the checker available; `duscape_shuttle` selects its runtime. Keep this
// intentional dependency visible to Cargo's dependency lint in ordinary all-feature builds.
#[cfg(feature = "shuttle")]
use shuttle as _;

#[cfg(all(duscape_shuttle, not(feature = "shuttle")))]
compile_error!("duscape_shuttle needs the shuttle Cargo feature; use make verify-threads");

pub mod about;
pub mod archive;
pub mod clipboard;
pub mod delete;
pub mod error;
pub mod format;
pub mod launch;
pub mod metafiles;
pub mod model;
pub mod nas;
pub mod os;
pub mod placement;
pub mod preview;
pub mod scan;
pub mod snapshots;
pub mod tiles;

pub use error::DuscapeError;
pub use format::{DisplayCount, DisplaySize, DisplaySizeRounded, truncate_end, truncate_middle};
pub use model::{File, FileOrFolder, FileToDelete, FileTree, Folder};
pub use scan::{
    Audience, Cache, DirEntries, DirSummary, EntryMeta, Issue, Issues, NamedEntry, Outline,
    ScanItem, ScanOptions, SharedBlocks,
};
pub use tiles::{Area, Board, FileMetadata, FileType, RectFloat, Tile, TreeMap, files_in_folder};
