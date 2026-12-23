//! Fixed id ranges for every std file, so a std definition keeps its
//! `DefId` whatever subset of std a build selects.

use std::ops::Range;

use rustc_hash::FxHashMap;
use shiba_ast::File;
use shiba_hir::PkgId;

use crate::collect::collect_recorded;
use crate::resolve::body_defs;
use crate::ModulePath;

/// Where each std file's ids go: root 0, module slots by (depth, text path),
/// item ranges by text path, then body ranges by text path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdLayout {
    files: FxHashMap<ModulePath, Slots>,
    std_bodies: Range<u32>,
    end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Slots {
    module: u32,
    items: Range<u32>,
    bodies: Range<u32>,
}

/// Path segments as text: `Symbol` order is intern order.
fn text(path: &ModulePath) -> Vec<&'static str> {
    path.0.iter().map(|name| name.as_str()).collect()
}

impl StdLayout {
    /// Lay out `files` (all of std) from what the real collect allocates.
    #[must_use]
    pub fn measure(files: &[(ModulePath, File)]) -> StdLayout {
        debug_assert!(files.iter().all(|(path, _)| path.is_std()));
        let mut record = Vec::new();
        let _ = collect_recorded(PkgId(0), files, Some(&mut record));
        let items: FxHashMap<&ModulePath, u32> = record
            .iter()
            .map(|(path, range)| (path, range.end - range.start))
            .collect();
        let bodies: FxHashMap<&ModulePath, u32> = files
            .iter()
            .map(|(path, file)| (path, body_defs(file)))
            .collect();

        let counts = items
            .iter()
            .map(|(path, &n)| ((*path).clone(), n, bodies[path]));
        StdLayout::from_counts(counts).expect("measured")
    }

    /// Lay out files from each one's (path, items, bodies) counts; `None` on
    /// a non-std or repeated path or a `u32` overflow.
    #[must_use]
    pub fn from_counts(
        counts: impl IntoIterator<Item = (ModulePath, u32, u32)>,
    ) -> Option<StdLayout> {
        let mut counts: Vec<(ModulePath, u32, u32)> = counts.into_iter().collect();
        if !counts.iter().all(|(path, ..)| path.is_std()) {
            return None;
        }
        counts.sort_by_cached_key(|(path, ..)| (path.0.len(), text(path)));
        let mut files: FxHashMap<ModulePath, Slots> = FxHashMap::default();
        let mut next: u32 = 1;
        for (path, ..) in &counts {
            let slots = Slots {
                module: next,
                items: 0..0,
                bodies: 0..0,
            };
            if files.insert(path.clone(), slots).is_some() {
                return None;
            }
            next = next.checked_add(1)?;
        }
        counts.sort_by_cached_key(|(path, ..)| text(path));
        for (path, n, _) in &counts {
            let end = next.checked_add(*n)?;
            files.get_mut(path).expect("laid out").items = next..end;
            next = end;
        }
        let start = next;
        for (path, _, n) in &counts {
            let end = next.checked_add(*n)?;
            files.get_mut(path).expect("laid out").bodies = next..end;
            next = end;
        }
        Some(StdLayout {
            files,
            std_bodies: start..next,
            end: next,
        })
    }

    /// What [`StdLayout::from_counts`] rebuilds this layout from, by text path.
    #[must_use]
    pub fn counts(&self) -> Vec<(Vec<&'static str>, u32, u32)> {
        let mut counts: Vec<_> = self
            .files
            .iter()
            .map(|(path, slots)| {
                let (items, bodies) = (&slots.items, &slots.bodies);
                (
                    text(path),
                    items.end - items.start,
                    bodies.end - bodies.start,
                )
            })
            .collect();
        counts.sort_unstable();
        counts
    }

    /// The module definition's index for `path`.
    #[must_use]
    pub fn module_slot(&self, path: &ModulePath) -> Option<u32> {
        self.files.get(path).map(|slots| slots.module)
    }

    #[must_use]
    pub fn items(&self, path: &ModulePath) -> Option<Range<u32>> {
        self.files.get(path).map(|slots| slots.items.clone())
    }

    #[must_use]
    pub fn bodies(&self, path: &ModulePath) -> Option<Range<u32>> {
        self.files.get(path).map(|slots| slots.bodies.clone())
    }

    /// Each file's module slot, item and body ranges, by start.
    pub(crate) fn owners(&self) -> Vec<(Range<u32>, &ModulePath)> {
        let mut owners: Vec<_> = (self.files.iter())
            .flat_map(|(path, slots)| {
                let module = slots.module..slots.module + 1;
                [module, slots.items.clone(), slots.bodies.clone()].map(|range| (range, path))
            })
            .filter(|(range, _)| !range.is_empty())
            .collect();
        owners.sort_unstable_by_key(|(range, _)| range.start);
        owners
    }

    /// Every std file's body range, contiguous.
    #[must_use]
    pub fn std_bodies(&self) -> Range<u32> {
        self.std_bodies.clone()
    }

    /// The bound on std's ids.
    #[must_use]
    pub fn end(&self) -> u32 {
        self.end
    }
}
