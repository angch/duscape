use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileDispositionInfo, FileDispositionInfoEx, GetFileInformationByHandle,
    SetFileInformationByHandle,
};

use super::{FileToDelete, Tally, changed, check_identity};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    root: PathBuf,
    parent: FileId,
    entry: FileId,
}

impl Identity {
    pub(super) fn inode(&self) -> u64 {
        self.entry.index
    }

    pub(super) fn length(&self) -> Option<u64> {
        self.entry.length
    }

    pub(super) fn is_folder(&self) -> bool {
        self.entry.directory
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileId {
    volume: u32,
    index: u64,
    created: u64,
    directory: bool,
    length: Option<u64>,
}

fn file_id(file: &File) -> io::Result<FileId> {
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the handle and the writable output buffer are alive throughout the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call filled the output buffer.
    let info = unsafe { info.assume_init() };
    let directory = info.dwFileAttributes
        & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
        == FILE_ATTRIBUTE_DIRECTORY;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok(FileId {
        directory,
        length: (!directory && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0)
            .then_some((u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow)),
        volume: info.dwVolumeSerialNumber,
        index: if directory {
            index
        } else {
            crate::os::scan_file_id(file.as_raw_handle(), info.dwVolumeSerialNumber, index)
        },
        created: (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
            | u64::from(info.ftCreationTime.dwLowDateTime),
    })
}

fn open(path: &Path, access: u32, share: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn real_directory(file: &File) -> io::Result<bool> {
    let meta = file.metadata()?;
    Ok(meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}

/// Keep each ancestor open against rename and reparse-point changes while resolving the target.
fn lock_ancestors(path: &Path) -> io::Result<Vec<File>> {
    let mut ancestors: Vec<_> = path.ancestors().skip(1).collect();
    ancestors.reverse();
    ancestors.into_iter().map(lock_directory).collect()
}

pub(super) fn lock_directory(path: &Path) -> io::Result<File> {
    let handle = open(
        path,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ,
    )?;
    if !real_directory(&handle)? {
        return Err(changed());
    }
    Ok(handle)
}

fn target_path(file: &FileToDelete) -> io::Result<(PathBuf, PathBuf)> {
    let root = crate::os::scan_root(file.path_in_filesystem.canonicalize()?);
    let path = root.join(file.path_to_file.iter().collect::<PathBuf>());
    Ok((root, path))
}

pub(super) fn identity(file: &FileToDelete) -> io::Result<Identity> {
    let (root, path) = target_path(file)?;
    let ancestors = lock_ancestors(&path)?;
    let handle = open(
        &path,
        FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
    )?;
    identity_of(root, &ancestors, &handle)
}

fn identity_of(root: PathBuf, ancestors: &[File], entry: &File) -> io::Result<Identity> {
    let parent = ancestors.last().ok_or_else(changed)?;
    Ok(Identity {
        root,
        parent: file_id(parent)?,
        entry: file_id(entry)?,
    })
}

pub(super) fn remove(file: &FileToDelete, tally: &Tally) -> io::Result<()> {
    let (root, path) = target_path(file)?;
    let ancestors = lock_ancestors(&path)?;
    let handle = open_for_delete(&path)?;
    let current = identity_of(root, &ancestors, &handle)?;
    check_identity(file, &current)?;
    // Disposition on the directory alone fails if it acquired any children.
    if current.is_folder() && file.num_descendants != Some(0) {
        remove_tree(path, handle, tally)
    } else {
        if let Some(expected) = file.scanned_file.and_then(|scan| scan.archive) {
            super::check_archive(expected, &handle)?;
        }
        delete(&handle)?;
        tally.add(1);
        Ok(())
    }
}

fn open_for_delete(path: &Path) -> io::Result<File> {
    open(path, DELETE | FILE_READ_ATTRIBUTES, FILE_SHARE_READ)
}

fn remove_tree(root: PathBuf, handle: File, tally: &Tally) -> io::Result<()> {
    // Held directories stay on the stack until all their children have been processed.
    let mut stack = vec![(handle, fs::read_dir(root)?)];
    while let Some((_, entries)) = stack.last_mut() {
        if tally.stopped() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if let Some(entry) = entries.next() {
            let path = entry?.path();
            let child = open_for_delete(&path)?;
            if real_directory(&child)? {
                stack.push((child, fs::read_dir(path)?));
            } else {
                delete(&child)?;
                tally.add(1);
            }
        } else {
            let (directory, listing) = stack.pop().expect("the directory is open");
            drop(listing);
            remove_empty_directory(&directory)?;
            tally.add(1);
        }
    }
    Ok(())
}

// A legacy delete can leave a child pending until another process releases its handle.
fn remove_empty_directory(directory: &File) -> io::Result<()> {
    for retry in 1..=5 {
        match delete(directory) {
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {
                std::thread::sleep(std::time::Duration::from_millis(5 << retry));
            }
            result => return result,
        }
    }
    delete(directory)
}

/// Remove through the handle used to verify the object.
fn delete(handle: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // SAFETY: the two disposition calls receive a live handle and their matching structures.
    if unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    } != 0
    {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if handle.metadata()?.permissions().readonly() {
        return Err(error);
    }
    let legacy = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the handle is open for deletion and the buffer matches FileDispositionInfo.
    if unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileDispositionInfo,
            (&raw const legacy).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
