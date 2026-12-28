# Building for another platform

`shibac` can build for a platform other than the one it runs on. It needs a C compiler for that platform, because C code and the final link go through it. This page builds for an Intel Mac on an Apple silicon Mac. For WebAssembly, see [architecture.md](architecture.md#webassembly).

## Add the target

Do this once:

```sh
export SHIBA_CC_X86_64_APPLE_DARWIN="clang -arch x86_64"
shibac target add x86_64-apple-darwin
```

This builds the C runtime for the target and records it in `~/.shiba/targets.toml`. If `SHIBA_HOME` is set, the file is there instead.

For any other target, name the C compiler in `SHIBA_CC_<TRIPLE>`, in capitals with `_` for `-`. You can also put a compiler called `<triple>-cc` on `PATH`.

## Build

```sh
shibac build --release --target x86_64-apple-darwin
```

The program is written to `target/shiba/x86_64-apple-darwin/release/`.

Keep `SHIBA_CC_X86_64_APPLE_DARWIN` set if a package contains C code. Without it the build stops with `E1014`.

## Check only

To find errors in code for another platform, you need neither a compiler for it nor `target add`:

```sh
shibac check --target x86_64-pc-windows-msvc
```

This works on every system and for every target, Windows included. If a C header that you import includes a system header such as `<string.h>`, name the directory with the target's headers. Without it the check stops with `E1016`:

```sh
export SHIBA_CC_X86_64_UNKNOWN_LINUX_GNU="clang --sysroot=/path/to/sysroot"
export SHIBA_CC_X86_64_PC_WINDOWS_MSVC="clang -isystem /path/to/ucrt"
```

A check reads only the directories from these variables, relative to the folder you run it in. A build also asks that compiler where its headers are. `<stdint.h>`, `<stddef.h>`, `<limits.h>` and a few others need no directory.

On Debian and Ubuntu, `apt install libc6-dev-arm64-cross` puts the headers for 64-bit ARM Linux in `/usr/aarch64-linux-gnu/include`. Name that directory with `clang -isystem`.

## Packages that use OpenSSL

A package such as `tls` needs OpenSSL for the target. This script builds a static copy:

```sh
sh scripts/openssl-static.sh x86_64-apple-darwin
export PKG_CONFIG_PATH="$HOME/.cache/shiba/openssl/x86_64-apple-darwin/lib/pkgconfig"
export SHIBA_STATIC_C=openssl
```

`SHIBA_STATIC_C` lists the C libraries to link statically. Without `PKG_CONFIG_PATH`, the build finds the host's OpenSSL and the link fails.

## Check the result

```sh
lipo -info target/shiba/x86_64-apple-darwin/release/<name>    # the processor type
otool -L target/shiba/x86_64-apple-darwin/release/<name>      # the libraries it loads
arch -x86_64 target/shiba/x86_64-apple-darwin/release/<name>  # runs it, if Rosetta is installed
```

## Other targets

- **Linux:** the steps are the same with a Linux C compiler. `openssl-static.sh` accepts Linux targets, but building them from a Mac is not tested.
- **Windows:** programs for Windows must be built on Windows, but every system can check them. See [windows.md](windows.md).
