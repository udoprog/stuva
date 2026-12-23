# Managing packages

This is what you do with stuva from day to day. Most of it is two commands:
`stuva install` to get something, and `stuva update` to keep all of it fresh.

## Installing

Tell `stuva install` what you want. It takes any number of sources, and works on
them at the same time:

```sh
# The latest release of a GitHub repository
stuva install sharkdp/fd

# A specific release
stuva install BurntSushi/ripgrep@14.1.0

# The URL of a repository, a release, or a file in one
stuva install https://github.com/neovim/neovim/releases/latest

# Any other archive
stuva install https://example.com/tool-1.0-linux-x86_64.tar.gz
stuva install ./tool-1.0.zip

# A directory, which needs a name and a version
stuva install ./my-tool --as my-tool@1.0
```

Archives can be `.tar`, `.tar.gz`, `.zip`, `.tar.xz`, `.tar.zst` or `.rar`. What they are is
determined from what is in them rather than what they are called. A `.deb`,
`.rpm`, `.msi`, `.msix` or `.msixbundle` works as well, see [Packages for other
systems](#packages-for-other-systems).

What is on your computer already is copied, so you can remove it afterwards.
Only what it was called and what was in it is remembered, not where it was,
since that is often somewhere like your downloads. `stuva info` shows it as
`tool-1.0.zip (local)`, and the commands it suggests for installing it again
have `<PATH>` where it goes.

A directory is installed as it is when you run this, with its programs and
symbolic links as they are. Changing it afterwards does not change what is
installed. Nothing tells what it is called the way that the name of an archive
does, so it takes `--as` with both a name and a version.

A `.rar` can't have a password, or be in several parts.

For releases, stuva picks the file that is for your platform. If there are
several which could be, it lists them and lets you tell which one with
`--asset`, which is part of the name of the file:

```sh
stuva install owner/repo --asset static
```

If the same file is there in several formats, the first of `.tar.gz`, `.zip`,
`.tar.xz`, `.tar.zst`, `.tar` and `.rar` is used. A package, such as a `.deb`, is
only used if there is no archive for your platform.

If there is only something for Windows, stuva asks if you want that instead. See
[Programs for Windows](windows.md).

If stuva can't tell what to run in an archive, `--stow` unpacks it and leaves
that up to you. See [Choosing what to run](entrypoints.md).

Updates stay with the same variant.

### Choosing the release or the file

A repository can have releases of more than one thing. `--release` tells which
ones to look at, by a pattern for what their tags are called, and `--pre`
includes pre-releases:

```sh
stuva install owner/repo --release 'cli-v*'
```

You can also pick from a list, of the releases with `--pick-release` and of the
files in one with `--pick`:

```sh
stuva install owner/repo --pick-release --pick
```

`--asset` and `--release` are remembered for updates. For something that is
installed, these change what is remembered, by picking from a list or with a
pattern. They do not change what is installed until you update it:

```sh
# The file
stuva pick repo
stuva pick repo '*-static.tar.gz'

# The release
stuva release repo 'cli-v*'

# Go back to what stuva finds
stuva pick repo --reset
stuva release repo --reset
```

With a repository that is not installed, such as `stuva pick owner/repo`, what
you pick is installed.

### Checksums

Where GitHub provides a checksum of the file, what was downloaded has to match it.

Many projects also have checksums of their own next to what they release, such as
in a `SHA256SUMS.txt`. stuva finds those by [what they are
called](recipes.md#checksums), and tells you when it has used one:

```text
> stuva install BurntSushi/ripgrep
    note Downloaded ripgrep-16.0.0-x86_64-unknown-linux-gnu.tar.gz (1.9 MiB in 50ms), and verified it with its .sha256
    ...
```

If the file does not match then nothing is installed. A project might have made a
mistake with its checksums. If you are sure that this is what it is, `stuva recipe
disable checksums` stops stuva from using them, and `stuva recipe enable checksums`
brings them back.

If GitHub has no checksum and the project has a file that is named after what is
downloaded, such as `tool.tar.gz.sha256`, but stuva can't use what is in it, then
you are warned that the download is not verified. It is still installed.

This protects against files that were damaged or replaced on their own. Someone
who is able to replace the checksums as well is not stopped by it, and stuva does
not check signatures.

What is in the cache is compared to its checksum again before it is used, and
downloaded again if it has been damaged.

### Names and versions

The name and version of a package are determined from the name of the archive,
the directory it is wrapped in, the release and the URL. Anything else in the
name is left out, so `blender-5.2.1-linux-x64.tar.xz` and
`blender-nightly.tar.xz` both are `blender`. If that is not possible, or you want
something else, use `--as`:

```sh
stuva install ./build.tar.gz --as tool@1.0
```

This can be something else than what the repository is called: `neovim/neovim`
is installed as `nvim`, after its archives. Commands which take the name of an
installed package also take the name of the repository it came from, so these do
the same thing:

```sh
stuva remove nvim
stuva remove neovim
```

If there is a package by that name, it is always the one which is meant. If
several packages came from repositories by that name, stuva lists them and
changes nothing, and you have to use the name of the package.

### Packages for other systems

A `.deb`, `.rpm`, `.msi`, `.msix`, `.msixbundle`, `.appx` or `.appxbundle` is
unpacked into a directory of its own, like any other archive:

```sh
stuva install ./tool_1.0-1_amd64.deb
stuva install https://example.com/tool-1.0-x64.msi
```

It does not matter which distribution you use, and nothing else is told about
it:

* Scripts in the package, what an `.msi` does other than to unpack files, and
  changes to the registry are never run or applied.
* What it depends on is not installed.

The name and version are those that the package says that it has, without the
epoch and revision of a `.deb`. The name of an `.msi` or `.msix` is often more of
a title, so that of the file is used if there is one in it. If it is from a
release, the version is that of the release.

A `.deb` or `.rpm` is for Linux, and an `.msi` or `.msix` for Windows, which you
are [asked about](windows.md) unless you use `--platform windows`. For anything
else they are refused.

Links in a `.deb` or `.rpm` to something else in it by its full path, like
`/opt/tool/run`, are changed to lead to where it is unpacked. Those that lead to
something outside of the package are left out, and you are told which ones.

An `.msixbundle` has an `.msix` for each architecture in it, and stuva installs
the one that is for yours. If there is none, one that is for any architecture is
used, and then one that your architecture can run as well. To get another one,
tell which architecture you want:

```sh
stuva install ./tool-1.0.msixbundle --platform aarch64-windows
```

Updates then stay with that architecture. What a bundle has for other languages
and sizes of the screen is left out.

An `.msi` with its files next to it, such as in a `.cab`, can't be installed.
Neither can anything that is encrypted, such as an `.emsixbundle`.

If a release has an archive for your platform, that is what stuva picks. Without
one, or if it does not say what it is for and so could be the source code, it
picks the package that is for your platform. If there are several kinds of the
same package, a `.deb` is used over an `.rpm`, and an `.msi` over an `.msix`,
which is used over an `.msixbundle`. To get a package even if there is an
archive, ask for it:

```sh
stuva install owner/repo --asset .deb
```

Updates then stay with the same kind of package for as long as there is one. What
was installed from an archive is never updated to a package. If that is all a new
release has for your platform, it is skipped until the archive is there as well.

### Conflicts

stuva does not replace files that something else has put in the way. When you
install or update something it is installed anyway, [without
what](entrypoints.md#when-a-name-is-taken) can't be put in place. You are told
what that is, and how to run it by another name. Use `--force` to replace what is
in the way instead, which is also how to reinstall a version that is already
installed. Something that belongs to another package is never replaced.

Other commands which would put something in the way of a file, such as `stuva use`
and `stuva entry add`, change nothing unless you use `--force`. What was left out
already does not matter to them.

## What is changed

Everything that changes a package or how it is run tells you what is different
once it is done:

* Settings that you have changed, with what they were and what they are now.
  Something that you have not chosen is `default`.
* Scripts and desktop entries that are not the same any more, as a diff.
* Links that lead to something else, with where they did before. Icons are only
  told to be replaced, with how large they are.
* Files that were created or removed. If there are more than 8 of the same kind
  in a directory, you are told how many instead.

What stays the same is left out. That is nearly everything when you update, since
programs are run from [the same path](strategies.md#the-version-in-use) in every
version. If something fails what was changed is put back, and nothing is shown.

Use `-q` or `--quiet` with any command to leave all of this out:

```text
> stuva -q use ripgrep@16.0.0
    note Using ripgrep 16.0.0
✓   0.0s stuva switching to ripgrep 16.0.0
```

### Trying it out first

Every command that changes something takes `--dry-run`. It shows what would be
changed, the same way as when it is, and leaves everything as it was:

```text
> stuva entry edit rg --as grep --dry-run
    note Dry run: Changed rg to grep in ripgrep 16.0.0, which links to rg
           name of rg: rg -> grep
           created link /home/you/.local/bin/grep
           removed link /home/you/.local/bin/rg
✓   0.0s stuva changing rg in ripgrep
    note nothing was changed, since this is a dry run
```

With `stuva install` and `stuva update` what you try out is downloaded to [the
cache](configuration.md#the-cache), which is the only thing that is different
afterwards. Nothing is unpacked. If you have used stuva before, it does not have
to be downloaded again once you do it.

If something is in the way you are told about that too. What can't be known
ahead is if something goes wrong while the changes are made, such as if the disk
gets full.

## Listing

```text
> stuva list
   NAME     VERSION  SOURCE
*  fd       10.5.2   github.com/sharkdp/fd
   ripgrep  14.1.0   github.com/BurntSushi/ripgrep
*  ripgrep  16.0.0   github.com/BurntSushi/ripgrep
```

Each line below the headings is an **install**, which is one version of a package. A package can
have several installs next to each other, and the one that is in use is marked
with a `*`.

To see everything about something that is installed, ask for it by name:

```text
> stuva info ripgrep
ripgrep
  platform  x86_64-linux, that of this computer
  menu      no

  14.1.0
    from      github.com/BurntSushi/ripgrep
    tag       14.1.0
    file      ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz
    location  /home/you/.local/share/stuva/packages/ripgrep/14.1.0
    exposes   nothing while it is not in use

  16.0.0 (in use)
    from      github.com/BurntSushi/ripgrep
    tag       16.0.0
    file      ripgrep-16.0.0-x86_64-unknown-linux-gnu.tar.gz
    location  /home/you/.local/share/stuva/packages/ripgrep/16.0.0
    current   /home/you/.local/share/stuva/packages/ripgrep/current (hardlink)
    exposes
      /home/you/.local/bin/rg links to rg
      /home/you/.local/share/bash-completion/completions/rg links to complete/rg.bash
      /home/you/.local/share/fish/vendor_completions.d/rg.fish links to complete/rg.fish
      /home/you/.local/share/man/man1/rg.1 links to doc/rg.1
      /home/you/.local/share/zsh/site-functions/_rg links to complete/_rg

  what you can do

    see and change how a program is run
      stuva entry info rg

    put a program in the menu of applications
      stuva entry edit rg --desktop

    switch to another version that is installed
      stuva use ripgrep@14.1.0

    install it for another platform
      stuva install BurntSushi/ripgrep@16.0.0 --platform <PLATFORM> --force

    change how current, the directory that it is run from, is made
      stuva install BurntSushi/ripgrep@16.0.0 --current <hardlink|copy|symlink>
```

The platform and whether it is in the menu of applications are about the package
as a whole, and so is [what to keep or ignore](files.md), while the rest is told
for each install. `current` is [where programs are run
from](strategies.md#the-version-in-use). What you have [named
yourself](entrypoints.md) is marked as explicit, and what you have changed as
modified. `<name>@<version>` limits it to one of them. Something which was not installed from GitHub is shown with the URL that
it came from, and programs for Windows with [where they keep their
files](windows.md#where-they-keep-their-files).

Last is what you can do about it, with the commands for you to copy. What you
have to decide on comes first, and then how to go back on what you have chosen.
Replace what is in `<` and `>` with what you want. Those which install something
name the version that you have, so they do not update it. `stuva entry info`
shows the same for [a single
program](entrypoints.md#seeing-everything-about-one).

## Updating

See what has a newer release, and then install all of them in one go:

```text
> stuva outdated
✓   0.0s fd 10.5.2 from sharkdp/fd              look for updates 1/2
✓   0.0s ripgrep 14.1.0 from BurntSushi/ripgrep look for updates 2/2
NAME     INSTALLED  LATEST
ripgrep  14.1.0     16.0.0

> stuva update
✓   0.0s ripgrep 14.1.0 from BurntSushi/ripgrep look for updates 1/2
✓   0.0s fd 10.5.2 from sharkdp/fd              look for updates 2/2
✓   0.0s stuva look for updates · 2 ok
    note Downloaded ripgrep-16.0.0-x86_64-unknown-linux-musl.tar.gz (2.1 MiB in 49ms), and verified it with its .sha256
    note Installed ripgrep 16.0.0, up from 14.1.0 (rg)
✓   0.8s stuva update ripgrep
```

Both take the names of packages to limit what they look at. Pre-releases are
ignored unless you use `--pre`, including those of a variant such as
`1.3.1-linux-rc.4`, which comes before `1.3.1`. Packages which were not installed from GitHub
can't be updated this way.

If a release does not have a file for your platform yet, stuva goes with the
newest one that does.

### Where updates come from

Something that you installed yourself can be updated from GitHub from then on.
`stuva origin` tells which repository it is, and `--asset` which of the files in
a release:

```sh
stuva origin my-tool owner/project --asset '*.tar.gz'
stuva update my-tool
```

What is installed is not changed until you update it. Its version is taken to
be the tag of the release that it came from, so if those are called something
like `tool-1.0`, add that tag as `owner/project@tool-1.0`. Updates then go by
tags that start the same way. A tag is only for the version that is in use, or
the latest one if none is.

What you have [chosen for updates](#choosing-the-release-or-the-file) is kept if
it is the same repository as before, and forgotten if it is another one.

If something that you have [named or changed](entrypoints.md) is no longer there
in a new version, that package is left as it is until you have [agreed to
it](entrypoints.md#when-one-would-disappear).

If a program has saved something next to itself in the previous version, you are
told what it is and how to bring it along. See [Files that programs
save](files.md).

## Switching between versions

Did the new version not work out? The previous one is kept when something is
updated, so you can go right back to it:

```text
> stuva use ripgrep@14.1.0
    note Using ripgrep 14.1.0
           version: 16.0.0 -> 14.1.0
✓   0.1s stuva switching to ripgrep 14.1.0
```

Files that you [keep](files.md) follow along in both directions.

## Old versions

Once an update is in place, installs of the same package from before the
previous one are removed:

```text
> stuva update
✓   0.0s fd 10.5.2 from sharkdp/fd              look for updates 1/2
✓   0.0s ripgrep 14.1.1 from BurntSushi/ripgrep look for updates 2/2
✓   0.0s stuva look for updates · 2 ok
    note Downloaded ripgrep-16.0.0-x86_64-unknown-linux-musl.tar.gz (2.1 MiB in 67ms), and verified it with its .sha256
    note Installed ripgrep 16.0.0, up from 14.1.1 (rg)
✓   0.3s stuva update ripgrep
    note Removed ripgrep 14.1.1
           removed directory /home/you/.local/share/stuva/packages/ripgrep/14.1.1
✓   0.0s stuva removing ripgrep 14.1.1
    note Freed 6.6 MiB
```

The ones that are kept are those which were used most recently, and not
necessarily the newest. Here 14.1.0 was in use before the update, so that is the
one which is still there.

`stuva install` does not remove anything. Use `stuva prune` to do so without
updating, either for every package or for those that you name:

```text
> stuva prune
    note Removed ripgrep 13.0.0
           removed directory /home/you/.local/share/stuva/packages/ripgrep/13.0.0
✓   0.0s stuva removing ripgrep 13.0.0
    note Freed 5.3 MiB
```

This also removes archives from [the cache](configuration.md#the-cache) which
are no longer needed, which are listed as well. What is freed includes those.

There are two installs left of each package, unless you set
[`keep_versions`](configuration.md) to something else. The one in use is never
removed. Neither is one where anything has been modified or added since it was
installed, unless you have decided to [ignore it](files.md): `stuva prune` lists
what has changed and exits with an error once it is done with the rest, unless
you use `--force`. An update only warns about it.

## Verifying

`stuva verify` compares what is installed to what was in the archives, and
exits with an error if anything differs:

```text
> stuva verify
✓   0.0s fd 10.5.2      verify 1/3
✓   0.0s ripgrep 16.0.0 verify 2/3
✓   0.0s ripgrep 14.1.0 verify 3/3
Hint: use `stuva files edit ripgrep` to choose what to keep or ignore out of what has changed
fd 10.5.2: ok
ripgrep 14.1.0: changed
  modified README.md
ripgrep 16.0.0: ok
```

Files can be `modified`, `missing` or `added`. What is exposed can be `missing`
as well if it has been removed, or `replaced` if it is no longer what stuva put
there. Use `stuva install --force` to restore it.

If you have [moved everything](configuration.md#moving-an-installation) to another
directory, desktop entries still lead to where it was. Those are corrected before
anything is compared, as long as you have not changed them. With `--dry-run` you
only see what would be corrected. One that can't be,
such as if what it is made from is missing, is listed as `stale`.

The same goes for [the directory that programs are run
from](strategies.md#the-version-in-use). If all of that is gone, switching to the
version that you have is enough to get it back:

```text
> stuva verify fd
✓   0.0s stuva verify fd 10.5.2
Hint: use `stuva use fd@10.5.2` to restore what it is run from
fd 10.5.2: changed
  missing  /home/you/.local/share/stuva/packages/fd/current

> stuva use fd@10.5.2
    note Using fd 10.5.2
✓   0.0s stuva switching to fd 10.5.2
```

Files that you have decided to [keep or ignore](files.md) are supposed to be
different, so they are listed without it being an error. `stuva files edit`
[opens a list of them](files.md#deciding-in-an-editor) to do that in.

What the files are compared to, such as their checksums, is shown by [`stuva
files info`](files.md#what-is-stored-about-them).

## Renaming

To call an installed package something else:

```sh
stuva rename ripgrep rg
```

Every version of the package is moved along with its Wine prefix and icons, and
anything that is exposed or depends on where the package is gets generated
again. What is run in the package keeps its own names, which you change with
`stuva entry edit`. Future updates stay with the new name.

## Removing

```sh
# Every version
stuva remove ripgrep

# Only one of them
stuva remove ripgrep@14.1.0
```

If anything has been modified or added since it was installed, it is listed and
the package is left alone unless you use `--force`. That includes every install
which you asked to remove, even if only one of them has changed. This does not
go for what you have decided to ignore, but does for [the only copy of what you
keep](files.md#when-removing).

With `--dry-run` you see which files would be removed, without removing any of
them.

Removing the last install of something for Windows also removes [its Wine
prefix](windows.md#removing-them), including anything that was saved in it.

## In scripts

While something is being worked on it is shown with progress bars, but only if
the output is a terminal. Otherwise there is one line for each thing that is
done, which `--plain` does in a terminal as well. Results are written to
standard output, and everything else to standard error. The exit status is zero
only if everything went well.

Listings such as `stuva list`, `stuva outdated` and `stuva files list` are
tables, with a line of headings first, which are made to be read rather than
taken apart. An empty listing prints nothing at all.

Questions are only asked where standard input and standard error are a
terminal, also with `--plain`. Otherwise stuva does without an answer, as if
nothing had been decided, and hints at the option which decides it up front.
If the input ends before a question is answered, the answer is no, and the
option is hinted at as well. What to do about them otherwise is in [Programs for
Windows](windows.md#deciding-up-front).

Use `-v` to see more of what is going on: every step, and with `-vv` and `-vvv`
what stuva logs to debug it. What the libraries that stuva uses log is shown
with `RUST_LOG`, such as `RUST_LOG=reqwest=debug`.

## Next

* [Files that programs save](files.md) is about keeping those from one version to
  the next.
* [Programs for Windows](windows.md) is about running those through Wine.
* [Choosing what to run](entrypoints.md) is about naming something in a package
  yourself.
* [How archives are installed](strategies.md) explains what goes where, and why.
