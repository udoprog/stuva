//! `stuva self-update`, which replaces the running stuva with the latest
//! release through [`reinstallme::reinstall`].

use std::sync::Mutex;

use because::Context as _;
use fanfare::Scope;
use reinstallme::reinstall::{Check, Event, Reporter, Update};
use terrarium::Filesystem;

use crate::dirs::Dirs;
use crate::error::{Message, Result, fail};
use crate::tell::{self, Progress};

/// The repository that stuva is released from.
const REPO: &str = "udoprog/stuva";

/// Replace the running stuva. This blocks.
pub fn run(fs: &Filesystem, scope: &Scope, dirs: &Dirs, force: bool) -> Result<()> {
    let exe = std::env::current_exe()
        .and_then(|exe| fs.canonicalize(exe))
        .context(Message::FindingItself)?;

    if let Ok(packages) = fs.canonicalize(&dirs.packages)
        && exe.starts_with(packages)
    {
        fail!(Message::InstalledByItself);
    }

    scope
        .step("updating stuva")
        .run(|scope| update(scope, force))
}

fn update(scope: &Scope, force: bool) -> Result<()> {
    tell::phase(scope, "looking up");
    let progress = Mutex::new(None::<Progress>);
    let step = scope.clone();

    let reporter = Reporter::new(move |event| {
        let Ok(mut progress) = progress.lock() else {
            return;
        };

        match event {
            Event::Downloading { version, total, .. } => {
                let activity = format_args!("downloading stuva {version}");
                *progress = Some(Progress::bytes(&step, activity, *total));
            }
            Event::DownloadProgress { done, .. } => {
                if let Some(progress) = &*progress {
                    progress.set(*done);
                }
            }
            Event::Extracting { .. } => tell::phase(&step, "unpacking"),
            Event::Replacing { exe } => {
                tell::phase(&step, "installing");
                tracing::debug!("replacing {}", exe.display());
            }
            _ => {}
        }
    });

    let update = Update::new("stuva", REPO, crate::VERSION)
        .force(force)
        .reporter(reporter);

    match update.check().context(Message::CheckingItself)? {
        Check::UpToDate { current, .. } => {
            scope.note(format_args!("stuva {current} is up to date"));
        }
        Check::Available(pending) => {
            let (from, to) = (pending.current().to_owned(), pending.latest().to_owned());
            pending.install().context(Message::UpdatingItself)?;
            scope.note(format_args!("Updated stuva from {from} to {to}"));
        }
    }

    Ok(())
}
