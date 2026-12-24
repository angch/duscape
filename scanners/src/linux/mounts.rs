//! The mount table, for recognising a bind mount: a mount root whose directory the walk reaches by
//! another path as well.
//!
//! `st_dev` cannot say so. A bind mount of a folder has the same device as the folder, so to the
//! walk it looks like any other subdirectory and everything under it is counted a second time —
//! and `-x` does not help, since it never sees a boundary. `du` gets away with it by remembering
//! every directory's inode; a mount root is rare enough to afford the question properly instead.

use ::std::collections::HashMap;
use ::std::path::{Path, PathBuf};

use libduscape::os::mounts::unescape;

/// One line of `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub id: u64,
    /// `st_dev` of what is mounted.
    pub device: u64,
    /// Which directory of that filesystem is shown: `/` for a whole filesystem, the source
    /// folder for a bind mount of one.
    pub root: PathBuf,
    /// Where it is shown.
    pub point: PathBuf,
    /// The filesystem type: `ext4`, `fuse.sshfs`.
    pub fstype: String,
    /// The superblock's options: `rw,compress=zstd:3,…`.
    pub options: String,
}

impl Mount {
    /// For FUSE, the subtype: `sshfs` for `fuse.sshfs`.
    pub fn fuse_subtype(&self) -> Option<&str> {
        self.fstype
            .strip_prefix("fuse.")
            .or_else(|| self.fstype.strip_prefix("fuseblk."))
    }
}

pub fn read() -> Option<Vec<Mount>> {
    ::std::fs::read("/proc/self/mountinfo")
        .ok()
        .map(|table| parse(&table))
}

/// Parse a `mountinfo` table, in its order, which is the order things were mounted. As bytes: a
/// mount point need not be UTF-8, and read as text one such line lost the whole table, and with
/// it every duplicate and network mount the walk was to know.
pub fn parse(table: &[u8]) -> Vec<Mount> {
    let number = |field: &[u8]| ::std::str::from_utf8(field).ok()?.parse::<u64>().ok();
    let text =
        |field: Option<&[u8]>| String::from_utf8_lossy(field.unwrap_or_default()).into_owned();
    table
        .split(|&byte| byte == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|&byte| byte == b' ');
            let id = number(fields.next()?)?;
            let _parent = fields.next()?;
            let mut device = fields.next()?.split(|&byte| byte == b':');
            let major = u32::try_from(number(device.next()?)?).ok()?;
            let minor = u32::try_from(number(device.next()?)?).ok()?;
            let root = PathBuf::from(unescape(fields.next()?));
            let point = PathBuf::from(unescape(fields.next()?));
            // Optional fields end at a lone `-`: then the type, the source, the options.
            let mut after = fields.skip_while(|field| *field != b"-").skip(1);
            let fstype = text(after.next());
            let _source = after.next();
            let options = text(after.next());
            Some(Mount {
                id,
                device: ::rustix::fs::makedev(major, minor),
                root,
                point,
                fstype,
                options,
            })
        })
        .collect()
}

/// Every mount point in `table` and the id of the mount that shows there: the last one
/// mounted at it, as the table lists them in the order they were mounted.
pub fn points(table: &[Mount]) -> HashMap<PathBuf, u64> {
    table
        .iter()
        .map(|mount| (mount.point.clone(), mount.id))
        .collect()
}

/// Whether mount `id`, reached at `at`, shows a directory the walk of `scan_root` reaches by
/// another path: through an *earlier* mount of the same filesystem whose view contains it.
/// The earlier one is kept, so of a folder and its bind mount it is the bind mount that is
/// left out, and of two mounts of one filesystem the second.
///
/// `same_directory(path)` is asked of each candidate path, and must say whether it is the very
/// directory at `at` — which also rules out a source hidden under another mount since.
pub fn reached_elsewhere(
    table: &[Mount],
    id: u64,
    at: &Path,
    scan_root: &Path,
    same_directory: impl Fn(&Path) -> bool,
) -> bool {
    let Some(position) = table.iter().position(|mount| mount.id == id) else {
        return false;
    };
    let this = &table[position];
    table[..position].iter().any(|earlier| {
        if earlier.device != this.device {
            return false;
        }
        let Ok(within) = this.root.strip_prefix(&earlier.root) else {
            return false;
        };
        let there = if within.as_os_str().is_empty() {
            earlier.point.clone()
        } else {
            earlier.point.join(within)
        };
        there.starts_with(scan_root)
            && there != at
            && !there.starts_with(at)
            && same_directory(&there)
    })
}

/// The other way round from [`reached_elsewhere`]: the folders of what mount `id`, entered at
/// `at`, shows that an *earlier* mount inside the scan shows already, each with where that one
/// is. A btrfs subvolume mounted at `/home` and the whole filesystem at `/mnt/pool` after it:
/// `/mnt/pool/@home` is `/home` again, though neither mount is all of the other, and only the
/// folder itself, met on the way down, can be left out. Empty for nearly every mount.
pub fn shown_already(
    table: &[Mount],
    id: u64,
    at: &Path,
    scan_root: &Path,
) -> HashMap<PathBuf, PathBuf> {
    let Some(position) = table.iter().position(|mount| mount.id == id) else {
        return HashMap::new();
    };
    let this = &table[position];
    table[..position]
        .iter()
        .filter(|earlier| {
            earlier.device == this.device
                && earlier.point.starts_with(scan_root)
                && !earlier.point.starts_with(at)
        })
        .filter_map(|earlier| {
            let within = earlier.root.strip_prefix(&this.root).ok()?;
            (!within.as_os_str().is_empty()).then(|| (at.join(within), earlier.point.clone()))
        })
        .collect()
}

/// The mount `path` is on, by the table: the last one mounted at its nearest mount point.
pub fn holding<'a>(table: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    table
        .iter()
        .filter(|mount| path.starts_with(&mount.point))
        .max_by_key(|mount| mount.point.as_os_str().len())
}

/// Whether a directory is a mount root, and the id of the mount shown there: `statx`'s own
/// answer from Linux 5.8, else the mount table's (`mounted_at`), since before 5.8 the kernel has
/// neither `STATX_ATTR_MOUNT_ROOT` nor `stx_mnt_id`, and a bind mount of a folder inside the scan
/// would be walked twice.
pub(crate) fn mount_of(
    stat: &::rustix::fs::Statx,
    mounted_at: impl FnOnce() -> Option<u64>,
) -> (bool, u64) {
    let root = ::rustix::fs::StatxAttributes::MOUNT_ROOT;
    if stat.stx_attributes_mask.contains(root) {
        (stat.stx_attributes.contains(root), stat.stx_mnt_id)
    } else {
        mounted_at().map_or((false, 0), |id| (true, id))
    }
}
