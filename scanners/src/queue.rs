//! The queues of directories the walkers' workers share, and the batches they send.
//!
//! Two shapes, by what the disk makes of them. [`SharedQueue`] is one stack behind one lock,
//! for a walk whose every step is a disk read or that nobody waits on: macOS (whose six workers
//! are waiting on 4 KiB reads), the portable walk, a snapshot's. [`StealQueue`] keeps a stack a
//! worker and shares only what the others are short of, for the walks that are CPU: Linux's and
//! Windows's, where a lock a directory showed (`docs/scan-performance.md`).
//!
//! What both have to get right is the end: a queue found empty is not a walk that is over while
//! a worker is still reading a directory, whose folders are yet to come. Each was written out
//! once a walker, five in all; here they are checked over every interleaving
//! (`make verify-threads`).

use ::std::path::Path;
use ::std::sync::PoisonError;

// With `shuttle` and `--cfg duscape_shuttle` (`make verify-threads`, docs/verification.md) the locks, the
// channel and the threads are the Shuttle model checker's.
#[cfg(not(all(feature = "shuttle", duscape_shuttle)))]
use ::std::{
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};
#[cfg(all(feature = "shuttle", duscape_shuttle))]
use shuttle::{
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};

use ::std::sync::Arc;

use crate::DirEntries;
use crate::focus::{self, FocusWatch};

/// The jobs waiting in a [`SharedQueue`]: a plain stack, or one that knows which come first.
pub(crate) trait Jobs {
    type Job;
    fn put(&mut self, jobs: Vec<Self::Job>);
    fn take(&mut self) -> Option<Self::Job>;
}

/// A stack: depth first keeps it short and the parent directory in the kernel's cache.
impl<J> Jobs for Vec<J> {
    type Job = J;
    fn put(&mut self, jobs: Self) {
        self.extend(jobs);
    }
    fn take(&mut self) -> Option<J> {
        self.pop()
    }
}

/// One queue for every worker. Each takes a job with [`next`](Self::next), and hands what it
/// found to do to [`done`](Self::done).
pub(crate) struct SharedQueue<S> {
    state: Mutex<SharedState<S>>,
    wake: Condvar,
}

struct SharedState<S> {
    jobs: S,
    /// Workers on a job; the walk is over when there are none and nothing waits.
    working: usize,
    stopped: bool,
}

