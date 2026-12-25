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

## Follow-up after `8d9535b`

### High severity

- [x] **Shared blocks across a rescan boundary.** A folder with hard links, shared
  extents or read failures now triggers a scan from the original root. If only the
  incoming listing reveals the problem, the viewer keeps the old tree until the
  complete recount arrives. The regression creates and removes a hard link across
  sibling folders and compares both sizes, entry counts and the link ledger with
  a fresh scan. An ordinary folder still takes one local walk.
- [x] **Hard links in a saved scan.** Catch-up gathers link sizes and counts from
  changed subtrees before releasing earlier saved listings. Tests compare both
  orders, individual listings and whole subtrees, a new folder and a folder that
  becomes readable again. If the new subtree listings would use more than an
  estimated 64 MiB, catch-up streams a fresh walk from the root. A regression
  forces this fallback before the first directory reaches the viewer.

Saved scans move to version 6. The next macOS scan rebuilds older caches once,
since a previous replay could have saved incorrect link totals or snapshot contents.
Recounting from the root can also take longer than a folder scan, even when all
links are local to that folder.

### Other fixes

- [x] **Late archive reads.** A folder rescan retires its queued reads and marks
  outstanding ones as superseded. An old ZIP listing can no longer take the place
  of a new request at the same path. A replacement ZIP test and a Shuttle check
  cover both the result and the worker wake-up.
- [x] **Snapshot exclusions.** Saved-scan catch-up applies the walk's snapshot
  policy to the change log and newly discovered subfolders. A regression repeats
  the same changes with and without `--snapshots`.
- [x] **Delete confirmation latency.** The terminal and all three desktop viewers
  check the selection and collect file identities on a cancellable worker before
  asking for confirmation. Tests cover cancellation with a reply already queued,
  a replaced scan, a replaced file and a refused entry in a batch.
- [x] **Read failures after a folder rescan.** The same recount refreshes the full
  issue report and failure count together. A Unix test removes and restores
  directory access where the test user cannot read through mode zero.
- [x] **Stale previews.** Both viewer implementations clear the preview and reject
  older replies when a rescan changes the selection to a folder or removes it.
  Tests deliver the old reply after the rescan.
- [x] **Archive visibility.** Desktop keyboard scrolling, list expansion, resizing
  and zooming request newly visible archives. The End-key regression waits for the
  ZIP to load without a wheel event.
- [x] **Unread archives after removal.** Deleting or replacing a folder drops its
  pending and partial archive paths and stops a pass with nothing left to read.
  Tests cover removal before dispatch, a failed delete in a mixed batch, a late
  graft and an empty queue.
- [x] **Terminal selection.** A rescan drops vanished marks, the missing cursor
  and obsolete Shift-range anchors. Regressions check that surviving marks stay
  selected and reversing a range cannot restore a removed path.

### Measurements and verification gaps

On Linux, the sharded release walk of `/usr/share` counted 136,799 entries and
1,792,798,720 bytes in each run (0.930 s, 0.288 s and 0.378 s). With 40,000
marked files, median time on the desktop UI thread before it could process input
fell from 2.419 s to 72.3 ms. Preparation including the worker took 2.006 s
at the median. These were eight warm runs per version during concurrent builds.
The best release layouts of `/usr/bin` at 1.5× took 0.41 ms at 1600 × 1000
points and 0.42 ms at 2560 × 1400.

Linux passed 656 workspace tests and 645 musl tests, with five ignored in each
run. An existing timing assertion for drawing small files missed its deadline
during concurrent builds. It passed in isolation and in full reruns with two test
threads and with default concurrency. The workspace build, formatting, spelling,
dependency checks, 20 Kani proofs and 11 Shuttle checks passed. Clippy and
documentation with warnings denied passed for Linux, Windows GNU and macOS ARM64.
The filesystem fixtures passed 79 checks. The known Btrfs limitation remains.
Unprivileged scans see uncompressed sizes for compressed files.

On X11 under Xvfb, the debug viewer showed the progress box and the release
viewer showed all three selected files in the Trash prompt. Escape restored
the original pixels and left all three files unchanged. Release paints for the
three-tile window took 2.60–14.68 ms.

The saved-scan tests use simulated change records on Linux. Native macOS still
needs a live APFS and FSEvents run, including the first scan after upgrading.
Native Windows still needs NTFS link and delete checks. Interactive confirmation,
cancellation and painting remain unverified on Wayland, Windows and macOS.

## Follow-up after `caa0789`

### High severity

1. **A replacement directory could be deleted under a file prompt.** The selection
   check now compares the scanned kind with the kind on the opened target before
   presenting a question. Failure to identify any target stops the batch. An expanded
   ZIP counts as a single file, and its virtual members stay ineligible even if a real
   directory replaces it. Tests cover replacement before and after confirmation.
2. **Linux could accept a queued answer before displaying the question.** The window
   timestamps input at receipt and accepts affirmative keys and clicks only after
   presenting the first frame of that question. Escape still works while waiting.
   Tests cover both Trash and permanent deletion, queued and fresh answers, clicks
   and repeated paints. The controller probe with a mock display and Trash handler
   went from one premature call to zero, with the prompt on the second frame.
3. **Cache cleanup could delete unrelated files.** Automatic sweeps and explicit
   clearing require the recorder's full naming pattern and file signature. Publishing
   a recording also checks an existing destination. The mixed-directory tests cover
   unrelated `.scan` and `.part` files, including collisions with generated names.

### Selection, accounting and rescans

4. **Desktop Shift ranges.** A refresh reconciles the range anchor and the original
   marks as well as the visible selection. Removing and recreating a marked path
   between rescans no longer includes the new entry in a later range.
5. **Desktop shared blocks.** Initial scans and whole-tree recounts now deliver
   pending small files to the background refiner. The terminal and desktop share
   cancellation, generation checks and the exclusion of separately rescanned
   folders. Tests exercise controlled late results and a Linux reflink pair where
   the filesystem supports it.
6. **ZIP expansion during refinement.** An expanded archive retains its identity
   as a file for block accounting. On XFS two reflinked 6,306-byte ZIPs counted
   8,192 bytes on disk in either delivery order, and each parent required a recount.
   Tests also distinguish a real directory of matching size.
7. **Rescan errors and replacements.** A lost scan root produces an empty tree
   with a reported failure. An inaccessible parent or a folder replaced by a file
   triggers a walk from the root to recover the entry, totals and issue report.
   A missing folder with an accessible parent can still be removed locally.
8. **Saved shared files.** Catch-up compares the membership of hard links and
   shared extents before replay. A change in ownership triggers a fresh walk.
   Stable ownership still permits incremental size updates. Tests cover a removed
   alias, a newly linked file whose origin was trimmed, a new subtree, and a
   simulated APFS clone. Saved scans move to version 7, so the first scan after
   upgrading rebuilds any version 6 cache that might contain incorrect totals.
9. **Truncated saved scans.** Streaming requires a decoded root record carrying
   the catch-up request. A header alone falls back to a fresh scan. Empty streams
   cannot be published or loaded as complete scans.
10. **Incremental fill.** Both viewers refresh a visible ancestor when a descendant
    is filled. New archives enter the reader queue with each batch. A regression
    holds back the final batch and checks the expanded list, nested tiles and
    actual ZIP contents before releasing it.

### Archives, previews and repeated operations

11. **Removed ZIPs.** Rescans locate the backing archive in the displayed tree,
    so even a request from a nested member of a vanished archive relists its
    containing directory. The regression compares the result with a fresh walk.
12. **ZIP64.** The end-record search keeps an extra 20 bytes for the locator and
    validates the referenced record even when classic counts fit. Tests cover
    streaming writers and maximum-length comments. Independent checks read
    an Info-ZIP stdin archive and a Python ZIP with 65,536 members and a
    65,535-byte comment, including member contents.
13. **Hover details.** A stationary pointer gets refreshed metadata when the
    underlying entry changes. A regression replaces a file with a same-name
    directory and checks that it no longer requests a file preview.
