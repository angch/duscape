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

## Follow-up after `eec131b`

- [x] Capture the selected entry's identity before confirmation and recheck it before
  removal. Unix walks from a checked root through directory descriptors and verifies the
  opened directory before descending. Windows holds the ancestors against rename and
  submits deletion through the handle it verifies. A TUI regression replaces a selected
  file after the prompt, and a Unix fixture replaces an intermediate directory with a symlink.
- [x] Disable saved-scan reads and writes for effective UID 0 on macOS. Create recorder
  part files exclusively, with mode `0600` on Unix. Tests cover the UID policy and an
  existing part pathname that is a symlink.
- [x] Stream ZIP central directories within the existing on-disk size cap. Limit each index
  to 131,072 path components and 16 MiB of decoded names. Every possible output tree node
  is charged to the component budget, including implicit directories. Prepare subtrees
  on workers and limit the pass to four outstanding archives until the viewer consumes
  them. Tests cover aggregate truncation and backpressure.
- [x] Open archives with regular-file checks and a nonblocking Unix open. Reuse the
  validated handle for both the central directory and member data. A Unix fixture covers
  rejection of a named pipe without a writer.
- [x] Check picture lengths on the open handle. Native picture reads stop after the limit
  plus one byte, and seekable decoders see a fixed-length view. Tests cover the byte limit
  and file growth while a decoder holds a handle.
- [x] Version the macOS cache stamp with the nested mount table and the device and FSEvents
  log identity of each local volume. A changed mount invalidates both initial display
  and catch-up. A local volume without a verifiable identity forces a fresh walk. The
  deterministic regression keeps the mount path and device number and changes the log ID.

The Linux workspace build, formatting and tests passed with 631 tests and five ignored.
All ten Shuttle checks passed after fixing the pre-existing ext4 channel import for that
feature. The 20,000-file deletion fixture on ext4 took 597 ms for counted deletion and
602 ms for the standard library in this run. Windows GNU and macOS ARM64 were checked from
Linux.

### Verification gaps for this follow-up

- Native Windows runs still need to exercise handle-based deletion on NTFS and other
  filesystems, including directory reparse points, read-only hard links and sharing
  conflicts. Read-only deletion requires filesystem support for the ignore-read-only
  disposition flag.
- Native macOS runs still need to exercise elevated startup with a retained home directory
  and replacement of a mounted volume at the same path, including under a firmlink.
- Unix verifies a leaf through its parent descriptor before unlinking by name. The kernel
  APIs used here do not provide an atomic identity-conditional unlink. Delegated Trash
  backends receive a pathname after revalidation and retain their own race and mount behavior.

## Follow-up after `06e037e`

- [x] Cache cleanup now uses the same bounded header reader as `peek` and `SavedStream`.
  The old 4 KiB read could cut off a valid mount table and cause cleanup to delete the
  scan as damaged. A regression records 72 mounts, sweeps the cache for another scan,
  then streams and fully loads the retained file. Cleanup also leaves newer formats
  alone even when they use a different header layout.
- [x] The archive queue keeps the first request for each path in display order and
  skips paths already being read or awaiting a viewer response. A regression fills all
  four slots with tiles also shown in the list and checks that the next slot goes to
  the first list-only archive. A second test covers relayout during a read and a fresh
  request after a rescan.

The four-ZIP reproduction issued eight requests and produced four reads, down from
seven. Linux passed 634 workspace tests and 623 musl tests, with five ignored in each
run. All 20 Kani proofs and ten Shuttle checks passed. Clippy passed on Linux and for
the Windows GNU and macOS ARM64 targets. The cache test used simulated mount records on
Linux. Cleanup with a large live mount table still needs a native macOS run.

The Linux fixture image now includes `mkfifo` for the named-pipe regression and
collects tools installed under `/bin` by downloaded packages, including `btrfs`.
With the rebuilt image, 79 filesystem checks passed. The known limit on measuring
compressed Btrfs files without root remains.

## Remaining queue

These items are intentionally open; completion of the audit does not imply they were verified.

- [ ] **Trash behavior with nested mounts:** review each platform's Trash operation separately
  from permanent deletion. Establish whether it renames or copies, and prevent traversal into
  nested mounts on any copy fallback. The permanent-delete mount checks do not cover Trash.
- [ ] **Windows volumes mounted in directories:** retain the current refusal until ancestor
  reparse-point checks can distinguish volume mounts safely. Verify on native Windows.
- [ ] **Large archive UI latency:** measure installation and relayout at the new component
  cap in a live desktop session.
- [ ] **Optional deduplication:** assess shared archive-visibility selection, device lookup by
  major/minor, dynamic-symbol loading and FNV helpers. Require a concrete reduction in
  complexity and benchmark changes to scan paths.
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
