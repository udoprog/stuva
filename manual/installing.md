# Installing stuva

One command gets you going, and everything after that is `stuva install`.

Prebuilt binaries are published for x86\_64 Linux and aarch64 macOS on every
[release](https://github.com/udoprog/stuva/releases), along with `.rpm` and
`.deb` packages for x86\_64 Linux.

## With the install script

```sh
curl -fsSL https://udoprog.github.io/stuva/install.sh | sh
```

It downloads the latest release for your platform and installs `stuva` into
`~/.local/bin`, which is also where stuva puts the programs that it installs.
Two environment variables change what it does:

* `STUVA_INSTALL_DIR` installs somewhere else, such as
  `STUVA_INSTALL_DIR=~/bin`.
* `STUVA_VERSION` installs a specific release instead of the latest one.

If the directory isn't in your `PATH`, add it to your shell profile:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

## With Cargo

With a recent Rust toolchain and a C compiler, which is needed to build the
bundled SQLite:

```sh
cargo install --locked stuva
```

This is also how to install it on platforms without a prebuilt binary. Windows
is not supported.

## Updating

```sh
stuva self-update
```

This replaces the running `stuva` with the latest release. If it was installed
by a package manager, use that instead.

Note that `stuva update` is something else: it updates what was installed *by*
stuva.

## Next

Now for the fun part. Install something with it:

```sh
stuva install sharkdp/fd
```

* [Managing packages](packages.md) has the rest of what you can do.
