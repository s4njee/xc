# Install xc and xct

The packaged target is **x86-64 GNU/Linux**. The bundle contains both
executables, section 1 man pages, and the archive format and GNU tar
compatibility guides. These are dynamically linked binaries, not a
portable static build. macOS, Windows, musl Linux, and other architectures
are not currently packaged or covered by the installation checks.

## Install from a bundle

Verify the checksum beside the archive before extracting. Use the
package version printed by the build in place of `VERSION`.

```sh
bundle=xc-VERSION-x86_64-unknown-linux-gnu
sha256sum -c "$bundle.tar.gz.sha256"
tar -xzf "$bundle.tar.gz"
prefix="$HOME/.local"
mkdir -p "$prefix"
cp -R "$bundle/bin" "$bundle/share" "$prefix/"
export PATH="$prefix/bin:$PATH"
xc --version
xct --version
man -M "$prefix/share/man" xc
man -M "$prefix/share/man" xct
```

This installs only under the chosen prefix. Choose an empty prefix if
you want to keep an older version separate. The installed documentation
is under `share/doc/xc`. The file `BUILD-INFO` there names the build OS,
Rust toolchain, direct ELF shared-library dependencies, and highest
glibc symbol version imported directly by each executable. That symbol
version is a lower bound, not an assurance that a bundle runs on a
different distribution. For a compatible bundle, build on the intended
distribution or an appropriately compatible older one and smoke-test
the result.

| Runtime dependency | What needs it |
| --- | --- |
| GNU libc and the system compiler runtime | Both executables |
| liblzma | Both executables, for xz |
| libarchive | `xc` links it for ZIP, 7z and RAR reads. `xct` does not call libarchive |
| An installed UTF-8 locale, for example `C.UTF-8` | ZIP, 7z and RAR backends |
| RARLAB `rar` on PATH | Optional. Only for `xc` RAR creation |
| Legacy compression programs or a user command | Optional. Only for the external filter selected in `xct` |

The system package manager usually installs the libraries that
libarchive itself needs. On Ubuntu 24.04 the corresponding runtime
packages include `libarchive13t64`, `liblzma5`, and `libgcc-s1`.
Neither executable invokes GNU tar to perform its operations.
[Official RARLAB downloads](https://www.rarlab.com/download.htm).

## Build from source

Install Rust 1.85.1 or newer, a C toolchain, pkg-config, and libarchive
development files. On Debian or Ubuntu, the build packages include
`build-essential pkg-config libarchive-dev`.

```sh
cargo build --release --locked
cargo install --path crates/xc-cli --locked
```

`cargo install` installs the binaries only. To install the man pages
and guides as well, use the bundle above.
[Cargo install reference](https://doc.rust-lang.org/cargo/commands/cargo-install.html).

### Experimental bzip3

Install the [upstream bzip3 library](https://github.com/iczelia/bzip3) version
1.5.5 or newer with shared libraries and the `bzip3.pc` pkg-config file.
If it is installed under a custom prefix, make its `.pc` file visible via
`PKG_CONFIG_PATH` and its shared library visible to the runtime linker.

```sh
cargo install --path crates/xc-cli --locked --features experimental-bzip3
```

The build is opt-in and links libbzip3 dynamically. It does not need the
standalone `bzip3` command at runtime. The default bundle does not enable it.

## Build and verify a bundle

The bundle recipe also uses Python 3, GNU tar, gzip, binutils
(`readelf`), and coreutils. The smoke test uses groff to render both man
pages and runs the installed binaries from a temporary prefix.

```sh
archive=$(scripts/package-linux.sh)
scripts/smoke-linux-package.sh "$archive"
```

The default output directory is `target/dist`. Pass a directory as the
first argument to change it. The outer tar and gzip metadata are
normalized. Set `SOURCE_DATE_EPOCH` to a nonnegative Unix timestamp to
choose the archive timestamp. This does not promise that the Rust
compilation itself is bit-for-bit reproducible.

The Linux CI workflow builds and smoke-tests the bundle on Ubuntu
24.04. The smoke test checks archive operations with PATH restricted to
the installed binaries, renderable manuals, and RAR reads without a
helper. RAR creation is checked if the optional executable is
available. The current bundle was also tested as an unprivileged user in
a clean Ubuntu 24.04 container with runtime libraries but no Rust
toolchain. A CI bundle is a build artifact, not a published release.
