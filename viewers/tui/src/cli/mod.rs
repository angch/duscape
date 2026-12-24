use ::std::path::PathBuf;

use clap::Parser;
use libduscape::scan::args::ScanArgs;

use crate::error::Error;

/// Command-line options for `duscape`.
///
/// `name` fixes the identity shown by `--version`, whatever name the program was started by (a
/// link, `duscape-gui`); `about` is what `--help` opens with.
#[derive(Parser, Debug, PartialEq, Eq)]
#[command(
    name = "duscape",
    version,
    about = "Where the disk space went: a treemap of FOLDER (else this one) in the terminal, or \
             in a window (--gui, and the default when started from a desktop)",
    long_about = None
)]
pub struct Opt {
    /// The folder to scan
    pub folder: Option<PathBuf>,
    /// Open the window instead: the default when started from a desktop, with no terminal
    #[arg(long, conflicts_with = "tui")]
    pub gui: bool,
    /// The terminal viewer, even with no terminal on stdin or stdout
    #[arg(long)]
    pub tui: bool,
    /// Windows, the window: do not ask to run as administrator when the folder is a whole
    /// volume (elevated, the volume is read from its master file table)
    #[arg(long)]
    pub no_elevate: bool,
    #[command(flatten)]
    pub scan: ScanArgs,
    /// Path to config file (default: `~/.config/duscape/config.toml`)
    #[arg(short = 'c', long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Scan headlessly and report timings instead of starting the UI
    #[arg(long)]
    pub benchmark: bool,
    /// Scan headlessly and print what could not be read and why — each kind of failure with the
    /// system's error and examples of where — with the kernel, filesystem and walker, instead of
    /// starting the UI: what to send when entries fail to read
    #[arg(long)]
    pub issues: bool,
    /// Which part of the scan pipeline to time under `--benchmark`
    #[arg(long, value_name = "STAGE", default_value = "all")]
    pub bench_stage: crate::bench::BenchStage,
    /// Repeat each benchmark stage this many times
    #[arg(long, value_name = "N", default_value_t = 1)]
    pub bench_repeat: u32,
    /// Under `--benchmark`, report where the tree build's time went, phase by phase
    #[arg(long)]
    pub bench_profile: bool,
    /// Tree-building threads for the `sharded` benchmark stage (default: what the app uses)
    #[arg(long, value_name = "N", default_value_t = duscape_scan::parallel::SHARDS)]
    pub bench_shards: usize,
    /// Shard directories by their first N path components, 0 for the whole path (default: what
    /// the app uses)
    #[arg(long, value_name = "N", default_value_t = duscape_scan::parallel::SHARD_DEPTH)]
    pub bench_shard_depth: usize,
    /// Remove every saved scan (macOS: `~/Library/Caches/duscape`) and say what that freed,
    /// instead of scanning. They are also swept after every save: what can never be read again
    /// goes, and the rest is kept within 256 MiB, the least recently saved out first
    #[arg(long)]
    pub clear_cache: bool,
    /// Print who made duscape, its licence, and the licences of everything it contains, instead
    /// of scanning
    #[arg(long)]
    pub licenses: bool,
}

impl Opt {
    /// Resolves the scan root: explicit `--folder` or the current working directory.
    pub fn resolve_folder(&self) -> Result<PathBuf, Error> {
        let folder = match &self.folder {
            Some(folder) => folder.clone(),
            None => std::env::current_dir()?,
        };
        if !folder.as_path().is_dir() {
            return Err(Error::FolderNotFound(folder.to_string_lossy().into_owned()));
        }
        Ok(folder.canonicalize().unwrap_or(folder))
    }
}

#[cfg(test)]
mod tests;
