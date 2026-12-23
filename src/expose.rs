//! Exposing what is in packages to the rest of the system.
//!
//! What is generated is to still work if everything is moved along with the
//! directories that it is in. The paths in scripts and links are relative to
//! where those are, as far as that is possible. Desktop entries have to have full
//! paths, so those are for [`moved`] to find and then generated again.

mod links;
pub mod moved;
mod replace;
mod script;

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use because::Context;
use relative_path::{RelativePath, RelativePathBuf};
use terrarium::unix::MetadataExt;
use terrarium::{Filesystem, Kind};

pub use self::replace::write;

use self::links::Links;
use self::replace::replace;
use self::script::{Finder, Finds, PROGRAM};
use crate::assets;
use crate::db::{Checksum, Placed};
use crate::dirs::{Dirs, Prefix};
use crate::edit::FileEdit;
use crate::entry::Names;
use crate::error::{Message, Result};
use crate::exe::{self, Bundled};
use crate::format::{HEAD, is_graphical};
use crate::fs::optional;
use crate::icon::find::{self, Candidate, Type, Wanted};
use crate::icon::{self, Image};
use crate::strategy::{Area, Link, LinkKind, themed_name};
use crate::tell::Told;
use crate::tree::confine;
use crate::unpack::checksum;
use crate::wine::{RUNNERS, Runner};

/// Starts the line in generated files which tells which package they are for.
const MARKER: &str = "# stuva-package: ";

/// The group in desktop entries which is about the application itself.
const MAIN_GROUP: &str = "Desktop Entry";

/// Runs `$program` through Wine or Proton, depending on if it is `$graphical`,
/// with `$wine_prefix` or `$proton_prefix`. The user might have `$chosen` which of
/// them to use, and changes that with `$edit`.
const WINE: &str = include_str!("expose/wine.sh");

/// Sets `WINEPREFIX` to `$wine_prefix`.
const WINE_WRAPPER: &str = r#"# Any WINEPREFIX which already is set is for something else, so only
# STUVA_PREFIX changes which prefix is used.
export WINEPREFIX="${STUVA_PREFIX:-$wine_prefix}"
mkdir -p "$WINEPREFIX" || exit
"#;

/// Something which is ready to be put in place.
#[derive(Clone)]
pub struct Ready {
    pub link: Link,
    pub path: PathBuf,
    pub content: Content,
    /// What it has the paths of, if it is a script.
    finds: Option<Finds>,
}

/// What there is at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Symlink(PathBuf),
    File { data: Vec<u8>, executable: bool },
}

impl Content {
    pub fn read(fs: &Filesystem, path: &Path) -> io::Result<Option<Self>> {
        let Some(metadata) = optional(fs.symlink_metadata(path))? else {
            return Ok(None);
        };

        Ok(match metadata.kind() {
            Kind::Symlink => Some(Self::Symlink(fs.read_link(path)?)),
            Kind::File => Some(Self::File {
                data: fs.read(path)?,
                executable: metadata.executable(),
            }),
            _ => None,
        })
    }
}

impl Ready {
    fn new(link: Link, path: PathBuf, content: Content) -> Self {
        Self {
            link,
            path,
            content,
            finds: None,
        }
    }

    /// The checksum of the file, if one is generated.
    pub fn checksum(&self) -> Option<Checksum> {
        match &self.content {
            Content::Symlink(..) => None,
            Content::File { data, .. } => Some(checksum(data)),
        }
    }

    /// Whether this already is what is in place.
    pub fn is_placed(&self, fs: &Filesystem) -> bool {
        Content::read(fs, &self.path).is_ok_and(|content| content.as_ref() == Some(&self.content))
    }
}

/// What is in the place where something is to be exposed.
#[derive(Debug, PartialEq, Eq)]
pub enum Occupant {
    Nothing,
    /// Something which stuva has put there for the same package.
    Ours,
    Directory,
    Other,
}

/// Determines the icons of what is in the menu.
struct Icons<'a> {
    fs: &'a Filesystem,
    dirs: &'a Dirs,
    name: &'a str,
    from: &'a Unpacked<'a>,
    names: &'a Names,
    /// Every size of those that the user has chosen, by what they are for.
    /// `None` if there is something wrong with one.
    chosen: HashMap<&'a str, Option<Vec<Ready>>>,
    links: &'a Links<'a>,
    /// What has been read so far, by what it is bundled with.
    bundled: HashMap<&'a RelativePath, Bundled>,
    told: Told,
}

impl<'a> Icons<'a> {
    /// What is bundled with a program, which only those for Windows have
    /// anything in.
    fn bundled(&mut self, program: &'a Link) -> Result<Bundled> {
        if program.kind != LinkKind::Wine {
            return Ok(Bundled::default());
        }

        if let Some(bundled) = self.bundled.get(&*program.source) {
            return Ok(bundled.clone());
        }

        let path = program.source.to_path(self.from.dir);

        let data = self.fs.read(&path).with_context(|| Message::Reading {
            path: path.to_owned(),
        })?;

        let bundled = exe::read(&data, &self.comment());
        self.bundled.insert(&program.source, bundled.clone());
        Ok(bundled)
    }

    /// Every size of the icon that the user has chosen for a program, which go by
    /// [`themed_name`]. If that is gone there is no other copy of it, so it is as
    /// if there was none.
    fn chosen(&mut self, program: &'a Link) -> Option<Vec<Ready>> {
        let command = program.dest.as_str();
        let asset = self.names.icon(command)?;

        if let Some(found) = self.chosen.get(command) {
            return found.clone();
        }

        let sizes = assets::read(self.fs, self.dirs, asset)
            .and_then(|data| asset.file.in_theme(&data, &self.comment()));

        if sizes.is_none() {
            self.told.hinted(
                format_args!(
                    "{asset} is gone or has changed, so another icon is used for {command}"
                ),
                format_args!("put it back with `stuva asset edit {asset} --path <PATH>`"),
            );
        }

        let found = sizes.map(|sizes| {
            let sizes = sizes.into_iter().map(|(size, data)| {
                let link = Link::themed(program, &size, asset.file.extension());
                let path = link.dest.to_path(&self.dirs.data);

                let content = Content::File {
                    data,
                    executable: false,
                };

                Ready::new(link, path, content)
            });

            sizes.collect::<Vec<_>>()
        });

        self.chosen.insert(command, found.clone());
        found
    }

    /// An icon for a program which the user has not chosen one for, which is
    /// the one that is bundled with it, a file in the package or else the
    /// default.
    fn generate(&mut self, program: &'a Link) -> Result<Ready> {
        if let Some(icon) = self.preferred(program) {
            return Ok(icon);
        }

        if let Some(icon) = self.bundled(program)?.icon {
            return Ok(self.file(program, "png", icon));
        }

        if let Some(icon) = self.packaged(program, &|_| true) {
            return Ok(icon);
        }

        Ok(self.file(program, "svg", icon::house(&self.comment())))
    }

    /// A file in the package that the user wants to have instead of what the
    /// program or its desktop entry comes with.
    fn preferred(&self, program: &Link) -> Option<Ready> {
        self.packaged(program, &|found| {
            found.is_chosen() && found.priority >= find::BUNDLED
        })
    }

    /// The best icon among the files in the package which is not damaged, out of
    /// those that can be used.
    fn packaged(&self, program: &Link, can_use: &dyn Fn(&Candidate) -> bool) -> Option<Ready> {
        let Unpacked {
            dir,
            install,
            images,
        } = *self.from;

        let wanted = Wanted {
            command: program.dest.as_str(),
            program: &program.source,
            package: self.name,
            pictures: self.names.pictures(),
        };

        let found = find::candidates(images, &wanted, &find::heads(self.fs, dir));

        found.into_iter().filter(can_use).find_map(|found| {
            let image = match Image::read(self.fs, &found.path.to_path(dir)) {
                Ok(image) => image,
                Err(e) => {
                    tracing::debug!("{e:#}");
                    return None;
                }
            };

            let extension = image.icon.extension();

            if found.ty == Type::Ico {
                let data = icon::with_comment(&image.data, &self.comment())?;
                return Some(self.file(program, extension, data));
            }

            let target = found.path.to_path(install);
            let content = |path: &Path| Content::Symlink(self.links.target(path, &target));
            Some(self.ready(program, extension, found.path, LinkKind::Symlink, content))
        })
    }

    /// What tells that a file is for the package.
    fn comment(&self) -> String {
        format!("\n{MARKER}{}\n", self.name)
    }

