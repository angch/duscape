use ::std::ffi::OsString;
use ::std::fs;
use ::std::io::Write;
use ::std::path::{Path, PathBuf};

use crate::model::{FileOrFolder, FileTree, Folder};

#[test]
fn folder_add_file_updates_size() {
    let mut folder = Folder::default();
    folder.add_file(Path::new("a.txt"), 100);
    folder.add_file(Path::new("b.txt"), 250);
    assert_eq!(folder.sizes.disk, 350);
    assert_eq!(folder.num_descendants, 2);
}

#[test]
fn folder_nested_path() {
    let mut folder = Folder::default();
    folder.add_file(Path::new("sub/file.txt"), 42);
    assert_eq!(folder.sizes.disk, 42);
    let sub = folder.path(vec!["sub".into()]).expect("subfolder exists");
    match sub {
        FileOrFolder::Folder(subfolder) => {
            assert_eq!(subfolder.sizes.disk, 42);
        }
        FileOrFolder::File(_) => panic!("expected folder"),
    }
}

#[test]
fn file_tree_delete_path() {
    let dir = std::env::temp_dir().join("duscape_model_test_delete");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    // Canonicalized because the app always scans a canonical path: `Opts::resolve_folder`
    // resolves the folder before it reaches `FileTree`, which canonicalizes its own root too. On
    // macOS `temp_dir()` is `/var/...`, a symlink to `/private/var/...`, so an uncanonicalized
    // path here fails `strip_prefix` against that root and every entry is silently dropped.
    let dir = dir.canonicalize().expect("canonicalize temp dir");
    let file_path = dir.join("gone.txt");
    let mut f = fs::File::create(&file_path).expect("create");
    f.write_all(b"x").expect("write");

    let metadata = fs::metadata(&file_path).expect("metadata");
    let mut tree = FileTree::new(Folder::new(&dir), dir.clone());
    tree.add_entry(
        crate::EntryMeta {
            size: metadata.len(),
            links: 1,
            is_dir: false,
            ..crate::EntryMeta::default()
        },
        &file_path,
    );
    assert_eq!(tree.get_total_descendants(), 1);

    let to_delete = crate::FileToDelete {
        inside_archive: false,
        inside_snapshot: false,
        scanned_file: None,
        scanned_inode: 0,
        scanned_device: 0,
        identity: None,
        path_in_filesystem: dir.clone(),
        path_to_file: vec!["gone.txt".into()],
        file_type: crate::tiles::FileType::File,
        num_descendants: None,
        size: metadata.len().into(),
        sizes: crate::model::Sizes::ZERO,
    };
    tree.delete_file(&to_delete);
    assert_eq!(tree.get_total_descendants(), 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn deleting_a_folder_removes_the_folder_itself_from_the_count() {
    // Built the way a scan builds it: directories arrive as entries in their own right.
    let mut root = Folder::default();
    root.add_file(Path::new("keep.txt"), 10);
    root.add_folder(Path::new("sub"));
    root.add_file(Path::new("sub/one.txt"), 20);
    root.add_file(Path::new("sub/two.txt"), 30);
    root.add_folder(Path::new("sub/deeper"));
    root.add_file(Path::new("sub/deeper/three.txt"), 40);
    // keep.txt, sub, sub/one.txt, sub/two.txt, sub/deeper, sub/deeper/three.txt
    assert_eq!(root.num_descendants, 6);
    assert_eq!(root.sizes.disk, 100);

    root.delete_path(&[OsString::from("sub")]);

    // Only keep.txt is left, and "sub" itself is gone along with its four descendants.
    assert_eq!(root.sizes.disk, 10);
    assert_eq!(
        root.num_descendants, 1,
        "the deleted folder itself must be subtracted too, not just its contents"
    );
}

#[test]
fn deleting_a_nested_folder_updates_every_ancestor() {
    let mut root = Folder::default();
    root.add_folder(Path::new("a"));
    root.add_folder(Path::new("a/b"));
    root.add_folder(Path::new("a/b/c"));
    root.add_file(Path::new("a/b/c/file.txt"), 64);
    root.add_file(Path::new("a/other.txt"), 8);
    // a, a/b, a/b/c, a/b/c/file.txt, a/other.txt
    assert_eq!(root.num_descendants, 5);

    root.delete_path(&[OsString::from("a"), OsString::from("b")]);

    // a and a/other.txt remain; b, b/c and b/c/file.txt are gone.
    assert_eq!(root.num_descendants, 2);
    assert_eq!(root.sizes.disk, 8);
    let a = root.path(vec!["a".into()]).expect("a still exists");
    match a {
        FileOrFolder::Folder(a) => {
            assert_eq!(a.num_descendants, 1);
            assert_eq!(a.sizes.disk, 8);
        }
        FileOrFolder::File(_) => panic!("expected folder"),
    }
}

/// An entry gone from the tree while a person was asked about it, or a path through a file, is
/// not the end of the program: nothing is there to take out, and nothing changes.
#[test]
fn deleting_what_is_not_there_changes_nothing() {
    let mut root = Folder::default();
    root.add_file(Path::new("a/file"), 8);
    for gone in [
        vec![],
        vec!["b"],
        vec!["a", "b"],
        vec!["b", "c"],
        vec!["a", "file", "deeper"],
    ] {
        let names: Vec<OsString> = gone.iter().map(OsString::from).collect();
        assert!(root.path(&names).is_none(), "{gone:?}");
        assert_eq!(root.delete_path(&names), None, "{gone:?}");
        assert_eq!((root.sizes.disk, root.num_descendants), (8, 1), "{gone:?}");
    }
    let names = ["a", "file"].map(OsString::from);
    assert_eq!(
        root.delete_path(&names),
        Some(crate::model::Sizes::new(8, 8))
    );
    assert_eq!((root.sizes.disk, root.num_descendants), (0, 0));
}

mod hard_links {
    use ::std::path::{Path, PathBuf};

    use crate::model::HardLinks;
    use crate::scan::SharedBlocks;

    /// The old ledger, kept as the specification: compare paths component by component.
    fn reference_charge(
        seen: &mut Vec<(u64, u64, Vec<PathBuf>)>,
        inode: u64,
        size: u64,
        directory: &Path,
    ) -> Option<usize> {
        let shared = |left: &Path, right: &Path| {
            left.components()
                .zip(right.components())
                .take_while(|(l, r)| l == r)
                .count()
        };
        match seen.iter_mut().find(|(i, _, _)| *i == inode) {
            Some((_, seen_size, _)) if *seen_size != size => None,
            Some((_, _, dirs)) => {
                if dirs.iter().any(|d| d == directory) {
                    return Some(directory.components().count());
                }
                let deepest = dirs.iter().map(|d| shared(d, directory)).max().unwrap_or(0);
                dirs.push(directory.to_path_buf());
                Some(deepest)
            }
            None => {
                seen.push((inode, size, vec![directory.to_path_buf()]));
                None
            }
        }
    }

    /// The interned ledger must answer exactly as the component-wise one does, in any order.
    #[test]
    fn interned_ledger_matches_component_wise_reference() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |bound: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % bound
        };
        let names = ["a", "b", "c"];
        let mut links = HardLinks::default();
        let mut reference = Vec::new();
        for _ in 0..20_000 {
            let depth = next(5) as usize;
            // Spelled the way a path might arrive, not only canonically: the old ledger compared
            // component-wise, and the new one must agree on `a/b/`, `a/./b` and `a//b` too.
            let mut dir = ::std::ffi::OsString::new();
            for level in 0..depth {
                if level > 0 {
                    dir.push(["/", "//", "/./"][next(3) as usize]);
                }
                dir.push(names[next(3) as usize]);
            }
            if depth > 0 && next(4) == 0 {
                dir.push("/");
            }
            let dir = PathBuf::from(dir);
            let inode = next(40);
            let size = 1024 * (1 + next(2));
            assert_eq!(
                links.charge(SharedBlocks::Inode(inode), size, &dir),
                reference_charge(&mut reference, inode, size, &dir),
                "inode {inode} size {size} in {}",
                dir.display()
            );
        }
        assert_eq!(links.tracked(), reference.len());
    }

    /// A file linked from hundreds of folders is charged from a set rather than a list; it must
    /// still answer as the reference does, before the switch and after it.
    #[test]
    fn a_file_linked_from_many_folders_matches_the_reference() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |bound: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % bound
        };
        let mut links = HardLinks::default();
        let mut reference = Vec::new();
        for _ in 0..5_000 {
            let dir: PathBuf = (0..next(8))
                .map(|_| ["a", "b", "c", "d"][next(4) as usize])
                .collect();
            let inode = next(2);
            assert_eq!(
                links.charge(SharedBlocks::Inode(inode), 1024, &dir),
                reference_charge(&mut reference, inode, 1024, &dir),
                "inode {inode} in {}",
                dir.display()
            );
        }
        assert!(
            reference.iter().all(|(_, _, dirs)| dirs.len() > 100),
            "both files should be well past the switch to a set"
        );
    }

    /// A reflinked file is the hard-link rule again: the same blocks reached twice inside one
    /// folder count once, while siblings each hold them in full.
    #[test]
    fn reflinked_blocks_are_charged_once_per_folder() {
        let mut links = HardLinks::default();
        let blocks = SharedBlocks::Extent(0x4000_0000);
        // First sighting charges the whole path.
        assert_eq!(links.charge(blocks, 1024, Path::new("a")), None);
        // A copy in the same folder is already paid for, down to that folder's depth.
        assert_eq!(links.charge(blocks, 1024, Path::new("a")), Some(1));
        // A copy in a sibling: the root above them has it, `b` itself does not.
        assert_eq!(links.charge(blocks, 1024, Path::new("b")), Some(0));
        assert_eq!(links.tracked_reflinks(), 1);
        assert_eq!(links.tracked(), 0, "no hard links were charged");
    }

    /// An inode number and a physical block offset are unrelated numbers. Sharing one map would
    /// silently merge a hard-linked file with a reflinked one whose extent happened to match.
    #[test]
    fn inode_and_extent_identities_do_not_collide() {
        let mut links = HardLinks::default();
        assert_eq!(
            links.charge(SharedBlocks::Inode(42), 1024, Path::new("a")),
            None
        );
        assert_eq!(
            links.charge(SharedBlocks::Extent(42), 1024, Path::new("a")),
            None,
            "the same number under a different identity is a different file"
        );
        assert_eq!(
            links.charge(SharedBlocks::Inode(42), 1024, Path::new("b")),
            Some(0),
            "a second name for the inode finds only the inode's first"
        );
        assert_eq!(links.tracked(), 1);
        assert_eq!(links.tracked_reflinks(), 1);
    }

    /// Two files starting at one physical extent but differing in length share only part of
    /// themselves. Charging in full overstates; merging them would understate.
    #[test]
    fn partly_shared_files_are_charged_in_full() {
        let mut links = HardLinks::default();
        let blocks = SharedBlocks::Extent(0x8000);
        assert_eq!(links.charge(blocks, 4096, Path::new("a")), None);
        assert_eq!(links.charge(blocks, 8192, Path::new("b")), None);
    }

    /// `charge` returns the depth already accounted for, so folders below it still pay.
    #[test]
    fn spellings_of_one_directory_are_one_directory() {
        let mut links = HardLinks::default();
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a/b")),
            None
        );
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a/b/")),
            Some(2)
        );
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a//b")),
            Some(2)
        );
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a/./b")),
            Some(2)
        );
    }

    /// The first name is charged like an ordinary file, and is not yet a hard link: on Windows
    /// every file in a hot spot is tracked without knowing whether it has another name.
    #[test]
    fn first_sighting_charges_the_whole_path() {
        let mut links = HardLinks::default();
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a")),
            None
        );
        assert_eq!(links.tracked(), 0, "one name so far");
        links.charge(SharedBlocks::Inode(1), 1024, Path::new("b"));
        assert_eq!(links.tracked(), 1);
    }

    #[test]
    fn a_second_link_in_the_same_folder_is_already_paid_for() {
        let mut links = HardLinks::default();
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a")),
            None
        );
        // "a" is at depth 1 and already holds it, so nothing below depth 1 owes anything.
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a")),
            Some(1)
        );
    }

    #[test]
    fn a_link_in_a_sibling_folder_is_only_paid_for_by_shared_ancestors() {
        let mut links = HardLinks::default();
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a")),
            None
        );
        // Only the root is shared, so "b" itself has not been charged yet.
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("b")),
            Some(0)
        );
    }

    /// The case a single running common-ancestor gets wrong: once two links have collapsed the
    /// common ancestor to the root, a third link beside one of them must still be recognised.
    #[test]
    fn a_third_link_beside_an_earlier_one_is_already_paid_for() {
        for order in [["b", "a", "a"], ["a", "b", "a"]] {
            let mut links = HardLinks::default();
            assert_eq!(
                links.charge(SharedBlocks::Inode(1), 1024, Path::new(order[0])),
                None
            );
            links.charge(SharedBlocks::Inode(1), 1024, Path::new(order[1]));
            let third = links.charge(SharedBlocks::Inode(1), 1024, Path::new(order[2]));
            assert_eq!(
                third,
                Some(1),
                "with order {order:?} the folder {:?} already holds this file",
                order[2]
            );
        }
    }

    #[test]
    fn deeper_folders_are_recognised_independently_of_shallower_ones() {
        let mut links = HardLinks::default();
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 2048, Path::new("other")),
            None
        );
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 2048, Path::new("one/two")),
            Some(0)
        );
        // "one/two" holds it already, so nothing below depth 2 owes anything.
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 2048, Path::new("one/two")),
            Some(2)
        );
        // A sibling of "two" shares only "one".
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 2048, Path::new("one/three")),
            Some(1)
        );
    }

    /// Inode numbers repeat across the volumes of a macOS volume group, so a differing size means
    /// a different file and must not be deduplicated.
    #[test]
    fn a_reused_inode_number_with_a_different_size_is_a_different_file() {
        let mut links = HardLinks::default();
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 1024, Path::new("a")),
            None
        );
        assert_eq!(
            links.charge(SharedBlocks::Inode(1), 4096, Path::new("b")),
            None
        );
    }
}

