# Programs for Windows

Some projects only publish something for Windows. stuva can install that as
well, and have it run through [Wine](https://www.winehq.org) or Proton, whichever
you have. Since that might not be what you had in mind, it asks first:

```text
> stuva install skuza-oss/vodka
v0.6.1 of skuza-oss/vodka is for Windows, and not x86_64-linux. Install it to be run through Wine? [y/N] y
✓ Downloaded vodka-win64.zip (16.5 MiB in 492ms)
Add vodka-launcher to the menu of applications? [y/N] y
✓ Installed vodka 0.6.1 (vodka, vodka-launcher)
```

From there on they are like any other programs: `vodka` runs `vodka.exe`, and
`stuva update`, `verify` and `remove` do what they always do.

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

Your answers are stored for the project, whether you gave them as options or
when asked. Updating it or installing it again goes by them without asking, and
they are forgotten once you remove the last version of it.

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
itself.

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

## Where they keep their files

Wine and Proton keep a directory with a `C:` drive and settings, which is called
a prefix. With Wine it is the one that it uses by default, which is `~/.wine`
unless `WINEPREFIX` is set. With Proton it is `~/.local/share/stuva/proton`,
unless `STEAM_COMPAT_DATA_PATH` is set.

These are shared between programs, so `stuva remove` leaves them alone along with
anything that was saved in them.
