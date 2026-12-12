# Recipes

Most projects can be installed by looking at [how their archive is
laid out](strategies.md). Some have a layout that does not tell what to do with
it, such as a program for Windows that comes with its own scripts to run it on
Linux. A recipe fills in what is missing.

A recipe is for a *kind* of project and never names a specific one. It says what
the files of such a project are called, and stuva uses it for whatever has files
like that. There are none built into stuva yet, but you can write your own.

## Writing one

Recipes are TOML files in `~/.config/stuva/recipes`, named after the recipe.
This one could be `wine-scripts.toml`:

```toml
description = "Program for Windows with its own scripts for Linux"
notes = "Run {name}-setup once before the first start."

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
  It can be left out.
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
```

With no one to ask, nothing is installed and the recipes are listed instead. Use
`--recipe` to answer up front, or to change your mind later:

```sh
stuva install ./game-1.2.zip --recipe wine-scripts

# Do not use any
stuva install ./game-1.2.zip --recipe none
```

What you choose is remembered for the project until you remove it, and is used
when it is updated or installed again. `stuva info` shows it. If there is only
one recipe that matches it is used without being remembered, so changing or
removing the recipe has an effect the next time.

## What goes first

What you ask for goes before what a recipe says, so `--asset` still decides what
to download, and you are still asked about [programs for Windows](windows.md)
unless the recipe exposes something that runs without Wine.

If the latest release only has some of the files that a recipe looks for, and an
earlier one has all of them, the earlier one is installed. Updates skip such a
release in the same way.

If a recipe that you have chosen no longer matches, or one of the programs in a
recipe is missing, nothing is changed and you are told what is missing.
