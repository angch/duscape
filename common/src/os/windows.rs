#[cfg(not(test))]
pub fn is_user_admin() -> bool {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct SID_IDENTIFIER_AUTHORITY {
        Value: [u8; 6],
    }

    const SECURITY_NT_AUTHORITY: SID_IDENTIFIER_AUTHORITY = SID_IDENTIFIER_AUTHORITY {
        Value: [0, 0, 0, 0, 0, 5],
    };
    const SECURITY_BUILTIN_DOMAIN_RID: u32 = 0x0000_0020;
    const DOMAIN_ALIAS_RID_ADMINS: u32 = 0x0000_0220;

    #[link(name = "advapi32")]
    #[allow(non_snake_case)]
    unsafe extern "system" {
        fn AllocateAndInitializeSid(
            pIdentifierAuthority: *const SID_IDENTIFIER_AUTHORITY,
            nSubAuthorityCount: u8,
            nSubAuthority0: u32,
            nSubAuthority1: u32,
            nSubAuthority2: u32,
            nSubAuthority3: u32,
            nSubAuthority4: u32,
            nSubAuthority5: u32,
            nSubAuthority6: u32,
            nSubAuthority7: u32,
            pSid: *mut *mut core::ffi::c_void,
        ) -> i32;

        fn CheckTokenMembership(
            TokenHandle: *mut core::ffi::c_void,
            SidToCheck: *mut core::ffi::c_void,
            IsMember: *mut i32,
        ) -> i32;

        fn FreeSid(pSid: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }

    let mut admin_sid: *mut core::ffi::c_void = core::ptr::null_mut();
    let auth = SECURITY_NT_AUTHORITY;
    // SAFETY: `auth` and `admin_sid` are valid for the call; the SID is freed below.
    let alloc_success = unsafe {
        AllocateAndInitializeSid(
            &raw const auth,
            2,
            SECURITY_BUILTIN_DOMAIN_RID,
            DOMAIN_ALIAS_RID_ADMINS,
            0,
            0,
            0,
            0,
            0,
            0,
            &raw mut admin_sid,
        )
    };

    if alloc_success == 0 {
        return false;
    }

    let mut is_member: i32 = 0;
    let check_success =
        // SAFETY: a null token means the calling thread's; `admin_sid` is the SID just allocated; `is_member` is a valid out-pointer.
        unsafe { CheckTokenMembership(core::ptr::null_mut(), admin_sid, &raw mut is_member) };

    // SAFETY: the SID was allocated above and is freed once.
    unsafe {
        FreeSid(admin_sid);
    }

    check_success != 0 && is_member != 0
}

#[cfg(test)]
pub fn is_user_admin() -> bool {
    false
}

pub fn size_on_disk_fast(metadata: &::std::fs::Metadata) -> u64 {
    metadata.len()
}

#[repr(C)]
#[derive(Default)]
#[allow(non_snake_case)]
struct BY_HANDLE_FILE_INFORMATION {
    dwFileAttributes: u32,
    ftCreationTime: [u32; 2],
    ftLastAccessTime: [u32; 2],
    ftLastWriteTime: [u32; 2],
    dwVolumeSerialNumber: u32,
    nFileSizeHigh: u32,
    nFileSizeLow: u32,
    nNumberOfLinks: u32,
    nFileIndexHigh: u32,
    nFileIndexLow: u32,
}

/// `struct FILE_STANDARD_INFO`, what `GetFileInformationByHandleEx(FileStandardInfo)` fills.
#[repr(C)]
#[derive(Default)]
#[allow(non_snake_case)]
struct FILE_STANDARD_INFO {
    AllocationSize: i64,
    EndOfFile: i64,
    NumberOfLinks: u32,
    DeletePending: u8,
    Directory: u8,
}

#[link(name = "kernel32")]
#[allow(non_snake_case)]
unsafe extern "system" {
    fn CreateFileW(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: u32,
        lpSecurityAttributes: *mut core::ffi::c_void,
        dwCreationDisposition: u32,
        dwFlagsAndAttributes: u32,
        hTemplateFile: *mut core::ffi::c_void,
    ) -> *mut core::ffi::c_void;

    fn GetFileInformationByHandle(
        hFile: *mut core::ffi::c_void,
        lpFileInformation: *mut BY_HANDLE_FILE_INFORMATION,
    ) -> i32;

    fn GetFileInformationByHandleEx(
        hFile: *mut core::ffi::c_void,
        FileInformationClass: i32,
        lpFileInformation: *mut core::ffi::c_void,
        dwBufferSize: u32,
    ) -> i32;

    fn CloseHandle(hObject: *mut core::ffi::c_void) -> i32;
}

/// A handle on `path` with no access rights — enough to ask what it is, without the right to
/// read it — closed when dropped.
struct InfoHandle(*mut core::ffi::c_void);

/// Use the same NTFS or ReFS identity as the directory walker. The old
/// handle information alone drops the high half of a ReFS file number.
pub(crate) fn scan_file_id(handle: std::os::windows::io::RawHandle, volume: u32, low: u64) -> u64 {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ID_INFO, FileIdInfo};
    let mut id = FILE_ID_INFO {
        VolumeSerialNumber: 0,
        FileId: windows_sys::Win32::Storage::FileSystem::FILE_ID_128 {
            Identifier: [0; 16],
        },
    };
    // SAFETY: the caller holds the handle open and id is the requested output buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    let (low, high) = if ok == 0 {
        (low, 0)
    } else {
        let [a, b] = id.FileId.Identifier.as_chunks::<8>().0 else {
            unreachable!()
        };
        (u64::from_le_bytes(*a), u64::from_le_bytes(*b))
    };
    crate::metafiles::fold_file_id(low, high, u64::from(volume))
}

