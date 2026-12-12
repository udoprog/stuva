//! Describing what is installed.

use std::fmt::Write;
use std::path::PathBuf;

use anyhow::Result;

use crate::app::App;
use crate::current::How;
use crate::db::{Install, Placed};
use crate::entry::{Entrypoints, Origin};
use crate::kept::Group;
use crate::report::how;
use crate::strategy::{Area, LinkKind};
use crate::ui::sanitize;

/// Describe the given installs, grouped by the package they are of. Text which
/// did not come from stuva is made safe to print.
pub async fn describe(app: &App, installs: &[Install]) -> Result<String> {
    let mut names = Vec::<&str>::new();

    for install in installs {
        if !names.contains(&install.name.as_str()) {
            names.push(&install.name);
        }
    }

    let mut out = String::new();

    for name in names {
        if !out.is_empty() {
            out.push('\n');
        }

        let policy = app.db.policy(name).await?;
        let entrypoints = app.db.entrypoints(name).await?;
        let mut described = Vec::new();

        // What is in the menu goes by the install in use, even if it is not one
        // of those which are being described.
        let mut in_menu = false;
        let mut uses_wine = false;
        let mut scripts_use_wine = false;

        for install in app.db.installs_of(name).await? {
            let exposed = app.db.exposed(install.id).await?;

            in_menu |= exposed
                .iter()
                .any(|l| matches!(l.link.kind, LinkKind::Desktop | LinkKind::Launcher));

            let mut kinds = exposed.iter().map(|l| l.link.kind).collect::<Vec<_>>();

            if !policy.stow {
                let planned = app.db.links(install.id).await?;
                kinds.extend(planned.iter().map(|link| link.kind));
            }

            uses_wine |= kinds.contains(&LinkKind::Wine);
            scripts_use_wine |= kinds.contains(&LinkKind::WineWrapper);

            if installs.iter().any(|i| i.id == install.id) {
                described.push((install, exposed));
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

        for (install, exposed) in &described {
            let current = app.current(install).await?;
            version(&mut out, app, install, exposed, &entrypoints, current)?;

            let [kept, ignored, undecided] = app.grouped(install).await?;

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
    install: &Install,
    exposed: &[Placed],
    entrypoints: &Entrypoints,
    current: Option<(PathBuf, How, bool)>,
) -> Result<()> {
    let state = if install.active { " (in use)" } else { "" };
    writeln!(out, "\n  {}{state}", sanitize(&install.version))?;

    let mut put = |what, value: &str| field(out, "    ", what, value);

    match &install.repo {
        Some(repo) => {
            put("from", &format!("github.com/{repo}"))?;

            if let Some(tag) = &install.tag {
                put("tag", tag)?;
            }

            if let Some(asset) = &install.asset {
                put("file", asset)?;
            }
        }
        None => put("from", &install.url)?,
    }

    let dir = app.dirs.install(&install.name, &install.version);
    put("location", &dir.to_string_lossy())?;

    if let Some((path, how, in_place)) = current {
        let state = if in_place { "" } else { ", which is not there" };
        put(
            "current",
            &format!("{} ({}{state})", path.display(), how.as_str()),
        )?;
    }

    // Other installs are not exposed until they are switched to.
    if !install.active {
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

        // This is not a part of any install, but of what is run by it.
        if link.area == Area::Bin
            && let Some((_, choices)) = entrypoints.get(link.dest.as_str(), &[])
            && let Some(icon) = &choices.icon
        {
            writeln!(
                out,
                "      {} {} {}",
                sanitize(&app.dirs.icon(&install.name, icon).to_string_lossy()),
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
