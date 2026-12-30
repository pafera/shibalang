//! `#[derive(SoA)]`: a type with one `Vec` for each field of a struct, as the crate
//! `soa_derive` makes it.
//!
//! Its columns have one length after every method, also when one panics: room is made before
//! anything moves, and lengths are set before a value is dropped. The fields are as visible as
//! the struct's, so code may change one alone: then nothing reads past the shortest, and what
//! moves whole values panics.

use shiba_ast::visit::MutVisitor;
use shiba_ast::{Field, Item, ItemKind, StructKind, Type, TypeKind, Vis};

use super::{Out, SOME};

const VEC: &str = "std::vec::Vec";
const NONE: &str = "std::option::Option::None";
const OPTION: &str = "std::option::Option";
/// With more fields than this a row is made without a `return` for each: the compiler tracks
/// all fields before one at each, which took 4 GB for 400. It runs slower.
const WIDE: usize = 64;
/// Stands for the type of a field, by its index, until [`put_types`].
const TYPE: &str = "__SoaField";

/// The fields that `item` has columns for, or why it has none.
pub(super) fn fields(item: &Item) -> Result<&[Field], String> {
    let (name, why) = match &item.kind {
        ItemKind::Struct(decl) => {
            let name = decl.name.name;
            let why = match &decl.kind {
                _ if !decl.generics.params.is_empty() => "it has generic parameters",
                StructKind::Named(fields) if !fields.is_empty() => return Ok(fields),
                _ => "it has no named fields",
            };
            (name, why)
        }
        ItemKind::Enum(decl) => (decl.name.name, "it is an enum"),
        _ => return Err("only a struct can derive `SoA`".to_string()),
    };
    Err(format!(
        "cannot derive `SoA` for `{name}`: {why}; it needs a struct with named fields and without \
         generic parameters"
    ))
}

/// Put the types of `fields` where the source of [`source`] names them.
pub(super) fn put_types(item: &mut Item, fields: &[Field]) {
    struct Put<'f>(&'f [Field]);
    impl MutVisitor<'_> for Put<'_> {
        fn walk_type(&mut self, ty: &mut Type) {
            match &mut ty.kind {
                TypeKind::Path(path, args) => {
                    let at = match path.segments.as_slice() {
                        [one] => one.name.as_str().strip_prefix(TYPE),
                        _ => None,
                    };
                    match at.and_then(|at| at.parse::<usize>().ok()) {
                        Some(at) => *ty = self.0[at].ty.clone(),
                        None => args.iter_mut().for_each(|arg| self.walk_type(arg)),
                    }
                }
                TypeKind::Ref(_, _, inner) => self.walk_type(inner),
                _ => {}
            }
        }
    }
    if let ItemKind::Struct(decl) = &mut item.kind {
        if let StructKind::Named(columns) = &mut decl.kind {
            for column in columns {
                Put(fields).walk_type(&mut column.ty);
            }
        }
    }
}

fn vis(vis: &Vis) -> &'static str {
    match vis {
        Vis::Private => "",
        Vis::Package => "pub(package) ",
        Vis::Public => "pub ",
    }
}

/// The items for the struct `name`, whose `columns` are named as source spells them. `asked` are
/// the traits it derives.
pub(super) fn source(name: &str, item: &Item, fields: &[Field], asked: &[&str]) -> String {
    let columns: Vec<String> = (fields.iter())
        .map(|field| shiba_lexer::source_name(field.name.name.as_str()).into_owned())
        .collect();
    let mut soa = Soa {
        name,
        vis: vis(&item.vis),
        fields,
        columns,
        out: Out {
            text: String::new(),
            depth: 0,
        },
    };
    soa.structs(asked);
    soa.vec();
    soa.whole();
    soa.refs(asked.contains(&"Clone"));
    soa.iterators();
    soa.conversions();
    soa.out.text
}

struct Soa<'a> {
    name: &'a str,
    vis: &'static str,
    fields: &'a [Field],
    columns: Vec<String>,
    out: Out,
}

