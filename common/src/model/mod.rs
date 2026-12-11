mod file_to_delete;
pub mod files;

#[cfg(test)]
mod tests;

pub use file_to_delete::*;
pub use files::*;

/// Drop `value` on a thread of its own: dropping a tree walks every folder in it, which can
/// delay a frame if it runs on the drawing thread. Should the thread not start (a process
/// out of threads or memory), the value is leaked rather than dropped here: the one frame
/// that would stall is the drawing thread's, and the memory is what nobody waits for anyway,
/// the reason `FileTree` is `ManuallyDrop` in every viewer.
pub fn drop_later<T: Send + 'static>(value: T) {
    // `ManuallyDrop`: a closure the spawn could not start is dropped by `spawn` itself, on
    // this thread, which would drop the value here after all.
    let value = std::mem::ManuallyDrop::new(value);
    let spawned = std::thread::Builder::new()
        .name("dropper".into())
        .spawn(move || drop(std::mem::ManuallyDrop::into_inner(value)));
    if let Err(error) = spawned {
        eprintln!("duscape: no thread to free a replaced tree on, leaking it: {error}");
    }
}
