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
        let mut path_to_file = tree.current_folder_names.clone();
        path_to_file.extend(relative.iter().cloned());
        let mut target = Self {
            path_in_filesystem: tree.path_in_filesystem.clone(),
            path_to_file,
            file_type: entry.file_type,
            num_descendants: entry.descendants,
            size: entry.size,
            sizes,
            identity: None,
        };
        target.identity = Some(crate::delete::identity(&target).map_err(|error| error.kind()));
        target
    }

    pub fn full_path(&self) -> PathBuf {
        let mut full_path = self.path_in_filesystem.clone();
        for component in &self.path_to_file {
            full_path.push(component);
        }
        full_path
    }
}
