# Verification: what is proved, what is sampled, and where each pays

Two kinds of check beyond the unit tests, each for what the other cannot do. Both are the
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
make verify                         # every proof, both crates
HARNESS=no_record_makes_the_parser_panic make verify   # one proof
```

CI runs them (`verify.yml`, `model-checking/kani-github-action`) on a push that touches
`common`, `scanners` or the manifests.

Where a proof pays: pure code over a few words of input, where the inputs are untrusted or
the arithmetic is the point. Here:

| Proof | Over | Holds |
|-------|------|-------|
| `file_or_folder::proofs::a_files_two_sizes_come_back_exact` | every `(disk, apparent)` in u64 × u64 | `File` packs a file's two sizes into 16 bytes (an `i32` difference, or a box when they are 2 GiB apart); both come back exact |
| `ntfs::proofs::the_two_walks_of_a_run_list_agree` | every run list of 6 bytes (one to three runs, an offset up to five bytes wide) | `occupied_clusters`, the fast walk the MFT reader runs once per attribute of every record, counts exactly the runs `decode_runs` decodes with a cluster, and neither panics. Writing it found that the fast walk counted on past a run going below cluster zero, where the slow one stopped |
| `ntfs::proofs::no_record_makes_the_parser_panic` | every 40-byte `FILE` record (the header and one attribute, or an attribute list) | fixups and the attribute walk panic on no input (an MFT is untrusted: `security.md`). The proof runs on a 64-bit target; the one add that could wrap on a 32-bit one (`at + length`, read while writing it) is checked |
| `archive::proofs::no_extra_field_makes_zip64_panic` | every 24-byte extra field, any sizes | likewise for the Zip64 field |
| `placement::runs::proofs::summing_runs_never_overflows` | every three `(vcn, lcn)` pairs and cluster size | the Windows retrieval-pointer sum neither overflows nor miscounts the allocated runs. Writing it made the sum saturating: the pairs are the driver's, but a preview must not panic on a damaged volume's |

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

A property test that fails prints the shrunk input; put that input in an ordinary test
beside it, so the case stays named once the property is green again.

## What is not verified this way, and why

- The walkers and the window: they wait on the disk and the display, and what they decide
  is tested by fixtures (`make test-fs`) and snapshots instead.
- The threads at large: Shuttle covers the three protocols above; the rest of the thread
  model is held by its tests and by the design in AGENTS.md ("Thread Model").
- The DOS port: a port by hand, checked against `TreeMap` by `viewers/dos/test.py`.

2026-12-11, Kani 0.68 on a 27 GB desktop, one harness at a time (six at once were killed
for memory): the two sizes 0.5 s, the retrieval sum 2.6 s, the record 38 s, the run list
107 s, the Zip64 field 212 s — `make verify` about six minutes with the build. A harness
past 15 minutes was re-bounded or sampled, never left to run. `make verify-threads`: 6 s.
