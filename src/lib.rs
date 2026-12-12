//! Placeholder for documentation.

#[cfg(not(unix))]
compile_error!("stuva only supports Linux and macOS");

mod app;
mod archive;
mod blocking;
mod cache;
mod cli;
mod config;
mod db;
mod dirs;
mod expose;
mod format;
pub mod fs;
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
mod system;
mod tree;
mod ui;
mod unpack;
mod version;

pub use crate::cli::Opts;
pub use crate::db::Db;
pub use crate::logging::{log_globally, subscriber};
pub use crate::system::{Env, System};
pub use crate::ui::Ui;

/// The version of releases, which are built with it set.
const VERSION: &str = match option_env!("STUVA_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Run a command. Returns whether everything went well, with anything that did
/// not having been written to `ui`, which is closed.
pub async fn run(opts: Opts, system: &System, ui: &Ui) -> bool {
    let result = cli::run(opts, system, ui).await;
    ui.close();

    match result {
        Ok(ok) => ok,
        Err(error) => {
            ui.error(&error);
            false
        }
    }
}
