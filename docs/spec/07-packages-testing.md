## 12. Package Manager

The package manager is part of `shibac` and works much like cargo.

### 12.1 Layout

```
mypkg/
  shiba.toml
  shiba.lock
  src/
    main.shiba        // binary entry: fn main()
    lib.shiba         // library root
    bin/              // extra binaries, each named by a `[[bin]]`
  target/             // build output, gitignored
```

Tests go in `src/`, in the module they test or in a `*_tests.shiba` file.

### 12.2 Manifest

```toml
[package]
name = "mypkg"
version = "0.1.0"
edition = "2026"
description = ""
license = "MIT"
shibac = ">=0.1.11"                           # the compilers this package builds with

[dependencies]
http = "1.2"                                  # registry, semver caret by default
json5 = { version = "0.3", features = ["serde"] }
utils = { path = "../utils" }
fast = { git = "https://github.com/x/fast", rev = "abc123" }
httppkg = { path = "../http", package = "http" }  # package `http`, named `httppkg` here

[dependencies.c]
store = { header = "store.h", link = "store", pkg-config = "store" }
clib = { header = "clib.h", sources = ["src/clib.c"], include = ["include"], static = ["vendor/libclib.a"] }

[dependencies.rust]
shapes = { path = "../shapes", header = "shapes.h" }  # a crate with a C ABI (§8.3)

[dev-dependencies]
proptest = "0.4"

[features]
default = ["fast"]                            # on unless --no-default-features
fast = ["simd"]                               # a feature turns others on
simd = []
tls = []

[[bin]]
name = "tool"                                 # src/bin/tool.shiba unless `path` names it

[resources]                                   # copied beside the program by build and run
"assets/**" = "assets/"
"binaries/tool-{target}{exe}" = "tool{exe}"

[profile.debug]
opt = 0
backend = "cranelift"

[profile.release]
opt = 3
lto = "thin"
backend = "llvm"
panic = "abort"
overflow-checks = true
strip = true

[windows]                                     # what the program carries on Windows
icon = "icons/icon.ico"
manifest = "windows-app-manifest.xml"
product-name = "My App"
file-description = "Does what my app does"
company-name = "Me"
copyright = "Copyright 2026 Me"
```

`[dev-dependencies]` takes the same entries as `[dependencies]`, and every build has both, so the features that a dev-dependency asks for are always on. `dev_dependencies` is an alias.

`[lints]` takes `idioms` and `spellings`, each `allow` (the default: hidden, but counted), `warn` or `deny` (§11.3). A key or profile name that the manifest does not define is `E1003`, which names the nearest valid one.

