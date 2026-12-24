# Verification: what is proved, what is sampled, and where each pays

Three kinds of check beyond the unit tests, each for what the others cannot do. All are the
fences of AGENTS.md's "Code Conventions" in their strongest form: a property written down
as something that fails when it stops holding.

## Proofs: Kani, over every input

[Kani](https://model-checking.github.io/kani/) is a bounded model checker for Rust: a
`#[kani::proof]` harness takes symbolic inputs (`kani::any()`) and CBMC checks that no
value of them makes the code panic, overflow, index out of bounds or fail an assertion.
Not a sample: every value of the inputs, within the bound the harness names (a byte
array's length, a loop's unwinding). The harnesses live beside the code they prove, in
`#[cfg(kani)] mod proofs`, compiled only by Kani; `[workspace.lints.rust]` declares the
`kani` cfg so rustc does not warn of it.

```bash
cargo install --locked kani-verifier && cargo kani setup   # once; CBMC is fetched
make verify                         # every proof, all three crates
HARNESS=no_attribute_makes_the_parser_panic make verify   # one proof
```

CI runs them (`verify.yml`, `model-checking/kani-github-action`) on a push that touches
`common`, `scanners`, `viewers/shared` or the manifests.

Where a proof pays: pure code over a few words of input, where the inputs are untrusted or
the arithmetic is the point. Here:

| Proof | Over | Holds |
|-------|------|-------|
| `file_or_folder::proofs::a_files_two_sizes_come_back_exact` | every `(disk, apparent)` in u64 × u64 | `File` packs a file's two sizes into 16 bytes (an `i32` difference, or a box when they are 2 GiB apart); both come back exact |
| `ntfs::proofs::a_run_list_ends_and_never_panics`, `a_run_offset_is_sign_extended` | every run list of 6 bytes (one to three runs, an offset up to five bytes wide); every one-run offset | the one walk of a run list, which the MFT reader, the metadata sizes and `data_runs` share, ends, neither panics nor overflows, and reads a backward run as one. (There were two walks, and a proof that they agreed; writing that one found that they did not) |
| `ntfs::proofs::no_attribute_makes_the_parser_panic`, `no_mapping_makes_the_parser_panic`, `no_attribute_list_makes_the_parser_panic` | every 40 bytes of attributes after any record header, every mapping, every one-entry attribute list | an MFT is untrusted (`security.md`): no input panics the parser. Fixups are sampled: a symbolic index over two sectors did not finish |
| `mft::proofs::no_file_name_makes_the_parser_panic` | every `$FILE_NAME` with room for two characters | nor its name's length |
| `ext4_layout::proofs::a_superblock_accepted_keeps_offsets_on_the_device` | every superblock and group descriptor, any device length | parsed or refused without a panic, and one accepted gives no offset off the device |
| `ext4_layout::proofs::no_inode_makes_the_parser_panic`, `no_directory_block_gives_a_name_that_leaves_it`, `no_extent_leaves_the_device` | every 128-byte inode; every 12-byte directory entry; every entry of an extent tree | no panic; a name is never `.`, `..`, empty or holding `/` or NUL; no block off the filesystem, nor more than the directory has |
| `cache::proofs::a_number_written_reads_back`, `no_damaged_field_is_read_past_its_end` | every `u64`; every 12 bytes | the saved scan's varints come back exact, and a damaged file is refused, not read past |
| `archive::proofs::archive_member_data_is_within_the_file` | any header, local-field length, compressed size and directory boundary (`u64`) | accepted payload ranges fit before the directory; a `u128` sum detects overflow independently |
| `archive::proofs::no_extra_field_makes_zip64_panic` | every 24-byte extra field, any sizes | likewise for the Zip64 field |
| `placement::runs::proofs::summing_runs_never_overflows` | every three `(vcn, lcn)` pairs and cluster size | the Windows retrieval-pointer sum neither overflows nor miscounts the allocated runs. Writing it made the sum saturating: the pairs are the driver's, but a preview must not panic on a damaged volume's |
| `board::proofs::a_foot_and_the_rest_are_the_whole_strip`, `the_board_is_cut_with_nothing_lost` | every board and share | the free and unscanned space cut off a board and what is left are the board, with no cell lost or taken twice |
| `nested::proofs::the_parts_around_an_inside_are_the_tile_less_it` | every tile and inside | a folder filled only around its entries is filled everywhere else |
| `rect_float::proofs::rounding_keeps_the_far_edges` | edges to 1/256 of a cell (any `f64` did not finish) | rounding a tile to cells keeps its far edges |
| `state::tween::proofs::a_slide_stays_between_its_ends` | every pair of tiles and moment | a sliding tile is never outside the span of where it was and will be |

What makes a harness tractable: bound the input (a `[u8; N]`, not a `Vec`), name the loop
bound (`#[kani::unwind(n)]`: one more than the most iterations any loop in the call can
make at that N), and `kani::assume` what gets past an early return (the `FILE` magic), or
the proof proves only the return. Allocation (`to_vec`, `String`) is fine in small amounts;
a `BTreeMap` or a float format is not — those go to the sampled kind. Nor is a `String`
made of symbolic bytes: the zip index parser and the member path were written as proofs
first, and a 3-byte name through `name_text` and `member_path` (UTF-8 validation, the
code page, `split`'s `memchr`, `Path::components`) ran past 15 minutes at every bound tried,
the 64-byte index for two hours. They are sampled instead (`archive::properties`). A proof
that takes minutes is bounded too wide, not wrong: the run list went from 12 bytes to 6
(three runs, every offset width that sign-extends) and the record from 64 to 40, each
then under two minutes.

## Thread protocols: Shuttle, over the interleavings

[Shuttle](https://github.com/awslabs/shuttle) runs a test's threads under a scheduler of its
own, in thousands of orders. A protocol's `std` locks, channels and threads are swapped for
Shuttle's with both the `shuttle` feature and `--cfg duscape_shuttle`. Its checks live beside
it in `#[cfg(all(test, feature = "shuttle", duscape_shuttle))] mod shuttle_tests`.
`make verify-threads` sets both and runs only the scheduling checks. The explicit compiler cfg
keeps ordinary `cargo test --all-features` and all-feature binaries on standard synchronization:
Shuttle primitives panic outside its scheduler. It has no time: a protocol that needs a timeout
to end deadlocks there.

| Protocol | Holds |
|----------|-------|
| `queue::SharedQueue` (macOS, the portable walk, the snapshots' walk) | every folder is read once, the workers all end when nothing is left and none before, and one stopped lets every waiting worker go |
| `queue::StealQueue` and `BatchWalk` (Linux and Windows) | the same, through each worker's own stack and the batches; dropped part way, it ends |
| `archives::Wanted` | each archive is read by one worker at a time, and a stop is seen |
| `scan::Focus` | a watcher sees only folders the viewer set, and the last one in the end |
| `preview::Reader`, the shared previewer | the last request is answered, last, under its own generation |

## Properties: proptest, sampled widely

Where the input cannot be bounded to a few words — a string, a float, a collection, a
whole tree — `proptest` draws hundreds of random inputs, shrinks a failure to the smallest
it can find, and prints it as the test's failure. Ordinary tests, run by `cargo test`, in
`#[cfg(test)] mod properties` beside the code (`common/src/format/properties.rs`,
`common/src/tiles/properties.rs`, the `properties` modules in `common/src/model/tests.rs`
and `scanners/src/snapshots/extents.rs`). The property is stated against an *oracle* that
shares nothing with the code: a bitmap for the extent ranges, the digits of a number for
its grouping, a second tree for the first.

| Property | Oracle | Holds |
|----------|--------|-------|
| a count groups its own digits; a size reads back as itself | the digits; the number parsed back | `DisplayCount` and `DisplaySize` show the number they were given, so `1,862.6G` is never read as a tenth of it |
| `truncate_middle` and `truncate_end` never exceed the width | `unicode-width` | a cut row is at most as wide as asked, keeps both its ends, and is left whole when it fits. Writing it found that an even width came out one cell over, and that the row's *bytes* were compared with the width, so a row of Korean that fit was cut |
| the treemap's tiles are inside, apart, and account for every entry | the area; every pair of tiles; `0..n` | in the terminal's grid and a window's pixel grid, over random folders and areas: no tile outside the area, no two overlapping, every entry given a tile or counted in the corner, never both |
| the tree is the same in every arrival order | the tree built in another order | the per-folder sizes and counts of a `FileTree` do not depend on the order the directories arrive in: the one thing a parallel walk never promises, and what the ledger's order-independence (`sharded`) rests on |
| the extent ranges are apart, in order, and cover what a bitmap does; what snapshots hold alone is counted once | a bitmap of the bytes | `Ranges` (what a macOS snapshot alone holds of a file written over) against the same bytes marked one by one |
| no byte string makes the zip index parser or a member's name panic; a member's path has no way up | the name's bytes; a directory built of random names | `parse_index` returns an index or an error on random bytes (a member's path never empty, its header never below the shift); `name_text` gives a character a byte; `member_path` has no empty part, `.`, `..` or separator; a directory of random names lists exactly the plain ones. Proofs in the first version, moved here when no bound finished (above) |
| undoing an NTFS record's fixups touches the sectors' ends alone | the record before | wherever the update sequence says its array is |
| steering a walk toward the folder shown loses no directory | the jobs numbered | `focus::arrange` and `take_toward` only reorder, and what is toward the focus is popped first |
| no btrfs search result makes its parser panic | random items, cut short | never more of the buffer used than there is |
| a steady relayout's tiles are inside, apart, and account for every entry | as the treemap's | whatever layout it started from |
| an arrow goes to the tile across most of the edge; a rounded tile ends at its far edge | every tile measured | the four directions, one rule |
| `Contents` answers as a hash map does | a `HashMap` | a folder's entries through any run of inserts and removals |
| an archive is expanded as its index lists it | the index | every member once, a file never also a folder |
| a folder holds each linked file once | a set of inodes a folder | the ledger against the naive count |
| only what the user picked is chosen or marked | a model of the picks | a state machine over the desktop `Viewer`: random keys, clicks, deletes, rescans |

Cache properties also compare streamed and in-memory varints, round-trip volume manifests and
feed arbitrary header fields through both readers. Deterministic tests cover short reads,
truncation, oversized headers, nonminimal length encodings and overflowing ten-byte numbers.
Random directory records publish a path only after successful decoding; every successful path
stays below the scan root. Named regressions cover escaping names, truncated large records,
and archive worker cancellation and callback unwinding.
The explicitly ignored macOS replacement-volume fixture uses two disposable HFS+ images at the
same mount path, with matching root inode numbers and different UUIDs. It also checks the
Trash mount preflight on the mounted folder and its ancestor without moving anything into
the user's Trash:

```bash
cargo test -p duscape-scan replacing_a_nested_volume_changes_the_cache_manifest -- --ignored --nocapture
```

A property test that fails prints the shrunk input; put that input in an ordinary test
beside it, so the case stays named once the property is green again.

## What is not verified this way, and why

- The walkers and the window: they wait on the disk and the display, and what they decide
  is tested by fixtures (`make test-fs`), snapshots, and `make test-wayland` instead. The latter
  runs a private compositor with virtual input devices, 1×/2× scaling and native clipboard
  transfers; it does not cover physical input hardware or every compositor.
- The threads at large: Shuttle covers the protocols above; the rest of the thread
  model is held by its tests and by the design in AGENTS.md ("Thread Model").
- The DOS port: a port by hand, checked against `TreeMap` by `viewers/dos/test.py`.

2026-12-23, Kani 0.69 on a 16-core Apple laptop, one harness at a time: the run list 26 s, the
superblock 14 s, a directory entry 34 s, the rounding 53 s, the Zip64 field 57 s, the slide 100 s,
every other one under 10 s — `make verify` about six minutes with the build. A harness past a few minutes was
re-bounded or sampled, never left to run: extents gathered in a `Vec` did not finish, the
arithmetic that says which are sound took a quarter of a second. Each new proof was seen to fail
on a line broken for it (two did not at first, and were tightened). `make verify-threads`: 4 s.


Native rendering also has a background fixture, `make test-macos-snapshot`. It captures the
AppKit view without activation, samples the foreground process every 10 ms while the child
runs, validates PNG dimensions, and checks relative paths and nonzero status for invalid roots
and output paths. It leaves the interactive shortcut/modal smoke test separate. The hidden view
was inspected on macOS; the new CI jobs have not yet run remotely.

The inspection regressions include a reader that grows beyond its reported length and a FIFO
presented to the descriptor-opening stage after pathname preflight. Removing the byte cap or
nonblocking flag makes the respective test fail. Ordinary files and symlinks to them still read.
