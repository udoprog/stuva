//! What stuva uses of the system that it runs on.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::Arc;
use std::{env, fs, io};

use because::Context as _;
use terrarium::Filesystem;
#[allow(
    clippy::disallowed_types,
    reason = "this is where the one that everything else is handed is made"
)]
use terrarium::Real;

use crate::db::Db;
use crate::error::{Error, Message, Result};
use crate::hex;

/// The system to run on.
///
/// This is what to replace to run stuva without it touching anything, apart
/// from updating itself which always deals with the actual system.
pub struct System {
    pub fs: Arc<Filesystem>,
    pub env: Env,
    /// The database to use instead of the one in the data directory. SQLite
    /// does not go through `fs`, so this has to be set along with it.
    pub db: Option<Db>,
    /// Whether to use any proxy which the system is set up to use.
    pub proxy: bool,
    /// What runs other programs.
    pub runner: Arc<dyn Runner>,
    /// What the user changes text with.
    pub editor: Arc<dyn Editor>,
    /// What is piped in.
    pub stdin: Arc<dyn Stdin>,
}

/// Runs other programs, which have the terminal to themselves.
pub trait Runner: Send + Sync + 'static {
    /// Run a program and wait for it. Returns whether it succeeded.
    fn run(&self, program: &Path, args: &[OsString]) -> io::Result<bool>;
}

/// Runs programs for real.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealRunner;

impl Runner for RealRunner {
    fn run(&self, program: &Path, args: &[OsString]) -> io::Result<bool> {
        Ok(Command::new(program).args(args).status()?.success())
    }
}

/// Reads what is piped in.
pub trait Stdin: Send + Sync + 'static {
    /// Read a line, without what it ends with. `None` if there is nothing more.
    fn read_line(&self) -> io::Result<Option<String>>;
}

/// Reads the standard input of the process.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealStdin;

impl Stdin for RealStdin {
    fn read_line(&self) -> io::Result<Option<String>> {
        let mut line = String::new();
        let read = io::stdin().lock().read_line(&mut line)?;
        Ok((read > 0).then(|| line.trim_end_matches(['\n', '\r']).to_owned()))
    }
}

/// Has the user change text in their editor, which has the terminal to itself.
pub trait Editor: Send + Sync + 'static {
    /// Have the user edit `text` in something called `file`, and wait for them.
    fn edit(&self, env: &Env, file: &str, text: &str) -> Result<Edited, Error>;

    /// Remove a directory that [`Editor::edit`] left text in.
    fn discard(&self, dir: &Path);
}

/// How editing went.
#[derive(Debug)]
pub enum Edited {
    /// What the text was changed to, which stays in `dir` until it is
    /// discarded.
    Saved { text: String, dir: PathBuf },
    /// The editor did not succeed, and nothing is left behind.
    Failed { editor: PathBuf, status: ExitStatus },
}

/// Runs the editor that the user has set up, on a temporary file.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealEditor;

impl RealEditor {
    fn chosen(env: &Env) -> &OsStr {
        ["VISUAL", "EDITOR"]
            .into_iter()
            .find_map(|name| env.var(name))
            .unwrap_or("vi".as_ref())
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "editors only know about the actual filesystem"
)]
impl Editor for RealEditor {
    fn edit(&self, env: &Env, file: &str, text: &str) -> Result<Edited, Error> {
        let editor = Self::chosen(env);

        let mut unique = [0; 8];
        getrandom::fill(&mut unique).context(Message::NamingTemporary)?;

        let dir = env::temp_dir().join(format!("stuva-{}", hex::encode(&unique)));
        let path = dir.join(file);

        let edited = fs::create_dir(&dir)
            .and_then(|()| fs::write(&path, text))
            .with_context(|| Message::Writing {
                path: path.to_owned(),
            })
            .and_then(|()| {
                // It can have arguments, like `code --wait`.
                let status = Command::new("/bin/sh")
                    .args(["-c", r#"eval "$STUVA_EDITOR \"\$1\"""#, "stuva"])
                    .arg(&path)
                    .env("STUVA_EDITOR", editor)
                    .status()
                    .with_context(|| Message::Running {
                        program: editor.into(),
                    })?;

                if !status.success() {
                    return Ok(Err(status));
                }

                let text = fs::read_to_string(&path).with_context(|| Message::Reading {
                    path: path.to_owned(),
                })?;

                Ok(Ok(text))
            });

        match edited {
            Ok(Ok(text)) => Ok(Edited::Saved { text, dir }),
            Ok(Err(status)) => {
                self.discard(&dir);
                Ok(Edited::Failed {
                    editor: editor.into(),
                    status,
                })
            }
            Err(e) => {
                self.discard(&dir);
                Err(e)
            }
        }
    }

    fn discard(&self, dir: &Path) {
        if let Err(e) = fs::remove_dir_all(dir) {
            tracing::debug!("could not remove {}: {e}", dir.display());
        }
    }
}

impl System {
    /// The actual system.
    #[allow(
        clippy::disallowed_types,
        reason = "this is where the one that everything else is handed is made"
    )]
    pub fn current() -> Self {
        Self {
            fs: Arc::new(Real::new().into()),
            env: Env::current(),
            db: None,
            proxy: true,
            runner: Arc::new(RealRunner),
            editor: Arc::new(RealEditor),
            stdin: Arc::new(RealStdin),
        }
    }
}

/// The environment of a process.
#[derive(Debug, Default, Clone)]
pub struct Env {
    vars: BTreeMap<OsString, OsString>,
    /// The home directory of the user.
    pub home: Option<PathBuf>,
    /// The directory which relative paths are relative to.
    pub current_dir: Option<PathBuf>,
}

impl Env {
    /// The environment of this process.
    #[allow(
        clippy::disallowed_methods,
        reason = "this is where the current directory that everything else goes by is from"
    )]
    pub fn current() -> Self {
        Self {
            vars: std::env::vars_os().collect(),
            home: std::env::home_dir(),
            current_dir: std::env::current_dir().ok(),
        }
    }

    /// Set a variable.
    pub fn set(&mut self, name: impl Into<OsString>, value: impl Into<OsString>) {
        self.vars.insert(name.into(), value.into());
    }

    /// Get a variable, treating those which are empty as if they are not set.
    pub(crate) fn var(&self, name: &str) -> Option<&OsStr> {
        let value = self.vars.get(OsStr::new(name))?;
        (!value.is_empty()).then_some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::{Env, RealEditor};

    #[test]
    fn chooses_an_editor() {
        let mut env = Env::default();
        assert_eq!(RealEditor::chosen(&env), "vi");

        env.set("EDITOR", "nano");
        assert_eq!(RealEditor::chosen(&env), "nano");

        env.set("VISUAL", "");
        assert_eq!(RealEditor::chosen(&env), "nano");

        env.set("VISUAL", "code --wait");
        assert_eq!(RealEditor::chosen(&env), "code --wait");
    }
}
