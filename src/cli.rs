//! The command line.

use std::sync::Arc;

use anyhow::{Result, bail};
use clap::{ArgAction, Args, Parser, Subcommand};

use crate::app::{self, App, Options};
use crate::config::Config;
use crate::db::Package;
use crate::dirs::{Dirs, Env};
use crate::source::Source;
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
    /// Each source is the URL or path of a .tar.gz or .zip archive, or a GitHub
    /// repository: <owner>/<repo>[@<tag>].
    #[command(visible_alias = "add")]
    Install {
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
        source: String,
        #[command(flatten)]
        identity: IdentityArgs,
    },
    /// List what is installed.
    #[command(visible_alias = "ls")]
    List,
    /// Switch to another version which is installed.
    Use {
        /// The version to use, as <name>@<version>.
        package: String,
        /// Replace files which are in the way.
        #[arg(short, long)]
        force: bool,
    },
    /// Remove what is installed.
    #[command(visible_alias = "rm")]
    Remove {
        /// What to remove, as <name>@<version> or <name> for all versions.
        #[arg(required = true, value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Remove it even if it has changed since it was installed.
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
    /// The previous version is kept, so that it is possible to switch back to
    /// it.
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
            force,
            ..Options::default()
        })
    }
}

/// Run a command. What it returns is whether everything went well, with
/// anything that did not having been written.
pub async fn run(opts: Opts, ui: &Ui) -> Result<bool> {
    let env = Env::current();
    let config = Config::load(&env.config_file()?)?;
    let dirs = Dirs::new(&env, &config)?;

    if let Command::SelfUpdate { force } = opts.command {
        let ui = ui.clone();
        tokio::task::spawn_blocking(move || crate::self_update::run(&ui, &dirs, force)).await??;
        return Ok(true);
    }

    let app = Arc::new(App::new(config, dirs, ui.clone()).await?);

    match opts.command {
        Command::Install {
            sources,
            identity,
            force,
        } => {
            let options = identity.options(force)?;

            if options.name.is_some() && sources.len() > 1 {
                bail!("--as can only be used with a single source");
            }

            let sources = sources
                .into_iter()
                .map(|text| {
                    let source = Source::parse(&text)?;
                    Ok((text, source))
                })
                .collect::<Result<Vec<_>>>()?;

            let _lock = app.lock().await?;
            let results = app.install(sources, options).await?;
            let any = results.iter().any(Result::is_ok);
            let ok = finish(ui, results);

            if any {
                warn_path(&app);
            }

            Ok(ok)
        }
        Command::Inspect { source, identity } => {
            let options = identity.options(false)?;
            let parsed = Source::parse(&source)?;
            let _lock = app.lock().await?;
            let text = app.inspect(&source, parsed, &options).await?;
            ui.close();
            print(&text);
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

            print(&table(rows.collect()));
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
            let mut results = Vec::new();

            for package in select(&app, &packages).await? {
                results.push(app.remove(&package, force).await);

                let left = app.db.versions(&package.name).await?;

                if package.active
                    && let Some(other) = left.last()
                    && !left.iter().any(|p| p.active)
                    && !packages.contains(&package.name)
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

            print(&out);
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

            print(&table(rows.collect()));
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

                print(&table(rows.collect()));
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
        write_error(&error);
        ok = false;
    }

    ok
}

/// Write an error, which can be several lines long.
pub fn write_error(error: &anyhow::Error) {
    let text = format!("{error:#}");
    eprintln!("error: {}", sanitize_lines(&text));
}

fn sanitize_lines(text: &str) -> String {
    text.lines().map(sanitize).collect::<Vec<_>>().join("\n")
}

/// Write to standard output, where there might not be anyone left to read it.
fn print(text: &str) {
    use std::io::Write;
    _ = std::io::stdout().lock().write_all(text.as_bytes());
}

/// Tell if what is installed can't be run by its name.
fn warn_path(app: &App) {
    if !app.dirs.bin_in_path() {
        tracing::warn!(
            "{} is not in your PATH, so what is installed can't be run by its name",
            app.dirs.bin.display()
        );
    }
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
