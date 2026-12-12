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

## Directories

stuva follows the [XDG base directory
specification](https://specifications.freedesktop.org/basedir-spec/latest/):

| Variable | Default | What stuva keeps there |
|-|-|-|
| `XDG_DATA_HOME` | `~/.local/share` | Packages, [Wine prefixes](windows.md#where-they-keep-their-files), [icons](entrypoints.md#icons) and the database in `stuva`, and what is exposed other than programs |
| `XDG_CACHE_HOME` | `~/.cache` | Downloaded archives in `stuva` |
| `XDG_CONFIG_HOME` | `~/.config` | The configuration and [recipes](recipes.md) in `stuva` |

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
package, and `asset` for the [icons](entrypoints.md#icons) that you have chosen.
With `current` as the version, `package` is the directory that the package is
[run from](strategies.md#the-version-in-use).

`stuva path` writes the path of one and nothing else, for use in scripts:

```sh
ls "$(stuva path stuva://package/ripgrep/current/doc)"
```

The path does not have to exist. What comes after the start is used as it is, so
a space is written as a space. `.`, `..` and empty components are not allowed.

The database of stuva has its paths written like this as well, other than those
to somewhere else like `/opt`. So it does not have to be changed if you move to
another home directory.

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

## Environment variables

* `GITHUB_TOKEN` or `GH_TOKEN` is used for requests to the GitHub API, which
  allows for more of them. It is not used for downloads, so installing from
  private repositories is not supported.
* `STUVA_WINE` is what to run [programs for
  Windows](windows.md#trying-something-once) with: `wine`, `proton`, or the path
  of either. It goes before what you have [chosen for
  them](windows.md#choosing-another-one).
* `STUVA_PREFIX` is the Wine prefix to run them with, and goes before the one
  that you have [chosen](windows.md#using-another-prefix) as well.
* `RUST_LOG` changes what is logged, such as `RUST_LOG=stuva=debug`. This takes
  precedence over `-v`.
* `NO_COLOR` turns off colors. There are none either if the output does not go to
  a terminal.
