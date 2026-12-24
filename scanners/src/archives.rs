//! The idle pass over archives: each one's index read ([`libduscape::archive::read_index`]) so
//! the viewer can show it as a folder of its entries (`FileTree::expand_archive`).
//!
//! Only what the viewer asks for is read ([`Wanted`]): the archives on screen with a tile big
//! enough to show what is in them, or a row in the list. An archive that would change nothing
//! visible — off screen, or a tile too small to nest anything in — waits until a zoom, a
//! folder change or a scroll brings it into view. A package cache of a hundred thousand jars
//! costs a read an archive the user can see, not a hundred thousand reads up front.

use ::std::collections::HashSet;
use ::std::path::{Path, PathBuf};
use ::std::sync::mpsc;
use ::std::thread;
use ::std::time::{Duration, Instant};

// With `shuttle` and `--cfg duscape_shuttle` (`make verify-threads`, docs/verification.md) the lock and the
// condition variable are the Shuttle model checker's, which explores the workers' and the
// viewer's interleavings; `run` itself, with its disk reads, is not run there.
#[cfg(not(all(feature = "shuttle", duscape_shuttle)))]
use ::std::sync::{Condvar, Mutex};
#[cfg(all(feature = "shuttle", duscape_shuttle))]
use shuttle::sync::{Condvar, Mutex};

use libduscape::archive::Index;
use libduscape::model::ArchiveTree;

/// An archive read: its path from the scan root, and its entries, or why it could not be read
/// (it is no zip, or not readable), when it stays a file.
pub type Read = (PathBuf, Result<Prepared, String>);

/// An index turned into a folder on the worker, ready for the UI's constant-size swap.
pub struct Prepared {
    pub tree: ArchiveTree,
    pub truncated: bool,
}

impl From<Index> for Prepared {
    fn from(index: Index) -> Self {
        Self {
            tree: ArchiveTree::new(&index.members),
            truncated: index.truncated,
        }
    }
}

/// What the viewer wants read, most wanted first, and what is being read.
#[derive(Default)]
pub struct Wanted {
    state: Mutex<WantedState>,
    changed: Condvar,
}

#[derive(Default)]
struct WantedState {
    queue: Vec<PathBuf>,
    /// Taken by a worker and not yet [`Wanted::done`]: asked for again meanwhile (the viewer
    /// asks at every relayout), it is not read twice. Kept only until it is reported — kept for
    /// good, an archive a folder's rescan brought back as a file was never read again.
    reading: HashSet<PathBuf>,
    /// The pass is over: a worker waiting returns at once, and nothing is handed out again.
    stopped: bool,
}

impl Wanted {
    /// The archives to read now, in the order to read them; what was asked before and not yet
    /// taken is dropped — it is no longer on screen.
    pub fn set(&self, paths: Vec<PathBuf>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner);
        state.queue = paths;
        self.changed.notify_all();
    }

    /// `path` has been read and reported: asked for again, say after a rescan brought it back
    /// as a file, it is read again.
    pub fn done(&self, path: &Path) {
        self.state
            .lock()
            .unwrap_or_else(::std::sync::PoisonError::into_inner)
            .reading
            .remove(path);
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
            while !state.queue.is_empty() {
                let path = state.queue.remove(0);
                if state.reading.insert(path.clone()) {
                    return Some(path);
                }
            }
            let (next, timeout) = self
                .changed
                .wait_timeout(state, wait)
                .unwrap_or_else(::std::sync::PoisonError::into_inner);
            state = next;
            if timeout.timed_out() && state.queue.is_empty() {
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

/// How long the pass gathers what it read before reporting it: one relayout for a burst of
/// archives, not one each, and soon enough to be on screen in the next frame or two.
const GATHER: Duration = Duration::from_millis(30);

/// Stop idle workers as well as senders if reporting returns early or unwinds.
struct StopWorkers<'a> {
    stop: &'a ::std::sync::atomic::AtomicBool,
    wanted: &'a Wanted,
}

impl Drop for StopWorkers<'_> {
    fn drop(&mut self) {
        self.stop
            .store(true, ::std::sync::atomic::Ordering::Release);
        self.wanted.stop();
    }
}

/// Read what `wanted` asks for, archives under `root`, on `threads` threads, until
/// `keep_going` says to stop, and hand each gathering to `report` (which says whether to go on).
pub fn run(
    root: &Path,
    wanted: &Wanted,
    threads: usize,
    keep_going: &(dyn Fn() -> bool + Sync),
    report: &mut dyn FnMut(Vec<Read>) -> bool,
) {
    // A prepared folder can contain a million entries. Backpressure must reach the workers
    // when the consumer is busy, rather than retaining an unbounded queue of finished trees.
    let (sender, results) = mpsc::sync_channel::<Read>(1);
    // The workers' own stop, for when `report` says to: `keep_going` alone would keep them
    // waiting for more.
    let stop = ::std::sync::atomic::AtomicBool::new(false);
    let going = || keep_going() && !stop.load(::std::sync::atomic::Ordering::Acquire);
    thread::scope(|scope| {
        // Owned inside the scope: cancellation or unwinding closes the receiver before the
        // scope joins workers that may be blocked sending into its bounded channel.
        let results = results;
        let _stop_workers = StopWorkers {
            stop: &stop,
            wanted,
        };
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
                        .map(Prepared::from)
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
            let due = since.is_some_and(|since| since.elapsed() >= GATHER) || gathered.len() >= 256;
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
    });
}

/// The workers' protocol under the Shuttle model checker: every interleaving of two workers
/// taking from [`Wanted`] and a viewer asking twice, then stopping (`make verify-threads`).
#[cfg(all(test, feature = "shuttle", duscape_shuttle))]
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
}

#[cfg(all(test, not(all(feature = "shuttle", duscape_shuttle))))]
mod tests {
    use super::*;

    /// Rejecting a batch must release workers already sending the next bounded batch.
    #[test]
    fn declining_reports_joins_archive_workers() {
        let (finished, answer) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let wanted = Wanted::default();
            wanted.set(
                (0..1024)
                    .map(|n| PathBuf::from(format!("{n}.zip")))
                    .collect(),
            );
            let mut reports = 0;
            run(
                Path::new("/nonexistent-duscape-archives"),
                &wanted,
                4,
                &|| true,
                &mut |_| {
                    reports += 1;
                    false
                },
            );
            finished.send(reports).unwrap();
        });
        assert_eq!(
            answer
                .recv_timeout(Duration::from_secs(5))
                .expect("workers should stop"),
            1
        );
        worker.join().unwrap();
    }

    /// Reporting can unwind with other workers idle on Wanted's condition variable.
    #[test]
    fn panicking_reports_wake_idle_archive_workers() {
        let (finished, answer) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let unwound = std::panic::catch_unwind(|| {
                let wanted = Wanted::default();
                wanted.set(vec![PathBuf::from("missing.zip")]);
                run(
                    Path::new("/nonexistent-duscape-archives"),
                    &wanted,
                    4,
                    &|| true,
                    &mut |_| panic!("report failed"),
                );
            });
            finished.send(unwound.is_err()).unwrap();
        });
        assert!(
            answer
                .recv_timeout(Duration::from_secs(5))
                .expect("idle workers should wake")
        );
        worker.join().unwrap();
    }
}
