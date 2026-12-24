use super::*;
use std::process::Command;

#[test]
fn the_root_volume_has_a_stable_identity() {
    let root = Path::new("/");
    let first = volume_uuid(root).expect("the startup volume has a UUID");
    assert_eq!(volume_uuid(root), Some(first));
    assert_ne!(first, [0; 16]);
}

#[test]
fn a_folder_records_the_volume_it_lives_on() {
    let root = std::env::temp_dir().canonicalize().unwrap();
    let first = cache_volumes(&root).expect("the temporary folder's volume has an identity");
    assert_eq!(first, cache_volumes(&root).unwrap());
    assert!(
        first
            .iter()
            .any(|mount| mount.point == root && mount.uuid != [0; 16])
    );
}
#[test]
#[ignore = "measures native mount identity collection without scanning files"]
fn mount_manifest_cost() {
    use std::time::Instant;
    for root in [Path::new("/"), Path::new("/usr"), Path::new("/Users")] {
        let mut elapsed = Vec::new();
        let mut count = 0;
        for _ in 0..21 {
            let start = Instant::now();
            let identity = cache_volumes(root).expect("the local volumes identify themselves");
            elapsed.push(start.elapsed());
            count = identity.len();
        }
        elapsed.remove(0);
        elapsed.sort();
        eprintln!(
            "{}: {} mounts, median {:.3} ms",
            root.display(),
            count,
            elapsed[10].as_secs_f64() * 1000.0
        );
    }
}

/// Two volumes at one path often both have root inode 2. Their persisted UUIDs must keep
/// the second from reusing the first's descendants. Run explicitly: this mounts test images.
#[test]
#[ignore = "creates and mounts two disposable HFS+ images with hdiutil"]
fn replacing_a_nested_volume_changes_the_cache_manifest() {
    use std::os::unix::fs::MetadataExt;

    let folder =
        std::env::temp_dir().join(format!("duscape-volume-replacement-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let mut image = Image {
        folder,
        mounted: false,
    };
    let scan_root = image.folder.join("scan");
    let point = scan_root.join("mounted");
    std::fs::create_dir_all(&point).unwrap();
    let cache = image.folder.join("cache");
    let key = crate::cache::Key::new(&scan_root, crate::ScanOptions::default());
    let mut manifests = Vec::new();
    let mut inodes = Vec::new();
    for name in ["first", "second"] {
        let file = image.folder.join(format!("{name}.dmg"));
        hdi(&[
            "create".as_ref(),
            "-size".as_ref(),
            "32m".as_ref(),
            "-fs".as_ref(),
            "HFS+".as_ref(),
            "-volname".as_ref(),
            name.as_ref(),
            file.as_os_str(),
        ]);
        hdi(&[
            "attach".as_ref(),
            "-nobrowse".as_ref(),
            "-mountpoint".as_ref(),
            point.as_os_str(),
            file.as_os_str(),
        ]);
        image.mounted = true;
        std::fs::write(point.join(format!("{name}.txt")), vec![7; 2 << 20]).unwrap();
        // Exercise the same preflight used before the native Trash API, without moving
        // anything into the user's Trash. Neither the mount nor its ancestor is safe to hand on.
        for target in [&point, &scan_root] {
            assert_eq!(
                libduscape::delete::check_trash_target(target)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::CrossesDevices
            );
        }
        assert!(libduscape::delete::check_trash_target(&point.join(format!("{name}.txt"))).is_ok());
        manifests.push(cache_volumes(&scan_root).expect("the volume identifies itself"));
        let now = crate::macos_stamp(&scan_root).expect("the host root has an FSEvents log");
        if name == "first" {
            record_scan(&scan_root, &cache, &key, now.clone());
            assert!(
                crate::macos_saved(&cache, &key, &now)
                    .unwrap()
                    .any(|listing| listing.iter().any(|(name, _)| name == "first.txt"))
            );
        } else {
            assert!(
                crate::cache::peek(&cache, &key).is_some(),
                "the old file still exists"
            );
            assert!(
                crate::macos_saved(&cache, &key, &now).is_none(),
                "a different disk must not display stale descendants"
            );
        }
        inodes.push(std::fs::metadata(&point).unwrap().ino());
        hdi(&["detach".as_ref(), point.as_os_str()]);
        image.mounted = false;
    }
    assert_eq!(
        inodes[0], inodes[1],
        "both roots deliberately collide by inode"
    );
    let nested = |manifest: &[crate::cache::MountedVolume]| {
        manifest
            .iter()
            .find(|entry| entry.point == point)
            .unwrap()
            .uuid
    };
    assert_ne!(nested(&manifests[0]), nested(&manifests[1]));
    let old = crate::cache::Stamp {
        mounts: manifests.remove(0),
        ..Default::default()
    };
    let new = crate::cache::Stamp {
        mounts: manifests.remove(0),
        ..old.clone()
    };
    assert!(!old.holds(&new));
}
struct Image {
    folder: PathBuf,
    mounted: bool,
}
impl Drop for Image {
    fn drop(&mut self) {
        if self.mounted {
            let _ = Command::new("hdiutil")
                .arg("detach")
                .arg(self.folder.join("scan/mounted"))
                .status();
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}
fn hdi(args: &[&std::ffi::OsStr]) {
    let output = Command::new("hdiutil")
        .args(args)
        .output()
        .expect("hdiutil");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
/// Write a real scan with the old volume's files, and wait for its recorder to publish it.
fn record_scan(root: &Path, dir: &Path, key: &crate::cache::Key, stamp: crate::cache::Stamp) {
    let focus = crate::Focus::default();
    let scan = crate::scan_directories(root, crate::ScanOptions::default(), &focus);
    let mut saw_file = false;
    let recorded = crate::cache::Recorder::new(scan, dir, key.clone(), stamp);
    for listing in recorded {
        saw_file |= listing.iter().any(|(name, _)| name == "first.txt");
    }
    assert!(saw_file, "the scan contains the first volume's descendants");
    for _ in 0..200 {
        if crate::cache::peek(dir, key).is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the recording did not finish");
}