impl Soa<'_> {
    fn line(&mut self, text: &str) {
        self.out.line(text);
    }

    /// A struct literal or pattern: each column with what `value` gives for it.
    fn each(&self, of: &str, value: impl Fn(usize, &str) -> String) -> String {
        let parts: Vec<String> = (self.columns.iter().enumerate())
            .map(|(at, column)| format!("{column}: {}", value(at, column)))
            .collect();
        format!("{of} {{ {} }}", parts.join(", "))
    }

    /// One line for each column.
    fn all(&mut self, line: impl Fn(usize, &str) -> String) {
        for at in 0..self.columns.len() {
            let text = line(at, &self.columns[at]);
            self.out.line(&text);
        }
    }

    /// Ends a body with `()`: a call on a column whose type is an error would be `W0007` there.
    fn unit(&mut self) {
        self.line("()");
    }

    fn declare(&mut self, name: &str, derives: &[&str], ty: impl Fn(usize) -> String, own: bool) {
        if !derives.is_empty() {
            self.line(&format!("#[derive({})]", derives.join(", ")));
        }
        self.line(&format!("{}struct {name} {{", self.vis));
        let shown: Vec<&str> = (self.fields.iter())
            .map(|field| if own { vis(&field.vis) } else { "" })
            .collect();
        self.all(|at, column| format!("{}{column}: {}", shown[at], ty(at)));
        self.line("}");
    }

    fn structs(&mut self, asked: &[&str]) {
        let name = self.name;
        let with = |own: &[&'static str], of: &[&'static str]| -> Vec<&'static str> {
            let more = of.iter().filter(|one| asked.contains(one));
            own.iter().chain(more).copied().collect()
        };
        self.declare(
            &format!("{name}Vec"),
            &with(&["Default"], &["Clone", "Debug", "PartialEq"]),
            |at| format!("{VEC}<{TYPE}{at}>"),
            true,
        );
        self.declare(
            &format!("{name}Ref<'a>"),
            &with(&["Clone", "Copy"], &["Debug", "PartialEq"]),
            |at| format!("&'a {TYPE}{at}"),
            true,
        );
        self.declare(
            &format!("{name}RefMut<'a>"),
            &with(&[], &["Debug", "PartialEq"]),
            |at| format!("&'a mut {TYPE}{at}"),
            true,
        );
        self.declare(
            &format!("{name}Iter<'a>"),
            &[],
            |at| format!("std::slice::Iter<'a, {TYPE}{at}>"),
            false,
        );
        self.declare(
            &format!("{name}IterMut<'a>"),
            &[],
            |at| format!("std::slice::IterMut<'a, {TYPE}{at}>"),
            false,
        );
        self.declare(
            &format!("{name}IntoIter"),
            &[],
            |at| format!("std::vec::IntoIter<{TYPE}{at}>"),
            false,
        );
    }

    /// The methods that move no whole value.
    fn vec(&mut self) {
        let name = self.name;
        self.line(&format!("impl {name}Vec {{"));
        self.line(&format!("pub fn new() -> {name}Vec {{"));
        let new = self.each(&format!("{name}Vec"), |_, _| format!("{VEC}::new()"));
        self.line(&new);
        self.line("}");
        self.line("#[track_caller]");
        self.line(&format!(
            "pub fn with_capacity(capacity: usize) -> {name}Vec {{"
        ));
        let new = self.each(&format!("{name}Vec"), |_, _| {
            format!("{VEC}::with_capacity(capacity)")
        });
        self.line(&new);
        self.line("}");
        self.line("pub fn len(&self) -> usize {");
        self.all(|at, column| match at {
            0 => format!("let len = self.{column}.len()"),
            _ => format!("let len = std::cmp::min(len, self.{column}.len())"),
        });
        self.line("len");
        self.line("}");
        self.line("pub fn is_empty(&self) -> bool {");
        self.line("self.len() == 0");
        self.line("}");
        self.line("#[track_caller]");
        self.line("pub fn reserve(&mut self, additional: usize) {");
        self.all(|_, column| format!("self.{column}.reserve(additional)"));
        self.unit();
        self.line("}");
        self.line("pub fn truncate(&mut self, len: usize) {");
        // Every length is set before a value is dropped, which may panic.
        self.all(|at, column| {
            format!("let __f{at} = self.{column}.drain(std::cmp::min(len, self.{column}.len())..)")
        });
        self.all(|at, _| format!("std::mem::drop(__f{at})"));
        self.line("}");
        self.line("pub fn clear(&mut self) {");
        self.line("self.truncate(0)");
        self.line("}");
        for (get, of, borrow) in [("get", "Ref", "&"), ("get_mut", "RefMut", "&mut ")] {
            self.line(&format!(
                "pub fn {get}({borrow}self, index: usize) -> {OPTION}<{name}{of}<'_>> {{"
            ));
            self.line("if index >= self.len() {");
            self.line(&format!("return {NONE}"));
            self.line("}");
            let row = self.each(&format!("{name}{of}"), |_, column| {
                format!("{borrow}self.{column}[index]")
            });
            self.line(&format!("{SOME}({row})"));
            self.line("}");
        }
        for (iter, of, borrow) in [("iter", "Iter", "&"), ("iter_mut", "IterMut", "&mut ")] {
            self.line(&format!("pub fn {iter}({borrow}self) -> {name}{of}<'_> {{"));
            self.line("let len = self.len()");
            let row = self.each(&format!("{name}{of}"), |_, column| {
                format!("self.{column}[..len].{iter}()")
            });
            self.line(&row);
            self.line("}");
        }
        self.line("}");
    }

    /// The methods that need every column to have one length. The first column refuses a wrong
    /// index before anything changes.
    fn whole(&mut self) {
        let name = self.name;
        let apart = self.each(name, |at, _| format!("__f{at}"));
        self.line(&format!("impl {name}Vec {{"));
        self.line("#[track_caller]");
        self.line("fn __rows(&self) -> usize {");
        self.all(|at, column| match at {
            0 => format!("let len = self.{column}.len()"),
            _ => format!("let same = same && self.{column}.len() == len"),
        });
        if self.columns.len() > 1 {
            self.out.text = self
                .out
                .text
                .replacen("let same = same && ", "let same = ", 1);
            self.line("if !same {");
            self.line(&format!(
                "{NONE}::<()>.expect(\"the fields of `{name}Vec` have different lengths\")"
            ));
            self.line("}");
        }
        self.line("len");
        self.line("}");
        self.line("#[track_caller]");
        self.line(&format!("pub fn push(&mut self, value: {name}) {{"));
        self.line("self.__rows()");
        self.room();
        self.line(&format!("let {apart} = value"));
        self.all(|at, column| format!("self.{column}.push(__f{at})"));
        self.unit();
        self.line("}");
        self.line("#[track_caller]");
        self.line(&format!("pub fn pop(&mut self) -> {OPTION}<{name}> {{"));
        self.line("let len = self.__rows()");
        self.line("if len == 0 {");
        self.line(&format!("return {NONE}"));
        self.line("}");
        self.line(&format!("{SOME}(self.swap_remove(len - 1))"));
        self.line("}");
        self.line("#[track_caller]");
        self.line(&format!(
            "pub fn insert(&mut self, index: usize, value: {name}) {{"
        ));
        self.line("self.__rows()");
        self.room();
        self.line(&format!("let {apart} = value"));
        self.all(|at, column| format!("self.{column}.insert(index, __f{at})"));
        self.unit();
        self.line("}");
        for remove in ["remove", "swap_remove"] {
            self.line("#[track_caller]");
            self.line(&format!(
                "pub fn {remove}(&mut self, index: usize) -> {name} {{"
            ));
            self.line("self.__rows()");
            let row = self.each(name, |_, column| format!("self.{column}.{remove}(index)"));
            self.line(&row);
            self.line("}");
        }
        self.sort();
        self.line("}");
    }

    /// Room for one more value in each column, before one of them changes.
    fn room(&mut self) {
        self.all(|_, column| {
            format!(
                "if self.{column}.len() == self.{column}.capacity() {{ self.{column}.reserve(1) }}"
            )
        });
    }

    /// The order is found first, as `key` may panic; then each value moves to its place once.
    fn sort(&mut self) {
        let name = self.name;
        self.line("#[track_caller]");
        self.line(&format!(
            "pub fn sort_by_key<SoaKey, SoaBy>(&mut self, mut key: SoaBy) where \
             SoaBy: std::ops::FnMut({name}Ref<'_>) -> SoaKey, SoaKey: std::cmp::Ord {{"
        ));
        self.line("let len = self.__rows()");
        self.line(&format!(
            "let mut order: {VEC}<usize> = {VEC}::with_capacity(len)"
        ));
        self.line("for at in 0..len {");
        self.line("order.push(at)");
        self.line("}");
        self.line("order.sort_by(fn(left, right) {");
        self.line("let left = key(self.get(*left).unwrap())");
        self.line("std::cmp::Ord::cmp(&left, &key(self.get(*right).unwrap()))");
        self.line("})");
        self.line("for start in 0..len {");
        self.line("let mut at = start");
        self.line("while order[at] != start {");
        self.line("let next = order[at]");
        self.all(|_, column| format!("self.{column}.swap(at, next)"));
        self.line("order[at] = at");
        self.line("at = next");
        self.line("}");
        self.line("order[at] = at");
        self.line("}");
        self.line("}");
    }

    fn refs(&mut self, clones: bool) {
        if !clones {
            return;
        }
        let name = self.name;
        for of in ["Ref", "RefMut"] {
            self.line(&format!("impl<'a> {name}{of}<'a> {{"));
            self.line(&format!("pub fn to_owned(&self) -> {name} {{"));
            let row = self.each(name, |_, column| {
                format!("std::clone::Clone::clone(&*self.{column})")
            });
            self.line(&row);
            self.line("}");
            self.line("}");
        }
    }

    fn iterators(&mut self) {
        let name = self.name;
        for (iter, item) in [
            ("Iter<'a>", format!("{name}Ref<'a>")),
            ("IterMut<'a>", format!("{name}RefMut<'a>")),
            ("IntoIter", name.to_string()),
        ] {
            let params = if iter.ends_with('>') { "<'a>" } else { "" };
            let of = item.trim_end_matches("<'a>").to_string();
            let first = self.columns[0].clone();
            let hint = format!("std::iter::Iterator::size_hint(&self.{first})");
            self.line(&format!(
                "impl{params} std::iter::Iterator for {name}{iter} {{"
            ));
            self.line(&format!("type Item = {item}"));
            self.line(&format!("fn next(&mut self) -> {OPTION}<{item}> {{"));
            self.row(&of, &hint, "std::iter::Iterator::next");
            self.line("}");
            self.line(&format!(
                "fn size_hint(&self) -> (usize, {OPTION}<usize>) {{"
            ));
            self.line(&hint);
            self.line("}");
            self.line("}");
            self.line(&format!(
                "impl{params} std::iter::DoubleEndedIterator for {name}{iter} {{"
            ));
            self.line(&format!("fn next_back(&mut self) -> {OPTION}<{item}> {{"));
            self.row(&of, &hint, "std::iter::DoubleEndedIterator::next_back");
            self.line("}");
            self.line("}");
            self.line(&format!(
                "impl{params} std::iter::ExactSizeIterator for {name}{iter} {{}}"
            ));
        }
    }

    /// The next row, from what `step` gives of each column. They end together.
    fn row(&mut self, of: &str, hint: &str, step: &str) {
        let row = if self.columns.len() <= WIDE {
            self.all(|at, column| {
                format!("let {SOME}(__f{at}) = {step}(&mut self.{column}) else {{ return {NONE} }}")
            });
            self.each(of, |at, _| format!("__f{at}"))
        } else {
            self.line(&format!("if {hint}.0 == 0 {{ return {NONE} }}"));
            self.each(of, |_, column| {
                format!("{step}(&mut self.{column}).unwrap()")
            })
        };
        self.line(&format!("{SOME}({row})"));
    }

    fn conversions(&mut self) {
        let name = self.name;
        for (own, iter, item, call) in [
            ("&'a ", "Iter<'a>", "Ref<'a>", "iter"),
            ("&'a mut ", "IterMut<'a>", "RefMut<'a>", "iter_mut"),
        ] {
            self.line(&format!(
                "impl<'a> std::iter::IntoIterator for {own}{name}Vec {{"
            ));
            self.line(&format!("type Item = {name}{item}"));
            self.line(&format!("type IntoIter = {name}{iter}"));
            self.line(&format!("fn into_iter(self) -> {name}{iter} {{"));
            self.line(&format!("self.{call}()"));
            self.line("}");
            self.line("}");
        }
        self.line(&format!("impl std::iter::IntoIterator for {name}Vec {{"));
        self.line(&format!("type Item = {name}"));
        self.line(&format!("type IntoIter = {name}IntoIter"));
        self.line("#[track_caller]");
        self.line(&format!("fn into_iter(self) -> {name}IntoIter {{"));
        self.line("self.__rows()");
        let row = self.each(&format!("{name}IntoIter"), |_, column| {
            format!("std::iter::IntoIterator::into_iter(self.{column})")
        });
        self.line(&row);
        self.line("}");
        self.line("}");
        // A type parameter that is not the struct.
        let from = if name == "SoaFrom" {
            "SoaFrom2"
        } else {
            "SoaFrom"
        };
        let bound = format!("where {from}: std::iter::IntoIterator<Item = {name}>");
        self.line(&format!("impl std::iter::Extend<{name}> for {name}Vec {{"));
        self.line("#[track_caller]");
        self.line(&format!(
            "fn extend<{from}>(&mut self, iter: {from}) {bound} {{"
        ));
        self.line("self.__rows()");
        self.line("let iter = std::iter::IntoIterator::into_iter(iter)");
        self.line("self.reserve(std::iter::Iterator::size_hint(&iter).0)");
        self.line("for value in iter {");
        self.line("self.push(value)");
        self.line("}");
        self.line("}");
        self.line("}");
        self.line(&format!(
            "impl std::iter::FromIterator<{name}> for {name}Vec {{"
        ));
        self.line("#[track_caller]");
        self.line(&format!(
            "fn from_iter<{from}>(iter: {from}) -> {name}Vec {bound} {{"
        ));
        self.line(&format!("let mut all = {name}Vec::new()"));
        self.line("std::iter::Extend::extend(&mut all, iter)");
        self.line("all");
        self.line("}");
        self.line("}");
        self.line(&format!(
            "impl std::convert::From<{VEC}<{name}>> for {name}Vec {{"
        ));
        self.line("#[track_caller]");
        self.line(&format!("fn from(all: {VEC}<{name}>) -> {name}Vec {{"));
        self.line("std::iter::FromIterator::from_iter(all)");
        self.line("}");
        self.line("}");
    }
}
