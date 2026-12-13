//! `stuva self-update`, which replaces the running stuva with the latest
//! release through [`reinstallme::reinstall`].

use std::sync::Mutex;

use because::Context as _;
use reinstallme::reinstall::{Check, Event, Reporter, Update};

use crate::dirs::Dirs;
use crate::error::{Message, Result, fail};
use crate::ui::Ui;

/// The repository that stuva is released from.
const REPO: &str = "udoprog/stuva";

/// Replace the running stuva. This blocks.
pub fn run(ui: &Ui, dirs: &Dirs, force: bool) -> Result<()> {
    let exe = std::env::current_exe()
        .and_then(|exe| exe.canonicalize())
        .context(Message::FindingItself)?;

    if let Ok(packages) = dirs.packages.canonicalize()
        && exe.starts_with(packages)
    {
        fail!(Message::InstalledByItself);
    }

    let task = ui.task("Looking up", "stuva");
    let shared = Mutex::new(task);

    let reporter = Reporter::new(move |event| {
        let Ok(task) = shared.lock() else {
            return;
        };

        match event {
            Event::Downloading { version, total, .. } => {
                task.subject(format!("stuva {version}"));
                task.bytes("Downloading", total.unwrap_or_default());
            }
            Event::DownloadProgress { done, .. } => task.set(*done),
            Event::Extracting { .. } => task.phase("Unpacking"),
            Event::Replacing { exe } => {
                task.phase("Installing");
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
            tracing::info!("stuva {current} is up to date");
        }
        Check::Available(pending) => {
            let (from, to) = (pending.current().to_owned(), pending.latest().to_owned());
            pending.install().context(Message::UpdatingItself)?;
            tracing::info!("updated stuva from {from} to {to}");
        }
    }

    Ok(())
}