/// A tree built in parallel shards, merged, and reconciled must be indistinguishable from one
/// built inline — folder by folder, not just in total. This is the property the parallel build
/// rests on, and it is the ledger's order-independence made concrete: shards replay their shared
/// blocks in an order that has nothing to do with arrival order.
mod sharded {
    use ::std::collections::BTreeMap;
    use ::std::ffi::OsStr;
    use ::std::hash::{DefaultHasher, Hash, Hasher};
    use ::std::path::{Path, PathBuf};
    use ::std::sync::Arc;

    use crate::model::{FileOrFolder, FileTree, Folder};
    use crate::scan::{DirEntries, EntryMeta};

    fn folder_sizes(
        folder: &Folder,
        at: &Path,
        out: &mut BTreeMap<PathBuf, (crate::model::Sizes, u64)>,
    ) {
        out.insert(at.to_path_buf(), (folder.sizes, folder.num_descendants));
        for (name, node) in folder.contents.iter() {
            if let FileOrFolder::Folder(child) = node {
                folder_sizes(child, &at.join(name), out);
            }
        }
    }

    /// One group per directory of a small random tree, in random order, thick with shared
    /// blocks: hard links (same inode, same size, many folders) and reflinks (same extent).
    fn synthetic_groups(root: &Path, seed: u64) -> Vec<DirEntries> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        // A tree of directories: a few names reused at every level so shards share ancestors.
        let mut dirs: Vec<PathBuf> = vec![PathBuf::new()];
        for depth in 1..=4 {
            let parents: Vec<PathBuf> = dirs
                .iter()
                .filter(|dir| dir.components().count() == depth - 1)
                .cloned()
                .collect();
            for parent in parents {
                let children = next(4);
                for _ in 0..children {
                    let name = ["d0", "d1", "d2", "d3", "d4", "d5"][next(6) as usize];
                    let child = parent.join(name);
                    if !dirs.contains(&child) {
                        dirs.push(child);
                    }
                }
            }
        }
        let mut groups: Vec<DirEntries> = dirs
            .iter()
            .map(|dir| {
                let mut group = DirEntries::new(Arc::from(root.join(dir).as_path()));
                for child in dirs
                    .iter()
                    .filter(|other| other.parent() == Some(dir.as_path()))
                {
                    let name = child.file_name().expect("child has a name");
                    group.push(
                        name,
                        EntryMeta {
                            is_dir: true,
                            ..EntryMeta::default()
                        },
                    );
                }
                let files = next(7);
                for i in 0..files {
                    let name = format!("f{i}");
                    let meta = match next(3) {
                        0 => EntryMeta {
                            size: 1 + next(5000),
                            inode: 1_000_000 + next(1_000_000),
                            links: 1,
                            ..EntryMeta::default()
                        },
                        1 => {
                            // A hard link: one of 12 inodes, each with a fixed size.
                            let inode = 1 + next(12);
                            EntryMeta {
                                size: 1024 * (1 + inode % 3),
                                inode,
                                links: 5,
                                ..EntryMeta::default()
                            }
                        }
                        _ => {
                            // A reflink: one of 8 extents, each with a fixed size.
                            let extent = 100 + next(8);
                            EntryMeta {
                                size: 4096 * (1 + extent % 4),
                                inode: 5_000_000 + next(1_000_000),
                                links: 1,
                                shared_extent: extent,
                                ..EntryMeta::default()
                            }
                        }
                    };
                    group.push(OsStr::new(&name), meta);
                }
                group
            })
            .collect();
        // Random arrival order, so children regularly arrive before their parents.
        for i in (1..groups.len()).rev() {
            let j = next(i as u64 + 1) as usize;
            groups.swap(i, j);
        }
        groups
    }

    /// Property test (docs/verification.md): the inline tree is the same whatever order the
    /// directories arrive in — any permutation, not only the generator's one shuffle — folder
    /// by folder. Arrival order is the one thing a parallel walk never promises.
    mod properties {
        use ::proptest::prelude::*;
        use ::std::collections::BTreeMap;
        use ::std::path::{Path, PathBuf};

        use super::{folder_sizes, synthetic_groups};
        use crate::model::{FileTree, Folder};

        fn sizes_in_order(
            root: &Path,
            seed: u64,
            keys: &[u64],
        ) -> BTreeMap<PathBuf, (crate::model::Sizes, u64)> {
            let mut groups = synthetic_groups(root, seed);
            let mut order: Vec<usize> = (0..groups.len()).collect();
            order.sort_by_key(|&i| keys.get(i).copied().unwrap_or(0));
            let mut tree = FileTree::new(Folder::new(root), root);
            for i in order {
                tree.add_dir_entries(::std::mem::replace(
                    &mut groups[i],
                    crate::scan::DirEntries::new(::std::sync::Arc::from(root)),
                ));
            }
            let mut sizes = BTreeMap::new();
            folder_sizes(tree.get_current_folder(), Path::new(""), &mut sizes);
            sizes
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]
            #[test]
            fn the_tree_is_the_same_in_every_arrival_order(seed in any::<u64>(), keys in prop::collection::vec(any::<u64>(), 64)) {
                let root = PathBuf::from("/synthetic/root");
                let expected = sizes_in_order(&root, seed, &[]);
                prop_assert_eq!(sizes_in_order(&root, seed, &keys), expected);
            }
        }
    }

    fn shard_of(path: &Path, shards: usize) -> usize {
        let mut hasher = DefaultHasher::new();
        path.hash(&mut hasher);
        (hasher.finish() % shards as u64) as usize
    }

    #[test]
    fn sharded_build_matches_inline_build_folder_by_folder() {
        let root = PathBuf::from("/synthetic/root");
        for seed in [1u64, 7, 42, 1234, 99_999] {
            let mut inline = FileTree::new(Folder::new(&root), root.clone());
            for group in synthetic_groups(&root, seed) {
                inline.add_dir_entries(group);
            }
            let mut expected = BTreeMap::new();
            folder_sizes(inline.get_current_folder(), Path::new(""), &mut expected);
            assert!(
                inline.hard_linked_files() > 0 && inline.reflinked_files() > 0,
                "seed {seed} must exercise both kinds of sharing to prove anything"
            );

            for shards in [1usize, 2, 3, 4, 8] {
                let mut trees: Vec<FileTree> = (0..shards)
                    .map(|_| FileTree::deferring_shared_blocks(Folder::new(&root), root.clone()))
                    .collect();
                for group in synthetic_groups(&root, seed) {
                    let shard = shard_of(&group.path, shards);
                    trees[shard].add_dir_entries(group);
                }
                let mut merged = trees.pop().expect("at least one shard");
                for tree in trees {
                    merged.merge_from(tree);
                }
                merged.replay_deferred();

                let mut actual = BTreeMap::new();
                folder_sizes(merged.get_current_folder(), Path::new(""), &mut actual);
                assert_eq!(
                    actual, expected,
                    "seed {seed}, {shards} shards: folder sizes or descendant counts differ"
                );
                assert_eq!(merged.hard_linked_files(), inline.hard_linked_files());
                assert_eq!(merged.reflinked_files(), inline.reflinked_files());
                assert_eq!(merged.get_total_size(), inline.get_total_size());
            }
        }
    }

    /// The placeholder case on its own: a child's group arrives before its parent's, in a
    /// different shard, so the parent exists twice at merge time — once real, once as a stub.
    #[test]
    fn a_stub_parent_merges_into_the_real_one() {
        let root = PathBuf::from("/synthetic/root");
        let file = |size: u64| EntryMeta {
            size,
            inode: size,
            links: 1,
            ..EntryMeta::default()
        };
        let mut shard_a = FileTree::deferring_shared_blocks(Folder::new(&root), root.clone());
        let mut shard_b = FileTree::deferring_shared_blocks(Folder::new(&root), root.clone());

        // Shard B gets `top/inner` and creates `top` as a stub on the way.
        let mut inner = DirEntries::new(Arc::from(root.join("top/inner").as_path()));
        inner.push(OsStr::new("deep.bin"), file(300));
        shard_b.add_dir_entries(inner);

        // Shard A gets `top` itself, with the real entry for `inner` and a file of its own.
        let mut top = DirEntries::new(Arc::from(root.join("top").as_path()));
        top.push(
            OsStr::new("inner"),
            EntryMeta {
                is_dir: true,
                ..EntryMeta::default()
            },
        );
        top.push(OsStr::new("shallow.bin"), file(200));
        shard_a.add_dir_entries(top);

        shard_a.merge_from(shard_b);
        shard_a.replay_deferred();

        let mut sizes = BTreeMap::new();
        folder_sizes(shard_a.get_current_folder(), Path::new(""), &mut sizes);
        assert_eq!(sizes[&PathBuf::from("")].0.disk, 500);
        assert_eq!(sizes[&PathBuf::from("top")].0.disk, 500);
        assert_eq!(sizes[&PathBuf::from("top/inner")].0.disk, 300);
        assert_eq!(
            sizes.len(),
            3,
            "no duplicate `top` or `inner` survived the merge"
        );
        assert_eq!(
            sizes[&PathBuf::from("top")].1,
            3,
            "inner, shallow.bin, deep.bin"
        );
    }
}

