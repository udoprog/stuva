//! Telling what the files in a package are.

use fanfare::Scope;

use super::{App, Changes, inside};

use crate::blocking::run_blocking;
use crate::classify::Kind;
use crate::classify::chosen::{Classification, Unused};
use crate::db::Install;
use crate::entry::{Entrypoints, Exposure};
use crate::error::{Message, Result, fail};
use crate::expose::argument;
use crate::hint::hint;
use crate::icon::Image;
use crate::kept;
use crate::tell::Telling;

impl App {
    /// Tell what files in a package are, or go back to what stuva comes up with
    /// for them without a `kind`. Everything that depends on it is exposed
    /// again.
    pub async fn classify(
        &self,
        scope: &Scope,
        spec: &str,
        text: &str,
        kind: Option<Kind>,
        priority: Option<u32>,
        force: bool,
    ) -> Result<()> {
        if kind == Some(Kind::None) && priority.is_some() {
            fail!(Message::PriorityOfNone);
        }

        let _guard = self.commit.lock().await;

        let install = self.in_use(spec).await?;
        let name = &install.name;
        let what = format!("{name} {}", install.version);
        let path = inside(name, text)?;
        let install = &install;

        scope
            .step(format_args!("classifying {path} in {name}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let before = self.db.entrypoints(name).await?;
                let mut after = before.clone();

                match kind {
                    Some(kind) => after.classified.insert(Classification {
                        path: path.clone(),
                        kind,
                        priority,
                    }),
                    None if before.classified.get(&path).is_none() => {
                        fail!(Message::NotClassified {
                            path,
                            name: name.clone()
                        })
                    }
                    None => after.classified.remove(&path),
                }

                if after == before {
                    self.done(scope, format!("{path} in {what} already is like that"));
                    return Ok(());
                }

                let missing = self.exposure(install, before).await?.missing;
                let exposure = self.exposure(install, after.clone()).await?;

                // It would hold up every update if these were left without anything to
                // run.
                if let Some(lost) = exposure.missing.iter().find(|m| !missing.contains(m)) {
                    fail!(Message::WouldLose {
                        entry: lost.name.clone(),
                        reason: lost.reason.to_string(),
                        package: name.clone()
                    });
                }

                let mut unused = exposure.automatic.unused.iter();

                match unused.find(|unused| unused.classification.path == path) {
                    // There can be something in another version.
                    Some(Unused {
                        missing: true,
                        reason,
                        ..
                    }) => drop(scope.warning(format_args!(
                        "it makes no difference to {what}, since {reason}"
                    ))),
                    Some(Unused { reason, .. }) => fail!(Message::NotUsed {
                        reason: reason.clone()
                    }),
                    None => self.check_icons(install, &exposure, &path).await?,
                }

                let changes = Changes {
                    classified: Some(after.classified.clone()),
                    ..Changes::default()
                };

                let edits = self
                    .change_entrypoints(scope, install, &exposure, changes, None, force.into())
                    .await?;

                let done = match after.classified.get(&path) {
                    Some(classification) => {
                        format!(
                            "Classified {path} in {what} as {}",
                            classification.describe()
                        )
                    }
                    None => format!("Reset what {path} is in {what}"),
                };

                let is_same = edits.files.is_empty();
                self.done_with(scope, done, edits.describe());
                tell(self.telling, scope, name, &path, &after, &exposure);

                if is_same {
                    scope.note("nothing that is exposed is different because of it");
                    hint!(
                        scope,
                        "see `stuva classify {} {}` for what is used",
                        argument(name),
                        argument(&path)
                    );
                }

                Ok(())
            })
            .await
    }

    /// Make sure that there is something that can be used among the icons at a
    /// path, if there are any.
    async fn check_icons(&self, install: &Install, exposure: &Exposure, path: &str) -> Result<()> {
        let of = [path.to_owned()];
        let icons = exposure.automatic.pictures.icons.keys();

        let icons = icons
            .filter(|icon| kept::covers(&of, icon.as_str()))
            .cloned()
            .collect::<Vec<_>>();

        let dir = self.live(install).await?;
        let fs = self.fs.clone();

        run_blocking(move || {
            let mut error = None;

            for icon in icons {
                match Image::read(&*fs, &icon.to_path(&dir)) {
                    Ok(..) => return Ok(()),
                    Err(e) => error = error.or(Some(e)),
                }
            }

            error.map_or(Ok(()), Err)
        })
        .await
    }
}

/// Tell about what else has been decided that goes before what a path has been
/// classified as.
fn tell(
    telling: Telling,
    scope: &Scope,
    name: &str,
    path: &str,
    entrypoints: &Entrypoints,
    exposure: &Exposure,
) {
    let of = [path.to_owned()];
    let package = argument(name);
    let none = &exposure.automatic.pictures.none;

    for entry in &entrypoints.explicit {
        if none.contains(&entry.path) && kept::covers(&of, entry.path.as_str()) {
            telling.done(
                scope,
                format!(
                    "{} still runs {}, since that is what you have named it for",
                    entry.name, entry.path
                ),
            );
            hint!(
                scope,
                "use `stuva entry remove {package} {}` to not have it",
                argument(&entry.name)
            );
        }
    }

    for candidate in &exposure.automatic.candidates {
        let link = &candidate.link;

        if candidate.chosen
            && kept::covers(&of, link.source.as_str())
            && let Some(program) = link.program()
            && entrypoints.removed.contains(program)
        {
            telling.done(scope, format!("{program} has been removed from {name}"));
            hint!(
                scope,
                "use `stuva entry edit {package} {} --reset` to get it back",
                argument(program)
            );
        }
    }
}
