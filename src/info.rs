//! Describing what is installed.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::slice;

use because::Context as _;
use fanfare::Scope;

use crate::app::assets::Described;
use crate::app::capabilities::Capable;
use crate::app::{self, App, Listed};
use crate::assets::Asset;
use crate::blocking::run_blocking;
use crate::current::How;
use crate::db::{FileRow, Install, Placed, Policy};
use crate::entry::{Choices, Entrypoints, Exposure, Kind, Origin};
use crate::error::{Message, Result, fail};
use crate::expose::{any_size, argument, shown_in_menu};
use crate::hex;
use crate::hint::{self, Hints};
use crate::kept::{self, Group};
use crate::recipe::{Recipe, Recipes, State};
use crate::report::how;
use crate::strategy::{Area, Link, LinkKind};
use crate::system::Env;
use crate::tell;
use crate::ui::{Theme, sanitize};
use crate::wine::{PREFIX_VARIABLE, VARIABLE};

/// Describe the given installs, grouped by the package they are of. Text which
/// did not come from stuva is made safe to print.
pub async fn describe(app: &App, scope: &Scope, env: &Env, installs: &[Install]) -> Result<String> {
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
        let mut active = None;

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

            if install.active {
                active = Some((install.clone(), exposed.clone()));
            }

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

        if let Some(asset) = &policy.asset {
            field(&mut out, "  ", "asset", &format!("{asset}, as chosen"))?;
        }

        if let Some(release) = &policy.release {
            field(&mut out, "  ", "release", &format!("{release}, as chosen"))?;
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
        let mut allowed = Vec::new();

        if rules.keeps() {
            field(&mut out, "  ", "keeps", &rules.keep.join(", "))?;
        }

        if !rules.ignore.is_empty() {
            field(&mut out, "  ", "ignores", &rules.ignore.join(", "))?;
        }

        if !entrypoints.classified.is_empty() {
            let classes = entrypoints.classified.iter();
            let classes = classes.map(|c| format!("{} as {}", c.path, c.describe()));
            let classes = classes.collect::<Vec<_>>().join(", ");
            field(&mut out, "  ", "classes", &classes)?;
        }

        if let Some((install, _)) = &active {
            for program in app.capable(install, true).await? {
                if let Some(text) = program.describe() {
                    let text = format!("{}: {text}", program.name);
                    field(&mut out, "  ", "allowed", &text)?;
                    allowed.push(program);
                }
            }
        }

        let programs = active.iter().flat_map(|(_, exposed)| exposed);

        let programs = programs
            .filter(|placed| placed.link.area == Area::Bin)
            .map(|placed| {
                let name = placed.link.dest.as_str();
                let choices = entrypoints.get(name, &[]);
                let choices = choices.map(|(_, choices)| choices.clone());
                (name, placed.link.kind, choices.unwrap_or_default())
            })
            .filter(|(_, kind, _)| matches!(kind, LinkKind::Wine | LinkKind::WineWrapper))
            .collect::<Vec<_>>();

        run_with(&mut out, app, scope, env, name, &programs).await?;
        prefixes(&mut out, app, name, [uses_wine, scripts_use_wine], true).await?;

        let mut others = Vec::new();
        let mut undecided_in_any = Vec::new();

        for (install, exposed) in &described {
            let current = app.current(install).await?;
            version(&mut out, app, install, exposed, &entrypoints, current)?;

            if !install.active {
                others.push(install.version.as_str());
            }

            let [kept, ignored, undecided] = app.grouped(install).await?;

            for group in &undecided {
                if !undecided_in_any.contains(group) {
                    undecided_in_any.push(group.clone());
                }
            }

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

        let mut hints = Hints::default();
        let package = argument(name);

        if !undecided_in_any.is_empty() {
            let paths = if undecided_in_any.len() > hint::EACH {
                String::from(" <PATH>")
            } else {
                kept::arguments(&undecided_in_any)
            };

            hints.add(
                "go through the files that were added or changed, and decide which to keep",
                format!("stuva files edit {package}"),
            );

            for (what, verb) in [
                (
                    "keep files that were added or changed, and bring them along to other versions",
                    "keep",
                ),
                (
                    "ignore files that were added or changed, if they do not matter",
                    "ignore",
                ),
            ] {
                hints.add(what, format!("stuva files {verb} {package}{paths}"));
            }
        }

        let in_use = active.as_ref().map(|(install, exposed)| InUse {
            install,
            exposed,
            policy: &policy,
            entrypoints: &entrypoints,
        });

        if let Some(in_use) = &in_use {
            in_use.undo(app, &mut hints);
        }

        if rules.keeps() {
            hints.add(
                "stop keeping files that you chose to keep",
                format!("stuva files forget {package} <PATH>"),
            );
        }

        if !rules.ignore.is_empty() {
            hints.add(
                "stop ignoring files that you chose to ignore",
                format!("stuva files forget {package} <PATH>"),
            );
        }

        // There has to be a version in use to change it in.
        if let Some(in_use) = &in_use {
            hints.reset_classes(name, &entrypoints.classified);
            hints.reset_wine(name, &programs, "a program");

            for program in &allowed {
                hints.allowed(name, program, "a program");
            }

            in_use.programs(app, &mut hints, in_menu).await?;
            hints.wine(name, &programs, "a program");
        }

        let switch = match active {
            Some(_) => "switch to another version that is installed",
            None => NONE_IN_USE,
        };

        hints.each(switch, others, "<VERSION>", |version| {
            format!("stuva use {package}@{version}")
        });

        if let Some(in_use) = &in_use {
            // Replacing it would lose what has not been decided on.
            let is_described = described
                .iter()
                .any(|(other, _)| other.id == in_use.install.id);

            let replaceable = if is_described {
                undecided_in_any.is_empty()
            } else {
                let [.., undecided] = app.grouped(in_use.install).await?;
                undecided.is_empty()
            };

            in_use.rarely(app, &mut hints, replaceable).await?;
        }

        hints.write(&mut out, app.ui.out_theme())?;
    }

    Ok(out)
}

/// What an install is run by.
fn programs(exposed: &[Placed]) -> Vec<&str> {
    exposed
        .iter()
        .filter(|placed| placed.link.area == Area::Bin)
        .map(|placed| placed.link.dest.as_str())
        .collect()
}

/// What to use a version for when there is none in use.
const NONE_IN_USE: &str = "use a version that is installed, since none of them is in use";

/// The install of a package that is in use, which is what changes when what has
/// been decided about the package does.
struct InUse<'a> {
    install: &'a Install,
    exposed: &'a [Placed],
    policy: &'a Policy,
    entrypoints: &'a Entrypoints,
}