14. **Batch removal.** Removing an entry flags pending ZIP paths for a single
    check against the tree at transfer. This avoids a full list traversal per
    deletion. Tests cover path prefixes, replacements and expanded members.
15. **Archive symlinks.** Links remain leaves. Archive indexing and member reads
    require a regular file without following a final symlink. Ordinary file
    previews retain their previous link behavior.
16. **Repeated rescans.** A graft discards the incoming tree's private directory
    identifiers. A later shared-block charge allocates only the identifiers it
    needs. The regression checks stable ledger size and a subsequent refinement.

### Measurements and verification gaps

In release probes, removing 1,000, 2,000, 4,000 and 8,000 pending ZIP paths
and transferring the survivors took median times of 0.12, 0.25, 0.64 and
2.18 ms over nine runs. The earlier 8,000-path probe took 1,160 ms. These are
in-memory operations. The same 2,000-leaf branch grafted 160 times used
4,200 KiB resident at graft 10 and 4,220 KiB at grafts 40, 80 and 160.

Sharded and pipeline release walks agreed before and after on `/usr` (306,290
entries, 14,293,610,496 bytes) and a fixture with 20,000 ZIP names. During
concurrent builds the sharded walk took 0.468–0.646 s before and 0.606–0.701 s
after, and the pipeline took 0.564–0.598 s before and 0.521–0.586 s after.
Building the synthetic archive tree alone took 6–11 ms in both versions.

The Linux workspace passed 679 tests with five ignored on both glibc and musl.
All 20 Kani proofs passed across two runs (seven core proofs, twelve scanner
proofs and one viewer proof). All 11 Shuttle checks passed, along with the
build, formatting, spelling and dependency checks. Clippy and documentation
builds with warnings denied passed for Linux, Windows GNU and macOS ARM64.
The desktop refinement test also passed with its temporary directory on XFS.
The rebuilt filesystem image passed 79 checks. Unprivileged Btrfs scans still
report uncompressed sizes for compressed files.

Core and scanner tests ran under QEMU on i686, ARMv7 and big-endian s390x.
This Cargo layout placed test executables under `debug/build` outside the
cross-architecture script's `debug/deps` search. They were run directly. On
ARMv7 and s390x the host shell could not relaunch the foreign executable, so
the deep-directory child ran directly under the same 100-descriptor limit.
On s390x invoking the target loader directly also avoided redirecting opens
of `/` into QEMU's library directory.

On X11 under Xvfb the Linux viewer displayed the Trash question. Escape restored
the original frame pixel for pixel. The file retained its contents, modification
time and inode. Seven debug paints of the one-tile window at 1180 × 760 took
12.24–43.97 ms. Release layouts of `/usr/bin` at 1.5× took 0.39 ms at 1600 × 1000
and 0.43 ms at 2560 × 1400 in the best of five runs.

The X11 check cancelled the operation. Actual Trash delivery, live Wayland
presentation timing and native Windows and macOS dialogs still need testing.
Windows handle and reparse-point behavior needs a native NTFS run. Saved-scan
tests use controlled change records on Linux. A native macOS run still needs
to verify FSEvents coverage, APFS clone reporting and the first cache rebuild
after upgrading. The earlier open items below remain outstanding.

## Follow-up after `992795c`

### High severity

1. **Queued terminal answers.** The input thread timestamps each event. An affirmative
   press must arrive after the first completed draw of that specific question.
   Repainting keeps the original deadline. Tests cover both queue orders, a key
   arriving during drawing, explicit repeats, Escape during preparation, a second
   question and a fresh answer.
2. **Held keys in Linux dialogs.** X11 tracks key presses, releases and matching
   release/press timestamps. Wayland tags repeats from its timer. The controller
   ignores affirmative repeats for both Trash and permanent removal. With a
   250 ms preparation delay under Xvfb, holding Return, keypad Enter or Y for
   35 ms or 1.08 s made zero mock Trash calls. A new press made one.
3. **Recursive deletion estimates.** Each subtree tracks completed listings against
   the directories that needed listing, including across builders, grafts and fill.
   An incomplete scan yields an unknown count. The dialogs warn that removal
   includes unscanned contents, also for batches. Preparation checks the scanned
   directory number and device where available and checks a claimed empty folder
   on disk. The original depth-limited and excluded-folder probes now warn about
   unscanned contents. Replacements fail preparation. Tests also cover a genuinely
   empty folder, a new child, and a changed device.

### Selection and preview

4. **Terminal prompts.** Delete, quit and preparation hints use the active bindings.
   Tests cover swapped keys, non-letter keys and a conflict where cancellation wins.
5. **Terminal navigation.** Switching focus keeps the same entry by name. Real
   horizontal moves follow the same marking rules as vertical moves. A blocked
   move leaves an automatically placed cursor unchosen. Tests check the action
   targets after moving, switching panels and Ctrl-clicking.
6. **Linux context menus.** The menu records both marked targets and the cursor.
   Dispatch compares them with the current selection, including entry kinds and
   archive boundaries. A vanished row can no longer redirect an action to the
   fallback selection.
7. **Selection after replacement.** The desktop and terminal viewers check entry
   kind and archive origin across a rescan. Marks, the range anchor, saved Shift
   selections and the cursor cannot silently transfer from a virtual member to
   a regular file at the same path.
8. **Archive targets.** Preview, Open and Reveal keep the model's archive boundary.
   The reader records the backing file's device or volume, file number, length
   and modification time. Preview checks the opened handle before reading the
   member. Tests cover text and image previews, missing archives, a rewrite,
   another ZIP and a real directory at the old name. Archive opens also check
   `SF_DATALESS` on macOS before reading an evicted file.
9. **Stationary pointer.** The desktop viewer repeats hit testing after layout
   changes and the second pass. A changed hit updates the details and preview
   delay even without another motion event.

### Scanning, saved scans and archives

10. **Moved ancestors.** A partial rescan checks the chain from the original root
    and the walk's entry rules before scanning and again before handing back a
    graft. A changed ancestor triggers a recount. When a parent became a link
    to a sibling, the result matched the fresh walk at 36,864 bytes and the
    obsolete descendant vanished.
11. **Hard links across filesystems.** Inode numbers are scoped to the filesystem
    through immediate accounting, builder replay, saved scans and fill. In both
    orders two independent inode 377 groups now total 16,384 bytes for equal
    allocations and 20,480 for different allocations.
12. **Small clones with hard links.** The Linux walker probes multiply linked
    candidates before charging them by inode. The XFS case with a small original,
    aliases and a clone now settles at 8,192 bytes, including after a folder
    rescan and a whole recount.
13. **Sparse clones.** The [size rules](sizes.md) count each physical allocation
    once and each distinct logical length once within a folder. Both XFS delivery
    orders gave 8,192 disk bytes and 134,225,920 apparent bytes. Tests cover the
    immediate, sharded and second-pass paths.
14. **Child-only events.** If the change log cannot establish membership or kind
    from a parent listing, catch-up restarts from the original root before
    publishing results. Controlled additions, disappearances and changes of
    kind match a fresh walk in replay and the next recording.
15. **Mounted images.** Version 8 of the saved scan records mount exclusions
    and device scope. The first scan after upgrading rebuilds earlier versions.
    A mount-sensitive subtree walk or rescan uses the original root. The two
    controlled image cases each stayed at 8 MiB through the next saved scan.
16. **Failed fill.** Partial and outright failures retain the estimate, record
    the issue and keep the folder eligible for retry. A complete retry replaces
    the estimate. Tests include the final batch. The original partial fill
    retained 393,216 bytes and recorded one failure.
17. **Final totals.** The serial helper and `--issues` now finish small-file
    refinement. The headless XFS regression reports 8 KiB for two 8 KiB clones.
18. **Depth zero.** `--max-depth 0` and `1` both list only the root. Initial
    scans, whole rescans and the headless report agree, including when a root
    file grows between scans.
19. **Depth-limited replay.** Both listing and subtree requests are filtered
    before I/O. The controlled depth-two case made 70 reads and none at or
    below the boundary.
