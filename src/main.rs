//! The command line of stuva, all of which is in the library.

use std::process::ExitCode;

use clap::Parser;
use stuva::{Opts, System, Ui};

#[tokio::main]
async fn main() -> ExitCode {
    let opts = Opts::parse();
    let system = System::current();
    let ui = Ui::new(opts.plain);

    let ok = tokio::select! {
        ok = async {
            match stuva::log_globally(&opts, &system, &ui) {
                Ok(()) => stuva::run(opts, &system, &ui).await,
                Err(error) => {
                    ui.error(&error.into());
                    false
                }
            }
        } => ok,
        _ = tokio::signal::ctrl_c() => {
            ui.close();
            // Work which blocks can't be stopped, so there is no waiting for
            // it. What it leaves behind is cleaned up the next time around.
            std::process::exit(130);
        }
    };

    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