impl InUse<'_> {
    /// The command which installs the same thing again.
    fn again(&self, app: &App) -> String {
        hint::install(self.install, &app.host, true)
    }

    /// Add how to go back on what has been chosen about what is exposed.
    fn undo(&self, app: &App, hints: &mut Hints) {
        let package = argument(&self.install.name);
        let removed = self.entrypoints.removed.iter().map(String::as_str);

        hints.each(
            "bring back a program that you removed",
            removed,
            "<NAME>",
            |entry| format!("stuva entry edit {package} {entry} --reset"),
        );

        if self.policy.stow {
            hints.add(
                "set up what is in it, since you chose to only unpack it",
                format!("{} --no-stow", self.again(app)),
            );
        }
    }

    /// Add what to do with its programs, and how to have them in the menu.
    async fn programs(&self, app: &App, hints: &mut Hints, in_menu: bool) -> Result<()> {
        let package = argument(&self.install.name);
        let programs = programs(self.exposed);

        if programs.is_empty() {
            hints.add(
                "choose a file in it to run as a program",
                format!("stuva entry add {package} <PATH>"),
            );
        }

        hints.each(
            "see and change how a program is run",
            programs.iter().copied(),
            "<NAME>",
            |entry| format!("stuva entry info {package} {entry}"),
        );

        let option = menu_option(in_menu);

        if self.policy.desktop != Some(!in_menu) && self.is_graphical(app).await? {
            let command = format!("{} {option}", self.again(app));
            hints.add(menu_hint(in_menu, "its programs"), command);
        } else if !programs.is_empty() {
            let entry = hint::only(programs);
            let command = format!("stuva entry edit {package} {entry} {option}");
            hints.add(menu_hint(in_menu, "a program"), command);
        }

        Ok(())
    }

    /// Add what there seldom is a reason to change.
    async fn rarely(&self, app: &App, hints: &mut Hints, replaceable: bool) -> Result<()> {
        // What is for another platform is another file of the same release, or in
        // the same bundle.
        let other = hint::install(self.install, &app.host, false);
        let is_other = self.install.repo.is_some() || hint::is_bundle(self.install);
        let force = is_other && replaceable;
        let force = if force { " --force" } else { "" };

        hints.add(
            "install it for another platform",
            format!("{other} --platform <PLATFORM>{force}"),
        );

        if app.current(self.install).await?.is_some() {
            hints.add(
                "change how current, the directory that it is run from, is made",
                format!("{} --current <hardlink|copy|symlink>", self.again(app)),
            );
        }

        Ok(())
    }

    /// Whether it has graphical programs for Windows, which are in the menu or
    /// not by what is decided for the package.
    async fn is_graphical(&self, app: &App) -> Result<bool> {
        let heuristics = app.heuristics().await?;

        for Placed { link, .. } in self.exposed {
            if link.kind == LinkKind::Wine
                && !heuristics.is_installer(link.dest.as_str())
                && self.entrypoints.follows_package(link)
                && let Ok(Some(file)) = app.file(self.install, &link.source).await
                && file.graphical
            {
                return Ok(true);
            }
        }

        Ok(false)
    }
}

