# How archives are installed

Programs in an archive often look for their libraries and data relative to
where they are themselves. Spreading the contents of an archive over `bin`,
`lib` and `share` is a good way to break that, so stuva does not.

Every archive gets a home of its own instead: a directory where it is unpacked
just as it is. Only what the rest of the system needs to find is then exposed:

```text
~/.local/share/stuva/packages/fd/10.5.2/    the archive
~/.local/share/stuva/packages/fd/current/   the version in use
~/.local/bin/fd                             links to the program in current
~/.local/share/man/man1/fd.1                links to the manual page in current
```

## The version in use

Programs are always run from `current`, which has what is in the install that is
in use. It stays in the same place when you update or switch to another version,
so a program that saves the path to itself still finds itself afterwards. That
is common for launchers, shortcuts and anything that starts together with your
desktop.

There are three ways to make it, which you choose with `--current` when
installing something:

| `--current` | What it is | Use it |
|-|-|-|
| `hardlink` | A directory with a hard link to every file, so it takes up next to no space. | For nearly everything. This is the default. |
| `copy` | A directory with a copy of every file. The copies share their data on file systems that can, such as Btrfs and XFS, and otherwise take up as much space as the install. | For programs that write to the files they came with, if those in the install should be left as they were until you switch. |
| `symlink` | A symbolic link to the directory of the install. | For packages with a great many files, since switching takes no longer than for a small one. |

With a symbolic link, programs that look up where they really are get the path
of the version instead. Programs for Linux tend to do that, so the path they
save stops working once that version is removed. Those for Windows see the path
that they were run by.

To change how it is made, install the version that you have again. Nothing is
unpacked, and nothing that has been saved is lost:

```text
> stuva install sharkdp/fd --current symlink
    note Changed how fd 10.5.2 is exposed, which was already installed
           current: hardlink -> symlink
✓   0.1s stuva install sharkdp/fd
```

It is remembered for the package until the last install of it is removed, and
`stuva info` shows it. If a file system does not have hard links, the files are
copied instead.