impl<S: Jobs> SharedQueue<S> {
    pub fn new(jobs: S) -> Self {
        Self {
            state: Mutex::new(SharedState {
                jobs,
                working: 0,
                stopped: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SharedState<S>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next job, or `None` once the walk is over or stopped.
    pub fn next(&self) -> Option<S::Job> {
        let mut state = self.lock();
        loop {
            if state.stopped {
                return None;
            }
            if let Some(job) = state.jobs.take() {
                state.working += 1;
                return Some(job);
            }
            if state.working == 0 {
                return None;
            }
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The job last taken is done, and `found` are the jobs it led to.
    pub fn done(&self, found: Vec<S::Job>) {
        let mut state = self.lock();
        let more = !found.is_empty();
        if more {
            state.jobs.put(found);
        }
        state.working -= 1;
        // With nothing found and others still at work, there is nothing to wake anyone for.
        if more || state.working == 0 {
            self.wake.notify_all();
        }
    }

    /// Abandon the rest, waking every worker that waits for more of it. Under the lock, so
    /// that none is between looking and waiting. Without it a walk dropped early went on to
    /// the end of the disk while its consumer waited to join the workers.
    pub fn stop(&self) {
        self.lock().stopped = true;
        self.wake.notify_all();
    }
}

/// A job that is a directory at a path, for steering toward the focus.
pub(crate) trait Place {
    fn path(&self) -> &Path;
}

/// What the workers of a [`BatchWalk`] share: the jobs none of them has claimed.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) struct StealQueue<J> {
    /// Workers keep most of their own findings on a stack of their own and only publish here
    /// when the others are short, so this lock is taken a few thousand times rather than once
    /// per directory.
    jobs: Mutex<Vec<J>>,
    ready: Condvar,
    /// `jobs.len()`, readable without the lock, to decide whether publishing is worthwhile.
    queued: AtomicUsize,
    /// Jobs found but not yet finished, wherever they are held. The walk is over exactly when
    /// this reaches zero, which a worker looking at an empty queue cannot tell from "the others
    /// have not published yet".
    pending: AtomicUsize,
    /// Set when the consumer goes away. Draining its channel is not enough: that makes every
    /// send succeed, so the workers would finish the whole scan while it waits to join them.
    stop: AtomicBool,
    /// Publish while fewer than this are queued: one a worker, so that it happens when one
    /// *could* be about to go idle. By the time it is empty the others are asleep.
    thin: usize,
}

#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
impl<J: Place> StealQueue<J> {
    pub fn new(first: J, workers: usize) -> Self {
        Self {
            jobs: Mutex::new(vec![first]),
            ready: Condvar::new(),
            queued: AtomicUsize::new(1),
            pending: AtomicUsize::new(1),
            stop: AtomicBool::new(false),
            thin: workers,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<J>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for a job published by another worker, or for the walk to end: one toward the focus
    /// if there is one, else the last published.
    fn steal(&self, focus: &mut FocusWatch) -> Option<J> {
        let mut jobs = self.lock();
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(job) = focus::take_toward(focus, &mut jobs, J::path).or_else(|| jobs.pop())
            {
                self.queued.store(jobs.len(), Ordering::Relaxed);
                return Some(job);
            }
            if self.pending.load(Ordering::Acquire) == 0 {
                return None;
            }
            jobs = self
                .ready
                .wait(jobs)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Take `found` onto the worker's own stack, what is toward the focus to be read first, and
    /// publish the older half if the others are short: those are the shallowest, and so the
    /// most likely to have deep subtrees of their own to spread around in turn.
    fn keep(&self, found: Vec<J>, local: &mut Vec<J>, focus: &mut FocusWatch) {
        self.pending.fetch_add(found.len(), Ordering::Relaxed);
        let pushed = found.len();
        local.extend(found);
        focus::arrange(focus, local, pushed, J::path);
        if local.len() > 1 && self.queued.load(Ordering::Relaxed) < self.thin {
            let mut jobs = self.lock();
            jobs.extend(local.drain(..local.len() / 2));
            self.queued.store(jobs.len(), Ordering::Relaxed);
            self.ready.notify_all();
        }
    }

    /// Count `count` jobs finished, or abandoned, waking everyone if they were the last.
    fn retire(&self, count: usize) {
        if self.pending.fetch_sub(count, Ordering::AcqRel) == count {
            // Taking the lock before signalling is what makes this safe against a worker that
            // has just read `pending` as non-zero and is about to wait: it still holds the
            // lock, so this blocks until it has released it inside `wait`.
            let _jobs = self.lock();
            self.ready.notify_all();
        }
    }

    /// Under the lock for the reason [`Self::retire`] gives.
    fn stop(&self) {
        let _jobs = self.lock();
        self.stop.store(true, Ordering::Relaxed);
        self.ready.notify_all();
    }

    /// One worker's walk: `read` lists a job's directory into the outbox and returns the jobs
    /// it led to, the one to read next last.
    fn work(
        &self,
        sender: &SyncSender<Vec<DirEntries>>,
        mut focus: FocusWatch,
        mut read: impl FnMut(&J, &mut Outbox<'_>) -> Vec<J>,
    ) {
        let mut local: Vec<J> = Vec::new();
        let mut outbox = Outbox::new(sender);
        while let Some(job) = local.pop().or_else(|| self.steal(&mut focus)) {
            let found = read(&job, &mut outbox);
            if outbox.flush_if_full().is_err() || self.stop.load(Ordering::Relaxed) {
                // Every job on `local` is counted in `pending`, so leaving hands the whole
                // stack back, or the walk never finishes.
                self.retire(1 + local.len());
                return;
            }
            self.keep(found, &mut local, &mut focus);
            self.retire(1);
        }
        let _ = outbox.flush();
    }
}

/// Nobody takes the directories any more: the viewer quit, and nothing is wrong.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ConsumerGone;

/// Entries a worker gathers before handing a batch to the consumer. One directory a message
/// costs a lock each and wakes the consumer 300,000 times on a whole disk; batched, the channel
/// disappears from the profile.
const SEND_BATCH: usize = 4096;

/// Batches the channel holds: a slow consumer bounds the walk's memory, rather than letting it
/// run ahead of the tree by the whole filesystem.
const BATCHES_WAITING: usize = 64;

/// The directories a walker's thread has read and not yet sent.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) struct Outbox<'a> {
    sender: &'a SyncSender<Vec<DirEntries>>,
    batch: Vec<DirEntries>,
    entries: usize,
}

#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
impl<'a> Outbox<'a> {
    pub fn new(sender: &'a SyncSender<Vec<DirEntries>>) -> Self {
        Self {
            sender,
            batch: Vec::new(),
            entries: 0,
        }
    }

    pub fn push(&mut self, directory: DirEntries) {
        // An empty directory counts one, or a worker in a wide tree of them would hold every
        // one until it ran out of work, the consumer idle meanwhile.
        self.entries += directory.len().max(1);
        self.batch.push(directory);
    }

    pub fn flush_if_full(&mut self) -> Result<(), ConsumerGone> {
        if self.entries >= SEND_BATCH {
            self.flush()
        } else {
            Ok(())
        }
    }

    pub fn flush(&mut self) -> Result<(), ConsumerGone> {
        self.entries = 0;
        if self.batch.is_empty() {
            return Ok(());
        }
        self.sender
            .send(::std::mem::take(&mut self.batch))
            .map_err(|_| ConsumerGone)
    }
}

/// The consumer's end: the batches sent, one directory at a time.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) struct Batches {
    receiver: Receiver<Vec<DirEntries>>,
    current: ::std::vec::IntoIter<DirEntries>,
}

#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
impl Batches {
    pub fn channel() -> (SyncSender<Vec<DirEntries>>, Self) {
        let (sender, receiver) = sync_channel(BATCHES_WAITING);
        let batches = Self {
            receiver,
            current: Vec::new().into_iter(),
        };
        (sender, batches)
    }

    /// Throw away what is still to come, until every sender has gone: one blocked sending into
    /// a full channel is let go, and sees that the walk was stopped.
    fn drain(&self) {
        while self.receiver.recv().is_ok() {}
    }
}

impl Iterator for Batches {
    type Item = DirEntries;

    fn next(&mut self) -> Option<DirEntries> {
        loop {
            if let Some(directory) = self.current.next() {
                return Some(directory);
            }
            self.current = self.receiver.recv().ok()?.into_iter();
        }
    }
}

/// A walk on a [`StealQueue`] in progress. Dropping it stops the workers rather than waiting
/// for the tree.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) struct BatchWalk<J: Place> {
    batches: Batches,
    queue: Arc<StealQueue<J>>,
    workers: Vec<thread::JoinHandle<()>>,
}

#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
impl<J: Place + Send + 'static> BatchWalk<J> {
    /// Start `threads` workers on `first`. `reader` makes each worker what reads a directory
    /// for it (see [`StealQueue::work`]), on the worker's own thread; `focus` its watch.
    pub fn start<R>(
        first: J,
        threads: usize,
        focus: impl Fn() -> FocusWatch,
        reader: impl Fn() -> R + Send + Sync + 'static,
    ) -> Self
    where
        R: FnMut(&J, &mut Outbox<'_>) -> Vec<J>,
    {
        let threads = threads.max(1);
        let queue = Arc::new(StealQueue::new(first, threads));
        let (sender, batches) = Batches::channel();
        let reader = Arc::new(reader);
        let workers = (0..threads)
            .map(|_| {
                let (queue, sender, reader) =
                    (Arc::clone(&queue), sender.clone(), Arc::clone(&reader));
                let focus = focus();
                thread::spawn(move || queue.work(&sender, focus, reader()))
            })
            .collect();
        Self {
            batches,
            queue,
            workers,
        }
    }
}

impl<J: Place> Iterator for BatchWalk<J> {
    type Item = DirEntries;

    fn next(&mut self) -> Option<DirEntries> {
        self.batches.next()
    }
}

impl<J: Place> Drop for BatchWalk<J> {
    fn drop(&mut self) {
        self.queue.stop();
        self.batches.drain();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// A made-up tree of folders for the tests here: `width` in each, `depth` deep.
#[cfg(test)]
mod made_up {
    use ::std::path::{Path, PathBuf};

    pub struct Folder {
        pub path: PathBuf,
        pub depth: usize,
    }

    impl super::Place for Folder {
        fn path(&self) -> &Path {
            &self.path
        }
    }

    pub fn root(depth: usize) -> Folder {
        Folder {
            path: PathBuf::from("/r"),
            depth,
        }
    }

    pub fn inside(folder: &Folder, width: usize) -> Vec<Folder> {
        if folder.depth == 0 {
            return Vec::new();
        }
        (0..width)
            .map(|index| Folder {
                path: folder.path.join(index.to_string()),
                depth: folder.depth - 1,
            })
            .collect()
    }
}

#[cfg(all(test, not(all(feature = "shuttle", duscape_shuttle))))]
mod tests {
    use ::std::collections::HashSet;
    use ::std::path::Path;
    use ::std::sync::Arc;

    use super::made_up::{inside, root};
    use super::{BatchWalk, SharedQueue};
    use crate::DirEntries;
    use crate::focus::Focus;

    const FOLDERS: usize = 1 + 6 + 36 + 216 + 1296;

    #[test]
    fn a_stealing_walk_hands_on_every_directory_once() {
        let focus = Focus::new();
        focus.set(Some(Path::new("/r/3/2").to_path_buf()));
        let walk = BatchWalk::start(
            root(4),
            8,
            || focus.watch_under(Path::new("/r")),
            || {
                |folder: &super::made_up::Folder, outbox: &mut super::Outbox<'_>| {
                    outbox.push(DirEntries::new(Arc::from(folder.path.as_path())));
                    inside(folder, 6)
                }
            },
        );
        let paths: Vec<_> = walk.map(|directory| directory.path).collect();
        assert_eq!(paths.len(), FOLDERS);
        assert_eq!(paths.iter().collect::<HashSet<_>>().len(), FOLDERS);
    }

    /// Dropped after its first directory, a walk that would never end is over at once.
    #[test]
    fn a_stealing_walk_dropped_early_stops() {
        let focus = Focus::new();
        let mut walk = BatchWalk::start(
            root(usize::MAX),
            4,
            || focus.watch_under(Path::new("/r")),
            || {
                |folder: &super::made_up::Folder, outbox: &mut super::Outbox<'_>| {
                    outbox.push(DirEntries::new(Arc::from(folder.path.as_path())));
                    inside(folder, 2)
                }
            },
        );
        assert!(walk.next().is_some());
        drop(walk);
    }

    #[test]
    fn a_shared_queue_serves_every_job_once() {
        let queue = SharedQueue::new(vec![root(4)]);
        let served: usize = ::std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let mut served = 0;
                        while let Some(folder) = queue.next() {
                            served += 1;
                            queue.done(inside(&folder, 6));
                        }
                        served
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().expect("worker")).sum()
        });
        assert_eq!(served, FOLDERS);
    }
}

#[cfg(all(test, feature = "shuttle", duscape_shuttle))]
mod shuttle_tests {
    use ::std::path::Path;

    use shuttle::sync::atomic::{AtomicUsize, Ordering};
    use shuttle::sync::{Arc, Mutex};
    use shuttle::thread;

    use super::made_up::{Folder, inside, root};
    use super::{BatchWalk, SharedQueue};
    use crate::DirEntries;
    use crate::focus::Focus;

    /// Three workers on a small tree, the user moving to a folder of it meanwhile: every folder
    /// is served once and every worker ends. One that missed the last wake would never return,
    /// which Shuttle reports as a deadlock.
    fn a_shared_queue_ends() {
        let queue = Arc::new(SharedQueue::new(vec![root(2)]));
        let served = Arc::new(AtomicUsize::new(0));
        let workers: Vec<_> = (0..3)
            .map(|_| {
                let (queue, served) = (Arc::clone(&queue), Arc::clone(&served));
                thread::spawn(move || {
                    while let Some(folder) = queue.next() {
                        served.fetch_add(1, Ordering::SeqCst);
                        queue.done(inside(&folder, 2));
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(served.load(Ordering::SeqCst), 7);
    }

    /// Stopped at any moment, a queue that would never run dry lets every worker go.
    fn a_shared_queue_stops() {
        let queue = Arc::new(SharedQueue::new(vec![root(usize::MAX)]));
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let queue = Arc::clone(&queue);
                thread::spawn(move || {
                    while let Some(folder) = queue.next() {
                        queue.done(inside(&folder, 1));
                    }
                })
            })
            .collect();
        queue.stop();
        for worker in workers {
            worker.join().unwrap();
        }
        assert!(queue.next().is_none());
    }

    fn walk(depth: usize, width: usize, threads: usize, focus: &Focus) -> BatchWalk<Folder> {
        BatchWalk::start(
            root(depth),
            threads,
            || focus.watch_under(Path::new("/r")),
            move || {
                move |folder: &Folder, outbox: &mut super::Outbox<'_>| {
                    outbox.push(DirEntries::new(folder.path.as_path().into()));
                    inside(folder, width)
                }
            },
        )
    }

    fn a_stealing_walk_ends() {
        let focus = Focus::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let walk = walk(2, 2, 3, &focus);
        focus.set(Some(Path::new("/r/1").to_path_buf()));
        for directory in walk {
            seen.lock().unwrap().push(directory.path);
        }
        let mut seen = seen.lock().unwrap();
        seen.sort();
        let served = seen.len();
        seen.dedup();
        assert_eq!((served, seen.len()), (7, 7), "every folder, once");
    }

    fn a_stealing_walk_dropped() {
        let focus = Focus::new();
        drop(walk(usize::MAX, 2, 2, &focus));
    }

    #[test]
    fn shuttle_a_shared_queue_serves_everything_and_ends() {
        shuttle::check_random(a_shared_queue_ends, 2000);
        shuttle::check_dfs(a_shared_queue_ends, Some(20_000));
    }

    #[test]
    fn shuttle_a_stopped_shared_queue_lets_its_workers_go() {
        shuttle::check_random(a_shared_queue_stops, 2000);
    }

    #[test]
    fn shuttle_a_stealing_walk_hands_on_everything_and_ends() {
        shuttle::check_random(a_stealing_walk_ends, 2000);
        shuttle::check_dfs(a_stealing_walk_ends, Some(20_000));
    }

    #[test]
    fn shuttle_a_stealing_walk_dropped_ends() {
        shuttle::check_random(a_stealing_walk_dropped, 2000);
    }
}