/// The volume and file number of an already open file.
pub(crate) fn open_file_id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file stays open through the call, and info is a valid output buffer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        scan_file_id(
            file.as_raw_handle(),
            info.dwVolumeSerialNumber,
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ),
    ))
}

impl InfoHandle {
    fn open(path: &::std::path::Path) -> Option<Self> {
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        const FILE_SHARE_DELETE: u32 = 4;
        const OPEN_EXISTING: u32 = 3;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const INVALID_HANDLE_VALUE: *mut core::ffi::c_void = -1isize as *mut core::ffi::c_void;

        let wide = wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                core::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                core::ptr::null_mut(),
            )
        };
        (handle != INVALID_HANDLE_VALUE).then_some(Self(handle))
    }

    fn file_info(&self) -> Option<BY_HANDLE_FILE_INFORMATION> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle is open, and `info` is a valid out-pointer.
        let ok = unsafe { GetFileInformationByHandle(self.0, &raw mut info) };
        (ok != 0).then_some(info)
    }

    /// What the file occupies on its volume (`FileStandardInfo`'s allocation size).
    fn allocated(&self) -> Option<u64> {
        const FILE_STANDARD_INFO_CLASS: i32 = 1;
        let mut info = FILE_STANDARD_INFO::default();
        // SAFETY: the handle is open, and `info` is a valid buffer of the size given.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                self.0,
                FILE_STANDARD_INFO_CLASS,
                (&raw mut info).cast(),
                ::std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
            )
        };
        (ok != 0).then(|| u64::try_from(info.AllocationSize).unwrap_or(0))
    }
}

impl Drop for InfoHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `open` and is closed once, here.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn query_file_info(path: &::std::path::Path) -> Option<BY_HANDLE_FILE_INFORMATION> {
    InfoHandle::open(path)?.file_info()
}

/// Bytes in use on the volume whose root is `path`, or `None` when `path` is not a volume root — a
/// folder's size cannot be compared with its volume's.
///
/// This is the figure Explorer and WizTree report as used. It counts what no directory walk can
/// see: NTFS's own metadata files, shadow copies, and folders the scan was refused.
pub fn volume_used(path: &::std::path::Path) -> Option<u64> {
    volume_sample(path).ok().flatten().map(|(_, used)| used)
}

