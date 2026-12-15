//! What stuva uses of the system that it runs on.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use terrarium::{Filesystem, RealFs};

use crate::db::Db;

/// The system to run on.
///
/// This is what to replace to run stuva without it touching anything, apart
/// from updating itself which always deals with the actual system.
pub struct System {
    pub fs: Arc<dyn Filesystem>,
    pub env: Env,
    /// The database to use instead of the one in the data directory. SQLite
    /// does not go through `fs`, so this has to be set along with it.
    pub db: Option<Db>,
    /// Whether to use any proxy which the system is set up to use.
    pub proxy: bool,
    /// What runs other programs.
    pub runner: Arc<dyn Runner>,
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

impl System {
    /// The actual system.
    pub fn current() -> Self {
        Self {
            fs: Arc::new(RealFs),
            env: Env::current(),
            db: None,
            proxy: true,
            runner: Arc::new(RealRunner),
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
