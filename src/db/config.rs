//! What is known about something that no query looks up, joins or orders by, as
//! JSON by a key in the `*_config` table of what it belongs to.
//!
//! What has not been chosen is never written, so a missing key is the default,
//! and going back to that removes it. A key that is not in here was written by
//! another version of stuva: it is skipped when reading, and left alone when
//! writing.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use because::Context;
use serde::Deserialize;
use serde_json::{Map, Value as Json};
use terrarium::Capabilities;

use super::id::{AssetId, Id};
use crate::classify::chosen::Classified;
use crate::current::{How, Seen};
use crate::entry::Kind;
use crate::error::{Message, Result};
use crate::identify;
use crate::platform::Platform;
use crate::uri::Uri;
use crate::wine::Runner;

/// What something is stored by, along with the type that it has.
pub struct ConfigKey<T> {
    text: &'static str,
    value: PhantomData<fn(T) -> T>,
}

const fn key<T>(text: &'static str) -> ConfigKey<T> {
    ConfigKey {
        text,
        value: PhantomData,
    }
}

/// What to run programs for Windows with when nothing has been chosen for them.
/// This is in the `config` table, along with everything else that is about
/// stuva as a whole.
pub const DEFAULT_WINE: ConfigKey<Runner> = key("wine");
/// Everything that can be in the `config` table.
pub const STUVA: &[&str] = &[DEFAULT_WINE.text];

/// The platform to install a package for, unless it is the one stuva runs on.
pub const PLATFORM: ConfigKey<Platform> = key("platform");
/// Whether to add something to the menu of applications. For a package this is
/// about its graphical programs, and for an entrypoint it goes before that.
pub const DESKTOP: ConfigKey<bool> = key("desktop");
/// The asset pattern or filter to use when picking a file from future releases.
pub const ASSET_PATTERN: ConfigKey<String> = key("asset_pattern");
/// The release tag pattern or filter to use when looking for future releases.
pub const RELEASE_PATTERN: ConfigKey<String> = key("release_pattern");
/// Whether a package is only unpacked.
pub const STOW: ConfigKey<bool> = key("stow");
/// What the directory of the install in use is made of.
pub const CURRENT: ConfigKey<How> = key("current");

/// What the user keeps of what was added or changed in a package.
pub const KEEP: ConfigKey<Vec<String>> = key("keep");
/// What the user does not care about out of that.
pub const IGNORE: ConfigKey<Vec<String>> = key("ignore");

/// What the user has told that the files in a package are.
pub const CLASSIFIED: ConfigKey<Classified> = key("classified");

/// The strategy that was used for an install.
pub const STRATEGY: ConfigKey<String> = key("strategy");
/// The repository on GitHub that an install is from.
pub const REPO: ConfigKey<String> = key("repo");
/// The release that it is from.
pub const TAG: ConfigKey<String> = key("tag");
/// The file in that release.
pub const ASSET: ConfigKey<String> = key("asset");
/// When the last of its files was unpacked, in nanoseconds since the Unix epoch.
pub const UNPACKED_AT: ConfigKey<i64> = key("unpacked_at");
/// What else is known about its files. This can be large, so it is not read
/// along with the rest.
pub const SEEN: ConfigKey<Seen> = key("seen");
/// Whether what it exposes goes through `current`, unlike that of what an
/// earlier version of stuva has switched to.
pub const THROUGH_CURRENT: ConfigKey<bool> = key("through_current");

/// How to run an entrypoint.
pub const KIND: ConfigKey<Kind> = key("kind");
/// What an entrypoint is called in the menu.
pub const TITLE: ConfigKey<String> = key("title");
/// What an entrypoint is described as in the menu.
pub const DESCRIPTION: ConfigKey<String> = key("description");
/// The icon of an entrypoint in the menu, which is an asset of the package or one
/// that is global.
pub const ICON: ConfigKey<AssetId> = key("icon");
/// What to run an entrypoint for Windows with, instead of what is found.
pub const WINE: ConfigKey<Runner> = key("wine");
/// The directory to use as the Wine prefix of an entrypoint, instead of one that
/// belongs to the package.
pub const PREFIX: ConfigKey<String> = key("prefix");
/// What an entrypoint can do that otherwise only root can, which is a list of
/// their names.
pub const CAPABILITIES: ConfigKey<Capabilities> = key("capabilities");
/// Environment variables to set when running an entrypoint.
pub const ENV: ConfigKey<BTreeMap<String, String>> = key("env");
/// What an automatic entrypoint is run by instead of its name.
pub const RENAME: ConfigKey<String> = key("rename");
/// Whether an automatic entrypoint is not exposed.
pub const REMOVED: ConfigKey<bool> = key("removed");

/// Something that can be stored.
pub trait Value: Sized {
    fn encode(&self) -> Json;

    /// `None` if it is not something that this version knows of.
    fn decode(json: &Json) -> Option<Self>;
}

