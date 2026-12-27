//! std's front end (collect, resolve, global) over every std file,
//! built once per std layout key and shared by `share_std` sessions.

use std::sync::Arc;

use shiba_ast as ast;
use shiba_hir::{Package, PkgId};
use shiba_resolve::{collect_laid_out, resolve_recorded, ModulePath, Resolved, Roots, StdLayout};
use shiba_span::FileId;
use shiba_typeck::{GlobalCtxt, StdGlobal};

/// All of std, collected at its layout ids, resolved and lowered.
pub struct StdFront {
    files: Vec<(ModulePath, FileId)>,
    package: Package,
    resolved: Resolved,
    global: StdGlobal,
    layout: Arc<StdLayout>,
}

impl StdFront {
    /// Each std file and the synthetic id its spans carry, in `resolved`'s
    /// order; the empty root file comes last.
    #[must_use]
    pub fn files(&self) -> &[(ModulePath, FileId)] {
        &self.files
    }

    #[must_use]
    pub fn package(&self) -> &Package {
        &self.package
    }

    #[must_use]
    pub fn resolved(&self) -> &Resolved {
        &self.resolved
    }

    #[must_use]
    pub fn global(&self) -> &StdGlobal {
        &self.global
    }

    #[must_use]
    pub fn layout(&self) -> &Arc<StdLayout> {
        &self.layout
    }
}

/// Where std file `slot` (its layout module slot, at least 1) is homed:
/// below `Span::DUMMY` (`MAX`), `shared::HOME` (`MAX - 1`) and the layout's
/// throwaway id (`MAX - 2`); sessions number files from 0.
#[must_use]
pub(crate) fn home(slot: u32) -> FileId {
    FileId(u32::MAX - 2 - slot)
}

/// The front of `files`, every std file homed by [`home`]; `None` when a
/// step reports anything or std does not fit `layout`.
pub(crate) fn build(
    mut files: Vec<(ModulePath, ast::File)>,
    layout: Arc<StdLayout>,
) -> Option<StdFront> {
    let homes = (files.iter())
        .map(|(path, _)| Some((path.clone(), home(layout.module_slot(path)?))))
        .collect::<Option<Vec<_>>>()?;
    // An empty root: `std` alone is otherwise an orphan (E0403).
    files.push((ModulePath::root(), ast::File::default()));
    let (mut package, sink) = collect_laid_out(PkgId(0), &files, Some(&layout))?;
    if !sink.is_empty() {
        return None;
    }
    let std_source = crate::PackageSource {
        name: "std".to_string(),
        files: Vec::new(),
        deps: vec!["std".to_string()],
        uses: Vec::new(),
        trees: vec![("std".to_string(), "std".to_string())],
    };
    let deps = crate::dep_roots(&package, &std_source);
    let (std, root) = (ast::Symbol::intern("std"), package.root_module()?);
    let roots = Roots {
        uses: (deps.iter())
            .map(|&(_, id)| id)
            .chain([root])
            .map(|id| (id, vec![(std, std)]))
            .collect(),
        deps,
        off: Vec::new(),
        prelude: crate::prelude_roots(&package, &files),
        layout: Some(layout.clone()),
    };
    let (sink, mut resolved) = resolve_recorded(&mut package, &files, &roots);
    if !sink.is_empty() || resolved.overflowed() {
        return None;
    }
    resolved.note_std_deps(&package, &files, &layout);
    let (ctxt, sink) = GlobalCtxt::build(&package);
    if !sink.is_empty() {
        return None;
    }
    let global = ctxt.into_std();
    let mut files = homes;
    files.push((ModulePath::root(), shiba_span::Span::DUMMY.file));
    Some(StdFront {
        files,
        package,
        resolved,
        global,
        layout,
    })
}
