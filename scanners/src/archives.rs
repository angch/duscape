//! The idle pass over archives: each one's index read ([`libduscape::archive::read_index`]) so
//! the viewer can show it as a folder of its entries (`FileTree::expand_archive`).
//!
//! Only what the viewer asks for is read ([`Wanted`]): the archives on screen with a tile big
//! enough to show what is in them, or a row in the list. An archive that would change nothing
//! visible — off screen, or a tile too small to nest anything in — waits until a zoom, a
//! folder change or a scroll brings it into view. A package cache of a hundred thousand jars
//! costs a read an archive the user can see, not a hundred thousand reads up front.

use ::std::collections::{HashMap, HashSet, VecDeque};
use ::std::path::{Path, PathBuf};
use ::std::sync::mpsc;
use ::std::thread;
use ::std::time::{Duration, Instant};

// With the `shuttle` feature (`make verify-threads`, docs/verification.md) the lock and the
// condition variable are the Shuttle model checker's, which explores the workers' and the
// viewer's interleavings; `run` itself, with its disk reads, is not run there.
#[cfg(not(feature = "shuttle"))]
use ::std::sync::{Condvar, Mutex};
#[cfg(feature = "shuttle")]
use shuttle::sync::{Condvar, Mutex};

use libduscape::model::ArchiveContents;

/// An archive read: its path from the scan root, and its entries, or why it could not be read
/// (it is no zip, or not readable), when it stays a file.
pub type Read = (PathBuf, Result<(ArchiveContents, bool), String>);

/// What the viewer wants read, most wanted first, and what is being read.
#[derive(Default)]
pub struct Wanted {
    state: Mutex<WantedState>,
    changed: Condvar,
}

#[derive(Default)]
struct WantedState {
    queue: VecDeque<PathBuf>,
    /// Taken by a worker and not yet [`Wanted::done`]: asked for again meanwhile (the viewer
    /// asks at every relayout), it is not read twice. Kept only until it is reported — kept for
    /// good, an archive a folder's rescan brought back as a file was never read again.
    reading: HashMap<PathBuf, Reading>,
    /// The pass is over: a worker waiting returns at once, and nothing is handed out again.
    stopped: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Reading {
    Current,
    /// The folder was replaced while this read was outstanding. It still occupies
    /// its slot, but the viewer can queue a new request for the same path.
    Superseded,
}

impl Wanted {
    /// The archives to read now, in the order to read them; what was asked before and not yet
    /// taken is dropped — it is no longer on screen.
    pub fn set(&self, mut paths: Vec<PathBuf>) {
        // A tile and a list row can name the same archive. Keep its first (highest
        // priority) request, then exclude work already taken under the same lock as next.
        let mut seen = HashSet::new();
        paths.retain(|path| seen.insert(path.clone()));
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner);
        // Waiting until dispatch to check this is too late: done can free a slot
        // while a duplicate request is still waiting behind the in-flight limit.
        paths.retain(|path| state.reading.get(path) != Some(&Reading::Current));
        state.queue = paths.into();
        self.changed.notify_all();
    }

