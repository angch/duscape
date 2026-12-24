# macOS archive installation and cache identity checks

Measured on Apple Silicon macOS on 2026-12-24, starting from `eec131b`, with rustc 1.100.1.
The follow-up moves archive folder construction to the existing archive worker and adds local
volume UUIDs to saved-cache stamps. These are local measurements, not cross-machine targets.

## Archive work on the UI thread

The original release build's `FileTree::expand_archive` took 0.735 ms for 10,000 flat members,
6.062 ms for 100,000 and 99.919 ms for 1,000,000. The last exceeds the 10 ms layout budget by
an order of magnitude. The index was already read on a worker, but the UI built the entire tree.

`ArchiveTree::new` now builds the folder on that worker. `FileTree::install_archive` preserves
the current file's sizes and installs the folder with a path lookup, swap and ancestor-count
updates. Discarded prepared folders go to `drop_later`; cancellation or a rescan cannot put
large-tree destruction back on the UI thread.

Two release runs of the new split:

| Flat members | Prepare, on worker | Install, on UI thread |
|--------------|--------------------|-----------------------|
| 10,000 | 0.671–1.890 ms | 0.001–0.010 ms |
| 100,000 | 6.662–6.667 ms | 0.002 ms |
| 1,000,000 | 99.916–115.723 ms | 0.002–0.005 ms |

This moves the cost; it does not claim faster construction. The benchmark excludes parsing,
painting, index disposal and final tree disposal. It checks descendant totals after installation.
The file is directly under the scan root; deeper filesystem paths also cost ancestor lookups.

```bash
cargo test --release -p libduscape --test archive_speed -- --ignored --nocapture
```

## Mounted-volume identities

A scan's root FSEvents UUID alone cannot distinguish another volume mounted inside it.
Format 5 stores each relevant local mount's path, device and volume UUID. Manifest collection
uses a nonblocking mount-table snapshot; remote mounts the walk leaves empty are excluded
without opening them. Local disks unable to report a persistent UUID disable caching for
that scan. Pseudo mounts have no persistent disk UUID.

After warm-up, 20 release measurements gave these median costs:

| Root | Manifest entries | Collection median |
|------|------------------|-------------------|
| `/` | 14 | 0.046 ms |
| `/usr` | 1 | 0.013 ms |
| `/Users` | 1 | 0.010 ms |

```bash
cargo test --release -p duscape-scan mount_manifest_cost -- --ignored --nocapture
```

An explicit native fixture creates two disposable HFS+ images outside the scan root, mounts
them at the same nested path in turn, and confirms their root inode numbers match while their
UUIDs differ. It records the first volume's actual descendants, confirms that saved stream can
be opened while the first volume is present, and refuses it after replacement. This passed.

```bash
cargo test -p duscape-scan replacing_a_nested_volume_changes_the_cache_manifest -- --ignored --nocapture
```

The fixture uses `hdiutil` without root and detaches its images afterward. Native APFS identity
lookup is also covered by the startup-volume and temporary-folder unit tests. UUID lookup failure and a repeatedly full mount-table buffer cause conservative cache refusal;
mount changes detected on the next validation invalidate the cache. This is not an atomic
snapshot of a filesystem while other processes mount or unmount volumes.

## Whole-scan check

Alternating release scans of `/usr` after warm-up took 0.312–0.315 s before and 0.313–0.316 s
after, with identical totals (171,472 entries, 8,365,146,112 bytes). `/Applications` took
3.120–3.206 s before and 3.132–3.221 s after across three warm pairs: 1,003,530 entries and
95,742,877,696 bytes in every warm scan. The first warm-up pair's allocated-byte totals differed
by 5,345,280 bytes while the file count matched; subsequent scans stabilized. That pair is not
used for comparison. No material warm-walk regression is apparent in these short measurements.

On `/usr`, separate before/after cache directories gave saved-stream loads of 0.015–0.016 s
before and 0.016–0.017 s after; catch-up after the first recording took 0.046 s before and
0.040 s after. All reported the same 8,365,146,112 bytes. The trimmed saved stream carries
24,869 explicit entries; omitted files remain in each folder's unlisted aggregate until fill.
These few samples are smoke measurements rather than a statistical speedup claim.

## Final follow-up validation

The final sources passed workspace all-feature tests on macOS and Linux, all-feature clippy
on macOS/Linux/Windows GNU, warning-free documentation, formatting, spelling and `make quality`.
The safety-comment inventory reported zero missing explanations. The full Kani inventory passed
21 harnesses; the common crate's eight were rerun after the shared inspection changes. All ten
Shuttle checks passed with explicit instrumentation.

The new headless Wayland fixture passed keyboard/pointer reconnection, native clipboard,
1×/2× scaling and a second copy while a large clipboard reader was stalled. The native AppKit
fixture produced a 2360×1520 image without observed foreground activation and passed relative
output, failed-write and invalid-root checks. The interactive macOS smoke script remains
separate. CI definitions were added, but have not yet executed remotely.

After the final refactors, eight additional alternating `/usr` scans gave median walk times
of 0.3315 s before and 0.332 s after. Every run reported 171,472 entries and 8,365,146,112 bytes.
A separate warm `/Applications` comparison took 3.212–3.227 s before and 3.181–3.209 s after,
with 1,003,530 entries, 95,741,280,256 bytes and 558,909 reflinked entries in both binaries.
These totals differ from the earlier pass because the live filesystem changed between passes;
within each comparison they matched. These small samples support no clear regression, rather
than a speedup claim.

Saved `/usr` display took 14–17 ms before and 14–18 ms after; the second catch-up took 37 ms
before and 35 ms after, with identical byte totals. Initial catch-up times are not compared
because the retained caches had different change histories.

Both Makefile musl release targets were rebuilt and identified as stripped, statically linked
ELF executables. In a disposable Linux tmpfs fixture of 10,000 files, both architectures and
both preserved/final binaries reported exactly 10,100 entries and 40,960,000 bytes. ARM64 warm
walks were 4–6 ms after versus 5–6 ms before; x86-64 under emulation was 49–51 ms after versus
49–53 ms before. The fixture is small and these timings are coarse; cross-architecture times
are not compared. The compiler/version caveat in the earlier musl report still applies.
