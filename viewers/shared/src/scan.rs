//! A window's scan ([`Viewer::scan`]), on a thread of its own: an outline of each directory as it
//! goes past, for the live view, then the finished tree.

use ::std::path::{Path, PathBuf};
use ::std::sync::Arc;
use ::std::sync::atomic::{AtomicBool, Ordering};

use duscape_scan::refine::{Found, SmallFiles};
use duscape_scan::rescan::{Outcome, Refiner, Rescanner};
use duscape_scan::{Focus, parallel};
use libduscape::{DirSummary, FileTree, Outline, ScanOptions};

use crate::state::{Viewer, drop_later};

/// How many entries go into one batch of outlines sent to the window.
const BATCH: usize = 4096;
/// A frame at 60 fps: the outline sends what it has once this has passed, so the live view
/// moves at the window's frame rate. Waiting for a full batch instead, a Windows walk's 4096
/// entries took 120–300 ms each on `C:\Users` (2026-10-05), and the view moved at 3–8 fps.
pub const FRAME: ::std::time::Duration = ::std::time::Duration::from_millis(16);

/// Scan `root`. `batch` gets the outlines as they are ready and `done` the finished tree, both
/// on the scan's thread; `None` if the scan was stopped. Clearing `running` stops it. `focus`
/// is the folder the viewer shows ([`crate::state::Viewer::focus`]): the walk reads toward it
/// first, and the outline sends what is under it whole. An error is the thread not starting:
/// then nothing is ever reported, and a window left to wait said "Scanning…" for good.
pub fn spawn(
    root: PathBuf,
    options: ScanOptions,
    running: Arc<AtomicBool>,
    focus: Focus,
    batch: impl Fn(Vec<DirSummary>) + Send + 'static,
    done: impl FnOnce(Option<(FileTree, SmallFiles)>) + Send + 'static,
) -> ::std::io::Result<()> {
    ::std::thread::Builder::new()
        .name("hd_scanner".to_string())
        .spawn(move || {
            let mut outline = Outline::new(root.clone(), Outline::DEFAULT_DEPTH, BATCH)
                .following(&focus)
                .flushing_every(FRAME);
            let built = parallel::build_tree(
                &root,
                options,
                parallel::SHARDS,
                parallel::SHARD_DEPTH,
                &focus,
                |directory| {
                    if !running.load(Ordering::Acquire) {
                        return false;
                    }
                    if let Some(summaries) = outline.add(directory) {
                        batch(summaries);
                    }
                    true
                },
            );
            if !running.load(Ordering::Acquire) {
                done(None);
                return;
            }
            let rest = outline.finish();
            if !rest.is_empty() {
                batch(rest);
            }
            done(built.map(|(mut tree, failed, _, small)| {
                tree.failed_to_read = failed;
                (tree, small)
            }));
        })?;
    Ok(())
}

/// What a scan and its rescans report to the window, each from a thread of its own.
pub enum Report {
    /// More of the live outline.
    Batch(Vec<DirSummary>),
    /// The finished tree. A scan that was stopped reports none.
    Done(Box<FileTree>, SmallFiles),
    /// Shared extents found after the tree was displayed.
    Refined(u64, Vec<Found>, Option<usize>),
    /// A rescan's id and its outcome.
    Rescanned(u64, Outcome),
    /// Cached free and used bytes for this scan root, if it is a volume.
    Volume(crate::state::VolumeSample),
}

/// The folder a scan would start on: `path` resolved, or, where it is no folder, how to show it
/// in a complaint. Asked first, since the walk reports a missing root as an empty folder.
pub fn folder(path: &Path) -> Result<PathBuf, String> {
    let root = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if root.is_dir() {
        Ok(root)
    } else {
        Err(libduscape::format::shown_path(&root))
    }
}

