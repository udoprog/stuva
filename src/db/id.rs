//! Identifiers in the database.
//!
//! These are 64 random bits, so there is nothing to tell from one, such as
//! which out of two came first. They are written as four groups of hexadecimal
//! digits, like `01ff-bd00-eca8-bff7`.

use std::fmt;

use sqll::{Error, TypedStatement};

/// An identifier that is picked at random.
pub trait Id: Copy {
    fn from_bits(bits: i64) -> Self;
}

macro_rules! ids {
    ($($(#[$meta:meta])* $name:ident;)*) => {
        $(
            $(#[$meta])*
            #[derive(Clone, Copy, PartialEq, Eq, Hash)]
            pub struct $name(i64);

            impl Id for $name {
                fn from_bits(bits: i64) -> Self {
                    Self(bits)
                }
            }

            impl ::std::fmt::Display for $name {
                fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                    $crate::db::id::write(self.0, f)
                }
            }

            impl ::std::fmt::Debug for $name {
                fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                    write!(f, concat!(stringify!($name), "({})"), self)
                }
            }

            impl ::std::str::FromStr for $name {
                type Err = $crate::db::id::InvalidId;

                fn from_str(text: &str) -> ::std::result::Result<Self, Self::Err> {
                    $crate::db::id::parse(text).map(Self)
                }
            }

            impl ::sqll::BindValue for $name {
                fn bind_value(
                    &self,
                    stmt: &mut ::sqll::Statement,
                    index: ::sqll::Index,
                ) -> ::sqll::Result<()> {
                    self.0.bind_value(stmt, index)
                }
            }

            impl ::sqll::FromColumn<'_> for $name {
                type Type = ::sqll::ty::Integer;

                fn from_column(
                    stmt: &::sqll::Statement,
                    index: ::sqll::ty::Integer,
                ) -> ::sqll::Result<Self> {
                    <i64 as ::sqll::FromColumn>::from_column(stmt, index).map(Self)
                }
            }
        )*
    };
}

ids! {
    /// Identifies an install, which is one version of a package.
    InstallId;
    /// Identifies what has been decided about an entrypoint of a package.
    EntrypointId;
    /// Identifies something that has been installed at some point.
    HistoryId;
}

/// A text which is not how an identifier is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidId;

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected an identifier, like 01ff-bd00-eca8-bff7")
    }
}

impl std::error::Error for InvalidId {}

fn write(id: i64, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let [a, b, c, d, e, g, h, i] = id.to_be_bytes();
    write!(
        f,
        "{a:02x}{b:02x}-{c:02x}{d:02x}-{e:02x}{g:02x}-{h:02x}{i:02x}"
    )
}

/// Zeros at the start of a group can be left out.
fn parse(text: &str) -> Result<i64, InvalidId> {
    let mut groups = text.split('-');
    let mut bits = 0u64;

    for _ in 0..4 {
        let group = groups.next().ok_or(InvalidId)?;

        // A number can also have a sign.
        if group.len() > 4 || !group.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InvalidId);
        }

        let group = u16::from_str_radix(group, 16).map_err(|_| InvalidId)?;
        bits = (bits << 16) | u64::from(group);
    }

    match groups.next() {
        Some(..) => Err(InvalidId),
        None => Ok(bits.cast_signed()),
    }
}

/// Pick an identifier for something that is inserted in the same transaction.
/// `taken` is what tells if there already is something with it.
pub fn unused<T>(taken: &mut TypedStatement<(T,), (bool,)>) -> Result<T, Error>
where
    T: Id + sqll::BindValue,
{
    pick(random, |id| {
        let row = taken.bind((id,))?.next().transpose()?;
        Ok(row.is_some_and(|(taken,)| taken))
    })
}

fn pick<T>(
    mut random: impl FnMut() -> Result<i64, Error>,
    mut is_taken: impl FnMut(T) -> Result<bool, Error>,
) -> Result<T, Error>
where
    T: Id,
{
    loop {
        let id = T::from_bits(random()?);

        if !is_taken(id)? {
            return Ok(id);
        }
    }
}

fn random() -> Result<i64, Error> {
    let mut bytes = [0; 8];

    getrandom::fill(&mut bytes)
        .map_err(|e| Error::custom(format_args!("picking an identifier: {e}")))?;

    Ok(i64::from_ne_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::{Id, InstallId, InvalidId, pick, random};

    #[test]
    fn text() {
        for (bits, text) in [
            (0x0bab_04ef_c95a_0838, "0bab-04ef-c95a-0838"),
            (0, "0000-0000-0000-0000"),
            (3, "0000-0000-0000-0003"),
            (-1, "ffff-ffff-ffff-ffff"),
            (i64::MIN, "8000-0000-0000-0000"),
        ] {
            let id = InstallId::from_bits(bits);
            assert_eq!(id.to_string(), text);
            assert_eq!(format!("{id:?}"), format!("InstallId({text})"));
            assert_eq!(text.parse(), Ok(id));
        }

        let id = InstallId::from_bits(0x0bab_04ef_c95a_0838);
        assert_eq!("bab-4ef-c95a-838".parse(), Ok(id));
        assert_eq!("0BAB-04EF-C95A-0838".parse(), Ok(id));

        for invalid in [
            "",
            "3",
            "0bab-04ef-c95a",
            "0bab-04ef-c95a-",
            "0bab-04ef-c95a-08380",
            "0bab-04ef-c95a-0838-0000",
            "0bab-04ef-c95a-+838",
            "0bab-04ef-c95a-083g",
            "0bab04efc95a0838",
        ] {
            assert_eq!(invalid.parse::<InstallId>(), Err(InvalidId), "{invalid}");
        }
    }

    #[test]
    fn picks_one_that_is_not_taken() {
        let mut bits = [1, 2, 3].into_iter();
        let taken = [1, 2].map(InstallId::from_bits);

        let id = pick(
            || Ok(bits.next().unwrap()),
            |id: InstallId| Ok(taken.contains(&id)),
        );

        assert_eq!(id.unwrap(), InstallId::from_bits(3));
    }

    #[test]
    fn uses_every_bit() {
        let ids = (0..200).map(|_| random().unwrap()).collect::<Vec<_>>();
        assert_eq!(ids.iter().fold(0, |all, id| all | id), -1);
        assert_eq!(ids.iter().fold(-1, |all, id| all & id), 0);
    }
}