/// Whether `path` is on another machine: a share by its path (`\\server\share`, verbatim or
/// not), or a drive letter Windows calls remote — a mapped network drive.
#[must_use]
pub fn is_network(path: &::std::path::Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    let text = crate::format::without_verbatim_prefix(&path.to_string_lossy());
    if text.starts_with(r"\\") && !text.starts_with(r"\\.\") {
        return true;
    }
    let mut chars = text.chars();
    let (Some(letter), Some(':')) = (chars.next(), chars.next()) else {
        return false;
    };
    if !letter.is_ascii_alphabetic() {
        return false;
    }
    let root: Vec<u16> = format!("{letter}:\\")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: `root` is NUL-terminated.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

/// Bytes free on the volume whose root is `path`, or `None` when `path` is not a volume root:
/// what a view of the whole volume shows beside what is used.
pub fn volume_free(path: &::std::path::Path) -> Option<u64> {
    volume_sample(path).ok().flatten().map(|(free, _)| free)
}

/// Free and used bytes for a volume root, with I/O failures separate from subfolders.
pub fn volume_sample(path: &::std::path::Path) -> ::std::io::Result<Option<(u64, u64)>> {
    let root = volume_root_result(path)?;
    let root_path = ::std::path::PathBuf::from(until_nul(&root));
    if root_path.canonicalize()? != path.canonicalize()? {
        return Ok(None);
    }
    let (free, total) = free_and_total_result(&root)?;
    Ok((total > 0).then_some((free, total.saturating_sub(free))))
}

/// `text` as the wide calls take it: UTF-16, NUL-terminated.
pub(crate) fn wide(text: impl AsRef<::std::ffi::OsStr>) -> Vec<u16> {
    use ::std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// What a wide call wrote into a buffer: up to its NUL, or all of it.
pub(crate) fn until_nul(wide: &[u16]) -> ::std::ffi::OsString {
    use ::std::os::windows::ffi::OsStringExt;
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    ::std::ffi::OsString::from_wide(&wide[..len])
}

/// The root of the volume holding `path` (`C:\`, or a mounted folder), NUL-terminated.
pub(crate) fn volume_root(path: &::std::path::Path) -> Option<Vec<u16>> {
    volume_root_result(path).ok()
}

fn volume_root_result(path: &::std::path::Path) -> ::std::io::Result<Vec<u16>> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let wide = wide(path);
    let mut root = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated and `root` is as long as the length passed.
    let found = unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if found == 0 {
        return Err(::std::io::Error::last_os_error());
    }
    let end = root
        .iter()
        .position(|&c| c == 0)
        .ok_or(::std::io::ErrorKind::InvalidData)?;
    root.truncate(end + 1);
    Ok(root)
}

/// Free bytes and bytes in all at `root`, NUL-terminated: a drive's root, a mounted folder or
/// a share. `None` for a drive with nothing in it.
pub(crate) fn free_and_total(root: &[u16]) -> Option<(u64, u64)> {
    free_and_total_result(root)
        .ok()
        .filter(|&(_, total)| total > 0)
}

fn free_and_total_result(root: &[u16]) -> ::std::io::Result<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    debug_assert_eq!(root.last(), Some(&0));
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `root` is NUL-terminated and the three outputs are live `u64`s.
    let sized = unsafe {
        GetDiskFreeSpaceExW(
            root.as_ptr(),
            &raw mut available,
            &raw mut total,
            &raw mut free,
        )
    };
    if sized == 0 {
        return Err(::std::io::Error::last_os_error());
    }
    Ok((free, total))
}