    fn file(&self, program: &Link, extension: &str, data: Vec<u8>) -> Ready {
        let content = Content::File {
            data,
            executable: false,
        };

        let source = program.source.clone();
        self.ready(program, extension, source, LinkKind::Icon, |_| content)
    }

    fn ready(
        &self,
        program: &Link,
        extension: &str,
        source: RelativePathBuf,
        kind: LinkKind,
        content: impl FnOnce(&Path) -> Content,
    ) -> Ready {
        let link = Link {
            area: Area::Data,
            dest: RelativePathBuf::from(format!("stuva/icons/{}.{extension}", program.dest)),
            source,
            kind,
        };

        let path = link.dest.to_path(&self.dirs.data);
        let content = content(&path);
        Ready::new(link, path, content)
    }
}

/// The install which something is exposed from.
pub struct Unpacked<'a> {
    /// Where it is at the moment.
    pub dir: &'a Path,
    /// Where it is going to be.
    pub install: &'a Path,
    /// The files that were unpacked which can be icons.
    pub images: &'a [RelativePathBuf],
}

/// Determine where links go and what they contain, along with what is to be
/// told about that.
///
/// Which icons there are follows from what is in the menu, so those in `links`
/// are not used. Programs for Windows which nothing has been chosen for are run
/// with `default_wine`, if the user has chosen one.
pub fn prepare(
    fs: &Filesystem,
    dirs: &Dirs,
    name: &str,
    from: &Unpacked<'_>,
    links: &[Link],
    names: &Names,
    default_wine: Option<&Runner>,
) -> Result<(Vec<Ready>, Told)> {
    let Unpacked { dir, install, .. } = *from;

    let programs = links
        .iter()
        .filter(|link| link.area == Area::Bin)
        .map(|link| (link.dest.as_str(), link.dest.to_path(&dirs.bin)))
        .collect::<Vec<_>>();

    let program = |command: &str| {
        let name = names.exposed(command);

        programs
            .iter()
            .find(|(program, _)| *program == name)
            .map(|(_, path)| path.as_path())
    };

    let run_by = |command: &str| {
        links
            .iter()
            .find(|link| link.area == Area::Bin && link.dest == command)
    };

    let mut out = Vec::new();
    let mut used = Vec::<Ready>::new();

    let to = Links::new(fs, dirs);

    let mut icons = Icons {
        fs,
        dirs,
        name,
        from,
        names,
        links: &to,
        chosen: HashMap::new(),
        bundled: HashMap::new(),
        told: Told::default(),
    };

    let empty_env = BTreeMap::new();

    for link in links {
        let source = link.source.to_path(install);
        let path = link.dest.to_path(dirs.area(link.area));
        let mut finds = None;

        let mut script = |(text, found): (String, Finds)| {
            finds = Some(found);

            Content::File {
                data: text.into_bytes(),
                executable: true,
            }
        };

        let content = match link.kind {
            LinkKind::Symlink => Content::Symlink(to.target(&path, &source)),
            LinkKind::Wrapper => {
                let env = names.env(link.dest.as_str()).unwrap_or(&empty_env);
                script(wrapper(Finder::new(&to, &path), name, &source, env)?)
            }
            LinkKind::WineWrapper => {
                let command = link.dest.as_str();
                let chosen = names.prefix(command);
                let prefix = dirs.prefix(name).chosen(chosen);
                let env = names.env(command).unwrap_or(&empty_env);
                script(wine_wrapper(
                    Finder::new(&to, &path),
                    name,
                    &source,
                    &prefix,
                    env,
                )?)
            }
            LinkKind::Wine => {
                let program = link.source.to_path(dir);
                let mut head = Vec::new();

                fs.open(&program)
                    .and_then(|file| file.take(HEAD as u64).read_to_end(&mut head))
                    .with_context(|| Message::Reading {
                        path: program.to_owned(),
                    })?;

                let command = link.dest.as_str();
                let prefix = dirs.prefix(name).chosen(names.prefix(command));
                let env = names.env(command).unwrap_or(&empty_env);

                let with = With {
                    command,
                    chosen: names.wine(command),
                    default: default_wine,
                    prefix: &prefix,
                    env,
                };

                let finder = Finder::new(&to, &path);
                script(wine(finder, name, &source, is_graphical(&head), &with)?)
            }
            LinkKind::Desktop => {
                let path = link.source.to_path(dir);

                let data = fs.read(&path).with_context(|| Message::Reading {
                    path: path.to_owned(),
                })?;

                // Those from before UTF-8 can have names in other languages which
                // are not, and those are of no concern to the rest of it.
                let text = String::from_utf8_lossy(&data);

                let commands = commands(&text);
                let command = commands.first().map(|command| names.exposed(command));
                let run = command.and_then(run_by);
                let chosen = run.and_then(|run| icons.chosen(run));

                // The one that it has is kept unless the user has chosen
                // another.
                let generated = match run {
                    Some(run) if chosen.is_none() && has_icon(&text) => icons.preferred(run),
                    Some(run) if chosen.is_none() => Some(icons.generate(run)?),
                    _ => None,
                };

                let themed = run
                    .filter(|_| chosen.is_some())
                    .map(|run| PathBuf::from(themed_name(run.dest.as_str())));

                let icon = themed
                    .as_deref()
                    .or(generated.as_ref().map(|icon| icon.path.as_path()));

                let packaged =
                    |key: &str, value: &str| packaged(fs, dir, install, links, link, key, value);

                let shown = Shown {
                    title: command.and_then(|command| names.title(command)),
                    description: command.and_then(|command| names.description(command)),
                    icon,
                };

                let Some(text) = desktop(name, &text, &program, &packaged, shown)? else {
                    icons.told.warning(format_args!(
                        "leaving out {}, since it does not run any of the programs in {name}",
                        link.source
                    ));
                    continue;
                };

                used.extend(generated);
                used.extend(chosen.into_iter().flatten());

                Content::File {
                    data: text.into_bytes(),
                    executable: false,
                }
            }
            LinkKind::Launcher => {
                let Some(run) = link.program().and_then(run_by) else {
                    continue;
                };

                let command = run.dest.as_str();
                let bundled = icons.bundled(run)?.title;
                let title = names.title(command).or(bundled.as_deref());

                let icon = match icons.chosen(run) {
                    Some(sizes) => {
                        used.extend(sizes);
                        PathBuf::from(themed_name(command))
                    }
                    None => {
                        let icon = icons.generate(run)?;
                        let path = icon.path.clone();
                        used.push(icon);
                        path
                    }
                };

                let text = launcher(
                    name,
                    title.unwrap_or(command),
                    names.description(command),
                    &run.dest.to_path(&dirs.bin),
                    &icon,
                    (run.kind == LinkKind::Wine).then_some(source.as_path()),
                )?;

                Content::File {
                    data: text.into_bytes(),
                    executable: false,
                }
            }
            LinkKind::Icon => continue,
        };

        out.push(Ready {
            finds,
            ..Ready::new(link.clone(), path, content)
        });
    }

    // Several desktop entries can be for the same program. These go first, so
    // that they are there once something looks for them.
    used.sort_by(|a, b| a.path.cmp(&b.path));
    used.dedup_by(|a, b| a.path == b.path);
    used.extend(out);
    Ok((used, icons.told))
}

/// Read what is in the place of something that is exposed, in order to put it
/// back later. `None` if there is nothing there that could have been.
pub fn current(fs: &Filesystem, placed: Placed) -> Result<Option<Ready>> {
    let path = PathBuf::from(placed.path);

    let content = Content::read(fs, &path).with_context(|| Message::Reading {
        path: path.to_owned(),
    })?;

    Ok(content.map(|content| Ready::new(placed.link, path, content)))
}

/// Determine what is at `path`, and if it was put there for the package `name`.
pub fn occupant(fs: &Filesystem, dirs: &Dirs, name: &str, path: &Path) -> Result<Occupant> {
    let context = || Message::Reading {
        path: path.to_owned(),
    };

    let Some(metadata) = optional(fs.symlink_metadata(path)).with_context(context)? else {
        return Ok(Occupant::Nothing);
    };

    if metadata.kind() == Kind::Dir {
        return Ok(Occupant::Directory);
    }

    let ours = is_generated(fs, dirs, path, metadata.kind(), |package| package == name)
        .with_context(context)?;

    Ok(if ours {
        Occupant::Ours
    } else {
        Occupant::Other
    })
}

