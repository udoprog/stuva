//! `stuva self-update`, which replaces the running stuva with the latest
//! release through [`reinstallme::reinstall`].

use std::sync::Mutex;

use anyhow::{Result, bail};
use reinstallme::reinstall::{Check, Event, Reporter, Update};

use crate::dirs::Dirs;
use crate::ui::Ui;

/// The repository that stuva is released from.
const REPO: &str = "udoprog/stuva";

/// Replace the running stuva. This blocks.
pub fn run(ui: &Ui, dirs: &Dirs, force: bool) -> Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;

    if let Ok(packages) = dirs.packages.canonicalize()
        && exe.starts_with(packages)
    {
        bail!("this stuva was installed by stuva, use `stuva update stuva` instead");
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

    match update.check()? {
        Check::UpToDate { current, .. } => {
            tracing::info!("stuva {current} is up to date");
        }
        Check::Available(pending) => {
            let (from, to) = (pending.current().to_owned(), pending.latest().to_owned());
            pending.install()?;
            tracing::info!("updated stuva from {from} to {to}");
        }
    }

    Ok(())
}
