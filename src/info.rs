//! Describing what is installed.

use std::fmt::Write;

use anyhow::Result;

use crate::app::App;
use crate::db::{Package, Placed};
use crate::report::how;
use crate::strategy::LinkKind;
use crate::ui::sanitize;

/// Describe the given versions of what is installed, grouped by their name.
/// Text which did not come from stuva is made safe to print.
pub async fn describe(app: &App, packages: &[Package]) -> Result<String> {
    let mut names = Vec::<&str>::new();

    for package in packages {
        if !names.contains(&package.name.as_str()) {
            names.push(&package.name);
        }
    }

    let mut out = String::new();

    for name in names {
        if !out.is_empty() {
            out.push('\n');
        }

        let mut versions = Vec::new();

        // What is in the menu goes by the version in use, even if it is not one
        // of those which are being described.
        let mut in_menu = false;
        let mut uses_wine = false;
        let mut scripts_use_wine = false;

        for package in app.db.versions(name).await? {
            let links = app.db.links(package.id).await?;

            in_menu |= links.iter().any(|placed| {
                placed.path.is_some()
                    && matches!(placed.link.kind, LinkKind::Desktop | LinkKind::Launcher)
            });

            uses_wine |= links.iter().any(|l| l.link.kind == LinkKind::Wine);
            scripts_use_wine |= links.iter().any(|l| l.link.kind == LinkKind::WineWrapper);

            if packages.iter().any(|p| p.id == package.id) {
                versions.push((package, links));
            }
        }

        let policy = app.db.policy(name).await?;

        let platform = match policy.platform {
            Some(platform) => format!("{platform}, as chosen"),
            None => format!("{}, that of this computer", app.host),
        };

        let menu = match (in_menu, policy.desktop) {
            (true, _) => "yes",
            (false, Some(false)) => "no, as chosen",
            (false, _) => "no",
        };

        writeln!(out, "{}", sanitize(name))?;
        field(&mut out, "  ", "platform", &platform)?;
        field(&mut out, "  ", "menu", menu)?;

        if let Some(recipe) = &policy.recipe {
            field(
                &mut out,
                "  ",
                "recipe",
                &format!("{}, as chosen", recipe.as_str()),
            )?;
        }

        let (prefix, [wine, proton, scripts]) = app.prefix(name).await?;

        // These stay for as long as anything is installed, even if it has
        // something for this platform by now.
        let uses_wine = uses_wine || wine || proton;
        let scripts_use_wine = scripts_use_wine || scripts;

        if uses_wine || scripts_use_wine {
            writeln!(out, "  prefixes")?;

            for (what, path, there, shown) in [
                ("wine", &prefix.wine, wine, uses_wine),
                ("proton", &prefix.proton, proton, uses_wine),
                ("scripts", &prefix.scripts, scripts, scripts_use_wine),
            ] {
                if !shown {
                    continue;
                }

                let state = if there { "" } else { " (not used yet)" };
                field(
                    &mut out,
                    "    ",
                    what,
                    &format!("{}{state}", path.display()),
                )?;
            }
        }

        for (package, links) in &versions {
            version(&mut out, app, package, links)?;
        }
    }

    Ok(out)
}

fn version(out: &mut String, app: &App, package: &Package, links: &[Placed]) -> Result<()> {
    let state = if package.active { " (in use)" } else { "" };
    writeln!(out, "\n  {}{state}", sanitize(&package.version))?;

    let mut put = |what, value: &str| field(out, "    ", what, value);

    match &package.repo {
        Some(repo) => {
            put("from", &format!("github.com/{repo}"))?;

            if let Some(tag) = &package.tag {
                put("tag", tag)?;
            }

            if let Some(asset) = &package.asset {
                put("file", asset)?;
            }
        }
        None => put("from", &package.url)?,
    }

    let dir = app.dirs.package(&package.name, &package.version);
    put("location", &dir.to_string_lossy())?;

    // Other versions are not exposed until they are switched to.
    if !package.active {
        put("exposes", "nothing while it is not in use")?;
        return Ok(());
    }

    writeln!(out, "    exposes")?;

    for placed in links {
        // Some of what was planned can turn out to not be there to expose.
        let Some(path) = &placed.path else {
            continue;
        };

        writeln!(
            out,
            "      {} {} {}",
            sanitize(path),
            how(placed.link.kind),
            sanitize(placed.link.source.as_str())
        )?;
    }

    Ok(())
}

fn field(out: &mut String, indent: &str, what: &str, value: &str) -> std::fmt::Result {
    writeln!(out, "{indent}{what:<10}{}", sanitize(value))
}
