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
    pub owner: u32,
    pub read_only: bool,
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
            owner: status.f_owner,
            read_only: status.f_flags & libc::MNT_RDONLY as u32 != 0,
        }
    }
}
