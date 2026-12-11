# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Thread checks under the Shuttle model checker (`make verify-threads`, CI): every
  interleaving of the archive pass's workers and the viewer asking (`Wanted`), of a viewer
  moving the scan focus while a walker watches, and of a window asking the previewer faster
  than it reads; the crates' locks and channels swapped for Shuttle's behind the `shuttle`
  feature (`docs/verification.md`).
- Proofs and property tests (`docs/verification.md`): the Kani model checker proves, over
  every input within a bound, that no NTFS record, run list or Zip64 field makes its
  parser panic, that the two walks of a run list agree, that a file's two sizes pack and
  unpack exactly, and that the Windows retrieval-pointer sum cannot overflow (`make
  verify`, and CI); `proptest` properties hold the zip index and a member's path (past the
  checker's reach, sampled instead), the formatters, the treemap's
  layout, the tree's independence of arrival order and the snapshot extent ranges against
  oracles that share no code.

- Deleting no longer freezes a window. The desktop viewers delete on a thread of their own;
  after 100 ms a box shows the entry being removed, how many entries of how many are gone, and
  Cancel (or Esc). What was removed comes off the tree, and a folder removed only in part —
  stopped, or a failure inside it — is rescanned, so the treemap shows what is left. A package
  cache of 40,000 files went in 7.2 s with the box counting; the delete itself is as fast as
  before, and still removes read-only files (git objects, package caches).
- Shift+click marks a range in the terminal viewer too, in the list or on the treemap, where
  the terminal passes Shift+click on (most keep it for selecting text: Shift+↑/↓ still works
  everywhere).
- A zip archive is a folder of its entries: `.zip`, and the formats that are zips by another
  name — `.jar`, `.war`, `.ear`, `.aar`, `.apk`, `.aab`, `.whl`, `.egg`, `.nupkg`, `.vsix`,
  `.xpi`, `.appx`, `.msix`… Its index (the central directory, at the end of the file) is read
  once the archive is on screen — a tile large enough to show what is in it, or a row of the
  list — largest first, so an archive no layout would change for waits until a zoom or a folder
  change brings it into view. Its entries are tiles and rows like files, each sized by its
  compressed length, the archive's own size unchanged. An entry is previewed from inside it,
  unpacked in memory on the previewer's thread (text, pictures up to 64 MiB, the hex dump, which
  says what archive it is in and how it is packed). Open and Show in the file manager act on the
  archive; an entry cannot be deleted (the archive can), and a rescan of one rescans the folder
  holding the archive. Stored and deflated entries are previewed; others (bzip2, LZMA, zstd)
  and encrypted ones are listed and not unpacked. An entry whose name points outside the
  archive (`..`, or a drive on Windows) is left out.
- More pictures are previewed, as PNG and JPEG are, in every viewer but the MS-DOS one: WebP
  (lossy, lossless or with alpha), GIF (an animated one by its first frame), BMP, ICO, TIFF, QOI,
  Radiance HDR, PNM and DDS — recognised by their first bytes, checked against the header where
  a format's magic is a couple of letters a text file could start with ("BMW…", "P3 is…").
  The decoders are `image`'s own, pure Rust and in Debian; the binaries grow by about 470 KB.
  OpenEXR (another 440 KB, for a niche whose files are mostly too large to preview), AVIF
  (whose decoder is libdav1d, in C) and TGA (no magic bytes) are left out. HEIC, HEIF and AVIF
  are still shown on macOS, by the system.
- The interactive explainer (`docs/explainer`) has a section on what made the desktop viewers
  fast and look right — the measurements, the techniques kept and the ones that lost — with
  screenshots of the Windows window.

### Changed

- Code, not behaviour: the desktop viewers' shared `Viewer` is one file a concern
  (`viewers/shared/src/state/`: the layout passes, the list, the marks, the pointer, moving
  through the tree, a delete, the scan and rescans, the words), and every function that had
  grown past clippy's size limits is split at its seams — the Linux walker's listing, its
  descent decision and its shared stats; the ext4 device walk's phases; the Windows
  listing's entry decode; the X11 window's properties; the AppKit menus; the terminal's
  title and side panel — so the quality-debt register is empty. A stricter clippy set is on
  for every crate (`[workspace.lints]`, with why), and the code meets it on every target. No
  minimum Rust version is declared, and the code now uses `Option::map_or_default`: building
  it takes a current stable toolchain.
- The live treemap during a scan moves at the window's frame rate: on Windows about 56 updates
  a second on a warm scan, where it was 3–8 (the view laid out every 4,096 entries, 100 ms
  after the batch). The elevated whole-volume scan's running totals go every frame rather than
  every 250 ms.
- In the windows' tree view a mark is the row's own: a Shift range among the rows of a folder
  opened in place marks those rows (it marked the folder), Ctrl+click marks a nested row or tile,
  closing a folder unmarks what is inside it, and a delete of a folder marked with rows inside
  it takes the folder once. The nested tiles show the marks.
- The "small files" corner of the treemap reads as more tiles of the same kinds, not as a flat
  block twice as bright as the framed tiles around it: its specks have the smallest tile's grid
  over them, a little darker; a speck with room for a frame gets one, as a tile does.

### Fixed

- A title or path cut in its middle is never wider than the room it was given: at an even
  width it came out one cell over, and a row was measured in bytes rather than cells, so a
  Korean name that fit was cut anyway.