**Profiles** are `debug` (Cargo's `dev` is accepted for it) and `release`. Any other `[profile.<name>]` is `E1003`, and both `dev` and `debug` is `E1008`. `shibac test` uses the debug profile, or with `--release` the release one.

- `backend` is `llvm` by default for `--release` and `cranelift` for debug. A `shibac` built with `--no-default-features` has no LLVM, so `--release` is `E1018` unless the profile says `backend = "cranelift"`.
- `panic` is `abort` (the default) or `unwind` (§5.7). It decides whether `catch_unwind` catches, and whether a main-thread panic drops before it ends the program. That gives exit code 101, or 134 if the profile names `abort`. A spawned thread unwinds under both.
- `opt` in a debug profile is one of these. Every level keeps the debug profile's overflow checks, `cfg(debug_assertions)`, `debug_assert` and `panic` setting.
  - `0` (the default): no optimizer, and one object per codegen unit, so an edit rebuilds only what changed.
  - `1`: Cranelift's optimizer, still per unit.
  - `2` or `3`: release's Cranelift inlining and optimization, with one object per package, so an edit rebuilds the whole package.
- `[profile.debug.deps] opt` (`dev.deps` too) gives `std` and the dependencies their own `opt`, as Cargo's `[profile.dev.package."*"] opt-level` does. With a package `opt` below `2`, their units are compiled at that level (`2`/`3` inlines within a unit, not across units), and an edit to the package rebuilds only the package's units. A package `opt` of `2` or more already covers them.
- `overflow-checks` is `true` by default in both profiles. `false` makes `+`, `-`, `*` and unary `-` wrap instead of panicking, in that profile only (§5.2). `wrapping_*`, `checked_*` and `saturating_*` keep their meaning.

- `lto` applies to the LLVM backend. `"thin"` (the default for an optimized build) optimizes a small program as one module, and a large one as partitions that are built in parallel and reused across builds (§11.6.3). `"fat"` optimizes one module at any size, which gives the slowest build and the smallest program. `"off"` leaves every symbol visible to the linker and removes nothing that is unused.

- `strip` is `true` (or `"symbols"`: the symbol table and debug info), `"debuginfo"` (debug info only) or `false` (or `"none"`), as in Cargo. It is `true` by default for `release` and `false` for `debug`. It applies to executables only, after the link, with `strip` or the tool `SHIBA_STRIP` names. A missing tool leaves the program as linked. A panic message and its location do not need symbols.

- `target-cpu` is unset (the default: `apple-m1` on aarch64 macOS, else LLVM's generic CPU), `"native"` (the host's CPU and features; `E1009` if the target is not the host), or an LLVM CPU name such as `"apple-m2"` or `"x86-64-v3"`. Only the LLVM backend reads it, and the program may not run on other CPUs.

**`[windows]`** gives the package's programs for Windows, test programs included, an icon, a version block and an application manifest. It changes nothing on another system or in a library, and a dependency's table has no effect. Without the table a program has none of the three.

| Key | Meaning |
|---|---|
| `icon` | an `.ico` file. It is icon 32512 (`IDI_APPLICATION`) of the program |
| `manifest` | an application manifest, UTF-8. The default one asks for Common Controls 6 and the user's own rights, and names Windows 10 and 11 as supported |
| `product-name` | the product; the default is the package's name |
| `file-description` | what Explorer and the Task Manager call the program; the default is the product's name |
| `company-name`, `copyright` | left out by default |

All keys are optional, and the version is that of `[package]`. Windows also has it as numbers of 16 bits, where one above 65535 is 65535. `check`, `build`, `run`, `test`, `bench` and `publish` read the two files, on every system. `E1023` is a file that is missing, outside the package or damaged, or a text with a control character or of more than 1000 characters. Of the manifest, its XML and its root element are checked, not what the other elements say. `shibac publish` includes both files.

`shibac` in `[package]` is a version requirement (§12.3) on the compiler; one that does not parse is `E1005`. Any package of the graph may have one. When this `shibac` is outside a range, every command (`check`, `build`, `fix`, `test`, `run`, …) stops with exit code 1 and one line: `` error[E1019]: `app` needs shibac >=0.1.11; this is shibac 0.1.10 ``.

A `[dependencies]` key is a package name (`[a-z][a-z0-9_]*`); any other key is `E1004`. It is the name that the package's paths use.

- `package = "name"` renames a dependency. The dependency's own manifest must declare `name` (without `package`, the key must be its name; `E1011`). The registry, the git and registry lock lookups and `shiba.lock` use `name`, so a rename does not change the lock.
- A dependency has the root's key as its name when the root lists it, and otherwise its package name. That dependency's own code still says `pkg::`, and other packages still use the key they wrote.
- A dependency may have the same name as a top module of the root (`src/audio` beside a dependency `audio`). The bare name is the dependency, and the root's module is `pkg::<name>`. A `use` binding of that name at the root still shadows the dependency.
- A dependency's name that is `std`, `pkg`, a top-level module of `std` or another package's name is `E1012`.

`[features]` names the package's features and what each turns on. A build has `default` on unless `--no-default-features`, plus every `--features` name (one the table does not define is a usage error) and, transitively, what those turn on. `cfg(feature = "default")` is true when that list is on, as in Cargo. `#[cfg(feature = "…")]` asks about that set. A name that a feature lists must be defined (`E1004`). `dep/feature` names a feature of the dependency `dep`.

Each package has its own features, as in Cargo. `#[cfg(feature = "…")]` in a dependency asks about that dependency's set only:

- It is everything the packages that depend on it ask for, with `features = ["…"]` in their entry or through a `dep/feature` that is on, and what those turn on.
- `default` is added unless every one of them says `default-features = false`.
- A feature that the dependency does not define is `E1004`.
- `--features` and `--no-default-features` are for the package being built, and `--features` takes no `dep/feature`. A feature of the same name in a dependency stays as it is.

**Optional dependencies** work as in Cargo. A dependency with `optional = true` is part of a build only when a feature turns it on:

```toml
[dependencies]
png = { version = "1", optional = true }
gzip = { version = "2", optional = true }

[features]
images = ["dep:png"]                          # turns `png` on
small = ["gzip/best"]                         # turns `gzip` on, with its feature `best`
fast = ["gzip?/fast"]                         # asks for `fast` only if `gzip` is on
```

- An optional dependency is also a feature of its own name, unless a feature list names it with `dep:`. Above, `--features gzip` works and `--features png` is a usage error. `gzip/best` turns that feature on too.
- One that is off is not compiled. Its `build.shiba` does not run, and its C libraries are not built or linked. Code that uses it goes behind `#[cfg(feature = "…")]`. Without that, its name is unknown (`E0405`, `E0409`), and a note says which feature turns it on.
- `?` looks only at the package's own entry: it does not matter that another package uses the same dependency.
- It is `E1004` when `dep:name` or `name?/feature` names no optional dependency, when a list names a dependency's own feature that `dep:` took away, and when no feature turns an optional dependency on.
- A dev-dependency cannot be optional (`E1002`). `build.shiba` sees no dependency, and `[dependencies.c]` entries have `feature` instead.
- `shibac tree` shows the dependencies that are on; it takes `--features` too.

Each `[[bin]]` is one more executable. Its `path` is that program's root module in place of `src/main.shiba`. The default is, as in Cargo, `src/main.shiba` for the package's own name, then `src/bin/<name>.shiba`, then `src/bin/<name>/main.shiba`. The package's other modules are shared as `pkg::…`, and a `[[bin]]` file is a module of no other program.

- `shibac build` builds the package's own program and then every `[[bin]]`, each to `target/shiba/<profile>/<name>`. `--bin <name>` builds or runs one.
- `shibac check` checks all of them and `shibac fix` fixes all. `shibac test` runs the tests of each (a `[[bin]]` file's are named `<name>::…`).
- `shibac run` with no `src/main.shiba` runs the only `[[bin]]`, or asks for `--bin`.

A `[dependencies.c]` entry with `feature = "tls"` is compiled, linked and bound by `import c` only when that feature is on. So the `import` and its callers go behind `#[cfg(feature = "tls")]`. The feature must be defined (`E1004`).

A `[dependencies.c]` entry has these keys:

| Key | Meaning |
|---|---|
| `header` | the header that `import c` binds |
| `sources` | C sources that `shibac` compiles with the target's C compiler and links |
| `include` | the directories of the header's own `#include`s |
| `static` | prebuilt archives |
| `link` | system libraries |
| `pkg-config` | a `pkg-config` package whose flags are added |

A dependency's `[dependencies.c]` entries (under its features, with paths relative to its own manifest) are compiled, linked and bound like the root's. So a library's C shim reaches the program that depends on it. `shibac publish` includes the files they name.

`[resources]` names files that the program needs beside it. After `shibac build` and `shibac run` have built a program, they copy those that are new or changed to the folder the program is in. `check`, `test` and `bench` copy nothing.

| Key, from the package's directory | What its value, from the program's folder, is |
|---|---|
| a file | its new place, or the folder that it goes to if the value is empty or ends in `/` |
| a folder | the folder that all in it goes to |
| a pattern | the folder that the files go to, each with its path below the part of the pattern before the first `*` |

- In a pattern, `*` is any text in a name, and `**` between two `/` or at the end is any folders. It matches files only, hidden ones too.
- `{target}` is the target's triple. `{exe}` is `.exe` for Windows and nothing elsewhere.
- Paths have `/` on every system. An absolute path, `..`, `\` or `:` is `E1022`, on either side. So is a name that Windows cannot have: one that is empty, ends in a dot or a space, has a control character or one of `<>"|?*`, or is a device such as `con` or `com1.txt`. This is checked after `{target}` and `{exe}` are replaced, for `{exe}` as nothing and as `.exe`, so a manifest is right or wrong on all systems alike.
- These are `E1022` too, before anything is compiled: a file that is not there, a pattern without a match, a symbolic link that leads out of the package, more than 100,000 files or 20,000 folders behind links, a pipe, socket or device in a folder that is copied, two files for one place, and a place that is the program's or the build's own. The folders of the build beside the program begin with a dot, such as `.build`, `.tests` and `.c`, and nothing can go below them. In `bin/` only the names of the package's own programs are taken. A pattern goes over the folder of builds; naming it is an error. Places that differ only in case are one place on every system. A link inside the package is followed, and the copy is a file. What is there is compared as a file too when it is copied, since a file system may take two other names for one.
- A copy has the time of its file. The next build copies it again if the time, the size or the right to run it differ. A copy that no entry names any more stays until `shibac clean`.
- Only the table of the package that is built counts. That of a dependency is checked for its form and copies nothing: a library cannot know where its files would go in a program, so the program names what it needs.

### 12.3 Resolution

- **Requirements** are semver, with caret by default. `=1.2.3` is exact, and `>=`, `<`, `<=`, `~` and sets joined by commas (`">=1.2, <2"`) are accepted.
  - A partial version spans what it leaves out, as in Cargo: `0` is `<1.0.0`, `0.0` is `<0.1.0`, `~1` and `=1` are `>=1.0.0, <2.0.0`, `=1.2` is `>=1.2.0, <1.3.0`, `>1` is `>=2.0.0`, `>1.2` is `>=1.3.0` and `<=1.2` is `<1.3.0`.
  - Build metadata (`+…`) is ignored, so `1.0.0+b-5` is the release 1.0.0. A pre-release version matches only a requirement that names a pre-release.
- **Versions.** A build has one version of a package for each major. Major 0 is one too, so `0.1` beside `0.2` is `E1007`. They are chosen in this order:
  1. If the versions that `shiba.lock` pins fulfil every requirement, they are used as they are.
  2. Otherwise every requirement on a package is collected first, those of the optional dependencies that are on too. Each semver-compatible range (the major, or the minor for `0.x`) gets the pinned version if it still fits, else the highest version that satisfies every requirement allowing a version in it (`left = "1"` and `left = "<1.2"` both take 1.1.x). Requirements of versions that are not in the graph do not count.
  3. Where that leaves a requirement or a feature that is asked for unfulfilled, `shibac` goes back to older versions until all are fulfilled. When there are none, or none are found within 10,000 steps back and 500,000 looks at an entry, it is `E1007`.

  What cannot be used is never passed over for an older version: a missing or damaged tarball, a wrong checksum, a manifest that is not valid or has another name or version than the registry says, an index that is missing, damaged or empty. If the lock is not used as it is, `shibac` stops at the first such package that a step asks for, also where no graph could have it in the end. It is `E1002` with the package and its version, or the error of the manifest (`E1001`, `E1003`, `E1011`) at the file. A requirement in the root's `shiba.toml` that rules the version out (`left = "<1.1"`) avoids it: the root's requirements hold in every step, before anything of that package is read. A version that `shiba.lock` pins and that the registry, or with `--offline` the cache, does not have is `E1002` too, and `shibac update <name>` takes another. With `--offline`, so is a requirement that no version in the cache satisfies. Without a lock `shibac` cannot tell that a registry leaves out its newest version or marks it as yanked: it takes the highest version that it is shown. A pin counts for the registry it is from. If the lock has none from the registry that is asked, those of the same name from other registries count: `E1002`, unless this registry has the same version with the same checksum. A version that `shiba.lock` names never gets other contents silently: if the lock has it only from other registries, with another checksum, it is `E1002` until `shibac update <name>` (or `shibac update`, when a package that is pinned asks for the old one), also when the lock has other versions from this registry. A package that the manifest moves from `path` or git to a registry has no such checksum to compare. With `--offline`, going back to older versions sees only what is in the cache, so the result can be older than online.

  A requirement that allows several majors takes the highest one in the graph. Two majors of one package may be used together. A `path` package anywhere in the graph stands in for the registry's package of the same name when its version satisfies the requirement, unless the requirement allows more than one major or names a registry. All `path` packages that `path` entries lead to are found first, also behind an optional entry that is off. One behind such an entry can lower the versions of other packages, because it stands in. If its manifest cannot be read, that is an error (`E1001`, or the manifest's own) when `shiba.lock` has it as a `path` package or a registry requirement asks for its name. Each package's index is fetched once per resolve.
- **Lockfile.** `shiba.lock` is always written and always used; `--locked` fails if it would change. It is the same whatever features are on: it has every optional dependency that a feature of the root can turn on, itself or through another package. So `shibac` reads the manifests of those that are off too, and fetches them. `shibac update [name]` resolves `name` (or every dependency) again, ignores what the lock pinned, and writes the lock. A git package keeps its locked commit while an entry asks for it by the same URL and the same `branch`, `tag`, `rev` or none of them; when that changes, only that package is resolved again. It is `E1002` when the remote no longer has the commit. So is a lock that cannot be read, if the project has a git or registry package, until `shibac update` without a name. A lock from before 0.2.7 does not say what a commit was asked for with: a tag that leads to another commit is `E1002`. `shiba.lock` and `shiba.toml` are replaced through a new file in the same directory, and keep the old mode. A symlink or non-regular file there is refused. A shiba home that `shibac` creates is `0700` whatever the umask.
- **Features** only add, and are unified across the graph.
- **Names.** Every package is compiled under its own name. The consumer reaches a dependency's items as `<name>::…`. Inside that package `pkg::` is the package itself, and `pub(package)` means the package the item is in.
  - Two packages may each have a module of the same name (`codec::base64` and `argon2::base64`).
  - A package names only `std`, itself and the dependencies its own manifest lists. A transitive dependency is not a path root (`E0409`).
  - A name in scope (an item or a `use` binding) shadows a dependency of the same name as a path's first segment, as it shadows `std`. A dependency cannot be called `std`, `pkg` or after a top-level module of `std` (`json`, `fs`, ...): `E1012`.
- **Registry.** A registry is a base URL that holds `index.json` (the search listing), `index/<name>.json` (one package's versions and each version's SHA-256) and `packages/<name>/<name>-<version>.tar`. `shibac publish` writes all three, and `shibac search` reads the listing.
  - A `file://` registry is a directory and needs no server. `[registries.<name>] index = "..."` in `~/.shiba/config.toml` names a private registry. The default is `$SHIBA_REGISTRY`, then `[registries.default]`, then the public registry, `https://pafera.github.io/shiba-packages`. When the public registry cannot answer, or with `--offline`, the `registry/` directory beside `shibac` does.
  - `publish` writes to a `file://` registry. It replaces a `path` dependency with the version found at that path, and names the registry when it is not the default one.
  - `[registries.<name>] submit = "owner/repo"` names a GitHub repository that takes packages by pull request; the public registry has one. `publish` then sends nothing. It prints a GitHub page that proposes `packages/<name>/<version>.toml`, a file with the package's `source` repository, `commit` and `path`. The package needs a `description` and a `license`, and its commit must be pushed to GitHub. See [publishing](../publishing.md).
  - `shibac yank <name> <version>` withdraws a version, and `--undo` allows it again. A yanked version is used only by a `shiba.lock` that pins it.
  - An `https` index is read with `curl -fsSL --proto =https --proto-redir =https --connect-timeout 30 --max-time 300`.
- **Tokens.** `shibac login <token>` (or `--stdin`) keeps a token in `~/.shiba/credentials.toml` (mode 0600). `login <token>` warns on stderr that other users can see the command line, and names `--stdin`.
  - An `https` request sends it as `Authorization: Bearer <token>`, only to the origin (scheme, host, port) it was logged in at. It is passed to `curl` on stdin.
  - `login` never follows a symlink at the file or the home directory, and never tightens an existing home. It refuses a home that is not owned by the user, is not a real directory, or can be written by the group or others, and names the mode.
- **Checksums.** The registry index records the SHA-256 of every tarball, and the lockfile records the checksum of a path, git or registry dependency. Installing a registry dependency checks the tarball against the index and, when the lockfile pins it, against `shiba.lock` too. A mismatch is `E1002`, which names both hashes. So is a package whose manifest has another version than the index.
- **Install cache.** A tarball is unpacked into `$SHIBA_HOME/registry/<registry-hash>/src/<name>-<version>/` (`$SHIBA_HOME` defaults to `~/.shiba`), with a `.shiba-checksum` file that names the tarball. A matching file is reused without fetching.
  - `--offline` or `SHIBA_OFFLINE=1` reads only the cache and the lock. A package that is not cached then fails with a message that says so.
  - A tarball is unpacked into a temporary directory beside the final one and renamed into place, so a failed or concurrent install never leaves part of a package.
  - An unsupported entry (an absolute name, `..`, a `C:` drive prefix, a link or a device) is `E1002`, and is refused before any file is written.

### 12.4 Build scripts

Native libraries are declared in `[dependencies.c]`. For anything else, a package may have a `build.shiba`. `shibac` compiles it as a package of its own and runs it before the package, in the package directory, with `OUT_DIR`, `SHIBA_PKG_DIR`, `SHIBA_TARGET` and `SHIBA_PROFILE` set.

It runs in a sandbox, macOS's `sandbox-exec` or Linux's `bwrap`. The sandbox denies the network, and every write outside `$OUT_DIR` and `$TMPDIR` (a private directory, removed after the run). A machine with neither refuses the build unless `--allow-unsandboxed-build` is passed.

The script prints directives on stdout, one per line:

```
shiba:link-lib=m
shiba:link-search=vendor/lib
shiba:rerun-if-changed=vendor/version.txt
```

- `link-lib` adds `-l<name>` to the link. Its value is a library name (`[A-Za-z0-9_.+-]+`, no leading `-`), `-l<name>` or `-framework <name>`.
- `link-search` adds `-L<dir>`, relative to the package. Its value is a path with no leading `-`, passed as one argument, spaces included.
- `cfg(feature = "…")` in the script asks about its package's features.
- `rerun-if-changed` names a file whose later change runs the script again. Editing `build.shiba` or other features always do, and a script that names no file runs on every build.

Any other value of the first two is `E1014`.

Every dependency's `build.shiba` runs too, before the consumer's link, and its `link-lib`/`link-search` directives join that link. It runs for cross builds too, so a script whose directive is only for some targets must check `SHIBA_TARGET` itself.

### 12.5 Applications and installers

`shibac bundle` makes a release build and from it an application or an installer, as `[bundle]` says. [Applications and installers](../bundle.md) is a guide, and [the design](../design/bundle.md) has the reasons.

```toml
[bundle]
identifier = "org.example.app"                # the only key that has to be there
targets = ["app", "dmg"]
product-name = "My App"
publisher = "Example"
copyright = "© 2026 Example"
homepage = "https://example.org"
category = "Developer Tool"
icon = "icons/icon.icns"

[bundle.programs]
my_tool = "my-tool"

[bundle.front-end]
dir = "../dist"
command = "npm run build"
command-dir = ".."

[bundle.macos]
minimum-system-version = "11.0"
signing-identity = "-"
hardened-runtime = true
entitlements = "app.entitlements"
info-plist = "Info.plist"

[bundle.nsis]
install-mode = "currentUser"
installer-hooks = "windows/hooks.nsh"
installer-icon = "icons/icon.ico"
start-menu-folder = "Example"
languages = ["English", "German"]
webview2 = "download"
minimum-webview2-version = "120.0"
allow-downgrades = true
```

| Key | Meaning |
|---|---|
| `identifier` | letters, digits and `-` in two or more parts with `.` between them |
| `targets` | what to make; all that the system has if it is not there. `--targets` goes first |
| `product-name` | the name of the application and its files; that of `[windows]`, else of the package, if it is not there |
| `publisher`, `copyright` | `company-name` and `copyright` of `[windows]` if they are not there; the publisher is the second part of the identifier otherwise |
| `category` | a category of the App Store, by Apple's name (`public.app-category.utilities`) or Tauri's (`Utility`) |
| `icon` | an `.icns` file |
| `programs` | the names that programs of the package get once they are installed |
| `main` | the program that a user starts, by its name in the package: that of `src/main.shiba`, or the only one, if it is not there |
| `front-end` | files that another tool makes and the program has in it. `dir` must be there and not empty. `command` is a shell command that makes it: it runs, in `command-dir`, only with `--run-before` |
| `macos.minimum-system-version` | the oldest macOS that the program is built for; `MACOSX_DEPLOYMENT_TARGET`, else 11.0, if it is not there |
| `macos.signing-identity` | the name of a certificate in the keychain, or `-` (the default) for an ad hoc signature |
| `macos.hardened-runtime` | `true` by default |
| `macos.entitlements` | the rights that the signature gives, a property list |
| `macos.info-plist` | keys that are added to `Info.plist` or replace those there. `CFBundleExecutable`, `CFBundleIdentifier` and `CFBundlePackageType` cannot be in it, and `LSMinimumSystemVersion` cannot be older than what the programs are built for |
| `nsis.install-mode` | `currentUser` (the default) installs into `%LOCALAPPDATA%`, `perMachine` into `Program Files` as an administrator; `both` asks |
| `nsis.installer-hooks` | a file of NSIS code with some of the macros `NSIS_HOOK_PREINSTALL`, `NSIS_HOOK_POSTINSTALL`, `NSIS_HOOK_PREUNINSTALL` and `NSIS_HOOK_POSTUNINSTALL`, as Tauri takes it. The installer has it in it, and NSIS can run commands from it while it compiles, so it is as much code of the project as `build.shiba`. The command says so |
| `nsis.installer-icon` | an `.ico` file; the icon of the installer |
| `nsis.start-menu-folder` | a folder for the shortcut in the start menu |
| `nsis.languages` | names of NSIS; English if there are none. Only the texts of NSIS itself are translated |
| `nsis.webview2` | what to do on a computer without WebView2: `download` it from Microsoft (the default), `embed` the installer that `webview2-installer` names, or `skip` it |
| `nsis.minimum-webview2-version` | an older one is updated |
| `nsis.allow-downgrades` | whether the installer replaces a newer version; `true` by default |

- `app` is `target/shiba/bundle/macos/<product name>.app`. `Contents/MacOS` has all programs of the package and those of `[resources]`, whose places end in `{exe}`. `Contents/Resources` has the rest of `[resources]` and the icon.
- `dmg` is `target/shiba/bundle/dmg/<product name>_<version>_<processor>.dmg`, with the application and a link to `/Applications`. Both are made on macOS only.
- `nsis` is `target/shiba/bundle/nsis/<product name>_<version>_<processor>-setup.exe`, made on Windows with `makensis`, the compiler of NSIS 3.11 or later; one that does not tell its version is refused. That is the file of `--makensis`, else of `SHIBA_MAKENSIS`, else the first such one on `PATH`, in Tauri's cache or in the usual folders. All files are in one folder. The installer replaces one that Tauri made for the same product name and publisher. It takes `/S` (silent), `/P` (shows only the progress), `/D=<folder>`, `/NS` (no shortcuts), `/UPDATE`, `/R` (start the program) and `/ARGS`.
- `shibac bundle` stops if a program needs a newer macOS than the application is for. It follows no symbolic link in the output folder, and a bundle gets its name when it is whole.
- `--script-only` writes the script of that installer, `bundle/nsis/<processor>/installer.nsi`, on any system, and builds nothing.
- The programs inside are signed first, then the application. `--no-sign` leaves it as the build made it. Nothing is notarized, and nothing is signed for Windows.
- A value that cannot be used is `E1024`, whatever command reads the manifest. A file that is not in the package, and two files for one place, are `E1024` from `shibac bundle`, before anything is compiled.
- Only the table of the package that is built counts.

## 13. Testing

```
#[test]
fn adds() {
    assert_eq(add(2, 2), 4)
}

#[test]
fn fails_on_empty() {
    assert_err(parse(""))
}
```

A file whose module name ends in `_tests` (`src/foo_tests.shiba`, or `src/foo_tests/mod.shiba`) is a `#[cfg(test)]` module, like Rust's `#[cfg(test)] mod tests;`. `build` and `check --no-tests` leave it out of the program; `check` and `test` compile it. So a test file may name a `#[cfg(test)]` item of another module.

Each test runs in a process of its own, beside the others. A `static` is not shared between them, so two tests that use the same port, file or database take turns with a `std::process_lock::ProcessLock`, a lock on a file: `static DB: ProcessLock = ProcessLock::new("app::DB")` and `let _turn = DB.lock()` in each.

A process that a test leaves running in its process group is ended soon after the test. Of what a test prints, the first and the last megabyte are kept. A test is named by its package or program and its module path, so `x` in a module `app` of the package `app` is `app::app::x`.

`shibac test --json` emits two records per test, one when it starts (`"status": "running"`) and one with the result:

```json
{"name": "mypkg::math::adds", "status": "pass", "duration_ms": 0.02}
{"name": "mypkg::math::fails_on_empty", "status": "fail", "message": "assert_err: got Ok(0) at src/math.shiba:12:5"}
```

`duration_ms` is that test's own wall time. Without `--json` the summary ends with `slowest: <name> <s>, …`, which names the tests that took a second or more, slowest first, and then `built in <s> (link <s>), ran in <s>`: the build's wall time, the link's part of it (0 when nothing was linked again), and the run's. `--json` gives the same as `phases: {build_s, link_s, run_s}` in the result object.

The test binary holds every test of its program, and the filter (with `--exact`) selects among them at run time. So changing only the filter does not compile or link again.

An `#[ignore]`d test is reported `ignored` and not run (`ignored, <why>` for `#[ignore = "why"]` or `#[ignore(reason = "why")]`; the `message` of the `--json` record). `--ignored` runs only the ignored tests and `--include-ignored` runs every test; the two cannot be used together.

`shibac test --changed` runs only the tests that failed the last time they ran, that have never run, or that reach changed code. A test reaches changed code when one of these differs from when it last passed:

- the body of any function it can reach, through calls, closures, drop glue and vtables;
- a file that such a body reads with `include_str`/`include_bytes`;
- any item's signature in the program, the manifest, the lockfile, or a `[dependencies.c]` header or source. Each of these selects every test;
- a `build.shiba`, a file it names with `rerun-if-changed`, a directive it prints, or a file it writes to `$OUT_DIR`. Each of these selects every test too.

A line or a comment added outside a body selects nothing. Every run, with or without the flag, records each test it ran in `target/shiba/<profile>/.tests/selection.json`; a filtered run leaves the other tests' records alone. `--json` adds `selected` and `skipped` counts to the result object, and the summary ends with `; N skipped (unchanged)`.

`--changed` cannot see what a test uses outside the program: a file it opens at run time, the network, the environment, the clock, a system library. Such a test is skipped while the code it reaches is unchanged, so run `shibac test` without the flag before you rely on the result. Nor can it see an input that a build script reads without naming it, as long as the script does not run again; nor, in a package without a build script, a change to a library that `link` or `pkg-config` names, or what the manifest of a dependency newly says of C. `--changed` runs everything when it does not know what each test reaches: with `SHIBA_INCREMENTAL=0`, or in a package with a Go, Zig, Rust, C++ or Python dependency, and also after a build during which the manifest, the lockfile or a C source or header changed. So it does in a package with a build script, its own or a dependency's, unless all of this holds:

- every script names a file with `rerun-if-changed`, and each file named is there, inside the script's package or `$OUT_DIR`, and not reached through a link;
- the scripts print no other directive than `link-lib`, and leave no link in `$OUT_DIR`;
- `[dependencies.c]` has no `static`, no `pkg-config`, and in `link` only library names, `-l<name>` and `-framework <name>`;
- `SHIBA_CC` is no more than the name of a program;
- when a library is linked, `LIBRARY_PATH` is not set, and on Windows no `<name>.lib` lies in the working directory and `LIB` names no directory of the package;
- no script, file named, manifest, or C source or header changed while the program was built, and no folder with one in it.

`shibac test --reaches <function>` runs only the tests that reach the function, through the same calls, closures, drop glue and vtables. It works together with the filters and the other options; with `--changed`, a test runs if both select it.

- The name is the full path (`app::shapes::Circle::area`) or its end (`Circle::area`, `area`). A name that fits several functions is an error that lists their full paths, and a name that fits none is an error with similar names. The package's own functions come before those of dependencies and of the `std` modules that the program uses. `<Circle as Shape>::area` names the method of one impl; a trait method without a body is named by an impl.
- A generic function counts at any arguments, and a closure counts as the function it is written in. A test also reaches a `const fn` if it reaches code that names a constant, a type or a pattern computed with it.
- A test that may call the function if some `dyn` value or function pointer holds it counts as reaching it, so more tests may run than call it.
- A test runs too, and the output names it, when what it reaches is not known: it calls C code while an `#[export]` function reaches the function, or the build keeps no record (`SHIBA_INCREMENTAL=0`). A test that is left out but starts a program is named as well, since that program may call the function; so is one that calls C code, if the test binary imports `system`, `popen`, `posix_spawn` or an `exec` function. Not seen are a program that a shared library starts and a call in C of `execv`, or on Linux of `execve` or `posix_spawnp`: every test binary imports these.
- The compiler expands some uses of `std`'s functions in place: `println`, a `for` over a range, an operator on numbers. Code that names such a function by its path reaches it. A test whose code has a method call or other syntax that may stand for a function of `std`, but not the call, counts as not known.
- A program other than the main one is not built when it has no test, and with a filter no program is built without a selected test, unless the function is not found elsewhere. The output names such a program, as the name may fit a function there too.
- When no test reaches the function the output says so, and the exit code is 0.

`--json` adds `reaches` to the result object: `function`, the number of `tests` that reach it, the `unknown` tests that ran too, `skipped_starting_programs`, and `programs_not_searched`.

`shibac bench [filter]` builds in release and prints one record per benchmark:

```json
{"name": "mypkg::math::fib", "status": "pass", "ns_per_iter": 12.5, "deviation": 0.75, "instructions_per_iter": 96.0, "allocations_per_iter": 1.0}
```

`ns_per_iter` is the median time of one call in nanoseconds, and `deviation` the median absolute deviation of the batch timings, both measured over one second. A benchmark is `#[bench] fn b(b: &mut Bencher)` and times itself with `b.iter(fn() -> T { ... })`. `black_box(x)` keeps the optimizer from removing the work. The numbers of several calls of `iter` in one benchmark add up, so a large one may hide a slower small one. A benchmark may return what a test may, and an `Err` fails.

`instructions_per_iter` counts the instructions of all threads: on macOS, but not in every virtual machine; on Linux where the system allows it (`/proc/sys/kernel/perf_event_paranoid`), without the kernel's; on other systems not. Linux counts the programs that the benchmark starts too, except a set-user-ID one. macOS does not: a benchmark has no count there when a program it started runs or is waited for during `iter`, or was never waited for, and `ran_programs` is `true`; a program that such a program leaves behind is not noticed. `allocations_per_iter` counts the blocks allocated, in a second run, since counting makes each slower; a block that grows counts as one more. Blocks of C code and of the runtime's own C are not counted. A count that was not made is left out, and `lost_count` is `true` when the system stopped to count the instructions in the largest batch.

`--save NAME` keeps the run in `target/bench/<package>/NAME.json`; with a filter, it replaces only the benchmarks that ran. `--compare NAME` shows the difference from it, and the exit code is 1 when a benchmark runs more instructions or allocates more often than `--limit` allows (5 %). One instruction more is never too much. Time depends on what else the machine does, so it decides only where the target has no count of instructions, as on Windows. Where neither run has a count of instructions, only allocations decide. It varies by more than 5 % on a machine that does something else, so use a higher `--limit` there. What a run counts varies with threads and other programs, so `--save` measures each benchmark three times and keeps the lowest numbers, and `--compare` does so for one that would fail. Maps hash with the same seed in both runs: that of `SHIBA_HASH_SEED` when it is set, and a baseline is refused when it has another one. The code before `b.iter` runs again each time. A comparison makes as many iterations as the baseline did; one that sleeps or hands work between threads may still need a higher `--limit`. The exit code is 1 too when something could not be compared: a benchmark that only one of the runs has, a count that one of them lacks, one with `ran_programs` or `lost_count`, one with `nested`, which measures inside its own `iter`, one that never calls `iter`, or one that is so much slower that it does not reach the same number of iterations. With `--json`, `data.comparison` has the old and the new number of each benchmark, `data.not_compared` a line for each of those, `data.notes` what the numbers do not say, and `data.saved` the file. On Linux, a count is lost when the system could not count all the time: other programs may use the CPU's counters, and a CPU with two kinds of cores counts on one kind only (`taskset` keeps a run on it). When both options name the same baseline, a run that does not pass does not replace it.

A baseline of another target, CPU, set of features or `[profile.release]` is refused, and so is one of another `shibac`, unless `--across-compilers` is given: the check of a new compiler against the one before it. Both need these options, so nothing can be compared with 0.2.6.

**Doc tests.** Fenced ```` ```shiba ```` blocks in the `///` comments of a public item are compiled and run. Each is reported as `doc <path>::<item> (line N)`, where `N` is the line of the opening fence and `<path>` is the source file's path from the package root. In a block with its own `fn main`, that function's body runs, with the block's other items beside the test; a returned `Err` fails it. A block names the package's items through `pkg::`. Any other block is the test body as written, so its own items have no `pkg::`, `self::` or `super::` path; a `fn main` in the block gives them one. All blocks and the package are one program, so two of them may not give one plain name (`E0404`). `shiba,ignore` compiles a block but does not run it, and `shiba,should_panic` passes only if the test aborts.
