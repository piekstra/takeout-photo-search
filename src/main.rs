use clap::Parser;

fn main() {
    // Rust ignores SIGPIPE, which turns `tps search | head` into a panic.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = takeout_photo_search::cli::Cli::parse();
    if let Err(e) = takeout_photo_search::run(&cli) {
        std::process::exit(pk_cli_core::output::fail(&e, cli.common.json));
    }
}