impl Value for bool {
    fn encode(&self) -> Json {
        Json::Bool(*self)
    }

    fn decode(json: &Json) -> Option<Self> {
        json.as_bool()
    }
}

impl Value for i64 {
    fn encode(&self) -> Json {
        Json::from(*self)
    }

    fn decode(json: &Json) -> Option<Self> {
        json.as_i64()
    }
}

impl Value for AssetId {
    fn encode(&self) -> Json {
        Json::from(self.bits())
    }

    fn decode(json: &Json) -> Option<Self> {
        json.as_i64().map(Self::from_bits)
    }
}

impl Value for Vec<String> {
    fn encode(&self) -> Json {
        Json::from(self.as_slice())
    }

    fn decode(json: &Json) -> Option<Self> {
        json.as_array()?
            .iter()
            .map(|text| Some(text.as_str()?.to_owned()))
            .collect()
    }
}

impl Value for BTreeMap<String, String> {
    fn encode(&self) -> Json {
        Json::Object(
            self.iter()
                .map(|(k, v)| (k.clone(), Json::String(v.clone())))
                .collect(),
        )
    }

    fn decode(json: &Json) -> Option<Self> {
        json.as_object()?
            .iter()
            .map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect()
    }
}

impl Value for Capabilities {
    fn encode(&self) -> Json {
        Json::from(self.names().collect::<Vec<_>>())
    }

    fn decode(json: &Json) -> Option<Self> {
        let mut names = json.as_array()?.iter();

        names.try_fold(Self::NONE, |all, name| {
            Some(all.union(crate::capabilities::named(name.as_str()?)?))
        })
    }
}

macro_rules! json {
    ($($ty:ty),*) => {
        $(
            impl Value for $ty {
                fn encode(&self) -> Json {
                    // There is nothing in it that can fail.
                    serde_json::to_value(self).unwrap_or_default()
                }

                fn decode(json: &Json) -> Option<Self> {
                    Self::deserialize(json).ok()
                }
            }
        )*
    };
}

json!(Seen, Classified);

macro_rules! text {
    ($($ty:ty { $encode:expr, $decode:expr })*) => {
        $(
            impl Value for $ty {
                fn encode(&self) -> Json {
                    let encode: fn(&Self) -> String = $encode;
                    Json::String(encode(self))
                }

                fn decode(json: &Json) -> Option<Self> {
                    let decode: fn(&str) -> Option<Self> = $decode;
                    decode(json.as_str()?)
                }
            }
        )*
    };
}

text! {
    String { Self::clone, |text| Some(text.to_owned()) }
    Platform { Self::to_string, identify::parse_platform }
    Kind { |kind| kind.as_str().to_owned(), Self::from_text }
    // A path in here can also be a URI, unlike anywhere else.
    Runner { |runner| runner.as_str().to_owned(), |text| {
        Self::from_text(text).or_else(|| Uri::is_uri(text).then(|| Self::Path(text.to_owned())))
    } }
    How { |how| how.as_str().to_owned(), Self::from_text }
}

/// What a key is to be set to, or `None` to go back to the default.
pub struct Setting {
    pub key: &'static str,
    pub value: Option<String>,
}

impl<T> ConfigKey<T>
where
    T: Value,
{
    pub fn set(self, value: Option<&T>) -> Setting {
        Setting {
            key: self.text,
            value: value.map(|value| value.encode().to_string()),
        }
    }
}

impl ConfigKey<Vec<String>> {
    /// Something which there is nothing in by default.
    pub fn list(self, value: &Vec<String>) -> Setting {
        self.set((!value.is_empty()).then_some(value))
    }
}

impl ConfigKey<bool> {
    /// Something which is not the case by default.
    pub fn flag(self, value: bool) -> Setting {
        self.set(value.then_some(&true))
    }
}

/// Everything that is stored about something.
pub struct Config {
    /// What it belongs to.
    owner: String,
    values: Map<String, Json>,
}

impl Config {
    /// Parse a JSON object of everything there is about `owner`.
    pub fn parse(owner: &str, text: &str) -> Result<Self> {
        let values = serde_json::from_str(text).with_context(|| Message::ReadingConfig {
            owner: owner.to_owned(),
        })?;

        Ok(Self {
            owner: owner.to_owned(),
            values,
        })
    }

    /// Something that can't be read is an error, since using the default instead
    /// could change what is installed.
    pub fn get<T>(&self, key: ConfigKey<T>) -> Result<Option<T>>
    where
        T: Value,
    {
        let Some(json) = self.values.get(key.text) else {
            return Ok(None);
        };

        let value = T::decode(json).with_context(|| Message::UnknownConfig {
            owner: self.owner.clone(),
            key: key.text,
            json: json.to_string(),
        })?;

        Ok(Some(value))
    }

    /// Something which is not the case by default.
    pub fn is(&self, key: ConfigKey<bool>) -> Result<bool> {
        Ok(self.get(key)?.unwrap_or_default())
    }
}
