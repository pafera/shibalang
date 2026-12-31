# Applications and installers: `shibac bundle`

`shibac bundle` makes from a program what `tauri build` makes: an application and a disk image
for macOS, and an installer for Windows. It is for every package, and it knows nothing of Tauri
but its conventions. An installer of `shibac` must replace a program that Tauri's installer
installed, so names, folders and registry keys are those of Tauri v2 (`tauri-bundler` 2.11).

| Target | Made on | With | Result, below `target/shiba/bundle/` |
|---|---|---|---|
| `app` | macOS | `codesign`, `plutil` | `macos/<Product>.app` |
| `dmg` | macOS | `hdiutil`, `ditto` | `dmg/<Product>_<version>_<aarch64\|x64>.dmg` |
| `nsis` | Windows | `makensis` | `nsis/<Product>_<version>_<x64\|arm64\|x86>-setup.exe` |

Not made: `msi`, `deb`, `rpm`, `AppImage`. Not done: notarizing, updates.

## The table

`[bundle]` in `shiba.toml`. The keys have Tauri's names, with `-`; the values too.

- Everything but `identifier` has a default. `product-name`, `publisher` and `copyright` come from
  `[windows]` if they are not set, so a package names them once.
- The files come from `[resources]`. A place that ends in `{exe}` is a program, so it goes beside
  the main program (`Contents/MacOS`); all others are data (`Contents/Resources`). On Windows both
  are in one folder. `resource_dir` and `resolve_external_bin` of `rs_tauri` look there.
- All programs of the package are installed. The one that starts is that of `src/main.shiba`, or the one that
  `main` names.
- `[bundle.programs]` gives a program another name once it is installed. A package's name has no
  `-`, while a Rust program has one often; the new one must have the old name, as scripts, hooks and
  shortcuts have it.

The build is always a release build. `target/shiba/bundle` is outside of the folder of the build, so
no resource can have a place there.

## Errors

- What the text tells is checked whenever the manifest is read, on every system: `E1024` at the
  value.
- That the files are there, and that no two go to one place, is checked by `shibac bundle` before it
  compiles: `E1024` or, for `[resources]`, `E1022`.
- The command line and a missing tool are exit code 2. A tool that fails is exit code 3, or `E1024`
  if one value is behind it, as a signing identity is.

## Text of a project is not trusted

An imported project gives names, texts and files.

- No shell runs for a bundle. Tools of macOS are called by their whole path.
- A name of a product, a publisher or a folder is a plain file name on every system, without `$` where
  NSIS reads it as more than a character.
- The property list has all values escaped. A file of the project (`info-plist`) goes over it, but
  cannot name another program or identifier, nor an older macOS than the programs need.
- Files that the table names are in the package, also after links are followed.
- `command` in `[bundle.front-end]` is code of the project. It runs with `--run-before` only.
  Otherwise the front end has to be there, and the command is told.

## To try on Windows

A project whose names no real program has, so that nothing of the computer is replaced. With any
`src/main.shiba` that waits for a key, `shibac bundle` makes the installer.

```toml
[package]
name = "shiba_bundle_trial"
version = "1.0.0"

[bundle]
identifier = "org.example.shiba-bundle-trial"
product-name = "Shiba Bundle Trial"
publisher = "Shiba Bundle Trial Publisher"

[bundle.nsis]
install-mode = "currentUser"
webview2 = "skip"
```

Check first that nothing named "Shiba Bundle Trial" is in the list of programs, the start menu or on
the desktop.

1. Install with `/S`: `%LOCALAPPDATA%\Shiba Bundle Trial`, the entry in the list of programs, and the
   shortcuts in the start menu and on the desktop, which start the program; the first has the
   identifier (`Get-StartApps`).
2. Raise the version, start the program and install again with `/S`: the program was closed, and the new
   version is there. The old version with `/S` then: a message in the console if it was built with
   `allow-downgrades = false`, else it is installed. `cmd /c start /wait` shows the message.
3. Put a file of your own into the folder and uninstall with `uninstall.exe /S`, which returns before it
   is done: after some seconds the program, the entry and the shortcuts are gone, and your file is still
   there. The key `HKCU\Software\Shiba Bundle Trial Publisher` stays.
4. The same with the windows, and once with `install-mode = "perMachine"` on a computer for tests: is the
   shortcut gone after uninstalling?

## Signing

The table has the name of an identity, never a key or a password: there is no key for one, and an
unknown key is an error. `codesign` finds the certificate in the user's keychain. Without an
identity the signature is ad hoc (`-`), as macOS on Apple's processors refuses a downloaded program
without any. Tauri does not sign then. The programs inside are signed first, then the whole. As in
Tauri, all get the hardened runtime and the entitlements, and an image is signed only with a real
identity.

## The oldest macOS

A linker takes the version of the computer that it runs on, so a program would start on no older
one. `shibac bundle` sets `MACOSX_DEPLOYMENT_TARGET` to `minimum-system-version`; the default is that
of the environment, else 11.0. It reads from the finished programs what they need, and stops if one of
them, as a helper that is a file of the project, needs a newer macOS than `LSMinimumSystemVersion`
would say. An `info-plist` may raise that value and not lower it.