/// Turn on `SeBackupPrivilege`, if this process holds it, and report whether it did.
///
/// An elevated administrator holds it, but disabled. Enabled, it lets `CreateFileW` with
/// `FILE_FLAG_BACKUP_SEMANTICS` — which the walker already passes — open any directory for reading
/// whatever its ACL says: `System Volume Information`, other users' profiles, `WindowsApps`. It
/// grants reading only; deleting still needs ordinary permission. Unelevated, the privilege is not
/// held and this changes nothing.
pub fn enable_backup_privilege() -> bool {
    type Handle = *mut core::ffi::c_void;
    const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
    const TOKEN_QUERY: u32 = 0x0008;
    const SE_PRIVILEGE_ENABLED: u32 = 0x0002;
    const ERROR_NOT_ALL_ASSIGNED: u32 = 1300;

    #[repr(C)]
    #[derive(Default)]
    struct Luid {
        low: u32,
        high: i32,
    }
    #[repr(C)]
    struct TokenPrivileges {
        count: u32,
        luid: Luid,
        attributes: u32,
    }

    #[link(name = "advapi32")]
    #[allow(non_snake_case)]
    unsafe extern "system" {
        fn OpenProcessToken(
            ProcessHandle: Handle,
            DesiredAccess: u32,
            TokenHandle: *mut Handle,
        ) -> i32;
        fn LookupPrivilegeValueW(
            lpSystemName: *const u16,
            lpName: *const u16,
            lpLuid: *mut Luid,
        ) -> i32;
        fn AdjustTokenPrivileges(
            TokenHandle: Handle,
            DisableAllPrivileges: i32,
            NewState: *const TokenPrivileges,
            BufferLength: u32,
            PreviousState: *mut core::ffi::c_void,
            ReturnLength: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    #[allow(non_snake_case)]
    unsafe extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(hObject: Handle) -> i32;
        fn GetLastError() -> u32;
    }

    let name: Vec<u16> = "SeBackupPrivilege\0".encode_utf16().collect();
    let mut luid = Luid::default();
    // SAFETY: `name` is NUL-terminated and `luid` is a live `LUID`.
    if unsafe { LookupPrivilegeValueW(core::ptr::null(), name.as_ptr(), &raw mut luid) } == 0 {
        return false;
    }
    let mut token: Handle = core::ptr::null_mut();
    // SAFETY: the pseudo-handle from `GetCurrentProcess` needs no closing; `token` is written on
    // success and closed below.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &raw mut token,
        )
    } == 0
    {
        return false;
    }
    let privileges = TokenPrivileges {
        count: 1,
        luid,
        attributes: SE_PRIVILEGE_ENABLED,
    };
    // SAFETY: `privileges` is a `TOKEN_PRIVILEGES` with room for the one entry it declares.
    let adjusted = unsafe {
        AdjustTokenPrivileges(
            token,
            0,
            &raw const privileges,
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    };
    // Success with `ERROR_NOT_ALL_ASSIGNED` is how the call says the privilege was not held.
    // SAFETY: no preconditions; read before anything else can overwrite it.
    let enabled = adjusted != 0 && unsafe { GetLastError() } != ERROR_NOT_ALL_ASSIGNED;
    // SAFETY: `token` was opened above and is closed exactly once.
    unsafe {
        CloseHandle(token);
    }
    enabled
}

pub fn volume_id(path: &::std::path::Path) -> Option<u64> {
    query_file_info(path).map(|info| u64::from(info.dwVolumeSerialNumber))
}

pub fn link_count(path: &::std::path::Path) -> u64 {
    query_file_info(path).map_or(1, |info| u64::from(info.nNumberOfLinks))
}

/// A file as a walk whose listing does not say it (`std::fs`, duscape-scan's portable walk) needs
/// it: its index on its volume, its link count, and what it occupies on disk, from one handle.
pub struct FileIdentity {
    pub index: u64,
    pub links: u64,
    pub allocated: Option<u64>,
}

/// [`FileIdentity`] of `path`: no index, one link and no allocation when it cannot be opened
/// (counted once, its length standing for its size).
pub fn file_identity(path: &::std::path::Path) -> FileIdentity {
    let Some(handle) = InfoHandle::open(path) else {
        return FileIdentity {
            index: 0,
            links: 1,
            allocated: None,
        };
    };
    let (index, links) = handle.file_info().map_or((0, 1), |info| {
        (
            scan_file_id(
                handle.0,
                info.dwVolumeSerialNumber,
                (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            ),
            u64::from(info.nNumberOfLinks),
        )
    });
    FileIdentity {
        index,
        links,
        allocated: handle.allocated(),
    }
}

/// Mark `file` sparse, so that a length set beyond what is written occupies nothing: NTFS
/// otherwise allocates every cluster up to the end. For fixtures that need a hole (a size on
/// disk smaller than the length); the Unix filesystems make one without being asked. Whether
/// it took.
pub fn set_sparse(file: &::std::fs::File) -> bool {
    use ::std::os::windows::io::AsRawHandle;
    use ::windows_sys::Win32::System::IO::DeviceIoControl;
    use ::windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    let mut returned = 0u32;
    // SAFETY: the handle is open for the call; no buffers are passed, and the lengths say so.
    unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            ::std::ptr::null(),
            0,
            ::std::ptr::null_mut(),
            0,
            &raw mut returned,
            ::std::ptr::null_mut(),
        ) != 0
    }
}
