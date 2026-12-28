//! The family's standard commands: self-update, completions, info.

use clap::CommandFactory;
use clap_complete::Shell;
use pk_cli_core::info::{AuthInfo, CliInfo};
use pk_cli_core::{output, CliError};
use pk_cli_selfupdate::{SelfUpdateArgs, Updater};

use crate::cli::Cli;
use crate::{BIN, REPO};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What `info` lists as this CLI's commands.
const CAPABILITIES: &[&str] = &[
    "index", "search", "events", "get", "scan", "moments", "describe", "listen", "models",
    "mirror", "audio", "import", "people", "albums", "status", "show",
];

pub fn self_update(args: &SelfUpdateArgs, json: bool, quiet: bool) -> Result<(), CliError> {
    Updater {
        repo: REPO.into(),
        binary: BIN.into(),
        target: env!("BUILD_TARGET").into(),
        current: VERSION.into(),
    }
    .run(args, json, quiet)
}

pub fn completions(shell: Shell) {
    clap_complete::generate(shell, &mut Cli::command(), BIN, &mut std::io::stdout());
}

pub fn info() {
    let info = CliInfo::new(
        BIN,
        VERSION,
        &format!("https://github.com/{REPO}"),
        AuthInfo {
            required: false,
            method: "none".into(),
            login_hint: None,
        },
        CAPABILITIES,
    )
    .with_build(pk_cli_core::build_info!());
    output::json(&serde_json::to_value(&info).expect("CliInfo serializes to JSON"));
}