    /// The viewer removed or replaced these paths. Drop queued requests and keep
    /// outstanding reads marked until their old results return, even after a new ask.
    pub(crate) fn invalidate(&self, removed: impl Fn(&Path) -> bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner);
        state.queue.retain(|path| !removed(path));
        for (path, reading) in &mut state.reading {
            if removed(path) {
                *reading = Reading::Superseded;
            }
        }
    }

    pub(crate) fn superseded(&self, path: &Path) -> bool {
        self.state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner)
            .reading
            .get(path)
            == Some(&Reading::Superseded)
    }

    /// `path` has been read and reported: asked for again, say after a rescan brought it back
    /// as a file, it is read again.
    pub fn done(&self, path: &Path) {
        self.state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner)
            .reading
            .remove(path);
        self.changed.notify_one();
    }

    /// End the pass: every worker waiting in `next` returns at once, and nothing
    /// is handed out again. Until 2026-12-11 this only notified, and a waiting worker, seeing
    /// no timeout, waited again: a stop was noticed when the one-second backstop ran out.
    /// Shuttle, which has no timeouts, showed it as a deadlock (`shuttle_tests`).
    pub fn stop(&self) {
        self.state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner)
            .stopped = true;
        self.changed.notify_all();
    }

    /// The next archive to read, waiting up to `wait` for one to be asked for. `None` when
    /// the pass is stopped, or nothing was asked for within the wait.
    fn next(&self, wait: Duration) -> Option<PathBuf> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner);
        loop {
            if state.stopped {
                return None;
            }
            // A fresh request can be waiting for its superseded read to report.
            // Skip those (at most IN_FLIGHT) so unrelated paths can still run.
            if state.reading.len() < IN_FLIGHT
                && let Some(index) = state
                    .queue
                    .iter()
                    .position(|path| !state.reading.contains_key(path))
                && let Some(path) = state.queue.remove(index)
            {
                state.reading.insert(path.clone(), Reading::Current);
                return Some(path);
            }
            let (next, timeout) = self
                .changed
                .wait_timeout(state, wait)
                .unwrap_or_else(::std::sync::PoisonError::into_inner);
            state = next;
            if timeout.timed_out() {
                return None;
            }
        }
    }

    /// Whether nothing is asked for and not yet taken.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner)
            .queue
            .is_empty()
    }
}

// This covers parses in progress, prepared subtrees in the result channel, and batches
// waiting for the viewer. A slot is released only after the UI handles its result.
const IN_FLIGHT: usize = 4;

/// How long the pass gathers what it read before reporting it: one relayout for a burst of
/// archives, not one each, and soon enough to be on screen in the next frame or two.
const GATHER: Duration = Duration::from_millis(30);