20. **Prefixed streaming ZIP64.** The bounded end-record search accepts an
    absolute locator or a payload-relative locator when the record end and
    offset shift agree. Tests include a maximum-length comment and an extensible
    record. The index and member read succeeded on all four original archives.

### Measurements and verification gaps

Workspace formatting, build, tests and Clippy with warnings denied passed.
On Linux, 714 tests passed and five were ignored on each of GNU and musl.
The passing tests include the headless checks with an XFS fixture. Rustdoc
with warnings denied and all-target Clippy passed on Linux and for the
Windows GNU and Apple Silicon cross-targets. All 20 Kani
harnesses and 11 Shuttle checks passed. Spelling and dependency checks passed
with the existing duplicate-dependency and unused advisory exceptions reported
by `cargo deny`. The Linux filesystem suite passed 79 checks. Unprivileged
btrfs still reports uncompressed sizes for compressed extents.

The [before](benchmarks/angch-noble-20261225-audit5-before.md) and
[after](benchmarks/angch-noble-20261225-audit5-after.md) warm runs measured
`/usr` with release builds. The pipeline, sharded and refined scans agreed on
306,290 entries and 14,293,610,496 bytes in both builds. The diskus control
varied substantially, so we also alternated the two binaries over 12 pairs.
Median sharded time went from 175 to 169.5 ms and median refined time from
175.5 to 179 ms. The spread precludes a clear speed claim. Cold and elevated
benchmarks were omitted.

At 1.5×, release layouts of `/usr/bin` took 0.30 ms at 1600 × 1000 and
0.33 ms at 2560 × 1400 in the best of five runs. Five release X11 paints
under Xvfb took 2.02–3.58 ms.

The terminal tests use a test backend. A terminal that reports repeats as
ordinary presses cannot identify them as repeats, and receipt time cannot
date input still buffered upstream. The X11 dialog probe used mock Trash.
Live terminal, Wayland, macOS and Windows confirmation and hover timing,
actual Trash delivery and native NTFS file identity still need testing.

The saved-scan probes used controlled change records on Linux. Native macOS
checks remain for FSEvents, APFS clones, firmlinks, image and snapshot mounts,
`-x`, the first version 8 rebuild, fallback directory listing and evicted iCloud
ZIPs. Archive stamps cannot detect a rewrite preserving all checked metadata.
Open and Reveal hand a path to the OS, so changes after handoff remain possible.
The cross-architecture QEMU suites were not rerun in this round.

## Follow-up after `e25fd99`

### High severity

1. **Replacement before confirmation.** A scanned file now retains its file
   number alongside the packed name. Preparation compares the number, the
   listing device where available and the regular file's length. An expanded
   ZIP also has to match the stamp of the handle used for its index. Tests
   cover an unchanged file, a growing file, same-length replacements and a
   replaced archive. The post-confirmation identity checks still apply.
2. **Unchosen desktop rows.** A blocked arrow or jump leaves an automatically
   placed cursor unchosen. At both ends of the list, Ctrl-click after a
   blocked move includes only the requested row in the deletion batch and
   question.

### Completion order and disk accounting

3. **Desktop removal during a rescan.** The deletion tracks overlapping
   refreshes. If the fresh listing arrived first, completion credits the
   successful operation once and preserves any new occupant until another
   listing resolves the overlap. Tests cover absent and replaced rows,
   including a nested file with the same size.
4. **Terminal shutdown.** Quit sets the loop flag without waiting for space
   in the bounded event channel. The event worker exits on channel closure.
   The production loop replay returned with both 98 and 99 pending batches
   behind the answer. Previously the 99-batch case timed out at five seconds.
5. **Hard links across snapshot exclusions.** Eligible multiply linked
   files are probed on both sides of the exclusion. The inode and extent
   ledgers cover prefixes of the same ancestor chain, so the deeper prefix
   determines which ancestors have already paid. Tests cover both branch
   orders, 8 KiB and 128 KiB allocations and a clone outside the scan.
   A model test also drops one name's extent result in both arrival orders,
   with and without deferred accounting.
6. **Late refinement.** A queued file carries its device, inode, allocation
   and length. Before returning a shared extent the worker checks the handle
   used for FIEMAP, including the link count. Equal-size and larger
   replacements leave the first pass unchanged until a fresh scan.
   One regression expands a ZIP while its probe is pending, then replaces it
   with a clone of the same length.
7. **Delayed ZIP expansion.** Installation compares the index handle's
   identity and length with the original listing. A mismatch discards the
   index and schedules a recount. A worker regression replaces a ZIP before
   its first visibility request and checks the new listing and totals.

### Saved scans and local snapshots

8. **Replaced directories.** Before publishing a child-only change, replay
   checks each affected branch against the parent rows, rejecting replacement
   links and changed directory numbers. A mismatch restarts at the scan root.
   Version 9 discards older saved scans that could retain stale rows.
9. **Boundary events.** Changes filtered out by a depth or snapshot boundary
   request the nearest included parent once. Tests cover both a listing and
   a subtree event without entering the excluded folder.
10. **Mixed read failures.** An ordinary saved listing with any failed entry
    is retried even when other entries succeeded and no new event arrived.
    The recovered row survives the next recording.
11. **Renames during fill.** The fresh listing must account for the retained
    rows before replacing the trimmed estimate. Drift cancels the fill and
    triggers one recount. Tests cover the final batch and an earlier batch
    with a late reply still pending.
12. **Snapshot read failures.** Per-entry failures and issue details survive
    filtering and the final graft even if no file is retained. A second visit
    for child discovery does not double-count them.
13. **Renamed snapshot folders.** An event naming a live folder also marks
    its historical counterpart by file number before the unchanged-time
    shortcut. A simulated rename and write now counts the same 700 overwritten
    bytes as the old-name control.

### Selection, navigation and archives

14. **Single terminal mark.** Preview and caption use the lone marked row
    even when the cursor is on the file just unmarked. The regression checks
    the action target too.
15. **Double-click state.** Keyboard moves, range and folder changes end a
    pending click sequence. A double-click on a file updates selection and
    redraws. Tests cover repeated folder names and a cleared range.
16. **Archive selection on rescan.** Both viewers compare the backing row
    as a file across expansion, checking available identifiers and keeping
    the archive boundary for members. An unchanged ZIP keeps its mark and
    cursor. A replacement with a different identity requires a new choice.
17. **Finder and Copy.** An empty selection can use the validated current
    folder. Rejected archive targets cannot fall back to a replacement at
    the old pathname.
18. **Repeated Reveal requests.** Each action resolves a backing file once
    before opening it. The Linux trace of 10,000 marked members went from
    10,000 opens to one. Five untraced debug runs had a median of 4.75 ms.
19. **Small XFS clones.** Only btrfs keeps the inline-data shortcut. XFS
    tests cover one byte and both sides of the 2 KiB cutoff. The filesystem
    fixture compares the pair with the allocation of one source file.
20. **Exclusion notes.** A local rescan recounts from the root when either
    subtree contributes to the bounded issue report. Adding and removing
    `#snapshot` now matches the notes from a fresh walk in both directions.
21. **Deletion counts.** Folders track virtual archive rows separately so
    expanding an archive changes the visible count without changing the
    physical deletion estimate. Tests include removal and grafting.
22. **Empty desktop folders.** Right descends from an open row only when
    the next row is its child. An empty folder keeps the cursor.
23. **Stationary hover.** Zoom in, zoom out and reset repeat hit testing
    after layout, refreshing details and preview without pointer motion.
24. **Zoom limit.** The board checks how many entries remain. Five steps in
    a six-file folder now leave exactly one entry.
25. **Shifted bindings.** Explicit Shift plus an ASCII letter accepts either
    letter case with Shift. Tests cover the displayed confirmation, matching
    and cancellation precedence.
26. **Dismissing errors.** The terminal renders the configured dismissal
    bindings and still accepts Escape.
27. **ZIP64 extensions.** A shifted locator has a separate bounded search
    for up to 64 KiB of extensible data before it, independent of comment
    length. Index and member reads passed the eight combinations of prefix,
    extension and maximum comment on the Info-ZIP stream.

### Verification