/// The live view during a parallel scan: every folder, with running sizes, and no files.
mod outline {
    use ::std::ffi::{OsStr, OsString};
    use ::std::path::{Path, PathBuf};
    use ::std::sync::Arc;

    use crate::model::{FileOrFolder, FileTree, Folder};
    use crate::scan::{DirEntries, DirSummary, EntryMeta};

    fn summary(root: &Path, relative: &str, subdirs: &[&str], files: &[u64]) -> DirSummary {
        DirSummary::of(&group(root, relative, subdirs, files))
    }

    fn group(root: &Path, relative: &str, subdirs: &[&str], files: &[u64]) -> DirEntries {
        let mut group = DirEntries::new(Arc::from(root.join(relative).as_path()));
        for name in subdirs {
            group.push(
                OsStr::new(name),
                EntryMeta {
                    is_dir: true,
                    ..EntryMeta::default()
                },
            );
        }
        for (index, size) in files.iter().enumerate() {
            group.push(
                OsStr::new(&format!("f{index}")),
                EntryMeta {
                    size: *size,
                    inode: 1 + index as u64,
                    links: 1,
                    ..EntryMeta::default()
                },
            );
        }
        group
    }

    /// The folder the user is in is exempt from the outline's depth cap: what is under it is
    /// sent whole to the same depth again, counted from it, and the folder itself comes with
    /// its files — while a folder as deep elsewhere is rolled up as before.
    #[test]
    fn the_folder_in_focus_is_outlined_whole_with_its_files() {
        use crate::scan::{Focus, Outline};
        let root = PathBuf::from("/scan");
        let focus = Focus::new();
        focus.set(Some(root.join("a").join("b")));
        let mut outline = Outline::new(root.clone(), 1, usize::MAX).following(&focus);
        let mut tree = FileTree::new(Folder::new(&root), root.clone());
        let read = [
            ("", &["a", "x"][..], &[][..]),
            ("a", &["b"][..], &[][..]),
            ("a/b", &["c"][..], &[10u64, 20][..]),
            ("a/b/c", &["d"][..], &[100][..]),
            ("a/b/c/d", &[][..], &[1000][..]),
            ("x", &["y"][..], &[][..]),
            ("x/y", &["z"][..], &[5][..]),
            ("x/y/z", &[][..], &[50][..]),
        ];
        for (relative, subdirs, files) in read {
            let group = group(&root, relative, subdirs, files);
            let relative = ::std::path::Path::new(relative);
            assert!(
                outline.add(&group).is_none(),
                "{relative:?}: the batch is not full"
            );
        }
        for summary in outline.finish() {
            tree.add_summary(summary);
        }
        // Under the focus (`a/b`, depth 2, cap 1): `a/b/c` at depth 3 is sent whole, and
        // `a/b/c/d` (depth 4, past the cap of 1 + 2) rolled into it.
        assert_eq!(folder(&tree, &["a", "b"]).sizes.disk, 1130);
        let b = folder(&tree, &["a", "b"]);
        assert!(
            b.contents.get(&OsString::from("f0")).is_some()
                && b.contents.get(&OsString::from("f1")).is_some(),
            "the folder in focus comes with its files: {:?}",
            (&b.contents)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            b.num_descendants, 6,
            "c, f0, f1, then c's file, d and its file"
        );
        assert_eq!(folder(&tree, &["a", "b", "c"]).sizes.disk, 1100);
        assert_eq!(
            folder(&tree, &["a", "b", "c", "d"]).sizes.disk,
            1000,
            "the frontier under the focus, rolled up"
        );
        assert!(folder(&tree, &["a", "b", "c", "d"]).contents.is_empty());
        // Elsewhere the cap of 1 holds: `x/y` is the frontier, `x/y/z` rolled into it.
        assert_eq!(folder(&tree, &["x", "y"]).sizes.disk, 55);
        assert!(folder(&tree, &["x", "y"]).contents.is_empty());
        assert!(
            folder(&tree, &["x"])
                .contents
                .get(&OsString::from("f0"))
                .is_none(),
            "files elsewhere are not sent"
        );
    }

