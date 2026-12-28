//! `tps`: a searchable local index of a Google Photos Takeout export.
//! `docs/DESIGN.md` has the decisions behind it.

pub mod cli;
mod standard;

use pk_cli_core::CliError;

use cli::{Cli, Command};

pub const BIN: &str = "tps";
pub const REPO: &str = "piekstra/takeout-photo-search";

/// Run one command.
pub fn run(cli: &Cli) -> Result<(), CliError> {
    let json = cli.common.json;
    match &cli.command {
        Command::SelfUpdate(args) => standard::self_update(args, json, cli.common.quiet),
        Command::Completions { shell } => {
            standard::completions(*shell);
            Ok(())
        }
        Command::Info => {
            standard::info();
            Ok(())
        }
    }
}