/// Whether what is at `path`, which is of `kind`, was generated by stuva for a
/// package that `is_for` accepts the name of.
pub fn is_generated(
    fs: &Filesystem,
    dirs: &Dirs,
    path: &Path,
    kind: Kind,
    is_for: impl Fn(&str) -> bool,
) -> io::Result<bool> {
    Ok(match kind {
        Kind::Symlink => {
            let target = fs.read_link(path)?;
            let target = Links::new(fs, dirs).leads_to(path, &target);

            let package = target
                .strip_prefix(&dirs.packages)
                .ok()
                .and_then(|rest| rest.iter().next())
                .and_then(|package| package.to_str());

            package.is_some_and(is_for)
        }
        Kind::File => {
            let mut head = Vec::new();
            fs.open(path)?.take(4096).read_to_end(&mut head)?;

            String::from_utf8_lossy(&head)
                .lines()
                .filter_map(|line| line.strip_prefix(MARKER))
                .any(is_for)
        }
        _ => false,
    })
}

/// Put something in place, replacing whatever is there in one go.
pub fn place(fs: &Filesystem, ready: &Ready) -> Result<()> {
    // Menus only look for what is new in a theme if the directory of that has
    // changed, rather than the one for a size of icons which is in it.
    let theme = theme_of(&ready.path).filter(|_| ready.link.is_themed());

    replace(fs, &ready.path, theme, |temporary| match &ready.content {
        Content::Symlink(target) => fs.symlink(target, temporary),
        Content::File { data, executable } => {
            crate::fs::write_new(fs, temporary, data, *executable)
        }
    })?;

    Ok(())
}

/// The directory of the theme that an icon is in, as
/// `<theme>/<size>/apps/<icon>`.
fn theme_of(path: &Path) -> Option<&Path> {
    path.ancestors().nth(3)
}

/// The path that an icon in the theme has in every size, if it is one that comes
/// in several.
pub fn any_size(kind: LinkKind, path: &Path) -> Option<PathBuf> {
    let mut names = path.iter().rev().map(|name| name.to_str());
    let (name, apps, size) = (names.next()??, names.next()??, names.next()??);

    let is_sized = kind == LinkKind::Icon
        && name.starts_with(&themed_name(""))
        && apps == "apps"
        && size.split_once('x').is_some_and(|(a, b)| a == b);

    let theme = theme_of(path).filter(|_| is_sized)?;
    Some(theme.join("*").join(apps).join(name))
}

/// Remove something that was exposed, unless it has been replaced since.
pub fn remove(
    fs: &Filesystem,
    dirs: &Dirs,
    name: &str,
    path: &Path,
    told: &mut Told,
) -> Result<()> {
    match occupant(fs, dirs, name, path)? {
        Occupant::Nothing => {}
        Occupant::Ours => fs.remove_file(path).with_context(|| Message::Removing {
            path: path.to_owned(),
        })?,
        Occupant::Directory | Occupant::Other => {
            told.warning(format_args!(
                "leaving {} alone, since it is no longer what stuva put there",
                path.display()
            ));
        }
    }

    Ok(())
}

/// Whether a link that is replaced by another one already leads to the same
/// thing.
pub fn is_same_link(fs: &Filesystem, dirs: &Dirs, edit: &FileEdit) -> bool {
    let (Some(Content::Symlink(before)), Some(Content::Symlink(after))) =
        (&edit.before, &edit.after)
    else {
        return false;
    };

    let links = Links::new(fs, dirs);
    links.leads_to(&edit.path, before) == links.leads_to(&edit.path, after)
}

/// Test if something is still exposed the way it was.
pub fn intact(fs: &Filesystem, dirs: &Dirs, install: &Path, placed: &Placed) -> bool {
    let path = Path::new(&placed.path);

    match placed.checksum {
        Some(expected) => {
            fs.symlink_metadata(path)
                .is_ok_and(|m| m.kind() == Kind::File)
                && fs.read(path).is_ok_and(|data| checksum(&data) == expected)
        }
        None => fs.read_link(path).is_ok_and(|target| {
            let target = Links::new(fs, dirs).leads_to(path, &target);
            target == placed.link.source.to_path(install)
        }),
    }
}

/// Shell variable assignments preceding `exec`, each on its own line so they
/// apply only to the executed process without clobbering internal variables of
/// the wrapper script.
fn env_assignments(env: &BTreeMap<String, String>, indent: &str) -> String {
    let mut out = String::new();

    for (key, value) in env {
        out.push_str(&format!("{indent}{key}={} \\\n", quote_shell(value)));
    }

    out
}

/// A script which runs the program at `path` by that path, and not by that of a link.
fn wrapper(
    mut finder: Finder<'_>,
    name: &str,
    path: &Path,
    env: &BTreeMap<String, String>,
) -> Result<(String, Finds)> {
    finder.set(PROGRAM, path)?;
    let (lines, finds) = finder.finish();
    let env = env_assignments(env, "");
    let text = format!("{}{lines}\n{env}exec \"${PROGRAM}\" \"$@\"\n", script(name));
    Ok((text, finds))
}

/// A script which runs the one at `path` in the same way, with the prefix that
/// it is to use for what it runs through Wine.
fn wine_wrapper(
    mut finder: Finder<'_>,
    name: &str,
    path: &Path,
    prefix: &Prefix,
    env: &BTreeMap<String, String>,
) -> Result<(String, Finds)> {
    finder.set(PROGRAM, path)?;
    finder.set("wine_prefix", &prefix.scripts)?;
    let (lines, finds) = finder.finish();
    let env = env_assignments(env, "");

    let text = format!(
        "{}{lines}\n{WINE_WRAPPER}{env}exec \"${PROGRAM}\" \"$@\"\n",
        script(name)
    );

    Ok((text, finds))
}

/// What to run a program for Windows with.
struct With<'a> {
    /// What the program is run by.
    command: &'a str,
    /// What the user has chosen, or else it is up to what is found.
    chosen: Option<&'a Runner>,
    /// What the user has chosen for everything which nothing is chosen for.
    default: Option<&'a Runner>,
    prefix: &'a Prefix,
    /// Environment variables to set when running it.
    env: &'a BTreeMap<String, String>,
}

/// A script which runs the program for Windows at `path` through Wine.
fn wine(
    mut finder: Finder<'_>,
    name: &str,
    path: &Path,
    graphical: bool,
    with: &With<'_>,
) -> Result<(String, Finds)> {
    finder.set("program", path)?;
    finder.set("wine_prefix", &with.prefix.wine)?;
    finder.set("proton_prefix", &with.prefix.proton)?;

    // Which is changed in another way if it is the default.
    let (chosen, edit) = match (with.chosen, with.default) {
        (None, Some(default)) => (Some(default), format!("stuva wine default {RUNNERS}")),
        (chosen, _) => (
            chosen,
            format!(
                "stuva entry edit {} --wine {RUNNERS}",
                argument(with.command)
            ),
        ),
    };

    match chosen {
        Some(Runner::Path(path)) => finder.set("chosen", Path::new(path))?,
        chosen => {
            let chosen = quote_shell(chosen.map_or("", Runner::as_str));
            finder.line(&format!("chosen={chosen}"));
        }
    }

    let graphical = if graphical { "yes" } else { "no" };
    let edit = quote_shell(&edit);

    finder.line(&format!("graphical={graphical}"));
    finder.line(&format!("edit={edit}"));
    let (lines, finds) = finder.finish();

    let body = if with.env.is_empty() {
        WINE.to_owned()
    } else {
        let assignments = env_assignments(with.env, "    ");
        let helper = format!("stuva_exec() {{\n{assignments}    exec \"$@\"\n}}\n\n");
        format!(
            "{helper}{}",
            WINE.replace("\n    exec ", "\n    stuva_exec ")
                .replace("\nexec ", "\nstuva_exec ")
        )
    };

    let text = format!("{}{lines}\n{body}", script(name));
    Ok((text, finds))
}

/// The start of a generated script.
fn script(name: &str) -> String {
    format!("#!/bin/sh\n{MARKER}{name}\n# Generated by stuva, changes are going to be lost.\n\n")
}

fn quote_path(path: &Path) -> Result<String> {
    path.to_str()
        .map(quote_shell)
        .with_context(|| Message::NotUnicode {
            path: path.to_owned(),
        })
}

