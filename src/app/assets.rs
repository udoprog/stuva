//! Keeping track of what the user has added or chosen that is in no archive.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use because::Context as _;
use fanfare::Scope;

use super::icon::in_current_dir;
use super::{App, Force};

use crate::assets::{self, Address, Asset, Kind, clean_name};
use crate::blocking::run_blocking;
use crate::db::{Changes, Db};
use crate::edit::Edits;
use crate::error::{Error, Message, Result, fail};
use crate::expose::argument;
use crate::hint::hint;
use crate::icon::Image;
use crate::identify;
use crate::system::Env;
use crate::tell;

/// An asset, and everything that there is to know about it.
pub struct Described {
    pub asset: Asset,
    pub path: PathBuf,
    /// What is in it. `None` if that is gone or has been changed.
    pub image: Option<Image>,
    /// The package and name of everything that it is used for.
    pub users: Vec<(String, String)>,
}

impl App {
    /// Find the asset that the user means by its URI, or by its name if there
    /// are no others with that.
    pub async fn asset(&self, text: &str) -> Result<Asset> {
        let mut assets = self.db.assets().await?;

        if Address::is_uri(text) {
            let address = Address::parse(text).with_context(|| Message::NotAddress {
                expected: Address::EXPECTED,
                text: text.to_owned(),
            })?;
            assets.retain(|asset| asset.address == address);
        } else {
            let name = clean_name(text).ok_or_else(|| {
                Error::from(Message::BadAssetName {
                    text: text.to_owned(),
                })
            })?;
            assets.retain(|asset| asset.address.name == name);
        }

        match assets.as_slice() {
            [asset] => Ok(asset.clone()),
            [] => fail!(Message::NoAsset {
                text: text.to_owned()
            }),
            several => {
                let uris = several.iter().map(Asset::to_string).collect::<Vec<_>>();
                fail!(Message::SeveralAssets {
                    text: text.to_owned(),
                    all: uris.join(", ")
                });
            }
        }
    }

    /// Look at every asset, or only those of a package.
    pub async fn assets(&self, package: Option<&str>) -> Result<Vec<Described>> {
        let mut assets = self.db.assets().await?;

        if let Some(package) = package {
            let installs = self.package(package).await?;
            assets.retain(|asset| installs.iter().any(|i| asset.is_in(Some(&i.name))));
        }

        let users = self.asset_users().await?;
        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());

