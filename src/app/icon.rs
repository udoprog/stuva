//! Finding the icons that the user chooses.

use std::path::{Path, PathBuf};

use because::Context as _;

use super::{App, inside};
use crate::assets::{Address, Asset, Kind, Picked, clean_name};
use crate::blocking::run_blocking;
use crate::db::Db;
use crate::error::{Error, Message, Result, fail};
use crate::icon::Image;
use crate::system::Env;

/// What an icon is called if there is nothing else to call it.
const UNNAMED: &str = "icon";

impl App {
    /// Find the icon that is meant for something in a package. This is the URI
    /// or the name of an asset, or otherwise a file, which is added to the
    /// assets of the package.
    ///
    /// A file can also be relative to the install in use, which is what paths
    /// are relative to when a package is inspected.
    pub async fn choose_icon(&self, env: &Env, package: &str, path: PathBuf) -> Result<Picked> {
        let install = self.in_use(package).await?;
        let package = &install.name;
        let text = path.to_str();

        let mut assets = self.db.assets().await?;
        assets.retain(|asset| asset.is_in(None) || asset.is_in(Some(package)));

        if let Some(text) = text
            && Address::is_uri(text)
        {
            return Ok(Picked {
                asset: by_uri(assets, package, text)?,
                image: None,
                is_new: false,
            });
        }

        let mut places = vec![in_current_dir(env, &path)];

        if path.is_relative()
            && let Some(text) = text
            && let Ok(path) = inside(package, text)
        {
            places.push(self.live(&install).await?.join(path));
        }

        if let Some(name) = text.and_then(clean_name) {
            let named = assets.iter().filter(|asset| asset.address.name == name);
            let named = named.collect::<Vec<_>>();
            let file = self.first_file(&places).await?;

            match (named.as_slice(), file) {
                ([], Some(_)) => {}
                ([], None) => {
                    return self
                        .import_icon(package, &assets, places)
                        .await
                        .with_context(|| Message::NoAssetOrFile { name });
                }
                ([asset], None) => {
                    return Ok(Picked {
                        asset: (*asset).clone(),
                        image: None,
                        is_new: false,
                    });
                }
                (named, file) => {
                    let named = named.iter().map(|asset| asset.to_string());
                    let file = file.iter().map(|path| path.display().to_string());
                    let all = named.chain(file).collect::<Vec<_>>();
                    fail!(Message::SeveralAssets {
                        text: name,
                        all: all.join(", ")
                    });
                }
            }
        }

        self.import_icon(package, &assets, places).await
    }

    /// The first out of several paths that there is a file at.
    async fn first_file(&self, places: &[PathBuf]) -> Result<Option<PathBuf>> {
        let (fs, places) = (self.fs.clone(), places.to_vec());

        run_blocking(move || {
            let mut places = places.into_iter();
            Ok(places.find(|path| crate::icon::is_file(&*fs, path)))
        })
        .await
    }

    /// Read an icon for a package from the first of `places` where there is one.
    /// If the package has the same one already, then that is used.
    async fn import_icon(
        &self,
        package: &str,
        assets: &[Asset],
        places: Vec<PathBuf>,
    ) -> Result<Picked> {
        let (image, called) = self.read_icon(places).await?;

        let mut own = assets.iter().filter(|asset| asset.is_in(Some(package)));

        if let Some(asset) = own.find(|asset| asset.file == image.icon) {
            return Ok(Picked {
                asset: asset.clone(),
                image: Some(image),
                is_new: false,
            });
        }

        let base = crate::identify::clean_name(&called).unwrap_or_else(|| UNNAMED.to_owned());

        // Neither is one that is global, since the name on its own would not
        // tell them apart.
        let is_taken = |name: &str| assets.iter().any(|asset| asset.address.name == name);

        let name = if is_taken(&base) {
            let mut names = (2..).map(|n| format!("{base}-{n}"));
            names.find(|name| !is_taken(name)).unwrap_or(base)
        } else {
            base
        };

        Ok(Picked {
            asset: Asset {
                id: Db::asset_id()?,
                address: Address {
                    package: Some(package.to_owned()),
                    kind: Kind::Icon,
                    name,
                },
                file: image.icon,
            },
            image: Some(image),
            is_new: true,
        })
    }

    /// Read an icon, along with what it could be called.
    pub(super) async fn read_icon(&self, places: Vec<PathBuf>) -> Result<(Image, String)> {
        let fs = self.fs.clone();
        run_blocking(move || Image::choose(&*fs, &places)).await
    }
}

/// What a path that the user has given is relative to.
pub(super) fn in_current_dir(env: &Env, path: &Path) -> PathBuf {
    match &env.current_dir {
        Some(dir) => dir.join(path),
        None => path.to_owned(),
    }
}

/// Find an asset that can be used for a package.
fn by_uri(assets: Vec<Asset>, package: &str, text: &str) -> Result<Asset> {
    let address = Address::parse(text).with_context(|| Message::NotAddress {
        expected: Address::EXPECTED,
        text: text.to_owned(),
    })?;

    if let Some(other) = address.package.as_deref()
        && other != package
    {
        fail!(Message::AssetOfOther {
            address: address.to_string(),
            other: other.to_owned(),
            package: package.to_owned()
        });
    }

    let mut assets = assets.into_iter();

    assets
        .find(|asset| asset.address == address)
        .ok_or_else(|| {
            Error::from(Message::NoAsset {
                text: address.to_string(),
            })
        })
}