impl Viewer {
    /// Scan `root` in place of what the window shows, which stops: its scan, its rescans. What
    /// the user and the window have set up stays — the size shown, the side panel, the pixels —
    /// and everything about the old folder goes. `report` is called on the scan's threads with
    /// the scan's number, for the window to post to its own thread and pass through
    /// [`Viewer::current`].
    pub fn scan(
        &mut self,
        root: &Path,
        mut options: ScanOptions,
        report: impl Fn(u64, Report) + Clone + Send + Sync + 'static,
    ) {
        options.show_apparent_size = self.showing_apparent();
        self.start_over(root);
        let scan_id = self.scan_id;
        let volume = report.clone();
        self.volume_reporter(move |sample| volume(scan_id, Report::Volume(sample)));
        self.request_volume_sample();
        let refined = report.clone();
        self.refiner = Some(Refiner::new(
            duscape_scan::thread_count(options),
            Arc::clone(&self.running),
            move |generation, found, left| {
                refined(scan_id, Report::Refined(generation, found, left));
            },
        ));
        let (batch, done, rescanned) = (report.clone(), report.clone(), report);
        self.enable_rescans(Rescanner::new(
            options,
            Arc::clone(&self.running),
            move |id, outcome| rescanned(scan_id, Report::Rescanned(id, outcome)),
        ));
        let started = spawn(
            root.to_path_buf(),
            options,
            Arc::clone(&self.running),
            self.scan_focus(),
            move |summaries| batch(scan_id, Report::Batch(summaries)),
            move |tree| {
                if let Some((tree, small)) = tree {
                    done(scan_id, Report::Done(Box::new(tree), small));
                }
            },
        );
        if let Err(error) = started {
            self.scan_failed(&error);
        }
    }

    /// The scan's thread could not be started: there is nothing to wait for.
    fn scan_failed(&mut self, error: &::std::io::Error) {
        self.scanning = false;
        self.say(format!("Could not start the scan: {error}"));
    }

