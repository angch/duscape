use ::std::ffi::OsString;
use ::std::path::PathBuf;

use crate::model::{FileOrFolder, FileTree, Sizes};
use crate::tiles::{FileMetadata, FileType};

#[derive(Clone)]
pub struct FileToDelete {
    pub path_in_filesystem: PathBuf,
    pub path_to_file: Vec<OsString>,
    pub file_type: FileType,
    pub num_descendants: Option<u64>,
    /// The size shown, of whichever kind the view shows, for the confirmation dialog.
    pub size: u128,
    /// Both of its sizes, for what deleting it frees.
    pub sizes: Sizes,
    /// A virtual member stays ineligible even if a real directory replaces its archive.
    pub inside_archive: bool,
    /// Directory file number from the scan, zero when unavailable.
    pub scanned_inode: u64,
    /// Device of the listed directory, zero when unknown.
    pub scanned_device: u64,
    /// Identity captured before the viewer presents its confirmation. Direct callers can
    /// leave this empty to request deletion of the entry currently at the supplied path.
    pub identity: Option<Result<crate::delete::Identity, std::io::ErrorKind>>,
}

impl FileToDelete {
    /// `entry` at `relative` below `tree`'s current folder — a row of a list opened in place,
    /// `[name]` for one of the folder's own entries — ready to confirm and delete.
    #[must_use]
    pub fn in_current_tree(tree: &FileTree, relative: &[OsString], entry: &FileMetadata) -> Self {
        let mut target = Self::unconfirmed(tree, relative).unwrap_or_else(|| {
            Self::selection(
                tree,
                relative,
                entry.file_type,
                entry.descendants,
                entry.size,
                Sizes::ZERO,
            )
        });
        target.capture_identity();
        target
    }

    /// Copy the selection without touching disk. The viewer must run
    /// [`crate::delete::prepare`] on a worker before presenting a confirmation.
    #[must_use]
    pub fn unconfirmed(tree: &FileTree, relative: &[OsString]) -> Option<Self> {
        let entry = tree.get_current_folder().path(relative)?;
        let (kind, descendants) = match entry {
            FileOrFolder::File(_) => (FileType::File, None),
            // A virtual folder represents a single file when deleting it.
            FileOrFolder::Folder(folder) if folder.is_archive() => (FileType::File, None),
            FileOrFolder::Folder(folder) => (
                FileType::Folder,
                folder.fully_listed().then_some(folder.num_descendants),
            ),
        };
        let sizes = entry.sizes();
        Some(Self::selection(
            tree,
            relative,
            kind,
            descendants,
            sizes.get(tree.shown),
            sizes,
        ))
    }

    fn selection(
        tree: &FileTree,
        relative: &[OsString],
        file_type: FileType,
        num_descendants: Option<u64>,
        size: u128,
        sizes: Sizes,
    ) -> Self {
        let directory = (file_type == FileType::Folder)
            .then(|| tree.get_current_folder().folder_at(relative))
            .flatten();
        let mut path_to_file = Vec::with_capacity(tree.current_folder_names.len() + relative.len());
        path_to_file.extend(tree.current_folder_names.iter().cloned());
        path_to_file.extend(relative.iter().cloned());
        let inside_archive = path_to_file.split_last().is_some_and(|(_, parents)| {
            !parents.is_empty() && tree.archive_depth(parents).is_some()
        });
        Self {
            path_in_filesystem: tree.path_in_filesystem.clone(),
            path_to_file,
            file_type,
            num_descendants,
            size,
            sizes,
            inside_archive,
            scanned_inode: directory.map_or(0, super::Folder::scanned_inode),
            scanned_device: directory.map_or(0, |folder| folder.scanned_device),
            identity: None,
        }
    }

    /// Capture the identity before presenting the confirmation. May wait on disk.
    pub fn capture_identity(&mut self) {
        let _ = self.try_capture_identity();
    }

    pub(crate) fn try_capture_identity(&mut self) -> std::io::Result<()> {
        match crate::delete::identity(self) {
            Ok(identity) => {
                // An empty listing was just checked on disk. Where there was no
                // directory identifier, other old counts cannot be reconciled.
                if self.file_type == FileType::Folder
                    && self.scanned_inode == 0
                    && self.num_descendants != Some(0)
                {
                    self.num_descendants = None;
                }
                self.identity = Some(Ok(identity));
                Ok(())
            }
            Err(error) => {
                self.identity = Some(Err(error.kind()));
                Err(error)
            }
        }
    }

    pub fn full_path(&self) -> PathBuf {
        let mut full_path = self.path_in_filesystem.clone();
        for component in &self.path_to_file {
            full_path.push(component);
        }
        full_path
    }
}
