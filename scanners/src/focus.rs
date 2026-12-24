//! Steering a walk toward the folder the user is in ([`Focus`]): the directories on the way
//! down to it and under it are read before any other, so that what is on screen fills in first.
//! The walkers keep their stacks — a worker's own, and the shared queue — and these put the
//! jobs toward the focus where they are popped next. With no focus nothing is touched, and
//! finding that out is one atomic load.

use ::std::path::Path;

pub use libduscape::scan::{Focus, FocusWatch};

/// Arrange a stack popped from its end so that the jobs toward the focus come first: the whole
/// stack when the focus has moved since last asked, else only the `pushed` jobs just put on it.
/// The order among the jobs moved, and among the rest, is kept.
// The macOS walker keeps one shared queue, partitioned as it fills (`macos::QueueState`).
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) fn arrange<J>(
    watch: &mut FocusWatch,
    stack: &mut Vec<J>,
    pushed: usize,
    path: impl Fn(&J) -> &Path,
) {
    let moved = watch.refresh();
    if watch.current().is_none() {
        return;
    }
    let from = if moved { 0 } else { stack.len() - pushed };
    let tail = &stack[from..];
    // The common case with a focus: this directory's children lie elsewhere, nothing moves.
    if tail.len() < 2 || !tail.iter().any(|job| watch.toward(path(job))) {
        return;
    }
    let (toward, rest): (Vec<J>, Vec<J>) =
        stack.drain(from..).partition(|job| watch.toward(path(job)));
    stack.extend(rest);
    stack.extend(toward);
}

/// The job toward the focus nearest the end of a shared queue, taken out — for a steal, which
/// otherwise pops the end. `None` with no focus, or nothing toward it.
// The macOS walker keeps one shared queue, partitioned as it fills (`macos::QueueState`).
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) fn take_toward<J>(
    watch: &mut FocusWatch,
    queue: &mut Vec<J>,
    path: impl Fn(&J) -> &Path,
) -> Option<J> {
    watch.refresh();
    watch.current()?;
    let index = queue.iter().rposition(|job| watch.toward(path(job)))?;
    Some(queue.remove(index))
}

#[cfg(test)]
mod tests {
    use ::std::path::{Path, PathBuf};

    use super::{Focus, arrange, take_toward};

    fn jobs(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| Path::new("/r").join(name))
            .collect()
    }

    fn names(jobs: &[PathBuf]) -> Vec<String> {
        jobs.iter()
            .map(|job| {
                job.strip_prefix("/r")
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    /// The jobs toward the focus go to the end of the stack, popped first: the folder itself,
    /// what is under it, and the folders on the way down to it. A move re-sorts the whole
    /// stack; after it, only what was just pushed.
    #[test]
    fn the_jobs_toward_the_focus_are_popped_first() {
        let focus = Focus::new();
        let mut watch = focus.watch_under(Path::new("/r"));
        let mut stack = jobs(&["a", "b", "c"]);
        arrange(&mut watch, &mut stack, 3, |job| job.as_path());
        assert_eq!(names(&stack), ["a", "b", "c"], "no focus: untouched");

        focus.set(Some(Path::new("/r").join("b").join("x")));
        arrange(&mut watch, &mut stack, 0, |job| job.as_path());
        assert_eq!(names(&stack), ["a", "c", "b"], "b is on the way down");

        // b read: its children pushed, x last.
        stack.pop();
        stack.extend(jobs(&["b/x", "b/y"]));
        arrange(&mut watch, &mut stack, 2, |job| job.as_path());
        assert_eq!(names(&stack), ["a", "c", "b/y", "b/x"]);
        stack.pop();
        stack.extend(jobs(&["b/x/1", "b/x/2"]));
        arrange(&mut watch, &mut stack, 2, |job| job.as_path());
        assert_eq!(
            names(&stack),
            ["a", "c", "b/y", "b/x/1", "b/x/2"],
            "all under: kept as pushed"
        );

        // The user goes elsewhere: the whole stack again.
        focus.set(Some(Path::new("/r").join("c")));
        arrange(&mut watch, &mut stack, 0, |job| job.as_path());
        assert_eq!(names(&stack), ["a", "b/y", "b/x/1", "b/x/2", "c"]);
        focus.set(None);
        stack.extend(jobs(&["c/1"]));
        arrange(&mut watch, &mut stack, 1, |job| job.as_path());
        assert_eq!(names(&stack), ["a", "b/y", "b/x/1", "b/x/2", "c", "c/1"]);
    }

    #[test]
    fn a_steal_takes_the_job_toward_the_focus_nearest_the_end() {
        let focus = Focus::new();
        let mut watch = focus.watch_under(Path::new("/r"));
        let mut queue = jobs(&["a", "b/x", "c", "b", "d"]);
        assert!(take_toward(&mut watch, &mut queue, |job| job.as_path()).is_none());
        focus.set(Some(Path::new("/r").join("b").join("x")));
        let taken = take_toward(&mut watch, &mut queue, |job| job.as_path()).unwrap();
        assert_eq!(names(&[taken]), ["b"]);
        let taken = take_toward(&mut watch, &mut queue, |job| job.as_path()).unwrap();
        assert_eq!(names(&[taken]), ["b/x"]);
        assert!(take_toward(&mut watch, &mut queue, |job| job.as_path()).is_none());
        assert_eq!(names(&queue), ["a", "c", "d"]);
    }
}

#[cfg(test)]
mod properties {
    use ::std::path::{Path, PathBuf};
    use proptest::prelude::*;

    use super::{Focus, arrange, take_toward};

    fn a_path(depth: ::std::ops::Range<usize>) -> impl Strategy<Value = PathBuf> {
        prop::collection::vec("[ab]", depth).prop_map(|names| {
            names
                .iter()
                .fold(PathBuf::from("/r"), |path, name| path.join(name))
        })
    }

    /// The oracle: under `focus`, or on the way down to it.
    fn toward(focus: &Path, job: &Path) -> bool {
        job.starts_with(focus) || focus.starts_with(job)
    }

    proptest! {
        /// No directory is lost or read twice for the focus's sake, whoever takes them, and those
        /// toward it are popped before the rest.
        #[test]
        fn steering_reorders_the_jobs_and_loses_none(
            paths in prop::collection::vec(a_path(0..4), 0..12),
            // The root in focus is no focus: everything is under it.
            to in a_path(1..4),
            stolen in 0..4usize,
        ) {
            let focus = Focus::new();
            let mut watch = focus.watch_under(Path::new("/r"));
            focus.set(Some(to.clone()));
            let mut stack: Vec<(usize, PathBuf)> = paths.iter().cloned().enumerate().collect();
            let mut all = Vec::new();
            for _ in 0..stolen {
                match take_toward(&mut watch, &mut stack, |job| job.1.as_path()) {
                    Some(job) => {
                        prop_assert!(toward(&to, &job.1));
                        all.push(job.0);
                    }
                    None => prop_assert!(!stack.iter().any(|job| toward(&to, &job.1))),
                }
            }
            let pushed = stack.len();
            arrange(&mut watch, &mut stack, pushed, |job| job.1.as_path());
            prop_assert!(stack.is_sorted_by_key(|job| toward(&to, &job.1)));
            all.extend(stack.iter().map(|job| job.0));
            all.sort_unstable();
            prop_assert_eq!(all, (0..paths.len()).collect::<Vec<_>>());
        }
    }
}
