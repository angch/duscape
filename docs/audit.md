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
- [x] Record local mounted-volume UUIDs before reading a saved scan, invalidating it when a
  different volume appears at the same mount path. A native macOS fixture replaces two HFS+
  volumes with colliding root inode numbers. Cache format 5 re-walks older saved scans once.
- [x] Share bounded cache-header reading between streaming, peeking and sweeping; handle short
  reads and manifests larger than 4 KiB, reject overflowing varints, and decode names safely.
- [x] Prepare archive folders on the archive workers and install them on the UI thread with a
  path lookup and swap. Discarded prepared folders are freed off-thread. The million-member
  benchmark moved roughly 100 ms of construction out of the UI; installation measured 0.002–0.005 ms.
- [x] Retire archive passes when a folder rescan replaces their subtree, so an index prepared
  before the rescan cannot overwrite the new archive's contents. The regression fails before
  the fix and passes afterward.
- [x] Share Linux block-device resolution across physical placement, ext4 and directory
  prefetch, retaining the descriptor/device check before prefetch reads.
- [x] Isolate Shuttle instrumentation behind an explicit compiler cfg set by
  `make verify-threads`, so ordinary all-feature builds use standard synchronization. The
  previous all-feature focus tests panicked outside Shuttle's scheduler.
- [x] Reject archive compressed lengths and local-header fields that leave the data area;
  use one open descriptor throughout an archive preview. A Kani check covers the shared
  range arithmetic; the malformed-index and local-field regressions fail before the fix.
- [x] Bound the archive workers' result channel and close it before joining blocked senders;
  wake idle workers even if the report callback panics.
- [x] Grow saved-record buffers only as data arrives, validate entry counts before reserving,
  and reject cached paths that escape the scan root. Failed directory decoding publishes no
  path; removing the containment guard makes the regression fail.
- [x] Check the current mount table before native Trash calls on macOS and Linux. Real HFS+
  image and Linux tmpfs/bind fixtures exercise mounted folders and their ancestors; ordinary
  files and links remain eligible.
- [x] Share archive tile visibility across terminal and desktop viewers, including nested
  terminal tiles. Request after the frame layout, so a nested archive is read without first
  entering its folder; the end-to-end terminal regression fails before the fix.
- [x] Share stable FNV hashing for saved scans, builder routing and APFS clone tokens, retaining
  byte-wise versus word-wise inputs and checking known byte vectors.
- [x] Recreate Wayland keyboard and pointer objects when seat capabilities return; cancel held
  keys and clear modifiers/hover on removal. A private compositor fixture caught lost input
  after the first virtual keyboard disconnected and passes after the fix.
- [x] Render native macOS snapshots without activation or saved-window changes, and report
  write failures and invalid scan roots with nonzero status. The fixture samples foreground
  ownership while the app runs and checks absolute/relative PNG output and error cases.
- [x] Share regular-file inspection between previews, archive indexes and extent descriptions.
  Validate the opened descriptor, use nonblocking Unix opens against FIFO replacement, and
  enforce picture byte limits on the read itself if a file grows. Both guards have regressions
  seen to fail when removed.

## Remaining queue

These items are intentionally open; completion of the audit does not imply they were verified.

- [ ] **Trash behavior during mount changes:** macOS and Linux now refuse mounts found in
  preflight. The native API still owns move/copy behavior after that snapshot; this is not
  descriptor-relative protection against a new mount racing the call. Windows Recycle Bin
  behavior and any native copy fallback still need platform-specific verification.
- [ ] **Windows volumes mounted in directories:** retain the current refusal until ancestor
  reparse-point checks can distinguish volume mounts safely. Verify on native Windows.
- [ ] **Optional deduplication:** assess dynamic-symbol loading. Its typed function/data
  pointers have different safety contracts; share only if that reduces complexity without
  obscuring those contracts. Archive tile visibility and stable FNV helpers are now shared.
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
  uses the clipboard. A separate background AppKit rendering fixture now passes
  without activation or clipboard writes (`make test-macos-snapshot`).
- [x] Exercise Wayland keyboard/pointer reconnection, integer scaling and native clipboard in
  a private headless compositor, including a blocked clipboard reader. See
  [the fixture](../fixtures/wayland/README.md). Real devices, fractional scaling and other
  compositors still need interactive checks.
- [ ] Run local-snapshot mounting on macOS as root in a disposable fixture.
- [x] Build and benchmark the musl/jemalloc releases through the macOS Makefile recipes.
  Both architectures built and ran with exact fixture totals; ARM64 ran natively in the Linux
  VM, x86_64 under emulation. See [the results](benchmarks/macos-cross-musl-20261224.md) for
  versions, timings and limits. The exact CI-pinned Zig version was not tested.

The follow-up pass also checked documentation with all features enabled and added the stale-fill
regression. Performance measurements and the allocator regression are recorded in
[scan-performance.md](scan-performance.md).
