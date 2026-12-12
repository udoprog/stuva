//! Placeholder for documentation.

#[cfg(not(unix))]
compile_error!("stuva only supports Linux and macOS");

mod app;
mod archive;
mod cache;
mod cli;
mod config;
mod db;
mod dirs;
mod expose;
mod format;
mod github;
mod hex;
mod http;
mod identify;
mod logging;
mod platform;
mod report;
mod self_update;
mod source;
mod strategy;
mod tree;
mod ui;
mod unpack;
mod version;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::Opts;
use crate::ui::Ui;

/// The version of releases, which are built with it set.
const VERSION: &str = match option_env!("STUVA_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[tokio::main]
async fn main() -> ExitCode {
    let opts = Opts::parse();
    let ui = Ui::new(opts.plain);

    if let Err(error) = logging::init(ui.clone(), opts.verbose) {
        cli::write_error(&error);
        return ExitCode::FAILURE;
    }

    let result = tokio::select! {
        result = cli::run(opts, &ui) => result,
        _ = tokio::signal::ctrl_c() => {
            ui.close();
            // Work which blocks can't be stopped, so there is no waiting for
            // it. What it leaves behind is cleaned up the next time around.
            std::process::exit(130);
        }
    };

    ui.close();

    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            cli::write_error(&error);
            ExitCode::FAILURE
        }
    }
}
