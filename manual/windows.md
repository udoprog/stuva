# Programs for Windows

Some projects only publish something for Windows. stuva can install that as
well, and have it run through [Wine](https://www.winehq.org) or Proton, whichever
you have. Since that might not be what you had in mind, it asks first:

```text
> stuva install skuza-oss/vodka
!   warn v0.7.6 of skuza-oss/vodka is for Windows, not x86_64-linux
?    ask install it to be run through Wine? [y/N] y
    note Downloaded vodka-win64.zip (19.4 MiB in 634ms), and verified it with SHA256SUMS.txt
?    ask add vodka-launcher to the menu of applications? [y/N] y
    note Installed vodka 0.7.6 (vodka, vodka-launcher)
           platform: default -> windows
           desktop: no -> yes
           created script /home/you/.local/bin/vodka
           created script /home/you/.local/bin/vodka-launcher
           created desktop entry /home/you/.local/share/applications/vodka-launcher.desktop
           created icon /home/you/.local/share/stuva/icons/vodka-launcher.png
✓  37.8s stuva install skuza-oss/vodka
```

From there on they are like any other programs: `vodka` runs `vodka.exe`, and
`stuva update`, `verify` and `remove` do what they always do. If it saves next to
itself, you can tell stuva what to [keep from one version to the
next](files.md).

It has to be an archive with the programs in it, or an [`.msi`, `.msix` or
`.msixbundle`](packages.md#packages-for-other-systems). Other installers, such as
a `setup.exe`, are not supported.

### What is exposed from a package

An `.msix`, including one from an `.msixbundle`, has a list of its applications.
Those that it would add to the start menu are exposed, and so are those that it
would make it possible to run by name. If there is no such list, and for an
`.msi`, stuva looks for the directory that the application is in, which can be
something like `PFiles/Vendor/App`. That is the first of these:

1. The directory that every other one with programs in it is inside of, or `bin`
   in the one that they have in common.
2. The only one with a program that is named after the package.

Every program directly in that directory is exposed, apart from those which
install, update or clean up after others. If it is not clear which directory it
is, nothing is installed, and you can [name what to run](entrypoints.md) yourself.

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
    note Verified vodka-win64.zip with SHA256SUMS.txt
    note Changed how vodka 0.7.6 is exposed, which was already installed
           desktop: yes -> no
           removed desktop entry /home/you/.local/share/applications/vodka-launcher.desktop
           removed icon /home/you/.local/share/stuva/icons/vodka-launcher.png
✓   0.3s stuva install skuza-oss/vodka
```

If the project starts to publish something for your platform, you keep getting
what is for Windows until you ask for something else, such as with
`--platform linux`.

## The menu of applications

Only programs with a window of their own are added, and not those which install,
update or clean up after others. Their title and icon are taken from the program
itself. One without an icon gets [one from the package, or that of
stuva](entrypoints.md#icons).

To decide about a single program instead, or to give it another title,
description or [icon](entrypoints.md#icons) in the menu, [edit
it](entrypoints.md#changing-how-something-is-run). The icon can be [another one in the
program](entrypoints.md#icons-in-programs-for-windows):

```sh
stuva entry edit vodka-launcher --title Vodka
```

[`stuva entry info vodka-launcher`](entrypoints.md#seeing-everything-about-one)
shows what it has now, and everything that can be changed.

The desktop entry, the icon and the script that runs the program are generated
by stuva. They are still checked by `stuva verify` and removed by
`stuva remove`, just like everything else.

## What they are run with

Unless you have [chosen something](#choosing-another-one), for that program or
[for all of them](#choosing-one-for-everything), this is determined every time a
program is started. It does not matter if you install Wine later, or
if Steam updates Proton. The first of these is used:

1. `wine` in your `PATH`.
2. Proton, if you have installed it through Steam. The newest numbered release
   goes first, followed by Proton Experimental and then those in
   `compatibilitytools.d`, either in the directory of Steam or in
   `/usr/share/steam`.

### Choosing another one

`stuva entry edit` has `--wine` for what to run a program with. This runs `vodka`
with Proton, even if there is a Wine:

```text
> stuva entry edit vodka --wine proton
!   warn vodka uses the prefix in /home/you/.local/share/stuva/prefixes/vodka/proton from now on, which does not have what was saved on the C: drive before; that still is in /home/you/.local/share/stuva/prefixes/vodka/wine
    note Changed vodka in vodka 0.7.6, which runs vodka.exe with proton
           wine of vodka: default -> proton
           changed script /home/you/.local/bin/vodka
             @@ -27,7 +27,7 @@
               program=$stuva_dir/'.local/share/stuva/packages/vodka/current/vodka.exe'
               wine_prefix=$stuva_dir/'.local/share/stuva/prefixes/vodka/wine'
               proton_prefix=$stuva_dir/'.local/share/stuva/prefixes/vodka/proton'
             - chosen=''
             + chosen='proton'
               graphical=no
               edit='stuva entry edit vodka --wine <wine|proton|NAME|PATH>'
✓   0.0s stuva changing vodka in vodka
```

It can be any of these:

* `wine` is the one in your `PATH`.
* `proton` is the first Proton in the order above, so a newer one is used once
  you have it.
* A name in [`stuva wine list`](#seeing-what-there-is), such as
  `proton-ge-latest`, is always that one.
* So is a path, such as `~/wine-11/bin/wine`. It is that of the `wine` program or
  the `proton` script.

It is remembered for that program, and is used for every version of the package
and from the menu of applications as well. Other programs in the package are run
like before. Wine and Proton [keep their files in different
places](#where-they-keep-their-files), so you are told when the program no longer
finds what it has saved. Nothing is removed, and it is there again if you switch
back. `--no-wine` goes back to what is found.

Nothing else is used if what you have chosen is gone, since the program would
start without your saves. It tells you how to choose another one instead:

```text
> vodka
/home/you/.local/bin/vodka: /home/you/wine-11/bin/wine was chosen to run this with, but there is nothing there that can be run; choose another one with `stuva entry edit vodka --wine <wine|proton|NAME|PATH>`
```

If a program does not start from the menu, run it from a terminal to see if this
is why. `stuva entry info vodka` shows it as well.

### Choosing one for everything

`stuva wine default` chooses what every program is run with that nothing has
been chosen for, instead of the first one that is found. It takes the same as
`--wine`, and everything that is exposed is changed to use it:

```text
> stuva wine default proton-ge-latest
    note proton-ge-latest is the default for programs for Windows
           changed script /home/you/.local/bin/vodka
             @@ -27,7 +27,7 @@
               program=$stuva_dir/'.local/share/stuva/packages/vodka/current/vodka.exe'
               wine_prefix=$stuva_dir/'.local/share/stuva/prefixes/vodka/wine'
               proton_prefix=$stuva_dir/'.local/share/stuva/prefixes/vodka/proton'
             - chosen=''
             + chosen='/home/you/.steam/root/compatibilitytools.d/Proton-GE Latest/proton'
               graphical=no
             - edit='stuva entry edit vodka --wine <wine|proton|NAME|PATH>'
             + edit='stuva wine default <wine|proton|NAME|PATH>'
✓   0.0s stuva choosing what programs for Windows are run with
```

What you have chosen for a program goes before it. Like that, nothing else is
used if it is gone, and the program tells you to choose another default instead.
`stuva wine default` without a name shows which one it is, and `--reset` goes
back to what is found. It is kept with the rest of what is chosen for stuva as a
whole, which [`stuva config`](configuration.md#what-is-stored) lists.

### Trying something once

`STUVA_WINE` goes before what you have chosen, and before the default. It can be `wine`, `proton` or the
path of either one, but not a name:

```sh
STUVA_WINE=proton vodka
STUVA_WINE=~/wine-11/bin/wine vodka
```

### Seeing what there is

`stuva wine list` shows every Wine and Proton that is found, in the order that
they are looked for. The one marked with a `*` is what programs are run with if
you have not chosen anything for them:

```text
> stuva wine list
Hint: use `stuva wine default proton-experimental-6870ed` to run everything that nothing is chosen for with another one
Hint: run something with another one by using `stuva entry edit <name> --wine proton-experimental-6870ed`
   NAME                        KIND    STATE  PATH
*  wine                        wine    found  /usr/bin/wine
   proton-experimental-6870ed  proton  found  /home/you/.steam/root/steamapps/common/Proton - Experimental/proton
   proton-experimental-d7f3ca  proton  found  /mnt/games/SteamLibrary/steamapps/common/Proton - Experimental/proton
   proton-ge-latest            proton  found  /home/you/.steam/root/compatibilitytools.d/Proton-GE Latest/proton
   proton-hotfix               proton  found  /mnt/games/SteamLibrary/steamapps/common/Proton Hotfix/proton
```

After the `*` is what it is called, whether it is a Wine or a Proton, how stuva
knows of it, and its path. Those that are called the same, like the ones in two
Steam libraries above, have something added to their names that tells them apart.
It comes from where they are, so it stays the same.

If you have chosen a default, the `*` is at that one, and if `STUVA_WINE` is set
when you run this, the `*` is at what it leads to. Either is listed as `chosen` if
it would not have been found otherwise.

### Adding others

If you have one somewhere else, add the `wine` program or the `proton` script in
it:

```text
> stuva wine add ~/wine-11/bin/wine
    note Added /home/you/wine-11/bin/wine as wine-11
✓   0.0s stuva adding /home/you/wine-11/bin/wine
Hint: run something with it by using `stuva entry edit <name> --wine wine-11`
```

It is named after the directory that it is in, or what you tell with `--as`. From
then on it is listed as `added`, or as `missing` while there is nothing at its
path. Adding one does not change what programs are run with.

`stuva wine remove wine-11` forgets about it, and leaves its files alone. Programs
that you have chosen it for are still run with it, and you are told which ones
those are. So is everything else if it is the default.

### Installing Proton

If you don't have Steam, stuva can install [GE-Proton] for you:

```sh
stuva wine install proton
stuva entry edit vodka --wine managed-proton
```

It is the package `stuva-proton`, and it is added as `managed-proton`. `--version`
takes the tag of another release than the latest. `stuva wine update` updates it,
and so does `stuva update`. Like any other package, `stuva use` switches back to
a version that is still there, and `stuva remove stuva-proton` removes it.
Programs run it from the same path whichever version is in use, so they keep
working after an update. `stuva wine remove managed-proton` only forgets about
it, like it does with others that you have added.

[GE-Proton]: https://github.com/GloriousEggroll/proton-ge-custom

## Where they keep their files

Wine and Proton keep a directory with a `C:` drive and settings, which is called
a prefix. Every package gets its own, so what one program does to its settings
does not affect another. `stuva info` shows where they are, and what each program
uses:

```text
> stuva info vodka
vodka
  platform  windows, as chosen
  menu      yes
  keeps     *.ini, mods
  run with
    vodka, vodka-launcher
      wine      wine, as found (/usr/bin/wine)
      prefix    /home/you/.local/share/stuva/prefixes/vodka/wine
  prefixes
    wine      /home/you/.local/share/stuva/prefixes/vodka/wine
    proton    /home/you/.local/share/stuva/prefixes/vodka/proton (not used yet)
  ...
```

There is one for Wine and one for Proton, since they set theirs up differently.
If you switch between the two, what you have saved with one is not there with the
other. Each is created the first time that it is used, which takes a moment and
can take up more than a gigabyte.

All programs of a package use the same ones unless you [choose
another](#using-another-prefix), and so do all of its installs.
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

Some programs for Windows come with scripts that run them on Linux. If there are
scripts like that stuva does not offer to run the program through Wine directly,
since it might depend on what they set up. You can still ask for it with
`--platform windows`.

To use the scripts, [stow](entrypoints.md#just-stowing-it) the package and name
them. `--kind wine-script` tells stuva that they run something through Wine:

```sh
stuva install owner/game --stow
stuva entry add game linux/run.sh --as game --kind wine-script
stuva entry add game linux/setup.sh --as game-setup --kind wine-script
```

They choose which Wine or Proton to use, so `STUVA_WINE` does not affect them and
`--wine` is refused. They get a prefix of their own through `WINEPREFIX`, which
`stuva info` shows as `scripts`. `--prefix` and `STUVA_PREFIX` work for them as
well.

Such scripts can also keep files elsewhere, such as saves in a directory of
their own in `~/.local/share`. stuva does not know about those, and never removes
them.

### Removing them

The prefixes are removed along with the last install of a package, and **so is
everything in them, such as saves and settings**. Make a copy first if there is
something that you want to keep:

```text
> stuva remove vodka
    note Removed vodka 0.7.6 and its Wine prefix in /home/you/.local/share/stuva/prefixes/vodka
           removed script /home/you/.local/bin/vodka
           removed script /home/you/.local/bin/vodka-launcher
           removed desktop entry /home/you/.local/share/applications/vodka-launcher.desktop
           removed icon /home/you/.local/share/stuva/icons/vodka-launcher.png
           removed directory /home/you/.local/share/stuva/packages/vodka/0.7.6
✓   0.1s stuva removing vodka 0.7.6
```

This does not need `--force`. Links in a prefix are removed, but never what they
lead to, such as the rest of your system which is the `Z:` drive. As long as any
install is left the prefixes are too, so `stuva prune` and `stuva update` do not
touch them.

### Using another prefix

`--prefix` is the directory for a program to use instead, such as one that you
already have:

```text
> stuva entry edit vodka --prefix ~/games/vodka
!   warn vodka uses the prefix in /home/you/games/vodka from now on, which does not have what was saved on the C: drive before; that still is in /home/you/.local/share/stuva/prefixes/vodka/wine
    note Changed vodka in vodka 0.7.6, which uses Wine to run vodka.exe
           prefix of vodka: default -> /home/you/games/vodka
           changed script /home/you/.local/bin/vodka
             @@ -25,8 +25,8 @@
               stuva_dir=$(stuva_find ../..) || exit 127
               stuva_dir=${stuva_dir%/}
               program=$stuva_dir/'.local/share/stuva/packages/vodka/current/vodka.exe'
             - wine_prefix=$stuva_dir/'.local/share/stuva/prefixes/vodka/wine'
             - proton_prefix=$stuva_dir/'.local/share/stuva/prefixes/vodka/proton'
             + wine_prefix=$stuva_dir/'games/vodka'
             + proton_prefix=$stuva_dir/'games/vodka'
               chosen=''
               graphical=no
               edit='stuva entry edit vodka --wine <wine|proton|NAME|PATH>'
✓   0.0s stuva changing vodka in vodka
```

It is remembered in the same way as `--wine`, and `--no-prefix` goes back to that
of the package. The directory is created once the program is run if it is
missing. It is yours to look after: stuva never removes it, not even along with
the package. One inside of stuva's own directory is refused, since what is in
there can be removed.

The same directory is used with both Wine and Proton, but Proton has its `C:`
drive in `pfx` inside of it. You are told if there already is something from the
other one.

To try a directory once, set `STUVA_PREFIX`, which goes before what you have
chosen:

```sh
STUVA_PREFIX=~/games/prefix vodka
```

`WINEPREFIX` and `STEAM_COMPAT_DATA_PATH` are ignored. Those tend to be set for
something else, such as in a shell profile, and would make every program share
the same prefix.
