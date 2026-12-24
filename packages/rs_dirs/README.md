# rs_dirs

The user's directories, with the API of the Rust crate `dirs` 6, for programs
made by `shibac import`.

```shiba
fn main() {
    if let Some(home) = rs_dirs::home_dir() {
        println("{home}")
    }
}
```

It has `home_dir`, `config_dir`, `data_dir`, `data_local_dir`, `cache_dir`,
`download_dir`, `desktop_dir`, `document_dir`, `audio_dir`, `picture_dir` and
`video_dir`. Each gives an `Option<PathBuf>`.

Difference from Rust: on Windows the directories come from `APPDATA`,
`LOCALAPPDATA` and the home directory, so a moved `Downloads` is not found.

Left out: `executable_dir`, `font_dir`, `preference_dir`, `public_dir`,
`runtime_dir`, `state_dir` and `template_dir`.
