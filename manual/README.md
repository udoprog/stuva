# The stuva manual

Welcome! **stuva** gives your command-line tools a tidy home. It takes the
archives that projects already publish with their releases, stows them in your
home directory, and updates them when there is a new release. It does not need
root, and projects do not have to do anything to be supported.

This is all it takes:

```text
> stuva install sharkdp/fd
✓ Downloaded fd-v10.5.2-x86_64-unknown-linux-gnu.tar.gz (1.7 MiB in 81ms)
✓ Installed fd 10.5.2 (fd)
```

## Getting started

1. [Installing stuva](installing.md): one command with the install script, or
   with a package or Cargo if you prefer.
2. [Managing packages](packages.md): everything you do from day to day, such as
   installing, updating, going back to an earlier version and removing.

3. [Programs for Windows](windows.md): installing what is only published for
   Windows, and running it through Wine or Proton.
4. [Choosing what to run](entrypoints.md): naming what to run in a package
   yourself, for when stuva can't tell or you want something else.

## Getting to know it

5. [How archives are installed](strategies.md): where things end up and why,
   and what happens when stuva does not know how to install something.
6. [Recipes](recipes.md): telling stuva about a kind of project that it can't
   work out on its own.
7. [Configuration](configuration.md): you don't need any, but here is what you
   can change.