    fn folder<'a>(tree: &'a FileTree, path: &[&str]) -> &'a Folder {
        let names: Vec<OsString> = path.iter().map(OsString::from).collect();
        match tree.get_current_folder().path(names) {
            Some(FileOrFolder::Folder(folder)) => folder,
            _ => panic!("{path:?} should be a folder"),
        }
    }

    #[test]
    fn an_outline_has_every_folder_with_running_sizes_and_no_files() {
        let root = PathBuf::from("/synthetic/root");
        let mut tree = FileTree::new(Folder::new(&root), root.clone());
        tree.add_summary(summary(&root, "", &["a"], &[]));
        tree.add_summary(summary(&root, "a", &["b"], &[100]));
        tree.add_summary(summary(&root, "a/b", &[], &[50, 25]));

        assert_eq!(tree.get_total_size(), 175);
        let a = folder(&tree, &["a"]);
        assert_eq!(
            a.sizes.disk, 175,
            "a holds its own file and everything under b"
        );
        assert_eq!(
            a.contents.len(),
            1,
            "the subfolder is there; the file is not"
        );
        let b = folder(&tree, &["a", "b"]);
        assert_eq!(b.sizes.disk, 75);
        assert!(b.contents.is_empty(), "files are not part of the outline");

        // Descendants count files too, so the tile labels read right during the scan.
        assert_eq!(tree.get_total_descendants(), 5, "a, b and three files");
        assert_eq!(a.num_descendants, 4);
        assert_eq!(b.num_descendants, 2);
    }

    /// Rolling deep directories up into the frontier must lose nothing the view shows: the root's
    /// totals, and every folder above the frontier, agree with an outline built from everything.
    #[test]
    fn a_capped_outline_keeps_the_totals_it_shows() {
        use crate::scan::Outline;
        let root = PathBuf::from("/synthetic/root");
        // Directories at depths 0..=5, each with one subfolder and files of a known size.
        let chain = ["", "a", "a/b", "a/b/c", "a/b/c/d", "a/b/c/d/e"];
        let groups: Vec<_> = chain
            .iter()
            .enumerate()
            .map(|(depth, relative)| {
                let child = chain.get(depth + 1).map(|next| {
                    Path::new(next)
                        .file_name()
                        .expect("named")
                        .to_str()
                        .expect("utf8")
                });
                let subdirs: Vec<&str> = child.into_iter().collect();
                let files: Vec<u64> = vec![100 * (depth as u64 + 1)];
                (relative, subdirs, files)
            })
            .collect();

        let mut full = FileTree::new(Folder::new(&root), root.clone());
        let mut capped = FileTree::new(Folder::new(&root), root.clone());
        let mut outline = Outline::new(root.clone(), 2, usize::MAX);
        for (relative, subdirs, files) in &groups {
            let sizes: Vec<u64> = files.clone();
            let group = {
                let mut group = DirEntries::new(Arc::from(root.join(relative).as_path()));
                for name in subdirs {
                    group.push(
                        OsStr::new(name),
                        EntryMeta {
                            is_dir: true,
                            ..EntryMeta::default()
                        },
                    );
                }
                for (index, size) in sizes.iter().enumerate() {
                    group.push(
                        OsStr::new(&format!("f{index}")),
                        EntryMeta {
                            size: *size,
                            inode: 1 + index as u64,
                            links: 1,
                            ..EntryMeta::default()
                        },
                    );
                }
                group
            };
            full.add_summary(DirSummary::of(&group));
            assert!(outline.add(&group).is_none(), "no batch until asked");
        }
        let summaries = outline.finish();
        assert_eq!(
            summaries.len(),
            4,
            "depths 0, 1 and 2 as they are, plus one frontier folder at depth 3 for the rest"
        );
        for summary in summaries {
            capped.add_summary(summary);
        }

        assert_eq!(capped.get_total_size(), full.get_total_size());
        assert_eq!(capped.get_total_descendants(), full.get_total_descendants());
        for shown in ["a", "a/b", "a/b/c"] {
            let names: Vec<OsString> = shown.split('/').map(OsString::from).collect();
            let want = folder(&full, &shown.split('/').collect::<Vec<_>>());
            let Some(FileOrFolder::Folder(got)) = capped.get_current_folder().path(names) else {
                panic!("{shown} should exist in the capped outline")
            };
            assert_eq!(got.sizes, want.sizes, "{shown} size");
            assert_eq!(
                got.num_descendants, want.num_descendants,
                "{shown} descendants"
            );
        }
        let frontier = folder(&capped, &["a", "b", "c"]);
        assert!(
            frontier.contents.is_empty(),
            "below the frontier nothing is known until the scan completes"
        );
    }

    #[test]
    fn the_finished_tree_keeps_navigation_that_still_resolves() {
        let root = PathBuf::from("/synthetic/root");
        let mut outline = FileTree::new(Folder::new(&root), root.clone());
        outline.add_summary(summary(&root, "", &["a"], &[]));
        outline.add_summary(summary(&root, "a", &[], &[1]));
        outline.enter_folder(OsStr::new("a"));

        let mut full = FileTree::new(Folder::new(&root), root.clone());
        let mut group = DirEntries::new(Arc::from(root.as_path()));
        group.push(
            OsStr::new("a"),
            EntryMeta {
                is_dir: true,
                ..EntryMeta::default()
            },
        );
        full.add_dir_entries(group);
        full.adopt_navigation_from(&outline);
        assert_eq!(full.current_folder_names, vec![OsString::from("a")]);

        let mut unrelated = FileTree::new(Folder::new(&root), root.clone());
        unrelated.adopt_navigation_from(&outline);
        assert!(
            unrelated.current_folder_names.is_empty(),
            "a folder that does not exist here falls back to the root"
        );
    }
}

fn tree_of(files: &[(&str, u128)]) -> FileTree {
    let mut folder = Folder::default();
    for (path, size) in files {
        folder.add_file(&PathBuf::from(path), *size);
    }
    FileTree::new(folder, PathBuf::from("/nonexistent/graft_root"))
}

fn folder_at<'a>(tree: &'a FileTree, path: &[&str]) -> &'a Folder {
    if path.is_empty() {
        return tree.get_current_folder();
    }
    match tree
        .get_current_folder()
        .path(path.iter().map(OsString::from).collect::<Vec<_>>())
    {
        Some(FileOrFolder::Folder(folder)) => folder,
        _ => panic!("no folder at {path:?}"),
    }
}

