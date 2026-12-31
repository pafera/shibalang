# Applications and installers

`shibac bundle` makes something that you can give to people: an application and a disk image for
macOS. It reads `[bundle]` in `shiba.toml`:

```toml
[bundle]
identifier = "org.example.app"
product-name = "My App"
icon = "icons/icon.icns"
```

```sh
shibac bundle                   # all that this system can make
shibac bundle --targets app     # only the application
```

The results are in `target/shiba/bundle/`. All keys are in [§12.5 of the
specification](spec/07-packages-testing.md).

## Files

Files that the program needs go into `[resources]`:

```toml
[resources]
"assets/**" = "assets/"
"bin/tool-{target}{exe}" = "tool{exe}"
```

An application has them in `Contents/Resources`, but programs, whose places end in `{exe}`, beside
its own program in `Contents/MacOS`. `resource_dir` and `resolve_external_bin` of `rs_tauri` find
both. A program that looks beside itself does not find `Contents/Resources`.

## A front end

If a tool as Vite makes the pages that the program shows, name them:

```toml
[bundle.front-end]
dir = "../dist"
command = "npm run build"
command-dir = ".."
```

`shibac bundle` stops if `dir` is empty. It does not run `command`, which may do anything on your
computer, but shows it. `shibac bundle --run-before` runs it first. Read the command of a project
that is not yours before you do that.

## Signing on macOS

Without more, an application has an ad hoc signature. It runs on your computer. On others, macOS
asks the user to allow it in System Settings after it was downloaded.

To sign with a certificate of your keychain, name it. `security find-identity -v -p codesigning`
lists yours:

```toml
[bundle.macos]
signing-identity = "Developer ID Application: Example (ABCDE12345)"
entitlements = "app.entitlements"
```

`shiba.toml` never has a key or a password. `shibac` does not notarize: do that with
`xcrun notarytool submit <image> --wait` and `xcrun stapler staple <image>`.

## Coming from Tauri

`shibac import` writes the table from `tauri.conf.json`, and `PORT.md` names what it leaves out:

- `msi`, `deb`, `rpm` and `AppImage`;
- the updater and its files;
- notarizing, and signing on Windows;
- the look of the window of a disk image.
