# Files that programs save

Some programs save their settings next to themselves, or have you put things
like mods there. Every install, which is one version of a package, has [a
directory of its own](strategies.md), so what is saved in one is not in the
next. stuva tells you about such files, and you decide what to do with them:
they are either kept or ignored.

## Where they are

Programs are run from [`current`](strategies.md#the-version-in-use), so that is
where they save things and where you put your own. It looks the same whichever
version is in use, and has what is kept in it.

Before it is replaced, such as by an update, anything that was added, changed or
removed in there is put back in the directory of the version that it was saved
in. From then on that is where it is, and the rest of this page is about what
happens to it. The commands below look in both places, and tell you about
everything once.

Close a program before you update it or switch to another version. One that is
still running finds the files of the new version from then on, and what it saves
goes there.

If a file in `current` and the same one in the directory of the version have
both been changed, the one in `current` is used. The other is next to it with
`.stuva-other` added to its name. That is rare, unless you
change things in the directory of a version yourself.

## When there is a new version

Say that a game writes its settings to `game.ini`, has its mods in `mods` and
logs what it does in `logs`. This is what happens once there is another version
of it:

```text
> stuva install ./game-1.3.tar.gz
warning: game: these were added or changed in 1.2, and are not in 1.3: game.ini, logs/ (1 file), mods/ (2 files)
Hint: use `stuva files keep game game.ini logs mods` to bring them along, or `stuva files ignore game game.ini logs mods` if they do not matter
Hint: use `stuva files edit game` to choose for each of them
✓ Installed game 1.3 (game)
  version: 1.2 -> 1.3
```

Nothing is lost at this point. The files are where they were, in the previous
version, and it is not removed until you have decided. You can do that at any
time, before or after switching to another version:

```text
> stuva files keep game mods game.ini
✓ Keeping mods, game.ini in game
  game.ini: undecided -> kept
  mods: undecided -> kept
· game: moved game.ini, mods/ (2 files) from 1.2 to 1.3
warning: game: game.ini is the one that was kept, and the one which came with this version is in game.ini.stuva-default

> stuva files ignore game logs
✓ Ignoring logs in game
  logs: undecided -> ignored
```

* What is **kept** follows along to whichever version is in use, both when
  updating and when going back with `stuva use`.
* What is **ignored** stays where it is, and goes away along with the install
  that it is in. This is for logs, caches and other things that can be created
  again.

If something that is moved changes how a program is run, such as an icon of your
own, the scripts, desktop entries and icons of the package are made again.

## Deciding in an editor

You don't have to remember what the files are called. `stuva files edit` opens a
list of them in your editor, which is what `VISUAL` or `EDITOR` is set to:

```text
> stuva files edit game
undecided game.ini     # undecided, extra
undecided logs/        # undecided, extra
#           logs/today.log
undecided mods/        # undecided, 2 extra
#           mods/hats.dat
#           mods/map.dat
undecided options.ini  # undecided, modified
```

Change the first word of a line, then save and close:

| Word | What happens |
|-|-|
| `keep` or `k` | It is kept |
| `ignore` or `i` | It is ignored |
| `undecided` or `u` | What was decided is forgotten |

What comes after the `#` is what it was when you opened it. Files that are `extra`
did not come with the package. What you already have decided on is in there as
well, and you can add lines of your own with other paths or patterns.

Nothing happens to lines that you remove or leave as they are, so remove
everything if you change your mind. If there is a mistake in it then nothing is
changed, and you can go back to correct it.

With `--extra` the list only has what is extra, and what has been decided about
that.

## Being asked about them

`stuva files edit -i` asks about each of those that you have not decided on
instead of opening an editor. Together with `--extra` it only asks about what is
extra:

```text
> stuva files edit -i --extra game
(1/3) game.ini: extra
Keep or ignore game.ini? [k/i/s/q/?] k
(2/3) logs/: extra
  logs/today.log
Keep or ignore logs/? [k/i/e/s/q/?] i
(3/3) mods/: 2 extra
  mods/hats.dat
  mods/map.dat
Keep or ignore mods/? [k/i/e/s/q/?] k
✓ Keeping game.ini, mods; ignoring logs in game
  game.ini: undecided -> kept
  logs: undecided -> ignored
  mods: undecided -> kept
```

| Answer | What happens |
|-|-|
| `k` | Keep it |
| `i` | Ignore it |
| `e` | Ask about each file in the directory |
| `s` or Enter | Skip it, so that it stays undecided |
| `q` | Stop, and do what you have chosen so far |
| `?` | Show what the answers mean |

Nothing is changed until you have answered all of them or stopped with `q`, so
press Ctrl-C if you change your mind.

## Deciding on everything that is extra

To decide on everything that is extra at once, use the same option here:

```sh
stuva files ignore game --extra
```

This leaves what you already have decided on as it is, and files that came with the
package but have changed. If all of a directory is extra then it is about the
directory, and so also about what is added to it later. `stuva files keep` has the
same option.

## Telling what to keep

Paths are relative to the directory of the install. One of a directory is about
everything in it, including what is not there yet, so `mods` also keeps the mods
that you add later. They can be patterns, where `*` is anything other than a
`/`, and don't depend on case. There can be any number of them:

```sh
stuva files keep game 'saves/*.dat' game.ini
```

If several are about the same file, the most specific one goes first. This keeps
everything in `data` except for what is in `data/cache`:

```sh
stuva files keep game data
stuva files ignore game data/cache
```

What you decide is about every install of the package. Use `stuva files forget`
to take it back, which does not move or remove anything:

```sh
stuva files forget game logs
```

## Seeing what there is

`stuva files list` shows every file that is no longer what was in the archive,
for all packages or those that you name:

```text
> stuva files list game
game  1.2  ignored  added     logs/today.log
game  1.3  kept     modified  game.ini
game  1.3  kept     added     mods/hats.dat
game  1.3  kept     added     mods/map.dat
Hint: use `stuva files edit <package>` or `stuva files keep|ignore|forget <package> <path>` to change what is decided
```

Those which you have not decided on are `undecided`. `stuva info` has a summary
of the same thing, along with what you have decided and the commands to change
that.

## When there are two of them

There is only ever one copy of what is kept, as an ordinary file in the install
that is in use. Nothing is replaced to make room for it:

* If the new version comes with a file by the same name, the one that you kept is
  used. The other is next to it with `.stuva-default` added to its name, in case
  there is something new in it. You are told about this if it is not the same as
  the one that came with the previous version.
* If there already is another one which has been added or changed in the version
  that you switch to, it is put next to the one that is kept with `.stuva-other`
  added to its name.
* If you decide to keep something after switching, and it has since been changed
  in the version in use, both stay where they are. You are told which ones they
  are, and can move the one that you want yourself.

If switching to another version fails, what is kept is still in the one that you
had. If stuva is killed halfway, the next command that changes something puts
things in order first, along with anything that was saved in the meantime.

## When removing

An install with files that you have not decided on is not removed, neither by
`stuva remove`, `stuva prune` nor once an update is in place. You are told what
they are and how to keep or ignore them. The same goes for the only copy of
something that is kept, so removing the last install of a package does not take
your settings with it:

```text
> stuva remove game
· game 1.2 was left as it is, since 1.3 can't be removed
error: game 1.3 has changed since it was installed:
  game.ini (modified, kept)
  mods/hats.dat (added, kept)
  mods/map.dat (added, kept)
this is the only copy of what is kept
Hint: use --force to remove it anyway
```

If `stuva remove` is refused for one install of a package, none of those that
you asked for are removed. Other packages in the same command still are.

`--force` removes them along with everything in them. Reinstalling a version with
`stuva install --force` also goes past what is undecided, but brings along what
is kept.

Programs for Windows that save things in places like `AppData` do so in [their
Wine prefix](windows.md#where-they-keep-their-files) instead, which all installs
of a package share already.

## What is stored about them

The size and checksum of every file in an install, and whether it is executable,
is stored when it is installed, as is where each symbolic link leads.
`stuva files info` shows it for the version in use, or the one that you name:

```text
> stuva files info game
game 1.3, with checksums that are XXH3 with 128 bits

checksum                          bytes  executable  path
158ac3067d29e2b6839df3dc0691afd0     14  no          README.txt
f6cbf956d0cf22ef0f37ef74abb61a0d     24  yes         bin/game
5fbd7071d9650c7c37732531a90ca16d   8893  no          data/levels.dat
-                                     -  -           lib/libgame.so -> libgame.so.1
dbcc25c732d1bdc30659d2dafc73edad     21  no          lib/libgame.so.1
1cccdacf159ed404505a2c27a2000280     53  no          share/applications/game.desktop

generated to be exposed
3fbd8812ed54a22db128b1478dda86a9  /home/you/.local/bin/game
61f46e0494c68eb334d3ecbcbebf3cfb  /home/you/.local/share/applications/game.desktop
207107a83c26f262ee64e379da16744d  /home/you/.local/share/stuva/icons/game.svg
```

The files are not read, so this is how they were, whatever has happened to them
since. [`stuva verify`](packages.md#verifying) is what compares them to it. To do
that by hand for a single file, `xxhsum -H2` prints the same kind of checksum.

What stuva generated to expose the install is listed at the end, with where it
is. Only the version in use has any of that.

Name files or directories to only see those. They are told the same way as
[what to keep](#telling-what-to-keep), patterns included. What is generated is
left out then, since it is not in the install:

```sh
stuva files info game data 'lib/*'
stuva files info game@1.2 bin/game
```
