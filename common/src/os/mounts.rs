//! Where filesystems are mounted, for a delete to keep off them and for the volumes offered.
//!
//! Read as bytes throughout: a mount point is a path, which need not be UTF-8, and a table read
//! as text would be lost whole to one such line.

use ::std::io;
use ::std::path::PathBuf;

/// Every mount point this process can see, as the kernel names it: canonical, and with a mount
/// hidden under a later one still in it. An error where the platform has no such table or it
/// cannot be read (no `/proc` in a chroot).
#[cfg(target_os = "linux")]
pub fn points() -> io::Result<Vec<PathBuf>> {
    ::std::fs::read("/proc/self/mountinfo").map(|table| parse_points(&table))
}

#[cfg(target_os = "macos")]
pub fn points() -> io::Result<Vec<PathBuf>> {
    selected_points(false)
}

/// Local mount paths from a nonblocking kernel snapshot, for saved-scan identities. Remote
/// mounts are not entered by the walker; asking them for metadata can wait on an offline server.
#[cfg(target_os = "macos")]
pub fn local_points() -> io::Result<Vec<PathBuf>> {
    selected_points(true)
}

#[cfg(target_os = "macos")]
fn selected_points(local_only: bool) -> io::Result<Vec<PathBuf>> {
    let mounts = table();
    if mounts.is_empty() {
        return Err(io::Error::other("the mount table cannot be read"));
    }
    Ok(mounts
        .iter()
        .filter(|mount| !local_only || mount.f_flags & libc::MNT_LOCAL as u32 != 0)
        .map(|mount| path(&mount.f_mntonname))
        .collect())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn points() -> io::Result<Vec<PathBuf>> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// The mount points in a `mountinfo` table: each line's fifth field.
#[cfg(any(target_os = "linux", test))]
fn parse_points(table: &[u8]) -> Vec<PathBuf> {
    table
        .split(|&byte| byte == b'\n')
        .filter_map(|line| line.split(|&byte| byte == b' ').nth(4))
        .map(|field| PathBuf::from(unescape(field)))
        .collect()
}

/// `\040` and friends, as the kernel writes a space, a tab, a newline or a backslash in a
/// mount table's fields.
#[cfg(any(target_os = "linux", test))]
#[must_use]
pub fn unescape(field: &[u8]) -> ::std::ffi::OsString {
    use ::std::os::unix::ffi::OsStringExt;
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte == b'\\'
            && let [
                a @ b'0'..=b'3',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                after @ ..,
            ] = rest
        {
            out.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            rest = after;
        } else {
            out.push(byte);
        }
    }
    ::std::ffi::OsString::from_vec(out)
}

/// What is mounted, by `getfsstat` into memory of our own. `getmntinfo`, which this was until
/// 2026-12-23, hands out one array for the whole process and frees it on the next call: a
/// delete's thread asking while the window lists its volumes would pull it from under it.
#[cfg(target_os = "macos")]
pub(super) fn table() -> Vec<libc::statfs> {
    for _ in 0..3 {
        // SAFETY: a null buffer asks for the count alone.
        let count = unsafe { libc::getfsstat(::std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        let Ok(count) = usize::try_from(count) else {
            return Vec::new();
        };
        // Leave room for mounts added between the two calls. A completely full result may be
        // truncated, so retry it: delete preflight and saved-cache identities need every mount.
        let capacity = count + 16;
        let Some(bytes) = capacity
            .checked_mul(::std::mem::size_of::<libc::statfs>())
            .and_then(|bytes| libc::c_int::try_from(bytes).ok())
        else {
            return Vec::new();
        };
        let mut mounts: Vec<libc::statfs> = Vec::with_capacity(capacity);
        // SAFETY: the allocation has room for the byte count passed to getfsstat.
        let filled = unsafe { libc::getfsstat(mounts.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        let Ok(filled) = usize::try_from(filled) else {
            return Vec::new();
        };
        if filled >= capacity {
            continue;
        }
        // SAFETY: the call initialized this many entries, fewer than the allocation holds.
        unsafe { mounts.set_len(filled) };
        return mounts;
    }
    Vec::new()
}

/// A name the kernel filled in, as the path it is.
#[cfg(target_os = "macos")]
pub(super) fn path(name: &[libc::c_char]) -> PathBuf {
    use ::std::os::unix::ffi::OsStrExt;
    // SAFETY: the kernel NUL-terminates the names it fills in.
    let name = unsafe { ::std::ffi::CStr::from_ptr(name.as_ptr()) };
    PathBuf::from(::std::ffi::OsStr::from_bytes(name.to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::std::os::unix::ffi::OsStrExt;

    #[test]
    fn mount_points_are_read_as_bytes_with_their_escapes_undone() {
        let table = b"\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
40 22 0:35 / /mnt/my\\040disk rw - tmpfs tmpfs rw
41 22 0:36 /a /mnt/caf\xe9\\134x rw master:1 - ext4 /dev/sdb1 rw
";
        let points = parse_points(table);
        assert_eq!(points.len(), 3);
        assert_eq!(points[0], PathBuf::from("/"));
        assert_eq!(points[1], PathBuf::from("/mnt/my disk"));
        assert_eq!(points[2].as_os_str().as_bytes(), b"/mnt/caf\xe9\\x");
        assert_eq!(unescape(b"a\\04"), "a\\04", "not an escape");
    }

    /// The system's own table, where there is one: the root is in it.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_root_is_a_mount_point() {
        let points = points().expect("the mount table");
        assert!(points.contains(&PathBuf::from("/")), "{points:?}");
    }
}
