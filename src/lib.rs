//! [<img alt="github" src="https://img.shields.io/badge/github-udoprog/stuva-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/stuva)
//! [<img alt="crates.io" src="https://img.shields.io/crates/v/stuva.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/stuva)
//! [<img alt="site" src="https://img.shields.io/badge/site-stuva-e78ac3?style=for-the-badge" height="20">](https://udoprog.github.io/stuva/)
//! [<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-stuva-66c2a5?style=for-the-badge&logoColor=white&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">](https://docs.rs/stuva)
//! [<img alt="manual" src="https://img.shields.io/badge/manual-stuva-b7410e?style=for-the-badge&logo=mdbook&logoColor=white" height="20">](https://udoprog.github.io/stuva/#/manual/)
//!
//! <img alt="A red cottage, cut open to show its rooms, with packages neatly stowed on every floor" src="https://raw.githubusercontent.com/udoprog/stuva/main/site/art/house.svg" width="480">
//!
//! **A tidy home for your command-line tools.**
//!
//! The program you want is already out there, packed in a `.tar.gz` on a release
//! page. **stuva** picks the right one, stows it in your home directory and keeps
//! it up to date. One command, no root, and nothing that the project has to do
//! first. The name is Swedish for *to stow*.
//!
//! ```text
//! > stuva install BurntSushi/ripgrep@14.1.0
//!     note Downloaded ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz (2.4 MiB in 73ms), and verified it with its .sha256
//!     note Installed ripgrep 14.1.0 (rg)
//!            created link /home/you/.local/bin/rg
//!            created link /home/you/.local/share/bash-completion/completions/rg
//!            created link /home/you/.local/share/fish/vendor_completions.d/rg.fish
//!            created link /home/you/.local/share/man/man1/rg.1
//!            created link /home/you/.local/share/zsh/site-functions/_rg
//! ✓   0.3s stuva install BurntSushi/ripgrep@14.1.0
//!
//! > stuva update
//! ✓   0.0s stuva look for updates ripgrep 14.1.0 from BurntSushi/ripgrep
//!     note Downloaded ripgrep-16.0.0-x86_64-unknown-linux-musl.tar.gz (2.1 MiB in 68ms), and verified it with its .sha256
//!     note Installed ripgrep 16.0.0, up from 14.1.0 (rg)
//! ✓   0.4s stuva update ripgrep
//! ```
//!
//! This is what `--plain` writes, a line for each thing as it happens. In a
//! terminal the same is shown with progress bars and colors.
//!
//! **[Visit the site][site]** for a tour, or **[read the manual][manual]** for how
//! all of it works.
//!
//! <br>
//!
//! ## Try it
//!
//! On Linux or macOS:
//!
//! ```sh
//! curl -fsSL https://udoprog.github.io/stuva/install.sh | sh
//! ```
//!
//! Or with Cargo:
//!
//! ```sh
//! cargo install --locked stuva
//! ```
//!
//! Then install something, and make sure that `~/.local/bin` is in your `PATH`:
//!
//! ```sh
//! stuva install sharkdp/fd
//! ```
//!
//! From then on, `stuva update` updates everything that you installed from GitHub,
//! and `stuva self-update` updates stuva itself. There are also `.rpm` and `.deb`
//! packages, see [Installing stuva][installing].
//!
//! <br>
//!
//! ## Why you'll like having it around
//!
//! * **It works with what is already there.** Point it at a GitHub repository, a
//!   URL, or a file or directory that you have: `.tar.gz`, `.zip`, `.tar.xz`,
//!   `.tar.zst`, `.tar` or `.rar`. It figures out the name, the version and what to
//!   install, and `stuva origin` tells it where updates to something that you
//!   installed yourself come from.
//! * **Packages for other systems work too.** A `.deb`, `.rpm`, `.msi`, `.msix` or
//!   `.msixbundle` is unpacked like any other archive, without root, and without
//!   running any of the scripts in it. They are used when a release has no archive
//!   for you.
//! * **Programs keep working.** Every archive stays together in a directory of its
//!   own, so programs still find their libraries and data. Only what the rest of
//!   your system looks for is exposed, in the [XDG directories]: programs, manual
//!   pages, shell completions, icons and desktop entries. `stuva inspect` shows what
//!   each file is used as, both before and after you install something, and `stuva
//!   classify` changes it.
//! * **Paths stay the same.** Programs are run from one directory whichever version
//!   is in use, so what a program remembers about where it is still works after an
//!   update.
//! * **It can be moved.** Move your home directory or copy it to another user, and
//!   programs still run. `stuva verify` corrects your menu of applications, where
//!   full paths are needed.
//! * **There is a way back.** Updating keeps the previous version, and `stuva use`
//!   switches between them.
//! * **What you saved is yours.** If a program saves something next to itself, stuva
//!   tells you about it, and does not remove it until you have decided to ignore it.
//! * **It says so when it doesn't know.** If stuva can't tell how to install an
//!   archive it changes nothing, and shows what is in it along with what it could
//!   and could not figure out. You can have it stowed anyway, and name what to
//!   run yourself.
//! * **You can teach it.** What stuva knows about what files are called is in
//!   recipes. `stuva recipe ls` lists them, and you can add your own, and change or
//!   disable those that are built in.
//! * **It asks before it compromises.** If a project only has something for Windows,
//!   stuva offers to install that and run it through Wine, or Proton from Steam. It
//!   can add it to your menu of applications, and remembers what you decided.
//!   `stuva wine list` shows every Wine and Proton that you have, and you can
//!   choose which one to run them with by default or for each program, and where
//!   it keeps its saves. `stuva wine install proton` installs GE-Proton, which is
//!   updated like everything else.
//! * **Programs don't have to run as root.** If one needs to do some of what only
//!   root can, such as capturing network traffic, stuva can give it the
//!   [capabilities] for that. It asks you first.
//! * **It shows what it changes.** When you change how something is run, you see which
//!   files were created or removed, and a diff of the scripts and desktop entries
//!   that are different. With `--dry-run` you see it without anything being changed.
//! * **It notices changes.** The size and checksum of every file is stored when it
//!   is installed, so `stuva verify` can tell if anything is no longer what was in
//!   the archive, and `stuva files info` shows what was stored.
//! * **It cleans up after itself.** Old versions are removed once an update is in
//!   place, and downloads are only kept for what is installed and the last few
//!   installations.
//! * **It is clear about what it does.** Work in progress is shown live, with
//!   [fanfare], and what was done stays behind as one line each. Listings go to
//!   standard output, and every question has an option that answers it up front,
//!   which stuva hints at where nobody is there to answer.
//!
//! <br>
//!
//! ## As a library
//!
//! What is in this crate other than the `stuva` command is there to test it: a
//! [`System`] is everything that a command uses, and the
//! [`terrarium::Filesystem`] in it can be replaced with one that is in memory.
//! [`run`] reports to a [`fanfare::Scope`], so a test can record what a command
//! describes and answer its questions with a [`fanfare::testing::Recorder`].
//! There are no promises of it being stable.
//!
//! [capabilities]: https://udoprog.github.io/stuva/#/manual/entrypoints
//! [fanfare]: https://docs.rs/fanfare
//! [installing]: https://udoprog.github.io/stuva/#/manual/installing
//! [manual]: https://udoprog.github.io/stuva/#/manual/
//! [site]: https://udoprog.github.io/stuva/
//! [XDG directories]: https://specifications.freedesktop.org/basedir-spec/latest/