- The archive pass's workers end at once when the pass is stopped: `Wanted::wake` notified
  them, and a waiting worker, seeing no timeout, waited again, so a stop (a whole rescan, a
  closed window's pass) was noticed when the one-second backstop ran out. Found by Shuttle,
  which has no timeouts and reported the deadlock.
- The NTFS table reader's fast count of a record's clusters stops where the full decoder
  stops, at a run list going below cluster zero; it counted on past it.
- The terminal viewer releases replaced scan trees in the background. Repeated rescans can
  reclaim memory while the viewer stays open.
- A folder of one entry says "1 item", and a scan of one entry "1 entry", not "1 items" and
  "1 entries".
- On Windows a mapped network drive is listed by its share and protocol (`\\server\share ·
  cifs`, `nfs`, `webdav`) in the volume chooser, not as an NTFS volume (the server's disk).
- On Windows a second Ctrl- or Shift-click where the first landed — a double click to Windows —
  marks, rather than clearing the marks and opening the entry; the click's modifiers are read
  from the click itself.
- The Windows window elevated for a whole volume lists the network drives you mapped too: an
  elevated program runs in a session of its own, which Windows does not give your mapped
  drives, so they were missing from its chooser. They are listed by their shares, read from
  your saved mappings (`HKCU\Network`), with the letter beside, and scanned by the share's path.
- A network share scanned from its root — a mapped drive or `\\server\share`, an NFS or SMB
  mount — no longer shows the rest of the server's volume as "Not seen by the scan": that is
  the server's other shares, not space the scan missed, and on a NAS of several it took nearly
  all the treemap. The free space is still shown, and so is what the scan counted beyond the
  volume (a share's snapshots).
- Marks stay quick on large folders: Ctrl+A on a folder of tens of thousands of entries froze a
  window, every paint comparing every mark with every other. A folder marked with rows inside it
  is counted once in the status bar and the menu, as a delete or a copy takes it once.
- Deleting a read-only file on Windows no longer clears the attribute: the file's other hard
  links (a `git clone --local`'s objects) kept their attribute cleared, and so did a file whose
  delete then failed.
- During a delete the Linux window's own title bar still closes, minimises and moves it; on
  macOS a dropped folder no longer replaces the view under a running delete.
- A binary file's preview on Windows names its volume as `E:`, not `\\?\E:`.

- About duscape in every viewer, from one source (`libduscape::about`): the version, both
  copyright lines, the licence, the homepage and where to report a problem. The Windows window
  menu (Alt+Space) has About duscape… and Licences…; the macOS app menu adds Licences… beside
  About, whose panel now shows the copyright (`Info.plist`) and the links (`Credits.html`); the
  Linux window has both in its right-click menu, and F1 opens About. `duscape --licenses`
  prints it all in the terminal.
- `THIRD-PARTY-LICENSES.txt`: the licence of every crate compiled into a duscape binary, on
  every platform released for, then Rust's standard library, musl and jemalloc — generated by
  `make third-party` (cargo-about), checked in CI, embedded in the binaries and shipped in
  every release package, as the licences of those crates ask.
- The application icon now uses the six-tile mark from the architecture explainer, shared by the
  terminal, Windows, macOS and Linux viewers. The checked-in Windows `.ico` and macOS `.icns`
  are generated from the same drawing. `docs/explainer/index.html` is an interactive tour of
  the scanner/viewer pipeline, platform internals, worker topology and the measurements behind
  its performance tradeoffs.
- On Windows, both executables carry their version (`VS_VERSIONINFO`, from the package's):
  Explorer's Details tab shows it, Task Manager names the process "duscape", and an installer
  has a file version to compare. Their manifests say `asInvoker`, so they start with the rights
  they are given and ask for more only when a whole volume wants them. `duscape-windows.exe`
  (the window alone, a windows-subsystem program) now ships in the release zip beside
  `duscape.exe`: a shortcut to it opens the window with no console flashing first, on Windows
  before 11 24H2 too. The groundwork for an installer.
- A Windows installer (`installer/duscape.nsi`, `make installer`): per user, no administrator
  asked, in Settings → Apps and the Start menu; the PATH and an Explorer "Open in duscape" on
  folders and drives as options; an uninstall that takes all of it back, PATH included.
  `make setup-windows` fetches what building it needs (zig and NSIS, hash-checked, into
  `target/tools`) and the cargo tools CI uses.

- A share's snapshot folders, as a network share shows them — Synology's `#snapshot`, QNAP's
  `@Recently-Snapshot`, ZFS's `.zfs`, NetApp's `.snapshot` and `~snapshot`, snapper's
  `.snapshots` — are left empty by name on every platform: listed, not entered, noted for
  `--issues`, and refused to a rescan. `--snapshots` walks them, as it walks the btrfs snapshots
  on the NAS itself. Each snapshot is a whole earlier copy of the share, so walking a share's
  `#snapshot` walked it once an hour of retention; and over the network no walker can see the
  blocks a snapshot shares with the live files, so a scan of a volume root now says how much
  more it counted than the volume holds (blocks shared, or compressed, counted in full), in the
  status line and the panel. The other folders a
  NAS keeps — its recycle bins (`#recycle`, `@Recycle`, Samba's `.recycle`, Unraid's
  `.Recycle.Bin`), Synology's `@docker`, `@appstore`, `@ActiveBackup`, `@iSCSI`, `@eaDir`…,
  QNAP's `.qpkg`, `.system`, `.@__thumb`, `.streams`… — hold space and are walked, and every
  viewer's status line says what the one in hand is; so for the metadata folders macOS and
  Windows leave on any volume (`.Spotlight-V100`, `System Volume Information`, `$RECYCLE.BIN`…)
  (`libduscape::nas`).
- `make setup-ubuntu` installs what `make static` needs on Ubuntu or Debian (`musl-tools`,
  `build-essential`, the musl target); with `ZIG=1` also zig and `cargo-zigbuild`, for
  `make static-aarch64` and `make static-windows`.
- On Windows, a binary file's preview says where its blocks are, as it does on Linux: its runs
  (`FSCTL_GET_RETRIEVAL_POINTERS`; resident in the MFT, sparse, compressed), the physical disk
  with its model and bus (`SATA HDD`, `NVMe`…), the offset into it, and the volume — none of it
  needing elevation. A volume over several disks names them. The Windows window draws it above
  the hex dump, as the Linux and macOS windows do.

- A window started with no folder offers what to scan, in place of a folder dialog: the
  volumes, each with its device or label, filesystem and how full it is, then the home folder
  and (Windows, macOS) the folder dialog. A click, or `↑`/`↓` and Enter, starts the scan; a
  whole local volume on Windows asks to run as administrator as one given on the command line
  does. The Linux window scanned the current folder before.
- In the windows, the details panel follows the pointer: a treemap tile it rests on for 100 ms
  is what the panel shows and previews, and 100 ms after it leaves the entry in hand is back. A
  key press brings it back at once.
- A folder entered while the first scan runs is read first: the walkers take the directories on
  the way down to it and under it before any other, the live outline sends what is under it
  whole (to its usual depth again, counted from that folder) and the folder's own files, and a
  batch holding any of it goes at once rather than when it fills. The terminal viewer's treemap
  says "Scanning this folder…" for a folder with nothing to draw yet, where it said "Folder is
  empty"; the windows already said "Scanning…". A folder's files still come with the finished
  tree when the walk read it before it was entered.
- In the windows, a button at the path bar's left opens the chooser over the scan — the
  volumes, the home folder, the folder dialog where there is one — to scan something else;
  its Cancel row, or Esc, is back to the scan as it was. On Windows the scan replaced now
  stops, as it did on macOS and Linux.

- Linux desktop integration (`packaging/linux/`): a `.desktop` file, AppStream metadata and the
  treemap icon at 16 to 512 pixels, all named by the app ID `io.github.angch.duscape`, which
  the window now sets as its Wayland app ID and X11 class (it was `duscape-linux`). On Wayland
  the window gets its icon and name. The Linux tarballs carry them as `share/`, for
  `cp -r share ~/.local/`. `docs/packaging.md` records why the static binary stays the Linux
  release — measured again against glibc, `opt-level = 3` and `x86-64-v3`, none reliably
  faster — and what deb/rpm, Flatpak and Snap would take.
- The release's binaries are the canonical ones: every package is made from them in the job that
  built them, never rebuilt. Releases now carry a deb and an rpm for x86_64 and aarch64 (nfpm,
  the static binary inside, no dependencies), the Windows installer (the zip's two exes), a
  `SHA256SUMS` over every file, and a build-provenance attestation for each — what a manual
  self-update, sketched in `docs/packaging.md`, would check.
- macOS is built by CI too (`build-macos` on `macos-latest`): releases carry
  `Duscape-<tag>-macos.zip` (the app) and `duscape-<tag>-universal-apple-darwin.tar.gz` (the
  same binary, from inside the signed bundle), for Apple silicon and Intel in one file. Signed
  ad hoc, not notarised. `docs/packaging.md` lists what getting into Debian itself would take.

### Changed

- Every crate a Debian build of duscape needs is now packaged in Debian
  (`docs/probes/debian-deps.py` checks it). The Linux window draws its text with `ab_glyph`
  instead of `fontdue` (same sizes; a snapshot differs by anti-aliasing alone; paint times
  alike). The BSDs' scan, and the benchmark's baseline, is a portable walk on `std::fs`
  (`scanners/src/portable.rs`) instead of `dua-core`'s: the same entries as the native walk,
  3.6x faster than `dua-core`'s on `/usr`; the `dua-walk` and `dua-tree` benchmark stages are
  now `portable-walk` and `portable-tree`. The MSVC build's manifest is a resource written by
  duscape's own resource writer, as the GNU build's was, not `embed-manifest`'s. `x11rb` 0.13,
  Debian's, is accepted as well as 0.14.
- `LICENSE` names the fork beside diskonaut's author, whose notice stays: "Copyright (c) 2026
  Ang Chin Han and duscape contributors". The exes' version and the installer carry both lines,
  a test holding them to the file.

### Fixed

- Sizes in gigabytes separate their thousands: a 2 TB volume's free space at the top right of
  the window read `1862.6G`, which a glance takes for `186.26G`; it is `1,862.6G` now, and so
  is every size in every viewer (`DisplaySize`, `DisplaySizeRounded`), as the counts always
  were. The DOS port's `fmt_size` does not, yet.
- The Linux window drew the tree's expander, the triangle before a folder's name, as the text
  glyphs U+25B8 and U+25BE, which Ubuntu's default sans fonts (Noto Sans, Ubuntu Sans) do not
  have: the .deb showed the font's missing-glyph box instead. It is drawn as a shape now
  (`Canvas::triangle`), whatever fonts are installed.
- On big-endian Linux (s390x), btrfs's compressed sizes, read as root, were byte-swapped:
  the extent items' fields were read in the CPU's byte order, where btrfs stores them
  little-endian. Found by running the tests on s390x under QEMU
  (`docs/probes/cross-arch-tests.sh`, which also runs them on 32-bit i686 and armv7: all pass).
- On Windows, `--issues`' tree of where failures are wrote its root with backslashes and the
  folders under it with slashes (`\Data`, then `private/var/db/`); it uses the platform's
  separator throughout, and its tests, which expected slashes, pass on Windows again.
- Quitting the terminal viewer during a scan no longer leaves the screen blank for seconds
  before the shell's prompt comes back: it waited for the walk to stop, each worker first
  finishing the directory it was in, on a cold disk a read at a time (0.4–4 s measured on `/`,
  XFS). The terminal is now the shell's at once; what is left, a few tenths of a second, is
  the kernel finishing the reads already under way before the process can end.
- A "small files" speck of a file with no extension (`Makefile`) and one ending in a dot
  (`notes.`) took whichever colour of the two came first in the layout; each now has its tile's.

- On Windows, a mapped network drive scanned at its root (`T:\`) showed one folder named `\`
  holding everything, and every real folder at 0 — in the list, from the first scan on, and
  plainly after a rescan of everything; the treemap looked right since the tiles were nested
  inside that one folder. `canonicalize` names a share's root `\\?\UNC\server\share` with
  nothing after the prefix, so the paths under it, stripped of it, began with a separator that
  became a folder's name. Every scan root now carries its separator, and the tree strips one
  left in front of a name anyway.

- The Linux and Windows windows no longer flash a treemap without labels before one with them
  at every relayout. A layout's first paint may stop labelling tiles after 4 ms, but that time
  was counted from the start of the paint, and filling a few thousand nested tiles used it up
  before the labels: a frame whose every label cost 1 ms went out with half of them, to be
  painted again in full 60 ms later. The budget now counts the time spent on labels alone.
- The details panel under the list is more compact, so the preview gets the room: a binary
  file's description is one paragraph wrapped to the panel instead of a line a fact, and the
  name and summary sit closer. On the same file the hex dump showed 10 rows and now 13.

## [0.2.1] - 2026-09-27

### Changed

- The "small files" corners' specks are laid out straight into place by the treemap's own
  arithmetic, no named tile made of each, and a run of one kind of file is coloured without
  looking its extension up again: a relayout of `/usr` at 2560×1400 pt, 47k specks, 10.8 → 8.3
  ms, the tiles and specks exactly where they were.

- `-x` on btrfs keeps to the filesystem and all its subvolumes, instead of stopping at every
  subvolume as `du -x` does: every btrfs subvolume has a device number of its own, and a Synology
  share is one, so `-x /volume1` left out every share. The filesystem is told by its UUID, which
  all its subvolumes share (`BTRFS_IOC_FS_INFO`, any user); another volume's share mounted in —
  Container Manager mounts them all under `@appdata/ContainerManager/all_shares` — is still left
  out. Elsewhere `-x` goes by device, as before.

- **Renamed to duscape**, so that its command no longer clashes with upstream's `diskonaut`: the
  binary is `duscape` (`duscape.exe`, `Duscape.app`, `DUSCAPE.EXE` for DOS), the `diskonaut` and
  `diskonaut-angch` names are gone, and the crates are `duscape`, `libduscape`, `duscape-scan`,
  `duscape-viewer`, `duscape-linux`, `duscape-windows` and `duscape-mac`. Releases are
  `duscape-<version>-<target>` archives; the repository is `angch/duscape` (GitHub redirects the
  old address). The config file is `~/.config/duscape/config.toml`; one at
  `~/.config/diskonaut/config.toml` is still read while there is none at the new place. The
  environment variables are `DUSCAPE_*` (`DUSCAPE_GRAPHICS`, `DUSCAPE_BACKEND`, `DUSCAPE_SCALE`,
  `DUSCAPE_FONT`…); the `DISKONAUT_*` names are no longer read. A link named `duscape-gui` is
  the window. Entries below this one keep the names of their time.

### Added

- Read-only btrfs snapshots inside the scan are left empty by default, as `-x` leaves another
  filesystem: on a Synology NAS each share keeps its snapshots under `#snapshot`, often one an
  hour, and the scan walked the share once for each, which made it very slow. `--snapshots` walks
  them, counting each shared block once as before; a snapshot named as the root is scanned. They
  are recognised by what they are, not by name — where the walk crosses onto a btrfs subvolume,
  its root (inode 256), that btrfs says is read-only (`BTRFS_IOC_SUBVOL_GETFLAGS`, no privilege
  needed) — so snapper's `.snapshots` and `btrfs subvolume snapshot -r` are covered too, and a
  snapshot mounted inside an ext4 volume the device reader walks. `--issues` says whether they are walked.
- `--issues` gathers failures by the name of the folder holding them, the ten commonest, so a
  pattern shows at once: on a Synology NAS, 1.66 million `stat: Permission denied` were nearly all
  in `@eaDir` folders (DSM's metadata), which the 200 examples, all from one game's folder, hid.
- `duscape --issues FOLDER`: a scan with nothing drawn, which prints the walker, the kernel,
  whether it has `statx`, the filesystem and the user, then every kind of read failure with the
  system's error and a count, and examples of where — at most 8 a folder and 200 in all, however
  much fails. Every walker now records why a failure happened, not only that it did. The terminal
  viewer's help line points at it.
- One program per platform: `diskonaut` is the terminal viewer in a terminal and the
  platform's window when started from a desktop — a Linux launcher, Explorer, or Finder through
  `Diskonaut.app` (`make mac-app`, both architectures in one binary). `--gui` and `--tui` choose,
  as does a name ending `-gui` (a link); `--benchmark` and a redirected run stay in the terminal.
  The window takes the whole command line: the folder, the scan flags, `--no-elevate`. The Linux
  release binaries hold the window (2.9 MB, static, in place of the separate `diskonaut-linux`),
  and releases gain a Windows zip, `diskonaut.exe` needing only DLLs Windows 10 carries
  (`make static-windows`). The window crates are libraries now, each with its own binary still;
  `--no-default-features` builds the terminal viewer alone. On Windows the executable is a
  console program, so that it can be the terminal viewer too, with a manifest whose
  `consoleAllocationPolicy` is `detached`: from Windows 11 24H2 on, Explorer starts it with no
  console and the window opens clean; older Windows shows a console for a moment first.
- MSVC builds on Windows link the C runtime statically (`.cargo/config.toml`).

### Fixed

- A mount of a folder above the scan inside it was walked, counting that folder again (a bind
  mount whose source lies outside the scan, which the duplicate check did not look at), and a
  folder mounted inside itself had no guard of its own. Each such mount is one of its own
  ancestors (same device and inode), and is now left empty, as `du` and `find` do; only mount
  points are checked, since only a mount can make a loop. (A Synology NAS's `/volume1/@docker`,
  first suspected, is the folder mounted onto itself, not a loop: its slow scan was the size of
  the walk — Docker's layers, every share mounted again for Container Manager, another volume's
  among them — as its mount table reproduced in the fixtures showed.) `--issues` lists each as a `loop`, apart from the read failures. The fixtures check
  both shapes, with and without `statx`; with the check disabled, the second counted its folder
  twice.
- On a kernel older than Linux 4.11 — Synology DSM runs 4.4 — every entry failed to read: the
  Linux walker sizes entries with `statx`, which such a kernel lacks. It now falls back to
  `fstatat` there, and where a container's seccomp filter refuses `statx` with `EPERM`; the totals
  are the same to the byte (checked by making `statx` fail with `strace`), and a normal kernel's
  scan is no slower.
- Before Linux 5.8 the kernel does not say which directories are mount points, so a folder
  bind-mounted inside the scan was counted twice there; the mount table says it instead
  (`/proc/self/mountinfo`, the last mount at a point being the one shown). `DUSCAPE_NO_STATX=1`
  reads as a kernel without `statx` would, and the filesystem fixtures check every filesystem's
  totals and the bind-mount layouts that way as well.
- The docs claimed a native BSD walker; there is none, the BSDs scan with `dua-core`'s portable
  walk. The Linux window's FreeBSD support is stated as what it is: it type-checks there, and has
  never been run there.
- `--help` opened with the command line's internal notes; it says what diskonaut is.

## [0.2.0] - 2026-09-26

The first release of the `diskonaut-angch` fork since it restarted at `0.1.0`: everything below,
down to the rename.

### Added

- The release tarballs carry the Linux window, `diskonaut-linux`, beside the terminal viewer:
  static for x86_64 and aarch64 like it, needing no system library (`make static-linux-gui`,
  `make static-linux-gui-aarch64`).

- The Windows viewer does what the terminal viewer does: the list beside the treemap (Tab
  switches, `s` hides it), the live treemap while scanning, breadcrumbs, marks (Ctrl+click,
  Shift+↑↓, Shift+click, Ctrl+A) that copy their paths, copying paths (Ctrl+C, Ctrl+Shift+C),
  deleting several entries at once, a preview of text and pictures, zoom, the disk-usage/apparent-
  size switch, rescans (`r`/`R`, F5), a right-click menu, double-click to open, the volume and
  freed-space summary, and the terminal viewer's scan flags. It is built on `diskonaut-viewer`,
  the state the macOS and Linux windows share, so the three behave alike; only GDI and Win32
  input are its own.
- `diskonaut-viewer` follows the terminal viewer's rules, so every desktop viewer does: Ctrl+click
  (⌘-click) takes in the entry already in hand only if the user picked it, never one the viewer
  placed, so nothing unchosen is deleted; a Shift run adds its range to the marks there were and
  shrinks when reversed; every change to the marks copies their paths once the viewer has given it
  a clipboard (`set_clipboard`, `copy_paths`); `delete` removes entries from disk going on past
  failures and names the first, with `delete_prompt` the question to ask first; its rescans are
  `diskonaut_scan::rescan::Rescans`'s, as the terminal viewer's are; a status message shows over
  the marks' summary while it lasts; the status bar says the zoom; `wanted_preview_sized` asks for
  a preview again when the pixels it will take change.
- The Windows viewer's list is a tree, as WizTree's: → opens the folder in hand in place, its
  entries indented under it with each one's share of its parent, to any depth; → again goes down
  into it, ← goes up to the folder and then closes it, the expander before a folder's name does
  the same with the mouse. A nested entry is previewed, copied, entered or deleted where it is,
  and the treemap follows its top-level folder. The rows come from `libdiskonaut::tiles::
  tree_rows` and the behaviour is the shared viewer's (`tree_view`), so the macOS and Linux
  windows can have it by drawing the rows' depth.
- The Windows viewer previews a binary file as a hex dump: sixteen bytes a line, spaced, a dash
  after the eighth, the characters beside (`.` for one not printable), the monospace font shrunk
  until a whole line fits the panel. `libdiskonaut::preview::hex_dump` makes the lines, so any
  viewer can show them.
- The Windows viewer asks to run as administrator (the UAC prompt) when the folder is a whole
  volume, and starts itself again elevated with the same arguments: elevated, the volume is
  read from its master file table, every hard link is counted, NTFS's own files are sized and
  every folder opens. Declined, it scans as it is; `--no-elevate` never asks.
- The Windows viewer's treemap is nested: a folder's tile holds its entries' tiles, laid out
  under its label, and theirs in turn, down to the files wherever there is room for a tile
  (each level a shade darker). A folder's label is its name at the left and its size at the
  right; a file's name has the whole top line and its size sits at the bottom right, so the
  name — the longer, and the one to read — gets the room. Hovering a nested tile names it in
  the status bar; clicking it opens the folders above it in the list and puts its row in
  hand, so the two panels show the same thing, and Ctrl+click and Shift+click mark its
  top-level folder as they would the folder's own tile. The layout is
  `libdiskonaut::tiles::nest`, the hit-testing the shared viewer's; each folder is listed by
  `largest_in_folder`, only as many entries as its tile has room for.
- The macOS and Linux viewers have what the Windows viewer gained: the list as a tree (→ opens
  a folder in place, ← closes it, or its expander), the treemap nested down to the files with
  each tile labelled with its name at the left and its size at the right, a binary file
  previewed as a hex dump under its description (on Linux, where its blocks are) with the font
  shrunk until a line fits, the wheel over the treemap zooming (on macOS a mouse's wheel or a
  pinch), and the mouse's back button going up a folder. A nested row is what the details, the
  preview, Open and a double-click act on. Outline batches are laid out once per burst rather
  than once each, as on Windows. `diskonaut_viewer::preview::Loaded::Binary` carries the dump,
  and `Preview::Hex` the description beside it.
- One context menu for every desktop viewer, on a right-click: Open (a file with its default
  app), Show in Explorer / Finder / the file manager, Copy Path and Copy Full Path, Rescan
  Folder and Rescan Everything, Move to Trash and Delete Immediately — the same items, order and
  words in all three, counted when several are marked (`diskonaut_viewer::menu`). The Linux
  viewer gains a menu of its own, drawn by the window, which a right-click used to copy the path
  instead; it copies with Ctrl+C (Ctrl+Shift+C the full path), as on Windows. Windows gains Show
  in Explorer and opening a file; macOS gains Copy Path and Rescan Everything in its menu.
  `libdiskonaut::launch` opens and reveals entries on each platform.
- `make` on Windows without make: `.\make <target>` (`make.cmd`, `make.ps1`) reads the
  Makefile and runs its recipes in Git's bash — targets, prerequisites, variables, `$(shell)`,
  continuations, `VAR=value` — so `make quality`, `make test` and the rest are one recipe
  everywhere.
- Quality measurements: `cargo clippy` now holds every crate to `clippy.toml`'s limits (a
  function of at most 100 lines and cognitive complexity 25), on every target; a function over
  them is split or carries `#[allow(clippy::too_many_lines)]` with its reason, the debt register
  `make quality` prints along with lines, tests, `unsafe` blocks and `SAFETY` comments per
  crate. `make coverage` measures test coverage with `cargo llvm-cov`. The terminal viewer's
  frame and thread start-up were split by that measure; every `unsafe` block has its SAFETY
  comment. The test suite passes on Windows: paths, quoting, sparse files and symlink fixtures
  are platform-correct rather than Unix-shaped (`os::set_sparse` makes a hole on NTFS).
- Elevated on Windows, a whole-volume scan reads NTFS's master file table instead of walking
  the directories — the volume flushed, then one sequential read of the `$MFT`, parsed on a
  few threads, the tree handed on from it exactly as the walk would (the roadmap's step 2 for
  Windows, and what WizTree does). On a 2.46M-entry `C:\` that is 3.7 s against the walk's
  6.1 s warm and 3.0 s against 9.1 s cold, and against WizTree's 7.1 s; entries and hard links
  come out the same as the walk's, and the table sees the folders the walk is refused. Hard
  links come counted from the records, so only files with several names go through the ledger.
  It is used only for a volume root, and only where a sample of the table says the volume's
  directories are small enough for it to pay (the table costs every record on the volume, the
  walk a handle per directory: a subtree, or a data volume of big files, walks faster).
  `--no-device-read` walks instead, and a rescan (`r`) always does. The benchmark's header
  says which ran (`device read: yes (NTFS master file table, elevated)`), and the Windows
  matrix has a `kernel walk` row beside it when elevated.
- `docs/probes/bench-matrix.ps1`: the cross-machine benchmark matrix on Windows, in the same
  file format as the Linux script — diskonaut against `diskus` and WizTree's export mode, with
  WizTree's own figures beside the trees for the sizes cross-check. From an elevated shell it
  runs cold rows too, the file cache emptied before each by `drop-cache.ps1` (the system file
  cache trimmed and the standby list purged through the API, as RAMMap does).
- Shared by the viewers now, rather than written into the terminal one: rescan bookkeeping
  (`diskonaut_scan::rescan::Rescans`), how a copied path is made (`format::copied_path`) and the
  debounced preview thread (`preview::Reader`).
- The MS-DOS viewer, from a review of its 286 port: deleting or rescanning a folder whose path is
  too long for DOS is refused (the check was lost to a flag overwritten before it was tested),
  and a rescan no longer takes a folder out of the tree before knowing it can be read, so one
  DOS cannot open neither vanishes nor counts as freed; colour averages round to nearest; a 16-bit
  JPEG quantiser above 32767 is clamped; the disk line shows "0 not scanned" instead of nothing
  when the drive reports less than was found; invalid UTF-8 is read exactly as Rust's lossy
  decoding reads it; and PNG transparency (tRNS) works for gray and RGB as well as palettes.
- The MS-DOS viewer runs on a 286 (or an 80186) with no coprocessor: 16-bit registers only, no
  FS/GS, conditional jumps a 286 can take (`J286.INC`), and the treemap in IEEE doubles computed in
  software (`SOFTFP.ASM`), so it still lays out exactly as Rust's f64 code does. Checked by a lint
  for 386 instructions, 150,000 random soft-float operations against the host's doubles, and the
  whole test suite on an emulated 286 without an FPU. With it, fixes from a review: a tiny JPEG
  could hang the decoder for hours (a scan now ends at its end marker, and keys are read each
  row); JPEG Huffman tables are checked before use; sniff read only every other byte; long names
  lost their ends in the list; small JPEGs came out blank; the list followed the treemap's
  selection only when the list had the keyboard; the cursor went to the top after a delete; a
  file whose name DOS converted could not be previewed; the disk line and the share of the scan
  differed from the terminal viewer's; restart markers could swallow the next marker; 4-byte
  UTF-8 showed the wrong character; a 64 KiB head with no newline previewed blank.
- The MS-DOS viewer's side panel and previews: the folder's details and its entries beside the
  treemap, with the TUI's focus rules (the list has the keyboard, Tab and the arrows cross over,
  Page Up/Down, Home/End), and under them the entry in hand previewed — text in CP437, or a PNG
  or JPEG in half blocks, decoded in assembly (inflate, every PNG colour type and Adam7; JPEG
  from its DC coefficients, progressive too) with six of the 16 text colours set to the
  picture's own. `s` hides the panel. The tests compare every preview with ImageMagick's decode.
- diskonaut for MS-DOS (`viewers/dos/`): the treemap as a 16-bit real-mode program in FASM
  assembly, about 12 KB, for a 386 with a 387 or DOSBox-X. Ported from the Rust code — the
  squarify layout, rounding, navigation, zoom, tile text and size formats — with tiles identical to
  `libdiskonaut`'s on 100 random folders. It scans with DOS's find calls (long names where DOS has
  them), draws the treemap live during the scan, deletes files and whole folders, toggles apparent
  size, rescans a folder or everything (`r`/`R`), and takes the mouse. What does not fit in
  conventional memory is shown as one "(not in memory)" entry per folder, so totals stay right; a
  folder that will not delete completely is walked again. `make dos` assembles it inside DOSBox-X
  with FASM and CWSDPMI fetched into `target/dos/`; `make dos-run` opens this repository;
  `viewers/dos/test.py` checks it headless on fixtures.
- A Linux viewer, `diskonaut-linux` (`viewers/linux/`), with no toolkit: the frame is drawn in
  software and put on the screen natively on Wayland (`wayland-client`'s pure-Rust protocol:
  `wl_shm`, `xdg-shell`, `xdg-decoration`, the seat with the xkb keymap read by the viewer, the
  data device) or on X11 (`x11rb`), text comes from the system's fonts through `fontdue`, and
  nothing is linked from the system, so it builds static for musl (about 1.7 MB) and runs on any
  compositor or X server. Where the compositor draws no title bar, the window draws its own. The
  same window as the macOS viewer's —
  breadcrumbs, the list beside the treemap with the entry in hand previewed under it, live while
  scanning — with the Trash (freedesktop; `gio trash` when installed), immediate deletion, marks,
  copying paths (the window owns the clipboard itself when no tool is installed), zoom, apparent
  sizes, rescans, and HiDPI by `Xft.dpi`. `DISKONAUT_SNAPSHOT=out.png` writes the frame after the
  scan, for looking at the drawing without a screen.
- `diskonaut-viewer` (`viewers/shared/`): the desktop viewers' shared state — the window's layout
  in points, the entry in hand, marks, navigation, zoom, rescans, what a delete changes, the first
  scan with its live outline, and the preview reader — moved out of the macOS viewer so the Linux
  one behaves the same and both are tested once.
- A native macOS viewer, `diskonaut-mac` (`viewers/macos/`), on AppKit through `objc2`: the
  treemap with the list beside it, live while scanning; previews in the side panel and Quick
  Look; the Trash or immediate deletion of every marked entry; copying paths, Show in Finder, a
  context menu, breadcrumbs, zoom, apparent sizes, rescans, and folders dropped on the window.
  Its state is kept free of AppKit and tested on every platform, and `tests/smoke.sh` drives the
  real window with synthetic keys and clicks (`DISKONAUT_MAC_SCRIPT`) and checks what it holds.

### Fixed

- Copying the path of a row nested in the tree (Ctrl+C, the context menu) copied its top-level
  folder's; it copies the row's own (`Viewer::copied_paths`).
- A window started from the desktop, whose working directory is `/`, copied "relative" paths
  from the filesystem's root; it copies absolute ones.
- The Windows viewer's elevation test assumed Windows path parsing and failed on Linux CI; the
  drive-letter roots are asserted on Windows only. `typos` no longer flags xkb's `AGAI` key.
- `r` and the context menu's rescan act on the row in hand — a nested folder itself, a nested
  file's folder — as the menu says, not on the top-level folder.
- With entries marked, hovering a tile inside a folder's tile still names it in the status bar,
  as hovering any tile does; a Shift+click on one scrolls the list to the row it revealed.
- The Windows viewer's preview caption and context menu are about the row in hand — a nested
  file's, after its tile was clicked — not its top-level folder, so a nested file's hex dump is
  captioned with its own name and the menu offers what a file can do.
- Hovering a tile inside a folder's tile frames that tile alone, not the folder's around it as
  well, and a relayout while the pointer rests (a scan's batch, a resize, a zoom) no longer
  names whatever tile lands at the old index.
- The Windows viewer asks to run as administrator only for a local disk — not a share, a CD or a
  RAM disk, where elevation gains nothing — and if the elevated process cannot be started (other
  than by declining the prompt) the status bar says so instead of silently scanning as is.
- The Windows viewer's contents follow a resize. Dragging an edge, the caption's maximise
  button and the system menu run inside `DefWindowProcW`, which was called behind the window's
  re-entrancy guard, so the `WM_SIZE` they send arrived while the guard was up and was dropped:
  the window grew, the treemap and the list did not. Messages the window does nothing with now
  go straight to the system, outside the guard.
- The Windows viewer answers while a volume is scanned elevated. The table read hands the tree
  on in a burst — dozens of outline batches a second — and the window laid the view out for
  each (15–25 ms: the listing sorted, the tree rows and the nested tiles rebuilt), so its
  thread was taken up until the scan ended and it painted, moved and closed nothing meanwhile.
  Batches now go into the tree as they come (`Viewer::absorb_summaries`) and the view is laid
  out once, 100 ms after the first of a burst (`Viewer::catch_up`).
- The workspace builds on Windows and macOS again: the Linux viewer's Wayland and X11 crates are
  Unix-only, so they are now dependencies of Linux and FreeBSD targets alone, and elsewhere
  `diskonaut-linux` is the stub it already was.
- macOS and Linux viewers: pictures the system decodes but `libdiskonaut` does not (HEIC, GIF,
  WebP, TIFF, BMP, AVIF) are shown again. Since a binary file's preview became a description of
  where its blocks are, `Previewer` was looking for the old `binary file` line and never found it.
- macOS viewer: ⌘⌫ (Move to Trash) and ⌥⌘⌫ (Delete Immediately) did nothing; their key
  equivalent was Backspace (`U+0008`), not the Delete character the ⌫ key types.
- Pictures in the preview are drawn as sixels in terminals without kitty graphics that have
  them, before falling back to half blocks. Sixel support is attribute 4 of the device
  attributes the terminal is already asked for (tmux answers for itself), with the cell size
  asked alongside (`CSI 16 t`) for when the system reports none; on Windows, where the terminal
  is not asked, Windows Terminal is taken to have them. `DISKONAUT_GRAPHICS=sixel` forces it.

### Changed

- The Windows viewer is `diskonaut-windows` (crate and binary), not `diskonaut-gui`: there are GUI
  viewers for three platforms now, and each is named for its own.
- The workspace is split by role: `common/` (`libdiskonaut`: model, treemap, scan protocol,
  deletion, preview reading, native clipboard), `scanners/` (the new `diskonaut-scan`: every
  walker, the parallel build, the second pass, rescans), and `viewers/tui/` (`diskonaut-angch`) and
  `viewers/windows/` (`diskonaut-windows`). Crate and binary names are unchanged; code that used
  `libdiskonaut::scan::parallel`, `scan_directories` or `scan_into_tree` now takes them from
  `diskonaut_scan`. `docs/features.md` describes every feature, where it lives, and which viewer
  offers it.
- The Windows walk uses two thirds of the cores, at most 12, instead of a fixed 8: `C:\` took
  5.9s instead of 6.3s on a 32-thread machine (`D:\` 0.18s instead of 0.23s), and a 12-thread
  one keeps its 8.
- Forked as **`diskonaut-angch`** and restarted versioning at `0.1.0`. This fork diverged
  substantially from upstream diskonaut `0.13.0` (native per-platform walkers, parallel tree build,
  Windows support) and now versions independently; `repository` and `homepage` point at the fork.
  The binary is still named `diskonaut`, so the command and docs are unchanged. Entries below this
  line predate the rename.

### Fixed

- Pictures smaller than the preview were scaled up to fill it, blurred, though the code said they
  were not: `DynamicImage::thumbnail` enlarges too. Both viewers now use `preview::fit`.
- The Windows GUI's Delete removed the entry from the treemap but never from disk, though its
  dialog said it would. It now deletes through the same code as the terminal viewer, and like it
  refuses NTFS's metadata files.
- Deleting a junction or directory symbolic link on Windows failed: it is not a directory to
  `symlink_metadata`, so it went to `remove_file`, which Windows refuses for a directory link. It
  is now removed with `remove_dir`, which takes the link and leaves its target alone.
- btrfs snapshots were counted once per snapshot. Every subvolume and snapshot has its own
  `st_dev`, which was folded into the identity of shared extents, so a snapshot's files never
  matched the live ones they share. On btrfs the identity now uses the filesystem's UUID
  (`BTRFS_IOC_FS_INFO`, no privileges needed).
- btrfs compression was invisible: `stat` reports the uncompressed size, so 64 MiB of text that
  holds 2 MiB read as 64 MiB. Run as root, the walk now reads each file's extent items
  (`BTRFS_IOC_TREE_SEARCH_V2`, on the directory, no file opened) and counts what they occupy on
  disk: compressed extents at their stored size (a partly referenced one pro rata), holes as
  nothing, inline data as its bytes. About a microsecond a file, so only on btrfs mounted with
  `compress`/`compress-force`, or for files marked compressed (`chattr +c`). As a user, sizes stay
  uncompressed: the search needs `CAP_SYS_ADMIN`.
- Compressed files over 8 MiB on btrfs, and any file of more than 64 extents on XFS or btrfs, were
  never recognised as shared, so each snapshot or reflink copy of one counted again: the FIEMAP
  probe read one page of 64 extents and gave up on longer maps. It now reads the whole map (to
  256Ki extents).
- Small files in btrfs snapshots, and small reflink copies on XFS and btrfs, were counted once per
  copy: the walk only checks files of 64 KiB and up for shared blocks, to stay fast. It now notes
  the smaller ones (4 KiB and up, not hard-linked) and checks them in a second pass after the
  treemap is up, the folder being looked at first; the title says "refining" while it runs and
  sizes settle as it goes. A folder rescan runs its own second pass before it is shown.
- A folder rescan (`r`) walks under the same rules as the whole scan: a folder the scan left
  empty — `/proc`, a network mount, another filesystem under `-x`, a bind mount it reaches anyway,
  a folder past `--max-depth` — is not rescanned into life. Deleting something inside a folder
  that is being rescanned starts the rescan again, so the deleted entry cannot come back. After
  `R`, "outside the scan" no longer counts space freed before the rescan a second time, and if
  the folder shown has gone, the marks and zoom history of it go too.
- A bind mount of a folder inside the scan was counted twice, `-x` or not: it has the same device
  as the folder, so nothing marked a boundary. At a mount root the walk now reads the mount table
  and leaves the mount empty when an earlier mount shows the same directory inside the scan (the
  same directory by device and inode, so a source since hidden under another mount is kept). A
  second mount of the same filesystem is handled the same way. Scanning a bind mount on its own is
  unaffected.

### Changed

- Scans no longer walk into network filesystems: NFS, SMB/CIFS, 9p, Ceph, AFS, Lustre, GPFS and
  others by `statfs` magic, and remote FUSE filesystems (sshfs, rclone, s3fs, gcsfuse, GVfs …) by
  their subtype in the mount table, so local FUSE filesystems such as ntfs-3g are still counted.
  Another machine's files are not where this disk's space went, and a slow or dead server no
  longer slows or hangs the scan. Named as the scan root, a network mount is still scanned. On
  macOS, a mount point without `MNT_LOCAL` is skipped the same way.

### Added

- `a` switches between size on disk and apparent size without scanning again (new `toggle-size`
  keybind); `-a` now only chooses which is shown first. The tree keeps both sizes: a file holds its
  size on disk and its length as a 32-bit difference from it, in the padding its 16-byte slot
  already had, so the tree is no larger per file; the rare file whose two sizes are 2 GiB or more
  apart (a huge sparse file) keeps both in a box of its own, so both are exact. Folders hold both
  totals. Every walker now reads both sizes; on macOS the bulk listing asks for the allocation
  and the data length together, the data length standing in for the allocation on FAT as before.
- `make test-fs` / `fixtures/fs/`: ext4, XFS, btrfs, f2fs, tmpfs, FAT32, exFAT and NTFS on loopback
  images, with hard links, sparse files, reflinks, snapshots, compression, mount layouts and
  network mounts (loopback NFS, `fuse.rclone`), checked
  against independent oracles and run in CI. Needs root or the docker group.
- `r` rescans the selected folder (the one shown when a file is selected) and `R` everything,
  in the background, with the old view browsable until the result is grafted in; ancestors'
  sizes and counts are corrected by the difference. New `rescan` and `rescan-all` keybinds. A
  character bound without Shift now also matches with it, since terminals report `R` with Shift.
- The help line moves on by itself: the key legend, then a tip (Ctrl+click, right-click copy,
  rescans…), then the legend again. Each rests at least five seconds, restarted by any key press,
  then slides to the next in 80 ms, eased, at 60 frames a second. A legend wider than the terminal
  is shown a page at a time, which replaces the abbreviated legend narrow terminals used to get.
- A preview below the list, 16:9 and at most half the panel: the first lines of a text file, or
  a PNG or JPEG (detected by magic bytes) drawn with the kitty graphics protocol after a 100 ms
  debounce, scaled to fit. Support is read from the environment, or else asked of the terminal
  (a graphics query then a device attributes request), so it is found over ssh too. Terminals
  without it, and tmux, get the picture in half blocks (`▀`, two pixels to a cell) in 24-bit
  colour when `COLORTERM` says so, else the xterm 256-colour palette.
  `DISKONAUT_GRAPHICS=kitty|blocks|none` overrides the detection; `none` describes pictures. Files are read on a thread of their
  own; only regular files are opened, and iCloud-only files on macOS are left undownloaded.
- `d` deletes every marked entry, after one prompt that counts them, totals their size and names
  as many as fit. A failure part-way does not stop the rest; the message says what failed.
- Several entries can be marked: `Ctrl`+click in either panel toggles one, and `Shift`+`↑`/`↓`
  in the list marks a run. Each change copies the marked paths to the clipboard, shell-quoted
  and space-separated in the order picked, and flashes them in the title.
- The list has the keyboard when diskonaut starts, on its largest entry.
- Selections are easier to read: the cursor is black on light gray rather than magenta on gray,
  and entries listed without a tile are light gray rather than dark gray.
- The keyboard drives one panel at a time: the one last clicked, switched with `Tab` (new
  `switch-panel` keybind), or entered with `←` off the treemap's left edge and left with `→`.
  In the list, `↑`/`↓` walk every entry in size order — including those with no tile —
  `PgUp`/`PgDn`/`Home`/`End` jump, and `Enter`, `Esc` and `d` act on the highlighted row.
- A list beside the treemap, in the left third of any terminal 80 columns or wider: the folder's
  path, size, file count, share of the scan and contents, then every entry largest first with a
  bar, size and percentage. Borderless, so it gets every line and column. The selected tile's row
  is highlighted and kept in view; entries too small for a tile are listed dimmed. Rows take the
  same clicks as tiles.
- Right-click a tile to copy its path, relative to the directory diskonaut was run from, to the
  clipboard — in `/home/user/foo`, `diskonaut ../bar/` with `baz` selected copies `../bar/baz` —
  and double right-click to copy the absolute path. Paths are quoted for pasting into a shell (PowerShell on
  Windows), with control characters, invisible bidi characters and non-UTF-8 bytes escaped, and a
  leading `-` made `./-`. The title shows what was copied for two seconds. Copies go to the
  native clipboard (`pbcopy`, the Windows clipboard, `wl-copy`/`xclip`/`xsel`), or to the
  terminal by OSC 52 where there is none, as over SSH.
- Mouse support in the terminal UI: click a tile to select it, double-click a folder to open it
  (two clicks on the same tile within 500 ms). Works while the scan is still running. The mouse
  is captured while diskonaut runs, so the terminal's own text selection needs `Shift` (or
  `Option` in iTerm2 and Terminal.app); it is released on every exit, including a panic.
- Fully static Linux releases for x86_64 and aarch64,
  `diskonaut-angch-<version>-<arch>-unknown-linux-musl.tar.gz`, that run on any Linux of their
  architecture whatever its glibc (or none: Alpine, busybox). They replace the dynamic glibc
  tarball, which needed glibc 2.39 and `libgcc_s`. The musl build uses jemalloc, because
  musl's own allocator made the scan 7x slower; see `docs/scan-performance.md`. `make static`
  builds it locally (needs `musl-tools`); `make static-aarch64` cross-builds with `cargo-zigbuild`.
- Windows support. A native walker reads a directory's sizes, allocation and file ids in bulk
  (`GetFileInformationByHandleEx`) instead of opening every file: a 609k-entry `D:\` scans in
  0.4s instead of 34s, a 2M-entry `C:\` in about 8s. Junctions, symbolic links and mounted folders
  are not followed.
- `--hard-link-threshold BYTES` (Windows): Windows lists no link count, so hard links are found by
  tracking files by id, which costs memory. By default only the places hard links are normally
  made are tracked — the Windows directory, Edge, Docker and Git installs, `node_modules`, pnpm and
  uv stores; run as administrator, every file is. The flag tracks every file of at least that
  size, everywhere; `1` is exact.
- `--benchmark` prints each stage's total in exact bytes, so stages can be compared to the byte.
- A scan of a whole volume shows the volume's used space and how much of it the scan did not find
  (unreadable folders, filesystem metadata, snapshots): `disk used: 424.4G, 108.6G outside the
  scan`. Shown for drive roots on Windows and for mount points scanned with `-x` on Unix, not in
  apparent-size mode. `--benchmark` prints the volume's used space in its header.
- Elevated on Windows, a whole-volume scan shows NTFS's own files at the root under their real
  names — `$MFT`, `$LogFile`, `$Bitmap`, `$Secure`, `$Extend\$UsnJrnl` and the rest — sized from
  their MFT records. On one `C:\` they held 2.9 GiB, `$MFT` alone 2.7 GiB. They cannot be deleted
  from the app.
- Elevated on Windows, the scan turns on the backup privilege, so it reads folders whose permissions
  refuse even administrators: `System Volume Information`, other users' profiles, `WindowsApps`.

- `--bench-stage tree-only` times the folder tree with the walk taken out of the measurement, so
  the model's cost can be read directly instead of inferred from `walk` against `tree`.

### Changed

- Counts in the UI are grouped by thousands: `11,341,063 files`, `failed to read 1,296 files`,
  `(+12,345 descendants)`, `Delete folder with 1,024 children?`, and the Windows GUI's entry
  counts and rate. Sizes are unchanged.
- macOS scans with one tree builder and at most six workers, down from four and eight. The macOS
  walk is bound by metadata reads, so extra builders only added work after it, and workers past
  six spent their time contending in the kernel. A whole-disk scan of `/` went from ~41.8s to
  ~39.7s with 37% less system CPU. See `docs/scan-performance.md`.
- Hard-link accounting no longer slows down on files linked from many folders. The ledger was
  quadratic in a file's link folders, and macOS has files linked from thousands of them (the
  system volume's shared `_CodeSignature/CodeResources`, iOS simulator runtimes): on `/` that
  cost 1.16s, now 0.18s. Sizes are unchanged.

- The benchmark's hard-linked count now counts files seen under more than one name within the
  scan. A file whose other names lie outside the scanned folder is no longer counted. Sizes are
  unchanged.

- The folder tree is built on four threads while the scan runs. Each owns a private tree for the
  directories sent to it, the trees are merged once at the end, and hard links and reflinks are
  charged in one pass over the result. On a 4.2M-entry XFS volume the build runs at the traversal
  floor — 0.45s against 0.62s in the benchmark — and the app, launch to first full view, goes from
  about 0.67s to 0.47s with peak memory down from 603 MB to 581 MB. During the scan the treemap
  shows every folder to six levels down with a running size and descendant count; deeper folders,
  and individual files everywhere, appear when the scan completes, and the folder being viewed is
  kept across that swap. The live total counts shared blocks in full and so reads a little high
  until then. `--bench-stage sharded` measures the build path, `pipeline` the single-threaded one
  it replaced.

- A directory's entry names travel and are stored as one packed buffer instead of an `OsString`
  each, and the folder tree takes that buffer rather than copying names out of it — so a name is
  never allocated between the kernel and the tree. Traversal peak memory halved (134 MB to 74 MB),
  a whole-volume scan went from 0.70-0.81s to 0.65-0.68s and its peak from 654-670 MB to 617 MB.
  `NamedEntry` no longer carries a name, which is a breaking change for anyone using the scan API
  directly. The macOS walker is updated but unverified — it needs a build on a Mac.

- Linux scans use a native walker (`getdents64` + `statx`) with its own worker pool instead of
  `dua-core`. A whole-volume scan of a 4.2M-entry XFS filesystem went from 2.9s to 0.7s in the
  app's load path, and the traversal alone from 2.3s to 0.5s. `dua-core`'s walk stopped scaling
  well before the kernel did — sixteen independent walker processes over the same tree reached
  13.3M entries/s while its own workers peaked at six. The scan worker cap on Linux rises from 8
  to 24 accordingly. See `docs/scan-performance.md`.

- Tree building on Linux is about twice as fast and uses half the memory: hard-link accounting
  works over interned directory ids instead of re-parsing paths, folders are boxed inside
  `FileOrFolder` so a file's map slot no longer pays for a folder, and the folder and inode maps use
  a fast non-cryptographic hasher. On a 2.2M-entry ext4 volume the app's load path went from ~5.2s
  to ~2.4s, and peak RSS from ~870 MB to ~430 MB. See `docs/scan-performance.md`.

### Known issues

- The scan is now bound by tree building rather than traversal: the walk is 0.43s of a 0.72s scan
  on a 4.2M-entry volume and is fully hidden behind the model. Filesystem-specific metadata APIs
  would buy about 3% even if they were free and available, which they are not.

- A scan of `/` double-counts any filesystem mounted in more than one place — on a machine with
  one filesystem at both `/data` and `/home` it reports 1.8 TiB against about 1 TiB held. The
  double count is not new, but `/` now finishes fast enough for anyone to see it. Use `-x` for a
  trustworthy whole-machine total.

### Fixed

- Pressing `d` on a file whose name is not UTF-8 crashed the app: the delete prompt assumed
  every path was valid UTF-8. Names are now shown lossily, with control characters replaced.
- Enter on a file no longer records a place for Esc to go back to. It opened nothing, so Esc then
  restored a stale selection in the parent folder.
- On Windows, pressing `q` opened the quit prompt and letting go of it answered the prompt, so it
  had to be held down. Windows consoles report key releases as events of their own; they are now
  dropped before any handler sees them.

- Directory recursion is filesystem-aware: `/proc`, `/sys`, cgroup, debugfs and the other
  pseudo-filesystems are no longer descended into when a scan crosses a mount point into one. They
  report no disk usage, `/proc` grows while the scan runs, and parts of it fail permanently when the
  process they describe exits. Scanning one by name still works — `diskonaut /proc` walks `/proc`.
  A scan of `/` went from not finishing in ten minutes to 2.0s. `tmpfs` is still counted, as `du`
  counts it.
- A directory whose `getdents64` failed part-way was read again forever rather than abandoned,
  which hung the scan. `/proc/<pid>/net` for an exited process returns `EINVAL` on every call and
  triggered it reliably. A signal arriving mid-read (`SIGWINCH`, i.e. resizing the terminal while
  a scan runs) is retried rather than treated as a dead directory, which would have dropped the
  rest of that directory and its subtree.
- The treemap no longer panics on a folder whose entries are bigger than the folder holding them.
  Shared blocks — hard links, and now reflinks — make a folder smaller than the sum of its
  contents, so entry shares could add up to more than the whole board (four reflinked copies of one
  file gave 4.0) and tiles were laid out off the screen, where the renderer indexes the terminal
  buffer directly and crashed. Shares are now taken against the larger of the folder and its
  contents, and a tile that does not fit is skipped rather than drawn.
- A file sharing only part of itself with another is counted in full rather than merged with it.
  Identity is the whole extent map, not the first extent, which could otherwise halve a total for
  two equal-sized files that shared nothing but their opening extent.
- Scanning no longer triggers automounts. The walk's `statx` lacked `AT_NO_AUTOMOUNT`, which
  `stat`/`lstat`/`fstatat` imply but `statx` does not, so merely stating an autofs placeholder
  mounted it — a directory of NFS home maps would have been mounted wholesale.
- Reflinks are now found on every filesystem that supports them, not only the one the scan started
  on. The probe was gated on the scan root's device, which meant it never fired inside a btrfs
  subvolume or snapshot — where sharing is the norm — nor on a second XFS volume mounted inside the
  scan. It is gated on the filesystem's type instead, so NFS, SMB and FUSE are still never opened.
- Sizes no longer count copy-on-write shared data twice. On XFS and btrfs a reflinked copy reports
  its full block usage with a link count of 1, so tools that de-duplicate on inode — including
  `du` — charge every copy in full. A scan of a `uv` package cache reported 15.1 GiB where 12.0 GiB
  is held, and a whole-volume scan overstated by 21.9 GiB. Shared extents are now charged to a
  folder once, the same rule hard links already followed. Files under 64 KiB, and filesystems that
  cannot share extents, are not probed.
- The treemap silently dropped every entry too small to draw when their combined tile rounded to
  zero cells, which happens whenever one entry (a `target/` or `.git/`, say) holds nearly all of a
  folder. The board then showed that single entry at 100% with no "small files" marker and no
  legend, as if the scan had missed the rest. The `x` marker is now always drawn for hidden
  entries, clamped to at least a few cells inside the board, and zoom (`+`) reveals them as before.
- The help line at the bottom of the screen still advertised `<BACKSPACE> - delete`, a key that
  has done nothing since keybinds became configurable with `d` as the default. The help line is now
  built from the configured keybinds, so it always names the keys that actually work. To keep
  Backspace, set `delete = "backspace"` in `~/.config/diskonaut/config.toml`.

## [0.13.0] - 2026-09-04

### Changed

- Directory walk: **`jwalk` → `dua-core`**.
- `ratatui`'s `crossterm` feature is used instead of a direct `crossterm` dependency.
- `README.md` trimmed down.
- Dependency bumps: `clap` 4.6.5 → 4.6.6, `thiserror` 2.0.18 → 2.0.20, `toml` 1.1.2+spec-1.1.0 → 1.1.4+spec-1.1.0, `ratatui` 0.30.0 → 0.30.2, `actions/checkout` 6 → 7, `codecov/codecov-action` 6 → 7.

### Fixed

- TUI not rendering on initial start, caused by a race between the stdin event-reader thread and the terminal's cursor-position query during startup.

### Added

- `docs/ARCHITECTURE.md`.

## [0.12.2] - 2026-05-28

### Added

- TOML config (`version = 1`, `[base]`, `[keybinds]`) with default `~/.config/diskonaut/config.toml` and `-c` / `--config` override; see `example/config.toml`.
- `libdiskonaut` uses the repository root `README.md` on [crates.io](https://crates.io/crates/libdiskonaut).

### Changed

- Delete keybind: `Backspace` → `d`.

### Removed

- `-x` / `--disable-delete-confirmation` CLI flag; deletions always require confirmation.

## [0.12.1] - 2026-05-28

### Changed

- Fixed `Deploy` job

## [0.12.0] - 2026-05-28

### Added

- Cargo workspace with **`libdiskonaut`** (scan, model, treemap, formatting) and **`diskonaut`** (CLI + TUI).
- Unit tests colocated per module (`tests.rs` siblings) in both crates.
- GitHub Actions CI: `fmt`, `typos`, `cargo deny`, `clippy`, `test`, and `doc` workflows.
- Block-usage sizing on Unix via `rustix` / `st_blocks` (replaces the `filesize` crate).
- CLI flags unchanged in spirit: `-a` / `--apparent-size`, `-x` / `--disable-delete-confirmation`, optional scan path argument.

### Changed

- Rust **2024** edition (workspace).
- TUI stack: **`tui` → `ratatui`** (with `crossterm` 0.29).
- CLI: **`structopt` → `clap` v4** (derive).
- Errors: **`failure` → `thiserror`** at crate boundaries.
- POSIX helpers: **`nix`, `filesize` → `rustix`** (e.g. admin / root indicator).
- Directory walk: **`jwalk` 0.8**.

### Removed

- **Windows** support (`winapi`, Windows-specific OS code, and Windows CI).
- **`insta`** snapshot / integration UI tests (replaced by focused unit tests; manual TUI smoke test for UI).
- Dependencies dropped as part of the migration: `failure`, `structopt`, `nix`, `filesize`, `tui`.
