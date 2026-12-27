//! Which types of the project `serde` may write, and what its operators give: a value in a
//! `json!` is of the first, so dropping it does nothing where dropping none of them does.

use std::collections::BTreeSet;

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};

use crate::behaviour::owned;

/// The traits of operators that give a value.
pub const OPERATORS: [&str; 12] = [
    "Add", "BitAnd", "BitOr", "BitXor", "Div", "Mul", "Neg", "Not", "Rem", "Shl", "Shr", "Sub",
];

/// Attributes and derives that write no `impl Serialize`.
const OTHERS: [&str; 40] = [
    "Args",
    "Clone",
    "Copy",
    "Debug",
    "Default",
    "Deserialize",
    "Display",
    "Eq",
    "Error",
    "From",
    "FromRef",
    "FromRow",
    "Hash",
    "Ord",
    "Parser",
    "PartialEq",
    "PartialOrd",
    "Subcommand",
    "ValueEnum",
    "allow",
    "arg",
    "cfg",
    "clap",
    "command",
    "default",
    "deny",
    "deprecated",
    "doc",
    "error",
    "expect",
    "forbid",
    "from",
    "must_use",
    "non_exhaustive",
    "repr",
    "serde",
    "source",
    "sqlx",
    "value",
    "warn",
];

/// What in a `serde` attribute lets a type be written though a part of it is not `Serialize`.
const PARTS: [&str; 8] = [
    "bound",
    "getter",
    "into",
    "remote",
    "serialize_with",
    "skip",
    "skip_serializing",
    "with",
];

/// Types of `std` and of common crates whose drop only frees memory, but for what is in them.
const HARMLESS: [&str; 85] = [
    "AtomicBool",
    "AtomicI16",
    "AtomicI32",
    "AtomicI64",
    "AtomicI8",
    "AtomicIsize",
    "AtomicU16",
    "AtomicU32",
    "AtomicU64",
    "AtomicU8",
    "AtomicUsize",
    "BigDecimal",
    "BigInt",
    "BigUint",
    "BinaryHeap",
    "Bytes",
    "CString",
    "CompactString",
    "Cow",
    "Date",
    "DateTime",
    "Decimal",
    "Error",
    "FixedOffset",
    "FxHashMap",
    "FxHashSet",
    "HeaderMap",
    "HeaderName",
    "HeaderValue",
    "IndexMap",
    "IndexSet",
    "IpAddr",
    "IpNet",
    "Ipv4Addr",
    "Ipv6Addr",
    "LazyCell",
    "LazyLock",
    "Local",
    "Map",
    "Method",
    "Month",
    "Mutex",
    "NaiveDate",
    "NaiveDateTime",
    "NaiveTime",
    "NonZeroU32",
    "NonZeroU64",
    "NonZeroUsize",
    "Number",
    "ObjectId",
    "OffsetDateTime",
    "OnceCell",
    "OnceLock",
    "OrderedFloat",
    "Ordering",
    "OsString",
    "ParseBoolError",
    "ParseFloatError",
    "ParseIntError",
    "Path",
    "PhantomData",
    "PrimitiveDateTime",
    "Range",
    "RangeInclusive",
    "Regex",
    "Result",
    "Reverse",
    "RwLock",
    "SecretString",
    "SmallVec",
    "SmolStr",
    "SocketAddr",
    "StatusCode",
    "SystemTime",
    "TimeDelta",
    "Tz",
    "Ulid",
    "Uri",
    "Url",
    "Utc",
    "Utf8Error",
    "Uuid",
    "Value",
    "Version",
    "Wrapping",
];

/// What is known of a type that has no declaration here.
#[derive(Clone, Copy)]
pub enum Of {
    /// It may be any.
    Any,
    /// `serde` writes it, so it is none that holds something open.
    Written,
    /// Whether `serde` writes it is not known; it only counts if a `Drop` is seen.
    Unknown,
}

