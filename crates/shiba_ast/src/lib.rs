//! AST node definitions for shibalang.

pub mod cfgscope;
pub mod rehome;
pub mod symbol;
pub mod visit;

pub use symbol::Symbol;

use serde::Serialize;
use shiba_span::Span;

/// A boxed child node.
pub type P<T> = Box<T>;

/// A node identity, unique within one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct NodeId(pub u32);

/// Allocates [`NodeId`]s for one file.
#[derive(Debug, Clone, Default)]
pub struct NodeIdGen {
    next: u32,
}

impl NodeIdGen {
    #[must_use]
    pub fn new() -> NodeIdGen {
        NodeIdGen::default()
    }

    pub fn next_id(&mut self) -> NodeId {
        let id = NodeId(self.next);
        self.next += 1;
        id
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct File {
    /// The `#![..]` that set `windows_subsystem`, as written.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<Attr>,
    pub items: Vec<Item>,
    pub comments: Vec<Comment>,
    /// The values written `json!(..)`, which `fmt` prints so.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub json: Vec<NodeId>,
    /// The calls written `cfg!(..)`, which are the builtin whatever
    /// else is in scope, and which `fmt` prints with the `!` back.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cfg_bang: Vec<NodeId>,
    /// Items whose header failed after its keyword.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_items: Vec<FailedItem>,
    /// top-level items `#[cfg(test)]` removed from a non-test build.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub test_items: Vec<Symbol>,
}

/// An item whose header failed to parse, and the inline modules around it.
#[derive(Debug, Clone, Serialize)]
pub struct FailedItem {
    pub name: Ident,
    pub inline: Vec<Symbol>,
}

/// A comment kept out of line so the formatter can re-attach it by position.
#[derive(Debug, Clone, Serialize)]
pub struct Comment {
    pub span: Span,
    pub text: String,
    pub doc: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Vis {
    #[default]
    Private,
    /// `pub(package)`
    Package,
    /// `pub`
    Public,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: NodeId,
    pub span: Span,
    pub doc: Option<String>,
    pub attrs: Vec<Attr>,
    pub vis: Vis,
    pub kind: ItemKind,
}

#[derive(Debug, Clone, Serialize)]
pub enum ItemKind {
    Fn(FnDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Trait(TraitDecl),
    Impl(ImplDecl),
    Const(ConstDecl),
    Static(StaticDecl),
    TypeAlias(TypeAlias),
    Use(UseDecl),
    Import(ImportDecl),
    Extern(ExternBlock),
    /// `mod name { … }`: a module written inside its parent's file.
    Mod(ModDecl),
}

#[derive(Debug, Clone, Serialize)]
pub struct ModDecl {
    pub name: Ident,
    pub items: Vec<Item>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct Ident {
    pub name: Symbol,
    pub span: Span,
}

impl Ident {
    #[must_use]
    pub fn new(name: &str, span: Span) -> Ident {
        Ident {
            name: Symbol::intern(name),
            span,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Path {
    pub segments: Vec<Ident>,
    pub span: Span,
}

impl Path {
    #[must_use]
    pub fn new(segments: Vec<Ident>, span: Span) -> Path {
        Path { segments, span }
    }

    #[must_use]
    pub fn last(&self) -> Option<&Ident> {
        self.segments.last()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Attr {
    pub name: Ident,
    pub args: Vec<AttrArg>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttrArg {
    pub name: Ident,
    pub value: Option<Lit>,
    /// A nested predicate list: `all(test, unix)`'s arguments.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nested: Vec<AttrArg>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct Generics {
    pub params: Vec<GenericParam>,
    /// `<T, U = i32>`: a type parameter's default, by its position among the
    /// type and const parameters.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub defaults: Vec<(usize, Type)>,
    /// `'b: 'a`, in `<..>` or a `where` clause: `(long, short)`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outlives: Vec<(Lifetime, Lifetime)>,
    pub span: Span,
}

impl Generics {
    #[must_use]
    pub fn empty(span: Span) -> Generics {
        Generics {
            params: Vec::new(),
            defaults: Vec::new(),
            outlives: Vec::new(),
            span,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.params.is_empty()
    }

    /// Type and const parameters, in declaration order.
    pub fn types(&self) -> impl Iterator<Item = &Ident> {
        self.params.iter().filter_map(|param| match param {
            GenericParam::Type(ident) | GenericParam::Const(ident, _) => Some(ident),
            GenericParam::Lifetime(_) => None,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub enum GenericParam {
    Lifetime(Lifetime),
    Type(Ident),
    /// `const N: usize`.
    Const(Ident, Type),
}

#[derive(Debug, Clone, Serialize)]
pub struct Lifetime {
    pub name: Symbol,
    pub span: Span,
}

/// A `where` clause entry: `T: Trait + Trait`.
#[derive(Debug, Clone, Serialize)]
pub struct Bound {
    pub ty: Ident,
    /// `T::Item: Trait`: the projection bounded; `ty` is its head `T`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proj: Option<Type>,
    /// `where Self: Trait`: `ty` is the literal `Self`, not a parameter.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub self_ty: bool,
    pub traits: Vec<TraitRef>,
    /// `T: 'a`, the named lifetimes this bound holds (`'static` is a
    /// trait instead, `std::marker::Static`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lifetimes: Vec<Lifetime>,
    /// `T: ?Sized`, which drops the implicit `Sized` bound rustc gives
    /// every type parameter.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unsized_: bool,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct TraitRef {
    pub path: Path,
    pub args: Vec<Type>,
    pub span: Span,
    /// Written `Fn(A, B) -> R`: `args` is `[(A, B), R]`, with `R` the unit
    /// type when no `->` was written.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub paren: bool,
    /// `Iterator<Item = i32>`: the associated types this reference binds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<TraitBinding>,
}

impl TraitRef {
    /// Whether this is `'static`, which a bound list keeps as a path spelled
    /// with its quote.
    #[must_use]
    pub fn is_static(&self) -> bool {
        matches!(self.path.segments.as_slice(), [only] if only.name.as_str() == "'static")
    }
}

/// One `Name = Type` binding inside a trait reference's arguments.
#[derive(Debug, Clone, Serialize)]
pub struct TraitBinding {
    pub name: Ident,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub enum Param {
    /// `self`, `&self`, `&mut self`, `mut self`
    Receiver(SelfParam),
    Named(NamedParam),
}

#[derive(Debug, Clone, Serialize)]
pub struct SelfParam {
    pub is_ref: bool,
    /// `&'a self`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime: Option<Lifetime>,
    pub mutability: Mutability,
    /// `self: Arc<Self>`, `self: &Arc<Self>`, `self: Box<Self>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ty: Option<Type>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct NamedParam {
    pub name: Ident,
    pub ty: Type,
    /// `mut name: T`, whose binding the body may write.
    pub mutable: bool,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Mutability {
    Mut,
    Not,
}

/// Whether a binding pattern is written `ref`/`ref mut`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum ByRef {
    No,
    Yes(Mutability),
}

impl Mutability {
    #[must_use]
    pub fn is_mut(self) -> bool {
        self == Mutability::Mut
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FnDecl {
    pub name: Ident,
    pub generics: Generics,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub where_: Vec<Bound>,
    /// `None` for a trait or `extern` signature without a body.
    pub body: Option<Block>,
    pub is_unsafe: bool,
    /// `const fn`: callable in a constant's initializer.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_const: bool,
    pub abi: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct StructDecl {
    pub name: Ident,
    pub generics: Generics,
    pub kind: StructKind,
    /// The `where` clause.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub where_: Vec<Bound>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub enum StructKind {
    Named(Vec<Field>),
    Tuple(Vec<Field>),
    Unit,
}

#[derive(Debug, Clone, Serialize)]
pub struct Field {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<Attr>,
    pub vis: Vis,
    pub name: Ident,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnumDecl {
    pub name: Ident,
    pub generics: Generics,
    pub variants: Vec<Variant>,
    /// The `where` clause.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub where_: Vec<Bound>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct Variant {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<Attr>,
    pub name: Ident,
    pub kind: VariantKind,
    /// `= 1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discr: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub enum VariantKind {
    Unit,
    Tuple(Vec<Type>),
    Struct(Vec<Field>),
}

#[derive(Debug, Clone, Serialize)]
pub struct TraitDecl {
    pub name: Ident,
    pub generics: Generics,
    pub supertraits: Vec<TraitRef>,
    /// `trait X: 'a`, a named lifetime supertrait bound.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub supertrait_lifetimes: Vec<Lifetime>,
    /// `trait X where Self: A, T: B`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub where_: Vec<Bound>,
    /// `Fn` members may have no body; `TypeAlias`/`Const` members may have no value.
    pub members: Vec<Item>,
    pub is_unsafe: bool,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImplDecl {
    pub generics: Generics,
    pub trait_: Option<TraitRef>,
    pub self_ty: Type,
    pub where_: Vec<Bound>,
    pub members: Vec<Item>,
    pub is_unsafe: bool,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConstDecl {
    pub name: Ident,
    pub ty: Type,
    /// `None` in a trait declaration.
    pub value: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct StaticDecl {
    pub name: Ident,
    pub ty: Type,
    /// `None` for an `extern` static declaration.
    pub value: Option<Expr>,
    pub is_mut: bool,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct TypeAlias {
    pub name: Ident,
    pub generics: Generics,
    /// `type Item: Display;` in a trait: the bounds on the associated type.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bounds: Vec<TraitRef>,
    /// `type Item: ?Sized`; without it the type is implicitly `Sized`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unsized_: bool,
    /// `None` in a trait declaration.
    pub ty: Option<Type>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct UseDecl {
    pub path: Path,
    /// `use a::b::{c, d}`
    pub list: Option<Vec<Ident>>,
    /// `use a::b as c`
    pub alias: Option<Ident>,
    /// `use a::b::*`, which is `E0401`.
    pub glob: bool,
    pub span: Span,
}

/// `import c "header.h" as name { link = "zlib" }`.
#[derive(Debug, Clone, Serialize)]
pub struct ImportDecl {
    pub lang: ImportLang,
    /// The header or module name, as the string literal decodes.
    pub path: String,
    /// `import c "zlib.h" as zlib`
    pub alias: Option<Ident>,
    /// The `{ link = "zlib" }` list, whose keys the language defines.
    pub options: Vec<ImportOption>,
    pub span: Span,
}

/// The language an `import` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ImportLang {
    C,
    Cpp,
    Python,
}

impl ImportLang {
    /// The keyword the declaration is written with.
    #[must_use]
    pub fn keyword(self) -> &'static str {
        match self {
            ImportLang::C => "c",
            ImportLang::Cpp => "cpp",
            ImportLang::Python => "python",
        }
    }

    /// The option keys this language takes, which is the closed set `E0412`
    /// reports against.
    #[must_use]
    pub fn options(self) -> &'static [&'static str] {
        match self {
            ImportLang::C => &["link"],
            ImportLang::Cpp => &["link", "std", "instantiate"],
            ImportLang::Python => &[],
        }
    }
}

/// One `key = "value"` of an `import`'s option list.
#[derive(Debug, Clone, Serialize)]
pub struct ImportOption {
    pub name: Ident,
    pub value: String,
}

impl ImportDecl {
    /// The module this declaration names: its alias, or the header's stem with
    /// anything that is not a name character replaced by `_`.
    #[must_use]
    pub fn module_name(&self) -> Symbol {
        match &self.alias {
            Some(alias) => alias.name,
            None => Symbol::intern(&derived_name(&self.path)),
        }
    }
}

/// The module name an `import` without `as` gets: a module name has to be a
/// name, so a stem that does not start with a lowercase letter is prefixed.
fn derived_name(path: &str) -> String {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    let mut name: String = stem
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    if !name.starts_with(|ch: char| ch.is_ascii_lowercase()) {
        name.insert_str(0, "c_");
    }
    name
}

#[derive(Debug, Clone, Serialize)]
pub struct ExternBlock {
    pub abi: String,
    pub items: Vec<Item>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct Type {
    pub id: NodeId,
    pub span: Span,
    pub kind: TypeKind,
}

#[derive(Debug, Clone, Serialize)]
pub enum TypeKind {
    Path(Path, Vec<Type>),
    Ref(Option<Lifetime>, Mutability, P<Type>),
    Ptr(Mutability, P<Type>),
    Array(P<Type>, P<Expr>),
    /// `[T; _]`: the length is inferred.
    ArrayInfer(P<Type>),
    Slice(P<Type>),
    Tuple(Vec<Type>),
    FnPtr(Vec<Type>, Option<P<Type>>),
    /// The bounds and the lifetime bound written among them (`+ 'a`).
    Dyn(Vec<TraitRef>, Option<Lifetime>),
    Impl(Vec<TraitRef>),
    Never,
    /// Only from `let` without an annotation.
    Infer,
    /// A const argument in a type-argument list: a literal or `{ expr }`.
    Const(P<Expr>),
    /// First in a value path's arguments only: those written after the type
    /// the path goes through (`Buf::<16>::new`).
    Qualifier(Vec<Type>),
    /// `<T as Trait>::Name`.
    QPath(P<Type>, P<TraitRef>, Ident),
    /// First in a value path's arguments only: `<T as Trait>::f`, whose path
    /// is the trait's with `f` appended.
    QSelf(P<Type>, P<TraitRef>),
}

#[derive(Debug, Clone, Serialize)]
pub struct Expr {
    pub id: NodeId,
    pub span: Span,
    pub kind: ExprKind,
}

#[derive(Debug, Clone, Serialize)]
pub enum ExprKind {
    Lit(Lit),
    Path(Path, Option<Vec<Type>>),
    Unary(UnOp, P<Expr>),
    Binary(BinOp, P<Expr>, P<Expr>),
    Assign(AssignOp, P<Expr>, P<Expr>),
    Call(P<Expr>, Vec<Expr>),
    MethodCall(P<Expr>, Ident, Option<Vec<Type>>, Vec<Expr>),
    Field(P<Expr>, Ident),
    TupleField(P<Expr>, u32),
    Index(P<Expr>, P<Expr>),
    Try(P<Expr>),
    Cast(P<Expr>, Type),
    Ref(Mutability, P<Expr>),
    Deref(P<Expr>),
    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    ArrayRepeat(P<Expr>, P<Expr>),
    /// The turbofish is as [`ExprKind::Path`]'s. A base of
    /// [`ExprKind::Underscore`] is a bare `..` (an assignee's rest).
    StructLit(Path, Option<Vec<Type>>, Vec<(Ident, Expr)>, Option<P<Expr>>),
    Block(Block),
    If(P<Expr>, Block, Option<P<Expr>>),
    Match(P<Expr>, Vec<Arm>),
    Loop(Option<Label>, Block),
    While(Option<Label>, P<Expr>, Block),
    /// `if` with a let-chain head (two `let`s, or a `let` not first).
    IfChain(Vec<CondPart>, Block, Option<P<Expr>>),
    /// `while` with a let-chain head.
    WhileChain(Option<Label>, Vec<CondPart>, Block),
    For(Option<Label>, Pattern, P<Expr>, Block),
    Closure(bool, Vec<Param>, Option<Type>, Block),
    Return(Option<P<Expr>>),
    Break(Option<Label>, Option<P<Expr>>),
    Continue(Option<Label>),
    Unsafe(Block),
    Range(Option<P<Expr>>, Option<P<Expr>>, bool),
    /// `_`, valid only as a destructuring assignee.
    Underscore,
}

/// One `&&` operand of a let-chain head.
#[derive(Debug, Clone, Serialize)]
pub enum CondPart {
    Expr(Expr),
    Let(Pattern, Expr),
}

#[derive(Debug, Clone, Serialize)]
pub struct Label {
    pub name: Symbol,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct Arm {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<Attr>,
    pub pat: Pattern,
    pub guard: Option<P<Expr>>,
    pub body: Block,
    pub span: Span,
    /// The `else` of `let ... else`: its body must have type `!`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub diverges: bool,
    /// On the first arm: the form the `match` was written in.
    #[serde(skip_serializing_if = "Sugar::is_none")]
    pub sugar: Sugar,
}

/// The written form of a `match` the parser built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Sugar {
    #[default]
    None,
    IfLet,
    WhileLet,
    LetElse,
    /// `assert_eq(a, b, message)`; `expr` when the message is one `&str` expression.
    Assert {
        eq: bool,
        expr: bool,
    },
}

impl Sugar {
    #[must_use]
    pub fn is_none(&self) -> bool {
        *self == Sugar::None
    }
}

/// The length of the `return ` that starts `text`, when what follows may
/// start a line: a leading `.`, `&&` or `||` would join the line above.
#[must_use]
pub fn return_prefix(text: &str) -> Option<u32> {
    let rest = text.strip_prefix("return")?;
    let value = rest.trim_start_matches(' ');
    let joins = [".", "&&", "||"].iter().any(|op| value.starts_with(op));
    (!joins && value.len() < rest.len()).then(|| (text.len() - value.len()) as u32)
}

/// The `return e` expressions that end `body`: its tail, or the tail of
/// every branch of a tail `if`, `match` or block. Each is `e` written long.
#[must_use]
pub fn trailing_returns(body: &Block) -> Vec<&Expr> {
    fn block<'a>(block: &'a Block, out: &mut Vec<&'a Expr>) {
        if let Some(tail) = &block.tail {
            expr(tail, out);
        }
    }
    fn expr<'a>(tail: &'a Expr, out: &mut Vec<&'a Expr>) {
        match &tail.kind {
            ExprKind::Return(Some(_)) => out.push(tail),
            ExprKind::Block(inner) | ExprKind::Unsafe(inner) => block(inner, out),
            ExprKind::If(_, then, Some(otherwise))
            | ExprKind::IfChain(_, then, Some(otherwise)) => {
                block(then, out);
                expr(otherwise, out);
            }
            ExprKind::Match(_, arms) => {
                for arm in arms {
                    if !arm.diverges && arm.sugar != Sugar::WhileLet {
                        block(&arm.body, out);
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    block(body, &mut out);
    out
}

/// What a `Vec::from`/`Vec::from_elem` call spells as `vec![..]`.
#[derive(Debug, Clone, Copy)]
pub enum VecSpelling<'a> {
    /// `vec![a, b]`: the array literal and its items.
    List(&'a Expr, &'a [Expr]),
    /// `vec![x; n]`.
    Elem(&'a Expr, &'a Expr),
}

/// `Vec::from([a, b])`, an all-literal `Vec::from(&[a, b])` or
/// `Vec::from_elem(x, n)`: the long spelling of `vec![..]` (by syntax).
#[must_use]
pub fn vec_spelling<'a>(callee: &Expr, args: &'a [Expr]) -> Option<VecSpelling<'a>> {
    let ExprKind::Path(path, None) = &callee.kind else {
        return None;
    };
    let [ty, name] = path.segments.as_slice() else {
        return None;
    };
    if ty.name.as_str() != "Vec" {
        return None;
    }
    let literal = |item: &Expr| match &item.kind {
        ExprKind::Lit(_) => true,
        ExprKind::Unary(UnOp::Neg, inner) => matches!(inner.kind, ExprKind::Lit(_)),
        _ => false,
    };
    match (name.name.as_str(), args) {
        ("from", [array]) => match &array.kind {
            ExprKind::Array(items) if !items.is_empty() => Some(VecSpelling::List(array, items)),
            ExprKind::Ref(Mutability::Not, inner) => match &inner.kind {
                ExprKind::Array(items) if !items.is_empty() && items.iter().all(literal) => {
                    Some(VecSpelling::List(inner, items))
                }
                _ => None,
            },
            _ => None,
        },
        ("from_elem", [value, count]) => Some(VecSpelling::Elem(value, count)),
        _ => None,
    }
}

/// Whether `callee` is a `std::fmt` function whose first argument is its
/// template: `format`, `print`, `println`, `eprint`, `eprintln`.
#[must_use]
pub fn is_format_callee(callee: &Expr) -> bool {
    let ExprKind::Path(path, None) = &callee.kind else {
        return false;
    };
    matches!(
        path.segments.as_slice(),
        [one] if matches!(
            one.name.as_str(),
            "format" | "print" | "println" | "eprint" | "eprintln"
        )
    )
}

/// Whether `name` may sit in a format hole: a `snake_case` local or a
/// `SCREAMING_CASE` const or static, never `self`.
#[must_use]
pub fn format_hole_ident(name: &str) -> bool {
    let word = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let lower = name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_');
    let upper = name.starts_with(|c: char| c.is_ascii_uppercase())
        && !name.chars().any(|c| c.is_ascii_lowercase());
    word && (lower || upper) && name != "self" && name != "_"
}

/// The name a format argument moves into its hole as: a plain identifier.
#[must_use]
pub fn format_hole_name(arg: &Expr) -> Option<&'static str> {
    let ExprKind::Path(path, None) = &arg.kind else {
        return None;
    };
    let [one] = path.segments.as_slice() else {
        return None;
    };
    let name = one.name.as_str();
    format_hole_ident(name).then_some(name)
}

/// Where the hole of a format template ends whose text after the `{` is `rest`: at its `}`,
/// or at the next one if that is the character that fills (`{:}>5}`).
#[must_use]
pub fn hole_end(rest: &str) -> Option<usize> {
    let end = rest.find('}')?;
    let after = &rest[end + 1..];
    let is_first = rest[..end].find(':').is_some_and(|at| at + 1 == end);
    if !is_first || !after.starts_with(['<', '^', '>']) {
        return Some(end);
    }
    let is_spec = |ch: char| ch.is_alphanumeric() || "_$.*#+-?".contains(ch);
    let more = after[1..].find(|ch| !is_spec(ch));
    let more = more.filter(|&at| after[1 + at..].starts_with('}'));
    Some(more.map_or(end, |at| end + 2 + at))
}

/// `text`, a format template (`source` text still has its escapes), with
/// `names[i]` written into its `i`th positional hole (`{:?}` → `{x:?}`).
/// `None` when the positional holes are not `names.len()`, or the template
/// is malformed or has a `{0}`, `$` or `.*` hole.
#[must_use]
pub fn fill_format_holes(text: &str, source: bool, names: &[Option<&str>]) -> Option<String> {
    let mut holes = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        if source && rest.starts_with('\\') {
            at += if rest[1..].starts_with("u{") {
                rest.find('}')? + 1
            } else {
                1 + rest[1..].chars().next().map_or(0, char::len_utf8)
            };
        } else if rest.starts_with("{{") || rest.starts_with("}}") {
            at += 2;
        } else if let Some(after) = rest.strip_prefix('{') {
            let end = hole_end(after)? + 1;
            let body = &rest[1..end];
            if body.contains('$') || body.contains(".*") || body.contains('{') {
                return None;
            }
            if body.is_empty() || body.starts_with(':') {
                holes.push(at + 1);
            } else if !body.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
                return None;
            }
            at += end + 1;
        } else if rest.starts_with('}') {
            return None;
        } else {
            at += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    if holes.len() != names.len() {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (hole, name) in holes.into_iter().zip(names) {
        if let Some(name) = name {
            out.push_str(&text[last..hole]);
            out.push_str(name);
            last = hole;
        }
    }
    out.push_str(&text[last..]);
    Some(out)
}

#[derive(Debug, Clone, Serialize)]
pub struct Block {
    pub id: NodeId,
    pub span: Span,
    pub stmts: Vec<Stmt>,
    pub tail: Option<P<Expr>>,
    #[serde(skip_serializing_if = "TailLead::is_layout")]
    pub lead: TailLead,
}

impl Expr {
    /// `if`, `match`, a loop or a block: Rust ends a statement at its `}`.
    /// `text`, what it is written as, tells one from `matches!(..)` or `(if ..)`.
    #[must_use]
    pub fn ends_statement(&self, text: &str) -> bool {
        let block = matches!(
            self.kind,
            ExprKind::Block(_)
                | ExprKind::Unsafe(_)
                | ExprKind::If(..)
                | ExprKind::IfChain(..)
                | ExprKind::Match(..)
                | ExprKind::Loop(..)
                | ExprKind::While(..)
                | ExprKind::WhileChain(..)
                | ExprKind::For(..)
        );
        let word = text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .next();
        block
            && (text.starts_with(['{', '\''])
                || matches!(
                    word,
                    Some("if" | "match" | "unsafe" | "loop" | "while" | "for" | "let")
                ))
    }
}

/// How a tail follows an expression statement Rust would continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum TailLead {
    /// No such statement before it.
    #[default]
    Free,
    /// Led by a bare `-`, `*`, `&` or index `[e]`, no `;` between.
    Continues,
    /// Any other: `fmt` keeps such a lead in parentheses.
    Apart,
}

impl TailLead {
    /// Only `Continues` changes what the program means.
    #[must_use]
    pub fn is_layout(&self) -> bool {
        *self != TailLead::Continues
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Stmt {
    pub id: NodeId,
    pub span: Span,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<Attr>,
    pub kind: StmtKind,
}

#[derive(Debug, Clone, Serialize)]
pub enum StmtKind {
    /// `let PAT [: T] [= value]`; without a value the binding is initialized
    /// by a later assignment.
    Let(Pattern, Option<Type>, Option<Expr>),
    Expr(Expr),
    Item(Item),
}

#[derive(Debug, Clone, Serialize)]
pub struct Pattern {
    pub id: NodeId,
    pub span: Span,
    pub kind: PatKind,
}

#[derive(Debug, Clone, Serialize)]
pub enum PatKind {
    Wild,
    Lit(Lit),
    /// `lo..hi` or `lo..=hi`; each bound is a `Lit` or `Path` pattern.
    /// Both bounds, and whether the end is in it. One that is left out is `Wild`.
    Range(P<Pattern>, P<Pattern>, bool),
    /// `[ref [mut]] [mut] name [@ pat]`.
    Bind(ByRef, Mutability, Ident, Option<P<Pattern>>),
    Path(Path),
    TupleStruct(Path, Vec<Pattern>),
    Struct(Path, Vec<(Ident, Pattern)>, bool),
    Tuple(Vec<Pattern>),
    Slice(Vec<Pattern>),
    Rest,
    Ref(Mutability, P<Pattern>),
    Or(Vec<Pattern>),
}

#[derive(Debug, Clone, Serialize)]
pub enum Lit {
    Int {
        value: u128,
        suffix: Option<Symbol>,
    },
    /// `-1` in a pattern.
    NegInt {
        value: u128,
        suffix: Option<Symbol>,
    },
    Float {
        value: f64,
        suffix: Option<Symbol>,
    },
    Str(String),
    RawStr(String),
    ByteStr(std::sync::Arc<[u8]>),
    Char(char),
    Bool(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    /// The bitwise operators, one precedence level between arithmetic and
    /// comparison (SPEC §5.2).
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    RemAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    ShlAssign,
    ShrAssign,
}

#[cfg(test)]
mod tests;