Programs also save things in there. What happens to that is in [Files that
programs save](files.md#where-they-are).

What was installed by a version of stuva without `current` keeps working as it
is, and is run from there once you update it, switch versions or change how it
is exposed.

## What is exposed

| What | Where |
|-|-|
| Programs | `~/.local/bin` |
| Manual pages | `~/.local/share/man` |
| Completions for bash | `~/.local/share/bash-completion/completions` |
| Completions for fish | `~/.local/share/fish/vendor_completions.d` |
| Completions for zsh | `~/.local/share/zsh/site-functions` |
| Icons | `~/.local/share/icons` |
| Desktop entries | `~/.local/share/applications` |

Most of it is exposed through symbolic links, apart from:

* **Scripts**, which tend to look for things relative to the path they were run
  by. These are exposed through a small script that runs them by their path in
  `current`.
* **Desktop entries**, which are copied with the programs they run changed to
  full paths, since `~/.local/bin` is not always in the `PATH` of desktops. The
  same goes for icons and directories in the package that they have the full path
  of, and for icons in `share/pixmaps`. Those without an icon are [given
  one](entrypoints.md#icons).
* **[Programs for Windows](windows.md)**, which are exposed through a script that
  runs them with Wine or Proton. Their desktop entries are generated.

Icons that are generated or found in the package for what has none are in
`~/.local/share/stuva/icons`. Those that you have [chosen](entrypoints.md#icons) are
in `~/.local/share/icons/hicolor` in every size, made from the copies in
`~/.local/share/stuva/assets`.

Libraries and headers are not exposed. Programs in the package find their own,
and others should not pick them up by accident.

zsh does not look in `~/.local/share/zsh/site-functions` unless you tell it to.
Add this to your `.zshrc` before `compinit`:

```sh
fpath=(~/.local/share/zsh/site-functions $fpath)
```

## Strategies

What to expose is decided by the first of these strategies to recognize the
structure of the archive. Directories that everything in the archive is wrapped in
are ignored. What some files are is told by what they are called, which is up to
[recipes](recipes.md).

1. **prefix** is for archives laid out like `/usr/local`, with programs in a
   `bin` directory at the root, in `usr` or in `usr/local`.
2. **flat** is for archives with programs at the root, next to whatever they
   need. A script is only exposed if there are no other programs, and it is
   named after the package.
3. **lone** is for archives with a single program somewhere inside of them.

[Packages for other systems](packages.md#packages-for-other-systems) are laid out
for the system that they are made for, so there are others for those.

A `.deb` or `.rpm` uses **system**, followed by **flat** and **lone**. It exposes:

* Programs in `bin`, `sbin` and `games`, whether those are at the root, in `usr`
  or in `usr/local`.
* Programs that a desktop entry in the package has the full path of. This is how
  applications in a directory of their own are found, such as those in `opt`.
  The link to them in `/usr/bin` is often made by a script in the package, which
  is not run.

Some scripts in packages run something else by its full path, like
`/usr/lib/tool/tool`. That is not where it is when stuva has installed it, so the
script might not work. stuva does not change it, but tells you about it.

An `.msi`, `.msix` or `.msixbundle` uses **windows**, which is described in
[Programs for Windows](windows.md#what-is-exposed-from-a-package).

Programs are recognized by their contents rather than by what they are called,
and those for other platforms are ignored unless you ask for them with
`--platform`.

Use `stuva inspect` to see what would be done without installing anything:

```text
> stuva inspect sharkdp/fd
fd-v10.5.2-x86_64-unknown-linux-gnu.tar.gz
  name      fd (from the name of the archive)
  version   10.5.2 (from the tag of the release)
  platform  x86_64-linux-gnu
  strategy  flat

exposes:
  /home/you/.local/bin/fd links to fd
  ...
```

### What each file is for

`stuva inspect` also lists what stuva takes the files in a package for. It does
the same for what is installed, if you give it a name and perhaps a version, like
`fd` or `fd@10.5.2`. Something without a `/` in it is looked for among what is
installed, unless there is a file by that name:

```text
> stuva inspect fd
fd 10.5.2, which is installed

exposes:
  /home/you/.local/bin/fd links to fd
  ...

classes with their priorities, where * is used:
  * entry          100  fd for fd, found by stuva
  * man            100  fd.1, found by stuva
  * completion     100  autocomplete/_fd, found by stuva
  * completion     100  autocomplete/fd.bash, found by stuva
  * completion     100  autocomplete/fd.fish, found by stuva
    completion      50  autocomplete/_fdfind, completes fdfind, which is not exposed
  ...
```

The classes are:

- **entry**, something to run.
- **icon**, what could be [the icon](entrypoints.md#icons) of a program in the
  menu of applications. It is only used if the program is in the menu, and neither
  you nor its desktop entry has chosen another one. One that the desktop entry
  names is listed with that as its path. Those [in programs for
  Windows](entrypoints.md#icons-in-programs-for-windows) have what they go by after
  a `#`.
- **desktop**, a desktop entry.
- **theme**, a part of an icon theme, which is where desktop entries look for the
  icon that they name.
- **man**, a manual page.
- **completion**, completions for a shell.

A file can be in several of them. The priority tells how good it is compared to
others of the same class, and means nothing between different ones. If there are
several icons for a program, the one with the highest is used. What has less than
100 was recognized, but is not used on its own. If that is a program, you can [name
it yourself](entrypoints.md), and if it is an icon in one, [pick it with
`--icon`](entrypoints.md#icons-in-programs-for-windows).

## Telling what a file is

If stuva is wrong about a file, or does not use one that you want it to, tell what
it is with `stuva classify`. The path is relative to the directory of the install,
and the class is one of those above:

```text
> stuva classify sketch lib/convert --as entry
    note Classified lib/convert in sketch 1.0 as entry
           class of lib/convert: default -> entry
           created link /home/you/.local/bin/convert
✓   0.0s stuva classifying lib/convert in sketch

> stuva classify sketch art/dark.svg --as icon
    note Classified art/dark.svg in sketch 1.0 as icon
           class of art/dark.svg: default -> icon
           changed link /home/you/.local/share/stuva/icons/sketch.svg
             - ../packages/sketch/current/share/icons/hicolor/scalable/apps/sketch.svg
             + ../packages/sketch/current/art/dark.svg
✓   0.0s stuva classifying art/dark.svg in sketch
```

Everything that depends on it is made again right away, such as scripts, desktop
entries and icons. What was unpacked is left as it is.

* `--as none` is for something that is not to be used as anything. It does not
  remove [entrypoints that you have named](entrypoints.md#naming-something-to-run)
  yourself.
* `--reset` goes back to what stuva comes up with.
* Without either of them, you are shown what the file is used as and how to change
  it.

What you tell replaces what stuva came up with for the file. An icon is an
exception, since it is only about what the menu shows: a file that is a part of a
theme still is if you classify it as an icon. It is used for every program in the
package, so use `stuva entry edit --icon` to [give one to a single
program](entrypoints.md#icons), which goes before it.

The path can also be a directory, which is about everything in it, or a pattern
[like for `stuva files keep`](files.md#telling-what-to-keep). If several of them are
about the same file, the closest one is used: `doc/tool.1` goes before `doc/*.1`,
and that before `doc`.

### When there are several

There can only be one icon for a program, and one program by each name. What you
have classified is used before anything that stuva found, unless you give it a
`--priority`. That is compared to those which `stuva inspect` shows, and the
highest one is used:

```text
> stuva -q classify sketch art/dark.svg --as icon --priority 500000
    note Classified art/dark.svg in sketch 1.0 as icon with priority 500000
    note nothing that is exposed is different because of it
✓   0.0s stuva classifying art/dark.svg in sketch
Hint: see `stuva classify sketch art/dark.svg` for what is used
```

Here it still goes before the icon that stuva found, which has 432048, but would not
go before one that is bundled with a program or named by its desktop entry, which
has 1000000. Between two with the same priority yours is used, and then the one with
the path that sorts first. Without `--priority` it is 2000000. An entrypoint that
you have named always goes before what is classified.

### In other versions

It belongs to the package, so it is used for every version. If there is nothing at
the path in one of them, you are told so when you update or switch to it, and what
stuva comes up with is used there:

```text
> stuva install ./sketch-1.1-x86_64-linux.tar.gz
!   warn sketch: art/dark.svg as icon with priority 500000 makes no difference to 1.1, since there is nothing at art/dark.svg
    note Installed sketch 1.1 (convert, sketch)
           version: 1.0 -> 1.1
           changed link /home/you/.local/share/stuva/icons/sketch.svg
             - ../packages/sketch/current/art/dark.svg
             + ../packages/sketch/current/share/icons/hicolor/scalable/apps/sketch.svg
✓   0.0s stuva install ./sketch-1.1-x86_64-linux.tar.gz
```

`stuva info` and `stuva inspect` show what you have classified, and the commands to
change it. A package that is [just stowed](entrypoints.md#just-stowing-it) does not
expose any of it. All of it is forgotten once you remove the last install of the
package.

## When stuva does not know

If none of the strategies apply, or the name or version can't be determined,
nothing is installed. stuva shows what it did figure out instead, followed by
the structure of the archive:

```text
> stuva install ./jq-1.7.1.tar.gz
✗   0.0s stuva install ./jq-1.7.1.tar.gz · stuva does not know how to install this archive

         jq-1.7.1.tar.gz
           name      jq (from the name of the archive)
           version   1.7.1 (from the name of the archive)
           platform  not mentioned
           strategy  none of them apply

         strategies which were tried:
           prefix  there is no bin directory with programs in it
           flat    the only programs at the root are scripts, and none of them are named jq: compile-ios.sh
           lone    there are no native programs which can be run here

         structure, 351 entries of 4.2 MiB inside of jq-jq-1.7.1:
           .github/
           ...
Hint: use --stow to only unpack it, and --entry or `stuva entry add` to name what to run in it
```

This one is right to be rejected, since it is the source code. If you come
across one that should work, use `--stow` and [name what to
run](entrypoints.md) in it yourself, or [open an
issue](https://github.com/udoprog/stuva/issues) with what `stuva inspect` says
about it.

## Archives which are refused

Archives with entries that lead outside of where they are unpacked are never
installed. That goes for absolute paths, `..`, links to somewhere else, and
things unpacked through links. A `.deb` or `.rpm` is made for the root of a
system, so absolute paths in those are [dealt with](packages.md#packages-for-other-systems)
instead.

A `.tar.xz` or `.tar.zst` which needs a window of more than 128 MiB to be
decompressed is also refused. `xz -9` and `zstd --long=27` stay within that. A
`.deb` or `.rpm` can need a window of up to 256 MiB, which some large ones do.

## If something goes wrong

Nothing that you have is touched until everything has been worked out, including
what is in the way. An install is recorded once everything is in place. If it fails
before that, what was there before is restored. If stuva is killed, running the
same command again picks up from there.
