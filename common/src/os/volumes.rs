//! The volumes a scan could start from: what is mounted, how big, and how full — for a
//! window opened with no folder to offer, in place of a folder dialog.
//!
//! Linux reads `/proc/self/mounts` and keeps the block-backed and the well-known network
//! filesystems, one line a source (a bind mount or a btrfs subvolume of a volume already
//! listed is left out); macOS asks `getfsstat` for the local mounts; Windows walks the drive
//! letters, and an elevated one the drives the user mapped by their shares. Each is sized with
//! the platform's free-space call, as `df` would be.

use ::std::path::{Path, PathBuf};

/// One mounted volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// Where it is mounted: `/`, `/home`, `C:\`.
    pub path: PathBuf,
    /// What it is: the device on Unix (`/dev/nvme0n1p2`, `//server/share`), the label on
    /// Windows (`Local Disk`) or a mapped drive's share (`\\server\share`), possibly empty.
    pub label: String,
    /// The filesystem: `ext4`, `apfs`, `NTFS` — or, for a network drive on Windows, how it is
    /// reached (`cifs`, `nfs`, `webdav`), by the network provider that serves it.
    pub filesystem: String,
    /// Bytes in all, and in use.
    pub total: u64,
    pub used: u64,
}

/// The volumes worth offering, sorted by mount point; empty where nothing can be read.
#[must_use]
pub fn volumes() -> Vec<Volume> {
    let mut found = imp::volumes();
    found.retain(offered);
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Whether a volume is worth offering: one with a size, or one on a server that has not said its
/// size in time — an elevated window's mapped drive, by its share (`with_mapped`), or a network
/// mount on Linux.
fn offered(volume: &Volume) -> bool {
    volume.total > 0
        || NETWORK.contains(&volume.filesystem.as_str())
        || volume.path.to_string_lossy().starts_with(r"\\")
}

/// Network filesystems worth listing on Linux though they are not block-backed; the scan itself
/// refuses to cross onto them, but named as the root they are scanned.
const NETWORK: [&str; 8] = [
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "fuse.sshfs",
    "fuse.rclone",
    "9p",
    "virtiofs",
];

/// How long the chooser waits for servers to say their sizes: the window's thread lists the
/// volumes, and a server that is away takes an SMB connect's timeout to say so — tens of
/// seconds — or, for a hard NFS mount on Linux, for ever. Past it a share is listed unsized.
#[cfg(any(target_os = "linux", windows))]
const SHARE_WAIT: ::std::time::Duration = ::std::time::Duration::from_millis(400);

/// `ask` of each of `paths`, each on a thread of its own, and what they answer within `wait`,
/// for them all together: several servers away cost one wait. A thread still waiting then is
/// left to finish, or not, on its own.
#[cfg(any(target_os = "linux", windows, test))]
fn within<T: Send + 'static>(
    wait: ::std::time::Duration,
    paths: Vec<PathBuf>,
    ask: fn(&Path) -> Option<T>,
) -> Vec<Option<T>> {
    let asked: Vec<_> = paths
        .into_iter()
        .map(|path| {
            let (sender, answer) = ::std::sync::mpsc::channel();
            // Should the thread not start, the sender goes with it and the answer is none.
            let _ = ::std::thread::Builder::new()
                .name("share_size".to_string())
                .spawn(move || {
                    let _ = sender.send(ask(&path));
                });
            answer
        })
        .collect();
    let deadline = ::std::time::Instant::now() + wait;
    asked
        .into_iter()
        .map(|answer| {
            let left = deadline.saturating_duration_since(::std::time::Instant::now());
            answer.recv_timeout(left).ok().flatten()
        })
        .collect()
}

#[cfg(target_os = "linux")]
mod imp {
    use ::std::collections::HashSet;
    use ::std::path::{Path, PathBuf};

    use super::{NETWORK, SHARE_WAIT, Volume, within};
    use crate::os::mounts::unescape;

    /// Block-backed mounts that are no disk of the user's: snaps, live images.
    const SKIPPED: [&str; 3] = ["squashfs", "iso9660", "udf"];

