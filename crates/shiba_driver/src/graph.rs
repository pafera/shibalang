//! The instances a build's mono reached and what each uses, kept so
//! the next build collects only what a changed body reaches.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::incremental::{self, Key};

/// Bumped when the file's meaning changes.
pub const GRAPH_FORMAT: u32 = 11;

/// postcard, not JSON: 3 MB of JSON took 18 ms to read on a large package.
const FILE: &str = "mono.bin";

/// Where one of a unit item's keys comes from; the number indexes
/// [`Graph::defs`].
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// A body's object key.
    Body(u32),
    /// A closure in a type, its owner's check key then, and its
    /// `partial::closure_key` then (`None`: the owner's check key stood in).
    Closure(u32, Key, Option<Key>),
    /// A closure's body, its owner's check key then, and its
    /// `partial::closure_body_key` then (`None`: the owner's object key stands in).
    ClosureBody(u32, Key, Option<Key>),
    /// An item's deep key, when it has one.
    Item(u32),
    /// The object key of the body behind a `-> impl Trait`.
    Opaque(u32),
    /// The names and layouts of the types in the code (`partial::types_key`), the same until
    /// another source changes. `None`: collected again by each build.
    Types(Option<Key>),
}

/// A type with no closure in it, by the definitions in [`Graph::defs`]: what
/// a later build reads an instance's arguments back from.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub enum Code {
    Int(u8),
    Uint(u8),
    Float(u8),
    Bool,
    Char,
    Str,
    Unit,
    Never,
    Adt(u32, Vec<Arg>),
    Tuple(Vec<Code>),
    Array(Box<Code>, u64),
    Slice(Box<Code>),
    /// Whether it is `'static`, whether it is `&mut`, and the referent.
    Ref(bool, bool, Box<Code>),
    Ptr(bool, Box<Code>),
    FnPtr(Vec<Code>, Box<Code>),
    FnDef(u32, Vec<Arg>),
    /// A `'static` `dyn` (other regions are not encoded).
    Dyn(Vec<TraitCode>),
    /// A const generic argument's value.
    Const(u64),
}

/// One generic argument.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub enum Arg {
    Ty(Code),
    Erased,
    Static,
}

/// A trait reference: the trait, its self type and its arguments.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct TraitCode(pub u32, pub Code, pub Vec<Arg>);

/// What an instance is of, when `def` and a lifetime count do not say.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub enum Shape {
    /// A function's arguments.
    Fn(Vec<Arg>),
    Glue(Code),
    Vtable(Code, TraitCode),
}

/// One instance.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Node {
    pub symbol: String,
    pub unit: String,
    /// The function, for a body that is no closure.
    pub def: Option<u32>,
    /// A function with no type arguments: `def` and how many lifetime
    /// arguments it has name the instance.
    pub plain: bool,
    pub regions: u32,
    /// The instance's types, when every one of them can be written down.
    #[serde(default)]
    pub shape: Option<Shape>,
    /// The body whose key the instance's body has, and its check key then.
    pub owner: Option<u32>,
    pub check: Key,
    pub sources: Vec<Source>,
    pub statics: Vec<u32>,
    /// Its body names a C function that starts a program.
    pub starts: bool,
    /// The nodes it needs emitted.
    pub uses: Vec<u32>,
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Graph {
    pub format: u32,
    pub global: Key,
    pub interface: Key,
    pub program: bool,
    /// How many indices the package had: another number says that some moved.
    pub defs_held: u32,
    /// Each definition a node names: its package, index and path. The path
    /// is what says which one it is once the index moved.
    pub defs: Vec<(u32, u32, String)>,
    /// The deep key each item in the nodes' sources had, by its place in `defs`: what an
    /// instance uses may change with a type it names, though its own body did not.
    pub items: Vec<(u32, Option<Key>)>,
    pub nodes: Vec<Node>,
    /// The entry point's node, and whether it is emitted under the entry
    /// symbol.
    pub main: Option<u32>,
    pub renamed: bool,
}

impl Graph {
    /// The graph in `dir`, if it is readable and of this format.
    #[must_use]
    pub fn load(dir: &Path) -> Option<Graph> {
        let path = dir.join(FILE);
        if !incremental::usable(dir) || !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        // The format leads, so another format's bytes are never decoded.
        let (format, rest) = bytes.split_first_chunk::<4>()?;
        if u32::from_le_bytes(*format) != GRAPH_FORMAT {
            return None;
        }
        let graph: Graph = postcard::from_bytes(rest).ok()?;
        (graph.format == GRAPH_FORMAT).then_some(graph)
    }

    pub fn store(&self, dir: &Path) -> std::io::Result<()> {
        let mut bytes = GRAPH_FORMAT.to_le_bytes().to_vec();
        bytes = postcard::to_extend(self, bytes).map_err(std::io::Error::other)?;
        incremental::replace(&dir.join(FILE), &bytes)
    }

    /// Forget the graph in `dir`: the build that follows did not keep one.
    pub fn remove(dir: &Path) {
        let _ = fs::remove_file(dir.join(FILE));
    }
}