fn menu_option(in_menu: bool) -> &'static str {
    if in_menu { "--no-desktop" } else { "--desktop" }
}

/// What [`menu_option`] does to `it`.
fn menu_hint(in_menu: bool, it: &str) -> String {
    match in_menu {
        true => format!("take {it} out of the menu of applications"),
        false => format!("put {it} in the menu of applications"),
    }
}

/// Describe the Wine prefixes of a package, for what uses Wine and for its own
/// scripts. With `all`, this includes those which are there without anything
/// using them anymore.
async fn prefixes(
    out: &mut String,
    app: &App,
    name: &str,
    [uses_wine, scripts_use_wine]: [bool; 2],
    all: bool,
) -> Result<()> {
    let (prefix, [wine, proton, scripts]) = app.prefix(name).await?;

    // These stay for as long as anything is installed, even if it has something
    // for this platform by now.
    let uses_wine = uses_wine || (all && (wine || proton));
    let scripts_use_wine = scripts_use_wine || (all && scripts);

    if uses_wine || scripts_use_wine {
        writeln!(out, "  prefixes")?;

        for (what, path, there, shown) in [
            ("wine", &prefix.wine, wine, uses_wine),
            ("proton", &prefix.proton, proton, uses_wine),
            ("scripts", &prefix.scripts, scripts, scripts_use_wine),
        ] {
            if shown {
                let state = if there { "" } else { " (not used yet)" };
                let value = format!("{}{state}", path.display());
                field(out, "    ", what, &value)?;
            }
        }
    }

    Ok(())
}

/// Describe what programs of the install in use are run with, where those which
/// are run the same way go together.
async fn run_with(
    out: &mut String,
    app: &App,
    scope: &Scope,
    env: &Env,
    package: &str,
    programs: &[(&str, LinkKind, Choices)],
) -> Result<()> {
    let described = wine(app, scope, env, package, "      ", programs).await?;
    let mut groups = Vec::<(Vec<&str>, &str)>::new();

    for ((name, ..), (text, _)) in programs.iter().zip(&described) {
        match groups.iter_mut().find(|(_, other)| other == text) {
            Some((names, _)) => names.push(name),
            None => groups.push((vec![name], text)),
        }
    }

    if !groups.is_empty() {
        writeln!(out, "  run with")?;
    }

    for (names, text) in groups {
        writeln!(out, "    {}", sanitize(&names.join(", ")))?;
        out.push_str(text);
    }

    Ok(())
}