On Linux x86-64, formatting, the locked workspace build, strict all-target
Clippy and 746 tests passed. Five tests were ignored by default. The musl
suite passed 735 tests with five ignored. All 11 Shuttle checks passed.
Clippy and all-feature rustdoc with warnings denied passed on Linux GNU and
for the Windows GNU x86-64 and macOS arm64 targets. All 20 Kani proofs
passed across three runs, seven for the common library, twelve for the
scanner and one for the shared viewer. Spelling and cargo-deny checks
passed with the existing dependency warnings.

The full Linux filesystem image passed 82 checks, including the new hard
link and tiny-clone fixtures. The existing limitation remains for unprivileged
btrfs scans, which see the uncompressed size of compressed blocks. The
original confirmation probe now needs a fresh scan to reach its separate
post-confirmation check. The stale selections were refused before the prompt.

The cross-architecture script built the binaries but looked in the wrong
Cargo output directory. Running them directly under QEMU covered the common
and scanner suites on 32-bit i686 and ARMv7 and big-endian s390x. On ARMv7
and s390x the host shell could not re-execute the guest test binary. The
deep-directory test passed when invoked directly under the same 100-descriptor
limit. Using the s390x dynamic loader directly kept the emulator's library
directory from replacing the root used for directory-relative lookups.

### Measurements

The [baseline](benchmarks/angch-noble-20261225-before-round-six.md) was
rebuilt from `e25fd99` with the same release flags as the
[updated binary](benchmarks/angch-noble-20261225-after-round-six.md).
Pipeline, sharded and refined scans of `/usr` agreed on 306,290 entries,
14,293,610,496 bytes and 19 hard-linked files. Five warm runs averaged
265.7 and 247.9 ms sharded, 273.0 and 258.4 ms refined, respectively.
Host load varied substantially. Earlier three-run means under contention
were 604.2 and 650.1 ms refined. These samples establish no reliable
speedup. Cold-cache and elevated scans were outside this comparison.

Recording the file number adds eight bytes per packed entry. Ten pairs
of warm refined scans with alternating execution order and GNU time
gave median peak resident sizes of 60,908 and 64,486 KiB. Median CPU
time was 1.23 seconds for both builds, with wall times of 260 and 255 ms.

The release layout test on `/usr/bin` measured a 0.50 ms first pass at
1600 × 1000 points and 0.44 ms at 2560 × 1400. Five Xvfb pairs on
`common/src` produced the same two X11 images across both builds. The
only varying pixels were one elapsed-time digit in the status line.
Median final paint time was 2.42 ms before and 2.41 ms after.

### Remaining verification gaps

The new tests exercise temporary files, a controlled delivery order, a
terminal test backend and shared window state. Live key repeat, real OS
Trash delivery, Finder, Copy, Quick Look, Wayland and native Windows window
behavior still need interactive verification. Run native Windows checks on
NTFS and ReFS, including the 128-bit file number path and reparse points.
The saved-scan cases inject change records on Linux. Check the first version 9
rebuild, actual FSEvents coalescing, APFS identity and overwritten extents,
image mounts and the elevated snapshot pass on macOS.

A missing scan-time file number limits replacement detection. A regular
file rewritten in place at the same length can retain all the identifiers
we check. Archive stamps add modification time after indexing, but cannot
detect rewrites preserving every checked field. The existing limits on
last-moment path changes at unlink and OS handoff still apply. A stale
refinement is skipped until a rescan. The extra 64 KiB ZIP64 bound applies
to finding a displaced record, independently of the ZIP comment limit.

## Follow-up after `43a5566`

### High severity

1. **Permanent deletion after confirmation.** A directory confirmed empty
   is removed with an empty-directory operation. A new child makes removal
   fail without touching that child. The permanent path checks an indexed
   ZIP's stamp again through an open file, relative to the verified parent on
   Unix and through the deletion handle on Windows. Tests cover a new child,
   an equal-length ZIP rewrite with a changed timestamp and both unchanged
   controls. Neither refusal increments the removal tally.
2. **Virtual snapshot paths.** Each target records whether it came from the
   tree's virtual snapshot branch. Both the container and a snapshot below
   it stay read-only if a real directory later appears there. A directory
   already present when scanned remains an ordinary target.
3. **Terminal resize.** The board lays out before the list resolves its
   highlight, preview and scroll position. Hit testing uses the frame's
   dimensions. A resize during drawing retries the frame before marking
   a question as presented. The regression shrinks a 100-row view from
   240 × 80 to 80 × 20 cells and checks the first visible row through the
   delete question.

### Selection and previews

4. **Blocked desktop jumps.** A plain Home or End clears the previous
   range even at the boundary. An automatically positioned cursor stays
   unchosen on a blocked jump.
5. **Terminal marks.** Status and folder rescan use the same lone mark as
   the preview and deletion. A worker test changes two folders and checks
   which one the rescan updates.
6. **Desktop marks.** When the pointer has no active preview, the caption
   and preview follow the sole effective mark, including a marked folder
   containing another mark. The existing cached mark count tracks that row.
7. **Duplicate basenames.** Both desktop confirmation formats show
   scan-relative paths for batches. Equal-sized files named `item` in
   different directories now give distinct questions.
8. **Linux resize.** Resizing or changing decorations synchronizes the
   preview after hit testing changes. The X11 regression checks immediate
   and deferred layouts and discards the old file's delayed reply.

### Disk accounting and refreshes

9. **Removing hard links.** The ledger counts names within each folder.
   An unlink changes entry counts everywhere along its path and releases
   bytes only below the last ancestor that still holds an alias. Tests
   cover small and indexed link groups, repeated names in one directory,
   untracked aliases and unrelated files. Removing a subtree with shared
   charges or a file in a potentially shared extent group also schedules
   a whole recount. Session credit for freed bytes remains an estimate.
10. **Volume readings.** A successful removal already reflected in a
    whole scan adds to the session total without changing the comparison
    against that scan's volume reading. Controlled readings cover both
    delivery orders, replacement occupants and partial rescans.
11. **Partial extent information.** When a hard link connects two previously
    independent charges, the ledger merges their locations and corrects
    every ancestor charged twice. Later aliases inherit the extent even
    when their own probe fails. Tests cover all six orders in inline and
    merged builds, including aliases and a clone under the same parent,
    and a logical length changed by a trailing hole.
12. **Snapshot lookalikes.** Linux checks the type of a matching name
    without following links before suppressing extent probes. The XFS and
    btrfs fixtures account for the marker's own blocks and verify that
    an ordinary file or symlink named `#snapshot` leaves clone accounting
    intact.
13. **Vanished exclusions.** A rescan of a missing snapshot placeholder
    rechecks the parent policy through a whole scan. Tests compare issues
    and totals with a fresh scan, including the small-file refinement pass.
14. **Failed ZIP reads.** The worker distinguishes a disappeared path,
    a new directory, a changed file and an invalid index. A failed index
    read can still supply the file stamp for comparison. Changed listings
    trigger a recount. An unchanged invalid ZIP stays a file without
    starting a retry loop.

### Saved scans and local snapshots

15. **New sharing during fill.** Fill accepts a new hard-link group only
    when all its names are among the additions. An alias of a retained
    file, a link across folders or a newly shared extent requires a recount.
16. **Replaced fill directories.** The saved estimate retains the opened
    directory's own ID, including at the scan root and where a mount
    covers a different parent row. Fill checks that ID and the device
    before publishing additions.
17. **Retries without events.** Failed listings carry their paths into
    catch-up planning and get the same branch checks as event-driven
    changes. Tests replace a failed directory and inspect both the
    recovered tree and the next recording. Cache version 10 discards
    earlier saved scans once to rebuild potentially stale rows.
18. **Deletion followed by recreation.** A name that exists again when
    a delayed result arrives triggers a parent refresh. Requests in a
    batch are combined under their common ancestor. Tests deliver old
    2 MiB rows after recreation as 4 MiB during catch-up and during both
    intermediate and final fill batches.
