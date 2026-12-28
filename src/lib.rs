//! `tps`: a searchable local index of a Google Photos Takeout export.
//! `docs/DESIGN.md` has the decisions behind it.

pub mod cli;
mod describe;
mod drive;
mod events;
mod fetch;
mod filter;
mod get;
mod import;
mod index;
mod kinds;
mod library;
mod listen;
mod mirror;
mod models;
mod moments;
mod names;
mod picture;
mod place;
mod plug;
mod scan;
mod search;
mod show;
mod sound;
mod source;
mod speech;
mod standard;
mod texts;
mod times;
mod tool;
mod video;
mod ziptoc;

use pk_cli_core::CliError;

use cli::{Cli, Command, ModelsCommand};
use library::Library;
use search::Label;

pub const BIN: &str = "tps";
pub const REPO: &str = "piekstra/takeout-photo-search";

/// How a command that ran to its end went.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    Whole,
    /// Part of it could not be done, and the report says what. Exit 1, without
    /// an error document: the report is the run's one document.
    Partial,
}

impl Outcome {
    fn of(failed: usize) -> Self {
        match failed {
            0 => Outcome::Whole,
            _ => Outcome::Partial,
        }
    }
}

/// Run one command.
pub fn run(cli: &Cli) -> Result<Outcome, CliError> {
    let json = cli.common.json;
    let folder = || library::folder(cli.library.as_deref(), cli.common.quiet);
    match &cli.command {
        Command::Index(args) => {
            return index::run(&Library::create(&folder()?)?, args, json, cli.common.quiet);
        }
        Command::Search(args) => {
            search::run(&Library::open(&folder()?)?, args, json, cli.common.quiet)
        }
        Command::Events(args) => {
            events::run(&Library::open(&folder()?)?, args, json, cli.common.quiet)
        }
        Command::Get(args) => {
            return get::run(&Library::open(&folder()?)?, args, json, cli.common.quiet);
        }
        Command::Scan(args) => {
            let library = Library::open_to_change(&folder()?)?;
            return scan::run(&library, args, json, cli.common.quiet);
        }
        Command::Describe(args) => {
            let library = Library::open_to_change(&folder()?)?;
            return describe::run(&library, args, json, cli.common.quiet);
        }
        Command::Listen(args) => {
            let library = Library::open_to_change(&folder()?)?;
            return listen::run(&library, args, json, cli.common.quiet);
        }
        Command::Models { command } => {
            let at = folder()?;
            match command {
                None => models::list(&at.path, json),
                Some(ModelsCommand::Get { name }) => {
                    models::get(&at.path, *name, json, cli.common.quiet)?;
                }
            }
            Ok(())
        }
        Command::Mirror(args) => {
            let library = Library::open_to_change(&folder()?)?;
            return mirror::run(&library, args, json, cli.common.quiet);
        }
        Command::Audio(args) => listen::audio(&Library::open(&folder()?)?, args, json),
        Command::Import(args) => import::run(&Library::open_to_change(&folder()?)?, args, json),
        Command::Moments(args) => moments::run(&Library::open_to_change(&folder()?)?, args, json),
        Command::People => search::labels(&Library::open(&folder()?)?, Label::Person, json),
        Command::Albums => search::labels(&Library::open(&folder()?)?, Label::Album, json),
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
    }?;
    Ok(Outcome::Whole)
}
