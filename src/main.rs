use clap::Parser;
use takeout_photo_search::Outcome;

fn main() {
    // Rust ignores SIGPIPE, which turns `tps search | head` into a panic.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = takeout_photo_search::cli::Cli::parse();
    // What `run` opened is closed by now.
    let code = match takeout_photo_search::run(&cli) {
        Ok(Outcome::Whole) => 0,
        Ok(Outcome::Partial) => 1,
        Err(e) => pk_cli_core::output::fail(&e, cli.common.json),
    };
    std::process::exit(code);
}