19. **Historical versions.** The snapshot tree groups deleted versions by
    file ID and allocation, counting each logical length within a group
    once. The 4, 8 and 8 KiB sequence now costs 12 KiB in either order.
    Two lengths of 4,000 and 1,000 bytes in the same allocation contribute
    5,000 apparent bytes in both orders.

### Input and labels

20. **Linux double-clicks.** Pair presses only for the same hit target,
    modifiers and layout generation. Intervening keyboard input and
    rescan changes break the sequence.
21. **Terminal double-clicks.** Use input receipt times and require the
    same panel. Two queued presses two seconds apart stay separate, as
    do a row click and a tile click on the same entry.
22. **Terminal filename spelling.** Rows, captions and status use the same
    printable representation. A newline in `ab` followed by `cd` becomes
    `ab?cd`, keeping it distinct from a sibling named `abcd`.

### Verification

The locked workspace build, formatting, strict all-target Clippy and
all-feature rustdoc with warnings denied passed on Linux x86-64. GNU and
musl each passed 770 workspace tests with six ignored by default. All
31 Linux viewer tests passed under Xvfb, including the opt-in preview
test. All 20 Kani harnesses and 11 Shuttle checks passed. Clippy and
rustdoc also passed for Windows GNU x86-64 and macOS arm64. Spelling
passed, and offline cargo-deny passed with the existing dependency
warnings.

The filesystem matrix passed 86 checks with no failures. The one known
limitation is unprivileged btrfs zstd accounting, where stat reports the
uncompressed allocation. The root compression checks passed. Under QEMU,
i686, ARMv7 and big-endian s390x each passed 202 common and 188 scanner
tests. The deep-tree helper ran directly under each emulator with a low
descriptor limit because the guest cannot re-execute itself here.

### Measurements

The five-run /usr matrices
[before](benchmarks/angch-noble-20261225-before-round-seven.md) and
[after](benchmarks/angch-noble-20261225-after-round-seven.md) both counted
306,290 entries and 14,293,610,496 bytes. Warm sharded and refined means
changed from 315.5 and 281.0 ms to 202.9 and 224.8 ms. Cold means rose
from 940.6 and 841.7 ms to 1,097.3 and 971.2 ms. The VM also ran proofs
during these measurements, so these comparisons do not isolate the code
change.

For a separate tree-only run, four directories held links to the same
5,000 files of 4 KiB each. Another 500 directories each held a link to
the first file. The mean of ten builds per version rose from 4.76 to
5.14 ms for 21,004 entries. Both charged 20,480,000 bytes. The ledger
now retains enough information to account for individual unlinks.

The release layout test on `/usr/bin` at 1.5× took 0.52 ms for the first
pass at 1600 × 1000 points and 0.53 ms at 2560 × 1400. The median final
paint of five Xvfb snapshots of `common/src` was 1.92 ms.

### Remaining verification gaps

- The Linux tests use disposable fixtures, controlled volume readings,
  simulated event ordering and a terminal test backend. Check physical
  keyboard and pointer input, rapid interactive resizing and Wayland.
  Control-character replacement with `?` is lossy.
- Check native macOS cache rebuilding, FSEvents, APFS mounts, snapshot
  IDs and the elevated snapshot walk. The saved-scan and snapshot tests
  inject listings and events on Linux. Native Trash delivery remains
  unverified.
- Verify Windows deletion handles, reparse points and NTFS and ReFS IDs
  on Windows. The separate static review item W1 remains open. Replace
  an ordinary NTFS directory at the same path and compare its ID after
  a folder rescan and a whole scan.
- Files without useful scan-time IDs, rewrites preserving the entire
  checked archive stamp and last-moment changes at Unix unlink or OS
  handoff remain subject to the previous limits. A failed archive open
  without evidence of replacement leaves the row for a later rescan.

## Follow-up after `6066a98`

### Medium severity

1. **Volume accounting after an unlink.** The viewers keep the session
   estimate separate from the reduction in the tree's charge. Removing
   the first of two hard links leaves the volume comparison unchanged.
   If a desktop folder graft already changed that charge, a new whole
   scan refreshes the volume reading. The terminal title displays the
   recorded volume reading directly. Controlled checks cover both names
   of a hard link, a rescan arriving before the removal reply, and a
   session estimate larger than the observed charge.
2. **Sharing changes during fill.** Trimmed folders remember the
   non-default sharing metadata of their retained rows. A fresh listing
   must agree on link counts and extent identities as well as sizes and
   inodes. Saved-scan tests cover a new, removed, replaced and unchanged
   clone extent and a changed link count. The cache format is unchanged.
3. **Equal-sized historical versions.** The snapshot builder uses mapped
   physical ranges to identify an allocation across snapshots. Equal
   file IDs and lengths can now have separate charges. The tests inject
   matching and disjoint allocations, reverse snapshot order and check
   the full-charge fallback when the mapping is unavailable. Each
   distinct apparent length still contributes once per allocation.
4. **Canceled rescan replies.** Walk and fill results with retired IDs
   release their payloads on the background disposal path. A regression
   delivers both after a replacement scan starts and checks that the
   current tree and request survive.
5. **Deletion reconciliation.** A saved catch-up that overlaps a deletion
   yields to a fresh whole scan. Fill skips a listing that may predate a
   deletion and coalesces the affected parents for a worker rescan. The
   UI thread does no filesystem queries for this reconciliation. Tests
   deliver stale listings for absent and recreated names, including
   intermediate and final fill batches.

### Low severity

6. **Desktop Rescan Selected.** The sole effective mark takes precedence
   over the cursor. A worker test changes two folders, unmarks the one
   under the cursor and checks that the marked folder alone is refreshed.
7. **Terminal click pairs.** A resize clears the pending click and a new
   board generation breaks the pair. The regression hits the same folder
   in the same panel on both sides of the resize, then checks that the
   next pair in the stable layout can still open it.

### Verification

The locked workspace build, formatting, strict all-target Clippy and
all-feature rustdoc passed on x86-64 Linux. GNU and musl each passed
776 workspace tests with six ignored by default. The Xvfb run passed
all 31 Linux viewer tests. All 20 Kani harnesses and 11 Shuttle checks
passed. Strict Clippy and rustdoc also passed for Windows GNU x86-64 and
macOS arm64. Spelling passed, and offline cargo-deny passed with the
existing dependency warnings.

The Linux filesystem matrix passed 86 checks with no failures. The
known unprivileged btrfs zstd limitation remains because stat reports
uncompressed allocation. The root compression checks passed.

### Measurements

The five-run /usr matrices measured 306,290 entries and 14,293,610,496
bytes before and after. Mean warm sharded and refined times were
385.8 and 421.1 ms before, and 313.8 and 309.8 ms after. Mean cold times
were 1.767 and 1.344 seconds before, and 1.103 and 1.149 seconds after.
The VM also ran formal checks, so these runs do not isolate the change.
[Before](benchmarks/angch-noble-20261225-before-round-eight.md)
and [after](benchmarks/angch-noble-20261225-after-round-eight.md).

The release layout test on `/usr/bin` at 1.5× measured first passes of
1.00 ms at 1600 × 1000 points and 0.72 ms at 2560 × 1400. The median
final paint of five Xvfb snapshots of `common/src` took 3.66 ms.

### Remaining verification gaps

- Run the historical allocation pass on a native APFS volume with real
  snapshots. Check same-size rewrites, compressed or unmappable files
  and large snapshot sets. Unmapped files are charged in full, and
  distinct mappings that overlap only in part can still overcount.
- Exercise native macOS FSEvents and fill during real deletions, and
  measure the cost of restarting catch-up on a large saved scan.
  The regressions deliver controlled worker replies.
- Check physical terminal resizing and pointer input and native Windows
  and Wayland behavior. The previously documented Windows directory-ID
  check remains open.
- Session deletion credit remains an estimate. The volume comparison
  uses the observed tree charge until a new volume reading replaces it.

## Audit of `65affaf`

This pass reviewed the accumulated fixes through round eight. It focused
on allocation accounting, saved-scan and rescan handoff, worker
lifecycle, and platform-specific verification. The findings below remain
open. This commit records the audit.

### Medium severity

