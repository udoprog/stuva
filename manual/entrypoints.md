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
✓ Downloaded workbench-1.0-x86_64-linux.tar.gz (74.2 KiB in 1ms)
✓ Stowed workbench 1.0
· workbench: use `stuva entry add workbench <path>` to name something to run in it
```

It is unpacked and kept track of like any other package. The name and version
have to be known, which `--as` is there to help with, and [archives which are
refused](strategies.md#archives-which-are-refused) still are.

This is remembered, so updates don't start to expose anything on their own. Use
`stuva install --no-stow` to change your mind, which does not unpack it again if
that version is already installed.

## Naming something to run

Leave out the path to see what looks like a program:

```text
> stuva entry add workbench
error: tell which file in workbench 1.0 to run, these look like programs:
  engine/workbench
  engine/worker
  scripts/export.sh
  windows/viewer.exe
```

Then add what you want. The path is relative to the package, and the name is
that of the file unless you use `--as`:

```text
> stuva entry add workbench engine/workbench
✓ Added workbench to workbench 1.0, which links to engine/workbench

> stuva entry add workbench scripts/export.sh --as workbench-export
✓ Added workbench-export to workbench 1.0, which runs scripts/export.sh

> stuva entry add workbench windows/viewer.exe --desktop
✓ Added viewer to workbench 1.0, which uses Wine to run windows/viewer.exe and is in the menu
```

How it is run is worked out from what is in the file:

| Kind | What it is for | How it is exposed |
|-|-|-|
| `link` | Programs for your platform | A symbolic link |
| `script` | Scripts | A small script that runs it by its real path |
| `wine` | [Programs for Windows](windows.md) | A script that runs it with Wine or Proton, in the prefix of the package |

Something that does not look like it can be run is refused. If you know better,
use `--kind` to tell how to run it, which is also remembered.

Graphical programs for Windows can be added to [the menu of
applications](windows.md#the-menu-of-applications). `--desktop` and
`--no-desktop` decide that up front. Otherwise it is up to what you decided for
the package, and you are asked if you have not.

To change any of these options, add the same thing again with other ones.

This works for every package, and not only for those that are just stowed. An
entrypoint that you name goes before an automatic one with the same name. One
that belongs to another package is never replaced, and other files that are in
the way only are with `--force`.

## Listing and removing

`stuva entry list` shows what everything is run by, or only what a package is if
you name one. `stuva info` has it as well:

```text
> stuva entry list
workbench  viewer            wine    explicit  windows/viewer.exe
workbench  workbench         link    explicit  engine/workbench
workbench  workbench-export  script  explicit  scripts/export.sh

> stuva entry remove workbench viewer
✓ Removed viewer from workbench
```

Automatic ones can be removed too, and stay that way when the package is
updated. To get one back, add it. If you remove one that you named, and there is
an automatic one with the same name, that one is used again.

All of it is forgotten once you remove the last version of the package.

## When one would disappear

Updates expose what you have named from the same path in the new version. If
there no longer is anything to run there, that package is not updated, and you
are told about every entrypoint that it goes for:

```text
> stuva update
✓ Downloaded workbench-1.1-x86_64-linux.tar.gz (74.2 KiB in 1ms)
✗ Failed to update workbench
error: could not update workbench: these entrypoints would disappear with workbench 1.1:
  workbench-export: there is no file at scripts/export.sh
use --allow-missing workbench-export to go on without them, and add them again if they are somewhere else
```

Other packages are still updated. Once you have decided that you can do without
them, name all of them with `--allow-missing`, which can be repeated. They are
then forgotten, so if what they ran has moved you have to add them again:

```text
> stuva update --allow-missing workbench-export
✓ Downloaded workbench-1.1-x86_64-linux.tar.gz (74.2 KiB in 1ms)
· workbench: the entrypoint workbench-export is gone, since there is no file at scripts/export.sh
✓ Stowed workbench 1.1, up from 1.0 (viewer, workbench)

> stuva entry add workbench tools/export.sh --as workbench-export
✓ Added workbench-export to workbench 1.1, which runs tools/export.sh
```

`stuva use` and `stuva install` do the same when they switch to a version that
lacks something, including when that is an older one.

Automatic entrypoints come and go with what is in each version.

## Next

* [Programs for Windows](windows.md) is about running those through Wine.
* [Recipes](recipes.md) tell stuva about a kind of project, so that you don't
  have to name what to run in each one.
