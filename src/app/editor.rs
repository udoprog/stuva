//! Having the user change text in their editor.

use std::path::PathBuf;
use std::process::Command;
use std::{env, fs};

use anyhow::{Context as _, Result, bail};

use crate::hex;
use crate::system::Env;

/// Have the user edit text in something called `file`. Returns what it was changed
/// to, and the directory that it still is in.
///
/// Editors only know about the actual filesystem, so this does not go through
/// any other.
pub(super) fn edit(env: &Env, file: &str, text: &str) -> Result<(String, PathBuf)> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .find_map(|name| env.var(name))
        .unwrap_or("vi".as_ref());

    let mut unique = [0; 8];
    getrandom::fill(&mut unique).context("picking the name of a temporary directory")?;

    let dir = env::temp_dir().join(format!("stuva-{}", hex::encode(&unique)));
    let path = dir.join(file);

    let edited = fs::create_dir(&dir)
        .and_then(|()| fs::write(&path, text))
        .with_context(|| format!("writing {}", path.display()))
        .and_then(|()| {
            // It can have arguments, like `code --wait`.
            let status = Command::new("/bin/sh")
                .args(["-c", r#"eval "$STUVA_EDITOR \"\$1\"""#, "stuva"])
                .arg(&path)
                .env("STUVA_EDITOR", editor)
                .status()
                .with_context(|| format!("running {}", editor.display()))?;

            if !status.success() {
                bail!(
                    "{} did not succeed ({status}), so nothing was changed",
                    editor.display()
                );
            }

            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))
        });

    match edited {
        Ok(text) => Ok((text, dir)),
        Err(e) => {
            discard(Some(dir));
            Err(e)
        }
    }
}

pub(super) fn discard(dir: Option<PathBuf>) {
    if let Some(dir) = dir
        && let Err(e) = fs::remove_dir_all(&dir)
    {
        tracing::debug!("could not remove {}: {e}", dir.display());
    }
}
