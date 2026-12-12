//! The command line.

use std::sync::Arc;

use anyhow::{Result, bail};
use clap::{ArgAction, Args, Parser, Subcommand};

use crate::app::{self, App, Options};
use crate::blocking::run_blocking;
use crate::config::Config;
use crate::db::Package;
use crate::dirs::Dirs;
use crate::identify;
use crate::info;
use crate::platform::Platform;
use crate::recipe::Choice;
use crate::source::Source;
use crate::system::System;
use crate::ui::{self, Ui, sanitize};

/// Install prebuilt release archives into your home directory, and keep track
/// of them.
#[derive(Parser)]
#[command(version = crate::VERSION, about, max_term_width = 80)]
pub struct Opts {
    /// Show more of what is going on. Can be repeated.
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub verbose: u8,

    /// Write one line at a time, even if there is a terminal to show progress
    /// in.
    #[arg(long, global = true)]
    pub plain: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Install archives, or the latest releases of projects.
    ///
    /// Each source is the URL or path of a .tar.gz, .zip, .tar.xz or .tar.zst
    /// archive, or a GitHub repository: <owner>/<repo>[@<tag>].
    #[command(visible_alias = "add")]
    Install {
        /// What to install.
        #[arg(required = true, value_name = "SOURCE")]
        sources: Vec<String>,
        #[command(flatten)]
        identity: IdentityArgs,
        /// Replace the same version if it is already installed, and files
        /// which are in the way.
        #[arg(short, long)]
        force: bool,
    },
    /// Show what is in an archive, and how it would be installed.
    Inspect {
        /// What to look at, which is anything that can be installed.
        source: String,
        #[command(flatten)]
        identity: IdentityArgs,
    },
    /// List what is installed.
    #[command(visible_alias = "ls")]
    List,
    /// Show everything about what is installed.
    Info {
        /// What to show, as <name> for all versions or <name>@<version>.
        #[arg(required = true, value_name = "PACKAGE")]
        packages: Vec<String>,
    },
    /// Switch to another version which is installed.
    Use {
        /// The version to use, as <name>@<version>.
        package: String,
        /// Replace files which are in the way.
        #[arg(short, long)]
        force: bool,
    },
    /// Remove what is installed.
    ///
    /// Programs for Windows have a Wine prefix, which is removed along with the
    /// last version. That includes anything which was saved in it.
    #[command(visible_alias = "rm")]
    Remove {
        /// What to remove, as <name>@<version> or <name> for all versions.
        #[arg(required = true, value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Remove it even if it has changed since it was installed.
        #[arg(short, long)]
        force: bool,
    },
    /// Remove old versions of what is installed.
    ///
    /// This keeps the version in use and those that were used most recently,
    /// up to `keep_versions` in the configuration, which is 2 by default. It
    /// also removes the archives in the cache that are no longer needed.
    Prune {
        /// The names of what to remove old versions of, which is everything by
        /// default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Remove versions even if they have changed since they were
        /// installed.
        #[arg(short, long)]
        force: bool,
    },
    /// Check if anything has changed since it was installed.
    Verify {
        /// What to check, which is everything by default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
    },
    /// List what there are newer releases of.
    Outdated {
        /// What to look for, which is everything by default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Include pre-releases.
        #[arg(long)]
        pre: bool,
    },
    /// Install newer releases of what is installed.
    ///
    /// The version that was used before is kept, so that it is possible to
    /// switch back to it, while older ones are removed. How many to keep is
    /// `keep_versions` in the configuration.
    #[command(visible_alias = "upgrade")]
    Update {
        /// What to update, which is everything by default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Include pre-releases.
        #[arg(long)]
        pre: bool,
    },
    /// Manage the cache of downloaded archives.
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
    /// Update stuva itself to the latest release.
    SelfUpdate {
        /// Install the latest release even if it is not newer.
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum CacheCommand {
    /// List the archives in the cache.
    #[command(visible_alias = "ls")]
    List,
    /// Remove all archives from the cache.
    Clear,
}

#[derive(Args)]
struct IdentityArgs {
    /// What to install it as, instead of what is determined from the archive.
    #[arg(long = "as", value_name = "NAME[@VERSION]")]
    name: Option<String>,
    /// Part of the name of the file to download, for releases where there are
    /// several to choose from.
    #[arg(long, value_name = "TEXT")]
    asset: Option<String>,
    /// Install what is for another platform than this one, such as `windows`
    /// or `aarch64-linux`.
    ///
    /// Programs for Windows are run through Wine or Proton. This is remembered
    /// for when the same thing is updated or installed again.
    #[arg(long, value_name = "PLATFORM", value_parser = platform)]
    platform: Option<Platform>,
    /// Add the graphical programs for Windows in it to the menu of
    /// applications, which is remembered as well.
    #[arg(long, conflicts_with = "no_desktop")]
    desktop: bool,
    /// Do not add anything to the menu of applications, nor ask about it.
    #[arg(long)]
    no_desktop: bool,
    /// The recipe to install it by, if several of them match or the wrong one
    /// does, or `none` to not use any. This is remembered as well.
    #[arg(long, value_name = "NAME")]
    recipe: Option<Choice>,
}

fn platform(text: &str) -> Result<Platform, &'static str> {
    identify::parse_platform(text)
        .ok_or("expected an operating system, an architecture or both, like x86_64-windows")
}

impl IdentityArgs {
    fn options(&self, force: bool) -> Result<Options> {
        let (name, version) = match &self.name {
            Some(spec) => {
                let (name, version) = app::parse_spec(spec)?;
                (Some(name), version)
            }
            None => (None, None),
        };

        Ok(Options {
            name,
            version,
            asset: self.asset.clone(),
            platform: self.platform,
            desktop: (self.desktop || self.no_desktop).then_some(self.desktop),
            recipe: self.recipe.clone(),
            force,
            ..Options::default()
        })
    }
}

/// Run a command. What it returns is whether everything went well, with
/// anything that did not having been written.
pub async fn run(opts: Opts, system: &System, ui: &Ui) -> Result<bool> {
    let (fs, env) = (&*system.fs, &system.env);
    let config = Config::load(fs, &env.config_file()?)?;
    let dirs = Dirs::new(env, &config)?;

    if let Command::SelfUpdate { force } = opts.command {
        let ui = ui.clone();
        run_blocking(move || crate::self_update::run(&ui, &dirs, force)).await?;
        return Ok(true);
    }

    let app = Arc::new(App::new(config, dirs, ui.clone(), system).await?);

    match opts.command {
        Command::Install {
            sources,
            identity,
            force,
        } => {
            let options = Options {
                ask: true,
                ..identity.options(force)?
            };

            if options.name.is_some() && sources.len() > 1 {
                bail!("--as can only be used with a single source");
            }

            let sources = sources
                .into_iter()
                .map(|text| {
                    let source = Source::parse(&text, fs, env)?;
                    Ok((text, source))
                })
                .collect::<Result<Vec<_>>>()?;

            let _lock = app.lock().await?;
            let results = app.install(sources, options).await?;
            let any = results.iter().any(Result::is_ok);
            let ok = finish(ui, results);

            if any && !app.dirs.bin_in_path(env, fs) {
                tracing::warn!(
                    "{} is not in your PATH, so what is installed can't be run by its name",
                    app.dirs.bin.display()
                );
            }

            Ok(ok)
        }
        Command::Inspect { source, identity } => {
            let options = identity.options(false)?;
            let parsed = Source::parse(&source, fs, env)?;
            let _lock = app.lock().await?;
            let text = app.inspect(&source, parsed, &options).await?;
            ui.close();
            ui.print(&text);
            Ok(true)
        }
        Command::List => {
            let packages = app.db.packages().await?;
            ui.close();

            let rows = packages.iter().map(|p| {
                let source = match &p.repo {
                    Some(repo) => format!("github.com/{repo}"),
                    None => p.url.clone(),
                };

                let active = if p.active { "*" } else { "" };
                [active.to_owned(), p.name.clone(), p.version.clone(), source]
            });

            ui.print(&table(rows.collect()));
            Ok(true)
        }
        Command::Info { packages } => {
            let packages = select(&app, &packages).await?;
            let text = info::describe(&app, &packages).await?;
            ui.close();
            ui.print(&text);
            Ok(true)
        }
        Command::Use { package, force } => {
            let _lock = app.lock().await?;
            let package = app.activate(&package, force).await?;
            tracing::info!("using {} {}", package.name, package.version);
            Ok(true)
        }
        Command::Remove { packages, force } => {
            let _lock = app.lock().await?;
            let packages = select(&app, &packages).await?;
            let mut results = Vec::new();

            for package in &packages {
                results.push(app.remove(package, force).await.map(drop));

                let left = app.db.versions(&package.name).await?;

                if package.active
                    && !left.iter().any(|p| p.active)
                    && let Some(other) = left
                        .iter()
                        .rfind(|p| !packages.iter().any(|other| other.id == p.id))
                {
                    tracing::info!(
                        "{name} {other} is still installed, use it with `stuva use {name}@{other}`",
                        name = other.name,
                        other = other.version,
                    );
                }
            }

            Ok(finish(ui, results))
        }
        Command::Prune { packages, force } => {
            for spec in &packages {
                if let (name, Some(version)) = app::parse_spec(spec)? {
                    bail!(
                        "prune only takes names, use `stuva remove {name}@{version}` to remove a specific version"
                    );
                }
            }

            let _lock = app.lock().await?;
            let packages = select(&app, &packages).await?;
            let pruned = app.prune(packages, force).await;

            if pruned.versions > 0 || pruned.cached > 0 {
                tracing::info!("{}", pruned.freed());
            } else if pruned.errors.is_empty() {
                tracing::info!("there is nothing to remove");
            }

            Ok(finish(ui, pruned.errors.into_iter().map(Err).collect()))
        }
        Command::Verify { packages } => {
            let packages = select(&app, &packages).await?;
            let results = app.verify(packages).await?;
            ui.close();

            let mut ok = true;
            let mut out = String::new();
            let mut errors = Vec::new();

            for result in results {
                let verified = match result {
                    Ok(verified) => verified,
                    Err(e) => {
                        errors.push(Err::<(), _>(e));
                        continue;
                    }
                };

                let p = &verified.package;
                let clean = verified.changes.is_empty() && verified.links.is_empty();
                let state = if clean { "ok" } else { "changed" };
                out.push_str(&format!("{} {}: {state}\n", p.name, p.version));

                for (path, change) in &verified.changes {
                    out.push_str(&format!("  {:<9}{}\n", change.as_str(), sanitize(path)));
                }

                for path in &verified.links {
                    out.push_str(&format!("  {:<9}{}\n", "replaced", sanitize(path)));
                }

                ok &= clean;
            }

            ui.print(&out);
            Ok(finish(ui, errors) && ok)
        }
        Command::Outdated { packages, pre } => {
            let packages = select(&app, &packages).await?;
            let (updates, errors) = partition(app.outdated(packages, pre).await?);
            ui.close();

            let rows = updates.iter().map(|update| {
                [
                    update.package.name.clone(),
                    update.package.version.clone(),
                    String::from("->"),
                    update.version.clone(),
                ]
            });

            ui.print(&table(rows.collect()));
            Ok(finish(ui, errors))
        }
        Command::Update { packages, pre } => {
            let _lock = app.lock().await?;
            let packages = select(&app, &packages).await?;
            let (updates, errors) = partition(app.outdated(packages, pre).await?);

            if updates.is_empty() && errors.is_empty() {
                tracing::info!("everything is up to date");
                return Ok(true);
            }

            let mut results = app.update(updates).await?;
            results.extend(errors);
            Ok(finish(ui, results))
        }
        Command::Cache { command } => match command {
            CacheCommand::List => {
                let archives = app.db.archives().await?;
                ui.close();

                let rows = archives.iter().map(|a| {
                    [
                        ui::bytes(u64::try_from(a.size).unwrap_or_default()),
                        a.name.clone(),
                        a.url.clone(),
                    ]
                });

                ui.print(&table(rows.collect()));
                Ok(true)
            }
            CacheCommand::Clear => {
                let _lock = app.lock().await?;
                let (count, size) = app.clear_cache().await?;
                tracing::info!("removed {count} files ({})", ui::bytes(size));
                Ok(true)
            }
        },
        // Dealt with above, since it needs none of the rest.
        Command::SelfUpdate { .. } => Ok(true),
    }
}

/// Find installed packages, or all of them if there are none to look for.
async fn select(app: &App, specs: &[String]) -> Result<Vec<Package>> {
    if specs.is_empty() {
        return app.db.packages().await;
    }

    let mut out = Vec::<Package>::new();

    for spec in specs {
        for package in app.find(spec).await? {
            if !out.iter().any(|p| p.id == package.id) {
                out.push(package);
            }
        }
    }

    Ok(out)
}

fn partition<T>(results: Vec<Result<T>>) -> (Vec<T>, Vec<Result<()>>) {
    let mut ok = Vec::new();
    let mut errors = Vec::new();

    for result in results {
        match result {
            Ok(value) => ok.push(value),
            Err(e) => errors.push(Err(e)),
        }
    }

    (ok, errors)
}

/// Write any errors there are once everything else has been.
fn finish(ui: &Ui, results: Vec<Result<()>>) -> bool {
    ui.close();

    let mut ok = true;

    for error in results.into_iter().filter_map(Result::err) {
        ui.error(&error);
        ok = false;
    }

    ok
}

/// Align columns of text.
fn table<const N: usize>(rows: Vec<[String; N]>) -> String {
    let rows = rows
        .into_iter()
        .map(|row| row.map(|cell| sanitize(&cell)))
        .collect::<Vec<_>>();

    let widths = rows.iter().fold([0; N], |mut widths, row| {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }

        widths
    });

    rows.iter().fold(String::new(), |mut out, row| {
        let line = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ");

        out.push_str(line.trim_end());
        out.push('\n');
        out
    })
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::{Opts, table};

    #[test]
    fn command_line() {
        Opts::command().debug_assert();
    }

    #[test]
    fn tables() {
        let row = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
        assert_eq!(table(vec![row("a", "b"), row("ccc", "")]), "a    b\nccc\n");
        assert_eq!(table::<2>(vec![]), "");
    }
}