    /// One line of `/proc/self/mounts`: source, mount point, filesystem. Read as bytes: read
    /// as text, one mount point that is not UTF-8 left the list empty.
    pub(super) fn parse(table: &[u8]) -> Vec<(String, PathBuf, String)> {
        table
            .split(|&byte| byte == b'\n')
            .filter_map(|line| {
                let mut fields = line.split(|&byte| byte == b' ').map(unescape);
                let source = fields.next()?.to_string_lossy().into_owned();
                let target = PathBuf::from(fields.next()?);
                let kind = fields.next()?.to_string_lossy().into_owned();
                Some((source, target, kind))
            })
            .collect()
    }

    /// Whether a mount is one to offer: a device, or a network filesystem.
    pub(super) fn wanted(source: &str, kind: &str) -> bool {
        (source.starts_with("/dev/") && !SKIPPED.contains(&kind))
            || kind == "zfs"
            || NETWORK.contains(&kind)
    }

    /// The mounts to list from a mount table: the first of each source, which is the shortest
    /// path for a bind mount or a subvolume mounted again below it.
    pub(super) fn choose(mounts: Vec<(String, PathBuf, String)>) -> Vec<(String, PathBuf, String)> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut sorted = mounts;
        sorted.sort_by_key(|(_, path, _)| path.as_os_str().len());
        sorted
            .into_iter()
            .filter(|(source, _, kind)| wanted(source, kind) && seen.insert(source.clone()))
            .collect()
    }

    /// Free bytes and bytes in all, as `df` counts them.
    fn free_and_total(path: &Path) -> Option<(u64, u64)> {
        let fs = ::rustix::fs::statvfs(path).ok()?;
        let bytes = |blocks: u64| blocks.saturating_mul(fs.f_frsize);
        Some((bytes(fs.f_bfree), bytes(fs.f_blocks)))
    }

    pub fn volumes() -> Vec<Volume> {
        let Ok(table) = ::std::fs::read("/proc/self/mounts") else {
            return Vec::new();
        };
        // A local filesystem answers from memory; a server is asked aside, since `statvfs` on
        // a hard NFS mount whose server is gone does not return.
        let (remote, local): (Vec<_>, Vec<_>) = choose(parse(&table))
            .into_iter()
            .partition(|(_, _, kind)| NETWORK.contains(&kind.as_str()));
        let paths = remote.iter().map(|(_, path, _)| path.clone()).collect();
        let sizes = within(SHARE_WAIT, paths, free_and_total);
        let local = local.into_iter().map(|mount| {
            let size = free_and_total(&mount.1);
            (mount, size)
        });
        local
            .chain(remote.into_iter().zip(sizes))
            .map(|((label, path, filesystem), size)| {
                let (free, total) = size.unwrap_or((0, 0));
                Volume {
                    path,
                    label,
                    filesystem,
                    total,
                    used: total.saturating_sub(free),
                }
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::{choose, parse, wanted};
        use ::std::path::Path;

        #[test]
        fn the_mount_table_is_read_and_sifted() {
            let table = b"\
sysfs /sys sysfs rw,nosuid 0 0
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
/dev/nvme0n1p1 /boot/efi vfat rw 0 0
/dev/loop3 /snap/core22/1234 squashfs ro 0 0
tmpfs /run tmpfs rw 0 0
/dev/nvme0n1p2 /home/me/bind ext4 rw,relatime 0 0
/dev/sdb1 /mnt/my\\040disk ntfs3 rw 0 0
nas:/export /mnt/nas nfs4 rw 0 0
pool/data /data zfs rw 0 0
";
            let mounts = parse(table);
            assert_eq!(mounts.len(), 9);
            let odd = parse(b"/dev/sdc1 /mnt/caf\xe9 ext4 rw 0 0\n/dev/sdd1 /mnt/b ext4 rw 0 0\n");
            assert_eq!(odd.len(), 2, "a path that is not UTF-8 hides no other");
            assert_eq!(mounts[6].1, Path::new("/mnt/my disk"), "\\040 is a space");
            assert!(wanted("/dev/sda1", "ext4") && !wanted("tmpfs", "tmpfs"));
            assert!(!wanted("/dev/loop3", "squashfs"), "a snap is not a disk");
            let chosen = choose(mounts);
            let paths: Vec<&Path> = chosen.iter().map(|(_, path, _)| path.as_path()).collect();
            assert_eq!(
                paths,
                [
                    Path::new("/"),
                    Path::new("/data"),
                    Path::new("/mnt/nas"),
                    Path::new("/boot/efi"),
                    Path::new("/mnt/my disk"),
                ],
                "each source once, at its shortest path; pseudo filesystems and snaps left out"
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use ::std::path::Path;

    use super::Volume;
    use crate::os::mounts;

    fn text(name: &[libc::c_char]) -> String {
        mounts::path(name).to_string_lossy().into_owned()
    }

    /// Whether a local mount is one to offer: not a device or automount table, and of the
    /// system's own volumes only the data one (the user's files) and the root.
    pub(super) fn wanted(path: &Path, filesystem: &str, local: bool) -> bool {
        if !local || matches!(filesystem, "devfs" | "autofs" | "nullfs") {
            return false;
        }
        let under_system =
            path.starts_with("/System/Volumes") && path != Path::new("/System/Volumes/Data");
        !under_system && !path.starts_with("/private/var/vm") && !path.starts_with("/dev")
    }

    pub fn volumes() -> Vec<Volume> {
        mounts::table()
            .iter()
            .filter_map(|mount| {
                let path = mounts::path(&mount.f_mntonname);
                let filesystem = text(&mount.f_fstypename);
                let local = mount.f_flags & libc::MNT_LOCAL as u32 != 0;
                if !wanted(&path, &filesystem, local) {
                    return None;
                }
                let block = u64::from(mount.f_bsize);
                Some(Volume {
                    path,
                    label: text(&mount.f_mntfromname),
                    filesystem,
                    total: mount.f_blocks.saturating_mul(block),
                    used: mount
                        .f_blocks
                        .saturating_sub(mount.f_bfree)
                        .saturating_mul(block),
                })
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::wanted;
        use ::std::path::Path;

        #[test]
        fn the_system_volumes_are_sifted() {
            assert!(wanted(Path::new("/"), "apfs", true));
            assert!(wanted(Path::new("/System/Volumes/Data"), "apfs", true));
            assert!(!wanted(Path::new("/System/Volumes/Preboot"), "apfs", true));
            assert!(wanted(Path::new("/Volumes/Backup"), "hfs", true));
            assert!(!wanted(Path::new("/Volumes/share"), "smbfs", false));
            assert!(!wanted(Path::new("/dev"), "devfs", true));
        }
    }
}

/// A drive mapped in the user's own session, as Windows keeps it (`HKCU\Network\<letter>`):
/// its letter, its share (`\\server\share`) and the network provider that serves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedDrive {
    pub letter: char,
    pub share: String,
    pub provider: String,
}

/// `volumes` and, after them, each of the user's mapped drives whose letter this session does
/// not have (`present`), by its share: an elevated process runs in a session of its own, which
/// Windows does not give the drives the user mapped (unless `EnableLinkedConnections` is set),
/// so the window elevated for a volume lost them from its chooser. A share can be scanned by its
/// path as by its letter. Its size from `size` (free and in all), or none where it cannot be
/// asked — the elevated session may have no connection to the server yet — listed all the same.
/// A letter this session has is its own volume already, or a mapping that is not connected, left
/// out with the others.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn with_mapped(
    mut volumes: Vec<Volume>,
    mapped: Vec<MappedDrive>,
    present: impl Fn(char) -> bool,
    size: impl Fn(&Path) -> Option<(u64, u64)>,
) -> Vec<Volume> {
    for drive in mapped {
        let letter = drive.letter.to_ascii_uppercase();
        let path = PathBuf::from(&drive.share);
        if present(letter) || volumes.iter().any(|volume| volume.path == path) {
            continue;
        }
        let (total, used) =
            size(&path).map_or((0, 0), |(free, total)| (total, total.saturating_sub(free)));
        volumes.push(Volume {
            path,
            label: format!("{letter}:"),
            filesystem: network_filesystem(&drive.provider),
            total,
            used,
        });
    }
    volumes
}

/// What to call a Windows network drive's filesystem, by the network provider that serves it
/// (`NETRESOURCE::lpProvider`): `cifs` for the Windows network (SMB), as Linux names the same
/// mount, `nfs` for an NFS client's, `webdav` for the Web Client's, else the provider's own
/// name. Not the volume's filesystem name: for a share, Windows gives the server's (`NTFS` for
/// a share on an NTFS disk), and a mapped drive was offered as a local NTFS volume.
// Windows's alone, and tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
#[must_use]
pub fn network_filesystem(provider: &str) -> String {
    let lower = provider.to_ascii_lowercase();
    if lower.contains("nfs") {
        "nfs".to_string()
    } else if lower.contains("web client") || lower.contains("webdav") {
        "webdav".to_string()
    } else if lower.contains("microsoft windows network") || lower.contains("smb") {
        "cifs".to_string()
    } else if provider.is_empty() {
        "network".to_string()
    } else {
        provider.to_string()
    }
}

#[cfg(windows)]
mod imp {
    use ::std::ffi::OsString;
    use ::std::os::windows::ffi::OsStringExt;
    use ::std::path::PathBuf;

    use windows_sys::Win32::NetworkManagement::WNet::{
        NETRESOURCEW, RESOURCETYPE_DISK, WNetGetConnectionW, WNetGetResourceInformationW,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
        RegOpenKeyExW,
    };

    use super::{MappedDrive, SHARE_WAIT, Volume, network_filesystem, with_mapped, within};
    use crate::os::{free_and_total, wide};

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;

    fn until_nul(wide: &[u16]) -> String {
        crate::os::until_nul(wide).to_string_lossy().into_owned()
    }

    /// A string value of the open key `key`'s subkey `subkey`, if it has one.
    fn string_value(key: HKEY, subkey: &[u16], name: &str) -> Option<String> {
        let name = wide(name);
        let mut buffer = [0u16; 1024];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: the key is open; the names are NUL-terminated; `buffer` holds `bytes` bytes.
        let read = unsafe {
            RegGetValueW(
                key,
                subkey.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                ::std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &raw mut bytes,
            )
        };
        (read == 0).then(|| until_nul(&buffer))
    }

    /// The drives the user has mapped, as Windows keeps them for each session to restore: a
    /// subkey of `HKCU\Network` a letter, with its `RemotePath` and `ProviderName`. The same
    /// user's hive elevated or not, which is what lets an elevated window list them.
    fn mapped_drives() -> Vec<MappedDrive> {
        let mut key: HKEY = ::std::ptr::null_mut();
        let network = wide("Network");
        // SAFETY: the name is NUL-terminated and `key` is a live out-pointer.
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                network.as_ptr(),
                0,
                KEY_READ,
                &raw mut key,
            )
        } != 0
        {
            return Vec::new();
        }
        let mut drives = Vec::new();
        for index in 0..64u32 {
            let mut name = [0u16; 16];
            let mut length = name.len() as u32;
            // SAFETY: the key is open; `name` holds `length` characters; the rest are optional.
            let found = unsafe {
                RegEnumKeyExW(
                    key,
                    index,
                    name.as_mut_ptr(),
                    &raw mut length,
                    ::std::ptr::null(),
                    ::std::ptr::null_mut(),
                    ::std::ptr::null_mut(),
                    ::std::ptr::null_mut(),
                )
            };
            if found != 0 {
                break;
            }
            let letter = until_nul(&name);
            let mut chars = letter.chars();
            let (Some(letter), None) = (chars.next(), chars.next()) else {
                continue;
            };
            if !letter.is_ascii_alphabetic() {
                continue;
            }
            let subkey = &name[..=length as usize];
            if let Some(share) = string_value(key, subkey, "RemotePath") {
                drives.push(MappedDrive {
                    letter,
                    share,
                    provider: string_value(key, subkey, "ProviderName").unwrap_or_default(),
                });
            }
        }
        // SAFETY: opened above, closed once.
        unsafe { RegCloseKey(key) };
        drives
    }

    fn drive(letter: u8) -> Option<Volume> {
        let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: `root` is NUL-terminated.
        let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        if !matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_REMOTE) {
            return None;
        }
        // An empty removable drive has no size, and is left out.
        let (free, total) = free_and_total(&root)?;
        let mut label = [0u16; 256];
        let mut filesystem = [0u16; 256];
        let (mut serial, mut max_component, mut flags) = (0u32, 0u32, 0u32);
        // SAFETY: `root` is NUL-terminated; the two buffers are as long as the lengths passed.
        let named = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                &raw mut serial,
                &raw mut max_component,
                &raw mut flags,
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        };
        let (mut label, mut filesystem) = if named != 0 {
            (until_nul(&label), until_nul(&filesystem))
        } else {
            (String::new(), String::new())
        };
        // A network drive: the share, and how it is reached — not the server's filesystem.
        if kind == DRIVE_REMOTE {
            let (share, provider) = share_of(letter);
            if let Some(share) = share {
                label = share;
            }
            filesystem = network_filesystem(&provider.unwrap_or_default());
        }
        Some(Volume {
            path: PathBuf::from(format!("{}:\\", letter as char)),
            label,
            filesystem,
            total,
            used: total.saturating_sub(free),
        })
    }

    /// A mapped drive's share (`\\server\share`) and the network provider that serves it,
    /// each if Windows says. Asked of the providers (`mpr.dll`) after `GetDiskFreeSpaceExW` has
    /// reached the server already: the listing took 20 ms warm either way with three shares
    /// mapped (2026-10-05), its first call 56 → 109 ms as `mpr.dll` loads.
    fn share_of(letter: u8) -> (Option<String>, Option<String>) {
        let local = [u16::from(letter), u16::from(b':'), 0];
        let mut remote = [0u16; 1024];
        let mut length = remote.len() as u32;
        // SAFETY: `local` is NUL-terminated and `remote` holds `length` characters.
        let connected =
            unsafe { WNetGetConnectionW(local.as_ptr(), remote.as_mut_ptr(), &raw mut length) };
        if connected != 0 {
            return (None, None);
        }
        let share = until_nul(&remote);
        let mut resource = NETRESOURCEW {
            dwScope: 0,
            dwType: RESOURCETYPE_DISK,
            dwDisplayType: 0,
            dwUsage: 0,
            lpLocalName: ::std::ptr::null_mut(),
            lpRemoteName: remote.as_mut_ptr(),
            lpComment: ::std::ptr::null_mut(),
            lpProvider: ::std::ptr::null_mut(),
        };
        // The answer is a NETRESOURCEW followed by the strings it points into; a buffer of
        // `u64`s keeps it aligned for the struct.
        let mut buffer = vec![0u64; 1024];
        let mut bytes = (buffer.len() * 8) as u32;
        let mut system: windows_sys::core::PWSTR = ::std::ptr::null_mut();
        // SAFETY: `resource` names the share by a NUL-terminated string that outlives the call;
        // `buffer` holds `bytes` bytes, aligned for a NETRESOURCEW.
        let found = unsafe {
            WNetGetResourceInformationW(
                &raw mut resource,
                buffer.as_mut_ptr().cast(),
                &raw mut bytes,
                &raw mut system,
            )
        };
        if found != 0 {
            return (Some(share), None);
        }
        // SAFETY: on success the buffer starts with a NETRESOURCEW, its strings inside it.
        let provider = unsafe {
            let answer = &*buffer.as_ptr().cast::<NETRESOURCEW>();
            let provider = answer.lpProvider;
            if provider.is_null() {
                None
            } else {
                let len = (0..).take_while(|&i| *provider.add(i) != 0).count();
                Some(
                    OsString::from_wide(::std::slice::from_raw_parts(provider, len))
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        };
        (Some(share), provider)
    }

    pub fn volumes() -> Vec<Volume> {
        // SAFETY: no preconditions.
        let mask = unsafe { GetLogicalDrives() };
        let letters = (0..26u8)
            .filter(|bit| mask & (1 << bit) != 0)
            .filter_map(|bit| drive(b'A' + bit))
            .collect();
        let present = |letter: char| {
            let bit = u32::from(letter) - u32::from('A');
            bit < 26 && mask & (1 << bit) != 0
        };
        with_mapped(letters, mapped_drives(), present, |path| {
            within(SHARE_WAIT, vec![path.to_path_buf()], |path| {
                free_and_total(&wide(path))
            })
            .pop()
            .flatten()
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod imp {
    pub fn volumes() -> Vec<super::Volume> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{MappedDrive, Volume, network_filesystem, with_mapped};
    use ::std::path::{Path, PathBuf};

    fn mapped(letter: char, share: &str) -> MappedDrive {
        MappedDrive {
            letter,
            share: share.to_string(),
            provider: "Microsoft Windows Network".to_string(),
        }
    }

    /// The user's mapped drives that this session has no letter for — the window elevated —
    /// are listed by their shares; a letter the session has is not listed again, nor a share
    /// listed already. Sized where the share answers, listed where it does not.
    #[test]
    fn mapped_drives_the_session_lacks_are_listed_by_their_shares() {
        let local = Volume {
            path: PathBuf::from(r"C:\"),
            label: "OS".to_string(),
            filesystem: "NTFS".to_string(),
            total: 100,
            used: 40,
        };
        let volumes = with_mapped(
            vec![local],
            vec![
                mapped('m', r"\\nas\Movies"),
                mapped('S', r"\\nas\Steam"),
                mapped('T', r"\\nas\Away"),
            ],
            |letter| letter == 'S',
            |path: &Path| (path == Path::new(r"\\nas\Movies")).then_some((30, 50)),
        );
        let listed: Vec<_> = volumes
            .iter()
            .map(|volume| {
                (
                    volume.path.display().to_string(),
                    volume.label.as_str(),
                    volume.filesystem.as_str(),
                    volume.total,
                    volume.used,
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                (r"C:\".to_string(), "OS", "NTFS", 100, 40),
                (r"\\nas\Movies".to_string(), "M:", "cifs", 50, 20),
                (r"\\nas\Away".to_string(), "T:", "cifs", 0, 0),
            ]
        );
    }

    /// The public listing keeps a share it could not size — an elevated window's mapped drive
    /// whose server has not answered — and leaves out any other volume with no size.
    #[test]
    fn an_unsized_share_is_offered_and_an_unsized_volume_is_not() {
        let volume = |path: &str, total| Volume {
            path: PathBuf::from(path),
            label: String::new(),
            filesystem: String::new(),
            total,
            used: 0,
        };
        assert!(super::offered(&volume(r"\\nas\Away", 0)));
        assert!(!super::offered(&volume("/mnt/empty", 0)));
        assert!(super::offered(&volume("/", 10)));
    }

    /// A server that does not answer costs the wait once, however many there are, and takes
    /// nothing from the ones that do; a mount left unsized by it is offered still.
    #[test]
    fn a_server_that_is_away_does_not_hold_the_list() {
        use ::std::time::{Duration, Instant};
        let started = Instant::now();
        let paths = ["away", "here", "away", "away"].map(PathBuf::from);
        let answers = super::within(Duration::from_millis(300), paths.to_vec(), |path| {
            if path == Path::new("away") {
                ::std::thread::sleep(Duration::from_secs(5));
            }
            Some(1)
        });
        assert_eq!(answers, [None, Some(1), None, None]);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(super::offered(&Volume {
            path: PathBuf::from("/mnt/nas"),
            label: "nas:/export".to_string(),
            filesystem: "nfs4".to_string(),
            total: 0,
            used: 0,
        }));
    }

    /// A network drive is named by how it is reached, never by the server's filesystem.
    #[test]
    fn a_network_drive_is_named_by_its_provider() {
        assert_eq!(network_filesystem("Microsoft Windows Network"), "cifs");
        assert_eq!(network_filesystem("NFS Network"), "nfs");
        assert_eq!(network_filesystem("Web Client Network"), "webdav");
        assert_eq!(
            network_filesystem("Some Other Provider"),
            "Some Other Provider"
        );
        assert_eq!(network_filesystem(""), "network");
    }
}
