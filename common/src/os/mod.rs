#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{
    is_network, is_user_admin, link_count, set_sparse, size_on_disk_fast, volume_free, volume_id,
    volume_sample, volume_used,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::{
    FileIdentity, enable_backup_privilege, file_identity, is_network, is_user_admin, link_count,
    set_sparse, size_on_disk_fast, volume_free, volume_id, volume_sample, volume_used,
};
#[cfg(windows)]
pub(crate) use self::windows::{
    free_and_total, open_file_id, scan_file_id, until_nul, volume_root, wide,
};

#[cfg(target_os = "macos")]
mod purgeable;
#[cfg(target_os = "macos")]
pub use purgeable::volume_purgeable;

/// Elsewhere nothing says what a volume could free.
#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn volume_purgeable(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests;

#[cfg(target_os = "linux")]
pub mod fiemap;
#[cfg(unix)]
pub mod mounts;

mod volumes;
pub use volumes::{Volume, volumes};

use ::std::path::{Component, Path, PathBuf};

/// The scan root as every scan and tree name it: canonical (or as given, when it cannot be
/// resolved), and a share's root with the separator after its prefix ([`scan_root`]).
#[must_use]
pub fn canonical_root(path: &Path) -> PathBuf {
    scan_root(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
}

/// `path` with a separator after its prefix, where it is a prefix alone.
///
/// On Windows, `canonicalize` gives the root of a network share (`T:` mapped to
/// `\\server\share`) as `\\?\UNC\server\share`, a prefix and nothing after it — unlike a
/// drive's, `\\?\C:\`. A path below it, `\\?\UNC\server\share\sub`, has a root component
/// after the prefix, so stripped of that root it is `\sub`, and `\` was a folder of the
/// tree holding everything while every real folder in it was empty. With the separator the
/// share's root is a path like a drive's, and what is under it strips to `sub`.
#[must_use]
pub fn scan_root(path: PathBuf) -> PathBuf {
    let mut components = path.components();
    if matches!(components.next(), Some(Component::Prefix(_))) && components.next().is_none() {
        let mut with_root = path.into_os_string();
        with_root.push(::std::path::MAIN_SEPARATOR_STR);
        return PathBuf::from(with_root);
    }
    path
}

/// Open a regular file for background inspection without waiting for a FIFO writer.
pub(crate) fn open_regular(path: &Path) -> ::std::io::Result<::std::fs::File> {
    open_checked(path, true)
}

/// Archive links stay files in the tree. Member lookup and rescans likewise
/// recognize only real files as archive boundaries. Ordinary previews follow links.
pub(crate) fn open_archive(path: &Path) -> ::std::io::Result<::std::fs::File> {
    open_checked(path, false)
}

fn open_checked(path: &Path, follow_links: bool) -> ::std::io::Result<::std::fs::File> {
    // Reject known special files before opening them, then check the opened object in case
    // the path changed. On Unix a FIFO substituted in between cannot block the open.
    let check = |metadata: &::std::fs::Metadata| {
        #[cfg(target_os = "macos")]
        {
            use ::std::os::macos::fs::MetadataExt;
            if metadata.st_flags() & crate::preview::SF_DATALESS != 0 {
                return Err(::std::io::Error::other("in iCloud, not downloaded"));
            }
        }
        if metadata.is_file() {
            Ok(())
        } else {
            Err(::std::io::Error::new(
                ::std::io::ErrorKind::InvalidInput,
                "not a regular file",
            ))
        }
    };
    let metadata = if follow_links {
        ::std::fs::metadata(path)?
    } else {
        ::std::fs::symlink_metadata(path)?
    };
    check(&metadata)?;
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags};
        let mut flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        if !follow_links {
            flags |= OFlags::NOFOLLOW;
        }
        ::std::fs::File::from(rustix::fs::open(path, flags, Mode::empty())?)
    };
    #[cfg(windows)]
    let file = {
        use ::std::os::windows::fs::OpenOptionsExt;
        use ::windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let mut options = ::std::fs::OpenOptions::new();
        if !follow_links {
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        options.read(true).open(path)?
    };
    #[cfg(not(any(unix, windows)))]
    let file = ::std::fs::File::open(path)?;
    check(&file.metadata()?)?;
    Ok(file)
}