#[test]
fn graft_replaces_a_folder_and_corrects_every_ancestor() {
    let mut tree = tree_of(&[
        ("a/b/old1", 100),
        ("a/b/old2", 50),
        ("a/other", 7),
        ("top", 3),
    ]);
    // The folder as it now is on disk: one file gone, one grown, one new.
    let rescanned = tree_of(&[("old1", 400), ("new/deep", 10)]);
    let old = tree.graft(&["a".into(), "b".into()], rescanned);
    assert_eq!(old.map(|folder| folder.sizes.disk), Some(150));

    // `add_file` counts files alone as descendants, not the folders made on the way to them.
    let b = folder_at(&tree, &["a", "b"]);
    assert_eq!((b.sizes.disk, b.num_descendants), (410, 2));
    let a = folder_at(&tree, &["a"]);
    assert_eq!((a.sizes.disk, a.num_descendants), (417, 3));
    let root = folder_at(&tree, &[]);
    assert_eq!((root.sizes.disk, root.num_descendants), (420, 4));
}

#[test]
fn graft_of_a_folder_no_longer_in_the_tree_changes_nothing() {
    let mut tree = tree_of(&[("a/file", 5)]);
    assert!(tree.graft(&["gone".into()], tree_of(&[("x", 1)])).is_none());
    assert!(
        tree.graft(&["a".into(), "file".into()], tree_of(&[("x", 1)]))
            .is_none()
    );
    assert_eq!(tree.get_total_size(), 5);
}

#[test]
fn graft_at_the_root_replaces_the_tree_but_keeps_where_the_user_is() {
    let mut tree = tree_of(&[("a/b/file", 5)]);
    tree.enter_folder("a".as_ref());
    tree.space_freed = crate::model::Sizes::new(9, 9);
    tree.graft(&[], tree_of(&[("a/c", 20)]));
    assert_eq!(tree.get_total_size(), 20);
    assert_eq!(tree.current_folder_names, vec![OsString::from("a")]);
    assert_eq!(tree.space_freed, crate::model::Sizes::new(9, 9));
}

#[test]
fn a_removed_path_leaves_the_current_folder_missing() {
    let mut tree = tree_of(&[("a/b/file", 5), ("c", 1)]);
    tree.enter_folder("a".as_ref());
    tree.enter_folder("b".as_ref());
    assert!(tree.remove_path(&["a".into()]));
    assert!(!tree.remove_path(&["a".into()]));
    assert_eq!(tree.get_total_size(), 1);
    assert!(!tree.current_folder_exists());
}

#[test]
fn found_small_files_are_charged_once_and_only_to_the_files_they_name() {
    use crate::scan::Found;
    use ::std::sync::Arc;
    let mut tree = tree_of(&[("a/one", 8192), ("b/copy", 8192), ("b/other", 4096)]);
    let root = tree.path_in_filesystem.clone();
    let found = |dir: &str, name: &str, size: u64| Found {
        dir: Arc::from(root.join(dir).as_path()),
        files: vec![crate::scan::FoundFile {
            name: OsString::from(name),
            sizes: crate::model::Sizes::new(u128::from(size), u128::from(size)),
            identity: 42,
        }],
    };
    // The first sighting of the blocks keeps them; the second gives them back.
    assert_eq!(
        tree.apply_found(&[found("a", "one", 8192)]),
        0,
        "nothing to take back yet"
    );
    assert_eq!(tree.get_total_size(), 20480);
    assert_eq!(tree.apply_found(&[found("b", "copy", 8192)]), 1);
    assert_eq!(tree.get_total_size(), 12288);
    // Each folder counts the blocks once: both still hold them, only their common parent had
    // counted them twice.
    assert_eq!(folder_at(&tree, &["b"]).sizes.disk, 12288);
    assert_eq!(folder_at(&tree, &["a"]).sizes.disk, 8192);
    // Gone since, or changed size: left alone.
    assert_eq!(tree.apply_found(&[found("b", "deleted", 8192)]), 0);
    assert_eq!(tree.apply_found(&[found("b", "other", 9999)]), 0);
    assert_eq!(tree.apply_found(&[found("nowhere", "x", 1)]), 0);
    assert_eq!(tree.get_total_size(), 12288);
}

#[test]
fn expanding_an_archive_and_refining_its_blocks_commute() {
    use crate::model::Sizes;
    use crate::scan::{EntryMeta, Found, FoundFile};

    let root = Path::new("/nonexistent/archive_refine");
    let meta = EntryMeta {
        size: 8192,
        apparent: 6262,
        links: 1,
        ..EntryMeta::default()
    };
    let sizes = Sizes::of(meta.size, meta.apparent);
    let members = [crate::archive::Member::for_test(&["item"], 6000, false)];
    // Expand neither, either or both copies before the extent worker reports.
    for before in 0..=3 {
        let mut tree = FileTree::new(Folder::default(), root);
        let mut found = Vec::new();
        for (index, folder) in ["a", "b", "c"].iter().enumerate() {
            let dir = root.join(folder);
            let file = dir.join("copy.zip");
            if index == 2 {
                // A real directory of the same name and sizes is no longer this file.
                tree.add_entry(meta, &file.join("other"));
            } else {
                tree.add_entry(meta, &file);
                if before & (1 << index) != 0 {
                    assert!(tree.expand_archive(&Path::new(folder).join("copy.zip"), &members));
                }
            }
            found.push(Found {
                dir: dir.into(),
                files: vec![FoundFile {
                    name: "copy.zip".into(),
                    sizes,
                    identity: 42,
                }],
            });
        }
        assert_eq!(tree.apply_found(&found), 1);
        for (index, folder) in ["a", "b"].iter().enumerate() {
            if before & (1 << index) == 0 {
                assert!(tree.expand_archive(&Path::new(folder).join("copy.zip"), &members));
            }
            assert_eq!(folder_at(&tree, &[folder, "copy.zip"]).sizes, sizes);
            assert!(tree.needs_recount(&[OsString::from(folder)]));
        }
        assert!(!tree.needs_recount(&["c".into()]));
        assert_eq!(tree.total_sizes(), sizes + sizes);
    }
}

/// What every entry of every folder costs: two sizes must not make it grow. Sixteen bytes on
/// 32-bit targets as well (i686 and armv7, run under QEMU on 2026-10-04).
#[test]
fn a_tree_entry_holds_both_sizes_in_sixteen_bytes() {
    assert_eq!(::std::mem::size_of::<FileOrFolder>(), 16);
}

#[test]
fn both_sizes_are_exact_however_far_apart() {
    use crate::model::File;
    for (disk, apparent) in [
        (4096, 1),
        (0, 0),
        (4096, 4096),
        // Sparse: a 64 MiB file with 1 MiB written.
        (1 << 20, 64 << 20),
        // Further apart than an `i32` of bytes: lastlog, a compressed disk image.
        (0, 1_200_000_000_000),
        (5_000_000_000, 1),
        (u64::MAX, 0),
        (0, u64::MAX),
    ] {
        let file = File::new(disk, apparent);
        assert_eq!((file.disk(), file.apparent()), (disk, apparent));
    }
}

#[test]
fn a_whole_rescan_does_not_count_earlier_frees_against_the_volume_again() {
    use crate::model::Sizes;
    let mut tree = tree_of(&[("big", 1000), ("small", 10)]);
    tree.volume_used = Some(1010);
    tree.delete_file(&crate::FileToDelete {
        inside_archive: false,
        inside_snapshot: false,
        scanned_file: None,
        scanned_inode: 0,
        scanned_device: 0,
        identity: None,
        path_in_filesystem: tree.path_in_filesystem.clone(),
        path_to_file: vec![OsString::from("big")],
        file_type: crate::tiles::FileType::File,
        num_descendants: None,
        size: 1000,
        sizes: Sizes::new(1000, 1000),
    });
    tree.note_freed(Sizes::new(1000, 1000));
    assert_eq!(tree.outside_scan(), Some(0));

    // Scanned again: the volume is measured after the delete, and the file is not in the tree.
    let mut rescanned = tree_of(&[("small", 10)]);
    rescanned.volume_used = Some(10);
    tree.graft(&[], rescanned);
    assert_eq!(tree.outside_scan(), Some(0), "not -1000");
    assert_eq!(
        tree.space_freed,
        Sizes::new(1000, 1000),
        "the session's total carries over"
    );
}

