//! Correcting what is exposed after everything has been moved.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use because::Context as _;
use fanfare::Scope;

use super::{App, Before};

use crate::blocking::run_blocking;
use crate::db::{Install, InstallId};
use crate::edit::Edits;
use crate::entry::Exposure;
use crate::error::{Error, Message, Result};
use crate::expose::moved::{Correction, Exposed};
use crate::expose::{self, Ready};
use crate::strategy::LinkKind;
use crate::tell::{self, Told};

/// The paths of what is for other directories than those in use, by what has
/// them exposed.
pub(super) type Stale = HashMap<InstallId, Vec<String>>;

impl App {
    /// Generate what is exposed again if it is as stuva made it, but for other
    /// directories. Returns what could not be, and why if it should have been.
    pub(super) async fn correct(
        &self,
        scope: &Scope,
        installs: &[Install],
    ) -> Result<(Stale, Vec<Error>)> {
        let mut stale = Stale::new();
        let mut moved = Vec::new();

        for install in installs {
            let (correction, told) = self.correction(install).await?;

            // What has been moved is looked at again, and told about then.
            if correction.placed.is_some() {
                moved.push(install);
            } else {
                told.tell(scope);
                stale.insert(install.id, correction.stale);
            }
        }

        if moved.is_empty() {
            return Ok((stale, Vec::new()));
        }

        // There is no need to wait for others in order to look.
        let _lock = self.lock(scope).await?;
        let _guard = self.commit.lock().await;
        let mut errors = Vec::new();

        for install in moved {
            // It can have been changed, or removed, while waiting.
            let installs = self.db.installs_of(&install.name).await?;

            let Some(install) = installs.iter().find(|i| i.id == install.id) else {
                continue;
            };

            let (mut correction, told) = self.correction(install).await?;
            told.tell(scope);
            let left = stale.entry(install.id).or_default();
            left.append(&mut correction.stale);

            // Links that lead elsewhere are found without this.
            let scripts_and_entries = correction
                .ready
                .iter()
                .filter(|ready| ready.checksum().is_some())
                .map(|ready| ready.path.display().to_string())
                .collect::<Vec<_>>();

            if let Err(e) = self.apply_correction(scope, install, correction).await {
                left.extend(scripts_and_entries);
                let Install { name, version, .. } = install;
                let result = Err::<(), _>(e).with_context(|| Message::Correcting {
                    name: name.clone(),
                    version: version.clone(),
                });
                errors.extend(result.err());
            }
        }

        Ok((stale, errors))
    }

    /// Determine what to correct for an install, without changing anything.
    async fn correction(&self, install: &Install) -> Result<(Correction, Told)> {
        let placed = self.db.exposed(install.id).await?;

        if placed.is_empty() {
            return Ok((Correction::default(), Told::default()));
        }

        let exposed = Arc::new(Exposed {
            fs: self.fs.clone(),
            dirs: self.dirs.clone(),
            name: install.name.clone(),
            install: self.exposes(install).await?,
            placed,
        });

        let entries = {
            let exposed = exposed.clone();
            run_blocking(move || Ok(exposed.has_wrong_entries())).await?
        };

        // What is missing from the package is told about on its own.
        let (ready, told) = match self.generate(install, &exposed.install, entries).await {
            Ok(generated) => generated,
            Err(e) => {
                tracing::debug!(
                    "{}: could not generate what is exposed: {e:#}",
                    install.name
                );
                Default::default()
            }
        };

        let correction = run_blocking(move || Ok(exposed.correct(&ready))).await?;
        Ok((correction, told))
    }

    /// Generate what an install exposes, with or without its desktop `entries`
    /// and the icons for those.
    async fn generate(
        &self,
        install: &Install,
        exposes: &Path,
        entries: bool,
    ) -> Result<(Arc<[Ready]>, Told)> {
        let name = &install.name;
        let entrypoints = self.db.entrypoints(name).await?;
        let Exposure {
            mut links, names, ..
        } = self.exposure(install, entrypoints).await?;

        links
            .retain(|link| entries || !matches!(link.kind, LinkKind::Desktop | LinkKind::Launcher));

        let dir = self.live(install).await?;
        let files = self.db.files(install.id).await?;
        self.prepare_untold(name, &dir, exposes, &files, (links, names))
            .await
    }

    /// Put what is correct in place and record it. If that fails everything is
    /// as it was.
    async fn apply_correction(
        &self,
        scope: &Scope,
        install: &Install,
        correction: Correction,
    ) -> Result<()> {
        let Correction {
            ready,
            files,
            placed,
            ..
        } = correction;

        let Some(placed) = placed else {
            return Ok(());
        };

        let Install { name, version, .. } = install;
        let what = format!("{name} {version}");

        // Nothing else that is exposed is touched.
        let before = Before {
            paths: Vec::new(),
            ready: files
                .iter()
                .filter_map(|file| {
                    let mut ready = ready.iter().find(|r| r.path == file.path)?.clone();
                    ready.content = file.before.clone()?;
                    Some(ready)
                })
                .collect(),
        };

        let ready = Arc::<[Ready]>::from(ready);
        let staged = self.stage_changes();

        {
            let (staged, ready) = (staged.clone(), ready.clone());

            run_blocking(move || {
                ready
                    .iter()
                    .try_for_each(|ready| expose::place(&staged.clone().into(), ready))
            })
            .await?;
        }

        let step = (!files.is_empty()).then(|| scope.step(format_args!("correcting {what}")));

        let result = async {
            self.apply(scope, staged).await?;
            self.db.correct(name.clone(), install.id, placed).await
        }
        .await;

        if result.is_err()
            && let Err(e) = self.restore(scope, name, &before, &ready).await
        {
            let warning = format_args!("could not restore what was exposed before: {e:#}");
            tell::warn(scope, warning, &e);
        }

        let Some(step) = step else {
            return result;
        };

        if result.is_ok() {
            let edits = Edits {
                files,
                ..Edits::default()
            };

            self.done_with(
                &step,
                format!("Corrected what {what} exposes, which was for other directories"),
                edits.describe(),
            );
        }

        tell::end(step, result)?;

        Ok(())
    }
}
