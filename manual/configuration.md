# Configuration

stuva works without any configuration, since everything has a default. If you
want to change something, do so in `~/.config/stuva/config.toml`:

```toml
# How many installs of each package to keep when old ones are removed, including
# the one in use. This is at least 1.
keep_versions = 2

# How many of the last things that were installed to keep the archives of.
keep_archives = 5

# How many things to work on at the same time.
parallel = 4

# Where to expose programs.
bin_dir = "~/bin"
```

`github_api` sets another URL for the GitHub API, which is
`https://api.github.com` by default.

`stuva config` lists every setting with the value that is used, and where that is
from:

```text
> stuva config
KEY            VALUE                     FROM
bin_dir        "/home/you/bin"           file
github_api     "https://api.github.com"  default
keep_archives  5                         default
keep_versions  2                         default
parallel       4                         default
wine           -                         default
    note The configuration file is /home/you/.config/stuva/config.toml
```

| From | What it means |
|-|-|
| `default` | It has not been set anywhere |
| `file` | It is in the configuration file |
| `chosen` | It was [chosen with stuva itself](#what-is-stored) |
| `XDG_BIN_HOME` or `STUVA_WINE` | That environment variable is set, which goes before the others |

## Directories

stuva follows the [XDG base directory
specification](https://specifications.freedesktop.org/basedir-spec/latest/):

| Variable | Default | What stuva keeps there |
|-|-|-|
| `XDG_DATA_HOME` | `~/.local/share` | Packages, [Wine prefixes](windows.md#where-they-keep-their-files), [icons](entrypoints.md#icons) and the database in `stuva`, and what is exposed other than programs |
| `XDG_CACHE_HOME` | `~/.cache` | Downloaded archives in `stuva` |
| `XDG_CONFIG_HOME` | `~/.config` | The configuration, [recipes](recipes.md) and the [GitHub token](#github) in `stuva` |

The specification does not have a variable for programs. stuva uses the first
of these that is set:

1. `XDG_BIN_HOME`
2. `bin_dir` in the configuration
3. `bin` next to `XDG_DATA_HOME`, which is `~/.local/bin` by default

Changing any of these does not move what is already installed, while stuva looks
for it in the new place from then on.

## Paths that work for everyone

A path like `/home/you/.local/share` is only right for you, and only for as long
as you don't move anything. `stuva://` URIs are a way to write paths that does
not depend on either. `stuva paths` lists what they can start with, and what
that is for you:

```text
> stuva paths
URI                               PATH
stuva://home                      /home/you
stuva://bin                       /home/you/.local/bin
stuva://data                      /home/you/.local/share
stuva://cache                     /home/you/.cache
stuva://config                    /home/you/.config
stuva://package/<name>/<version>  /home/you/.local/share/stuva/packages/<name>/<version>
stuva://prefix/<name>             /home/you/.local/share/stuva/prefixes/<name>
stuva://asset/<name>              /home/you/.local/share/stuva/assets/<name>
```

`prefix` is for the [Wine prefixes](windows.md#where-they-keep-their-files) of a
package, and `asset` for the files of the [icons](entrypoints.md#icons) that you
have chosen. The URI of an [asset](entrypoints.md#assets) stands for its file too.
With `current` as the version, `package` is the directory that the package is
[run from](strategies.md#the-version-in-use).

`stuva path` writes the path of one and nothing else, for use in scripts:

```sh
ls "$(stuva path stuva://package/ripgrep/current/doc)"
```

The path does not have to exist. What comes after the start is used as it is, so
a space is written as a space. `.`, `..` and empty components are not allowed.

The database of stuva has its paths written like this as well, other than those
to somewhere else like `/opt`. So it does not have to be changed if you [move to
another home directory](#moving-an-installation).

## Moving an installation

You can move your home directory, or copy it to another user or computer, and what
you have installed keeps working. Scripts find what they run from where they are
themselves, and links are relative. The same goes for a prefix or a Wine in your
home directory that you have [chosen](windows.md#choosing-another-one) for a
program. No environment variables are used for this, so programs also start where
`HOME` is missing or is another directory.

For this to work, the packages and what is exposed from them both have to be in
your home directory, and to be moved together. If you want to run a script from
somewhere else, make a link to it instead of copying it. A script that does not
find its package stops and tells you where it was expected to be.

Desktop entries have to have full paths in them. Run `stuva verify` after moving to
correct those. It shows what it changes:

```text
> stuva verify
    note Corrected what sketch 1.0 exposes, which was for other directories
           changed desktop entry /home/new/.local/share/applications/sketch.desktop
             @@ -1,6 +1,6 @@
               # stuva-package: sketch
               [Desktop Entry]
             - Icon=/home/you/.local/share/stuva/icons/sketch.svg
             + Icon=/home/new/.local/share/stuva/icons/sketch.svg
               Type=Application
               Name=Sketch
             - Exec=/home/you/.local/bin/sketch
             + Exec=/home/new/.local/bin/sketch
✓   0.0s stuva correcting sketch 1.0
✓   0.0s stuva verify sketch 1.0
sketch 1.0: ok
```

It does the same for links and scripts if they have the full path of where they
were, or if you have only moved a part of it. They have full paths if they or the
packages are outside of your home directory, and if they were made by stuva 0.0.5
or earlier and have not been changed or updated since. Run it before anything else
in that case, since stuva otherwise does not recognize such links as its own.

What you have changed yourself is left as it is, and listed by `stuva verify` as
`replaced`. stuva does not change what programs have saved either, and some of
them save the path of your home directory.

## What is stored

What you choose with stuva itself, rather than in the file above, is in its
database. That is everything about packages, and for stuva as a whole, what
[programs for Windows are run with](windows.md#choosing-one-for-everything) by
default. `stuva config` lists the latter along with what is in the file, as it is
stored. Its paths are written as the [URIs above](#paths-that-work-for-everyone)
where they can be:

```text
wine  "stuva://home/.steam/root/compatibilitytools.d/Proton-GE Latest/proton"  chosen
```

It is `-` if nothing has been chosen, and what is found is used.

## The cache

Archives are kept in the cache by their URL, and are only downloaded again if
they have changed. Those that are no longer needed are removed once something
has been installed or updated, and by `stuva prune`. The ones that are kept
belong to:

* Every install.
* The last `keep_archives` things that were installed, even if they have been
  removed since.

```sh
# What is in it
stuva cache list

# Remove all of it, which does not affect what is installed
stuva cache clear
```

## GitHub

GitHub limits how many requests can be made without an account. `stuva login`
helps you to make a token which can't do anything but read what is public, and
saves it so that there can be more of them:

```sh
stuva login

# From standard input, for scripts
stuva login --with-token < token.txt

# Which token is used, and how many requests are left
stuva login --status

# Remove it
stuva logout
```

It is kept in `~/.config/stuva/github_token`, which only you can read. It is not
used for downloads, so installing from private repositories is not supported.

## Environment variables

* `GITHUB_TOKEN` or `GH_TOKEN` is used for requests to the GitHub API, and goes
  before the token from [`stuva login`](#github).
* `STUVA_WINE` is what to run [programs for
  Windows](windows.md#trying-something-once) with: `wine`, `proton`, or the path
  of either. It goes before what you have [chosen for
  them](windows.md#choosing-another-one), and before [the
  default](windows.md#choosing-one-for-everything).
* `STUVA_PREFIX` is the Wine prefix to run them with, and goes before the one
  that you have [chosen](windows.md#using-another-prefix) as well.
* `RUST_LOG` changes what is logged, such as `RUST_LOG=stuva=debug`. This takes
  precedence over `-v`.
* `STUVA_PLAIN=1` does the same as `--plain`.
* `STUVA_COLOR` is when to use colors: `auto`, `always` or `never`. `NO_COLOR`
  turns them off, and `CLICOLOR_FORCE` or `FORCE_COLOR` turns them on even if
  the output does not go to a terminal, which otherwise has none.
