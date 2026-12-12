//! Describing what is installed.

use std::fmt::Write;

use anyhow::Result;

use crate::app::App;
use crate::db::{Package, Placed};
use crate::entry::{Entrypoints, Origin};
use crate::kept::Group;
use crate::report::how;
use crate::strategy::{Area, LinkKind};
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

        let policy = app.db.policy(name).await?;
        let entrypoints = app.db.entrypoints(name).await?;
        let mut versions = Vec::new();

        // What is in the menu goes by the version in use, even if it is not one
        // of those which are being described.
        let mut in_menu = false;
        let mut uses_wine = false;
        let mut scripts_use_wine = false;

        for package in app.db.versions(name).await? {
            let exposed = app.db.exposed(package.id).await?;

            in_menu |= exposed
                .iter()
                .any(|l| matches!(l.link.kind, LinkKind::Desktop | LinkKind::Launcher));

            let mut kinds = exposed.iter().map(|l| l.link.kind).collect::<Vec<_>>();

            if !policy.stow {
                let planned = app.db.links(package.id).await?;
                kinds.extend(planned.iter().map(|link| link.kind));
            }

            uses_wine |= kinds.contains(&LinkKind::Wine);
            scripts_use_wine |= kinds.contains(&LinkKind::WineWrapper);

            if packages.iter().any(|p| p.id == package.id) {
                versions.push((package, exposed));
            }
        }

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

        if policy.stow {
            let only = "yes, so only explicit entrypoints are exposed";
            field(&mut out, "  ", "stowed", only)?;
        }

        if !entrypoints.removed.is_empty() {
            let removed = entrypoints.removed.iter().map(String::as_str);
            let removed = removed.collect::<Vec<_>>().join(", ");
            field(&mut out, "  ", "removed", &removed)?;
        }

        let rules = app.db.rules(name).await?;

        if rules.keeps() {
            let recipe = rules
                .recipe
                .iter()
                .filter(|rule| !rules.keep.contains(rule))
                .map(String::as_str)
                .collect::<Vec<_>>();

            let recipe =
                (!recipe.is_empty()).then(|| format!("{} (by the recipe)", recipe.join(", ")));

            let user = (!rules.keep.is_empty()).then(|| rules.keep.join(", "));
            let keeps = user.into_iter().chain(recipe).collect::<Vec<_>>();
            field(&mut out, "  ", "keeps", &keeps.join("; "))?;
        }

        if !rules.ignore.is_empty() {
            field(&mut out, "  ", "ignores", &rules.ignore.join(", "))?;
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

        for (package, exposed) in &versions {
            version(&mut out, app, package, exposed, &entrypoints)?;

            let [kept, ignored, undecided] = app.grouped(package).await?;

            for (what, groups) in [
                ("kept", kept),
                ("ignored", ignored),
                ("undecided", undecided),
            ] {
                if !groups.is_empty() {
                    let groups = groups.iter().map(Group::describe).collect::<Vec<_>>();
                    field(&mut out, "    ", what, &groups.join(", "))?;
                }
            }
        }
    }

    Ok(out)
}

fn version(
    out: &mut String,
    app: &App,
    package: &Package,
    exposed: &[Placed],
    entrypoints: &Entrypoints,
) -> Result<()> {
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

    if exposed.is_empty() {
        put("exposes", "nothing")?;
        return Ok(());
    }

    writeln!(out, "    exposes")?;

    for Placed { link, path, .. } in exposed {
        let origin = match entrypoints.origin(link.dest.as_str()) {
            origin if link.area != Area::Bin || origin == Origin::Automatic => String::new(),
            origin => format!(" ({})", origin.as_str()),
        };

        writeln!(
            out,
            "      {} {} {}{origin}",
            sanitize(path),
            how(link.kind),
            sanitize(link.source.as_str())
        )?;

        // This is not a part of any version, but of what is run by it.
        if link.area == Area::Bin
            && let Some((_, choices)) = entrypoints.get(link.dest.as_str(), &[])
            && let Some(icon) = &choices.icon
        {
            writeln!(
                out,
                "      {} {} {}",
                sanitize(&app.dirs.icon(&package.name, icon).to_string_lossy()),
                how(LinkKind::Icon),
                sanitize(link.source.as_str())
            )?;
        }
    }

    Ok(())
}

fn field(out: &mut String, indent: &str, what: &str, value: &str) -> std::fmt::Result {
    writeln!(out, "{indent}{what:<10}{}", sanitize(value))
}