    /// `report`, if it is from the scan shown; one from a scan since replaced is dropped, a tree
    /// off the window's thread.
    #[must_use]
    pub fn current(&self, scan_id: u64, report: Report) -> Option<Report> {
        if scan_id == self.scan_id {
            return Some(report);
        }
        match report {
            Report::Done(tree, small) => drop_later((tree, small)),
            Report::Rescanned(_, outcome) => drop_later(outcome),
            Report::Batch(_) | Report::Refined(..) | Report::Volume(_) => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use ::std::sync::mpsc::channel;
    use ::std::time::Duration;

    use libduscape::model::SizeKind;

    use super::*;
    use crate::state::Preview;

    /// A window moves on to another folder: what was set up stays, the old scan stops and what
    /// it still reports is dropped — a preview too, whose numbers go on rather than start again
    /// (begun again at 0, the old file's answer came as the new file's).
    #[test]
    fn a_scan_replaced_leaves_the_setup_and_takes_its_reports_with_it() {
        let dir =
            ::std::env::temp_dir().join(format!("duscape-viewer-scan-{}", ::std::process::id()));
        ::std::fs::create_dir_all(&dir).expect("create");
        ::std::fs::write(dir.join("one.txt"), "one").expect("write");
        let dir = folder(&dir).expect("a folder");

        let mut viewer = Viewer::new(&dir, SizeKind::Apparent, 0);
        viewer.set_tree_view(true);
        viewer.set_pixel_scale(2.0);
        viewer.top_inset = 32.0;
        viewer.sidebar = false;
        viewer.resize(1000.0, 700.0);
        let layout = viewer.layout;
        let first_running = Arc::clone(&viewer.running);

        let (tx, reports) = channel();
        let scan = |viewer: &mut Viewer| {
            let tx = tx.clone();
            viewer.scan(&dir, ScanOptions::default(), move |id, report| {
                let _ = tx.send((id, report));
            });
        };
        let finish = |viewer: &mut Viewer, wanted: u64| loop {
            let (id, report) = reports
                .recv_timeout(Duration::from_secs(30))
                .expect("a report");
            // Even a tiny file may have a second pass on XFS. Its result
            // can already be in the queue when the replacement scan starts.
            if id != wanted {
                assert_eq!((id, wanted), (1, 2));
                assert!(matches!(
                    report,
                    Report::Refined(..) | Report::Rescanned(..) | Report::Volume(_)
                ));
                assert!(viewer.current(id, report).is_none());
                continue;
            }
            match viewer.current(id, report) {
                Some(Report::Done(tree, small)) => return viewer.finish_scan_with(*tree, small),
                Some(Report::Batch(batch)) => viewer.absorb_summaries(batch),
                _ => {}
            }
        };
        scan(&mut viewer);
        finish(&mut viewer, 1);
        let (stale, _) = viewer.wanted_preview().expect("the file's preview");

        scan(&mut viewer);
        assert!(
            !first_running.load(Ordering::Acquire),
            "the old scan is told to stop"
        );
        assert_eq!(viewer.scan_id, 2);
        assert!(viewer.showing_apparent() && viewer.tree_view && !viewer.sidebar);
        assert_eq!(viewer.layout, layout);
        assert!(viewer.current(1, Report::Batch(Vec::new())).is_none());
        assert!(
            viewer
                .current(1, Report::Volume(Ok(Some((1, 2)))))
                .is_none()
        );
        for outcome in [
            Outcome::Snapshots(Some(Box::new(libduscape::FileTree::new(
                libduscape::Folder::new(&dir),
                &dir,
            )))),
            Outcome::Filled(vec![], None),
            Outcome::Archives(vec![]),
        ] {
            assert!(viewer.current(1, Report::Rescanned(1, outcome)).is_none());
        }
        finish(&mut viewer, 2);
        let (asked, _) = viewer
            .wanted_preview()
            .expect("the file's preview, asked again");
        assert!(asked > stale);
        assert!(!viewer.preview_ready(stale, Preview::Info("the old one".into())));
        assert!(viewer.preview_ready(asked, Preview::Info("the new one".into())));
        let _ = ::std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn desktop_scan_and_recount_both_refine_small_reflinks() {
        use ::std::fs;
        use ::std::os::unix::fs::MetadataExt;
        let dir = ::std::env::temp_dir()
            .join(format!("duscape-desktop-reflinks-{}", ::std::process::id()));
        let folder = dir.join("folder");
        fs::create_dir_all(&folder).unwrap();
        let first = folder.join("first");
        fs::write(&first, [42; 8192]).unwrap();
        fs::File::open(&first).unwrap().sync_all().unwrap();
        let allocated = u128::from(first.metadata().unwrap().blocks()) * 512;
        if !::std::process::Command::new("cp")
            .arg("--reflink=always")
            .arg(&first)
            .arg(folder.join("copy"))
            .output()
            .is_ok_and(|out| out.status.success())
        {
            // A filesystem without reflinks has no deferred sharing to discover.
            fs::remove_dir_all(dir).unwrap();
            return;
        }
        let mut viewer = Viewer::new(&dir, SizeKind::Disk, 0);
        viewer.resize(1200., 800.);
        let (tx, rx) = channel();
        viewer.scan(&dir, ScanOptions::default(), move |id, report| {
            let _ = tx.send((id, report));
        });
        let mut generations = Vec::new();
        loop {
            let (id, report) = rx.recv_timeout(Duration::from_secs(30)).unwrap();
            match viewer.current(id, report).unwrap() {
                Report::Batch(batch) => viewer.absorb_summaries(batch),
                Report::Done(tree, small) => {
                    // Some filesystems support copying but do not expose FIEMAP
                    // sharing to the walker. Exercise only its deferred path here.
                    if small.is_empty() {
                        break;
                    }
                    assert_eq!(small.len(), 2);
                    viewer.finish_scan_with(*tree, small);
                }
                Report::Rescanned(id, outcome) => viewer.rescan_done(id, outcome),
                Report::Volume(sample) => viewer.volume_sample(sample),
                Report::Refined(generation, found, left) => {
                    viewer.refined(generation, found, left);
                    if left.is_none() {
                        generations.push(generation);
                        assert_eq!(viewer.tree.get_total_size(), allocated);
                        if generations.len() == 2 {
                            assert_eq!(generations, [1, 2]);
                            break;
                        }
                        viewer.rescan_selected();
                    }
                }
            }
        }
        viewer.stop_scan();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_scan_that_cannot_start_is_not_waited_for() {
        let mut viewer = Viewer::new(Path::new("/duscape-no-thread"), SizeKind::Disk, 0);
        assert!(viewer.scanning);
        viewer.scan_failed(&::std::io::Error::other("no more threads"));
        assert!(!viewer.scanning);
        assert!(viewer.status().0.contains("no more threads"));
    }

    #[test]
    fn what_is_no_folder_is_not_scanned() {
        let missing = ::std::env::temp_dir().join("duscape-viewer-no-such-folder");
        assert!(folder(&missing).is_err());
    }
}