1. **An in-place ZIP rewrite can leave stale allocated bytes.**
   `FileTree::matches_archive` compares the file ID, device and logical
   length. It does not compare allocated bytes. In a Linux fixture the
   ZIP became a sparse regular file without changing its inode or
   131,186-byte length. The archive reader rejected its index and
   declined a refresh. The existing tree showed 135,168 bytes on disk
   and a fresh scan found zero. Check allocated size when the walker and
   the archive handle report comparable values. Cover both successful
   and failed index reads, and preserve the no-retry behavior for an
   unchanged invalid ZIP. See `common/src/model/files/file_tree.rs`,
   `archive_changed` and `matches_archive`.
2. **Unmapped hard-link aliases are double-counted within a snapshot.**
   The historical version path sets `links` to one even when extent
   mapping returns no result. In the injected snapshot test, two names
   with the same inode and link count of two each supplied 4 KiB. The
   tree charged 8 KiB. File identity is sufficient within a single
   immutable snapshot to account for those two names once. Scope the
   fallback to the individual snapshot so it cannot merge equal-sized
   rewrites across snapshots. See `scanners/src/snapshots.rs`, `compare`.
3. **Deleted clones and overwritten versions use separate block
   accounting.** The historical allocation map and the macOS
   written-over range ledger do not share sightings. An injected listing
   attributed one 4 KiB allocation to both a deleted clone and a
   written-over version. The builder charged 8 KiB. Coordinate the two
   accounting paths while preserving the per-snapshot and apparent-size
   views. The test models the overlap. A native APFS fixture still needs
   to verify the mapped addresses for both files. See
   `scanners/src/snapshots.rs`, `compare`, and
   `scanners/src/snapshots/macos.rs`, `with_lookups`.
4. **A failed worker launch can leave a pass registered indefinitely.**
   Walk, fill, archive and snapshot requests register their IDs before
   spawning a thread. The launch sites discard the spawn error, so a
   failed launch has no completion to remove the ID or unblock covered
   requests. Return the launch error, retire the request and surface a
   message. Add an injected launch failure so the test needs no system
   resource exhaustion. See `scanners/src/rescan.rs`, `spawn_checked`,
   `spawn_fill`, `spawn_archives` and `spawn_snapshots`. Source review.
5. **The macOS snapshot inventory still runs on the drawing thread.**
   `Rescans::start_idle` calls `snapshots::list` synchronously before
   dispatching the mount and walk. The list opens the volume and loops
   over filesystem snapshot records. It can also rerun when the volume
   has no snapshot rows to remember. Move discovery to the snapshot
   worker and keep its result scoped to the current tree. Source review.
   Native I/O latency was not measured.
6. **Some large rescan payloads still drop on the drawing thread.**
   Round eight moves stale outcomes off-thread after they reach
   `Rescans::finish`. The desktop scan-generation filter can discard
   snapshot trees, archive batches and fill batches before they reach
   that code. A successful whole-tree graft also returns only the old
   root folder for background disposal, dropping the old ledger and
   pending archive paths inline. Move entire retired payloads and old
   trees through the background disposal path. See
   `viewers/shared/src/scan.rs`, `current`, and
   `common/src/model/files/file_tree.rs`, `graft`. Source review.

### Low severity

7. **The over-count warning ignores the network-volume guard.**
   `outside_scan` hides volume comparisons for a network share.
   `counted_beyond_volume` can still report an over-count against the
   same sample and label it shared or compressed blocks. A model check
   with 135,168 bytes found against a 100,000-byte network-volume sample
   hid the outside-scan figure but returned a 35,168-byte warning. Use
   the same comparability guard for both diagnostics. See
   `common/src/model/files/file_tree.rs`, `counted_beyond_volume`.

### Verification and limits

The locked GNU Linux workspace suite passed 776 tests, with six ignored.
The audit also ran the ZIP allocation check on a disposable file on
Linux and used injected listings for both historical allocation cases.
Formatting and diff checks passed. Native APFS, Windows and Wayland
checks remain open. The earlier Windows directory-identity item remains
open separately.

## Follow-up after `f1083d1`

### Medium severity

1. **ZIP allocation checks.** The index stamp reads allocated bytes from
   the same handle when the Linux ext4 or XFS walker uses that measure.
   Both successful and failed index reads compare the result against the
   old row. The regression preserves inode and logical length across
   sparse rewrites, covers a valid and an invalid index, and checks that
   the refreshed invalid row does not trigger another recount.
2. **Unmapped snapshot aliases.** The snapshot tree preserves known hard
   links in a separate inode namespace for each snapshot. Two names for
   the same unmapped 4 KiB file charge 4 KiB within a snapshot. Two
   snapshots with no physical mapping stay separate.
3. **Overlapping historical blocks.** Written-over ranges are collected
   after subtracting the live file's ranges. The builder compares them
   with mapped deleted files and other written-over rows at each common
   ancestor. The test injects a partial overlap, reverses snapshot order,
   and checks the root and each snapshot's disk and apparent totals.
   An extent map that exceeds a deleted file's recorded charge cannot
   reduce another entry's charge.
4. **Worker launch failures.** Walk, saved catch-up, fill, archive and
   snapshot launch errors now retire the failed request and surface a
   status message. A failed replacement leaves an existing narrower
   walk active. Unread archives and pending snapshot work remain
   available for retry. The regression injects launch failures without
   exhausting system resources.
5. **Snapshot discovery.** A worker finds the APFS volume and inventories
   its snapshots. Only a current reply can publish names, and an empty
   inventory is remembered until the whole tree is replaced. The test
   drops an old inventory result and checks that an empty inventory
   does not start another request.
6. **Retired scan payloads.** The desktop generation filter sends all
   stale rescan outcomes to background disposal. A successful whole
   replacement transfers the old tree, including its ledger and
   pending archive paths, to the same disposal path. Tests deliver
   retired snapshot, fill and archive reports, and check the
   whole-replacement result.

### Low severity

7. **Network volume warnings.** Both volume comparisons suppress
   diagnostics on network shares. The control checks that the warning
   still appears when the same size and volume sample are local.

### Verification

The locked workspace build, formatting, strict all-target Clippy and
all-feature rustdoc passed on x86-64 Linux. GNU and musl each passed
781 workspace tests with six ignored by default. All 31 Linux viewer
tests passed under Xvfb. All 20 Kani harnesses and 11 Shuttle checks
passed. Strict Clippy and rustdoc also passed for Windows GNU x86-64
and macOS arm64. Spelling passed. Offline cargo-deny passed with the
existing dependency warnings.

The filesystem matrix passed 86 checks with no failures. The known
unprivileged btrfs zstd limitation still applies because stat reports
the uncompressed allocation. The root compression checks passed.

### Measurements

The five-run /usr matrices both counted 306,290 entries and
14,293,610,496 bytes. Warm sharded and refined means were 313.7 and
318.6 ms before, and 421.7 and 391.8 ms after. Cold means were 1.414
and 1.311 seconds before, and 1.534 and 1.801 seconds after. In a
separate five-run warm comparison that alternated version order, the
means were 850 and 808 ms before, and 640 and 656 ms after. Build,
proof and fixture jobs shared the VM. The two comparisons give
different directions and do not isolate the change.
[Before](benchmarks/angch-noble-20261225-before-round-nine.md)
and [after](benchmarks/angch-noble-20261225-after-round-nine.md).

The release layout test on `/usr/bin` at 1.5× took 0.56 ms for the
first pass at 1600 × 1000 points and 0.59 ms at 2560 × 1400.

### Remaining verification gaps

- Native APFS still needs end-to-end checks for same-size writes,
  deleted clones, hard links, and files without an extent map. A
  deleted clone's overlap with a different live file remains outside
  this accounting. Distinct deleted mappings with partial overlap can
  also overcount each other. Snapshot inventory latency and range
  accounting cost have not been measured on a large native volume.
- The new ZIP allocation comparison is limited to Linux ext4 and XFS.
  Other filesystems and platforms still use the existing device,
  file-ID and length comparison for the scanned row.
- Native Windows and Wayland behavior and the earlier Windows
  directory-ID check remain open. The automated launch-failure test
  covers the request's worker launch.

