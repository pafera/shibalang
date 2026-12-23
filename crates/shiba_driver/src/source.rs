//! Where a package's source files live.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use shiba_ast::Symbol;
use shiba_pkg::Package;
use shiba_resolve::ModulePath;

/// One package's source files, with the module each defines.
#[derive(Debug, Clone)]
pub struct PackageSource {
    /// The package's name, which no path mentions: paths start at the root
    /// module or at a dependency's name.
    pub name: String,
    /// The files, sorted by module path.
    pub files: Vec<PackageFile>,
    /// The packages [`PackageSource::add_dependency`] added, each the root of
    /// its own `pkg::` paths.
    pub deps: Vec<String>,
    /// The dependencies each package's manifest lists, keyed by its mount,
    /// as (name its paths use, mount). A dependency not listed names only
    /// `std`; the root package, every one.
    pub uses: Vec<(String, Vec<(String, String)>)>,
    /// Each dependency's mount and the name its files sit under in the
    /// merged tree. Equal, except when the mount names a top module of the
    /// root package (E1012): then the dependency sits under a
    /// synthetic name no path spells, and the resolver reaches it by mount.
    pub trees: Vec<(String, String)>,
}

/// One file of a package.
#[derive(Debug, Clone)]
pub struct PackageFile {
    /// The module the file defines.
    pub module: ModulePath,
    /// Where to read it.
    pub path: PathBuf,
    /// Text compiled in place of the file's contents, still named by `path`.
    pub text: Option<String>,
}

impl PackageFile {
    /// Whether the file is a `#[cfg(test)]` module: a name ending `_tests`,
    /// as `src/foo_tests.shiba` (or a `foo_tests/mod.shiba` directory) is.
    /// `build` leaves it out; `check` and `test` compile
    /// it (SPEC §13).
    #[must_use]
    pub fn is_test_only(&self) -> bool {
        self.module
            .0
            .iter()
            .any(|name| name.as_str().ends_with("_tests"))
    }
}

/// Module paths by their names. A `Symbol` orders by when it was interned,
/// which is the order the directory was listed in, or an earlier build's.
fn by_module(left: &PackageFile, right: &PackageFile) -> std::cmp::Ordering {
    let left = left.module.0.iter().map(|name| name.as_str());
    left.cmp(right.module.0.iter().map(|name| name.as_str()))
}

impl PackageSource {
    /// The files of the package rooted at `root`.
    ///
    /// `src/lib.shiba` and `src/main.shiba` are the root module, `src/a.shiba`
    /// is `a`, and `src/a/mod.shiba` is `a` too; every other file below `src`
    /// is a module named after it.
    pub fn load(name: &str, root: &Path) -> io::Result<PackageSource> {
        let mut files = Vec::new();
        walk(&root.join("src"), &mut Vec::new(), &mut files)?;
        files.sort_by(by_module);
        Ok(PackageSource {
            name: name.to_string(),
            files,
            deps: Vec::new(),
            uses: Vec::new(),
            trees: Vec::new(),
        })
    }

    /// One file as the whole package, named by the path it really has, so a
    /// diagnostic points at the file the user wrote and not at a copy.
    #[must_use]
    pub fn script(name: &str, path: &Path) -> PackageSource {
        PackageSource {
            name: name.to_string(),
            files: vec![PackageFile {
                module: ModulePath::root(),
                path: path.to_path_buf(),
                text: None,
            }],
            deps: Vec::new(),
            uses: Vec::new(),
            trees: Vec::new(),
        }
    }

    /// Add the modules of the package at `root` under its mount `name`,
    /// which is how the driver supplies `std`.
    pub fn add_dependency(&mut self, name: &str, root: &Path) -> io::Result<()> {
        self.add_dependency_files(name, root, &[])
    }

    /// Add a dependency's modules, leaving out each `[[bin]]`'s file: a
    /// `[[bin]]` is a program, not a module of the library a dependent
    /// imports, so `src/bin/d.shiba` is not `bin::d`. The root
    /// package's bins are left out the same way in `Context::root_source`.
    pub fn add_dependency_of(&mut self, name: &str, package: &Package) -> io::Result<()> {
        self.add_dependency_under(name, name, package)
    }

    /// [`Self::add_dependency_of`] under the tree name `tree` (E1012).
    pub fn add_dependency_under(
        &mut self,
        name: &str,
        tree: &str,
        package: &Package,
    ) -> io::Result<()> {
        let bins: Vec<PathBuf> = (package.manifest.bins.iter())
            .map(|bin| package.root.join(&bin.path))
            .collect();
        self.add_dependency_tree(name, tree, &package.root, &bins)
    }

    pub fn add_dependency_files(
        &mut self,
        name: &str,
        root: &Path,
        skip: &[PathBuf],
    ) -> io::Result<()> {
        self.add_dependency_tree(name, name, root, skip)
    }

    /// [`Self::add_dependency_files`] under the tree name `tree`, which need
    /// not be the mount `name` (E1012).
    pub fn add_dependency_tree(
        &mut self,
        name: &str,
        tree: &str,
        root: &Path,
        skip: &[PathBuf],
    ) -> io::Result<()> {
        let mut files = Vec::new();
        walk(
            &root.join("src"),
            &mut vec![Symbol::intern(tree)],
            &mut files,
        )?;
        files.retain(|file| !skip.contains(&file.path));
        self.files.extend(files);
        self.deps.push(name.to_string());
        self.trees.push((name.to_string(), tree.to_string()));
        self.files.sort_by(by_module);
        Ok(())
    }

    /// The file that defines the root module, if there is one.
    #[must_use]
    pub fn root_file(&self) -> Option<&Path> {
        self.files
            .iter()
            .find(|file| file.module.is_root())
            .map(|file| file.path.as_path())
    }
}

/// Collect the `.shiba` files below `dir`, naming each by `prefix`.
fn walk(dir: &Path, prefix: &mut Vec<Symbol>, out: &mut Vec<PackageFile>) -> io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<_>>()?;
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if path.is_dir() {
            prefix.push(Symbol::intern(name));
            walk(&path, prefix, out)?;
            prefix.pop();
            continue;
        }
        let Some(stem) = name.strip_suffix(".shiba") else {
            continue;
        };
        let module = match stem {
            "lib" | "main" | "mod" => ModulePath(prefix.clone()),
            other => {
                let mut segments = prefix.clone();
                segments.push(Symbol::intern(other));
                ModulePath(segments)
            }
        };
        out.push(PackageFile {
            module,
            path,
            text: None,
        });
    }
    Ok(())
}
