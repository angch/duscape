# Audit fixes and remaining work

This records the audit's disposition alongside the code. Checked items have an implementation
and regression coverage; platform execution limits are listed separately. Verification details
and proof bounds are in [verification.md](verification.md).

## Completed

- [x] Refuse recursive deletion into mounted filesystems, including same-device bind mounts;
  check the mount table before removing siblings and check each opened directory while walking.
- [x] Refuse deletion targets containing path parts other than plain names. Reject separators
  and NUL in ext4 directory names before they reach the model.
- [x] Quote PowerShell's Unicode quote characters and strip verbatim prefixes for Explorer.
- [x] Bound archive nesting and make archive expansion linear in the member paths' total length.
- [x] Validate ext4 geometry, extent depth and block ranges; bound traversal and reject cycles;
  hand unreadable, damaged and encrypted directories to the kernel walker. Correct the
  initialized extent length `0x8000`.
- [x] Share NTFS attribute and run-list parsing and saturate allocation totals.
- [x] Re-read saved folders replaced by another inode or unreadable when saved. Include the
  effective user in the cache key, isolate simultaneous recording files, and scope hard-link
  size patches to their device.
- [x] Drain the FSEvents dispatch queue before freeing its callback context.
- [x] Distinguish a recreated macOS directory from a mount of the starting filesystem.
- [x] Read Linux mount paths as bytes and avoid counting an earlier narrow mount again through
  a later wider mount, including kernel walks handed over by the device reader.
- [x] Keep deleted files out of catch-up and fill results, queue folder rescans after catch-up,
  restart rescans after partial deletion, and cancel an old fill when a whole tree lands.
  Regression tests cover continuing and final fill batches.
- [x] Close the fill result channel before waiting for scoped workers on early termination.
- [x] Preserve selection by name, bound zoom by remaining entries, and avoid quadratic removal
  from a large folder. Share marks between the terminal and desktop viewers.
- [x] Sanitize terminal names and issue reports, preserve display-width limits, handle preview
  generations across scans, and consolidate desktop keys, clicks and scan options.
- [x] Share walker queues and batch handling, FIEMAP access, preview scheduling and desktop
  label fitting. Reuse Linux listing buffers after benchmarks exposed allocator contention.
- [x] Add bounded Kani proofs, Shuttle scheduling checks and properties with independent
  oracles. The proof inventory includes bounds and sampled alternatives.

## Remaining queue

These items are intentionally open; completion of the audit does not imply they were verified.

- [ ] **Saved scans across volume replacement:** investigate a different volume mounted at
  the same path with matching inode numbers. Compare mount identity before reusing descendants;
  add a deterministic fixture for replacement without a directory-name change.
- [ ] **Trash behavior with nested mounts:** review each platform's Trash operation separately
  from permanent deletion. Establish whether it renames or copies, and prevent traversal into
  nested mounts on any copy fallback. The permanent-delete mount checks do not cover Trash.
- [ ] **Windows volumes mounted in directories:** retain the current refusal until ancestor
  reparse-point checks can distinguish volume mounts safely. Verify on native Windows.
- [ ] **Large archive UI latency:** measure expansion near the member cap on the UI thread;
  use the existing frame budget to decide whether construction needs background work.
- [ ] **Optional deduplication:** assess shared archive-visibility selection, device lookup by
  major/minor, dynamic-symbol loading, FNV helpers and cache-header reading. Require a concrete
  reduction in complexity and benchmark changes to scan paths.
- [ ] **Common painter interface:** deferred because the toolkit differences make this a larger
  architectural change. Shared layout and labels already remove part of the duplication.

## Validation and platform limits

The earlier verification pass completed workspace tests on macOS and Linux, clippy and docs on
macOS/Linux/Windows targets, dependency checks, 20 Kani proofs and 10 Shuttle checks. Linux
filesystem fixtures passed 79 checks with one documented limitation: an unprivileged btrfs scan
cannot obtain compressed extent sizes. Root mount-refusal and ext4-device tests passed too.
The Linux X11 window's initial snapshot matched the previous binary byte for byte.

Remaining execution checks:

- [ ] Run the Windows viewer and deletion tests on native Windows.
- [ ] Run the macOS window smoke script in an available desktop session; it takes focus and
  uses the clipboard.
- [ ] Exercise Wayland input, scaling and clipboard behavior interactively.
- [ ] Run local-snapshot mounting on macOS as root in a disposable fixture.
- [x] Build and benchmark the musl/jemalloc releases through the macOS Makefile recipes.
  Both architectures built and ran with exact fixture totals; ARM64 ran natively in the Linux
  VM, x86_64 under emulation. See [the results](benchmarks/macos-cross-musl-20261224.md) for
  versions, timings and limits. The exact CI-pinned Zig version was not tested.

The follow-up pass also checked documentation with all features enabled and added the stale-fill
regression. Performance measurements and the allocator regression are recorded in
[scan-performance.md](scan-performance.md).