## Audit of `34a5632`

This pass reviewed the accumulated fixes through round nine and focused
on how tree entries cross into filesystem workers, what can still run on
the drawing thread, and the lifecycle of the new snapshot passes.
Findings remain open.

### Medium severity

1. **A historical ZIP can trigger a whole live rescan.** The snapshot
   graft transfers ZIP paths from its synthetic tree into the normal
   archive queue. When such a row is visible, the archive worker looks
   for it under the live root. Its absence is interpreted as a changed
   live entry and schedules a whole rescan. A controlled snapshot-tree
   test delivered the actual archive error and observed the subsequent
   whole-scan reply on Linux. The cycle can recur if the historical
   row becomes visible again. Keep synthetic snapshot paths out of
   the live archive queue. See `common/src/model/files/file_tree.rs`,
   `graft`, and `scanners/src/rescan.rs`, `archives_read`.
2. **Preview and Open lose a snapshot entry's virtual identity.**
   Deletion pins snapshot origin in the selected target. The shared
   Preview, Open and Reveal target retains the archive boundary but
   represents a snapshot entry as an ordinary path. If that spelling
   later exists in the live tree, these actions can use an unrelated
   object. Carry the virtual origin in the shared target and reject
   live-path fallback for it, including the current-folder fallback.
   Source review. See `common/src/preview.rs`, `Target::in_tree` and
   `Target::on_disk`, and `viewers/shared/src/menu.rs`, `resolve_paths`.
3. **Subtree deletion and partial grafts still do large amounts of work
   on the drawing thread.** `Folder::delete_below` drops the detached
   subtree before returning. A 400,000-row in-memory removal took
   54–61 ms across two debug-build runs with no disk deletion. A
   partial or snapshot graft also traverses the incoming folders to
   renumber them, and drops the incoming tree's remaining ledger and
   indexes inline. The graft cost was established by source review.
   Move subtree disposal and graft preparation off-thread. See
   `common/src/model/files/file_or_folder.rs`, `delete_below`, and
   `common/src/model/files/file_tree.rs`, `graft`.
4. **A failed refinement launch leaves the pass active indefinitely.**
   `Refiner::start` sets a positive remaining count and a cancellation
   token before attempting the launch. `Refiner::spawn` discards the
   spawn error, so a failed launch has no final reply to clear the
   state. This path is separate from the round-nine rescan launch
   handling. Propagate the launch error and test it with an injected
   failure. Source review. See `scanners/src/rescan.rs`, `Refiner`.
5. **Desktop relayout still reads the volume on the drawing thread.**
   `Viewer::relayout` asks the operating system for volume space before
   checking whether the current view can use it. A controlled volume
   provider recorded a request while entering a subfolder with free
   space disabled. The normal provider calls the filesystem
   synchronously. Reuse a worker-provided sample and request updates
   only when the display needs them. Native I/O latency was not
   measured. See `viewers/shared/src/state/relayout.rs`, `relayout`,
   and `viewers/shared/src/state.rs`, `volume_space`.
6. **Matching length and modification time can skip historical
   extents.** Even when the change log marks the containing folder,
   macOS's written-over lookup returns no ranges when the historical
   and live files have the same length and modification time. Those
   fields cannot establish that the allocation is unchanged. A
   same-length write followed by timestamp restoration can therefore
   be missed before the new range ledger sees it. Use stronger change
   evidence or compare the mapped ranges for these files. Source
   review. Native APFS execution is needed. See
   `scanners/src/snapshots/macos.rs`, `written_over`.

### Low severity

7. **Snapshot inventory errors look like an empty volume.** The
   inventory worker converts a listing error into the same reply as
   an ineligible root. The viewer records the inventory as checked
   and supplies neither a reason nor an inventory retry for that
   tree. Distinguish no eligible volume, a successful empty
   inventory, and a failed listing. Report the error and allow a
   later retry. Source review. See `scanners/src/rescan.rs`,
   `spawn_snapshot_inventory` and `finish`.

### Verification and limits

The locked Linux GNU workspace suite passed 781 tests with six ignored.
The additional probes used an injected snapshot tree, an in-memory
subtree, and a controlled volume provider. Formatting and diff checks
passed. The probes establish control flow and debug-build reclamation
cost. Native APFS data and timing, release graft and deletion latency,
and behavior on Windows and Wayland remain unverified. The earlier
Windows directory-ID item remains open separately.

## Follow-up after `cfd1e9c`

### Medium severity

1. **Historical ZIP paths.** Snapshot grafts exclude their synthetic
   paths from the live archive queue. The regression installs a
   historical ZIP and checks that the live reader ignores it while
   still requesting a real ZIP in the same tree.
2. **Virtual snapshot targets.** Preview requests carry snapshot
   identity through text and image reads and the desktop disk-path
   resolver. Open, Reveal and the current-folder fallback refuse to
   resolve a historical row to a live pathname. A desktop test adds a
   live file after the historical tree was built and checks that none
   of those actions uses it.
3. **Subtree reclamation and graft preparation.** Removing a nonempty
   folder detaches its row and sends the subtree for background
   disposal. Folder and snapshot workers clear their private directory
   IDs before returning results. The viewer installs the prepared
   folder and sends the unused source tree to background disposal,
   including when the destination has disappeared. The regression
   checks worker preparation, installation and removal totals.
4. **Refinement launch errors.** The refiner records work as pending
   after its worker starts. A failed launch leaves no outstanding
   count or cancellation token, and the viewers show the error. The
   test injects a failure then starts a new successful pass.
5. **Desktop volume samples.** The desktop starts a worker to obtain a
   sample for the current scan generation and builds layouts from the
   cached answer. It requests fresh samples after a completed root
   scan or deletion when the root view needs the result. Visiting
   descendants or keeping an already discovered free-space display
   disabled does not start a query. A controlled provider confirms
   which thread runs and when updates are skipped. A stale sample
   is discarded when another scan replaces the root.
6. **Historical extents with equal metadata.** The macOS worker
   compares the mapped allocations for files it checks under
   directories named by the change log. Equal length and modification
   time no longer skip the comparison. A test supplies two files with
   matching metadata and injects partly overlapping maps.

### Low severity

7. **Snapshot inventory errors.** Inventory delivers a distinct
   filesystem error, a root with no eligible volume, or the names
   returned by the volume. Both viewers show inventory failures.
   Another idle pass can retry after a short delay, and a whole rescan
   clears the error and starts fresh. The regression checks the
   cooldown and a subsequent successful inventory check.

### Verification

The locked workspace build, formatting, strict all-target Clippy and
all-feature rustdoc passed on x86-64 Linux. GNU and musl each passed
788 workspace tests with six ignored by default. All 31 Linux viewer
tests passed under Xvfb. All 20 Kani proofs and 11 Shuttle checks
passed. Strict Clippy and rustdoc also passed for Windows GNU x86-64
and macOS arm64.
Spelling passed. Offline cargo-deny passed with the existing dependency
warnings.

The filesystem matrix passed 86 checks with no failures. The known
unprivileged btrfs zstd limitation still applies because stat reports
the uncompressed allocation. The root compression checks passed.

### Measurements

The same 400,000-row debug model probe from the audit returned in
0.1 ms in five runs, compared with 54–61 ms before. This measures
the model call through detachment and dispatch. It excludes both
filesystem deletion and background destruction.

The five-run /usr matrices counted the same 306,290 entries and
14,293,610,496 bytes. Warm sharded and refined means moved from
675.4 and 762.5 ms to 546.7 and 548.5 ms. Cold means moved from
1.480 and 1.533 seconds to 1.984 and 1.254 seconds. Build and proof
jobs shared the VM, so the timings do not isolate the change.
[Before](benchmarks/angch-noble-20261225-before-round-ten.md)
and [after](benchmarks/angch-noble-20261225-after-round-ten.md).

The release layout test on `/usr/bin` at 1.5× measured first passes of
0.57 ms at 1600 × 1000 points and 0.59 ms at 2560 × 1400. The median
final paint of five Xvfb snapshots of `common/src` was 6.24 ms under
the same concurrent load.

