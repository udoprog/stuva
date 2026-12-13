//! What the user has told that files are, and what follows from it.
//!
//! This belongs to a package, so what it is about can be in some versions and
//! not in others. It is first [resolved][Classified::resolve] for the files of
//! an install, and then [applied][Resolved::apply] to what a strategy
//! planned for it. That is done each time that something is exposed, and
//! everything that is decided later goes by what comes out of it.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use relative_path::{RelativePath, RelativePathBuf};
use serde::{Deserialize, Serialize};

use super::{Kind, PLANNED};
use crate::entry::{Choices, Look, Program, Target};
use crate::error::Result;
use crate::icon::find::{Pictures, is_image};
use crate::kept::Matcher;
use crate::strategy::{Area, Link, LinkKind, Plan, command, extras};

/// More than anything that stuva comes up with on its own, for what the user
/// has not given a priority.
pub const FIRST: u32 = 2_000_000;

/// What the user has told that something is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classification {
    /// A path or a pattern, which is about everything inside of it if that is a
    /// directory.
    pub path: String,
    #[serde(rename = "as")]
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
}

impl Classification {
    /// The priority to compare to that of others.
    pub fn rank(&self) -> u32 {
        self.priority.unwrap_or(FIRST)
    }

    /// Describe it without what it is about.
    pub fn describe(&self) -> String {
        match self.priority {
            Some(priority) => format!("{} with priority {priority}", self.kind.as_str()),
            None => self.kind.as_str().to_owned(),
        }
    }
}

/// Everything that the user has classified in a package, with one for each path
/// or pattern.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Classified {
    all: Vec<Classification>,
}

impl Classified {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Classification> {
        self.all.iter()
    }

    /// What has been decided for exactly this path or pattern.
    pub fn get(&self, path: &str) -> Option<&Classification> {
        self.all.iter().find(|c| c.path == path)
    }

    /// Replace what has been decided for the same path or pattern.
    pub fn insert(&mut self, classification: Classification) {
        self.remove(&classification.path);
        self.all.push(classification);
        self.all.sort_by(|a, b| a.path.cmp(&b.path));
    }

    pub fn remove(&mut self, path: &str) {
        self.all.retain(|c| c.path != path);
    }

    /// Determine which of the files in an install it is about. The closest one
    /// is used for each, like for what is kept, and then the highest priority.
    pub fn resolve<'a>(&self, files: impl IntoIterator<Item = &'a RelativePath>) -> Resolved {
        if self.is_empty() {
            return Resolved::default();
        }

        let all = self
            .all
            .iter()
            .map(|c| (Matcher::new(&c.path), c))
            .collect::<Vec<_>>();

        let mut out = Resolved::default();
        let mut matched = BTreeSet::new();

        for path in files {
            let found = all.iter().filter_map(|(matcher, c)| {
                let closeness = matcher.closeness(path.as_str())?;
                matched.insert(c.path.as_str());
                Some(((closeness, c.rank(), Reverse(&c.path)), *c))
            });

            if let Some((_, c)) = found.max_by(|(a, _), (b, _)| a.cmp(b)) {
                out.files.insert(path.to_owned(), c.clone());
            }
        }

        let missing = self.all.iter().filter(|c| !matched.contains(&*c.path));
        out.missing = missing.cloned().collect();
        out
    }
}

/// What the user has told about the files in an install.
#[derive(Debug, Default)]
pub struct Resolved {
    pub files: BTreeMap<RelativePathBuf, Classification>,
    /// What is not about any of them.
    missing: Vec<Classification>,
}

/// Something that can be exposed, unless something else is in its place.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub link: Link,
    pub priority: u32,
    /// Whether the user is the one who said so.
    pub chosen: bool,
}

/// What an install exposes on its own, once the user has told what is in it.
#[derive(Debug, Default)]
pub struct Applied {
    /// One thing for each place, which is the one with the highest priority.
    pub links: Vec<Link>,
    /// Everything that those were picked from.
    pub candidates: Vec<Candidate>,
    pub pictures: Pictures,
    pub unused: Vec<Unused>,
}

/// Something that makes no difference to an install.
#[derive(Debug, Clone)]
pub struct Unused {
    pub classification: Classification,
    pub reason: String,
    /// Whether there is nothing that it is about, rather than that being
    /// something else.
    pub missing: bool,
}

