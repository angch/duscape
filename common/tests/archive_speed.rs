//! Archive construction on a worker versus installing a prepared folder on the UI thread.
//! Run with `cargo test --release -p libduscape --test archive_speed -- --ignored --nocapture`.
use libduscape::archive::Member;
use libduscape::model::ArchiveTree;
use libduscape::scan::EntryMeta;
use libduscape::{FileTree, Folder};
use std::path::Path;
use std::time::Instant;

#[test]
#[ignore = "constructs up to a million archive members to measure UI latency"]
fn archive_expansion_time() {
    let root = Path::new("/archive-benchmark");
    for count in [10_000, 100_000, 1_000_000] {
        let members: Vec<_> = (0..count)
            .map(|number| Member::for_test(&[&format!("file-{number:07}")], 16, false))
            .collect();
        let mut tree = FileTree::new(Folder::new(root), root);
        tree.add_entry(
            EntryMeta {
                size: count * 32,
                apparent: count * 32,
                ..Default::default()
            },
            &root.join("large.zip"),
        );
        let start = Instant::now();
        let prepared = ArchiveTree::new(&members);
        let build = start.elapsed();
        let start = Instant::now();
        assert!(tree.install_archive(Path::new("large.zip"), prepared));
        eprintln!(
            "{count} members: prepare {:.3} ms, install {:.3} ms",
            build.as_secs_f64() * 1000.0,
            start.elapsed().as_secs_f64() * 1000.0
        );
        assert_eq!(tree.get_total_descendants(), count + 1);
    }
}
