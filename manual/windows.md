# Programs for Windows

Some projects only publish something for Windows. stuva can install that as
well, and have it run through [Wine](https://www.winehq.org) or Proton, whichever
you have. Since that might not be what you had in mind, it asks first:

```text
> stuva install skuza-oss/vodka
v0.6.1 of skuza-oss/vodka is for Windows, and not x86_64-linux. Install it to be run through Wine? [y/N] y
✓ Downloaded vodka-win64.zip (16.5 MiB in 492ms)
Add vodka-launcher to the menu of applications? [y/N] y
· vodka: using the recipe windows-launcher (Program for Windows with a launcher and replacement shaders)
✓ Installed vodka 0.6.1 (vodka, vodka-launcher)
```

From there on they are like any other programs: `vodka` runs `vodka.exe`, and
`stuva update`, `verify` and `remove` do what they always do. The
[recipe](recipes.md) is there since this kind of program saves next to itself, and
tells stuva what to [keep from one version to the next](files.md).

It has to be an archive with the programs in it. Installers, such as an `.msi`
or a `setup.exe`, are not supported.

## Deciding up front

Nothing is assumed if there is no one to ask, such as in a script. The
installation fails instead, and tells you about `--platform`:

```sh
stuva install skuza-oss/vodka --platform windows --desktop
```

* `--platform` is what to install it for: an operating system, an architecture
  or both, such as `windows` or `x86_64-windows`. Use this as well if there is
  something for your platform, but you want what is for Windows.
* `--desktop` adds graphical programs to the menu of applications, and
  `--no-desktop` leaves them out. Without either of them, and no one to ask, they
  are left out and you are told about it.

`stuva inspect` takes the same options, and shows what would be done.

## What is remembered

Your answers are stored for the package, whether you gave them as options or
when asked. Updating it or installing it again goes by them without asking, and
they are forgotten once you remove the last install of it.

To change your mind, install it again with another option. If that version is
already installed, what was unpacked is left as it is:

```text
> stuva install skuza-oss/vodka --no-desktop
✓ Changed how vodka 0.6.1 is exposed, which was already installed
```

If the project starts to publish something for your platform, you keep getting
what is for Windows until you ask for something else, such as with
`--platform linux`.

## The menu of applications

Only programs with a window of their own are added, and not those which install,
update or clean up after others. Their title and icon are taken from the program
itself. One without an icon gets that of stuva.

To decide about a single program instead, or to give it another title or
[icon](entrypoints.md#icons) in the menu, [edit it](entrypoints.md#changing-how-something-is-run):

```sh
stuva entry edit vodka vodka-launcher --title Vodka
```

[`stuva entry info vodka-launcher`](entrypoints.md#seeing-everything-about-one)
shows what it has now, and everything that can be changed.

The desktop entry, the icon and the script that runs the program are generated
by stuva. They are still checked by `stuva verify` and removed by
`stuva remove`, just like everything else.

## What they are run with

This is determined every time a program is started, so it does not matter if you
install Wine later, or if Steam updates Proton. The first of these is used:

1. What `STUVA_WINE` is set to.
2. `wine` in your `PATH`.
3. Proton, if you have installed it through Steam. The newest numbered release
   goes first, followed by Proton Experimental and then those in
   `compatibilitytools.d`, either in the directory of Steam or in
   `/usr/share/steam`.

`STUVA_WINE` can be `wine`, `proton` to use Proton even if there is a Wine, or
the path of either one:

```sh
STUVA_WINE=proton vodka
STUVA_WINE=~/wine-11/bin/wine vodka
```

If you set it in your shell profile, it might only apply to what you run from a
terminal. Programs which are started from the menu get their environment from the
desktop, which does not always read that file. With systemd, put it in
`~/.config/environment.d/stuva.conf` and log in again:

```text
STUVA_WINE=proton
```

### Seeing what there is

`stuva wine list` shows every Wine and Proton that is found, in the order that
they are looked for. The one marked with a `*` is what programs are run with:

```text
> stuva wine list
*  wine                        wine    found  /usr/bin/wine
   proton-experimental-2b7eec  proton  found  /home/you/.steam/root/steamapps/common/Proton - Experimental/proton
   proton-experimental-12e926  proton  found  /mnt/games/SteamLibrary/steamapps/common/Proton - Experimental/proton
   proton-ge-latest            proton  found  /home/you/.steam/root/compatibilitytools.d/Proton-GE Latest/proton
   proton-hotfix               proton  found  /mnt/games/SteamLibrary/steamapps/common/Proton Hotfix/proton
· use another one by setting STUVA_WINE to its path, such as STUVA_WINE='/home/you/.steam/root/steamapps/common/Proton - Experimental/proton'
```

After the `*` is what it is called, whether it is a Wine or a Proton, how stuva
knows of it, and its path. Those that are called the same, like the ones in two
Steam libraries above, have something added to their names that tells them apart.
It comes from where they are, so it stays the same.

If `STUVA_WINE` is set when you run this, the `*` is at what it leads to. That is
listed as `chosen` if it would not have been found otherwise.

### Adding others

If you have one somewhere else, add the `wine` program or the `proton` script in
it:

```text
> stuva wine add ~/wine-11/bin/wine
✓ Added /home/you/wine-11/bin/wine as wine-11
· run something with it by setting STUVA_WINE='/home/you/wine-11/bin/wine'
```

It is named after the directory that it is in, or what you tell with `--as`. From
then on it is listed as `added`, or as `missing` while there is nothing at its
path. Adding one does not change what programs are run with.

`stuva wine remove wine-11` forgets about it, and leaves its files alone.

## Where they keep their files

Wine and Proton keep a directory with a `C:` drive and settings, which is called
a prefix. Every package gets its own, so what one program does to its settings
does not affect another. `stuva info` shows where they are:

```text
> stuva info vodka
vodka
  platform  windows, as chosen
  menu      yes
  keeps     *.ini, launcher-config.json, *-portable.txt, mods, … (by the recipe)
  prefixes
    wine      /home/you/.local/share/stuva/prefixes/vodka/wine
    proton    /home/you/.local/share/stuva/prefixes/vodka/proton (not used yet)
  ...
```

There is one for Wine and one for Proton, since they set theirs up differently.
If you switch between the two, what you have saved with one is not there with the
other. Each is created the first time that it is used, which takes a moment and
can take up more than a gigabyte.

All programs of a package use the same ones, and so do all of its installs.
Updating it or switching to another version keeps your saves and settings. This
is not so for what a program saves next to itself rather than on the `C:` drive,
which you can [have stuva keep](files.md).

Programs are run from [a directory that stays the same](strategies.md#the-version-in-use)
between versions, so paths that they save to themselves still work after an
update. This was not so in earlier versions of stuva. If you have picked a
program in a launcher before that, such as `vodka.exe` in the one that comes
with vodka, pick it once more after the next update:

```text
/home/you/.local/share/stuva/packages/vodka/current/vodka.exe
```

Close programs before you update them. One that is running finds the files of
the new version from then on, which might not work with those it has already
loaded.

To change something in a prefix, tell the tools of Wine which one to use. That of
Proton is in `pfx` inside of its directory:

```sh
WINEPREFIX=~/.local/share/stuva/prefixes/vodka/wine winecfg
```

### Projects with their own scripts

Some programs for Windows come with scripts that run them on Linux, which stuva
exposes instead of the program itself if there is a [recipe](recipes.md) for it.
Those scripts choose which Wine or Proton to use, so `STUVA_WINE` does not affect
them. They get a prefix of their own through `WINEPREFIX`, which `stuva info`
shows as `scripts`. `STUVA_PREFIX` works for them as well.

Such scripts can also keep files elsewhere, such as saves in a directory of
their own in `~/.local/share`. stuva does not know about those, and never removes
them.

If there are scripts like that but no recipe for them, stuva does not offer to
run the program through Wine directly, since it might depend on what they set
up. You can still ask for it with `--platform windows`.

### Removing them

The prefixes are removed along with the last install of a package, and **so is
everything in them, such as saves and settings**. Make a copy first if there is
something that you want to keep:

```text
> stuva remove vodka
✓ Removed vodka 0.6.1 and its Wine prefix in /home/you/.local/share/stuva/prefixes/vodka
```

This does not need `--force`. Links in a prefix are removed, but never what they
lead to, such as the rest of your system which is the `Z:` drive. As long as any
install is left the prefixes are too, so `stuva prune` and `stuva update` do not
touch them.

### Using another one

Set `STUVA_PREFIX` to the directory to use instead, which is created if it is
missing. It is up to you to look after that one, and stuva never removes it:

```sh
STUVA_PREFIX=~/games/prefix vodka
```

`WINEPREFIX` and `STEAM_COMPAT_DATA_PATH` are ignored. Those tend to be set for
something else, such as in a shell profile, and would make every program share
the same prefix.
