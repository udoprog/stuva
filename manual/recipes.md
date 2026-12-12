# Recipes

Most projects can be installed by looking at [how their archive is
laid out](strategies.md). Some have a layout that does not tell what to do with
it, such as a program for Windows that comes with its own scripts to run it on
Linux. A recipe fills in what is missing.

A recipe is for a *kind* of project and never names a specific one. It says what
the files of such a project are called, and stuva uses it for whatever has files
like that. You can also write your own.

## Those which are built in

* `windows-launcher` is for a program for Windows that has a launcher and comes
  with shaders to replace others: `*-launcher.exe` and `shader-replace/*.dxil`.
  Such programs save next to themselves, so it keeps their settings, mods, saves
  and what the launcher downloads [from one version to the
  next](files.md#what-recipes-keep).
* `wine-scripts` is for a program for Windows that comes with its own scripts to
  run it on Linux: `linux/setup.sh`, which is run once, and `linux/run.sh`. They
  are exposed as `<name>-setup` and `<name>`. If a release has both a
  `-linux-FULL.zip` and a `-linux-UPDATE.zip`, the full one is installed. The
  scripts choose what to run the program with, while stuva gives them [a Wine
  prefix](windows.md#projects-with-their-own-scripts).

## Writing one

Recipes are TOML files in `~/.config/stuva/recipes`, named after the recipe. One
with the same name as one that is built in replaces it. This is
`wine-scripts.toml`:

```toml
description = "Program for Windows with its own scripts for Linux"
notes = "Run {name}-setup once before the first start."
platform = "linux"
wine_prefix = true

[release]
detect = ["*-linux-FULL.zip", "*-linux-UPDATE.zip"]
asset = "*-linux-FULL.zip"

[archive]
detect = ["linux/run.sh", "linux/setup.sh", "bin/*.exe"]

[programs]
"{name}" = "linux/run.sh"
"{name}-setup" = "linux/setup.sh"
```

* `description` tells you what it is for when you have to choose.
* `notes` is shown once something has been installed, with one note on each line.
  Updates only show it if it has changed. It can be left out.
* `platform` is what the programs that it exposes run on, written like for
  `--platform`. The recipe does not match when installing for anything else. It
  can be left out if they run anywhere.
* `wine_prefix` is for scripts that run something through Wine or Proton. With
  `true` they get a `WINEPREFIX` that belongs to the package.
* `keep` is what the programs save next to themselves, as a list of files and
  directories such as `["*.ini", "mods"]`. They are kept when switching to
  another version, [like what you have chosen to keep](files.md). Paths are
  relative in the same way as for `[archive]`, and don't depend on case. It goes
  above `[release]` and `[archive]`, and can be left out.
* `[release]` is about the files of a release on GitHub. The recipe matches if
  there is a file for every pattern in `detect`, and `asset` is the one to
  download.
* `[archive]` is about the files inside of the archive. There has to be one for
  every pattern in `detect`. If everything is in a single directory, paths are
  relative to that.
* `[programs]` is what to expose, with the path that each program has in the
  archive. If it is left out, that is worked out like it is without a recipe.

There has to be a `[release]`, an `[archive]` or both. With both, both have to
match. A file or a URL that you install is not from a release, so then only
`[archive]` counts, and a recipe without one does not match.

In patterns, `*` is anything other than a `/`, `?` is any one character, `[abc]`
is one of those, and `**` is any number of directories. `{name}` is the name of
the package, and works in `notes` and `[programs]`.

Make the patterns specific enough to not match other projects. `stuva inspect`
tells which recipes match, which one is used, and what is missing from those that
only match in part:

```text
> stuva inspect ./game-1.2.zip
game-1.2.zip
  name      game (from the name of the archive)
  version   1.2 (from the name of the archive)
  platform  not mentioned
  recipe    wine-scripts (Program for Windows with its own scripts for Linux)
  strategy  recipe

exposes:
  /home/you/.local/bin/game runs linux/run.sh
  /home/you/.local/bin/game-setup runs linux/setup.sh

notes:
  Run game-setup once before the first start.

recipes:
  wine-scripts matches, and is used
  ...
```

A recipe never runs anything. If there is a script that has to be run once,
expose it and mention it in `notes`.

## When several match

stuva asks which kind of project it is:

```text
> stuva install ./game-1.2.zip
game-1.2.zip could be more than one kind of project:
  1) run-script: Program that is started with a script
  2) wine-scripts: Program for Windows with its own scripts for Linux
  3) none of these
Which one is it? [1-3] 2
· game: using the recipe wine-scripts (Program for Windows with its own scripts for Linux)
· game: Run game-setup once before the first start.
✓ Installed game 1.2 (game, game-setup)
  recipe: default -> wine-scripts
  created script /home/you/.local/bin/game
  created script /home/you/.local/bin/game-setup
```

With no one to ask, nothing is installed and the recipes are listed instead. Use
`--recipe` to answer up front, or to change your mind later:

```sh
stuva install ./game-1.2.zip --recipe wine-scripts

# Do not use any
stuva install ./game-1.2.zip --recipe none
```

What you choose is remembered for the package until you remove it, and is used
when it is updated or installed again. `stuva info` shows it. If there is only
one recipe that matches it is used without being remembered, so changing or
removing the recipe has an effect the next time.

## What goes first

What you ask for goes before what a recipe says, so `--asset` still decides what
to download, `--platform windows` passes over recipes that are for Linux, and you are still asked about [programs for Windows](windows.md)
unless the recipe exposes something that runs without Wine. What you keep or
ignore with `stuva files` goes before what a recipe keeps.

If the latest release only has some of the files that a recipe looks for, and an
earlier one has all of them, the earlier one is installed. Updates skip such a
release in the same way.

If a recipe that you have chosen no longer matches, or one of the programs in a
recipe is missing, nothing is changed and you are told what is missing.