/// The root of a network share, as `canonicalize` names it (`\\?\UNC\server\share`, no
/// separator after the prefix), scanned: every directory under it lands in its own folder,
/// not in a folder named `\` — which, on a mapped drive, held the whole scan while every
/// real folder showed as empty. The tree gives its root the separator, and strips one that a
/// walker's paths leave in front of a name.
#[cfg(windows)]
#[test]
fn a_share_root_without_its_separator_still_places_every_directory() {
    use ::std::path::Path;
    use ::std::sync::Arc;

    use crate::EntryMeta;
    use crate::scan::DirEntries;

    let bare = PathBuf::from(r"\\?\UNC\server\share");
    let mut tree = FileTree::new(Folder::new(&bare), bare.clone());
    assert_eq!(tree.path_in_filesystem, Path::new(r"\\?\UNC\server\share\"));

    let file = |size| crate::scan::EntryMeta {
        size,
        apparent: size,
        links: 1,
        ..crate::scan::EntryMeta::default()
    };
    // The walker names its directories from the bare root: the root itself, then `sub`.
    let mut root = DirEntries::new(Arc::from(bare.as_path()));
    root.push(
        OsString::from("sub").as_os_str(),
        EntryMeta {
            is_dir: true,
            ..EntryMeta::default()
        },
    );
    root.push(OsString::from("top.txt").as_os_str(), file(10));
    tree.add_dir_entries(root);
    let mut sub = DirEntries::new(Arc::from(bare.join("sub").as_path()));
    sub.push(OsString::from("inner.txt").as_os_str(), file(100));
    tree.add_dir_entries(sub);

    let top = tree.get_current_folder();
    assert!(
        top.contents.get(&OsString::from(r"\")).is_none(),
        "no folder named by the separator"
    );
    assert_eq!(top.sizes.disk, 110);
    assert_eq!(folder_at(&tree, &["sub"]).sizes.disk, 100);
    assert_eq!(tree.get_total_descendants(), 3);
}

/// A scan that counted more than the volume holds saw shared blocks in full: a snapshot's with
/// the live file's over the network, hard links a walker could not count. The excess is
/// reported, and nothing is "outside the scan" then.
#[test]
fn what_the_scan_counted_beyond_the_volume_is_reported() {
    let mut tree = tree_of(&[("live", 600), ("#snapshot/hourly/live", 600)]);
    tree.volume_used = Some(700);
    assert_eq!(tree.counted_beyond_volume(), Some(500));
    assert_eq!(tree.outside_scan(), Some(0));
    tree.volume_used = Some(1300);
    assert_eq!(tree.counted_beyond_volume(), None);
    assert_eq!(tree.outside_scan(), Some(100));
    tree.volume_used = None;
    assert_eq!(tree.counted_beyond_volume(), None);
}

/// On a share the volume is the server's: what of it the scan did not find is the server's
/// other shares, said nowhere; what the scan counted beyond it is still said.
#[test]
fn on_a_share_the_rest_of_the_volume_is_not_called_missed() {
    let mut tree = tree_of(&[("live", 600)]);
    tree.on_network = true;
    tree.volume_used = Some(5000);
    assert_eq!(tree.outside_scan(), None);
    tree.volume_used = Some(100);
    assert_eq!(tree.counted_beyond_volume(), Some(500));
}

/// Archives are noted by name as the tree is built, and one expanded becomes a folder of its
/// entries at their sizes in it, the folder keeping the file's size: nothing above it changes
/// but the count of entries.
#[test]
fn an_archive_is_noted_and_expanded_into_its_entries() {
    let root = PathBuf::from("/nonexistent/archive_root");
    let mut tree = FileTree::new(Folder::new(&root), root.clone());
    let file = |size| crate::scan::EntryMeta {
        size,
        apparent: size,
        ..crate::scan::EntryMeta::default()
    };
    tree.add_entry(file(1000), &root.join("libs").join("app.JAR"));
    tree.add_entry(file(50), &root.join("libs").join("notes.txt"));
    tree.add_entry(file(70), &root.join("top.zip"));
    let mut noted = tree.archives().to_vec();
    noted.sort();
    assert_eq!(
        noted,
        [
            PathBuf::from("libs").join("app.JAR"),
            PathBuf::from("top.zip")
        ]
    );
    let total = tree.get_total_size();
    let descendants = tree.get_total_descendants();
    let member = |path: &[&str], compressed, is_dir| {
        crate::archive::Member::for_test(path, compressed, is_dir)
    };
    let members = [
        member(&["META-INF"], 0, true),
        member(&["META-INF", "MANIFEST.MF"], 40, false),
        member(&["com", "a", "Main.class"], 900, false),
    ];
    assert!(tree.expand_archive(&PathBuf::from("libs").join("app.JAR"), &members));
    assert_eq!(tree.get_total_size(), total, "sizes unchanged");
    assert!(tree.get_total_descendants() > descendants, "more entries");
    let archive = folder_at(&tree, &["libs", "app.JAR"]);
    assert_eq!(archive.sizes.disk, 1000, "the file's size, headers and all");
    let class = folder_at(&tree, &["libs", "app.JAR", "com", "a"]);
    assert_eq!(class.sizes.disk, 900);
    assert!(
        !tree.expand_archive(&PathBuf::from("libs").join("app.JAR"), &members),
        "a folder already"
    );
    assert!(!tree.expand_archive(&PathBuf::from("gone.zip"), &members));
}

/// A rescan's archives replace those noted under its folder, under the folder's path.
#[test]
fn a_grafted_folder_brings_its_archives() {
    let root = PathBuf::from("/nonexistent/archive_graft");
    let mut tree = FileTree::new(Folder::new(&root), root.clone());
    let file = crate::scan::EntryMeta {
        size: 10,
        apparent: 10,
        ..crate::scan::EntryMeta::default()
    };
    tree.add_entry(file, &root.join("a").join("old.zip"));
    tree.add_entry(file, &root.join("b").join("kept.whl"));
    let sub = root.join("a");
    let mut rescanned = FileTree::new(Folder::new(&sub), sub.clone());
    rescanned.add_entry(file, &sub.join("new.zip"));
    tree.graft(&[OsString::from("a")], rescanned)
        .expect("grafted");
    let mut noted = tree.archives().to_vec();
    noted.sort();
    assert_eq!(
        noted,
        [
            PathBuf::from("a").join("new.zip"),
            PathBuf::from("b").join("kept.whl")
        ]
    );
}

#[test]
fn a_removed_folder_cannot_leave_pending_archives_or_bring_them_back() {
    let root = PathBuf::from("/nonexistent/archive_pending");
    let mut tree = FileTree::new(Folder::new(&root), root.clone());
    let file = crate::scan::EntryMeta::default();
    let sub = root.join("a");
    tree.add_entry(file, &sub.join("old.zip"));
    tree.add_entry(file, &root.join("kept.zip"));
    let path = [OsString::from("a")];
    assert!(tree.remove_path(&path));
    assert_eq!(tree.archives(), [PathBuf::from("kept.zip")]);
    let mut late = FileTree::new(Folder::new(&sub), sub.clone());
    late.add_entry(file, &sub.join("new.zip"));
    assert!(tree.graft(&path, late).is_none());
    assert_eq!(tree.archives(), [PathBuf::from("kept.zip")]);
}

#[test]
fn removing_many_paths_only_drops_their_own_pending_archives() {
    let root = Path::new("/nonexistent/archive_batch");
    let mut tree = FileTree::new(Folder::default(), root);
    let meta = crate::scan::EntryMeta::default();
    for folder in ["a", "a!", "a.zip", "aa"] {
        for n in 0..1024 {
            tree.add_entry(meta, &root.join(folder).join(format!("{n}.zip")));
        }
    }
    for n in 0..1024 {
        assert!(tree.remove_path(&["a.zip".into(), format!("{n}.zip").into()]));
    }
    // An expanded archive can replace a real folder before the pending paths are
    // handed off. Even its same-named members must not enter the disk reader.
    assert!(tree.remove_path(&["a.zip".into()]));
    tree.add_entry(meta, &root.join("a.zip"));
    let member = crate::archive::Member::for_test(&["0.zip"], 10, false);
    assert!(tree.expand_archive(Path::new("a.zip"), &[member]));
    assert!(tree.remove_path(&["a".into()]));
    let pending: std::collections::HashSet<_> = tree.take_archives().into_iter().collect();
    assert!(tree.archives().is_empty());
    assert_eq!(pending.len(), 2048);
    for folder in ["a!", "aa"] {
        for n in 0..1024 {
            assert!(pending.contains(&Path::new(folder).join(format!("{n}.zip"))));
        }
    }
}

/// A zip that names `a` a file and also holds `a/b`, in either order, or names an entry twice,
/// is shown, not the end of the program: the first of a name kept, a file where a folder is
/// left out, and the counts those of what is shown.
#[test]
fn an_archive_naming_a_file_and_a_folder_alike_is_shown() {
    let root = PathBuf::from("/nonexistent/archive_clash");
    let mut tree = FileTree::new(Folder::new(&root), root.clone());
    tree.add_entry(
        crate::scan::EntryMeta {
            size: 500,
            apparent: 500,
            ..crate::scan::EntryMeta::default()
        },
        &root.join("odd.zip"),
    );
    let member = |path: &[&str], compressed, is_dir| {
        crate::archive::Member::for_test(path, compressed, is_dir)
    };
    let members = [
        member(&["a"], 10, false),
        member(&["a", "b"], 20, false),
        member(&["c", "d"], 30, false),
        member(&["c"], 40, false),
        member(&["e"], 50, false),
        member(&["e"], 60, false),
        member(&["f"], 0, true),
        member(&["f"], 70, false),
    ];
    let descendants = tree.get_total_descendants();
    assert!(tree.expand_archive(::std::path::Path::new("odd.zip"), &members));
    let archive = folder_at(&tree, &["odd.zip"]);
    assert_eq!(archive.sizes.disk, 500, "the file's size");
    assert_eq!(folder_at(&tree, &["odd.zip", "a"]).sizes.disk, 20);
    assert_eq!(folder_at(&tree, &["odd.zip", "c"]).sizes.disk, 30);
    assert!(matches!(
        archive.contents.get(::std::ffi::OsStr::new("e")),
        Some(entry @ FileOrFolder::File(_)) if entry.sizes().disk == 50
    ));
    assert!(matches!(
        archive.contents.get(::std::ffi::OsStr::new("f")),
        Some(FileOrFolder::Folder(_))
    ));
    // a/b, c/d, e and f: four entries.
    assert_eq!(tree.get_total_descendants(), descendants + 4);
}

/// Property tests (docs/verification.md) of what the tree makes of names and links that no
/// filesystem fixture covers in every order.
mod properties {
    use ::proptest::prelude::*;
    use ::std::collections::{BTreeMap, HashMap, HashSet};
    use ::std::ffi::{OsStr, OsString};
    use ::std::path::{Path, PathBuf};
    use ::std::sync::Arc;

    use super::folder_at;
    use crate::archive::Member;
    use crate::model::{FileOrFolder, FileTree, Folder};
    use crate::scan::{DirEntries, EntryMeta};

    /// A path of one to four names from three, so that paths meet, nest and repeat.
    fn path() -> impl Strategy<Value = Vec<&'static str>> {
        prop::collection::vec(prop::sample::select(vec!["a", "b", "c"]), 1..5)
    }

    /// Every entry below `folder` by its path: a file's size, `None` for a folder.
    fn entries(folder: &Folder, at: &Path, out: &mut BTreeMap<PathBuf, Option<u128>>) {
        for (name, entry) in folder.contents.iter() {
            let path = at.join(name);
            match entry {
                FileOrFolder::File(file) => {
                    out.insert(path, Some(file.sizes().disk));
                }
                FileOrFolder::Folder(folder) => {
                    entries(folder, &path, out);
                    out.insert(path, None);
                }
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// An archive's tree is what its index says, by the plain statement of the rule: every
        /// prefix of a path is a folder, a file is there unless its path is a folder's, the
        /// first of a name wins, and what is counted is what the index lists and is shown.
        #[test]
        fn an_archive_is_expanded_as_its_index_lists_it(
            listed in prop::collection::vec((path(), 1u64..100, any::<bool>()), 0..24),
        ) {
            let mut folders: HashSet<PathBuf> = HashSet::new();
            for (path, _, is_dir) in &listed {
                let depth = path.len() - usize::from(!is_dir);
                folders.extend((1..=depth).map(|len| path[..len].iter().collect::<PathBuf>()));
            }
            let mut expected: BTreeMap<PathBuf, Option<u128>> =
                folders.iter().map(|folder| (folder.clone(), None)).collect();
            let mut counted: HashSet<PathBuf> = HashSet::new();
            for (path, size, is_dir) in &listed {
                let path: PathBuf = path.iter().collect();
                if *is_dir || !folders.contains(&path) {
                    counted.insert(path.clone());
                    expected.entry(path).or_insert(Some(u128::from(*size)));
                }
            }

            let root = PathBuf::from("/nonexistent/archive_property");
            let mut tree = FileTree::new(Folder::new(&root), &root);
            let file = EntryMeta { size: 500, apparent: 500, ..EntryMeta::default() };
            tree.add_entry(file, &root.join("in").join("x.zip"));
            let before = tree.get_total_descendants();
            let members: Vec<Member> = listed
                .iter()
                .map(|(path, size, is_dir)| Member::for_test(path, *size, *is_dir))
                .collect();
            prop_assert!(tree.expand_archive(&Path::new("in").join("x.zip"), &members));
            let mut got = BTreeMap::new();
            entries(folder_at(&tree, &["in", "x.zip"]), Path::new(""), &mut got);
            prop_assert_eq!(got, expected);
            prop_assert_eq!(tree.get_total_descendants(), before + counted.len() as u64);
            prop_assert_eq!(tree.get_total_size(), 500);
        }

        /// A folder's size is the space of the distinct files with a name below it: the whole of
        /// what the hard-link ledger is for, against sets of inodes, one a folder, that know
        /// nothing of depths, chains or the switch to an index at 32 folders.
        #[test]
        fn a_folder_holds_each_linked_file_once(
            links in prop::collection::vec((path(), 0u64..6), 0..300),
            deferred in any::<bool>(),
        ) {
            let root = PathBuf::from("/nonexistent/links_property");
            let mut tree = if deferred {
                FileTree::deferring_shared_blocks(Folder::new(&root), root.clone())
            } else {
                FileTree::new(Folder::new(&root), &root)
            };
            let mut under: HashMap<PathBuf, HashSet<u64>> = HashMap::new();
            for (index, (dir, inode)) in links.iter().enumerate() {
                let dir: PathBuf = dir.iter().collect();
                let mut listing = DirEntries::new(Arc::from(root.join(&dir).as_path()));
                // Each file a size of its own and a power of two, so that no wrong set of files
                // adds up to the right size.
                let meta = EntryMeta {
                    size: 1 << inode,
                    apparent: 1 << inode,
                    inode: *inode,
                    links: 200,
                    ..EntryMeta::default()
                };
                listing.push(OsStr::new(&format!("file{index}")), meta);
                tree.add_dir_entries(listing);
                for above in dir.ancestors() {
                    under.entry(above.to_path_buf()).or_default().insert(*inode);
                }
            }
            tree.replay_deferred();
            for (folder, inodes) in under {
                let names: Vec<OsString> = folder.iter().map(OsStr::to_os_string).collect();
                let size = tree.get_current_folder().folder_at(&names).map(|f| f.sizes.disk);
                let expected: u128 = inodes.iter().map(|inode| 1u128 << inode).sum();
                prop_assert_eq!(size, Some(expected), "{}", folder.display());
            }
        }
    }
}

#[test]
fn hard_links_are_scoped_to_their_device_including_merge_and_fill() {
    use crate::scan::{DirEntries, EntryMeta, Unlisted};
    use std::sync::Arc;
    for second in [8192, 12288] {
        for reverse in [false, true] {
            for mode in ["inline", "deferred", "fill"] {
                let mut tree = tree_of(&[]);
                let mut volumes = [("a", 11, 8192), ("b", 22, second)];
                if reverse {
                    volumes.reverse();
                }
                for (name, device, size) in volumes {
                    let root = tree.path_in_filesystem.clone();
                    let path = root.join(name);
                    let mut listing = DirEntries::new(Arc::from(path.as_path()));
                    listing.inode_space = Some(device);
                    listing.extent_space = 7; // As on two subvolumes of one filesystem.
                    for alias in ["one", "two"] {
                        listing.push(
                            alias.as_ref(),
                            EntryMeta {
                                inode: 377,
                                links: 2,
                                size,
                                apparent: size,
                                ..Default::default()
                            },
                        );
                    }
                    match mode {
                        "deferred" => {
                            let mut shard =
                                FileTree::deferring_shared_blocks(Folder::default(), root);
                            shard.add_dir_entries(listing);
                            tree.merge_from(shard);
                        }
                        "fill" => {
                            let mut saved = DirEntries::new(Arc::from(path.as_path()));
                            saved.unlisted = Unlisted {
                                size,
                                apparent: size,
                                count: 2,
                            };
                            tree.add_dir_entries(saved);
                            assert!(tree.fill(&path, &listing));
                        }
                        _ => tree.add_dir_entries(listing),
                    }
                }
                tree.replay_deferred();
                assert_eq!(tree.get_total_size(), 8192 + u128::from(second), "{mode}");
                assert_eq!(folder_at(&tree, &["b"]).sizes.disk, u128::from(second));
            }
        }
    }
}

#[test]
fn removing_aliases_keeps_every_unrelated_charge() {
    use crate::model::Sizes;
    use crate::scan::EntryMeta;
    for names in [2, 40] {
        let mut tree = tree_of(&[("a/other", 128), ("b/other", 256)]);
        let root = tree.path_in_filesystem.clone();
        let unrelated = tree.total_sizes();
        let charge = Sizes::of(8192, 5123);
        let meta = EntryMeta {
            inode: 77,
            links: names + 1,
            size: 8192,
            apparent: 5123,
            ..Default::default()
        };
        for i in 0..names {
            tree.add_entry(meta, &root.join(format!("a/link{i}")));
        }
        tree.add_entry(meta, &root.join("b/link"));
        // A walker may skip link tracking outside selected subtrees.
        tree.add_entry(EntryMeta { links: 1, ..meta }, &root.join("untracked"));
        assert!(tree.remove_path(&["untracked".into()]));
        assert_eq!(tree.total_sizes(), unrelated + charge);
        for i in 0..names {
            assert!(tree.remove_path(&["a".into(), format!("link{i}").into()]));
            assert_eq!(tree.total_sizes(), unrelated + charge);
            let remaining = if i + 1 == names { 0 } else { charge.disk };
            assert_eq!(folder_at(&tree, &["a"]).sizes.disk, 128 + remaining);
        }
        assert!(tree.remove_path(&["b".into(), "link".into()]));
        assert_eq!(tree.total_sizes(), unrelated);
        assert_eq!(tree.hard_linked_files(), 0);
        assert_eq!(folder_at(&tree, &["b"]).sizes.disk, 256);
    }
}

#[test]
fn one_missing_extent_probe_does_not_split_a_hard_link() {
    use crate::model::Sizes;
    use crate::scan::{DirEntries, EntryMeta};
    use std::sync::Arc;
    for deferred in [false, true] {
        for extents in [[0, 77], [77, 0]] {
            let mut tree = tree_of(&[]);
            for (name, shared_extent) in ["a", "b"].into_iter().zip(extents) {
                let root = tree.path_in_filesystem.clone();
                let mut listing = DirEntries::new(Arc::from(root.join(name)));
                listing.push(
                    "file".as_ref(),
                    EntryMeta {
                        size: 8192,
                        apparent: 6400,
                        inode: 42,
                        links: 2,
                        shared_extent,
                        ..Default::default()
                    },
                );
                if deferred {
                    let mut shard = FileTree::deferring_shared_blocks(Folder::default(), root);
                    shard.add_dir_entries(listing);
                    tree.merge_from(shard);
                } else {
                    tree.add_dir_entries(listing);
                }
            }
            tree.replay_deferred();
            let once = Sizes::of(8192, 6400);
            assert_eq!(tree.total_sizes(), once);
            assert_eq!(tree.hard_linked_files(), 1);
            for name in ["a", "b"] {
                assert_eq!(folder_at(&tree, &[name]).sizes, once);
            }
        }
    }
}

#[test]
fn a_late_extent_probe_reconciles_the_alias_and_the_clone_in_every_folder() {
    use crate::model::Sizes;
    use crate::scan::{DirEntries, EntryMeta};
    use std::sync::Arc;
    for deferred in [false, true] {
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let mut tree = tree_of(&[]);
            for index in order {
                let root = tree.path_in_filesystem.clone();
                let (folder, inode, links, shared_extent) =
                    [("a/first", 1, 2, 0), ("b", 1, 2, 77), ("a/clone", 2, 1, 77)][index];
                let mut listing = DirEntries::new(Arc::from(root.join(folder)));
                listing.inode_space = Some(1);
                listing.push(
                    "file".as_ref(),
                    EntryMeta {
                        size: 131_072,
                        apparent: 130_000,
                        inode,
                        links,
                        shared_extent,
                        ..Default::default()
                    },
                );
                if deferred {
                    let mut shard = FileTree::deferring_shared_blocks(Folder::default(), root);
                    shard.add_dir_entries(listing);
                    tree.merge_from(shard);
                } else {
                    tree.add_dir_entries(listing);
                }
            }
            tree.replay_deferred();
            let once = Sizes::of(131_072, 130_000);
            assert_eq!(tree.total_sizes(), once, "deferred={deferred}, {order:?}");
            for path in [&["a"][..], &["b"], &["a", "first"], &["a", "clone"]] {
                assert_eq!(folder_at(&tree, path).sizes, once, "{path:?} {order:?}");
            }
        }
    }
}

#[test]
fn a_late_probe_refunds_only_the_length_originally_charged() {
    let mut tree = tree_of(&[]);
    let root = tree.path_in_filesystem.clone();
    for (name, inode, links, shared_extent, apparent) in [
        ("a/first", 1, 2, 0, 131_072),
        ("a/clone", 2, 1, 77, 128 << 20),
        ("b/name", 1, 2, 77, 128 << 20),
    ] {
        tree.add_entry(
            crate::EntryMeta {
                inode,
                links,
                shared_extent,
                apparent,
                size: 131_072,
                ..Default::default()
            },
            &root.join(name),
        );
    }
    let expected = crate::model::Sizes::of(131_072, 131_072 + (128 << 20));
    assert_eq!(tree.total_sizes(), expected);
    assert_eq!(folder_at(&tree, &["a"]).sizes, expected);
}

#[test]
fn shared_runs_count_each_logical_length_once_in_every_order() {
    use crate::model::Sizes;
    use crate::scan::{DirEntries, EntryMeta, Found, FoundFile};
    use std::sync::Arc;
    let long = 128 << 20;
    for mode in ["inline", "deferred", "refined"] {
        for reverse in [false, true] {
            let mut tree = tree_of(&[]);
            let mut files = [("a", 8192), ("b", long), ("c", long)];
            if reverse {
                files.reverse();
            }
            let mut findings = Vec::new();
            for (dir, apparent) in files {
                let root = tree.path_in_filesystem.clone();
                let path: Arc<Path> = Arc::from(root.join(dir));
                let mut listing = DirEntries::new(path.clone());
                listing.push(
                    "copy".as_ref(),
                    EntryMeta {
                        size: 8192,
                        apparent,
                        shared_extent: if mode == "refined" { 0 } else { 123 },
                        ..Default::default()
                    },
                );
                if mode == "deferred" {
                    let mut shard = FileTree::deferring_shared_blocks(Folder::default(), root);
                    shard.add_dir_entries(listing);
                    tree.merge_from(shard);
                } else {
                    tree.add_dir_entries(listing);
                }
                findings.push(Found {
                    dir: path,
                    files: vec![FoundFile {
                        name: "copy".into(),
                        sizes: Sizes::of(8192, apparent),
                        identity: 123,
                    }],
                });
            }
            tree.replay_deferred();
            if mode == "refined" {
                assert_eq!(tree.apply_found(&findings), 2);
            }
            assert_eq!(tree.total_sizes(), Sizes::of(8192, 8192 + long), "{mode}");
            assert_eq!(folder_at(&tree, &["b"]).sizes, Sizes::of(8192, long));
        }
    }
}

#[test]
fn failed_fill_preserves_estimate_and_reports_issues_until_a_complete_retry() {
    use crate::scan::{DirEntries, EntryMeta, Unlisted};
    use std::sync::Arc;
    for partial in [true, false] {
        let mut tree = tree_of(&[]);
        let path = tree.path_in_filesystem.join("trimmed");
        let mut saved = DirEntries::new(Arc::from(path.as_path()));
        saved.unlisted = Unlisted {
            size: 393_216,
            apparent: 393_216,
            count: 2,
        };
        tree.add_dir_entries(saved);
        let mut listing = DirEntries::new(Arc::from(path.as_path()));
        let item = EntryMeta {
            size: 131_072,
            apparent: 131_072,
            ..Default::default()
        };
        if partial {
            listing.push("one".as_ref(), item);
        }
        listing.fail("stat", None, "listing failed");
        assert!(tree.fill(&path, &listing));
        assert_eq!(tree.get_total_size(), 393_216);
        assert_eq!(tree.failed_to_read, 1);
        assert_eq!(tree.issues.total(), 1);
        assert_eq!(tree.unfilled_folders(), std::slice::from_ref(&path));
        assert!(!folder_at(&tree, &["trimmed"]).fully_listed());
        let mut complete = DirEntries::new(Arc::from(path.as_path()));
        complete.push("one".as_ref(), item);
        complete.push("two".as_ref(), item);
        assert!(tree.fill(&path, &complete));
        assert_eq!(tree.get_total_size(), 262_144);
        assert!(tree.unfilled_folders().is_empty());
        assert!(folder_at(&tree, &["trimmed"]).fully_listed());
        assert!(!tree.fill(&path, &complete));
    }
}