/// Read what `wanted` asks for, archives under `root`, on `threads` threads, until
/// `keep_going` says to stop, and hand each gathering to `report` (which says whether to go on).
pub fn run(
    root: &Path,
    wanted: &Wanted,
    threads: usize,
    keep_going: &(dyn Fn() -> bool + Sync),
    report: &mut dyn FnMut(Vec<Read>) -> bool,
) {
    let (sender, results) = mpsc::sync_channel::<Read>(IN_FLIGHT);
    // The workers' own stop, for when `report` says to: `keep_going` alone would keep them
    // waiting for more.
    let stop = ::std::sync::atomic::AtomicBool::new(false);
    let going = || keep_going() && !stop.load(::std::sync::atomic::Ordering::Acquire);
    thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            let sender = sender.clone();
            let going = &going;
            scope.spawn(move || {
                while going() {
                    // Woken when asked for more and ended by `Wanted::stop`; the timeout only
                    // a backstop for `keep_going`, so an idle pass costs nothing.
                    let Some(relative) = wanted.next(Duration::from_secs(1)) else {
                        continue;
                    };
                    let read = libduscape::archive::read_index(&root.join(&relative))
                        .map(|index| (ArchiveContents::new(&index.members), index.truncated))
                        .map_err(|error| error.to_string());
                    if sender.send((relative, read)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(sender);
        let mut gathered: Vec<Read> = Vec::new();
        let mut since: Option<Instant> = None;
        loop {
            // Nothing gathered, it waits for a read (or for the workers to end, stopped);
            // something gathered, for no longer than the rest of the gathering.
            let received = if gathered.is_empty() {
                results
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            } else {
                results.recv_timeout(GATHER)
            };
            match received {
                Ok(read) => {
                    since.get_or_insert_with(Instant::now);
                    gathered.push(read);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let due =
                since.is_some_and(|since| since.elapsed() >= GATHER) || gathered.len() >= IN_FLIGHT;
            if !gathered.is_empty() && (due || wanted.is_idle()) {
                since = None;
                if !report(::std::mem::take(&mut gathered)) {
                    break;
                }
            }
            if !keep_going() {
                break;
            }
        }
        stop.store(true, ::std::sync::atomic::Ordering::Release);
        wanted.stop();
        drop(results);
    });
}

/// The workers' protocol under the Shuttle model checker: every interleaving of two workers
/// taking from [`Wanted`] and a viewer asking twice, then stopping (`make verify-threads`).
#[cfg(all(test, feature = "shuttle"))]
mod shuttle_tests {
    use ::std::collections::HashSet;
    use ::std::path::PathBuf;
    use ::std::time::Duration;

    use shuttle::sync::{Arc, Condvar, Mutex};
    use shuttle::thread;

    use super::Wanted;

    /// What the workers read, and a signal for the viewer that waits for a read.
    #[derive(Default)]
    struct Reads {
        done: Mutex<Vec<PathBuf>>,
        in_flight: Mutex<HashSet<PathBuf>>,
        changed: Condvar,
    }

    fn worker(wanted: &Wanted, reads: &Reads) {
        while let Some(path) = wanted.next(Duration::from_secs(1)) {
            assert!(
                reads.in_flight.lock().unwrap().insert(path.clone()),
                "{path:?} read by two workers at once"
            );
            reads.done.lock().unwrap().push(path.clone());
            reads.changed.notify_all();
            assert!(reads.in_flight.lock().unwrap().remove(&path));
            wanted.done(&path);
        }
    }

    /// A path is read by one worker at a time; what is asked while it is being read is not
    /// read again; what is asked after it was reported is; a stop ends every worker, and
    /// nothing is left marked as being read.
    fn two_workers_and_a_viewer() {
        let wanted = Arc::new(Wanted::default());
        let reads = Arc::new(Reads::default());
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let (wanted, reads) = (Arc::clone(&wanted), Arc::clone(&reads));
                thread::spawn(move || worker(&wanted, &reads))
            })
            .collect();
        let a = PathBuf::from("a.zip");
        let b = PathBuf::from("b.zip");
        let c = PathBuf::from("c.zip");
        wanted.set(vec![a.clone(), b.clone()]);
        wanted.set(vec![b.clone(), c.clone()]);
        // Wait for `c`, the last asked, to be read; `a` was dropped by the second ask unless
        // taken before it, and `b` is read once or twice.
        let mut done = reads.done.lock().unwrap();
        while !done.contains(&c) {
            done = reads.changed.wait(done).unwrap();
        }
        drop(done);
        wanted.stop();
        for worker in workers {
            worker.join().unwrap();
        }
        let done = reads.done.lock().unwrap();
        let count = |path: &PathBuf| done.iter().filter(|read| *read == path).count();
        assert!(count(&a) <= 1, "{done:?}");
        assert!((1..=2).contains(&count(&b)), "{done:?}");
        assert_eq!(count(&c), 1, "{done:?}");
        assert_eq!(done.len(), count(&a) + count(&b) + count(&c), "{done:?}");
        assert!(reads.in_flight.lock().unwrap().is_empty());
        let state = wanted.state.lock().unwrap();
        assert!(
            state.reading.is_empty(),
            "left marked as being read: {:?}",
            state.reading
        );
        assert!(state.stopped);
    }

    #[test]
    fn shuttle_the_workers_read_each_archive_once_at_a_time() {
        shuttle::check_random(two_workers_and_a_viewer, 2000);
    }

    #[test]
    fn shuttle_the_workers_read_each_archive_once_at_a_time_depth_first() {
        shuttle::check_dfs(two_workers_and_a_viewer, Some(20_000));
    }

    #[test]
    fn shuttle_a_replacement_read_wakes_after_the_old_one_reports() {
        shuttle::check_dfs(
            || {
                let wanted = Arc::new(Wanted::default());
                let archive = PathBuf::from("again.zip");
                let (sender, results) = shuttle::sync::mpsc::channel();
                let worker = {
                    let wanted = Arc::clone(&wanted);
                    thread::spawn(move || {
                        while let Some(path) = wanted.next(Duration::from_secs(1)) {
                            sender.send(path).unwrap();
                        }
                    })
                };
                wanted.set(vec![archive.clone()]);
                let old = results.recv().unwrap();
                wanted.invalidate(|path| path == archive);
                wanted.set(vec![archive.clone()]);
                assert!(wanted.superseded(&old));
                wanted.done(&old);
                let fresh = results.recv().unwrap();
                assert_eq!(fresh, archive);
                assert!(!wanted.superseded(&fresh));
                wanted.done(&fresh);
                wanted.stop();
                worker.join().unwrap();
                assert!(results.try_recv().is_err());
            },
            Some(2_000),
        );
    }
}

#[cfg(all(test, not(feature = "shuttle")))]
mod tests {
    use super::*;

    #[test]
    fn tile_and_list_requests_share_a_read_even_when_every_slot_is_full() {
        let wanted = Wanted::default();
        let tiles: Vec<_> = (0..IN_FLIGHT)
            .map(|n| PathBuf::from(format!("{n}.zip")))
            .collect();
        let row_only = PathBuf::from("row.zip");
        let mut visible = tiles.clone();
        visible.extend_from_slice(&tiles);
        visible.push(row_only.clone());
        wanted.set(visible);

        for path in &tiles {
            assert_eq!(wanted.next(Duration::ZERO).as_ref(), Some(path));
        }
        wanted.done(&tiles[0]);
        assert_eq!(wanted.next(Duration::ZERO), Some(row_only));
        assert!(wanted.is_idle());
    }

    #[test]
    fn relayout_omits_in_flight_archives_but_a_later_rescan_can_request_them() {
        let wanted = Wanted::default();
        let archive = PathBuf::from("app.zip");
        wanted.set(vec![archive.clone()]);
        assert_eq!(wanted.next(Duration::ZERO).as_ref(), Some(&archive));

        wanted.set(vec![archive.clone()]);
        wanted.done(&archive);
        assert_eq!(wanted.next(Duration::ZERO), None);

        wanted.set(vec![archive.clone()]);
        assert_eq!(wanted.next(Duration::ZERO), Some(archive));
    }

    #[test]
    fn a_rescanned_archive_waits_for_its_old_read_without_blocking_other_folders() {
        let wanted = Wanted::default();
        let folder = Path::new("libs");
        let old = folder.join("a.jar");
        let other = PathBuf::from("other.zip");
        wanted.set(vec![old.clone(), folder.join("gone.jar")]);
        assert_eq!(wanted.next(Duration::ZERO).as_ref(), Some(&old));
        wanted.invalidate(|path| path.starts_with(folder));
        assert!(wanted.is_idle(), "the old queued request is gone");
        assert!(wanted.superseded(&old));

        wanted.set(vec![old.clone(), other.clone()]);
        assert_eq!(wanted.next(Duration::ZERO), Some(other));
        assert_eq!(wanted.next(Duration::ZERO), None);
        wanted.done(&old);
        assert_eq!(wanted.next(Duration::ZERO).as_ref(), Some(&old));
        assert!(!wanted.superseded(&old));
    }

    #[test]
    fn work_waits_for_the_viewer_when_all_slots_are_in_flight() {
        let wanted = Wanted::default();
        let paths: Vec<_> = (0..=IN_FLIGHT)
            .map(|n| PathBuf::from(n.to_string()))
            .collect();
        wanted.set(paths.clone());
        for path in &paths[..IN_FLIGHT] {
            assert_eq!(wanted.next(Duration::ZERO).as_ref(), Some(path));
        }
        assert_eq!(wanted.next(Duration::ZERO), None);
        wanted.done(&paths[0]);
        assert_eq!(wanted.next(Duration::ZERO).as_ref(), paths.last());
    }
}
