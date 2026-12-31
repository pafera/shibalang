# shibalang on Windows

`shibac.exe` runs on Windows 10 and 11 (x64) and builds native `.exe` programs for
`x86_64-pc-windows-msvc`, the same target Rust uses by default there. No WSL is
needed.

To install it, download `shibalang-<version>-x86_64-pc-windows-msvc-setup.exe` from the
[releases page](https://github.com/pafera/shibalang/releases). It installs for your user
only and needs no administrator. It adds `shibac` to your `PATH`, and offers to install
clang and the Visual Studio Build Tools when they are missing. To uninstall it, use
Settings > Apps.

The next section is for building `shibac` from source.

## Set up

### 1. Install the tools

In PowerShell:

```powershell
winget install Microsoft.PowerShell Git.Git Rustlang.Rustup pkgconf.pkgconf ShiningLight.OpenSSL.Dev
winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

| Tool | Used for |
|---|---|
| PowerShell 7 | the setup scripts |
| Visual Studio 2022 Build Tools, with the C++ workload | the linker, the C runtime (UCRT) and the Windows SDK libraries |
| rustup | building `shibac`; `rust-toolchain.toml` picks the Rust version |
| Git for Windows | the repository, and `sh` for its shell scripts |
| pkgconf | packages that find a C library through `pkg-config`; optional |
| OpenSSL | the `tls` and `rs_ring` packages; optional |

### 2. Install LLVM 23.1

`shibac` uses LLVM's `clang` to compile its runtime and to link programs, and LLVM
itself for `--release` builds. Get the release archive. The LLVM that `winget`
installs has no `llvm-config` and no static libraries, so it cannot build the release
backend.

1. Download `clang+llvm-23.1.7-x86_64-pc-windows-msvc.tar.xz` (0.9 GB) from the
   [LLVM release page](https://github.com/llvm/llvm-project/releases/tag/llvmorg-23.1.7).
2. Extract it to `C:\llvm` with 7-Zip or `tar -xf`.
3. Set these variables once:

```powershell
$bin = 'C:\llvm\clang+llvm-23.1.7-x86_64-pc-windows-msvc\bin'
[Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path', 'User') + ";$bin", 'User')
[Environment]::SetEnvironmentVariable('LIBCLANG_PATH', $bin, 'User')
[Environment]::SetEnvironmentVariable('LLVM_SYS_231_PREFIX', 'C:\llvm\llvm-sys-prefix', 'User')
```

Open a new PowerShell 7 window (`pwsh`), so that it sees the new variables.

To skip the release backend, run `winget install LLVM.LLVM` instead of these steps, and
pass `-Cranelift` in the next one.

### 3. Build and install

From the repository root:

```powershell
pwsh scripts/setup-llvm-windows.ps1 -Llvm C:\llvm\clang+llvm-23.1.7-x86_64-pc-windows-msvc   # once
pwsh scripts/install-windows.ps1
```

The first script adds the few libraries the LLVM archive lacks and writes
`C:\llvm\llvm-sys-prefix`. The second builds `shibac`, installs it with its runtime
and `std\` into `%USERPROFILE%\bin`, and adds that directory to your user `PATH`. If
OpenSSL is installed, it also writes the `openssl.pc` file that `pkg-config` needs.

Open a new terminal and check:

```powershell
shibac version
```

Options of `install-windows.ps1`:

- `-Cranelift` builds without the LLVM backend.
- `-NoPath` leaves `PATH` alone. `scripts/add-user-path.ps1` adds the directory later.
- `$env:SHIBA_PREFIX` chooses another install directory.

You can reinstall while `shibac.exe` is running: the script moves the old file aside.

## Use

The commands in the [README](../README.md) work the same way:

```powershell
shibac new hello
cd hello
shibac run
shibac build --release     # writes target\shiba\release\hello.exe
```

What is different on Windows:

- **File names.** A program is `<name>.exe`, a static library `<name>.lib` and a
  `cdylib` `<name>.dll`. A program that links with the DLL names its import library,
  `<name>.dll.lib`.
- **Text.** Strings, arguments, variables and paths are UTF-8 in the program. The
  runtime converts them to and from UTF-16. Console output is UTF-8, and `\n` is
  written as it is.
- **Paths.** `std::path` follows Rust's Windows rules. `\` and `/` both separate, `C:\x`
  is absolute, and `\x` and `C:x` are not. Paths longer than `MAX_PATH` work.
- **Exit codes.** A panic exits with 101. An abort and a stack overflow exit with 3. A crash exits
  with the Windows status code, such as `0xC0000005` for an access violation.
- **Panic locations** use `/`, as on other platforms.
- **Signals.** Ctrl-C is `Interrupt`. Ctrl-Break, log-off and shutdown are `Terminate`.
  Closing the console is `Hangup` if the program catches that, and otherwise
  `Terminate`.
- **Child processes.** Any signal sent to a child ends it with exit code 1, like Rust's
  `Child::kill`. A process group is a Job Object. `.bat` and `.cmd` files run through
  `cmd.exe`.
- **Icon, version and manifest.** `[windows]` in `shiba.toml` gives a program all three:

  ```toml
  [windows]
  icon = "icons/icon.ico"
  product-name = "My App"
  company-name = "Me"
  copyright = "Copyright 2026 Me"
  ```

  Without a `manifest` key, the program gets a default manifest with Common Controls 6,
  which dialogs in the current style need. An empty `[windows]` table is enough for that.
  The windows of the `webview` package use the icon. See
  [SPEC §12.2](spec/07-packages-testing.md).
- **Release builds.** A `shibac` installed with `-Cranelift` fails on `--release` with
  `E1018`, unless `shiba.toml` says:

  ```toml
  [profile.release]
  backend = "cranelift"
  ```

## Limits

| Area | State |
|---|---|
| File watching (`fs::Watcher`) | not supported |
| `fs::Dir` (opening files relative to a directory) | not supported |
| Unix permission bits, users, `umask`, resource limits | not supported; Windows files only have the read-only flag |
| Symbolic links | need Developer Mode or an elevated shell, as in Rust |
| `TcpStream::shutdown(Shutdown::Read)` | does not wake a thread that is waiting in a read; `Shutdown::Both` does |
| Writing to a TCP connection that the other side closed | can discard what was received and not yet read; read first |
| A C++ exception, or a C `longjmp`, that passes a shiba function | does not drop what that function holds; a panic does |
| `--sanitize` | not available |
| `shibac daemon` | not available; every command compiles by itself |
| Other targets | building from Windows for another Windows target, or for Windows from another system, is `E1017`; `shibac check --target x86_64-pc-windows-msvc` works on every system |

## How it works

This section is for contributors.

- **Runtime.** `rt.c`, `entry.c` and `thread.c` in `runtime/shiba_rt/` are written for
  POSIX, with a few `_WIN32` branches. `runtime/shiba_rt/win/include/` holds stand-in
  POSIX headers, and `win/*.c` implements them:

  | File | Contents |
  |---|---|
  | `common.c` | UTF-8 and UTF-16 conversion, error codes |
  | `fd.c` | file descriptors and console input and output |
  | `fs.c`, `rmtree.c` | files, directories, links, locks, memory maps; `remove_dir_all` |
  | `net.c` | sockets on Winsock; the poller uses the AFD driver and an I/O completion port, as Rust's `mio` does |
  | `proc.c`, `pty.c` | child processes; pseudo-terminals on ConPTY |
  | `pthread.c` | threads, locks and clocks |
  | `sys.c` | environment, random bytes, console events, stack overflow; stubs for calls that only Unix has |

- **Compiling the runtime.** `crates/shiba_link/build.rs` compiles it with `clang` for
  `x86_64-pc-windows-msvc`, against the dynamic UCRT. `clang` keeps the GNU extensions
  that the runtime uses.
- **Linking.** `shibac` links through `clang`, which finds the MSVC linker and the SDK.
  Programs get an 8 MiB main-thread stack, as on Linux and macOS. The link is
  reproducible: equal inputs give equal bytes.
- **Resources.** `crates/shiba_pkg/src/windows.rs` reads the icon and writes the `.res`
  file that goes to the linker with the objects, so no `rc.exe` is needed.
- **Finding tools.** `shibac` looks for `clang` and `llvm-ar` on `PATH`, then in
  `%ProgramFiles%\LLVM\bin`.
- **Unwinding.** Windows object files have no `__start_` and `__stop_` symbols. Unwind
  records go to the section `.shiba_unw$m`, between markers in `.shiba_unw$a` and
  `.shiba_unw$z`. A panic jumps to its catch point with the UCRT's `longjmp`, called so that it does
  not unwind through Windows' own exception handling. LLVM code
  has landing pads, as elsewhere: for the MSVC target LLVM writes the Itanium call-site table
  as the function's handler data. The runtime walks the frames with `RtlVirtualUnwind`, reads
  that table and jumps to each pad (`forced_unwind` in `thread.c`).
- **`shibac` itself.** With LLVM on, `shibac` links the static C runtime, because the LLVM
  archive is built that way. To build by hand:

  ```powershell
  $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
  cargo build --release -p shibac --features llvm
  ```

### Test the compiler

```powershell
cargo test --workspace --no-default-features
```

This is what CI runs on Windows: no LLVM backend, and tests that need Unix tools are
`#[cfg(unix)]`. A fixture that tests Unix-only behaviour starts with
`//! windows: skip <reason>`.

## Troubleshooting

| Problem | What to do |
|---|---|
| `no LLVM 23.1 found` | open a new terminal so `LLVM_SYS_231_PREFIX` is set, and run `setup-llvm-windows.ps1` first |
| `no clang on PATH`, or the linker is not found | build a C file with `clang hello.c -o hello.exe`; if that fails, check LLVM and the C++ workload |
| `shibac` is not found | open a new terminal; the old one has the old `PATH` |
| `pkg-config --cflags openssl failed` | install OpenSSL, then run `install-windows.ps1` again |
| `E1018` on `--release` | see "Release builds" above |
| running scripts is disabled | `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`; unblock a downloaded zip in its Properties before you unpack it |
| snapshot or fixture tests fail after an edit | save files with LF line endings, which the repository uses everywhere |
| builds are slow | exclude the `target` directory from Defender, which scans every new object file and `.exe` |