## The installer for Windows

`shibac` writes a script for NSIS, `installer.nsi`, and runs `makensis` on it. The part that is the
same for all programs is `runtime/nsis/installer.nsi`. It is a part
of the runtime library, for which RUNTIME-EXCEPTION.md holds. It was written after Tauri's template:
names, pages, registry keys and the order of the steps follow that, and some lines are the same, so
`runtime/nsis/NOTICE` has Tauri's MIT notice. The code for shortcuts and versions is new. What others
rely on has Tauri's names and values:

| | |
|---|---|
| Folder | `%LOCALAPPDATA%\<Product>`, `%ProgramFiles%\<Product>`; that of an installed version first, `/D=` before it |
| `Software\Microsoft\Windows\CurrentVersion\Uninstall\<Product>` | `DisplayName`, `DisplayIcon`, `DisplayVersion`, `Publisher`, `InstallLocation`, `UninstallString`, `MainBinaryName`, `EstimatedSize`, `NoModify`, `NoRepair`, the addresses |
| `Software\<Publisher>\<Product>` | the folder |
| Files | `uninstall.exe`, `<Product>.lnk` |
| Options | `/S`, `/P`, `/D=`, `/NS`, `/UPDATE`, `/R`, `/ARGS`; `/DELETEAPPDATA` of the uninstaller |
| For hooks | the four macros and `NSIS_HOOK_PREFINISHPAGE`; `$INSTDIR`, `$UpdateMode`, `$PassiveMode`, `$NoShortcutMode`, `$DeleteAppDataCheckboxState`, `$AppStartMenuFolder`, `$OldMainBinaryName`; the defines from `PRODUCTNAME` to `UNINSTKEY`; `CheckIfAppIsRunning` |

So an installer replaces the program of Tauri's installer and the other way round, if product name,
publisher and install mode are the same.

Different from Tauri:

- Running programs are found and closed with Windows' Restart Manager, all of them and not only the
  main one, as an open helper cannot be replaced either. No plugin is needed that NSIS does not have.
- WebView2 is downloaded by Windows' own `urlmon`, since NSIS' plugin has no TLS.
- The texts that are not NSIS' own are in English in every language.
- Pinned shortcuts are not unpinned. There is no page for a licence, no choice of the language, and
  no move from an `msi`.

The compiler expands `${NAME}` and `$%NAME%` in every text, and `$$` before them does not stop it. So
`$` before `{`, `%` or `\`, or at the end, is refused, and so are line ends and all characters that
control something. All else is escaped (`$$`, `$\"`, `` $\` ``).
A name of a file that Windows would change is refused too, as the uninstaller would not find it.

As in Tauri:

- The WebView2 installer comes from Microsoft's address over HTTPS and runs without a check of its
  signature.
- The page about an installed version runs the uninstaller that the registry names. For one user that
  is a value which each program of the user can write, and it runs with the user's rights only; for the
  whole computer it takes an administrator to write it.
- The installer is a 32-bit program. A shortcut counts as ours if Windows gives it the path of the
  program for the shortcut, with the same call and comparison as Tauri. If Windows gives a 32-bit program
  `Program Files (x86)` for one in `Program Files`, the shortcut of a `perMachine` program stays after
  uninstalling, for both. Not tried on Windows yet.
- Registry keys that only Tauri's installer writes, for schemes of links and kinds of files, stay when
  this installer replaces it.

What the registry says of the old program is a name without `*`, `?`, `:` and separators, and its
folder a whole path without `*` and `?`; anything else is ignored, as it goes into `Delete`.

## Where the tools run

`makensis` looks for the files that a script includes in its working directory first, and one there
can run commands. So each run of `makensis`, `codesign` and `hdiutil` has a new folder with a random
name, `bundle/.stage-*`, that has only what `shibac` put there. The script to read,
`nsis/<processor>/installer.nsi`, is written into an emptied folder and is not the one that is
compiled. `makensis` runs with `-NOCONFIG`, so no `nsisconf.nsh` is read, neither that beside NSIS, nor
of the user, nor of `NSISCONFDIR`. `NSISDIR` is left to the user: it says where NSIS itself is.

`installer-hooks` is code of the project, and NSIS has commands that run a program while the script is
compiled (`!system`). A build runs the project's `build.shiba` already, so there is no option to allow
it, but the command says so before it starts `makensis`.

What a tool makes is checked and gets its name when it is whole. The old one is moved into the stage
before, and deleted last; if the new one cannot get its place, the old one goes back. No symbolic link
in the output folder is followed, and the folder of all builds itself cannot be one.

On Unix the command works in a second process. If a signal stops it on macOS while a tool runs, the
first sends the tool SIGINT, waits up to 8 seconds, detaches the image that `hdiutil` had mounted, and
removes the folder. Only what does not end is killed, and only an image that stays in use is detached by
force, as macOS warns the user of both. A second signal ends all at once and leaves the folder to the
next run.
