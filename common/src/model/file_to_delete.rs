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
    /// Identity captured before the viewer presents its confirmation. Direct callers can
    /// leave this empty to request deletion of the entry currently at the supplied path.
    pub identity: Option<Result<crate::delete::Identity, std::io::ErrorKind>>,
}

impl FileToDelete {
    /// `entry` at `relative` below `tree`'s current folder — a row of a list opened in place,
    /// `[name]` for one of the folder's own entries — ready to confirm and delete.
    #[must_use]
    pub fn in_current_tree(tree: &FileTree, relative: &[OsString], entry: &FileMetadata) -> Self {
        let sizes = tree
            .get_current_folder()
            .path(relative)
            .map_or_default(FileOrFolder::sizes);
        let mut target = Self::selection(
            tree,
            relative,
            entry.file_type,
            entry.descendants,
            entry.size,
            sizes,
        );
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
            FileOrFolder::Folder(folder) => (FileType::Folder, Some(folder.num_descendants)),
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
        let mut path_to_file = Vec::with_capacity(tree.current_folder_names.len() + relative.len());
        path_to_file.extend(tree.current_folder_names.iter().cloned());
        path_to_file.extend(relative.iter().cloned());
        Self {
            path_in_filesystem: tree.path_in_filesystem.clone(),
            path_to_file,
            file_type,
            num_descendants,
            size,
            sizes,
            identity: None,
        }
    }

    /// Capture the identity before presenting the confirmation. May wait on disk.
    pub fn capture_identity(&mut self) {
        self.identity = Some(crate::delete::identity(self).map_err(|error| error.kind()));
    }

    pub fn full_path(&self) -> PathBuf {
        let mut full_path = self.path_in_filesystem.clone();
        for component in &self.path_to_file {
            full_path.push(component);
        }
        full_path
    }
}
