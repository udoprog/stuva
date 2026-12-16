# The stuva manual

Welcome! **stuva** gives your command-line tools a tidy home. It takes the
archives that projects already publish with their releases, stows them in your
home directory, and updates them when there is a new release. It does not need
root, and projects do not have to do anything to be supported.

This is all it takes:

```text
> stuva install sharkdp/fd
    note Downloaded fd-v10.5.2-x86_64-unknown-linux-gnu.tar.gz (1.7 MiB in 45ms)
    note Installed fd 10.5.2 (fd)
           created link /home/you/.local/bin/fd
           created link /home/you/.local/share/bash-completion/completions/fd
           created link /home/you/.local/share/fish/vendor_completions.d/fd.fish
           created link /home/you/.local/share/man/man1/fd.1
           created link /home/you/.local/share/zsh/site-functions/_fd
✓   0.6s stuva install sharkdp/fd
```

Examples in this manual show what `--plain` writes: a line for each thing as it
happens. In a terminal the same is shown with progress bars and colors.

## Getting started

1. [Installing stuva](installing.md): one command with the install script, or
   with a package or Cargo if you prefer.
2. [Managing packages](packages.md): everything you do from day to day, such as
   installing, updating, going back to an earlier version and removing.

3. [Files that programs save](files.md): keeping settings, mods and the like
   that are next to a program from one version to the next.
4. [Programs for Windows](windows.md): installing what is only published for
   Windows, and running it through Wine or Proton.
5. [Choosing what to run](entrypoints.md): naming what to run in a package
   yourself, for when stuva can't tell or you want something else, and giving
   programs capabilities, so that they can do some of what only root can.

## Getting to know it

6. [How archives are installed](strategies.md): where things end up and why,
   and what happens when stuva does not know how to install something.
7. [Recipes](recipes.md): how stuva tells what files are by what they are called,
   and how to change that.
8. [Configuration](configuration.md): you don't need any, but here is what you
   can change.