/// Describe the Wine or Proton and the prefix of programs, which are for the
/// same install. Also returns whether it is known which prefix it is.
async fn wine(
    app: &App,
    scope: &Scope,
    env: &Env,
    package: &str,
    indent: &str,
    programs: &[(&str, LinkKind, Choices)],
) -> Result<Vec<(String, bool)>> {
    if programs.is_empty() {
        return Ok(Vec::new());
    }

    let uses_wine = programs.iter().any(|(_, kind, _)| *kind == LinkKind::Wine);

    for (name, what) in [
        (VARIABLE, uses_wine.then_some("Wine or Proton")),
        (PREFIX_VARIABLE, Some("prefix")),
    ] {
        if let (Some(value), Some(what)) = (env.var(name), what) {
            scope.note(format_args!(
                "{name} is set to {}, which goes before the {what} that is shown",
                value.display()
            ));
        }
    }

    let chosen = programs.iter().map(|(.., choices)| choices.wine.clone());
    let used = app.used(env, chosen.collect()).await?;
    let mut described = Vec::new();

    for ((_, link, choices), used) in programs.iter().zip(used) {
        let chosen = choices.prefix.as_deref().map(Path::new);
        let prefix = app.dirs.prefix(package).chosen(chosen);
        let mut text = String::new();

        let with = match link {
            LinkKind::Wine => used.describe(),
            _ => String::from("up to the script"),
        };

        field(&mut text, indent, "wine", &with)?;
        let path = prefix.of(*link, used.kind).map(Path::to_owned);
        let known = path.is_some();

        if let Some(path) = path {
            let (fs, there) = (app.fs.clone(), path.clone());
            let there = run_blocking(move || Ok(fs.canonicalize(&there).is_ok())).await?;
            let chosen = if chosen.is_some() { ", as chosen" } else { "" };
            let state = if there { "" } else { " (not used yet)" };
            let value = format!("{}{chosen}{state}", path.display());
            field(&mut text, indent, "prefix", &value)?;
        }

        described.push((text, known));
    }

    Ok(described)
}

/// Find what is run by `name`, in the package `spec` if there is one.
async fn find_entry(app: &App, scope: &Scope, spec: Option<&str>, name: &str) -> Result<Listed> {
    let mut found = app.list_entrypoints(scope, spec).await?;
    found.retain(|listed| listed.name == name);

    if found.len() > 1 {
        fail!(Message::SeveralEntrypoints {
            name: name.to_owned(),
            packages: found.into_iter().map(|listed| listed.package).collect()
        });
    }

    if let Some(listed) = found.pop() {
        return Ok(listed);
    }

    let Some(spec) = spec else {
        let of = match app.find(name).await {
            Ok(installs) => installs.first().map(|i| i.name.clone()),
            Err(..) => None,
        };

        fail!(Message::NoEntrypoint {
            name: name.to_owned(),
            of
        });
    };

    let installs = app.package(spec).await?;
    let package = installs.first().map_or(spec, |i| i.name.as_str());

    if app.db.entrypoints(package).await?.removed.contains(name) {
        fail!(Message::EntrypointRemoved {
            name: name.to_owned(),
            package: package.to_owned()
        });
    }

    fail!(Message::NotAnEntrypoint {
        name: name.to_owned(),
        package: package.to_owned()
    });
}

