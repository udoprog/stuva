//! [<img alt="github" src="https://img.shields.io/badge/github-udoprog/stuva-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/stuva)
//! [<img alt="crates.io" src="https://img.shields.io/crates/v/stuva.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/stuva)
//! [<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-stuva-66c2a5?style=for-the-badge&logoColor=white&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">](https://docs.rs/stuva)
//! [<img alt="manual" src="https://img.shields.io/badge/manual-stuva-0f766e?style=for-the-badge&logo=mdbook&logoColor=white" height="20">](https://udoprog.github.io/stuva/#/manual/)
//!
//! Install prebuilt release archives into your home directory, and keep track of
//! them.
//!
//! Many projects publish a `.tar.gz`, `.zip`, `.tar.xz` or `.tar.zst` with
//! everything they need in it, and leave it up to you to unpack it somewhere,
//! add it to your `PATH`, and remember to do it again for the next release.
//! **stuva** does that for you. The name is Swedish for *to stow*.
//!
//! ```text
//! > stuva install BurntSushi/ripgrep@14.1.0 sharkdp/fd
//! ✓ Downloaded fd-v10.5.2-x86_64-unknown-linux-gnu.tar.gz (1.7 MiB in 81ms)
//! ✓ Downloaded ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz (2.4 MiB in 111ms)
//! ✓ Installed fd 10.5.2 (fd)
//! ✓ Installed ripgrep 14.1.0 (rg)
//!
//! > stuva update
//! ✓ Downloaded ripgrep-16.0.0-x86_64-unknown-linux-musl.tar.gz (2.1 MiB in 46ms)
//! ✓ Installed ripgrep 16.0.0, up from 14.1.0 (rg)
//! ```
//!
//! * **Works with what is already there.** Projects do not have to do anything
//!   to be supported. stuva takes GitHub repositories, URLs and local archives,
//!   and figures out the name, the version and what to install from them.
//! * **Does not break what it installs.** Archives are unpacked as they are into
//!   a directory of their own, so programs still find their libraries and data.
//!   Programs, manual pages, shell completions, icons and desktop entries are
//!   then exposed in the [XDG directories] where everything else looks for them.
//! * **Explains itself.** If stuva can't tell how to install an archive it
//!   changes nothing, and shows what is in it along with what it could and could
//!   not figure out.
//! * **Keeps versions side by side.** Updating keeps the previous version, and
//!   `stuva use` switches between them.
//! * **Notices changes.** The size and checksum of every file is stored when it
//!   is installed, so `stuva verify` can tell if anything is no longer what was
//!   in the archive.
//! * **Cleans up after itself.** Downloaded archives are only kept for what is
//!   installed and the last few installations.
//!
//! **[Read the manual][manual]** for how all of it works.
//!
//! <br>
//!
//! ## Getting started
//!
//! Install a prebuilt binary on Linux or macOS (see [Installing
//! stuva][installing] for other ways):
//!
//! ```sh
//! curl -fsSL https://udoprog.github.io/stuva/install.sh | sh
//! ```
//!
//! Or install from crates.io with Cargo:
//!
//! ```sh
//! cargo install --locked stuva
//! ```
//!
//! Then install something with it, and make sure that `~/.local/bin` is in your
//! `PATH`:
//!
//! ```sh
//! stuva install sharkdp/fd
//! ```
//!
//! Later on, `stuva update` updates everything that was installed from GitHub,
//! and `stuva self-update` updates stuva itself.
//!
//! <br>
//!
//! ## As a library
//!
//! What is in this crate other than the `stuva` command is there to test it: a
//! [`System`] is everything that a command uses, and the [`fs::Filesystem`] in
//! it can be replaced with one that is in memory. There are no promises of it
//! being stable.
//!
//! [installing]: https://udoprog.github.io/stuva/#/manual/installing
//! [manual]: https://udoprog.github.io/stuva/#/manual/
//! [XDG directories]: https://specifications.freedesktop.org/basedir-spec/latest/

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
