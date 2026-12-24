//! A virtual archive folder prepared away from the UI, then installed into the live tree.
use super::Folder;
use crate::archive::Member;
use crate::scan::EntryMeta;
use std::collections::HashSet;

/// The folder built from an archive index. Unused results are freed in the background: a
/// rescan or a newly opened folder can make a worker's answer stale before it arrives.
pub struct ArchiveTree {
    pub(super) folder: Option<Folder>,
}

impl ArchiveTree {
    #[must_use]
    pub fn new(members: &[Member]) -> Self {
        // A zip can name `a` a file and also hold `a/b`, or name one entry twice: a file where a
        // folder is would end the build (a file in the middle of a path), and a name twice would
        // count twice. The first of a name is kept, and a file where a folder is is left out.
        //
        // So every folder is made first, and a file is placed only where nothing is yet. Folders
        // on the way are not counted, only those the index lists, each once. All of it is linear
        // in the paths' length: a set of every folder's path hashed each of a path's prefixes
        // whole, and one entry 32,700 folders deep took 10.8 s on the drawing thread.
        let mut inside = Folder::default();
        for member in members.iter().filter(|member| !member.path.is_empty()) {
            let depth = member.path.len() - usize::from(!member.is_dir);
            folder_made(&mut inside, &member.path[..depth]);
        }
        let mut listed: HashSet<&[String]> = HashSet::new();
        for member in members.iter().filter(|member| !member.path.is_empty()) {
            let new = match member.path.split_last() {
                Some((name, folders)) if !member.is_dir => !folder_made(&mut inside, folders)
                    .contents
                    .contains_key(name.as_ref()),
                _ => listed.insert(&member.path),
            };
            if !new {
                continue;
            }
            let meta = if member.is_dir {
                EntryMeta {
                    is_dir: true,
                    ..EntryMeta::default()
                }
            } else {
                EntryMeta {
                    size: member.compressed,
                    apparent: member.compressed,
                    ..EntryMeta::default()
                }
            };
            inside.add_entry(meta, member.path.iter());
        }
        Self {
            folder: Some(inside),
        }
    }
}

impl Drop for ArchiveTree {
    fn drop(&mut self) {
        if let Some(folder) = self.folder.take() {
            crate::model::drop_later(folder);
        }
    }
}

/// The folder at `path` below `folder`, made, with those on the way, where there is none.
fn folder_made<'a>(folder: &'a mut Folder, path: &[String]) -> &'a mut Folder {
    path.iter().fold(folder, |folder, name| {
        folder.contents.folder_or_insert(name.as_ref())
    })
}