impl Resolved {
    /// Apply it to what has been planned for the same install.
    pub fn apply(&self, target: &Target<'_>, look: Look<'_>) -> Result<Applied> {
        let mut out = Applied {
            pictures: Pictures {
                heuristics: target.heuristics.clone(),
                ..Pictures::default()
            },
            ..Applied::default()
        };

        let mut generated = Vec::new();
        let mut placed = BTreeSet::new();

        for link in target.planned {
            let Some(kind) = Kind::of(link) else {
                // These are for a program, which has to still be there.
                if link.program().is_some() {
                    generated.push(link);
                    continue;
                }

                if !self.is_replaced(&link.source) {
                    out.candidates.push(Candidate::automatic(link));
                }

                continue;
            };

            match self.files.get(&link.source) {
                Some(c) if c.kind == kind => {
                    placed.insert(&link.source);

                    out.candidates.push(Candidate {
                        link: link.clone(),
                        priority: c.rank(),
                        chosen: true,
                    });
                }
                _ if self.is_replaced(&link.source) => {}
                _ => out.candidates.push(Candidate::automatic(link)),
            }
        }

        let mut launch = Vec::new();
        // Those that are of use, and why others are not.
        let mut used = BTreeSet::new();
        let mut reasons = BTreeMap::new();

        for (path, c) in &self.files {
            let result = match c.kind {
                Kind::None => {
                    out.pictures.none.insert(path.clone());
                    Ok(())
                }
                _ if placed.contains(path) => Ok(()),
                Kind::Icon if !is_image(path) => {
                    Err(format!("{path} is not called .png, .svg or .ico"))
                }
                Kind::Icon => {
                    out.pictures.icons.insert(path.clone(), c.rank());
                    Ok(())
                }
                kind => place(target, kind, path, look)?.map(|program| {
                    if program.launch && !target.heuristics.is_installer(program.link.dest.as_str())
                    {
                        launch.push(program.link.clone());
                    }

                    out.candidates.push(Candidate {
                        link: program.link,
                        priority: c.rank(),
                        chosen: true,
                    });
                }),
            };

            match result {
                Ok(()) => {
                    used.insert(&c.path);
                }
                Err(reason) => {
                    reasons.entry(&c.path).or_insert((c, reason));
                }
            }
        }

        out.links = pick(&out.candidates);

        let runs = |name: &str, source: &RelativePath| {
            let mut links = out.links.iter();
            links.any(|l| l.area == Area::Bin && l.dest == name && l.source == source)
        };

        generated.retain(|link| link.program().is_some_and(|name| runs(name, &link.source)));
        launch.retain(|link| runs(link.dest.as_str(), &link.source));

        let mut plan = Plan {
            links: std::mem::take(&mut out.links),
            ..Plan::default()
        };

        plan.links.extend(generated.into_iter().cloned());
        launch.iter().for_each(|link| plan.launch(link));
        out.links = plan.links;

        out.unused = reasons
            .into_iter()
            .filter(|(path, _)| !used.contains(path))
            .map(|(_, (c, reason))| Unused {
                classification: c.clone(),
                reason,
                missing: false,
            })
            .collect();

        let missing = self.missing.iter().map(|c| Unused {
            classification: c.clone(),
            reason: format!("there is nothing at {}", c.path),
            missing: true,
        });

        out.unused.extend(missing);
        out.unused
            .sort_by(|a, b| a.classification.path.cmp(&b.classification.path));
        Ok(out)
    }

    /// Whether what stuva came up with for a file is not used. What is in the
    /// menu is apart from how else a file is exposed, so being an icon does not
    /// change that.
    pub fn is_replaced(&self, path: &RelativePath) -> bool {
        self.files.get(path).is_some_and(|c| c.kind != Kind::Icon)
    }
}

impl Candidate {
    fn automatic(link: &Link) -> Self {
        Self {
            link: link.clone(),
            priority: PLANNED,
            chosen: false,
        }
    }
}

/// Pick what to have in each place.
fn pick(candidates: &[Candidate]) -> Vec<Link> {
    let place = |c: &'_ Candidate| (c.link.area, c.link.dest.clone());
    let rank = |c: &'_ Candidate| (c.priority, c.chosen, Reverse(c.link.source.clone()));
    let mut best = BTreeMap::new();

    for candidate in candidates {
        let rank = rank(candidate);
        let entry = best.entry(place(candidate)).or_insert_with(|| rank.clone());

        if *entry < rank {
            *entry = rank;
        }
    }

    candidates
        .iter()
        .filter(|c| best.get(&place(c)) == Some(&rank(c)))
        .map(|c| c.link.clone())
        .collect()
}

/// Determine how to expose a file as something else than an icon, or else why
/// that can't be done.
fn place(
    target: &Target<'_>,
    kind: Kind,
    path: &RelativePath,
    look: Look<'_>,
) -> Result<Result<Program, String>> {
    let file = look(path)?;

    if kind == Kind::Entry {
        let Some(name) = command(path, target.name) else {
            return Ok(Err(format!("{path} has no name to run it by")));
        };

        return Ok(target.program(&name, path, &Choices::default(), file));
    }

    let Some(file) = file else {
        return Ok(Err(format!("there is no file at {path}")));
    };

    let (dest, expected) = match kind {
        Kind::Desktop => (
            path.file_name()
                .filter(|_| !file.runs.is_empty())
                .map(|name| RelativePath::new("applications").join(name)),
            "is not a desktop entry which runs something",
        ),
        Kind::Theme => (
            extras::theme(path),
            "is not called .png or .svg, which icons in a theme are",
        ),
        Kind::Man => (
            extras::man(path),
            "is not called something that ends with a section, like `tool.1`",
        ),
        Kind::Completion => (
            target
                .heuristics
                .named_completion(path)
                .map(|(_, dest)| dest),
            "does not tell which shell it is for, like `tool.bash`, `tool.fish` and `_tool` do",
        ),
        Kind::Entry | Kind::Icon | Kind::None => (None, "is not exposed"),
    };

    Ok(match dest {
        Some(dest) => Ok(Program {
            link: Link {
                area: Area::Data,
                dest,
                source: path.to_owned(),
                kind: match kind {
                    Kind::Desktop => LinkKind::Desktop,
                    _ => LinkKind::Symlink,
                },
            },
            desktop: None,
            launch: false,
        }),
        None => Err(format!("{path} {expected}")),
    })
}
