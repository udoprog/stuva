# Choosing what to run

An entrypoint is a name that you run something in a package by. stuva usually
[works out](strategies.md) which ones there should be, and those are called
automatic. You can also name your own, which are explicit. Those are yours:
stuva remembers them for every version of the package, and does not drop any of
them without asking.

## Just stowing it

If stuva does not know how to install an archive, or you don't want what it
would expose, have it stowed and nothing else:

```text
> stuva install acme/workbench --stow
    note Downloaded workbench-1.0-x86_64-linux.tar.gz (36.0 KiB in 0ms)
    note Stowed workbench 1.0
           stow: no -> yes
✓   0.0s stuva install acme/workbench
Hint: use `stuva entry add workbench <path>` to name something to run in it
```

It is unpacked and kept track of like any other package. The name and version
have to be known, which `--as` is there to help with, and [archives which are
refused](strategies.md#archives-which-are-refused) still are.

This is remembered, so updates don't start to expose anything on their own. Use
`stuva install --no-stow` to change your mind, which does not unpack it again if
that version is already installed.

What to run in it can be named at any time after that, [as
described below](#naming-something-to-run). If you already know what you want,
`--entry` does it [while installing](#while-installing).

## Naming something to run

Leave out the path to see what looks like a program:

```text
> stuva entry add workbench
✗   0.0s stuva adding to workbench 1.0 · tell which file in workbench 1.0 to run, these look like programs:
           engine/workbench
           engine/worker
           scripts/export.sh
           windows/viewer.exe
```

Then add what you want. The path is relative to the directory of the install,
and the name is that of the file without the directories that it is in, unless
you use `--as`. Either way it is a single name, which no other package can have:

```text
> stuva entry add workbench engine/workbench
    note Added workbench to workbench 1.0, which links to engine/workbench
           entrypoint workbench: none -> engine/workbench
           created link /home/you/.local/bin/workbench
✓   0.0s stuva adding to workbench 1.0

> stuva entry add workbench scripts/export.sh --as workbench-export
    note Added workbench-export to workbench 1.0, which runs scripts/export.sh
           entrypoint workbench-export: none -> scripts/export.sh
           created script /home/you/.local/bin/workbench-export
✓   0.0s stuva adding to workbench 1.0

> stuva entry add workbench windows/viewer.exe --desktop
    note Added viewer to workbench 1.0, which uses Wine to run windows/viewer.exe and is in the menu
           entrypoint viewer: none -> windows/viewer.exe
           desktop of viewer: no -> yes
           created script /home/you/.local/bin/viewer
           created desktop entry /home/you/.local/share/applications/viewer.desktop
           created icon /home/you/.local/share/stuva/icons/viewer.svg
✓   0.0s stuva adding to workbench 1.0
```

How it is run is worked out from what is in the file:

| Kind | What it is for | How it is exposed |
|-|-|-|
| `link` | Programs for your platform | A symbolic link |
| `script` | Scripts | A small script that runs it by its real path |
| `wine` | [Programs for Windows](windows.md) | A script that runs it with Wine or Proton, in the prefix of the package |
| `wine-script` | [Scripts that use Wine](windows.md#projects-with-their-own-scripts) on their own | Like `script`, and tells it which prefix to use |

`wine-script` is never picked on its own, so use `--kind` for that. Something that
does not look like it can be run is refused. If you know better, use `--kind` to
tell how to run it, which is also remembered.

Use `--desktop` to add it to the menu of applications, `--title` to choose what
it is called there, `--description` for what it is described as, and `--icon` to
give it [an icon](#icons). Graphical programs for Windows are added if that is what
you [decided for the package](windows.md#the-menu-of-applications), and you are
asked if you have not decided. `--no-desktop` leaves it out.

Adding something again does nothing. To change it,
[edit it](#changing-how-something-is-run).

This works for every package, and not only for those that are just stowed. An
entrypoint that you name goes before an automatic one with the same name. One
that belongs to another package is never replaced, and other files that are in
the way only are with `--force`.

### While installing

`--entry` is a shortcut for adding entrypoints with the same command that
installs the package, which is of use if you know what is in it:

```text
> stuva install acme/workbench --stow --entry engine/workbench --entry workbench-export=scripts/export.sh
    note Downloaded workbench-1.0-x86_64-linux.tar.gz (36.0 KiB in 0ms)
    note Stowed workbench 1.0 (workbench, workbench-export)
           stow: no -> yes
           entrypoint workbench: none -> engine/workbench
           entrypoint workbench-export: none -> scripts/export.sh
           created link /home/you/.local/bin/workbench
           created script /home/you/.local/bin/workbench-export
✓   0.0s stuva install acme/workbench
```

It takes `[NAME=]PATH` and can be repeated. It works the same as `stuva entry
add` does without any other options, with or without `--stow`:

* If any of them can't be run nothing is installed, and you are shown what looks
  like programs instead.
* If that version is already installed, they are added to it.
* Updates need nothing more, since they are remembered like any other.
* If something you have named is somewhere else in the version that you are
  installing, name it again along with `--allow-missing`.

It does not make stuva install something that it does not know how to, which
still takes `--stow`. Only one thing can be installed at a time with it. If there
is a `=` in the first part of a path, put `./` before it.

## Seeing everything about one

`stuva entry info` shows how something is run, which files there are for it, and
the commands that change it:

```text
> stuva entry info vodka-launcher
vodka-launcher
  package   vodka 0.7.6
  runs      vodka-launcher.exe
  kind      wine
  origin    automatic
  menu      yes
  title     VODKA
  icon      /home/you/.local/share/stuva/icons/vodka-launcher.png
  wine      wine, as found (/usr/bin/wine)
  prefix    /home/you/.local/share/stuva/prefixes/vodka/wine (not used yet)
  files
    /home/you/.local/bin/vodka-launcher uses Wine to run vodka-launcher.exe
    /home/you/.local/share/applications/vodka-launcher.desktop starts vodka-launcher.exe
    /home/you/.local/share/stuva/icons/vodka-launcher.png is the icon of vodka-launcher.exe

  what you can do

    run another file
      stuva entry edit vodka-launcher --path <PATH>
    call it something else
      stuva entry rename vodka-launcher <NAME>
    choose whether it is linked to, or run by a script or with Wine
      stuva entry edit vodka-launcher --kind <link|script|wine|wine-script>
    take it out of the menu of applications
      stuva entry edit vodka-launcher --no-desktop
    change its title in the menu
      stuva entry edit vodka-launcher --title <TEXT>
    change its description in the menu
      stuva entry edit vodka-launcher --description <TEXT>
    change its icon in the menu
      stuva entry edit vodka-launcher --icon <PATH|NAME>
    choose which Wine or Proton it is run with
      stuva entry edit vodka-launcher --wine <wine|proton|NAME|PATH>
    choose where it keeps its files, which is its Wine prefix
      stuva entry edit vodka-launcher --prefix <DIR>
    set an environment variable when running it
      stuva entry edit vodka-launcher --env <NAME=VALUE>
    remove it, but not the package
      stuva entry remove vodka-launcher
```

The name is enough, since no two packages can have something by the same name.
That also goes for what is not exposed, like what you have named in a package that
is only stowed.

### When a name is taken

If something that a package comes with has a name that another one already
runs, the package is installed anyway, without that. You are told how to run it
by another name instead:

```text
> stuva install ./other-2.0.tar.gz
!   warn other: bin/tool is not run by tool, since tool runs something by that name
    note Installed other 2.0 (helper)
           created link /home/you/.local/bin/helper
✓   0.0s stuva install ./other-2.0.tar.gz
Hint: run it by another name with `stuva entry add other bin/tool --as <NAME>`
```

`stuva inspect` shows it before you install anything. That it is left out is not
remembered, so it is run by its name once nothing else is, the next time that the
package is updated or changed.

The same goes for a file which is in the way and does not belong to any package:

```text
> stuva install ./blender-5.2.1-linux-x64.tar.xz
!   warn blender: blender is not run by blender, since /home/you/.local/bin/blender exists
    note Installed blender 5.2.1
✓   0.0s stuva install ./blender-5.2.1-linux-x64.tar.xz
Hint: run it by another name with `stuva entry add blender blender --as <NAME>`
Hint: use --force to replace what exists
```

`stuva use blender@5.2.1 --force` also replaces it, without installing it again.
`stuva inspect` does not look for files that are in the way, but `--dry-run`
does.

## Changing how something is run

`stuva entry edit` takes the same options as `stuva entry add`, along with
`--path` for what to run. Only what you name is changed:

```text
> stuva entry edit viewer --title "Workbench Viewer"
    note Changed viewer in workbench 1.0, which uses Wine to run windows/viewer.exe and is in the menu as Workbench Viewer
           title of viewer: default -> Workbench Viewer
           changed desktop entry /home/you/.local/share/applications/viewer.desktop
             @@ -1,7 +1,7 @@
               # stuva-package: workbench
               [Desktop Entry]
               Type=Application
             - Name=viewer
             + Name=Workbench Viewer
               Exec=/home/you/.local/bin/viewer
               Icon=/home/you/.local/share/stuva/icons/viewer.svg
               Path=/home/you/.local/share/stuva/packages/workbench/current/windows
✓   0.0s stuva changing viewer in workbench

> stuva entry rename workbench-export wb-export
    note Changed workbench-export to wb-export in workbench 1.0, which runs scripts/export.sh
           name of workbench-export: workbench-export -> wb-export
           created script /home/you/.local/bin/wb-export
           removed script /home/you/.local/bin/workbench-export
✓   0.0s stuva changing workbench-export in workbench
```

`stuva entry rename`, or `stuva entry mv`, only gives something another name.
`--as` does the same along with whatever else you change with `stuva entry edit`.
The new name can't be one that something else is run by, in this package or
another one. Scripts, desktop entries and icons are made again right away, while
what was unpacked is left as it is. You are told [what is
different](packages.md#what-is-changed) because of it, with a diff of those that
are text.

This also works for what stuva came up with on its own:

```text
> stuva entry edit nvim --as vi --title "Text editor"
    note Changed nvim to vi in nvim 0.13.0, which links to bin/nvim and is in the menu as Text editor
           name of nvim: nvim -> vi
           title of vi: default -> Text editor
           changed desktop entry /home/you/.local/share/applications/org.neovim.nvim.desktop
             @@ -1,6 +1,6 @@
               # stuva-package: nvim
               [Desktop Entry]
             - Name=Neovim
             + Name=Text editor
               GenericName=Text Editor
               GenericName[ckb]=دەستکاریکەری دەق
               GenericName[de]=Texteditor
             @@ -78,8 +78,8 @@
               Comment[wa]=Asspougnî des fitchîs tecses
               Comment[zh_CN]=编辑文本文件
               Comment[zh_TW]=編輯文字檔
             - TryExec=/home/you/.local/bin/nvim
             - Exec=/home/you/.local/bin/nvim %F
             + TryExec=/home/you/.local/bin/vi
             + Exec=/home/you/.local/bin/vi %F
               Terminal=true
               Type=Application
               Keywords=Text;editor;
           created link /home/you/.local/bin/vi
           removed link /home/you/.local/bin/nvim
✓   0.0s stuva changing nvim in nvim

> stuva entry list nvim
Hint: use `stuva entry info <name>` to see how to change one of them
NAME  PACKAGE  VERSION  KIND  ORIGIN    PATH
vi    nvim     0.13.0   link  modified  bin/nvim
```

It is then listed as modified. Only what you changed is remembered, and the rest
still is what each version comes with. If the program is somewhere else in the
next version, `vi` runs it from there, unless you have changed the path as well.

* **Names** have to be free. One that is used by something else in the package,
  or by another package, is refused. The name that it had before can be used for
  something else. Manual pages and completions keep the names that they have.
* **The menu** can have any program in it with `--desktop`, as long as it has a
  window of its own, since it is not started in a terminal. If the package has a
  desktop entry for the program, a copy of that one is changed. What you choose
  here goes before `--desktop` and `--no-desktop` for the whole package.
* **The description** in the menu is set with `--description`, and is that of the
  desktop entry in the package if there is one otherwise. `stuva entry info` shows
  it next to `about`.
* **Programs for Windows** can be run with [another Wine or
  Proton](windows.md#choosing-another-one) with `--wine`, and keep their files in
  [another prefix](windows.md#using-another-prefix) with `--prefix`. Use
  `--no-wine` and `--no-prefix` to go back.
* **Environment variables** can be set with `--env NAME=VALUE`, which can be
  repeated. A native program that would otherwise be linked to is wrapped in a
  script so the variables are set both when run from a terminal and from a
  desktop entry. Use `--unset-env NAME` to remove one, or `--no-env` to remove
  all of them. Those that shells keep to themselves, such as `UID`, can't be set.

### Icons

`--icon` takes the path of a PNG, SVG or `.ico` file, or of a [program for
Windows](#icons-in-programs-for-windows), to show in the menu of applications:

```text
> stuva -q entry edit nvim --icon ~/Pictures/editor.svg
    note Changed nvim in nvim 0.13.0, which links to bin/nvim and is in the menu
✓   0.0s stuva changing nvim in nvim
```

What the file is gets determined from what is in it, and not from what it is
called. It can be of any size. The largest image in an `.ico` file is used, and
turned into a PNG.

Menus show icons in all kinds of sizes, so a PNG is resized to each of the common
ones from 16 to 512 pixels, up to the first that nothing is lost in. One that is
not square is put in the middle of one that is. If at least half of its outermost
pixels have the same color then that is what goes around it, and otherwise it is
transparent. An SVG is used as it is. They are in `~/.local/share/icons/hicolor`,
which is where every desktop looks for them, as `stuva-<name>`.

stuva keeps a copy of the file, so you can move or remove it after that. The copy
of a PNG is at most 1024 pixels wide and high, which is all there is use for. It is
added to the [assets](#assets) of the package, so it is used for every version and
is there until you remove it or the last install of the package.

`stuva verify` tells you if something has happened to that copy. What is in the
menu then gets the icon that it would have without it the next time that the
package is changed or updated. To get yours back, choose it again with `--icon`.

The icon in the menu is the first one there is of these:

1. The one that you have chosen with `--icon`.
2. A file in the package that you have [told is an
   icon](strategies.md#telling-what-a-file-is).
3. The one that the desktop entry in the package has.
4. The one that is bundled with the program, if it is for Windows.
5. The best file in the package that looks like its icon.
6. A little red house, which is that of stuva.

A PNG, SVG or `.ico` file looks like the icon if it is named after the program or
the package, like `nvim.png`, `nvim-128.png` or `org.neovim.nvim.svg`, or if it is
where icons of programs belong, which is `share/pixmaps` and the `apps` of a theme
in `share/icons`. The name of the program goes before that of the package, then a
theme goes before `share/pixmaps` and that before anywhere else, and last an SVG or
the largest image is used. Each version of the package is looked through again, so
the icon can be another one after an update. `stuva inspect <package>` [lists all
of them](strategies.md#what-each-file-is-for), and which one is used. If another one
of them is better, `stuva classify <package> <path> --as icon` picks that.

What was added to the menu by a version of stuva from before there was a house
gets one the next time that the package is changed or updated.

### Icons in programs for Windows

Programs for Windows can have any number of icons in them, which go by a number or
a name. `stuva inspect` lists them after a `#`, both for an archive and for what is
installed:

```text
> stuva inspect wtools
...
    icon       1000000  taskmgr.exe#136 for taskmgr, bundled with the program
    icon            50  taskmgr.exe#137, 32x32, for --icon to pick
    icon            50  taskmgr.exe#138, 16x16, for --icon to pick
...
```

Put the same thing after the path to use that icon:

```sh
stuva entry edit taskmgr --icon taskmgr.exe#137
```

Without a `#` it is the main icon of the program, which is the one that Windows
shows for it. The largest image in the icon is used, and turned into a PNG. This
works for any `.exe` or `.dll` file, and not only for those in a package. If there
is no such icon, you are told which ones there are.

A path is relative to the current directory. If there is nothing there, it is
relative to the directory of the install, which is how `stuva inspect` shows it.

### Assets

An icon that you want to use for several packages can be added on its own, and then
be used by its name:

```text
> stuva asset add ~/Pictures/logo.png
    note Added stuva://asset/icon/logo
✓   0.0s stuva adding /home/you/Pictures/logo.png
Hint: use it with `stuva entry edit <name> --icon logo`

> stuva -q entry edit nvim --icon logo
    note Changed nvim in nvim 0.13.0, which links to bin/nvim and is in the menu
✓   0.0s stuva changing nvim in nvim
```

It is named after the file, unless you use `--as` to call it something else. The
file can be anything that `--icon` takes.

Every asset has a URI. Those that you add can be used by every package, and are
like `stuva://asset/icon/logo`. Those that come from giving a file to `--icon`
belong to the package, like `stuva://asset/nvim/icon/logo`. Only that package can
use them, and they are removed along with it.

The name is enough for as long as it can only mean one thing. If the package has
an asset by that name as well, or there is a file called that in the current
directory, you are told what there is to choose from. Use the URI then, or put
`./` before the name of the file.

| Command | What it does |
|-|-|
| `stuva asset list [PACKAGE]` | Lists assets with what they are used for |
| `stuva asset info <ASSET>` | Shows everything about one |
| `stuva asset edit <ASSET> --as <NAME>` | Calls it something else |
| `stuva asset edit <ASSET> --path <PATH>` | Replaces what is in it |
| `stuva asset rm <ASSET>` | Removes it |

Everything that uses an asset follows along when you change it. One that is used is
only removed with `--force`, and what used it gets the icon that it would have
without it.

### Capabilities

Some programs need to do something that only root can, like `sniffnet` which looks
at what is sent over the network. Instead of running such a program as root, Linux
can let it do only that, by giving it capabilities. `man capabilities` lists all of
them.

stuva asks about it the first time that you install a program which a
[recipe](recipes.md#programs-that-need-capabilities) says needs some:

```text
> stuva install GyulyVGC/sniffnet
    note Downloaded Sniffnet_LinuxDEB_amd64.deb (12.9 MiB in 411ms)
    note Installed sniffnet 1.6.0 (sniffnet)
           created link /home/you/.local/bin/sniffnet
           created desktop entry /home/you/.local/share/applications/sniffnet.desktop
           ...
✓   2.6s stuva install GyulyVGC/sniffnet
    note sniffnet might need capabilities to work, which let it do some of what only root can:
           cap_net_admin  change the settings of the network, such as interfaces, routes and the firewall
           cap_net_raw    see and send anything on the network, including the traffic of other programs
         Anything that you run can use it to do the same. This is done with sudo, for every version of it.
?    ask give sniffnet these capabilities? [y/N] y
    note Changed sniffnet in sniffnet 1.6.0, which links to usr/bin/sniffnet and is in the menu
           capabilities of sniffnet: default -> cap_net_admin, cap_net_raw
✓   0.0s stuva changing sniffnet in sniffnet
    note Running sudo setcap cap_net_admin,cap_net_raw=ep /home/you/.local/share/stuva/packages/sniffnet/current/usr/bin/sniffnet
[sudo] password for you:
    note Gave cap_net_admin, cap_net_raw to sniffnet
```

A program is never given any without you having said so. What you answer is
remembered, and you are not asked again if it is a no. If there is no terminal to
ask in, you are told which command to use instead.

For any other program, choose them yourself with a comma in between:

```sh
stuva entry edit tool --capabilities cap_net_raw,cap_sys_nice
```

`--no-capabilities` takes them away, and also stops stuva from recommending any.

Only root can give capabilities to a program, so stuva runs `setcap` with `sudo`.
That is the only thing it ever runs as root, and comes last, so whatever happens
the program is installed. They belong to the file of the program and not to its
name, so another version does not have them. When you update, stuva shows you the
command and asks before it runs it again, once for everything that is updated.

If you say no to that, or the password is wrong, `stuva info` tells you that the
program has not been given what you have chosen. Use the same `stuva entry edit`
command as before to try again.

* Only native programs can have capabilities, and not scripts or programs for
  Windows.
* They have no effect if your home directory is mounted with `nosuid`.
* A program with capabilities ignores variables like `LD_LIBRARY_PATH`, so one
  that comes with libraries of its own might not find them.
* Linux takes them away if anything writes to the file.

### Going back

`--reset` goes back to how it was, including the icon. For something that you have named yourself,
that is its name and path with none of the other options. Anything that you
change at the same time is kept:

```text
> stuva -q entry edit vi --reset
    note Reset vi to nvim in nvim 0.13.0, which links to bin/nvim
✓   0.0s stuva changing vi in nvim
```

## Listing and removing

`stuva entry list` shows what everything is run by, along with the package and the
version in use that each one belongs to, or only what a package is run by if you
name one. `stuva info` has it as well:

```text
> stuva entry list
Hint: use `stuva entry info <name>` to see how to change one of them
NAME              PACKAGE    VERSION  KIND    ORIGIN    PATH
viewer            workbench  1.0      wine    explicit  windows/viewer.exe
workbench         workbench  1.0      link    explicit  engine/workbench
workbench-export  workbench  1.0      script  explicit  scripts/export.sh

> stuva entry remove viewer
    note Removed viewer from workbench
           entrypoint viewer: windows/viewer.exe -> none
           removed script /home/you/.local/bin/viewer
           removed desktop entry /home/you/.local/share/applications/viewer.desktop
           removed icon /home/you/.local/share/stuva/icons/viewer.svg
✓   0.0s stuva removing viewer from workbench
```

Automatic ones can be removed too, and stay that way when the package is
updated. To get one back, use `stuva entry edit --reset` with the name it had on
its own. If you remove one that you named, and there is
an automatic one with the same name, that one is used again.

All of it is forgotten once you remove the last install of the package.

## When one would disappear

Updates expose what you have named from the same path in the new version. If
there no longer is anything to run there, that package is not updated, and you
are told about every entrypoint that it goes for:

```text
> stuva update
✓   0.0s stuva look for updates workbench 1.0 from acme/workbench
    note Downloaded workbench-1.1-x86_64-linux.tar.gz (36.0 KiB in 1ms)
✗   0.0s stuva update workbench · these entrypoints would disappear with workbench 1.1:
           workbench-export: there is no file at scripts/export.sh
Hint: use --allow-missing workbench-export to go on without them, and add them again if they are somewhere else
```

Other packages are still updated. Once you have decided that you can do without
them, name all of them with `--allow-missing`, which can be repeated. They are
then forgotten, so if what they ran has moved you have to add them again:

```text
> stuva update --allow-missing workbench-export
✓   0.0s stuva look for updates workbench 1.0 from acme/workbench
    note workbench: the entrypoint workbench-export is gone, since there is no file at scripts/export.sh
    note Stowed workbench 1.1, up from 1.0 (workbench)
           entrypoint workbench-export: scripts/export.sh -> none
           removed script /home/you/.local/bin/workbench-export
✓   0.0s stuva update workbench

> stuva entry add workbench tools/export.sh --as workbench-export
    note Added workbench-export to workbench 1.1, which runs tools/export.sh
           entrypoint workbench-export: none -> tools/export.sh
           created script /home/you/.local/bin/workbench-export
✓   0.0s stuva adding to workbench 1.1
```

`stuva use` and `stuva install` do the same when they switch to a version that
lacks something, including when that is an older one.

A file that you have added yourself is not in the new version either, unless you
[keep it](files.md#telling-what-to-keep). It then follows along, and so does what
you have named in it.

Automatic entrypoints come and go with what is in each version. Those that you
have modified are treated like your own, since your changes would be lost:

```text
> stuva use photo@1.1
✗   0.0s stuva switching to photo 1.1 · these entrypoints would disappear with photo 1.1:
           photo-batch: there is no automatic photo-batch in this version
Hint: use --allow-missing photo-batch to go on without them, and add them again if they are somewhere else
```

If it is what you changed the path to that is gone, `--allow-missing` goes back
to what stuva comes up with. While a package is [just
stowed](#just-stowing-it), changes to automatic ones are kept for when they are
exposed again.

## Next

* [Programs for Windows](windows.md) is about running those through Wine.
* [Recipes](recipes.md) tell stuva what files are by what they are called, in
  everything that you install.
