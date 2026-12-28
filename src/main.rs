mod cli;

use std::{io::IsTerminal, process::ExitCode};

use anyhow::{Context, bail};
use clap::Parser;
use tracing_subscriber::EnvFilter;

use cli::{Cli, Command};
use reel_bot::app::text;

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Before the runtime starts: this changes the process environment.
    if let Err(e) = load_env_file() {
        eprintln!("error: {e:#}");
        return ExitCode::FAILURE;
    }
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();

    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("could not start the async runtime")
        .and_then(|runtime| runtime.block_on(cli::run(cli.command.unwrap_or(Command::Serve))));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {}", text::redact_queries(&format!("{e:#}")));
            ExitCode::FAILURE
        }
    }
}

fn load_env_file() -> anyhow::Result<()> {
    match dotenvy::from_path(".env") {
        Ok(()) => Ok(()),
        Err(e) if e.not_found() => Ok(()),
        // The parser's own message quotes the line, which may hold a secret.
        Err(dotenvy::Error::LineParse(_, column)) => {
            bail!(
                "a line in .env could not be parsed (near column {column}); quote values that contain spaces"
            )
        }
        Err(_) => bail!("could not read .env"),
    }
}
