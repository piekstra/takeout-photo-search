//! The command line.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use clap_complete::Shell;
use pk_cli_core::CommonArgs;
use pk_cli_selfupdate::SelfUpdateArgs;

use crate::BIN;

/// A searchable local index of a Google Photos Takeout export. Reads only:
/// nothing in Google Photos or in the export is changed. Unofficial; not
/// affiliated with Google.
#[derive(Parser, Debug)]
#[command(name = BIN, version, long_version = pk_cli_core::version!(), about, long_about = None)]
pub struct Cli {
    #[command(flatten)]
    pub common: CommonArgs,

    /// The folder that holds the index. Default: takeout-photo-search in the
    /// user's data folder.
    #[arg(long, env = "TPS_LIBRARY", global = true, value_name = "FOLDER")]
    pub library: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Read an export's zips into the index: names, times, places, people and
    /// albums, not yet the photos themselves. Run it again when zips are
    /// added; those already read are skipped.
    Index(IndexArgs),
    /// What the index holds.
    Status,
    /// Everything known about one photo or video.
    Show {
        /// Its id, or the first characters of it.
        id: String,
    },
    /// Update to the latest release from GitHub.
    SelfUpdate(SelfUpdateArgs),
    /// Print a shell completion script.
    Completions { shell: Shell },
    /// Machine-readable capability discovery (cli-info/v1).
    Info,
}

#[derive(Args, Debug)]
pub struct IndexArgs {
    /// A zip, or a folder of zips.
    #[arg(required = true, value_name = "SOURCE")]
    pub sources: Vec<String>,

    /// The time zone for photos that say nothing about theirs, such as
    /// Europe/Paris. Remembered for later runs.
    #[arg(long, value_name = "ZONE")]
    pub home_zone: Option<String>,
}