/// Describe something that a package is run by, which is looked for in all of
/// them unless `spec` is one.
pub async fn describe_entry(
    app: &App,
    scope: &Scope,
    env: &Env,
    spec: Option<&str>,
    name: &str,
) -> Result<String> {
    let Listed {
        package,
        path,
        kind,
        origin,
        ..
    } = find_entry(app, scope, spec, name).await?;

    let policy = app.db.policy(&package).await?;
    let entrypoints = app.db.entrypoints(&package).await?;

    let choices = entrypoints
        .get(name, &[])
        .map(|(_, choices)| choices.clone())
        .unwrap_or_default();

    let installs = app.db.installs_of(&package).await?;
    let install = installs.iter().find(|install| install.active);

    let (exposed, exposure) = match install {
        Some(install) => {
            let exposed = app.db.exposed(install.id).await?;

            let exposure = match app.exposure(install, entrypoints.clone()).await {
                Ok(exposure) => exposure,
                // The rest of it is still of use.
                Err(e) => {
                    tell::warn(scope, format_args!("{e:#}"), &e);
                    Exposure::default()
                }
            };

            (exposed, exposure)
        }
        None => Default::default(),
    };

    let mut files = Vec::new();

    for placed in exposed {
        let link = &placed.link;

        let is_for = match (link.kind, install) {
            // What comes with the package is not named after what it runs.
            (LinkKind::Desktop, Some(install)) => match app.file(install, &link.source).await {
                Ok(Some(file)) => {
                    let command = file.runs.first();
                    command.is_some_and(|command| exposure.names.exposed(command) == name)
                }
                _ => false,
            },
            _ => link.program() == Some(name),
        };

        if is_for {
            files.push(placed);
        }
    }

    let is_exposed = files.iter().any(|placed| placed.link.area == Area::Bin);

    let menu = files
        .iter()
        .find(|placed| matches!(placed.link.kind, LinkKind::Desktop | LinkKind::Launcher));

    let [title, description, icon] = match menu {
        Some(placed) => {
            let (fs, path) = (app.fs.clone(), PathBuf::from(&placed.path));
            let text =
                run_blocking(move || fs.read(&path).with_context(|| Message::Reading { path }))
                    .await;
            text.map(|text| shown_in_menu(&String::from_utf8_lossy(&text)))
                .unwrap_or_default()
        }
        None => [None, None, None],
    };

    let chosen = |chosen: bool| if chosen { ", as chosen" } else { "" };
    let mut out = String::new();
    writeln!(out, "{}", sanitize(name))?;

    let mut put = |what, value: &str| field(&mut out, "  ", what, value);

    put(
        "package",
        &match install {
            Some(install) => format!("{package} {}", install.version),
            None => package.clone(),
        },
    )?;

    put("runs", path.as_deref().unwrap_or("not known"))?;

    if let Some(kind) = kind {
        let chosen = chosen(choices.kind.is_some());
        put("kind", &format!("{}{chosen}", kind.as_str()))?;
    }

    put("origin", origin.as_str())?;

    let missing = exposure.missing.iter().find(|missing| missing.name == name);

    if !is_exposed {
        let reason = match missing {
            _ if install.is_none() => format!(", since no version of {package} is in use"),
            Some(missing) => format!(", since {}", missing.reason),
            None if policy.stow => format!(", since {package} is only stowed"),
            None => String::new(),
        };

        put("exposed", &format!("no{reason}"))?;
    }

    let in_menu = if menu.is_some() { "yes" } else { "no" };
    let menu_chosen = chosen(choices.desktop == Some(menu.is_some()));
    put("menu", &format!("{in_menu}{menu_chosen}"))?;

    if let Some(title) = choices.title.as_ref().or(title.as_ref()) {
        let chosen = chosen(choices.title.is_some());
        put("title", &format!("{title}{chosen}"))?;
    }

    if let Some(description) = choices.description.as_ref().or(description.as_ref()) {
        let chosen = chosen(choices.description.is_some());
        put("about", &format!("{description}{chosen}"))?;
    }

    let own_icon = choices.icon.as_ref().map(Asset::to_string);

    if let Some(icon) = own_icon.as_ref().or(icon.as_ref()) {
        let chosen = chosen(own_icon.is_some());
        put("icon", &format!("{icon}{chosen}"))?;
    }

    let uses = |kind| files.iter().any(|placed| placed.link.kind == kind);
    let uses_wine = uses(LinkKind::Wine) || (files.is_empty() && kind == Some(Kind::Wine));
    let scripts_use_wine = uses(LinkKind::WineWrapper);

    let uses = match (uses_wine, scripts_use_wine) {
        (true, _) => Some(LinkKind::Wine),
        (false, true) => Some(LinkKind::WineWrapper),
        (false, false) => None,
    };

    let program = uses.map(|kind| (name, kind, choices.clone()));
    let program = program.as_slice();

    for (text, known) in wine(app, scope, env, &package, "  ", program).await? {
        out.push_str(&text);

        if !known {
            let uses = [uses_wine, scripts_use_wine];
            prefixes(&mut out, app, &package, uses, false).await?;
        }
    }

    let allowed = match install {
        Some(install) => app.capable(install, true).await?,
        None => Vec::new(),
    };

    let allowed = allowed.iter().find(|program| program.name == name);

    if let Some(text) = allowed.and_then(Capable::describe) {
        field(&mut out, "  ", "allowed", &text)?;
    }

    if !choices.env.is_empty() {
        writeln!(out, "  env")?;

        for (key, value) in &choices.env {
            writeln!(out, "    {}={}", sanitize(key), sanitize(value))?;
        }
    }

    if !files.is_empty() {
        writeln!(out, "  files")?;
    }

    for (path, link) in once_each(&files) {
        exposes(&mut out, "    ", &path, link.kind, link.source.as_str())?;
    }

    let mut hints = Hints::compact();
    let of = package.as_str();
    let (package, entry) = (argument(of), argument(name));

    if install.is_none() {
        let versions = installs.iter().map(|install| install.version.as_str());

        hints.each(NONE_IN_USE, versions, "<VERSION>", |version| {
            format!("stuva use {package}@{version}")
        });
    } else {
        let edit = |option: &str| format!("stuva entry edit {package} {entry} {option}");
        hints.add("run another file", edit("--path <PATH>"));

        // Nothing else can be changed until there is something to run.
        if missing.is_none() {
            hints.add("call it something else", edit("--as <NAME>"));
            hints.add(
                "choose whether it is linked to, or run by a script or with Wine",
                edit("--kind <link|script|wine|wine-script>"),
            );
            hints.add(
                menu_hint(menu.is_some(), "it"),
                edit(menu_option(menu.is_some())),
            );
            hints.add("change its title in the menu", edit("--title <TEXT>"));
            hints.add(
                "change its description in the menu",
                edit("--description <TEXT>"),
            );
            hints.add("change its icon in the menu", edit("--icon <PATH|NAME>"));
            hints.wine(of, program, "it");
            hints.reset_wine(of, program, "it");

            if let Some(allowed) = allowed {
                hints.allowed(of, allowed, "it");
            }

            hints.add(
                "set an environment variable when running it",
                edit("--env <NAME=VALUE>"),
            );

            if !choices.env.is_empty() {
                let key = hint::only(choices.env.keys().map(String::as_str));
                hints.add(
                    "stop setting an environment variable",
                    edit(&format!("--unset-env {key}")),
                );
                hints.add("stop setting any environment variables", edit("--no-env"));
            }
        }

        if missing.is_none()
            && (origin == Origin::Modified
                || (origin == Origin::Explicit && choices != Choices::default()))
        {
            hints.add("undo everything that you changed about it", edit("--reset"));
        }

        hints.add(
            "remove it, but not the package",
            format!("stuva entry remove {package} {entry}"),
        );
    }

    hints.write(&mut out, app.ui.out_theme())?;
    Ok(out)
}

