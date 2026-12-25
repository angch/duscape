//! The scan's options as command-line flags, for every viewer's command line (`#[command(flatten)]`):
//! one list, so a window started by its own program scans as `duscape` would. Behind the `cli`
//! feature, since a library has no use for a command-line parser.

use ::std::ffi::OsString;

use super::{Cache, ScanOptions};

/// How to scan.
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
pub struct ScanArgs {
    /// Show file sizes rather than their block usage on disk
    #[arg(short, long)]
    pub apparent_size: bool,
    /// Walk into the snapshots inside the folder too: on Linux the read-only btrfs snapshots
    /// (Synology's `#snapshot`, snapper's `.snapshots`), each a whole earlier copy of what is
    /// scanned, and everywhere a share's snapshot folders as a network share shows them
    /// (Synology's `#snapshot`, QNAP's `@Recently-Snapshot`, ZFS's `.zfs`, NetApp's `.snapshot`);
    /// by default they are left empty
    #[arg(long)]
    pub snapshots: bool,
    /// Do not cross filesystem boundaries (like `du -x`; on btrfs, stays on the filesystem and
    /// its subvolumes, where `du -x` stops at each subvolume)
    #[arg(short = 'x', long = "one-file-system")]
    pub one_file_system: bool,
    /// Windows: count hard links once for every file of at least this many bytes, in every folder.
    /// Tracking costs about 100 bytes of memory a file, so by default only the places hard links
    /// are normally made are tracked (the Windows directory, Edge, package stores such as pnpm's);
    /// run as administrator, every file is
    #[arg(long, value_name = "BYTES")]
    pub hard_link_threshold: Option<u64>,
    /// Stop descending at this depth (0 and 1 both list only the root)
    #[arg(long, value_name = "N")]
    pub max_depth: Option<usize>,
    /// Scan with a single thread
    #[arg(long)]
    pub single_thread: bool,
    /// Ask the kernel for every entry even where the filesystem's metadata could be read from
    /// its device (root on ext4 on Linux; elevated on NTFS on Windows, the master file table):
    /// slower, but shows the last seconds of writes too
    #[arg(long)]
    pub no_device_read: bool,
    /// Number of scan worker threads (default: one per core; three on Linux, where a cold cache
    /// keeps them waiting on the disk)
    #[arg(long, value_name = "N")]
    pub threads: Option<usize>,
    /// Walk everything afresh: neither start from the scan saved last time (macOS, brought
    /// up to date by the volume's change log) nor save this one
    #[arg(long)]
    pub no_cache: bool,
}

impl ScanArgs {
    /// How to scan, as the flags say.
    #[must_use]
    pub fn options(&self) -> ScanOptions {
        ScanOptions {
            parallel: !self.single_thread,
            threads: self.threads,
            show_apparent_size: self.apparent_size,
            max_depth: self.max_depth,
            one_file_system: self.one_file_system,
            hard_link_threshold: self.hard_link_threshold,
            read_device: !self.no_device_read,
            snapshots: self.snapshots,
            cache: if self.no_cache {
                Cache::Off
            } else {
                Cache::Saved
            },
        }
        .at_root()
    }
}

/// The flags that give `options` again: what the elevated window is started with. Made from the
/// options, not copied from this process's arguments, where a folder cannot be told from an
/// option's value without parsing them again. Taken apart field by field, so that an option added
/// without its flag here does not compile.
#[must_use]
pub fn flags(options: ScanOptions) -> Vec<OsString> {
    let ScanOptions {
        parallel,
        threads,
        show_apparent_size,
        max_depth,
        one_file_system,
        hard_link_threshold,
        read_device,
        snapshots,
        cache,
    } = options;
    let mut flags = Vec::new();
    for (given, flag) in [
        (!parallel, "--single-thread"),
        (show_apparent_size, "--apparent-size"),
        (one_file_system, "--one-file-system"),
        (!read_device, "--no-device-read"),
        (snapshots, "--snapshots"),
        (cache == Cache::Off, "--no-cache"),
    ] {
        if given {
            flags.push(flag.into());
        }
    }
    for (value, flag) in [
        (threads.map(|n| n.to_string()), "--threads"),
        (max_depth.map(|n| n.to_string()), "--max-depth"),
        (
            hard_link_threshold.map(|n| n.to_string()),
            "--hard-link-threshold",
        ),
    ] {
        if let Some(value) = value {
            flags.extend([flag.into(), value.into()]);
        }
    }
    flags
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{ScanArgs, flags};

    #[derive(Parser)]
    struct Line {
        #[command(flatten)]
        scan: ScanArgs,
    }

    fn parse(args: impl IntoIterator<Item = ::std::ffi::OsString>) -> ScanArgs {
        let line = ::std::iter::once("duscape".into()).chain(args);
        Line::try_parse_from(line).expect("parses").scan
    }

    #[test]
    fn zero_depth_requests_a_root_listing() {
        let args = parse(["--max-depth".into(), "0".into()]);
        assert_eq!(args.options().max_depth, Some(1));
    }

    #[test]
    fn the_flags_of_the_options_parse_back_to_them() {
        for line in [
            "",
            "-a -x --snapshots",
            "--threads 3 --max-depth 3 --hard-link-threshold 0",
            "--single-thread --no-device-read --no-cache",
        ] {
            let given = parse(line.split_whitespace().map(Into::into));
            assert_eq!(parse(flags(given.options())), given, "{line}");
        }
    }
}
