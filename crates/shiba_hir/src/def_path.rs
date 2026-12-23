//! A [`DefId`]'s stable name, independent of allocation order.

use std::hash::{DefaultHasher, Hash, Hasher};

use rustc_hash::FxHashMap;
use shiba_ast::Symbol;

use crate::{DefKind, Package};

/// A hash of a definition's path from the root module: each ancestor's kind,
/// name and disambiguator (its place among its parent's children of the same
/// kind and name). Equal across std selections and module interleavings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DefPathHash(pub u128);

/// The [`DefPathHash`] of every definition, indexed by id; a hole gets the default.
#[must_use]
pub fn def_path_hashes(package: &Package) -> Vec<DefPathHash> {
    let mut seen: FxHashMap<(Option<u32>, DefKind, Symbol), u32> = FxHashMap::default();
    let defs = &package.defs;
    let nth: Vec<u32> = (defs.iter())
        .map(|data| {
            let Some(data) = data else { return 0 };
            let key = (data.parent.map(|id| id.index), data.kind, data.name);
            let count = seen.entry(key).or_default();
            *count += 1;
            *count - 1
        })
        .collect();
    let mut hashes: Vec<Option<DefPathHash>> = vec![None; defs.len()];
    let def = |at: usize| defs[at].as_ref().expect("a parent is no hole");
    for (index, slot) in defs.iter().enumerate() {
        if slot.is_none() {
            continue; // A hole keeps the default.
        }
        // Ancestors first; a parent may sit after its child.
        let mut chain = vec![index];
        while let Some(parent) = def(chain[chain.len() - 1]).parent {
            if hashes[parent.index as usize].is_some() {
                break;
            }
            chain.push(parent.index as usize);
        }
        for &at in chain.iter().rev() {
            if hashes[at].is_some() {
                continue;
            }
            let data = def(at);
            let parent = data.parent.and_then(|id| hashes[id.index as usize]);
            hashes[at] = Some(step(parent, data.kind, data.name, nth[at]));
        }
    }
    hashes.into_iter().map(Option::unwrap_or_default).collect()
}

fn step(parent: Option<DefPathHash>, kind: DefKind, name: Symbol, nth: u32) -> DefPathHash {
    let half = |salt: u8| {
        let mut hasher = DefaultHasher::new();
        salt.hash(&mut hasher);
        parent.map_or(0, |hash| hash.0).hash(&mut hasher);
        (kind as u8).hash(&mut hasher);
        name.as_str().hash(&mut hasher);
        nth.hash(&mut hasher);
        hasher.finish()
    };
    DefPathHash(u128::from(half(0)) << 64 | u128::from(half(1)))
}
