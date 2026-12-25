# rs_directories

The API of the Rust crate `directories` 5, for programs made by `shibac import`: where the
user's files, and a program's settings, data and cache, are on Linux, macOS and Windows.

```shiba
use rs_directories::ProjectDirs

fn main() {
    if let Some(dirs) = ProjectDirs::from("com", "Foo Corp", "Bar App") {
        // /home/alice/.config/barapp
        // /Users/alice/Library/Application Support/com.Foo-Corp.Bar-App
        // C:\Users\Alice\AppData\Roaming\Foo Corp\Bar App\config
        println("{}", dirs.config_dir().display())
    }
}
```

It has `BaseDirs`, `UserDirs` and `ProjectDirs`, with the results of the crate.

Differences from Rust, on Linux:

- An application's name that ends in a capital sigma gets a `σ`, not a `ς`.
- A folder in `user-dirs.dirs` whose name is not UTF-8 has `\u{FFFD}` in it, and a variable such as
  `XDG_CONFIG_HOME` that is not UTF-8 counts as unset.