/// What an asset is, and how large.
pub fn asset_type(described: &Described) -> String {
    match &described.image {
        Some(image) => match image.size() {
            Some((width, height)) => format!("PNG of {width}x{height}"),
            None => String::from("SVG"),
        },
        None => String::from("gone or changed"),
    }
}

/// What an asset is used for, if there is anything.
pub fn asset_users(described: &Described) -> Option<String> {
    let users = described.users.iter();
    let users = users.map(|(package, name)| format!("{name} in {package}"));
    let users = users.collect::<Vec<_>>().join(", ");
    (!users.is_empty()).then_some(users)
}

/// Describe an asset, and how to change it.
pub async fn describe_asset(app: &App, text: &str) -> Result<String> {
    let asset = app.asset(text).await?;
    let mut all = app.assets(None).await?.into_iter();

    let described = all
        .find(|described| described.asset == asset)
        .with_context(|| Message::NoAsset {
            text: text.to_owned(),
        })?;

    let mut out = String::new();
    writeln!(out, "{asset}")?;

    let mut put = |what, value: &str| field(&mut out, "  ", what, value);

    put("type", &asset_type(&described))?;

    let of = match &asset.address.package {
        Some(package) => format!("{package}, and is removed along with it"),
        None => String::from("every package"),
    };

    put("is for", &of)?;
    put("path", &described.path.to_string_lossy())?;
    put(
        "used by",
        &asset_users(&described).unwrap_or_else(|| String::from("nothing")),
    )?;

    let mut hints = Hints::default();
    hints.add(
        "call it something else",
        format!("stuva asset edit {asset} --as <NAME>"),
    );
    hints.add(
        "replace its image",
        format!("stuva asset edit {asset} --path <PATH>"),
    );
    hints.add("remove it", format!("stuva asset rm {asset}"));
    hints.write(&mut out, app.ui.out_theme())?;
    Ok(out)
}

