[![crates.io](https://img.shields.io/crates/v/cross.svg)](https://crates.io/crates/cross)
[![crates.io](https://img.shields.io/crates/d/cross.svg)](https://crates.io/crates/cross)
[![CI](https://github.com/cross-rs/cross/actions/workflows/ci.yml/badge.svg?query=branch%3Amain)](https://github.com/cross-rs/cross/actions/workflows/ci.yml?query=branch)
[![Matrix](https://img.shields.io/matrix/cross-rs:matrix.org)](https://matrix.to/#/#cross-rs:matrix.org)

# `cross`

> “Zero setup” cross compilation and “cross testing” of Rust crates

This project is developed and maintained by the [cross-rs] team.
It was previously maintained by the Rust Embedded Working Group Tools team.
New contributors are welcome! Please join our [Matrix room] and say hi.

<p align="center">
<img
  alt="`cross test`ing a crate for the aarch64-unknown-linux-gnu target"
  src="assets/cross-test.png"
  title="`cross test`ing a crate for the aarch64-unknown-linux-gnu target"
>
<br>
<em>`cross test`ing a crate for the aarch64-unknown-linux-gnu target</em>
</p>

## Features

- `cross` will provide all the ingredients needed for cross compilation without
  touching your system installation.

- `cross` provides an environment, cross toolchain and cross compiled libraries,
  that produces the most portable binaries.

- “cross testing”, `cross` can test crates for architectures other than i686 and
  x86_64.

- The stable, beta and nightly channels are supported.

## Dependencies

See our [Getting Started](./docs/getting-started.md) guide for detailed
installation instructions.

- [rustup](https://rustup.rs/)
- A Linux kernel with [binfmt_misc] support is required for cross testing.

One of these container engines is required. If both are installed, `cross` will
default to `docker`.

- [Docker]. Note that on Linux non-sudo users need to be in the `docker` group or use rootless docker.
  Read the container engine [install guide][docker_install] for the required installation and post-installation steps. Requires version 20.10 (API 1.40) or later.
- [Podman]. Requires version 3.4.0 or later.

## Installation

```sh
cargo install cross --git https://github.com/cross-rs/cross
```

It's also possible to directly download the pre-compiled [release
binaries](https://github.com/cross-rs/cross/releases) or use
[cargo-binstall](https://github.com/cargo-bins/cargo-binstall).

## Usage

`cross` has the exact same CLI as [Cargo](https://github.com/rust-lang/cargo)
but relies on Docker or Podman. For Docker, you'll have to start
the daemon before you can use it.

```
# (ONCE PER BOOT, on Linux)
# Start the Docker daemon, if it's not already running using systemd
# on WSL2 and other systems using SysVinit, use `sudo service docker start`.
$ sudo systemctl start docker

# MAGIC! This Just Works
$ cross build --target aarch64-unknown-linux-gnu

# EVEN MORE MAGICAL! This also Just Works
$ cross test --target mips64-unknown-linux-gnuabi64

# Obviously, this also Just Works
$ cross rustc --target powerpc-unknown-linux-gnu --release -- -C lto
```

Additional documentation can be found on the
[wiki](https://github.com/cross-rs/cross/wiki) or the `docs/` subfolder.

## Configuration

### Configuring cross behavior

You have four options to configure `cross`. All of these options use the TOML
format for configuration and the possible configuration values are documented
[here][config_file].

#### Option 1: Configuring `cross` directly in your `Cargo.toml`

You can directly set [configuration values][config_file] in your `Cargo.toml`
file, under the `[workspace.metadata.cross]` table, i.e. key prefix. An example
config snippet would look like this:

```toml,cargo
[workspace.metadata.cross.target.aarch64-unknown-linux-gnu]
# Install libssl-dev:arm64, see <https://github.com/cross-rs/cross/blob/main/docs/custom_images.md#adding-dependencies-to-existing-images>
pre-build = [
    "dpkg --add-architecture $CROSS_DEB_ARCH",
    "apt-get update && apt-get --assume-yes install libssl-dev:$CROSS_DEB_ARCH"
]
[workspace.metadata.cross.target.armv7-unknown-linux-gnueabi]
image = "my/image:latest"
[workspace.metadata.cross.build]
env.volumes = ["A_DIRECTORY=/path/to/volume"]
```

#### Option 2: Configuring `cross` via a `Cross.toml` file

You can put your [configuration][config_file] inside a `Cross.toml` file
in your project root directory.

#### Option 3: Using `CROSS_CONFIG` to specify the location of your configuration

By setting the `CROSS_CONFIG` environment variable, you can tell `cross` where
it should search for the config file. This way you are not limited to a
`Cross.toml` file in the project root.

#### Option 4: Configuring `cross` through environment variables

Besides the TOML-based configuration files, config can be passed through
[environment variables][docs_env_vars], too.


### Docker in Docker

When running `cross` from inside a container, `cross` needs access to
the hosts docker daemon itself. This is normally achieved by mounting the
docker daemons socket `/var/run/docker.sock`. For example:

```
$ docker run -v /var/run/docker.sock:/var/run/docker.sock -v .:/project \
  -w /project my/development-image:tag cross build --target mips64-unknown-linux-gnuabi64
```

The image running `cross` requires the rust development tools to be installed.

With this setup `cross` must find and mount the correct host paths into the
container used for cross compilation. This includes the original project
directory as well as the root path of the parent container to give access to
the rust build tools.

To inform `cross` that it is running inside a container set
`CROSS_CONTAINER_IN_CONTAINER=true`.

A development or CI container can be created like this:

```
FROM rust:1

# set CROSS_CONTAINER_IN_CONTAINER to inform `cross` that it is executed from within a container
ENV CROSS_CONTAINER_IN_CONTAINER=true

# install `cross`
RUN cargo install cross

...

```

**Limitations**: Finding the mount point for the containers root directory is
currently only available for the overlayfs2 storage driver. In order to access
the parent containers rust setup, the child container mounts the parents
overlayfs. The parent must not be stopped before the child container, as the
overlayfs can not be unmounted correctly by Docker if the child container still
accesses it.


### Explicitly choose the container engine

By default, `cross` tries to use [Docker] or [Podman], in that order.
If you want to choose a container engine explicitly, you can set the
binary name (or path) using the `CROSS_CONTAINER_ENGINE`
environment variable.

For example in case you want use [Podman], you can set `CROSS_CONTAINER_ENGINE=podman`.


## Supported targets

A target is considered as “supported” if `cross` can cross compile a
“non-trivial” (binary) crate, usually Cargo, for that target.

Testing support (`cross test`) is more complicated. It relies on [QEMU]
emulation, so testing may fail due to QEMU bugs rather than bugs in your crate.
That said, a target has a ✓ in `test` column of the table below if it can run
the [`compiler-builtins`] test suite.

[QEMU]: https://www.qemu.org/
[`compiler-builtins`]: https://github.com/rust-lang-nursery/compiler-builtins

Also, testing is very slow. `cross test` runs units tests *sequentially* because
QEMU gets upset when you spawn multiple threads. This means that, if one of your
unit tests spawns threads, then it's more likely to fail or, worst, never
terminate.

The versions below are read from the published images.

<!-- to update, use `cargo xtask target-info` -->
<!-- versions:start -->
<table>
<tr><th colspan="7" align="left">Linux (glibc)</th></tr>
<tr><th>Target</th><th>glibc</th><th>Compiler</th><th>C++</th><th>Runner</th><th><code>test</code></th><th>Other tools</th></tr>
<tr><td><code>aarch64-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>aarch64-unknown-linux-gnu:centos</code> [4]</td><td>2.17</td><td>GCC 4.8.5</td><td>✓</td><td>QEMU 4.2.1</td><td>✓</td><td><details><summary>CentOS 7</summary><table><tr><td>binutils</td><td>2.27</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>3.4.2</td></tr></table></details></td></tr>
<tr><td><code>aarch64_be-unknown-linux-gnu</code></td><td>2.36</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.47</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>arm-unknown-linux-gnueabi</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>arm-unknown-linux-gnueabihf</code></td><td>2.17</td><td>GCC 8.5.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>8.5.0</td></tr><tr><td>binutils</td><td>2.32</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>armv5te-unknown-linux-gnueabi</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>armv7-unknown-linux-gnueabi</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>armv7-unknown-linux-gnueabihf</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>i586-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>i686-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>loongarch64-unknown-linux-gnu</code></td><td>2.36</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.47</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>mips-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 12.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>12.4.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>mips64-unknown-linux-gnuabi64</code></td><td>2.39</td><td>GCC 12.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>12.4.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>mips64el-unknown-linux-gnuabi64</code></td><td>2.35</td><td>GCC 10.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 22.04</summary><table><tr><td>GFortran</td><td>10.3.0</td></tr><tr><td>binutils</td><td>2.38</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>14.0.0</td></tr></table></details></td></tr>
<tr><td><code>mipsel-unknown-linux-gnu</code></td><td>2.35</td><td>GCC 10.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 22.04</summary><table><tr><td>GFortran</td><td>10.3.0</td></tr><tr><td>binutils</td><td>2.38</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>14.0.0</td></tr></table></details></td></tr>
<tr><td><code>powerpc-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>powerpc64-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>powerpc64le-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>riscv64gc-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>s390x-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>sparc64-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>thumbv7neon-unknown-linux-gnueabihf</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>x86_64-unknown-linux-gnu</code></td><td>2.39</td><td>GCC 13.3.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>x86_64-unknown-linux-gnu:centos</code> [4]</td><td>2.17</td><td>GCC 4.8.5</td><td>✓</td><td>QEMU 4.2.1</td><td>✓</td><td><details><summary>CentOS 7</summary><table><tr><td>GFortran</td><td>4.8.5</td></tr><tr><td>binutils</td><td>2.27</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>3.4.2</td></tr></table></details></td></tr>
<tr><th colspan="7" align="left">Linux (musl)</th></tr>
<tr><th>Target</th><th>musl</th><th>Compiler</th><th>C++</th><th>Runner</th><th><code>test</code></th><th>Other tools</th></tr>
<tr><td><code>aarch64-unknown-linux-musl</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>arm-unknown-linux-musleabi</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>arm-unknown-linux-musleabihf</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>armv5te-unknown-linux-musleabi</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>armv7-unknown-linux-musleabi</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>armv7-unknown-linux-musleabihf</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>i586-unknown-linux-musl</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>i686-unknown-linux-musl</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>loongarch64-unknown-linux-musl</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.47</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>riscv64gc-unknown-linux-musl</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.47</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>x86_64-unknown-linux-musl</code></td><td>1.2.5</td><td>GCC 14.4.0</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>14.4.0</td></tr><tr><td>binutils</td><td>2.45</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><th colspan="7" align="left">Android (bionic)</th></tr>
<tr><th>Target</th><th>API</th><th>Compiler</th><th>C++</th><th>Runner</th><th><code>test</code></th><th>Other tools</th></tr>
<tr><td><code>aarch64-linux-android</code> [1]</td><td>28 (Android 9)</td><td>Clang 14.0.6</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>arm-linux-androideabi</code> [1]</td><td>28 (Android 9)</td><td>Clang 14.0.6</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>armv7-linux-androideabi</code> [1]</td><td>28 (Android 9)</td><td>Clang 14.0.6</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>i686-linux-android</code> [1]</td><td>28 (Android 9)</td><td>Clang 14.0.6</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>thumbv7neon-linux-androideabi</code> [1]</td><td>28 (Android 9)</td><td>Clang 14.0.6</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>x86_64-linux-android</code> [1]</td><td>28 (Android 9)</td><td>Clang 14.0.6</td><td>✓</td><td>QEMU 10.1.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><th colspan="7" align="left">Windows</th></tr>
<tr><th>Target</th><th>MinGW-w64</th><th>Compiler</th><th>C++</th><th>Runner</th><th><code>test</code></th><th>Other tools</th></tr>
<tr><td><code>i686-pc-windows-gnu</code></td><td>11.0.1</td><td>GCC 13.2.0</td><td>✓</td><td>Wine 10.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.2.0</td></tr><tr><td>binutils</td><td>2.41.90</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>x86_64-pc-windows-gnu</code></td><td>11.0.1</td><td>GCC 13.2.0</td><td>✓</td><td>Wine 10.0</td><td>✓</td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>13.2.0</td></tr><tr><td>binutils</td><td>2.41.90</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><th colspan="7" align="left">BSD</th></tr>
<tr><th>Target</th><th>libc</th><th>Compiler</th><th>C++</th><th>Runner</th><th><code>test</code></th><th>Other tools</th></tr>
<tr><td><code>aarch64-unknown-freebsd</code></td><td>1.6</td><td>GCC 13.3.0</td><td>✓</td><td>N/A</td><td></td><td><details><summary>Ubuntu 20.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.40</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>10.0.0</td></tr></table></details></td></tr>
<tr><td><code>i686-unknown-freebsd</code></td><td>1.6</td><td>GCC 13.3.0</td><td>✓</td><td>N/A</td><td></td><td><details><summary>Ubuntu 20.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.40</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>10.0.0</td></tr></table></details></td></tr>
<tr><td><code>x86_64-unknown-dragonfly</code> [2] [3]</td><td>6.0.1</td><td>GCC 10.3.0</td><td>✓</td><td>N/A</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>10.3.0</td></tr><tr><td>binutils</td><td>2.32</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>x86_64-unknown-freebsd</code></td><td>1.6</td><td>GCC 13.3.0</td><td>✓</td><td>N/A</td><td></td><td><details><summary>Ubuntu 20.04</summary><table><tr><td>GFortran</td><td>13.3.0</td></tr><tr><td>binutils</td><td>2.40</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>10.0.0</td></tr></table></details></td></tr>
<tr><td><code>x86_64-unknown-netbsd</code> [3]</td><td>9.5.0</td><td>GCC 9.4.0</td><td>✓</td><td>N/A</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>9.4.0</td></tr><tr><td>binutils</td><td>2.36.1</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><th colspan="7" align="left">Solaris and illumos</th></tr>
<tr><th>Target</th><th>libc</th><th>Compiler</th><th>C++</th><th>Runner</th><th><code>test</code></th><th>Other tools</th></tr>
<tr><td><code>sparcv9-sun-solaris</code></td><td>1.23</td><td>GCC 8.4.0</td><td>✓</td><td>N/A</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>8.4.0</td></tr><tr><td>binutils</td><td>2.38</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>x86_64-pc-solaris</code></td><td>1.23</td><td>GCC 8.4.0</td><td>✓</td><td>N/A</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>8.4.0</td></tr><tr><td>binutils</td><td>2.38</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>x86_64-unknown-illumos</code></td><td>1.23</td><td>GCC 8.4.0</td><td>✓</td><td>N/A</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>GFortran</td><td>8.4.0</td></tr><tr><td>binutils</td><td>2.38</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><th colspan="7" align="left">Bare metal</th></tr>
<tr><th>Target</th><th>newlib</th><th>Compiler</th><th>C++</th><th>Runner</th><th><code>test</code></th><th>Other tools</th></tr>
<tr><td><code>thumbv6m-none-eabi</code></td><td>4.4.0</td><td>GCC 13.2.1</td><td></td><td>QEMU 10.1.0</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>thumbv7em-none-eabi</code></td><td>4.4.0</td><td>GCC 13.2.1</td><td></td><td>QEMU 10.1.0</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>thumbv7em-none-eabihf</code></td><td>4.4.0</td><td>GCC 13.2.1</td><td></td><td>QEMU 10.1.0</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>thumbv7m-none-eabi</code></td><td>4.4.0</td><td>GCC 13.2.1</td><td></td><td>QEMU 10.1.0</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>thumbv8m.base-none-eabi</code></td><td>4.4.0</td><td>GCC 13.2.1</td><td></td><td>QEMU 10.1.0</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>thumbv8m.main-none-eabi</code></td><td>4.4.0</td><td>GCC 13.2.1</td><td></td><td>QEMU 10.1.0</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><td><code>thumbv8m.main-none-eabihf</code></td><td>4.4.0</td><td>GCC 13.2.1</td><td></td><td>QEMU 10.1.0</td><td></td><td><details><summary>Ubuntu 24.04</summary><table><tr><td>binutils</td><td>2.42</td></tr><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>18.1.3</td></tr></table></details></td></tr>
<tr><th colspan="7" align="left">WebAssembly</th></tr>
<tr><th>Target</th><th>emscripten</th><th>Compiler</th><th>C++</th><th>Runner</th><th><code>test</code></th><th>Other tools</th></tr>
<tr><td><code>wasm32-unknown-emscripten</code></td><td>3.1.74</td><td>Clang 20.0.0</td><td>✓</td><td>N/A</td><td>✓</td><td><details><summary>Ubuntu 22.04</summary><table><tr><td>CMake</td><td>3.23.1</td></tr><tr><td>libclang</td><td>14.0.0</td></tr></table></details></td></tr>
</table>
<!-- versions:end -->

[1] Only works with native tests, that is, tests that do not depend on the
    Android Runtime. For i686 some tests may fail with
    `assertion failed: signal(libc::SIGPIPE, libc::SIG_IGN) != libc::SIG_ERR`,
    see [issue #140](https://github.com/cross-rs/cross/issues/140).

[2] No `std` component available.

[3] The libc column shows the OS release the libc was taken from.

[4] Use the CentOS 7 image by setting
    `image = "ghcr.io/cross-rs/<target>:main-centos"` under `[target.<target>]`
    in `Cross.toml`.

Additional Dockerfiles for other targets can be found in
[cross-toolchains](https://github.com/cross-rs/cross-toolchains). These include
MSVC and Apple Darwin targets, which we cannot ship pre-built images of.


## Debugging

### QEMU_STRACE (v0.1.9+)

You can set the QEMU_STRACE variable when you use `cross run` to get a backtrace
of system calls from “foreign” (non x86_64) binaries.

```
$ cargo new --bin hello && cd $_

$ QEMU_STRACE=1 cross run --target aarch64-unknown-linux-gnu
9 brk(NULL) = 0x0000004000023000
9 uname(0x4000823128) = 0
(..)
9 write(1,0xa06320,14)Hello, world!
 = 14
9 sigaltstack(0x4000823588,(nil)) = 0
9 munmap(0x0000004000b16000,16384) = 0
9 exit_group(0)
```

## Minimum Supported Rust Version (MSRV)

This crate is guaranteed to compile on stable Rust 1.85.0 and up. It *might*
compile with older versions but that may change in any new patch release.

Some cross-compilation targets require a later Rust version.

### Xargo

"Xargo" is no longer supported since its maintenance was stopped a long time ago,
most of the functionality is available when using `build-std`.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  http://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.

## Code of Conduct

Contribution to this crate is organized under the terms of the [Rust Code of
Conduct][CoC], the maintainer of this crate, the [cross-rs] team, promises
to intervene to uphold that code of conduct.

[CoC]: CODE_OF_CONDUCT.md
[cross-rs]: https://github.com/cross-rs
[Docker]: https://www.docker.com
[Podman]: https://podman.io
[Matrix room]: https://matrix.to/#/#cross-rs:matrix.org
[docker_install]: https://github.com/cross-rs/cross/wiki/Getting-Started#installing-a-container-engine
[binfmt_misc]: https://www.kernel.org/doc/html/latest/admin-guide/binfmt-misc.html
[config_file]: ./docs/config_file.md
[docs_env_vars]: ./docs/environment_variables.md
