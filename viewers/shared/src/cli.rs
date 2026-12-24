//! The command line of a window started by a program of its own (`duscape-windows`,
//! `duscape-linux`, `duscape-mac`): one for the three, with `duscape`'s scan flags. `duscape`
//! reads its own and hands the window what it says.

use ::std::ffi::OsString;
use ::std::path::PathBuf;

use clap::{CommandFactory, FromArgMatches, Parser};
use libduscape::scan::args::ScanArgs;

/// A window on where the disk space went. Without a folder, it offers the volumes
#[derive(Parser, Debug, PartialEq, Eq)]
#[command(version)]
pub struct Opt {
    /// The folder to scan
    pub folder: Option<PathBuf>,
    #[command(flatten)]
    pub scan: ScanArgs,
    /// Windows: do not ask to run as administrator when the folder is a whole volume (elevated,
    /// the volume is read from its master file table, every hard link is counted and every
    /// folder opens)
    #[arg(long)]
    pub no_elevate: bool,
    /// The window rather than the terminal viewer, which `duscape` has already chosen
    #[arg(long, hide = true)]
    pub gui: bool,
}

impl Opt {
    /// `args`, the program's own first, as `name`'s command line; `notes` end its help. An
    /// error is `--help` and `--version` too, for the window to show where it can.
    pub fn parse_as(
        name: &'static str,
        notes: &'static str,
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<Self, clap::Error> {
        // Launch Services once passed a process serial number to apps opened from Finder.
        let args = args
            .into_iter()
            .filter(|arg| !arg.to_str().is_some_and(|arg| arg.starts_with("-psn_")));
        let matches = Self::command()
            .name(name)
            .after_help(notes)
            .try_get_matches_from(args)?;
        Self::from_arg_matches(&matches)
    }
}

#[cfg(test)]
mod tests {
    use ::std::path::Path;

    use super::Opt;

    fn parse(args: &[&str]) -> Result<Opt, clap::Error> {
        let args = ["duscape-mac"].iter().chain(args).map(Into::into);
        Opt::parse_as("duscape-mac", "", args)
    }

    #[test]
    fn the_scan_options_come_from_the_flags() {
        let opt = parse(&["-a", "-x", "--max-depth", "3", "--gui", "/data"]).expect("parses");
        assert_eq!(opt.folder.as_deref(), Some(Path::new("/data")));
        let options = opt.scan.options();
        assert!(options.show_apparent_size && options.one_file_system);
        assert_eq!(options.max_depth, Some(3));
        assert!(options.parallel, "as in the terminal viewer");
        assert!(!opt.no_elevate);
        assert!(parse(&["--no-elevate"]).expect("parses").no_elevate);
        assert!(parse(&["--bogus"]).is_err());
    }

    #[test]
    fn a_process_serial_number_from_finder_is_no_mistake() {
        assert_eq!(parse(&["-psn_0_12345"]).expect("parses").folder, None);
    }

    #[test]
    fn the_help_is_the_programs_own() {
        let help = parse(&["--help"]).expect_err("help").to_string();
        assert!(help.contains("duscape-mac"), "{help}");
    }
}
