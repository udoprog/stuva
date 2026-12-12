# The stuva manual

Many projects publish prebuilt archives with their releases. **stuva** installs
those into your home directory, keeps track of what came from where, and
updates it when there is a new release. It does not need root, and projects do
not have to do anything to be supported.

```text
> stuva install sharkdp/fd
✓ Downloaded fd-v10.5.2-x86_64-unknown-linux-gnu.tar.gz (1.7 MiB in 81ms)
✓ Installed fd 10.5.2 (fd)
```

## Getting started

1. [Installing stuva](installing.md): with the install script, from a release,
   or with Cargo.
2. [Managing packages](packages.md): install, update, switch between versions,
   verify and remove.

## How it works

3. [How archives are installed](strategies.md): where things end up, what is
   exposed, and what to do when stuva does not know how to install something.
4. [Configuration](configuration.md): directories, the cache and environment
   variables.
