//! `tps`: a searchable local index of a Google Photos Takeout export.
//! `docs/DESIGN.md` has the decisions behind it.

pub mod cli;
mod index;
mod library;
mod names;
mod place;
mod show;
mod source;
mod standard;
mod times;
mod ziptoc;

use pk_cli_core::CliError;

use cli::{Cli, Command};
use library::Library;

pub const BIN: &str = "tps";
pub const REPO: &str = "piekstra/takeout-photo-search";

/// Run one command.
pub fn run(cli: &Cli) -> Result<(), CliError> {
    let json = cli.common.json;
    let folder = || library::folder(cli.library.as_deref());
    match &cli.command {
        Command::Index(args) => {
            index::run(&Library::create(&folder()?)?, args, json, cli.common.quiet)
        }
        Command::Status => show::status(&Library::open(&folder()?)?, json),
        Command::Show { id } => show::show(&Library::open(&folder()?)?, id, json),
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