        run_blocking(move || {
            let described = assets.into_iter().map(|asset| {
                let data = assets::read(&fs, &dirs, &asset);

                let users = users.iter().filter(|(used, ..)| *used == asset);
                let users = users.map(|(_, package, name)| (package.clone(), name.clone()));

                Described {
                    path: dirs.asset(&asset),
                    image: data.and_then(|data| Image::parse_chosen(data).ok()),
                    users: users.collect(),
                    asset,
                }
            });

            Ok(described.collect())
        })
        .await
    }

    /// Everything that an asset has been chosen for, as the package and the
    /// name of it.
    async fn asset_users(&self) -> Result<Vec<(Asset, String, String)>> {
        let installs = self.db.installs().await?;
        let packages = installs.into_iter().map(|install| install.name);
        let mut users = Vec::new();

        for package in packages.collect::<BTreeSet<_>>() {
            let entrypoints = self.db.entrypoints(&package).await?;

            for (name, choices) in entrypoints.choices() {
                if let Some(asset) = &choices.icon {
                    users.push((asset.clone(), package.clone(), name.to_owned()));
                }
            }
        }

        Ok(users)
    }

    /// Add an asset that every package can use.
    pub async fn add_asset(
        &self,
        scope: &Scope,
        env: &Env,
        path: &Path,
        name: Option<String>,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;
        scope
            .step(format_args!("adding {}", path.display()))
            .run_async(|scope| async move {
                let scope = &scope;
                let (image, called) = self.read_icon(vec![in_current_dir(env, path)]).await?;

                let name = match name {
                    Some(name) => check_name(&name)?,
                    None => identify::clean_name(&called)
                        .ok_or_else(|| Error::from(Message::NamelessAsset))?,
                };

                let asset = Asset {
                    id: Db::asset_id()?,
                    address: Address {
                        package: None,
                        kind: Kind::Icon,
                        name,
                    },
                    file: image.icon,
                };

                let assets = self.db.assets().await?;

                match assets.iter().find(|other| other.address == asset.address) {
                    Some(other) if other.file == asset.file => {
                        // There is no other copy, so this is how to get it back.
                        self.store_asset(other, &image).await?;
                        self.done(scope, format!("{asset} already is there"));
                    }
                    Some(_) => fail!(Message::OtherAsset {
                        asset: asset.to_string()
                    }),
                    None => {
                        self.store_asset(&asset, &image).await?;

                        if let Err(e) = self.db.add_asset(asset.clone()).await {
                            self.clean_assets(scope, None).await;
                            return Err(e);
                        }

                        self.done(scope, format!("Added {asset}"));
                    }
                }

                hint!(
                    scope,
                    "use it with `stuva entry edit <name> --icon {}`",
                    argument(&asset.address.name)
                );
                Ok(())
            })
            .await
    }

    /// Change what an asset is called or what is in it. Everything that uses it
    /// follows along.
    pub async fn edit_asset(
        &self,
        scope: &Scope,
        env: &Env,
        text: &str,
        name: Option<String>,
        path: Option<&Path>,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        if name.is_none() && path.is_none() {
            fail!(Message::NothingToEditAsset {
                text: text.to_owned()
            });
        }

        let before = self.asset(text).await?;
        scope
            .step(format_args!("changing {before}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let mut after = before.clone();

                if let Some(name) = name {
                    after.address.name = check_name(&name)?;
                    let assets = self.db.assets().await?;

                    if let Some(other) = assets
                        .iter()
                        .find(|other| other.id != after.id && other.address == after.address)
                    {
                        fail!(Message::AssetNameTaken {
                            other: other.to_string()
                        });
                    }
                }

                let mut is_back = false;

                if let Some(path) = path {
                    let (image, _) = self.read_icon(vec![in_current_dir(env, path)]).await?;
                    after.file = image.icon;
                    is_back = self.store_asset(&after, &image).await? && after.file == before.file;
                }

                let is_same = after == before && !is_back;

                let result = match is_same {
                    true => Ok(()),
                    false => self.db.update_asset(after.clone()).await,
                };

                let package = before.address.package.as_deref();

                if let Err(e) = result {
                    self.clean_assets(scope, package).await;
                    return Err(e);
                }

                // Not everything might have been exposed the last time.
                let (edits, errors) = if after.file != before.file || is_back || is_same {
                    let users = self.asset_users().await?;
                    let users = users.into_iter().filter(|(asset, ..)| asset.id == after.id);
                    self.expose_all(scope, users.map(|(_, package, _)| package).collect())
                        .await
                } else {
                    Default::default()
                };

                self.clean_assets(scope, package).await;

                let renamed = if after.address == before.address {
                    String::new()
                } else {
                    format!(" to {after}")
                };

                let text = match is_same {
                    true => format!("{before} already is like that"),
                    false => format!("Changed {before}{renamed}"),
                };

                let details = edits.iter().flat_map(Edits::describe).collect();
                self.done_with(scope, text, details);
                failed(scope, &after, errors)
            })
            .await
    }

    /// Remove an asset. What it is used for goes back to the icon that it would
    /// have without it, which has to be forced.
    pub async fn remove_asset(&self, scope: &Scope, text: &str, force: bool) -> Result<()> {
        let _guard = self.commit.lock().await;
        let asset = self.asset(text).await?;
        scope
            .step(format_args!("removing {asset}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let mut users = self.asset_users().await?;
                users.retain(|(used, ..)| used.id == asset.id);

                if !users.is_empty() && !force {
                    let names = users
                        .iter()
                        .map(|(_, package, name)| format!("{name} in {package}"));
                    let names = names.collect::<Vec<_>>().join(", ");
                    fail!(Message::AssetInUse {
                        asset: asset.to_string(),
                        names
                    });
                }

                self.db.delete_asset(asset.id).await?;

                let packages = users.into_iter().map(|(_, package, _)| package).collect();
                let (edits, errors) = self.expose_all(scope, packages).await;
                self.clean_assets(scope, asset.address.package.as_deref())
                    .await;

                let details = edits.iter().flat_map(Edits::describe).collect();
                self.done_with(scope, format!("Removed {asset}"), details);
                failed(scope, &asset, errors)
            })
            .await
    }

    /// Put what is in an asset in place. Returns whether it was not there.
    async fn store_asset(&self, asset: &Asset, image: &Image) -> Result<bool> {
        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
        let (asset, image) = (asset.clone(), image.clone());

        run_blocking(move || {
            let is_there = assets::intact(&fs, &dirs, &asset);
            assets::store(&fs, &dirs, &asset, &image)?;
            Ok(!is_there)
        })
        .await
    }

    /// Expose what is in use of some packages again, since something that they
    /// use has changed. One of them failing does not stop the others.
    pub(super) async fn expose_all(
        &self,
        scope: &Scope,
        packages: BTreeSet<String>,
    ) -> (Vec<Edits>, Vec<(String, Error)>) {
        let mut edits = Vec::new();
        let mut errors = Vec::new();

        for package in packages {
            match self.expose_package(scope, &package).await {
                Ok(changed) => edits.extend(changed),
                Err(e) => errors.push((package, e)),
            }
        }

        (edits, errors)
    }

    async fn expose_package(&self, scope: &Scope, package: &str) -> Result<Option<Edits>> {
        let installs = self.db.installs_of(package).await?;

        let Some(install) = installs.iter().find(|install| install.active) else {
            return Ok(None);
        };

        self.check_there(&install.name, &install.version).await?;
        let entrypoints = self.db.entrypoints(package).await?;
        let exposure = self.exposure(install, entrypoints).await?;

        self.change_entrypoints(
            scope,
            install,
            &exposure,
            Changes::default(),
            None,
            Force::with_use(install),
        )
        .await
        .map(Some)
    }
}

/// Make sure that something can be what an asset is called.
fn check_name(name: &str) -> Result<String> {
    clean_name(name).with_context(|| Message::BadNewAssetName {
        name: name.to_owned(),
    })
}

/// Tell about the packages that still are like they were before.
fn failed(scope: &Scope, asset: &Asset, errors: Vec<(String, Error)>) -> Result<()> {
    let mut errors = errors.into_iter();

    let Some((package, error)) = errors.next() else {
        return Ok(());
    };

    for (package, e) in errors {
        tell::warn(
            scope,
            format_args!("{package} could not be changed along with {asset}: {e:#}"),
            &e,
        );
    }

    Err(error).with_context(|| Message::AlongWith {
        package,
        asset: asset.to_string(),
    })
}