pub fn quote_shell(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Write something as an argument on a command line, for the user to copy.
pub fn argument(text: &str) -> String {
    // Would be taken for an option.
    let text = match text.strip_prefix('-') {
        Some(..) => format!("./{text}"),
        None => text.to_owned(),
    };

    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '+' | '@' | ':'));

    if plain { text } else { quote_shell(&text) }
}

/// The title, description and icon that a desktop entry has in the menu of
/// applications.
pub fn shown_in_menu(text: &str) -> [Option<String>; 3] {
    let mut group = None;
    let mut found = [None, None, None];

    for line in text.lines() {
        if let Some(header) = header(line) {
            group = Some(header);
        }

        if group != Some(MAIN_GROUP) {
            continue;
        }

        let [title, description, icon] = &mut found;

        match key_value(line) {
            Some(("Name", value)) => *title = Some(unescape(value)),
            Some(("Comment", value)) => *description = Some(unescape(value)),
            Some(("Icon", value)) => *icon = Some(unescape(value)),
            _ => {}
        }
    }

    found.map(|value| value.filter(|value| !value.is_empty()))
}

/// What a file runs if it is a desktop entry, starting with what it is for.
/// These are as they are written, so either a path or the name of a program.
pub fn desktop_runs(name: &str, data: &[u8]) -> Vec<String> {
    if !name.ends_with(".desktop") {
        return Vec::new();
    }

    runs(&String::from_utf8_lossy(data))
}

/// The names of the programs that a file runs if it is a desktop entry,
/// starting with the one that it is for.
pub fn desktop_commands(name: &str, data: &[u8]) -> Vec<String> {
    let runs = desktop_runs(name, data);
    runs.iter()
        .map(|run| program_name(run).to_owned())
        .collect()
}

fn commands(text: &str) -> Vec<String> {
    let runs = runs(text);
    runs.iter()
        .map(|run| program_name(run).to_owned())
        .collect()
}

fn runs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut others = Vec::new();
    let mut group = None;

    for line in text.lines() {
        if let Some(header) = header(line) {
            group = Some(header);
        }

        if let Some((key @ ("Exec" | "TryExec"), value)) = key_value(line) {
            let (command, _) = split_command(value);
            let command = command.to_owned();

            if key == "Exec" && group == Some(MAIN_GROUP) && out.is_empty() {
                out.push(command);
            } else {
                others.push(command);
            }
        }
    }

    if !out.is_empty() {
        out.extend(others);
    }

    out
}

/// The name of a group in a desktop entry, if this is the line it starts with.
fn header(line: &str) -> Option<&str> {
    Some(line.trim().strip_prefix('[')?.trim_end_matches(']'))
}

fn key_value(line: &str) -> Option<(&str, &str)> {
    line.split_once('=').map(|(k, v)| (k.trim(), v.trim()))
}

/// Whether a desktop entry has an icon.
pub fn has_icon(text: &str) -> bool {
    let mut group = None;

    text.lines().any(|line| {
        if let Some(header) = header(line) {
            group = Some(header);
        }

        group == Some(MAIN_GROUP)
            && key_value(line).is_some_and(|(key, value)| key == "Icon" && !value.is_empty())
    })
}

/// The name of the program that is run by the value of `Exec`.
fn command_name(value: &str) -> &str {
    let (command, _) = split_command(value);
    program_name(command)
}

/// The name of a program which is run by its name or its path.
pub fn program_name(command: &str) -> &str {
    command.rsplit_once('/').map_or(command, |(_, name)| name)
}

/// Where something that the desktop entry `link` names is going to be, if it is
/// in the package without being found by what it is called there. That goes for
/// full paths, and for icons in the directory from before there were themes.
fn packaged(
    fs: &Filesystem,
    dir: &Path,
    install: &Path,
    links: &[Link],
    link: &Link,
    key: &str,
    value: &str,
) -> Option<PathBuf> {
    let root = RelativePath::new("");

    let find = |path: RelativePathBuf| {
        let found = !path.as_str().is_empty() && fs.canonicalize(path.to_path(dir)).is_ok();
        found.then(|| path.to_path(install))
    };

    if value.starts_with('/') {
        return find(confine(root, value.trim_start_matches('/'))?);
    }

    if key != "Icon" || value.is_empty() || value.contains('/') {
        return None;
    }

    let themed = links.iter().any(|link| {
        link.dest.starts_with("icons")
            && (link.dest.file_stem() == Some(value) || link.dest.file_name() == Some(value))
    });

    if themed {
        return None;
    }

    let pixmaps = link.source.parent()?.parent()?.join("pixmaps");

    ["", ".png", ".svg", ".xpm"]
        .iter()
        .find_map(|ext| find(pixmaps.join(format!("{value}{ext}"))))
}

/// What the user has chosen to show in the menu instead of what is in a desktop
/// entry.
#[derive(Default, Clone, Copy)]
struct Shown<'a> {
    title: Option<&'a str>,
    description: Option<&'a str>,
    /// The path of it, or what it goes by in the theme.
    icon: Option<&'a Path>,
}

/// Rewrite a desktop entry to run the exposed programs by their full path,
/// since `~/.local/bin` is not always in the `PATH` of desktops. `None` if what
/// it runs is not one of them. What else it names is replaced by where it is
/// `packaged`. What is `shown` replaces what it has, in every language.
fn desktop<'a>(
    name: &str,
    text: &str,
    program: &dyn Fn(&str) -> Option<&'a Path>,
    packaged: &dyn Fn(&str, &str) -> Option<PathBuf>,
    shown: Shown<'_>,
) -> Result<Option<String>> {
    let replaced = [
        ("Name", shown.title.map(escape)),
        ("Comment", shown.description.map(escape)),
        ("Icon", shown.icon.map(escape_path).transpose()?),
    ];

    let is_replaced = |key: &str| {
        // Such as `Name[sv]`.
        let key = key.split_once('[').map_or(key, |(key, _)| key);
        replaced
            .iter()
            .any(|(k, value)| *k == key && value.is_some())
    };

    let mut out = format!("{MARKER}{name}\n");
    let mut group = None;
    let mut runs = false;

    for line in text.lines() {
        if let Some(header) = header(line) {
            group = Some(header);

            if header == MAIN_GROUP {
                out.push_str(&format!("{line}\n"));

                for (key, value) in &replaced {
                    if let Some(value) = value {
                        out.push_str(&format!("{key}={value}\n"));
                    }
                }

                continue;
            }
        }

        let main = group == Some(MAIN_GROUP);

        match key_value(line) {
            Some((key @ ("Exec" | "TryExec"), value)) => {
                let (_, rest) = split_command(value);

                let Some(path) = program(command_name(value)).and_then(Path::to_str) else {
                    return Ok(None);
                };

                // Only `Exec` supports quoting.
                let path = if key == "Exec" {
                    quote_exec(path)
                } else {
                    path.to_owned()
                };

                runs |= key == "Exec" && main;
                out.push_str(&format!("{key}={path}{rest}\n"));
            }
            // Needs a service to be installed along with it.
            Some(("DBusActivatable", _)) => {}
            Some((key, _)) if main && is_replaced(key) => {}
            Some((key @ ("Icon" | "Path"), value))
                if let Some(path) = packaged(key, &unescape(value)) =>
            {
                out.push_str(&format!("{key}={}\n", escape_path(&path)?));
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }

    Ok(runs.then_some(out))
}

/// A desktop entry for what is run by `program`, which is for Windows if that is
/// at `windows`.
fn launcher(
    name: &str,
    title: &str,
    description: Option<&str>,
    program: &Path,
    icon: &Path,
    windows: Option<&Path>,
) -> Result<String> {
    let exec = program
        .to_str()
        .map(quote_exec)
        .with_context(|| Message::NotUnicode {
            path: program.to_owned(),
        })?;

    let comment = description
        .map(|text| format!("Comment={}\n", escape(text)))
        .unwrap_or_default();

    let mut out = format!(
        "{MARKER}{name}\n[Desktop Entry]\nType=Application\nName={}\n{comment}Exec={exec}\nIcon={}\n",
        escape(title),
        escape_path(icon)?
    );

    // Programs for Windows are used to being started where they are.
    if let Some(dir) = windows.and_then(Path::parent) {
        out.push_str(&format!("Path={}\n", escape_path(dir)?));
    }

    // What Wine calls their windows.
    if let Some(file) = windows.and_then(Path::file_name) {
        let class = file.to_string_lossy().to_lowercase();
        out.push_str(&format!("StartupWMClass={}\n", escape(&class)));
    }

    Ok(out)
}

/// Escape the value of a desktop entry, where a line break would otherwise
/// start another one.
fn escape(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('\n', r"\n")
        .replace('\r', r"\r")
}

/// The inverse of [`escape`].
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();

    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('s') => ' ',
                Some(other) => other,
                None => c,
            },
            _ => c,
        });
    }

    out
}