### Remaining verification gaps

- Native APFS still needs a same-length rewrite with a restored
  timestamp, volume inventory failure and retry, and performance
  measurements on large named directories. The allocation test
  injects maps and the inventory test injects an error.
- Check volume sampling on native Windows and macOS and in Wayland
  sessions. The Linux test uses a controlled provider. This change
  leaves the existing network-volume and filesystem comparability
  rules in place.
- Measure large graft and deletion response times in a live viewer.
  Graft installation still reconciles ancestor totals and pending
  archive paths on the drawing thread.
- The earlier native Windows directory-ID check and the remaining
  snapshot accounting limits from round nine are still open.

## Audit of `21ab0fe`

This pass reviewed the accumulated fixes through round ten, with
particular attention to scan and rescan handoff, snapshot workers, and
desktop volume sampling. The findings below are open.

### Medium severity

1. **The desktop can label space as unscanned when the scan and volume
   are incomparable.** The scanner withholds a comparable usage figure
   on Unix when the walk can cross filesystems. The desktop computes
   its free-space strip independently, using only the network guard.
   Its total can therefore include files from other volumes. An
   injected sample of 8,192 used bytes and an incomparable tree with
   4,096 bytes displayed a 4,096-byte “Not seen by the scan” tile.
   Use the scanner's comparability decision for that strip. See
   `scanners/src/lib.rs`, `comparable_volume_used`, and
   `viewers/shared/src/state/relayout.rs`, `free_space_tile`.
2. **Failed launches can consume required follow-up work.**
   `Rescans::start_idle` takes the pending recount, the catch-up refresh
   queue, and the saved-fill flag before asking for a worker. The
   round-nine launch handling correctly retires a failed request and
   shows the error. The work flags and refresh paths are already gone,
   though, so a later idle pass has nothing to retry. Keep work owed
   until it starts or a suitable active request takes responsibility
   for it. Test the failure and the next idle pass separately. Source
   review. See `scanners/src/rescan.rs`, `start_idle`.
3. **Snapshot read failures can still disappear after inventory
   succeeds.** Inventory now distinguishes an error from an empty
   volume. The second worker still reports `Snapshots(None)` if the
   snapshot tree cannot be built, such as when obtaining the live
   volume's metadata fails. The viewer silently retires that result
   after the pending request has already been consumed. Carry a
   read error with the request, expose it in the viewer, and keep
   live cancellations separate from retryable errors. Source review.
   See `scanners/src/snapshots/macos.rs`, `with_lookups` and `read`,
   and `scanners/src/rescan.rs`, `spawn_snapshots` and `finish`.
4. **Stale snapshot cleanup does not verify the mount it intends to
   remove.** The macOS sweep uses the temporary directory's name and
   the former process's absence to decide which path to pass to
   unmounting. The cleanup path can request a forced unmount, yet
   the sweep does not establish that the mount is a snapshot
   created by Duscape. Verify the kind, source and ownership before
   attempting cleanup. Source review. No native mounts or privileged
   cleanup were exercised for this finding. See
   `scanners/src/snapshots/macos.rs`, `sweep_left_behind` and
   `unmounting`.
5. **Changing the desktop scan root still performs filesystem
   classification on the drawing thread.** The volume sample itself
   runs on a worker after round ten. Root replacement constructs a
   new viewer synchronously, and its constructor classifies the
   root's filesystem. On Linux this reads the mount table and calls
   `statfs`. A slow root can stall the window before the scan worker
   starts. Deliver the classification with the scan or volume worker's
   reply. Source review. Native stall duration was not measured. See
   `viewers/shared/src/state.rs`, `Viewer::new` and `start_over`, and
   `scanners/src/linux/filesystem.rs`, `classify`.

### Low severity

6. **A missing volume sample discards the last good reading and hides
   its control.** The worker uses the same result for a query error and
   a root with no applicable volume. In the probe, a valid sample
   displayed the free-space control and a subsequent missing sample
   removed it. Preserve the last good reading on a transient failure
   and give the user a way to refresh it. Clear the reading when the
   worker establishes that it no longer applies to the current root.
   See `viewers/shared/src/state/relayout.rs`, `volume_sample` and
   `free_toggle`.

### Verification and limits

The locked Linux GNU workspace suite passed 788 tests with six ignored.
Formatting, strict all-target Clippy, and diff checks passed. The two
volume findings were checked with an injected sample and a synthetic
tree, without mounting a filesystem. Native APFS error recovery and
cleanup, slow-root latency, and execution on Windows and Wayland remain
unverified. The earlier Windows directory-ID check remains open
separately.

## Follow-up after `546c7f1`

This round closed all six findings above.

1. The desktop uses the scan worker's volume comparability result for “Not seen by
   the scan” and the purgeable share within it. A multi-filesystem scan, an
   unclassified outline, or a network scan can still show sampled free space.
   The shared viewer regression checks the tile before and after a comparable
   usage figure is available.
2. A failed worker launch leaves the whole-tree recount, saved-scan fill, or
   deferred folder refresh owed for a later idle pass. If one folder refresh
   fails to launch, the remaining paths stay queued. A dispatch-failure test
   checks that each kind of work starts on a later eligible pass.
3. The macOS snapshot worker returns read setup errors separately from
   cancellation. The viewer reports the error, keeps the request for the next
   idle pass after the retry cooldown, and clears the error when the read
   succeeds. The regression exercises that lifecycle with injected results. The CLI issue report also
   displays read setup errors.
4. The snapshot reader creates an exclusive private mount directory. Before
   cleanup it checks the exact mount point, APFS type, snapshot source,
   mounting UID, read-only flag, and the mounted root's device and inode.
   Cleanup uses ordinary unmount. The sweep of temporary directories from
   exited processes is gone. A busy mount, an unverifiable mount, or a
   process exit during a read can leave a mount that needs manual cleanup.
   Regression coverage exercises the identity checks with synthetic mount
   records.
5. The desktop viewer gets filesystem classification from the scan tree.
   Creating a viewer or switching roots no longer invokes the classifier
   from the drawing thread.
6. The volume worker distinguishes a failed query from a successful result
   for an ineligible path. A failed refresh keeps the previous free-space
   sample and its toggle, reports the error, and permits a retry by toggling
   free space back on. An ineligible result clears the sample. The regression
   applies both results after a valid sample.

The Linux GNU and musl workspace suites each passed 793 tests with six
ignored. The workspace build, formatting, strict all-target Clippy, and
warning-free workspace docs passed. Windows GNU and macOS arm64 passed
strict cross-target Clippy and docs. The X11 suite passed all 31 tests
under Xvfb, including its clipboard test. All 20 Kani proofs and 11
Shuttle checks passed. The Linux filesystem matrix passed 86 checks. Unprivileged btrfs zstd
scans still report the uncompressed allocation. The root compression
checks passed. Dependency, spelling, and diff checks passed.

The five-run `/usr` matrices both counted 306,290 entries and
14,293,610,496 bytes. Warm sharded and refined means were 820.8 and
742.1 ms before and 465.7 and 405.6 ms after. Cold means were 1.618
and 1.398 seconds before and 1.764 and 1.911 seconds after. The VM
also ran builds, proofs, and filesystem fixtures during the benchmarks,
so those timings do not isolate the change.
[Before](benchmarks/angch-noble-20261225-before-round-eleven.md)
and [after](benchmarks/angch-noble-20261225-after-round-eleven.md).

The release layout test on `/usr/bin` at 1.5× measured first passes
of 0.59 ms at 1600 × 1000 points and 0.58 ms at 2560 × 1400.
The median final paint of five Xvfb snapshots of `common/src` was
2.10 ms under concurrent load.

Native macOS still needs verification of the APFS mount record, owner and
read-only flags, normal unmount on completion and cancellation, and
read-error recovery on a real volume. Native Windows still needs volume
sampling across a temporarily unavailable drive and the earlier directory-ID
check. Native slow-root latency and interactive Wayland behavior
remain unverified. The folder picker still resolves and validates the
selected path before starting a scan.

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