/// Describe what is wrong with the recipes that can't be used the way that they
/// are.
pub fn recipe_problems(recipes: &Recipes) -> String {
    let mut out = String::new();

    for recipe in recipes.iter() {
        if let Some(reason) = recipe.problem() {
            out.push_str(&format!("\n{}:\n", sanitize(&recipe.name)));
            indented(&mut out, reason);
        }
    }

    out
}

/// Show what is in a recipe, and everything that there is to know about it.
pub fn describe_recipe(recipe: &Recipe, theme: Theme) -> Result<String> {
    let mut out = String::new();
    writeln!(out, "{}", sanitize(&recipe.name))?;

    let mut put = |what, value: &str| field(&mut out, "  ", what, value);

    if let Some(description) = &recipe.description {
        put("about", description)?;
    }

    let from = match &recipe.state {
        State::BuiltIn => "built in",
        State::Edited => "built in, and changed by you",
        State::Conflict(..) => "built in, with changes of yours that are in conflict with it",
        State::Own if recipe.built_in.is_some() => "your own, instead of the one that is built in",
        State::Own => "your own",
        State::Broken(..) if recipe.built_in.is_some() => "built in, and replaced by you",
        State::Broken(..) => "your own",
    };

    put("from", from)?;

    if let Some(file) = &recipe.file {
        put("file", &file.to_string_lossy())?;
    }

    put(
        "used",
        match (recipe.is_used(), recipe.disabled) {
            (true, _) => "yes",
            (false, true) => "no, since it is disabled",
            (false, false) => "no, since there is something wrong with it",
        },
    )?;

    if let Some(reason) = recipe.problem() {
        writeln!(out, "\nproblem:")?;
        indented(&mut out, reason);
    }

    writeln!(out, "\ncontents:")?;
    indented(&mut out, &recipe.text);

    let name = argument(&recipe.name);
    let mut hints = Hints::default();
    hints.add("change what is in it", format!("stuva recipe edit {name}"));

    match recipe.disabled {
        true => hints.add(
            "use it again, since you disabled it",
            format!("stuva recipe enable {name}"),
        ),
        false => hints.add("stop using it", format!("stuva recipe disable {name}")),
    }

    if recipe.file.is_some() {
        let what = match recipe.built_in {
            Some(_) => "go back to the one that is built in, without what you changed",
            None => "remove it",
        };

        hints.add(what, format!("stuva recipe rm {name}"));
    }

    hints.write(&mut out, theme)?;
    Ok(out)
}

/// Add lines to what is shown, which are made safe to print.
fn indented(out: &mut String, text: &str) {
    for line in text.lines() {
        out.push_str(format!("  {}", sanitize(line)).trim_end());
        out.push('\n');
    }
}