impl Of {
    /// Whether the drop of a type `word` may show; `quiet`: it is of `std` and does not.
    pub fn acts(self, word: &str, quiet: bool) -> bool {
        match self {
            Self::Any => !quiet && !HARMLESS.contains(&word),
            Self::Written => ["_", "dyn", "impl", "macro"].contains(&word),
            Self::Unknown => false,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Writes {
    /// The types that are `Serialize`.
    pub types: BTreeSet<String>,
    /// Those with a derive or an attribute that is not known, which may make them so.
    pub maybe: BTreeSet<String>,
    /// The types in them that need not be `Serialize`.
    pub parts: BTreeSet<String>,
    /// A macro, or another name for the trait, may make more of them.
    pub hidden: bool,
    /// The project has a trait `Value`.
    pub is_value: bool,
    /// What the operators of the project give, and whether a macro may make more of them.
    pub given: BTreeSet<String>,
    pub operates: bool,
}

/// All names in `tokens`.
fn words(tokens: TokenStream, into: &mut BTreeSet<String>) {
    for token in tokens {
        match token {
            TokenTree::Ident(word) => {
                into.insert(word.to_string());
            }
            TokenTree::Group(group) => words(group.stream(), into),
            _ => {}
        }
    }
}

/// Whether an attribute of `serde` in `attributes` lets a part be none that it writes.
fn is_loose(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|one| {
        let mut found = BTreeSet::new();
        if let syn::Meta::List(list) = &one.meta {
            words(list.tokens.clone(), &mut found);
        }
        let is = |name: &str| {
            one.path()
                .segments
                .last()
                .is_some_and(|last| last.ident == name)
        };
        is("serde_as")
            || (is("serde") || is("cfg_attr")) && PARTS.iter().any(|part| found.contains(*part))
    })
}

/// The names in `attributes`, and whether one is not known.
fn named(attributes: &[syn::Attribute]) -> (BTreeSet<String>, bool) {
    let mut found = BTreeSet::new();
    let mut is_other = false;
    for one in attributes {
        let is_known = |path: &syn::Path| {
            (path.segments.last()).is_some_and(|last| OTHERS.iter().any(|name| last.ident == name))
        };
        let syn::Meta::List(list) = &one.meta else {
            is_other |= !is_known(one.path());
            continue;
        };
        let mut inside = BTreeSet::new();
        words(list.tokens.clone(), &mut inside);
        if list.path.is_ident("derive") {
            let _ = one.parse_nested_meta(|derive| {
                is_other |= !is_known(&derive.path);
                Ok(())
            });
        } else {
            is_other |= !is_known(&list.path);
        }
        found.extend(inside);
    }
    (found, is_other)
}

impl Writes {
    /// A type `name`, and its fields with their attributes and those of their variants.
    fn add<'a>(
        &mut self,
        name: &syn::Ident,
        attributes: &[syn::Attribute],
        fields: impl Iterator<Item = (&'a [syn::Attribute], &'a syn::Field)>,
    ) {
        let name = name.to_string();
        let (own, is_other) = named(attributes);
        if OPERATORS.iter().any(|operator| own.contains(*operator)) {
            self.given.insert(name.clone());
        }
        let is_written = own.iter().any(|word| word.starts_with("Serialize"));
        if is_written {
            for (variant, field) in fields {
                if [attributes, variant, &field.attrs]
                    .into_iter()
                    .any(is_loose)
                {
                    owned(&field.ty, Some(&name), &mut self.parts);
                }
            }
            self.types.insert(name.clone());
        }
        if is_other {
            self.maybe.insert(name);
        }
    }
}

impl<'ast> Visit<'ast> for Writes {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let fields = item.fields.iter().map(|field| (&[][..], field));
        self.add(&item.ident, &item.attrs, fields);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        let fields = (item.variants.iter())
            .flat_map(|one| one.fields.iter().map(|field| (&one.attrs[..], field)));
        self.add(&item.ident, &item.attrs, fields);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let of = (item.trait_.as_ref()).and_then(|(path, _)| path.segments.last());
        if of.is_some_and(|of| of.ident == "Serialize") {
            let mut own = BTreeSet::new();
            owned(&item.self_ty, None, &mut own);
            // What it writes of its fields is not known.
            self.parts.extend(own.iter().cloned());
            self.types.extend(own);
        }
        if of.is_some_and(|of| OPERATORS.iter().any(|operator| of.ident == operator)) {
            let mut given = BTreeSet::new();
            for one in &item.items {
                if let syn::ImplItem::Type(one) = one {
                    owned(&one.ty, None, &mut given);
                }
            }
            if given.remove("Self") {
                owned(&item.self_ty, None, &mut given);
            }
            self.given.extend(given);
        }
        visit::visit_item_impl(self, item);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.is_value |= item.ident == "Value";
        visit::visit_item_trait(self, item);
    }

    fn visit_use_rename(&mut self, name: &'ast syn::UseRename) {
        let is = |names: &[&str]| names.iter().any(|one| name.ident == one);
        self.hidden |= is(&["Drop", "Serialize"]) && name.rename != "_";
        self.operates |= is(&OPERATORS) && name.rename != "_";
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        // Its values need not be `Serialize`.
        self.hidden |= item.ident.as_ref().is_some_and(|name| name == "json");
        visit::visit_item_macro(self, item);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        // Its types are numbers.
        if (call.path.segments.last()).is_some_and(|last| last.ident == "bitflags") {
            return;
        }
        let mut inside = BTreeSet::new();
        words(call.tokens.clone(), &mut inside);
        let has = |word: &str| inside.contains(word);
        self.hidden |=
            has("impl") && has("Drop") || (inside.iter()).any(|word| word.starts_with("Serialize"));
        self.operates |= has("impl") && OPERATORS.iter().any(|operator| has(operator));
    }
}
