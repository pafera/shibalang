//! Approximate memory per structure, printed under
//! `SHIBA_TIME_PASSES`.
//!
//! An allocation histogram gives sizes but names no structure. This does.
//!
//! Every number is an estimate from capacities and node counts, never a
//! measurement of the allocator: a global allocator hook would change what it
//! measured, and the point is the *split*, not the total. The header says so on
//! every line, so nobody quotes one as an RSS.

use shiba_hir::visit::{self, Visitor};
use shiba_hir::{Body, HirExpr, HirPat, HirType, Package};
use shiba_span::SourceMap;

/// The estimate for one structure, in bytes.
pub(crate) struct Est {
    pub(crate) label: &'static str,
    pub(crate) bytes: usize,
    /// What was counted, so the number can be judged rather than trusted.
    pub(crate) detail: String,
}

/// The per-structure estimate for a finished `bodies` pass, biggest first.
///
/// Split from [`print`] so a test can assert the counters are non-zero without
/// capturing stderr.
pub(crate) fn estimates(types: usize, package: &Package, sources: &SourceMap) -> Vec<Est> {
    let mut all = vec![
        Est {
            label: "types",
            bytes: shiba_types::type_bytes(types),
            detail: format!("{types} interned"),
        },
        body_estimate(package),
        item_estimate(package),
        source_estimate(sources),
    ];
    all.sort_unstable_by_key(|est| std::cmp::Reverse(est.bytes));
    all
}

/// Prints the per-structure estimate at the end of a pass, when timing.
pub fn print(pass: &str, types: usize, package: &Package, sources: &SourceMap) {
    if !timing() {
        return;
    }
    eprintln!("  mem after {pass} (estimate, not RSS):");
    for est in estimates(types, package, sources) {
        // Both the readable MB and the exact byte count: a tiny program's
        // structures round to 0.0 MB, and a row that says `0.0 MB` cannot be
        // told from one the walk missed.
        eprintln!(
            "    {:<8} {:>9.1} MB ({} B)  {}",
            est.label,
            est.bytes as f64 / (1024.0 * 1024.0),
            est.bytes,
            est.detail
        );
    }
}

/// Whether `SHIBA_TIME_PASSES` (or `SHIBA_TIMINGS`) asks for the split.
///
/// The same answer `crate::timing_on` gives, from the same variable and the
/// same cached read — a second `OnceLock` here would let the two disagree if
/// anything ever set the variable after the first call.
fn timing() -> bool {
    crate::timing_on()
}

/// The `Body` map: each body's own struct, its `Vec`s' capacity, and the HIR
/// nodes it owns, counted by walking.
///
/// `size_of::<Body>()` already holds `value: HirExpr` inline, and a `params`
/// slot already holds its `HirPat` inline, so those two are subtracted from
/// the walked nodes rather than counted twice.
fn body_estimate(package: &Package) -> Est {
    let mut walk = Nodes::default();
    let mut vecs = 0usize;
    let mut inline = 0usize;
    for body in package.bodies.values() {
        vecs += capacity_of(
            &body.params,
            std::mem::size_of::<(shiba_hir::LocalId, HirPat)>(),
        );
        vecs += capacity_of(&body.locals, std::mem::size_of::<shiba_hir::LocalData>());
        // The root expression and each parameter pattern live inside the
        // `Body` and the `params` slots charged above.
        inline +=
            std::mem::size_of::<HirExpr>() + body.params.len() * std::mem::size_of::<HirPat>();
        walk.walk_body(body);
    }
    let own = package.bodies.len() * std::mem::size_of::<Body>();
    let nodes = walk.bytes();
    Est {
        label: "bodies",
        bytes: own + vecs + nodes - inline,
        detail: format!(
            "{} bodies, {} exprs, {} pats, {} types",
            package.bodies.len(),
            walk.exprs,
            walk.pats,
            walk.types
        ),
    }
}

/// Item-level HIR: one `ItemKind` per item plus the `Vec` slots a function
/// signature and its generics own — the commonest variant, and the one whose
/// arguments would otherwise be counted as free.
///
/// A struct, enum, trait or impl's own `Vec`s are not counted, so this is a
/// floor rather than a total. The AST is not reachable from [`Package`] at
/// this point, so it is not printed at all rather than printed as zero.
fn item_estimate(package: &Package) -> Est {
    let items = package.items.len();
    let mut vecs = 0usize;
    for item in package.items.values() {
        let (shiba_hir::ItemKind::Fn(sig) | shiba_hir::ItemKind::ExternFn(sig)) = item else {
            continue;
        };
        vecs += capacity_of(&sig.inputs, std::mem::size_of::<HirType>());
        vecs += capacity_of(&sig.where_, std::mem::size_of::<shiba_hir::WhereBound>());
        let generics = &sig.generics;
        vecs += capacity_of(
            &generics.params,
            std::mem::size_of::<shiba_hir::GenericParam>(),
        );
        vecs += capacity_of(
            &generics.lifetimes,
            std::mem::size_of::<shiba_hir::LifetimeParam>(),
        );
    }
    Est {
        label: "items",
        bytes: items * std::mem::size_of::<shiba_hir::ItemKind>() + vecs,
        detail: format!("{items} items (HIR; a floor, not a total)"),
    }
}

/// The source text each file's `Arc<str>` holds, which a session keeps for
/// every file it has read.
fn source_estimate(sources: &SourceMap) -> Est {
    let files = sources.files();
    let text: usize = files.iter().map(|file| file.text.len()).sum();
    let lines: usize = files.iter().map(|file| file.line_starts.len() * 4).sum();
    Est {
        label: "sources",
        bytes: text + lines,
        detail: format!("{} files, {} bytes of text", files.len(), text),
    }
}

/// `Vec::capacity` × element size, without touching the allocator.
fn capacity_of<T>(vec: &Vec<T>, elem: usize) -> usize {
    vec.capacity() * elem
}

/// Counts HIR nodes and multiplies by their sizes, so a `Vec`'s contents are
/// charged even though its capacity is not visible from outside.
#[derive(Default)]
struct Nodes {
    exprs: usize,
    pats: usize,
    types: usize,
}

impl Nodes {
    fn bytes(&self) -> usize {
        self.exprs * std::mem::size_of::<HirExpr>()
            + self.pats * std::mem::size_of::<HirPat>()
            + self.types * std::mem::size_of::<HirType>()
    }
}

impl<'hir> Visitor<'hir> for Nodes {
    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        self.exprs += 1;
        visit::walk::expr(self, expr);
    }

    fn walk_pat(&mut self, pat: &'hir HirPat) {
        self.pats += 1;
        visit::walk::pat(self, pat);
    }

    fn walk_type(&mut self, ty: &'hir HirType) {
        self.types += 1;
        visit::walk::ty(self, ty);
    }
}

/// Hands the pages of freed allocations back to the system. The front
/// end frees most of what it built before codegen, but malloc keeps those
/// pages resident (a third of the RSS at codegen on a large package) unless asked.
pub(crate) fn trim() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: a null zone asks every zone; a goal of 0 frees all it can.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: `malloc_trim` has no preconditions.
        unsafe { malloc_trim(0) };
    }
}