fn escape_path(path: &Path) -> Result<String> {
    path.to_str()
        .map(escape)
        .with_context(|| Message::NotUnicode {
            path: path.to_owned(),
        })
}

/// Split the command off of the value of `Exec`.
fn split_command(value: &str) -> (&str, &str) {
    if let Some(rest) = value.strip_prefix('"')
        && let Some((command, rest)) = rest.split_once('"')
    {
        return (command, rest);
    }

    let at = value.find(char::is_whitespace).unwrap_or(value.len());
    value.split_at_checked(at).unwrap_or((value, ""))
}

fn quote_exec(path: &str) -> String {
    // Starts a field code.
    let path = path.replace('%', "%%");

    let plain = path
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '+' | '%'));

    if plain {
        return path;
    }

    let mut out = String::from("\"");

    for c in path.chars() {
        match c {
            // Values are unescaped once more before being interpreted.
            '\\' => out.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                out.push_str(r"\\");
                out.push(c);
            }
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            c => out.push(c),
        }
    }

    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;
    use terrarium::Real;

    use super::links::Links;
    use super::script::Finder;
    use super::{Shown, With, commands, desktop, has_icon, launcher, quote_exec, shown_in_menu};
    use crate::config::Config;
    use crate::dirs::{Dirs, Prefix};
    use crate::system::Env;
    use crate::wine::{Runner, Wines};

    /// What is run through Wine, in the package.
    const PROGRAM: &str = "o'a b/x.exe";

    /// Write a script which tells how it was run.
    fn fake(path: &Path, text: &str) {
        fake_script(path, &format!("echo \"{text}\" \"$@\"\n"));
    }

    /// Write something which sets up prefixes like Proton does, and keeps track
    /// of every time.
    fn fake_proton(path: &Path, name: &str) {
        let text = format!(
            r#"if [ "$1" != runinprefix ]; then
    echo "$1" >> "$STEAM_COMPAT_DATA_PATH/setups"
    echo "${{0%/proton}}/files/lib/" > "$STEAM_COMPAT_DATA_PATH/config_info"
    echo 1 > "$STEAM_COMPAT_DATA_PATH/version"
fi

echo "{name}: $STEAM_COMPAT_DATA_PATH" "$@"
"#
        );
        fake_script(path, &text);

        // Long before any prefix is set up.
        set_modified(path, SystemTime::UNIX_EPOCH);
    }

    fn fake_script(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{text}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn set_modified(path: &Path, at: SystemTime) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(at).unwrap();
    }

    /// Somewhere to run the script for Wine, where none of what is actually
    /// installed is found.
    struct Scripts {
        dir: TempDir,
    }

    impl Scripts {
        fn new() -> Self {
            let this = Self {
                dir: tempfile::tempdir().unwrap(),
            };

            fs::create_dir_all(this.path("home")).unwrap();
            fs::create_dir_all(this.path("bin")).unwrap();

            for tool in ["sed", "sort", "tail", "cut", "mkdir", "grep"] {
                let path = ["/usr/bin", "/bin"]
                    .map(|dir| Path::new(dir).join(tool))
                    .into_iter()
                    .find(|path| path.exists())
                    .unwrap();
                symlink(path, this.path("bin").join(tool)).unwrap();
            }

            fake_script(&this.program(), "");
            this
        }

        fn path(&self, path: &str) -> PathBuf {
            self.dir.path().join(path)
        }

        /// Those that scripts are generated for. What Steam has is not to be
        /// looked for there.
        fn dirs(&self) -> Dirs {
            let mut env = Env::default();
            env.home = Some(self.path("home"));
            env.set("XDG_DATA_HOME", self.path("it's own"));
            Dirs::new(&env, &Config::default()).unwrap()
        }

        fn prefix(&self) -> Prefix {
            self.dirs().prefix("a")
        }

        fn program(&self) -> PathBuf {
            self.dirs().current("a").join(PROGRAM)
        }

        fn run(&self, graphical: bool, wine: Option<&str>) -> String {
            self.run_with(graphical, wine, None)
        }

        /// Something to run the script with, in an environment of its own.
        fn command(&self, graphical: bool) -> Command {
            self.command_with(graphical, None, &self.prefix())
        }

        /// The same for when the user has chosen what to run with.
        fn command_with(
            &self,
            graphical: bool,
            chosen: Option<&Runner>,
            prefix: &Prefix,
        ) -> Command {
            let empty = BTreeMap::new();
            let with = With {
                command: "it's b",
                chosen,
                default: None,
                prefix,
                env: &empty,
            };

            let system = self.path("system");
            let path = self.path("script");
            let dirs = self.dirs();
            let filesystem = Real.into();
            let links = Links::new(&filesystem, &dirs);
            let finder = Finder::new(&links, &path);
            let script = super::wine(finder, "a", &self.program(), graphical, &with)
                .unwrap()
                .0
                .replace("/usr/share/steam", system.to_str().unwrap());
            fs::write(&path, script).unwrap();

            let mut command = Command::new("/bin/sh");

            command
                .arg(&path)
                .args(["1 2", "3"])
                .env_clear()
                .env("HOME", self.path("home"))
                .env("PATH", self.path("bin"))
                // Those of something else.
                .env("WINEPREFIX", self.path("other"))
                .env("STEAM_COMPAT_DATA_PATH", self.path("other"));

            command
        }

        fn run_with(&self, graphical: bool, wine: Option<&str>, prefix: Option<&Path>) -> String {
            let mut command = self.command(graphical);

            if let Some(prefix) = prefix {
                command.env("STUVA_PREFIX", prefix);
            }

            if let Some(wine) = wine {
                command.env("STUVA_WINE", wine);
            }

            let output = command.output().unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.success(), stderr.is_empty(), "{stderr}");
            String::from_utf8(output.stdout).unwrap() + &stderr
        }
    }

    #[test]
    fn finds_wine() {
        let scripts = Scripts::new();
        let run = |wine: Option<&str>| scripts.run(true, wine);

        assert!(run(None).contains("needs Wine"));

        // Something else which is called the same.
        fake(&scripts.path("bin/proton"), "profiler");
        assert!(run(None).contains("needs Wine"));

        let prefix = scripts.prefix();
        let program = scripts.program();
        let program = program.display();

        let finds = |path: &Path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            fake_proton(&path.join("proton"), name);

            assert_eq!(
                run(None),
                format!("{name}: {} run {program} 1 2 3\n", prefix.proton.display())
            );
        };

        // Does not need Steam to have been started.
        finds(&scripts.path("system/compatibilitytools.d/A-Proton"));

        let steam = scripts.path("home/.local/share/Steam");
        let library = scripts.path("a library");
        fs::create_dir_all(steam.join("steamapps")).unwrap();

        let list = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"label\"\t\t\"\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"/not/mounted\"\n\t}}\n}}\n",
            library.display()
        );
        fs::write(steam.join("steamapps/libraryfolders.vdf"), list).unwrap();

        // Every one of these goes before those which are already there.
        for path in [
            steam.join("compatibilitytools.d/GE-Proton10-4"),
            library.join("steamapps/common/Proton - Experimental"),
            steam.join("steamapps/common/Proton 9.0 (Beta)"),
            library.join("steamapps/common/Proton 10.0"),
        ] {
            finds(&path);
        }

        fake(&scripts.path("bin/wine"), "wine");
        assert_eq!(run(None), format!("wine {program} 1 2 3\n"));
        assert!(run(Some("proton")).starts_with("Proton 10.0: "));

        let other = scripts.path("other/proton");
        fake(&other, "other");
        let expected = format!("other run {program} 1 2 3\n");
        assert_eq!(run(other.to_str()), expected);

        let other = scripts.path("other/wine");
        fake(&other, "wine 2");
        assert_eq!(run(other.to_str()), format!("wine 2 {program} 1 2 3\n"));
    }

    /// What programs find when they start has to be what is listed, and in the
    /// same order.
    #[test]
    fn finds_what_is_listed() {
        let scripts = Scripts::new();
        let steam = scripts.path("home/.local/share/Steam");
        let library = scripts.path("a library");
        let elsewhere = scripts.path("data/Steam");

        // The same one by another path, which goes first.
        fs::create_dir_all(scripts.path("home/.steam")).unwrap();
        symlink(&steam, scripts.path("home/.steam/root")).unwrap();

        for (dir, names) in [
            (
                steam.join("steamapps/common"),
                &[
                    "Proton 9.0 (Beta)",
                    "Proton 9.0",
                    "Proton 10.0",
                    "Proton - Experimental",
                    "Proton Hotfix",
                    "Not Proton",
                ][..],
            ),
            (
                library.join("steamapps/common"),
                &["Proton 10.0", "Proton - Experimental"],
            ),
            (
                steam.join("compatibilitytools.d"),
                &[
                    "GE-Proton9-27",
                    "GE-Proton10-4",
                    "GE-Proton10-34",
                    "Proton 11.0",
                    ".hidden",
                ],
            ),
            (library.join("compatibilitytools.d"), &["Other"]),
            (
                scripts.path("system/compatibilitytools.d"),
                &["GE-Proton10-4", "proton-cachyos"],
            ),
            (
                elsewhere.join("steamapps/common"),
                &["Proton 8.0", "Proton 10.0"],
            ),
        ] {
            for name in names {
                fake_script(&dir.join(name).join("proton"), "echo \"$0\"\n");
            }
        }

        // Neither of these is one.
        fs::create_dir_all(steam.join("steamapps/common/Proton EasyAntiCheat Runtime")).unwrap();
        fs::create_dir_all(steam.join("compatibilitytools.d/Proton-x/proton")).unwrap();

        let latest = steam.join("compatibilitytools.d/Latest");
        symlink("GE-Proton10-34", latest).unwrap();

        let libraries = [&steam, &library, &scripts.path("not mounted")]
            .map(|path| format!("\t\t\"path\"\t\t\"{}\"\n", path.display()))
            .concat();
        fs::write(steam.join("steamapps/libraryfolders.vdf"), libraries).unwrap();

        fake_script(&scripts.path("bin/wine"), "echo \"$0\"\n");

        let check = |vars: &[(&str, &Path)]| {
            let mut env = Env::default();
            env.home = Some(scripts.path("home"));
            env.set("PATH", scripts.path("bin"));
            let mut command = scripts.command(true);

            for (name, value) in vars {
                env.set(*name, *value);
                command.env(name, value);

                if *name == "HOME" {
                    env.home = None;
                }
            }

            let mut dirs = Dirs::new(&env, &Config::default()).unwrap();
            dirs.system_steam = scripts.path("system");

            let wines = Wines::find(&Real.into(), &env, &dirs, vec![], None);

            let listed = wines.list.iter().map(|wine| {
                assert!(!wine.missing);
                (wine.path.clone(), wine.default)
            });

            let output = command.output().unwrap();
            let output = String::from_utf8(output.stdout).unwrap();
            let used = output.lines().next().map(PathBuf::from);

            // This goes for what is chosen as well.
            for chosen in [None, Some(Runner::Wine), Some(Runner::Proton)] {
                let mut command = scripts.command_with(true, chosen.as_ref(), &scripts.prefix());
                let vars = vars.iter().filter(|(name, _)| *name != "STUVA_WINE");
                let output = command.envs(vars.copied()).output().unwrap();
                let output = String::from_utf8(output.stdout).unwrap();
                let used = wines.used(&Real.into(), chosen);

                match output.lines().next() {
                    Some(path) => assert!(used.describe().ends_with(&format!(" ({path})"))),
                    None => assert!(used.missing().is_some(), "{used:?}"),
                }
            }

            (listed.collect::<Vec<_>>(), used)
        };

        let data = scripts.path("data");
        let wine = scripts.path("bin/wine");
        let proton = library.join("steamapps/common/Proton 10.0/proton");

        let is_used = |vars: &[(&str, &Path)]| {
            let (listed, used) = check(vars);
            let default = listed.iter().filter(|(_, default)| *default);
            let default = default.map(|(path, _)| path.clone()).collect::<Vec<_>>();
            assert_eq!(default, used.into_iter().collect::<Vec<_>>(), "{vars:?}");
            default
        };

        assert_eq!(is_used(&[]), [wine.as_path()]);
        assert_eq!(is_used(&[("STUVA_WINE", Path::new("wine"))]), [wine]);
        assert_eq!(is_used(&[("STUVA_WINE", &proton)]), [proton]);
        let newest = is_used(&[("STUVA_WINE", Path::new("proton"))]);
        assert!(newest[0].ends_with("Proton 10.0/proton"), "{newest:?}");
        assert!(is_used(&[("STUVA_WINE", Path::new("/missing/wine"))]).is_empty());
        assert!(is_used(&[("STUVA_WINE", Path::new("missing"))]).is_empty());

        // Nothing is looked for in the root without a home directory.
        let homeless = [
            ("HOME", Path::new("")),
            ("XDG_DATA_HOME", &data),
            ("XDG_CACHE_HOME", &data),
            ("XDG_CONFIG_HOME", &data),
            ("STUVA_WINE", Path::new("proton")),
        ];
        let newest = is_used(&homeless);
        assert!(newest[0].starts_with(&data), "{newest:?}");

        // Remove what is used until there is nothing left.
        let uses_all = |vars: &[(&str, &Path)]| {
            let (expected, _) = check(vars);

            for (n, (path, _)) in expected.iter().enumerate() {
                let (listed, used) = check(vars);
                assert_eq!(used.as_ref(), Some(path));

                let left = expected[n..].iter().map(|(path, _)| path);
                assert!(listed.iter().map(|(path, _)| path).eq(left), "{listed:#?}");

                fs::remove_file(path.canonicalize().unwrap()).unwrap();
            }

            assert_eq!(check(vars), (vec![], None));
            expected.len()
        };

        // Wine, what is in Steam and its other library, and that of the system.
        assert_eq!(uses_all(&[]), 1 + 5 + 2 + 4 + 1 + 2);

        // Only looked at if there is nothing in the home directory.
        fs::remove_dir_all(scripts.path("home")).unwrap();
        assert_eq!(uses_all(&[("XDG_DATA_HOME", Path::new("data"))]), 0);
        assert_eq!(uses_all(&[("XDG_DATA_HOME", &data)]), 2);
    }

    #[test]
    fn uses_its_own_prefix() {
        let scripts = Scripts::new();
        let prefix = scripts.prefix();
        let chosen = scripts.path("chosen/by me");

        let wine = scripts.path("wine");
        fake(&wine, "$WINEPREFIX:");
        let proton = scripts.path("proton");
        fake_proton(&proton, "proton");

        for (program, own) in [(&wine, &prefix.wine), (&proton, &prefix.proton)] {
            for graphical in [true, false] {
                assert!(!own.exists() || !graphical);
                let output = scripts.run(graphical, program.to_str());
                assert!(output.contains(&format!("{}", own.display())), "{output}");
                assert!(own.is_dir());

                let output = scripts.run_with(graphical, program.to_str(), Some(&chosen));
                assert!(
                    output.contains(&format!("{}", chosen.display())),
                    "{output}"
                );
                assert!(chosen.is_dir());
            }
        }

        assert!(!scripts.path("other").exists());
    }

    #[test]
    fn uses_what_was_chosen() {
        let scripts = Scripts::new();
        let own = scripts.prefix();
        let mine = scripts.path("it's `mine`/$HOME");
        let chosen = scripts.prefix().chosen(Some(&mine));

        let wine = scripts.path("bin/wine");
        let proton = scripts.path("system/compatibilitytools.d/A-Proton/proton");
        let other_wine = scripts.path("it's a `wine`\\n $HOME/wine");
        let other_proton = scripts.path("other/proton");

        let reset = || {
            fake(&wine, "wine: $WINEPREFIX");
            fake(&other_wine, "other wine: $WINEPREFIX");
            fake_proton(&proton, "proton");
            fake_proton(&other_proton, "other proton");
        };

        let at = |path: &Path| Runner::from_text(path.to_str().unwrap()).unwrap();

        let run = |runner: &Runner, prefix: &Prefix, vars: &[(&str, &str)]| {
            let mut command = scripts.command_with(true, Some(runner), prefix);
            let output = command.envs(vars.iter().copied()).output().unwrap();
            let stdout = String::from_utf8(output.stdout).unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.success(), stderr.is_empty(), "{stderr}");
            assert!(stdout.is_empty() != stderr.is_empty(), "{stdout}{stderr}");
            (output.status.code(), stdout + &stderr)
        };

        let missing = "there is nothing there that can be run";

        for (runner, path, name, reason) in [
            (Runner::Wine, &wine, "wine", "there is none in your PATH"),
            (Runner::Proton, &proton, "proton", "there is none in Steam"),
            (at(&other_wine), &other_wine, "other wine", missing),
            (at(&other_proton), &other_proton, "other proton", missing),
        ] {
            reset();

            let own = if name.ends_with("wine") {
                &own.wine
            } else {
                &own.proton
            };

            for (prefix, expected) in [(scripts.prefix(), own), (chosen.clone(), &mine)] {
                let (_, output) = run(&runner, &prefix, &[]);
                let expected = format!("{name}: {} ", expected.display());
                assert!(output.starts_with(&expected), "{output}");
            }

            // Both can be tried once.
            let once = scripts.path("once");
            let once = once.to_str().unwrap();
            let vars = [("STUVA_WINE", "wine"), ("STUVA_PREFIX", once)];
            let (_, output) = run(&runner, &chosen, &vars);
            assert!(output.starts_with(&format!("wine: {once} ")), "{output}");
            let (_, output) = run(&runner, &chosen, &[("STUVA_WINE", "proton")]);
            assert!(output.starts_with("proton: "), "{output}");

            // Nothing else is used, even though there is.
            fs::remove_file(path).unwrap();
            let before = fs::read_dir(scripts.dir.path()).unwrap().count();
            let (code, output) = run(&runner, &scripts.prefix(), &[]);
            assert_eq!(code, Some(127));

            let expected = format!(
                ": {} was chosen to run this with, but {reason}; choose another one with `stuva entry edit 'it'\\''s b' --wine <wine|proton|NAME|PATH>`\n",
                runner.as_str()
            );
            assert!(output.ends_with(&expected), "{output}");
            assert_eq!(output.lines().count(), 1);
            assert_eq!(fs::read_dir(scripts.dir.path()).unwrap().count(), before);
        }

        // Neither is something which is there but can't be run.
        reset();
        fs::set_permissions(&other_wine, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(run(&at(&other_wine), &own, &[]).1.contains(missing));
        assert!(run(&at(scripts.dir.path()), &own, &[]).1.contains(missing));
    }

    #[test]
    fn tells_scripts_which_prefix_to_use() {
        let scripts = Scripts::new();
        let prefix = scripts.prefix();
        let chosen = scripts.path("chosen/by me");

        let target = scripts.dirs().current("a").join("it's/run.sh");
        fake(&target, "$0 $WINEPREFIX:");

        let path = scripts.path("script");
        let dirs = scripts.dirs();
        let filesystem = Real.into();
        let links = Links::new(&filesystem, &dirs);
        let finder = Finder::new(&links, &path);
        let (text, _) =
            super::wine_wrapper(finder, "a", &target, &prefix, &BTreeMap::new()).unwrap();
        assert!(text.contains("\n# stuva-package: a\n"), "{text}");
        fs::write(&path, text).unwrap();

        for (own, expected) in [(None, &prefix.scripts), (Some(&chosen), &chosen)] {
            let mut command = Command::new("/bin/sh");
            command
                .arg(&path)
                .args(["1 2", "3"])
                .env_clear()
                .env("PATH", scripts.path("bin"))
                .env("WINEPREFIX", scripts.path("other"));

            if let Some(own) = own {
                command.env("STUVA_PREFIX", own);
            }

            let output = command.output().unwrap();
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{} {}: 1 2 3\n", target.display(), expected.display())
            );
            assert!(expected.is_dir());
        }

        assert!(!scripts.path("other").exists());
    }

    #[test]
    fn sets_up_proton_for_terminals() {
        let scripts = Scripts::new();
        let prefix = scripts.prefix().proton;

        let [a, b] = ["a", "b"].map(|name| {
            let path = scripts.path(name).join("proton");
            fake_proton(&path, name);
            path
        });

        let run = |proton: &Path| {
            let name = proton.parent().unwrap().file_name().unwrap();

            // What is written while setting up is not from the program.
            assert_eq!(
                scripts.run(false, proton.to_str()),
                format!(
                    "{}: {} runinprefix {} 1 2 3\n",
                    name.display(),
                    prefix.display(),
                    scripts.program().display()
                )
            );

            let setups = fs::read_to_string(prefix.join("setups")).unwrap();
            assert!(setups.lines().all(|line| line == "getcompatpath"));
            setups.lines().count()
        };

        // Only when it has not been done by the same one.
        assert_eq!([run(&a), run(&a)], [1, 1]);
        assert_eq!([run(&b), run(&b)], [2, 2]);

        // Updated since.
        set_modified(&b, SystemTime::now() + Duration::from_secs(60));
        assert_eq!(run(&b), 3);
    }

    /// For when nothing that a desktop entry names is in the package.
    fn nowhere(_: &str, _: &str) -> Option<PathBuf> {
        None
    }

    #[test]
    fn files_in_desktop_entries() {
        let program = |name: &str| (name == "a").then_some(Path::new("/h/a"));

        let packaged = |key: &str, value: &str| {
            let found = matches!(
                (key, value),
                ("Icon", "a" | "/opt/a/a.png") | ("Path", "/opt/a")
            );
            found.then(|| PathBuf::from(format!("/p/{}", value.trim_start_matches('/'))))
        };

        let text = "[Desktop Entry]\nIcon=/opt/a/a.png\nPath=/opt/a\nExec=a\n[Desktop Action x]\nIcon=a\nExec=a\n[Desktop Action y]\nIcon=b\nPath=/b\nExec=a\n";
        let expected = "# stuva-package: p\n[Desktop Entry]\nIcon=/p/opt/a/a.png\nPath=/p/opt/a\nExec=/h/a\n[Desktop Action x]\nIcon=/p/a\nExec=/h/a\n[Desktop Action y]\nIcon=b\nPath=/b\nExec=/h/a\n";

        let out = desktop("p", text, &program, &packaged, Shown::default()).unwrap();
        assert_eq!(out.as_deref(), Some(expected));

        // What the user has chosen goes first.
        let shown = Shown {
            icon: Some(Path::new("/h/i.png")),
            ..Shown::default()
        };
        let out = desktop("p", text, &program, &packaged, shown).unwrap();
        let expected = expected.replace("/p/opt/a/a.png", "/h/i.png");
        assert_eq!(out, Some(expected));
    }

    #[test]
    fn desktop_entries() {
        let program = |name: &str| (name == "nvim").then_some(Path::new("/h/bin/nvim"));

        let text = "[Desktop Entry]\nName=Neovim\nTryExec=nvim\nExec=/usr/bin/nvim --x %F\nDBusActivatable=true\n\n[Desktop Action new]\nExec=\"nvim\" new\n";

        assert_eq!(
            desktop("nvim", text, &program, &nowhere, Shown::default())
                .unwrap()
                .as_deref(),
            Some(
                "# stuva-package: nvim\n[Desktop Entry]\nName=Neovim\nTryExec=/h/bin/nvim\nExec=/h/bin/nvim --x %F\n\n[Desktop Action new]\nExec=/h/bin/nvim new\n"
            )
        );

        for text in [
            "[Desktop Entry]\nExec=other\n",
            "[Desktop Entry]\nName=a\n",
            "[Other]\nExec=nvim\n",
        ] {
            let out = desktop("nvim", text, &program, &nowhere, Shown::default()).unwrap();
            assert_eq!(out, None, "{text}");
        }
    }

    #[test]
    fn text_in_desktop_entries() {
        let program = |name: &str| (name == "a").then_some(Path::new("/h/a"));
        let text = "[Desktop Entry]\nName=A\nName[sv]=Ä\nGenericName=B\nComment=C\nComment[sv]=D\nExec=a\n[Desktop Action x]\nName=X\nExec=a x\n";

        for (title, expected) in [
            ("It's \"100%\"", "It's \"100%\""),
            (r"C:\new", r"C:\\new"),
            ("a\nExec=b\r\n[c]", r"a\nExec=b\r\n[c]"),
        ] {
            let shown = Shown {
                title: Some(title),
                description: Some(title),
                icon: None,
            };

            let text = desktop("p", text, &program, &nowhere, shown);
            let text = text.unwrap().unwrap();
            let [title_shown, description, icon] = shown_in_menu(&text);
            assert_eq!(title_shown.as_deref(), Some(title));
            assert_eq!(description.as_deref(), Some(title));
            assert_eq!(icon, None);
            assert_eq!(
                text,
                format!(
                    "# stuva-package: p\n[Desktop Entry]\nName={expected}\nComment={expected}\nGenericName=B\nExec=/h/a\n[Desktop Action x]\nName=X\nExec=/h/a x\n"
                )
            );

            let icon = Path::new("/h/i");
            let description = Some(title);
            let text = launcher("p", title, description, Path::new("/h/a"), icon, None).unwrap();
            assert_eq!(
                text,
                format!(
                    "# stuva-package: p\n[Desktop Entry]\nType=Application\nName={expected}\nComment={expected}\nExec=/h/a\nIcon=/h/i\n"
                )
            );
        }
    }

    #[test]
    fn icons_in_desktop_entries() {
        let program = |name: &str| (name == "a").then_some(Path::new("/h/a"));
        let action = "[Desktop Action x]\nIcon=c\nExec=a x\n";
        let with = |icon: &str| format!("[Desktop Entry]\n{icon}IconX=d\nExec=a\n{action}");

        for (icon, expected) in [
            ("Icon=a\nIcon[sv]=b\n", true),
            ("Icon = /x/a.png\n", true),
            ("Icon=\n", false),
            ("", false),
        ] {
            let text = with(icon);
            assert_eq!(has_icon(&text), expected, "{text}");

            let shown = Shown {
                icon: Some(Path::new("/h/i\nExec=b.png")),
                ..Shown::default()
            };
            let out = desktop("p", &text, &program, &nowhere, shown);
            let out = out.unwrap().unwrap();
            let expected = with("Icon=/h/i\\nExec=b.png\n").replace("Exec=a", "Exec=/h/a");
            assert_eq!(out, format!("# stuva-package: p\n{expected}"));
        }
    }

    #[test]
    fn what_desktop_entries_run() {
        let text = "[Desktop Action x]\nExec=/usr/bin/b x\n[Desktop Entry]\nTryExec=c\nExec=\"/opt/x y/a\" %U\n";
        assert_eq!(commands(text), ["a", "b", "c"]);

        for text in ["", "[Desktop Entry]\nName=a\n", "[Other]\nExec=a\n"] {
            assert!(commands(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn launchers() {
        let text = launcher(
            "a",
            r"A \ B",
            None,
            Path::new("/h/my bin/a"),
            Path::new("/h/a.png"),
            Some(Path::new("/p/a/1.0/A.exe")),
        );

        assert_eq!(
            text.unwrap(),
            "# stuva-package: a\n[Desktop Entry]\nType=Application\nName=A \\\\ B\nExec=\"/h/my bin/a\"\nIcon=/h/a.png\nPath=/p/a/1.0\nStartupWMClass=a.exe\n"
        );

        // Names in archives can have line breaks in them.
        let text = launcher(
            "a",
            "A",
            None,
            Path::new("/h/a\nExec=b"),
            Path::new("/h/a\nExec=b.png"),
            Some(Path::new("/p/a\r\nExec=b/A\nExec=b.exe")),
        )
        .unwrap();

        assert_eq!(text.lines().filter(|l| l.starts_with("Exec=")).count(), 1);
        assert!(text.contains("\nExec=\"/h/a\\nExec=b\"\n"), "{text}");
        assert!(text.contains("\nPath=/p/a\\r\\nExec=b\n"), "{text}");
    }

    #[test]
    fn exec_quoting() {
        assert_eq!(quote_exec("/a/b-1.0"), "/a/b-1.0");
        assert_eq!(quote_exec("/a b/100%"), "\"/a b/100%%\"");
        assert_eq!(quote_exec("/a$b"), r#""/a\\$b""#);
    }

    #[test]
    fn sets_environment_variables() {
        let scripts = Scripts::new();
        let prefix = scripts.prefix();
        let dirs = scripts.dirs();

        let env = BTreeMap::from([
            (String::from("EMPTY"), String::new()),
            (
                String::from("FOO"),
                String::from("a 'b' \"c\" $HOME `id`=1"),
            ),
            (String::from("stuva_program"), String::from("user-prog")),
            (String::from("program"), String::from("user-program")),
            (String::from("wine"), String::from("user-wine")),
        ]);

        let dump = concat!(
            "printf 'EMPTY=%s|FOO=%s|SP=%s|P=%s|W=%s|ARGS=%s\\n' ",
            "\"$EMPTY\" \"$FOO\" \"$stuva_program\" \"$program\" \"$wine\" \"$*\"\n"
        );

        let expected_line = "EMPTY=|FOO=a 'b' \"c\" $HOME `id`=1|SP=user-prog|P=user-program|W=user-wine|ARGS=1 2 3\n";

        // 1. Wrapper script
        let target = scripts.dirs().current("a").join("it's/bin");
        fake_script(&target, dump);
        let path = scripts.path("wrap");
        let filesystem = Real.into();
        let links = Links::new(&filesystem, &dirs);
        let (text, finds) = super::wrapper(Finder::new(&links, &path), "a", &target, &env).unwrap();
        assert!(finds.is_same(&links, &path, &text));
        fs::write(&path, &text).unwrap();

        let output = Command::new("/bin/sh")
            .arg(&path)
            .args(["1 2", "3"])
            .env_clear()
            .env("PATH", scripts.path("bin"))
            .env("FOO", "inherited")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected_line);

        // 2. Wine wrapper script
        let target = scripts.dirs().current("a").join("it's/run.sh");
        fake_script(&target, &format!("printf 'WP=%s|' \"$WINEPREFIX\"\n{dump}"));
        let path = scripts.path("wine-wrap");
        let (text, finds) =
            super::wine_wrapper(Finder::new(&links, &path), "a", &target, &prefix, &env).unwrap();
        assert!(finds.is_same(&links, &path, &text));
        fs::write(&path, &text).unwrap();

        let output = Command::new("/bin/sh")
            .arg(&path)
            .args(["1 2", "3"])
            .env_clear()
            .env("PATH", scripts.path("bin"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("WP={}|{expected_line}", prefix.scripts.display())
        );

        // 3. Wine script (plain Wine + Proton graphical + Proton terminal)
        let wine_bin = scripts.path("fake-wine/wine");
        fake_script(
            &wine_bin,
            &format!("printf 'WP=%s|' \"$WINEPREFIX\"\n{dump}"),
        );
        let proton_bin = scripts.path("fake-proton/proton");
        fake_script(
            &proton_bin,
            &format!(
                concat!(
                    "if [ \"$1\" = getcompatpath ]; then\n",
                    "    echo \"${{0%/proton}}/files/lib/\" > \"$STEAM_COMPAT_DATA_PATH/config_info\"\n",
                    "    echo 1 > \"$STEAM_COMPAT_DATA_PATH/version\"\n",
                    "    exit 0\n",
                    "fi\n",
                    "printf 'MODE=%s|SCDP=%s|' \"$1\" \"$STEAM_COMPAT_DATA_PATH\"\n",
                    "shift\n",
                    "{dump}"
                ),
                dump = dump
            ),
        );
        set_modified(&proton_bin, SystemTime::UNIX_EPOCH);

        for (graphical, runner_path, prefix_tag) in [
            (true, &wine_bin, format!("WP={}|", prefix.wine.display())),
            (
                true,
                &proton_bin,
                format!("MODE=run|SCDP={}|", prefix.proton.display()),
            ),
            (
                false,
                &proton_bin,
                format!("MODE=runinprefix|SCDP={}|", prefix.proton.display()),
            ),
        ] {
            let chosen = Runner::Path(runner_path.to_str().unwrap().to_owned());
            let with = With {
                command: "app",
                chosen: Some(&chosen),
                default: None,
                prefix: &prefix,
                env: &env,
            };
            let path = scripts.path("wine-script");
            let (text, finds) = super::wine(
                Finder::new(&links, &path),
                "a",
                &scripts.program(),
                graphical,
                &with,
            )
            .unwrap();
            assert!(finds.is_same(&links, &path, &text));
            fs::write(&path, &text).unwrap();

            let output = Command::new("/bin/sh")
                .arg(&path)
                .args(["1 2", "3"])
                .env_clear()
                .env("HOME", scripts.path("home"))
                .env("PATH", scripts.path("bin"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let prog = scripts.program();
            let expected =
                expected_line.replace("ARGS=1 2 3", &format!("ARGS={} 1 2 3", prog.display()));
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{prefix_tag}{expected}")
            );
        }
    }
}
