# Recipes

A lot of what stuva [does with an archive](strategies.md) depends on what the
files in it are called. `chrome-sandbox` is not something that you want to run,
and `completions/rg.fish` is for `rg` in fish. What stuva knows about names like
that is in its recipes.

A recipe goes by what files are called, and applies to everything that you
install, so you can tell stuva about something once instead of [for each
package](strategies.md#what-each-file-is-for). Some of the names are of specific
programs, since nothing else tells [which capabilities a program
needs](#programs-that-need-capabilities). You can add your own recipes, and
change or disable those that are built in.

## Seeing what there is

```text
> stuva recipe ls
NAME          STATE     DESCRIPTION
capabilities  built-in  Programs that need to do some of what only root can, which you are asked about
checksums     built-in  Files in a release with the checksums of the others, which they are compared to
completions   built-in  Completions for shells, in a directory that is for them
installers    built-in  Programs that install, update or remove a project, or report crashes
internal      built-in  Programs that others start, which are of no use on their own
shared        built-in  Directories next to bin that work the same in your home directory
source-code   built-in  Files that tell that an archive has source code rather than programs
vendored      built-in  Directories with things that belong to other projects
```

Next to the name is the state that it is in:

| State | What it means |
|-|-|
| `built-in` | It is the way that it came with stuva |
| `edited` | It is built in, and you have [changed it](#changing-those-that-are-built-in) |
| `own` | You have written it |
| `disabled` | It is [not used](#disabling-them) |
| `conflict` | What you have changed [can't be combined](#conflicts) with what is built in, which is used instead |
| `broken` | There is an error in it, so it is [not used](#errors) |

`stuva recipe show internal` shows what is in one of them.

## Adding and changing them

`stuva recipe edit` opens a recipe in your editor, which is what `VISUAL` or
`EDITOR` is set to. If there is none by that name, it is added once you save it:

```sh
stuva recipe edit my-helpers
```

Nothing is added if you leave it as it was. Use `--from` with a file to have what
is in that instead, such as in a script:

```sh
stuva recipe edit my-helpers --from helpers.toml
```

What you change matters the next time that something is installed or updated. To
have it apply to a version that you already have, install it again with
`--force`. `stuva inspect` shows what would be exposed without installing
anything.

`stuva recipe rm` removes one of your own.

## What is in one

This is `internal`:

```toml
description = "Programs that others start, which are of no use on their own"

[[files]]
is = "internal"
match = [
    "chrome-sandbox",
    "chrome_crashpad_handler",
    "crashpad_handler",
    "crashpad-handler",
]
```

* `description` is what it is for, on a single line. Every recipe has to have
  one.
* `[[files]]` tells what some files are. There has to be at least one, and there
  can be as many as you want.
* `match` is a list of what they are called.
* `is` is what they are:

| `is` | What `match` is compared with | What it does |
|-|-|-|
| `internal` | The names of programs | They are not exposed |
| `installer` | The names of programs | They are not added to the menu of applications, and not exposed from packages for Windows unless they are named after the package |
| `vendored` | Files and directories, along with everything in them | Manual pages, completions and icons in there are not used |
| `source` | Files at the root of the archive | stuva tells you that it looks like source code if it can't install it |
| `completions` | Files named after a command | They are exposed if that command is |
| `shared` | Directories in an archive, next to `bin` | Everything in there is exposed in `~/.local/share` |
| `privileged` | The names of programs | You are asked whether to give them capabilities |
| `checksums` | The names of files in a release | What is downloaded is compared to the checksum in there |

In patterns, `*` is anything other than a `/`, `?` is any one character and
`[abc]` is one of those. For programs neither case nor `.exe` at the end matters.
For `checksums` case does not matter either, and for everything else it does. Something for `vendored` that has a `/` in it
is a path from the root of the archive, and otherwise it can be anywhere.

### Completions

```toml
[[files]]
is = "completions"
shell = "fish"
inside = ["completions", "complete"]
match = ["{command}.fish"]
```

* `shell` is `bash`, `fish` or `zsh`.
* `inside` is the names of directories, and the files have to be somewhere in one
  of them. It can be left out if they can be anywhere.
* `match` has `{command}` where the name of the command is, which is the only
  thing in the name that can differ. The directory that they are in can be
  included, like `bash/{command}`. If nothing comes after `{command}`, it does not
  match names with a `.` in them.

### Shared directories

```toml
[[files]]
is = "shared"
match = ["share/nushell/vendor/autoload"]
to = "nushell/vendor/autoload"
```

* `to` is where it is in `~/.local/share`. It can't be in `applications` or
  `stuva`, which stuva takes care of itself.

### Programs that need capabilities

```toml
[[files]]
is = "privileged"
match = ["sniffnet"]
capabilities = ["cap_net_raw", "cap_net_admin"]
```

* `capabilities` is what they need to do what they are for. This only is a
  recommendation: [you are asked about it](entrypoints.md#capabilities) the first
  time that you install one, with an explanation of what each of them is. What is
  in a recipe is never given to a program on its own.

### Checksums

```toml
[[files]]
is = "checksums"
algorithm = "sha256"
match = ["SHA256SUMS.txt", "{asset}.sha256"]
```

* `algorithm` is what the checksums are calculated with, which is `sha256` or
  `sha512`. Nothing in a checksum tells what it is, so this always has to be there.

* `match` is the names of files that are released along with what is downloaded.
  `{asset}` is the name of that. One with `{asset}` in it can't have any patterns.

What is in the file has to look like one of these:

```text
5b13c9a6b0df6579185e0d856c015afacced2a65d93d4817838ba18f98880a19  tool.tar.gz
SHA256 (tool.tar.gz) = 5b13c9a6b0df6579185e0d856c015afacced2a65d93d4817838ba18f98880a19
```

Or like what `Get-FileHash tool.tar.gz | Format-List` writes in PowerShell:

```text
Algorithm : SHA256
Hash      : 5B13C9A6B0DF6579185E0D856C015AFACCED2A65D93D4817838BA18F98880A19
Path      : C:\dist\tool.tar.gz
```

The checksum can also be all there is in the file, if it is named after what it is
for with `{asset}`. A file which does not have the checksum of what is downloaded is
ignored, and so are checksums that do not have the length that those of the
`algorithm` do. The same file can be in there once for each `algorithm`, if its name
does not tell which one it is.

## Changing those that are built in

They are edited the same way:

```sh
stuva recipe edit internal
```

Only what you change is stored. When a later version of stuva changes something
else in the same recipe, you get that along with your own changes.

`stuva recipe rm` removes your changes, which brings back the one that is built
in. If you have a recipe of your own and a later version of stuva comes with one
by the same name, yours is used.

### Conflicts

If both you and a later version of stuva have changed the same thing, the recipe
is in conflict. The one that is built in is then used the way that it is, and
`stuva recipe ls` tells you about it:

```text
> stuva recipe ls
NAME          STATE     DESCRIPTION
...
internal      conflict  Programs that others start, which are of no use on their own
...

internal:
  what you have changed is in conflict with what has changed in the one that is built in, which is used instead
```

Your changes are still there. Edit the recipe to deal with it, where both sides
are marked:

```text
<<<<<<< yours
    "my-sandbox",
||||||| before
    "chrome-sandbox",
=======
    "chromium-sandbox",
>>>>>>> built-in
```

Keep what you want and remove the markers. It stays in conflict for as long as
there are any left.

## Disabling them

If a recipe causes problems, you don't have to use it:

```text
> stuva recipe disable vendored
    note Disabled vendored
✓   0.0s stuva changing vendored
```

This works for those that are built in as well as for your own, and lasts until
you use `stuva recipe enable`. You can still edit it while it is disabled.

## Errors

A recipe with an error in it is not used, and has no effect on the others. You
are told when you save it, and `stuva recipe ls` and `stuva recipe show` show
what is wrong:

```text
> stuva recipe ls
NAME          STATE     DESCRIPTION
...
my-helpers    broken
...

my-helpers:
  reading the recipe: TOML parse error at line 3, column 6
    |
  3 | is = "helper"
    |      ^^^^^^^^
  unknown variant `helper`, expected one of `internal`, `installer`, `vendored`, `source`, `completions`, `shared`, `privileged`, `checksums`
```

Edit it again to correct it. If it is one that is built in, `stuva recipe rm`
brings that back.

## Where they are

What you have added and changed is in `~/.config/stuva/recipes`, so it can be
kept along with the rest of your configuration:

* `<name>.toml` is a recipe of your own.
* `<name>.patch` is what you have changed in one that is built in.
* `<name>.disabled` is there if it is disabled.

## Earlier versions

Recipes used to be for kinds of projects, and were picked with `--recipe`. What
those did for what you have installed is now [what you have chosen to
keep](files.md) and [what you have named](entrypoints.md), which you can change
like anything else. Recipes that you wrote for an earlier version are listed as
`broken`. Use these instead of what was in them:

* [`--asset` and
  `--release`](packages.md#choosing-the-release-or-the-file) for which file to
  get, and from which release.
* [`stuva entry add`](entrypoints.md) for what to run, with `--kind wine-script`
  for [scripts that use Wine](windows.md#projects-with-their-own-scripts).
* [`stuva files keep`](files.md) for what to keep from one version to the next.