/// List what is stored about the files of an install, without reading any of
/// them. All of them are listed unless `paths` tells which ones.
pub async fn files(app: &App, spec: &str, paths: &[String]) -> Result<String> {
    let installs = app.find(spec).await?;
    let (_, version) = app::parse_spec(spec)?;

    let Some(install) = installs.iter().find(|i| version.is_some() || i.active) else {
        let name = installs.first().map_or(spec, |i| i.name.as_str());
        let versions = installs.iter().map(|i| i.version.as_str());

        fail!(Message::NoneInUse {
            name: name.to_owned(),
            versions: versions.collect::<Vec<_>>().join(", ")
        });
    };

    let Install { name, version, .. } = install;

    let paths = paths
        .iter()
        .map(|text| app::inside(name, text))
        .collect::<Result<Vec<_>>>()?;

    let mut files = app.db.files(install.id).await?;

    let unknown = paths
        .iter()
        .filter(|&path| {
            let path = slice::from_ref(path);
            !files.iter().any(|file| kept::covers(path, &file.path))
        })
        .map(String::as_str)
        .collect::<Vec<_>>();

    if !unknown.is_empty() {
        fail!(Message::NothingStored {
            paths: unknown.join(", "),
            name: name.clone(),
            version: version.clone()
        });
    }

    // What is generated is not in the install, so no path is about it.
    let mut generated = Vec::new();

    if paths.is_empty() {
        for placed in app.db.exposed(install.id).await? {
            if let Some(checksum) = placed.checksum {
                generated.push((placed.path, checksum));
            }
        }

        generated.sort();
    } else {
        files.retain(|file| kept::covers(&paths, &file.path));
    }

    let mut out = format!(
        "{} {}, with checksums that are XXH3 with 128 bits\n\n",
        sanitize(name),
        sanitize(version)
    );

    stored(&mut out, &files)?;

    if !generated.is_empty() {
        writeln!(out, "\ngenerated to be exposed")?;

        for (path, checksum) in generated {
            writeln!(out, "{}  {}", hex::encode(&checksum), sanitize(&path))?;
        }
    }

    Ok(out)
}

/// One line for each file, with the path last since it can be of any length.
fn stored(out: &mut String, files: &[FileRow]) -> std::fmt::Result {
    const BYTES: &str = "bytes";

    let width = files
        .iter()
        .map(|file| file.size.to_string().len())
        .fold(BYTES.len(), usize::max);

    writeln!(out, "{:<32}  {BYTES:>width$}  executable  path", "checksum")?;

    for file in files {
        let path = sanitize(&file.path);

        // A symbolic link has a target instead of contents.
        if let Some(target) = &file.target {
            let target = sanitize(target);
            writeln!(
                out,
                "{:<32}  {:>width$}  {:<10}  {path} -> {target}",
                "-", "-", "-"
            )?;
            continue;
        }

        let checksum = file.checksum.map(|checksum| hex::encode(&checksum));
        let executable = if file.executable { "yes" } else { "no" };

        writeln!(
            out,
            "{:<32}  {:>width$}  {executable:<10}  {path}",
            checksum.as_deref().unwrap_or("-"),
            file.size
        )?;
    }

    Ok(())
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

    for (path, link) in once_each(exposed) {
        let origin = match entrypoints.origin(link.dest.as_str()) {
            origin if link.area != Area::Bin || origin == Origin::Automatic => String::new(),
            origin => format!(" ({})", origin.as_str()),
        };

        let source = format!("{}{origin}", link.source);
        exposes(out, "      ", &path, link.kind, &source)?;
    }

    Ok(())
}

/// Where everything that is exposed is, with icons which only differ in their
/// size as one.
fn once_each(placed: &[Placed]) -> Vec<(String, &Link)> {
    let mut out = Vec::<(String, &Link)>::new();

    for Placed { link, path, .. } in placed {
        let sized = any_size(link.kind, Path::new(path));

        let path = match sized {
            Some(sized) => sized.to_string_lossy().into_owned(),
            None => path.clone(),
        };

        if !out.iter().any(|(other, _)| *other == path) {
            out.push((path, link));
        }
    }

    out
}

fn exposes(
    out: &mut String,
    indent: &str,
    path: &str,
    kind: LinkKind,
    source: &str,
) -> std::fmt::Result {
    writeln!(
        out,
        "{indent}{} {} {}",
        sanitize(path),
        how(kind),
        sanitize(source)
    )
}

fn field(out: &mut String, indent: &str, what: &str, value: &str) -> std::fmt::Result {
    writeln!(out, "{indent}{what:<10}{}", sanitize(value))
}
