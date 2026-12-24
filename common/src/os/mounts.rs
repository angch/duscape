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
    let points: Vec<_> = table()
        .iter()
        .map(|mount| path(&mount.f_mntonname))
        .collect();
    if points.is_empty() {
        // `/` at least is always mounted.
        return Err(io::Error::other("the mount table cannot be read"));
    }
    Ok(points)
}

/// A macOS mount-table entry, read without opening the mounted path.
#[cfg(target_os = "macos")]
pub struct MacMount {
    pub on: PathBuf,
    pub from: PathBuf,
    pub kind: PathBuf,
    pub local: bool,
}

/// List mounted filesystems, including the source and kind needed by saved scans.
#[cfg(target_os = "macos")]
#[must_use]
pub fn mac_mounts() -> Vec<MacMount> {
    table()
        .iter()
        .map(|mount| MacMount {
            on: path(&mount.f_mntonname),
            from: path(&mount.f_mntfromname),
            kind: path(&mount.f_fstypename),
            local: mount.f_flags & libc::MNT_LOCAL as u32 != 0,
        })
        .collect()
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
    // SAFETY: a null buffer asks for the count alone.
    let count = unsafe { libc::getfsstat(::std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    // Room for a few mounted between the two calls; more than that are cut off.
    let capacity = usize::try_from(count).unwrap_or(0) + 16;
    let mut mounts: Vec<libc::statfs> = Vec::with_capacity(capacity);
    let bytes = capacity * ::std::mem::size_of::<libc::statfs>();
    // SAFETY: the buffer has room for the `bytes` passed, and the call writes no further.
    let filled = unsafe {
        libc::getfsstat(
            mounts.as_mut_ptr(),
            libc::c_int::try_from(bytes).unwrap_or(0),
            libc::MNT_NOWAIT,
        )
    };
    let filled = usize::try_from(filled).unwrap_or(0).min(capacity);
    // SAFETY: the call filled that many entries, and no more than there is room for.
    unsafe { mounts.set_len(filled) };
    mounts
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
