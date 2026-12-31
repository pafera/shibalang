# Publishing a package

Anyone can add a package to the [public registry](https://github.com/pafera/shiba-packages).
You keep the code in your own GitHub repository. The registry keeps a small file that
names the commit, and builds the archive that users install from it.

## Publish

1. Put a `description` and a `license` in `[package]` of `shiba.toml`.
2. Run `shibac test`, then commit and push.
3. Run `shibac publish`. It prints a link to a GitHub page.
4. Open the link and choose **Propose new file**, then **Create pull request**.

The registry's checks fetch that commit, pack it as users will get it, and build and test
it. A person reviews the first version of each package. Later versions from the same
author are merged when the checks pass.

For a new version, raise `version` in `shiba.toml` and do the same again.

## Rules

- **Names** go to the first package that uses them. A name cannot be the name of a `std`
  module, or differ from another package's only by `_`.
- **Versions** never change and are never deleted. To withdraw one, run
  `shibac yank <name> <version>` and follow the link. Projects whose `shiba.lock` already
  names it keep working.
- **Owners** are the author of the first version and anyone they add. To add someone, put
  `owners = ["their-github-name"]` in the file of the next version.
- **Dependencies** must be in the registry too. A `path` dependency is published as the
  version found at that path.

## What is in the archive

`shiba.toml`, `src/`, `tests/`, `build.shiba`, `README.md`, the licence files, the C
files that `[dependencies.c]` names, and the icon and the manifest that `[windows]` names. Symbolic links are left out.

## A private registry

A registry is a folder of static files, so any web server can hold one:

```sh
SHIBA_REGISTRY=file:///srv/packages shibac publish
```

Serve `/srv/packages` over HTTPS and name it in `~/.shiba/config.toml`:

```toml
[registries.team]
index = "https://packages.example.com"
```

A project then uses `left = { version = "1.0", registry = "team" }`. If the server needs a
token, save it with `shibac login --stdin --registry team`.
