//! macOS: the mount a path or an open file is on, as `statfs` gives it. (Whether one is on
//! another machine is `libduscape::os::is_network`'s to say.)

use ::std::ffi::{CString, OsString};
use ::std::mem::MaybeUninit;
use ::std::os::fd::RawFd;
use ::std::os::unix::ffi::{OsStrExt, OsStringExt};
use ::std::path::{Path, PathBuf};

pub(crate) struct Mount {
    /// What is mounted: `/dev/disk3s5`, a snapshot's `<name>@/dev/disk3s5`.
    pub from: OsString,
    /// Where.
    pub on: PathBuf,
    /// The filesystem: `apfs`, `msdos`.
    pub kind: OsString,
}

impl Mount {
    /// The mount `path` is on, or `None` where it cannot be asked.
    pub fn at(path: &Path) -> Option<Self> {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut status = MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: `path` is NUL-terminated and `status` is a writable `statfs` allocation.
        if unsafe { libc::statfs(path.as_ptr(), status.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: `statfs` returning zero means it initialized the structure.
        Some(Self::from_status(&unsafe { status.assume_init() }))
    }

    /// The mount the open `file` is on.
    pub fn of(file: RawFd) -> Option<Self> {
        let mut status = MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: `status` is a writable `statfs` allocation; a bad descriptor is refused.
        if unsafe { libc::fstatfs(file, status.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: `fstatfs` returning zero means it initialized the structure.
        Some(Self::from_status(&unsafe { status.assume_init() }))
    }

    fn from_status(status: &libc::statfs) -> Self {
        let text = |chars: &[libc::c_char]| {
            OsString::from_vec(
                chars
                    .iter()
                    .take_while(|character| **character != 0)
                    .map(|character| *character as u8)
                    .collect(),
            )
        };
        Self {
            from: text(&status.f_mntfromname),
            on: PathBuf::from(text(&status.f_mntonname)),
            kind: text(&status.f_fstypename),
        }
    }
}

/// The identity of the volume holding `path`, not a directory's inode on it.
fn volume_uuid(path: &Path) -> Option<[u8; 16]> {
    #[repr(C)]
    struct Reply {
        length: u32,
        uuid: [u8; 16],
    }
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut reply = Reply {
        length: 0,
        uuid: [0; 16],
    };
    // SAFETY: the path is NUL-terminated, request is initialized, and reply has the passed size.
    let status = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut request).cast(),
            (&raw mut reply).cast(),
            std::mem::size_of::<Reply>(),
            0,
        )
    };
    (status == 0 && reply.length as usize == std::mem::size_of::<Reply>() && reply.uuid != [0; 16])
        .then_some(reply.uuid)
}

/// Root and nested mounts, in stable path order. The root's FSEvents log says nothing about
/// a different volume mounted below it, whose root inode is often 2 on *every* disk. A saved
/// stream must be refused before it displays that disk's predecessor's descendants.
pub(crate) fn cache_volumes(root: &Path) -> Option<Vec<crate::cache::MountedVolume>> {
    use std::os::unix::fs::MetadataExt;
    let real = crate::disk_image::real_path(root)?;
    let mut points = libduscape::os::mounts::local_points().ok()?;
    // The data volume is also reachable through firmlinks. Compare both spellings without
    // asking unrelated mounts for attributes: one of them may be an offline network share.
    let visible = |path: &Path| {
        path.strip_prefix("/System/Volumes/Data")
            .map_or_else(|_| path.to_path_buf(), |below| Path::new("/").join(below))
    };
    let visible_root = visible(root);
    points.retain(|point| {
        point.starts_with(root)
            || point.starts_with(&real)
            || visible(point).starts_with(&visible_root)
    });
    points.push(root.to_path_buf());
    points.sort();
    points.dedup();
    points
        .into_iter()
        .map(|point| {
            let mounted = Mount::at(&point)?;
            // Pseudo filesystems have no persistent volume identity and hold no disk files.
            // Network mounts are left empty by this walk too. Every local disk must identify
            // itself, or this scan is not cached; guessing here could reuse another disk's tree.
            let virtual_mount = mounted.kind == "devfs" || mounted.kind == "autofs";
            let device = if virtual_mount {
                0
            } else {
                std::fs::metadata(&point).ok()?.dev()
            };
            let uuid = if virtual_mount {
                [0; 16]
            } else {
                volume_uuid(&point)?
            };
            Some(crate::cache::MountedVolume {
                point,
                device,
                uuid,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