#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "tests run scripts and open databases, which need the actual filesystem"
    )
)]

#[cfg(not(unix))]
compile_error!("stuva only supports Linux and macOS");

mod app;
mod archive;
mod assets;
mod blocking;
mod cache;
mod capabilities;
mod checksums;
mod classify;
mod cli;
mod config;
mod current;
mod db;
mod dirs;
mod edit;
mod entry;
mod error;
mod exe;
mod expose;
mod format;
mod fs;
mod github;
mod hex;
mod hint;
mod http;
mod icon;
mod identify;
mod info;
mod kept;
mod platform;
mod recipe;
mod report;
mod self_update;
mod source;
mod strategy;
mod system;
mod tell;
mod tree;
mod ui;
mod unpack;
mod uri;
mod version;
mod wine;

use fanfare::Scope;

pub use crate::cli::Opts;
pub use crate::db::Db;
pub use crate::error::{Error, errors};
pub use crate::system::{
    Edited, Editor, Env, RealEditor, RealRunner, RealStdin, Runner, Stdin, System,
};

/// The version of releases, which are built with it set.
const VERSION: &str = match option_env!("STUVA_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Run a command. Returns whether everything went well, with anything that did
/// not having been shown in `scope`, or the error it ended with.
///
/// It ends as soon as the user asks it to stop. Work which blocks can't be
/// stopped, so it is not waited for, and what it leaves behind is cleaned up the
/// next time around.
pub async fn run(opts: Opts, system: &System, scope: &Scope) -> Result<bool, Error> {
    let interrupt = scope.interrupt();

    tokio::select! {
        result = cli::run(opts, system, scope) => result,
        () = interrupt.wait_async() => Err(Error::from(error::Message::Interrupted)),
    }
}

#[cfg(test)]
#[path = "../tests/support/memory.rs"]
mod test_memory;
