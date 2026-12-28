//! Canonical formatter for `.shiba` source.

mod doc;
mod signature;

use shiba_ast::{
    Arm, AssignOp, Attr, AttrArg, BinOp, Block, Bound, ByRef, Comment, CondPart, EnumDecl, Expr,
    ExprKind, Field, File, FnDecl, GenericParam, Generics, Ident, ImplDecl, Item, ItemKind, Label,
    Lit, NodeId, Param, PatKind, Path, Pattern, Stmt, StmtKind, StructDecl, StructKind, Sugar,
    TailLead, TraitDecl, TraitRef, Type, TypeKind, UnOp, Variant, VariantKind, Vis, P,
};
use shiba_span::{FileId, SourceMap, Span};

use doc::{
    break_parent, concat, fill, flat_text, group, hardline, if_break, join, line, nest, nil,
    softline, text, Doc,
};

pub use signature::{api_signatures, signatures, type_decls, Signature};

/// The canonical maximum line width, from SPEC §14.
pub const WIDTH: usize = 100;

/// Indent of one nesting level.
const INDENT: usize = 4;

/// An array element no wider than this packs with its neighbours, as
/// rustfmt's `short_array_element_width_threshold`.
const SHORT_ELEMENT: u32 = 10;

/// Formats one parsed file to canonical source.
#[must_use]
pub fn format_file(file: &File, sm: &SourceMap) -> String {
    let mut fmt = Fmt::new(file, sm);
    let body = fmt.file(file);
    // Every comment must be printed exactly once; otherwise leave the file alone.
    let complete = fmt.emitted == fmt.comments.len() && fmt.seen.iter().all(|seen| *seen);
    debug_assert!(complete, "formatter dropped or duplicated a comment");
    if !complete {
        return sm.text(fmt.file).to_string();
    }
    let mut out = doc::render(&body, WIDTH);
    while out.ends_with('\n') {
        out.pop();
    }
    // An empty file stays empty.
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// True when `source` is exactly what [`format_file`] would produce.
#[must_use]
pub fn is_canonical(file: &File, sm: &SourceMap, source: &str) -> bool {
    format_file(file, sm) == source
}

struct Fmt<'a> {
    sm: &'a SourceMap,
    file: FileId,
    comments: Vec<&'a Comment>,
    next: usize,
    in_extern: bool,
    /// Comments printed so far, and which ones (the exactly-once check).
    emitted: usize,
    seen: Vec<bool>,
    /// Suppresses comments, for `shibac api` signatures.
    quiet: bool,
    /// The next statement keeps the parentheses of `(if ..)`.
    grouped: bool,
    /// The next statement is not the first of its block.
    follows: bool,
    /// The next `& &x` keeps its space.
    spaced: bool,
    /// The `return e` expressions that end a body: each is printed as `e`.
    strip: std::collections::HashSet<NodeId>,
    /// The values written `json!(..)`.
    json: &'a [NodeId],
    /// The `cfg!(..)` calls that a user `cfg` shadows, which keep their
    /// `!`: dropping it would make the call the user's function.
    cfg_bang: std::collections::HashSet<NodeId>,
}

/// One element of a comma list with the comments around it.
struct Entry {
    lead: Vec<Doc>,
    doc: Doc,
    trail: Option<Doc>,
}

impl<'a> Fmt<'a> {
    fn new(file: &'a File, sm: &'a SourceMap) -> Fmt<'a> {
        let id = file
            .items
            .first()
            .map(|item| item.span.file)
            .or_else(|| file.attrs.first().map(|attr| attr.span.file))
            .or_else(|| file.comments.first().map(|comment| comment.span.file))
            .unwrap_or(FileId(0));
        let mut comments: Vec<&Comment> = file.comments.iter().collect();
        comments.sort_by_key(|comment| comment.span.lo);
        Fmt {
            sm,
            file: id,
            seen: vec![false; comments.len()],
            comments,
            next: 0,
            in_extern: false,
            emitted: 0,
            quiet: false,
            grouped: false,
            follows: false,
            spaced: false,
            strip: std::collections::HashSet::new(),
            json: &file.json,
            cfg_bang: shiba_ast::cfgscope::shadowed_calls(file)
                .intersection(&file.cfg_bang.iter().copied().collect())
                .copied()
                .collect(),
        }
    }

    // ---- comments ---------------------------------------------------------

    fn line_of(&self, offset: u32) -> u32 {
        let span = Span::new(self.file, offset, offset);
        self.sm.lookup(span).line
    }

    /// Every comment that ends before `offset`, each on its own line.
    fn leading(&mut self, offset: u32) -> Doc {
        let mut parts = Vec::new();
        for doc in self.take_before(offset) {
            parts.push(doc);
            parts.push(hardline());
        }
        concat(parts)
    }

    /// The `//!` lines that open the file, before `offset`, each followed
    /// by its line break.
    fn header(&mut self, offset: u32) -> Vec<Doc> {
        let mut out = Vec::new();
        while !self.quiet {
            let Some(comment) = self.comments.get(self.next).copied() else {
                break;
            };
            let bang = self.sm.snippet(comment.span).starts_with("//!");
            if comment.span.hi > offset || comment.doc || !bang {
                break;
            }
            out.push(self.comment_doc(comment));
            out.push(hardline());
        }
        out
    }

    /// The docs of every unprinted comment that ends before `offset`.
    fn take_before(&mut self, offset: u32) -> Vec<Doc> {
        let mut out = Vec::new();
        while !self.quiet {
            let Some(comment) = self.comments.get(self.next).copied() else {
                break;
            };
            if comment.span.hi > offset {
                break;
            }
            out.push(self.comment_doc(comment));
        }
        out
    }

    /// True when an unprinted comment starts inside `lo..hi`.
    fn has_comment_in(&self, lo: u32, hi: u32) -> bool {
        !self.quiet
            && self.comments[self.next..]
                .iter()
                .take_while(|comment| comment.span.lo < hi)
                .any(|comment| comment.span.lo >= lo)
    }

    /// A comment on the same source line as the node's last token, which the
    /// caller appends after two spaces. It must start before `limit`.
    ///
    /// A `///` doc comment is never one: it always starts a line of its own
    /// and belongs to the item after it, however far the node's span reaches.
    fn trailing_before(&mut self, span: Span, limit: u32) -> Option<&'a Comment> {
        if self.quiet {
            return None;
        }
        let comment = *self.comments.get(self.next)?;
        if comment.doc || comment.span.lo < span.lo || comment.span.lo >= limit {
            return None;
        }
        if self.line_of(comment.span.lo) != self.line_of(span.hi.saturating_sub(1)) {
            return None;
        }
        Some(comment)
    }

    /// The doc of a trailing comment, with the break it forces.
    fn trailing_doc(&mut self, span: Span, limit: u32) -> Option<Doc> {
        let comment = self.trailing_before(span, limit)?;
        Some(concat([
            text("  "),
            self.comment_doc(comment),
            break_parent(),
        ]))
    }

    /// Prints the next comment (which must be `comment`) and marks it.
    fn comment_doc(&mut self, comment: &Comment) -> Doc {
        debug_assert!(!self.seen[self.next], "comment printed twice");
        self.seen[self.next] = true;
        self.next += 1;
        self.emitted += 1;
        let prefix = if comment.doc { "///" } else { "//" };
        let raw = self.sm.snippet(comment.span).trim_end();
        let body = raw.strip_prefix(prefix).unwrap_or(&comment.text);
        if body.trim().is_empty() {
            return text(prefix);
        }
        // `////x` and `//!x` are plain comments that must stay as written.
        if !comment.doc && (body.starts_with('/') || body.starts_with('!')) {
            return text(format!("{prefix}{body}"));
        }
        let body = body.strip_prefix(' ').unwrap_or(body);
        text(format!("{prefix} {}", body.trim_end()))
    }

    fn with_trailing(&mut self, parts: &mut Vec<Doc>, span: Span) {
        if let Some(doc) = self.trailing_doc(span, u32::MAX) {
            parts.push(doc);
        }
    }

    // ---- file -------------------------------------------------------------

    fn file(&mut self, file: &File) -> Doc {
        let mut parts = Vec::new();
        for attr in &file.attrs {
            parts.push(self.leading(attr.span.lo));
            parts.push(self.file_attr(attr));
            self.with_trailing(&mut parts, attr.span);
            parts.push(hardline());
        }
        let blocks = self.items(&file.items, u32::MAX);
        if blocks.is_empty() && !parts.is_empty() {
            return concat(parts);
        }
        if !parts.is_empty() {
            parts.push(hardline());
        }
        parts.push(separated(blocks));
        parts.push(hardline());
        concat(parts)
    }

    /// The items of a file or an inline module with the comments up to
    /// `end`, each with whether a blank line goes before it.
    fn items(&mut self, items: &[Item], end: u32) -> Vec<(bool, Doc)> {
        let mut blocks: Vec<(bool, Doc)> = Vec::new();
        let mut i = 0;
        while i < items.len() {
            if matches!(items[i].kind, ItemKind::Use(_)) {
                let start = i;
                while i < items.len() && matches!(items[i].kind, ItemKind::Use(_)) {
                    i += 1;
                }
                // A `//!` header belongs to the file, not to the `use` that
                // happens to follow it: sorting must not carry it away.
                let mut header = if start == 0 {
                    self.header(items[0].span.lo)
                } else {
                    Vec::new()
                };
                let mut first = true;
                for (blank, doc) in self.use_run(&items[start..i]) {
                    let doc = if header.is_empty() {
                        doc
                    } else {
                        let mut parts = std::mem::take(&mut header);
                        parts.push(doc);
                        concat(parts)
                    };
                    let blank = if blocks.is_empty() {
                        false
                    } else if first {
                        true
                    } else {
                        blank
                    };
                    blocks.push((blank, doc));
                    first = false;
                }
                continue;
            }
            let doc = self.item(&items[i]);
            blocks.push((!blocks.is_empty(), doc));
            i += 1;
        }
        let mut blank = !blocks.is_empty();
        for doc in self.take_before(end) {
            blocks.push((blank, doc));
            blank = false;
        }
        blocks
    }

    /// A run of `use` items, sorted into the `std`, external and `pkg` groups.
    fn use_run(&mut self, run: &[Item]) -> Vec<(bool, Doc)> {
        let mut sorted: Vec<(u8, String, Doc)> = Vec::with_capacity(run.len());
        for item in run {
            let flat = doc::render(&self.item_kind(&item.kind), 1_000_000);
            let doc = self.item(item);
            sorted.push((use_group(item), flat, doc));
        }
        sorted.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let mut out = Vec::with_capacity(sorted.len());
        let mut previous = None;
        for (group, _, doc) in sorted {
            out.push((previous.is_some_and(|prev| prev != group), doc));
            previous = Some(group);
        }
        out
    }

    // ---- items ------------------------------------------------------------

    fn item(&mut self, item: &Item) -> Doc {
        let mut parts = vec![self.leading(item.span.lo)];
        for (i, attr) in item.attrs.iter().enumerate() {
            if i > 0 {
                parts.push(self.leading(attr.span.lo));
            }
            parts.push(self.attr(attr));
            self.with_trailing(&mut parts, attr.span);
            parts.push(hardline());
        }
        if !item.attrs.is_empty() {
            parts.push(self.leading(kind_lo(&item.kind)));
        }
        parts.push(match item.vis {
            Vis::Private => nil(),
            Vis::Package => text("pub(package) "),
            Vis::Public => text("pub "),
        });
        parts.push(self.item_kind(&item.kind));
        self.with_trailing(&mut parts, item.span);
        concat(parts)
    }

    fn item_kind(&mut self, kind: &ItemKind) -> Doc {
        match kind {
            ItemKind::Fn(decl) => self.fn_decl(decl),
            ItemKind::Struct(decl) => self.struct_decl(decl),
            ItemKind::Enum(decl) => self.enum_decl(decl),
            ItemKind::Trait(decl) => self.trait_decl(decl),
            ItemKind::Impl(decl) => self.impl_decl(decl),
            ItemKind::Const(decl) => {
                let mut parts = vec![
                    text("const "),
                    name_doc(decl.name.name),
                    text(": "),
                    self.ty(&decl.ty),
                ];
                if let Some(value) = &decl.value {
                    parts.push(text(" = "));
                    parts.push(self.expr(value, 0));
                }
                concat(parts)
            }
            ItemKind::Static(decl) => {
                let mut parts = vec![text("static ")];
                if decl.is_mut {
                    parts.push(text("mut "));
                }
                parts.push(name_doc(decl.name.name));
                parts.push(text(": "));
                parts.push(self.ty(&decl.ty));
                if let Some(value) = &decl.value {
                    parts.push(text(" = "));
                    parts.push(self.expr(value, 0));
                }
                concat(parts)
            }
            ItemKind::TypeAlias(decl) => {
                let mut parts = vec![text("type "), name_doc(decl.name.name)];
                parts.push(self.generics(&decl.generics));
                if !(decl.bounds.is_empty() && decl.lifetimes.is_empty()) || decl.unsized_ {
                    let mut items: Vec<Doc> = Vec::new();
                    if decl.unsized_ {
                        items.push(text("?Sized"));
                    }
                    items.extend(decl.bounds.iter().map(|tr| self.trait_ref(tr)));
                    for lifetime in &decl.lifetimes {
                        items.push(text(format!("'{}", lifetime.name.as_str())));
                    }
                    parts.push(text(": "));
                    parts.push(join(text(" + "), items));
                }
                if let Some(ty) = &decl.ty {
                    parts.push(text(" = "));
                    parts.push(self.ty(ty));
                }
                concat(parts)
            }
            ItemKind::Use(decl) => {
                let mut parts = vec![text("use "), self.path(&decl.path)];
                if let Some(list) = &decl.list {
                    let items: Vec<Doc> = list.iter().map(|ident| name_doc(ident.name)).collect();
                    parts.push(text("::{"));
                    parts.push(join(text(", "), items));
                    parts.push(text("}"));
                }
                if decl.glob {
                    parts.push(text("::*"));
                }
                if let Some(alias) = &decl.alias {
                    parts.push(text(" as "));
                    parts.push(name_doc(alias.name));
                }
                concat(parts)
            }
            ItemKind::Import(decl) => {
                let mut parts = vec![
                    text("import "),
                    text(decl.lang.keyword()),
                    text(" "),
                    text(quote_str(&decl.path)),
                ];
                if let Some(alias) = &decl.alias {
                    parts.push(text(" as "));
                    parts.push(name_doc(alias.name));
                }
                if !decl.options.is_empty() {
                    let items: Vec<Doc> = decl
                        .options
                        .iter()
                        .map(|option| {
                            text(format!(
                                "{} = {}",
                                option.name.name,
                                quote_str(&option.value)
                            ))
                        })
                        .collect();
                    parts.push(text(" { "));
                    parts.push(join(text(", "), items));
                    parts.push(text(" }"));
                }
                concat(parts)
            }
            ItemKind::Extern(block) => {
                // The block's ABI already covers its members.
                let saved = std::mem::replace(&mut self.in_extern, true);
                let mut members = Vec::new();
                for item in &block.items {
                    members.push(self.item(item));
                }
                members.extend(self.take_before(block.span.hi.saturating_sub(1)));
                self.in_extern = saved;
                concat([
                    text("extern "),
                    text(quote_str(&block.abi)),
                    text(" "),
                    braced(members),
                ])
            }
            ItemKind::Mod(decl) => {
                let blocks = self.items(&decl.items, decl.span.hi.saturating_sub(1));
                let body = if blocks.is_empty() {
                    Vec::new()
                } else {
                    vec![separated(blocks)]
                };
                concat([
                    text("mod "),
                    name_doc(decl.name.name),
                    text(" "),
                    braced(body),
                ])
            }
        }
    }

    fn attr(&mut self, attr: &Attr) -> Doc {
        let mut parts = vec![text("#["), name_doc(attr.name.name)];
        if !attr.args.is_empty() {
            let args: Vec<Doc> = attr.args.iter().map(|arg| self.attr_arg(arg)).collect();
            parts.push(text("("));
            parts.push(join(text(", "), args));
            parts.push(text(")"));
        }
        parts.push(text("]"));
        concat(parts)
    }

    /// `#![windows_subsystem = ".."]`, or the `#![cfg_attr(..)]` around it.
    fn file_attr(&mut self, attr: &Attr) -> Doc {
        let args: Vec<Doc> = attr.args.iter().map(|arg| self.attr_arg(arg)).collect();
        if attr.name.name.as_str() == "cfg_attr" {
            concat([text("#![cfg_attr("), join(text(", "), args), text(")]")])
        } else {
            concat([text("#!["), concat(args), text("]")])
        }
    }

    /// One attribute argument, which may nest: `all(unix, not(test))`.
    fn attr_arg(&mut self, arg: &AttrArg) -> Doc {
        if let Some(value) = &arg.value {
            return concat([
                name_doc(arg.name.name),
                text(" = "),
                self.lit(value, arg.span, true),
            ]);
        }
        if arg.nested.is_empty() {
            return name_doc(arg.name.name);
        }
        let inner: Vec<Doc> = arg
            .nested
            .iter()
            .map(|child| self.attr_arg(child))
            .collect();
        concat([
            name_doc(arg.name.name),
            text("("),
            join(text(", "), inner),
            text(")"),
        ])
    }

    fn fn_decl(&mut self, decl: &FnDecl) -> Doc {
        let mut parts = Vec::new();
        if decl.is_const {
            parts.push(text("const "));
        }
        if decl.is_unsafe {
            parts.push(text("unsafe "));
        }
        if let Some(abi) = decl.abi.as_ref().filter(|_| !self.in_extern) {
            parts.push(text("extern "));
            parts.push(text(quote_str(abi)));
            parts.push(text(" "));
        }
        parts.push(text("fn "));
        parts.push(name_doc(decl.name.name));
        parts.push(self.generics(&decl.generics));
        let limit = (decl.ret.as_ref().map(|ty| ty.span.lo))
            .or_else(|| decl.where_.first().map(|bound| bound.span.lo))
            .or_else(|| decl.body.as_ref().map(|body| body.span.lo))
            .unwrap_or(decl.span.hi);
        parts.push(self.params(&decl.params, limit));
        if let Some(ret) = &decl.ret {
            parts.push(text(" -> "));
            parts.push(self.ty(ret));
        }
        parts.push(self.where_clause(&decl.where_, &decl.generics));
        if let Some(body) = &decl.body {
            self.strip_returns(body);
            parts.push(text(" "));
            parts.push(self.block(body));
        }
        concat(parts)
    }

    fn params(&mut self, params: &[Param], limit: u32) -> Doc {
        if params.is_empty() {
            return text("()");
        }
        let mut entries = Vec::new();
        for (i, param) in params.iter().enumerate() {
            let span = param_span(param);
            let lead = self.take_before(span.lo);
            let doc = self.param(param);
            let next = params.get(i + 1).map_or(limit, |next| param_span(next).lo);
            let trail = self.trailing_doc(span, next);
            entries.push(Entry { lead, doc, trail });
        }
        match list_entries("(", ")", entries, Vec::new()) {
            Doc::Group(inner) => Doc::Strict(inner),
            doc => doc,
        }
    }

    fn param(&mut self, param: &Param) -> Doc {
        match param {
            Param::Receiver(this) => {
                let mut parts = Vec::new();
                if this.is_ref {
                    parts.push(text("&"));
                }
                if let Some(lifetime) = &this.lifetime {
                    parts.push(text(format!("'{} ", lifetime.name.as_str())));
                }
                if this.mutability.is_mut() {
                    parts.push(text("mut "));
                }
                parts.push(text("self"));
                // `self: Arc<Self>`.
                if let Some(ty) = &this.ty {
                    parts.push(text(": "));
                    parts.push(self.ty(ty));
                }
                concat(parts)
            }
            Param::Named(named) => {
                let mut parts = Vec::new();
                if named.mutable {
                    parts.push(text("mut "));
                }
                parts.push(name_doc(named.name.name));
                // A closure parameter left to inference has no written type.
                if !matches!(named.ty.kind, TypeKind::Infer) {
                    parts.push(text(": "));
                    parts.push(self.ty(&named.ty));
                }
                concat(parts)
            }
        }
    }

    fn struct_decl(&mut self, decl: &StructDecl) -> Doc {
        let mut parts = vec![text("struct "), name_doc(decl.name.name)];
        parts.push(self.generics(&decl.generics));
        let where_ = self.where_clause(&decl.where_, &decl.generics);
        match &decl.kind {
            StructKind::Unit => parts.push(where_),
            StructKind::Tuple(fields) => {
                let items: Vec<Doc> = fields
                    .iter()
                    .map(|field| {
                        let ty = self.ty(&field.ty);
                        match field.vis {
                            Vis::Private => ty,
                            Vis::Public => concat(vec![text("pub "), ty]),
                            Vis::Package => concat(vec![text("pub(package) "), ty]),
                        }
                    })
                    .collect();
                parts.push(list("(", ")", items));
                parts.push(where_);
            }
            StructKind::Named(fields) => {
                parts.push(where_);
                let mut entries: Vec<Doc> = fields.iter().map(|field| self.field(field)).collect();
                parts.push(text(" "));
                let dangling = self.take_before(decl.span.hi.saturating_sub(1));
                if dangling.is_empty() {
                    parts.push(braced_soft(entries));
                } else {
                    entries.extend(dangling);
                    parts.push(braced(entries));
                }
            }
        }
        concat(parts)
    }

    fn field(&mut self, field: &Field) -> Doc {
        let mut parts = vec![self.leading(field.span.lo)];
        for (i, attr) in field.attrs.iter().enumerate() {
            if i > 0 {
                parts.push(self.leading(attr.span.lo));
            }
            parts.push(self.attr(attr));
            parts.push(hardline());
        }
        if field.vis != Vis::Private {
            parts.push(text(if field.vis == Vis::Public {
                "pub "
            } else {
                "pub(package) "
            }));
        }
        parts.push(name_doc(field.name.name));
        parts.push(text(": "));
        parts.push(self.ty(&field.ty));
        self.with_trailing(&mut parts, field.span);
        concat(parts)
    }

    fn enum_decl(&mut self, decl: &EnumDecl) -> Doc {
        let mut parts = vec![text("enum "), name_doc(decl.name.name)];
        parts.push(self.generics(&decl.generics));
        parts.push(self.where_clause(&decl.where_, &decl.generics));
        let mut variants: Vec<Doc> = decl
            .variants
            .iter()
            .map(|variant| self.variant(variant))
            .collect();
        variants.extend(self.take_before(decl.span.hi.saturating_sub(1)));
        parts.push(text(" "));
        parts.push(braced(variants));
        concat(parts)
    }

    fn variant(&mut self, variant: &Variant) -> Doc {
        let mut parts = vec![self.leading(variant.span.lo)];
        for (i, attr) in variant.attrs.iter().enumerate() {
            if i > 0 {
                parts.push(self.leading(attr.span.lo));
            }
            parts.push(self.attr(attr));
            parts.push(hardline());
        }
        parts.push(name_doc(variant.name.name));
        match &variant.kind {
            VariantKind::Unit => {}
            VariantKind::Tuple(types) => {
                let items: Vec<Doc> = types.iter().map(|ty| self.ty(ty)).collect();
                parts.push(list("(", ")", items));
            }
            VariantKind::Struct(fields) => {
                let mut entries: Vec<Doc> = fields.iter().map(|field| self.field(field)).collect();
                parts.push(text(" "));
                let dangling = self.take_before(variant.span.hi.saturating_sub(1));
                if dangling.is_empty() {
                    parts.push(braced_soft(entries));
                } else {
                    entries.extend(dangling);
                    parts.push(braced(entries));
                }
            }
        }
        if let Some(discr) = &variant.discr {
            parts.push(text(" = "));
            parts.push(self.expr(discr, 0));
        }
        self.with_trailing(&mut parts, variant.span);
        concat(parts)
    }

    fn trait_decl(&mut self, decl: &TraitDecl) -> Doc {
        let mut parts = Vec::new();
        if decl.is_unsafe {
            parts.push(text("unsafe "));
        }
        parts.push(text("trait "));
        parts.push(name_doc(decl.name.name));
        parts.push(self.generics(&decl.generics));
        if !decl.supertraits.is_empty() || !decl.supertrait_lifetimes.is_empty() {
            let mut items: Vec<Doc> = decl
                .supertraits
                .iter()
                .map(|tr| self.trait_ref(tr))
                .collect();
            // `trait X: 'a`, a named lifetime supertrait bound.
            for lifetime in &decl.supertrait_lifetimes {
                items.push(text(format!("'{}", lifetime.name.as_str())));
            }
            parts.push(text(": "));
            parts.push(join(text(" + "), items));
        }
        parts.push(self.where_clause(&decl.where_, &decl.generics));
        let mut members: Vec<Doc> = decl.members.iter().map(|item| self.item(item)).collect();
        members.extend(self.take_before(decl.span.hi.saturating_sub(1)));
        parts.push(text(" "));
        parts.push(braced(members));
        concat(parts)
    }

    fn impl_decl(&mut self, decl: &ImplDecl) -> Doc {
        let mut parts = Vec::new();
        if decl.is_unsafe {
            parts.push(text("unsafe "));
        }
        parts.push(text("impl"));
        parts.push(self.generics(&decl.generics));
        parts.push(text(" "));
        if let Some(tr) = &decl.trait_ {
            parts.push(self.trait_ref(tr));
            parts.push(text(" for "));
        }
        parts.push(self.ty(&decl.self_ty));
        parts.push(self.where_clause(&decl.where_, &decl.generics));
        let mut members: Vec<Doc> = decl.members.iter().map(|item| self.item(item)).collect();
        members.extend(self.take_before(decl.span.hi.saturating_sub(1)));
        parts.push(text(" "));
        parts.push(braced(members));
        concat(parts)
    }

    fn generics(&mut self, generics: &Generics) -> Doc {
        if generics.is_empty() {
            return nil();
        }
        let mut typed = 0;
        let mut items: Vec<Doc> = Vec::new();
        for param in &generics.params {
            let doc = match param {
                GenericParam::Lifetime(lifetime) => {
                    // `'b: 'a + 'c`.
                    let shorts: Vec<String> = (generics.outlives.iter())
                        .filter(|(long, _)| long.name == lifetime.name)
                        .map(|(_, short)| format!("'{}", short.name.as_str()))
                        .collect();
                    if shorts.is_empty() {
                        text(format!("'{}", lifetime.name.as_str()))
                    } else {
                        text(format!(
                            "'{}: {}",
                            lifetime.name.as_str(),
                            shorts.join(" + ")
                        ))
                    }
                }
                GenericParam::Type(ident) => {
                    let default = generics.defaults.iter().find(|(at, _)| *at == typed);
                    typed += 1;
                    match default {
                        Some((_, ty)) => {
                            concat([text(format!("{} = ", ident.name.as_str())), self.ty(ty)])
                        }
                        None => name_doc(ident.name),
                    }
                }
                GenericParam::Const(ident, ty) => {
                    typed += 1;
                    concat([
                        text(format!("const {}: ", ident.name.as_str())),
                        self.ty(ty),
                    ])
                }
            };
            items.push(doc);
        }
        list("<", ">", items)
    }

    fn where_clause(&mut self, bounds: &[Bound], generics: &Generics) -> Doc {
        // A bound on a lifetime declared above (an impl's) goes here.
        let declared = |name| {
            (generics.params.iter())
                .any(|param| matches!(param, GenericParam::Lifetime(own) if own.name == name))
        };
        let mut items: Vec<Vec<String>> = Vec::new();
        let mut longs: Vec<shiba_ast::Symbol> = Vec::new();
        for (long, _) in &generics.outlives {
            if !declared(long.name) && !longs.contains(&long.name) {
                longs.push(long.name);
            }
        }
        for long in longs {
            let shorts: Vec<String> = (generics.outlives.iter())
                .filter(|(own, _)| own.name == long)
                .map(|(_, short)| format!("'{}", short.name.as_str()))
                .collect();
            let mut bounds = shorts;
            bounds[0] = format!("'{}: {}", long.as_str(), bounds[0]);
            items.push(bounds);
        }
        if bounds.is_empty() && items.is_empty() {
            return nil();
        }
        for bound in bounds {
            let mut parts: Vec<String> = Vec::new();
            // `?Sized` comes first, as rustc writes it.
            if bound.unsized_ {
                parts.push("?Sized".to_string());
            }
            for tr in &bound.traits {
                parts.push(flat(&self.trait_ref(tr)));
            }
            // `T: 'a`, a named lifetime among the bounds.
            for lifetime in &bound.lifetimes {
                parts.push(format!("'{}", lifetime.name.as_str()));
            }
            let subject = match &bound.proj {
                Some(proj) => flat(&self.ty(proj)),
                None => flat(&name_doc(bound.ty.name)),
            };
            if parts.is_empty() {
                parts.push(String::new());
            }
            parts[0] = format!("{subject}: {}", parts[0]);
            items.push(parts);
        }
        concat([text(" where "), nest(INDENT, Doc::Where(items))])
    }

    fn trait_ref(&mut self, tr: &TraitRef) -> Doc {
        let mut parts = vec![self.path(&tr.path)];
        if let (true, [inputs, output]) = (tr.paren, tr.args.as_slice()) {
            let items: Vec<Doc> = match &inputs.kind {
                TypeKind::Tuple(items) => items.iter().map(|ty| self.ty(ty)).collect(),
                _ => vec![self.ty(inputs)],
            };
            // `FnMut(T)` stays whole, as a lone `<..>` does.
            if items.len() == 1 {
                parts.push(concat([text("("), concat(items), text(")")]));
            } else {
                parts.push(list("(", ")", items));
            }
            if !matches!(&output.kind, TypeKind::Tuple(items) if items.is_empty()) {
                parts.push(text(" -> "));
                parts.push(self.ty(output));
            }
            return concat(parts);
        }
        if !tr.args.is_empty() && tr.bindings.is_empty() {
            parts.push(self.type_args(&tr.args));
        }
        if !tr.bindings.is_empty() {
            let mut items: Vec<Doc> = tr.args.iter().map(|ty| self.ty(ty)).collect();
            for binding in &tr.bindings {
                items.push(concat([
                    name_doc(binding.name.name),
                    text(" = "),
                    self.ty(&binding.ty),
                ]));
            }
            parts.push(list("<", ">", items));
            return concat(parts);
        }
        concat(parts)
    }

    fn path(&mut self, path: &Path) -> Doc {
        let segments: Vec<Doc> = path
            .segments
            .iter()
            .map(|segment| name_doc(segment.name))
            .collect();
        join(text("::"), segments)
    }

    fn type_args(&mut self, args: &[Type]) -> Doc {
        let items: Vec<Doc> = args.iter().map(|ty| self.ty(ty)).collect();
        list("<", ">", items)
    }

    // ---- types ------------------------------------------------------------

    fn ty(&mut self, ty: &Type) -> Doc {
        match &ty.kind {
            TypeKind::Path(path, args) => {
                let mut parts = vec![self.path(path)];
                if !args.is_empty() {
                    parts.push(self.type_args(args));
                }
                concat(parts)
            }
            TypeKind::Ref(lifetime, mutability, inner) => {
                let mut parts = vec![text("&")];
                if let Some(lifetime) = lifetime {
                    parts.push(text(format!("'{} ", lifetime.name.as_str())));
                }
                if mutability.is_mut() {
                    parts.push(text("mut "));
                }
                parts.push(self.ty(inner));
                concat(parts)
            }
            TypeKind::Ptr(mutability, inner) => concat([
                text(if mutability.is_mut() {
                    "*mut "
                } else {
                    "*const "
                }),
                self.ty(inner),
            ]),
            TypeKind::Array(inner, len) => concat([
                text("["),
                self.ty(inner),
                text("; "),
                self.expr(len, 0),
                text("]"),
            ]),
            TypeKind::ArrayInfer(inner) => concat([text("["), self.ty(inner), text("; _]")]),
            TypeKind::Slice(inner) => concat([text("["), self.ty(inner), text("]")]),
            TypeKind::Tuple(types) => {
                let items: Vec<Doc> = types.iter().map(|ty| self.ty(ty)).collect();
                tuple(items)
            }
            TypeKind::FnPtr(params, ret) => {
                let items: Vec<Doc> = params.iter().map(|ty| self.ty(ty)).collect();
                let mut parts = vec![text("fn"), list("(", ")", items)];
                if let Some(ret) = ret {
                    parts.push(text(" -> "));
                    parts.push(self.ty(ret));
                }
                concat(parts)
            }
            TypeKind::Dyn(traits, lifetime) => {
                let object = self.trait_object("dyn", traits);
                match lifetime {
                    Some(lifetime) => {
                        concat([object, text(format!(" + '{}", lifetime.name.as_str()))])
                    }
                    None => object,
                }
            }
            TypeKind::Impl(traits) => self.trait_object("impl", traits),
            TypeKind::Never => text("!"),
            TypeKind::Infer => text("_"),
            // Canonical: a literal or a name is bare, anything else braced.
            TypeKind::Const(value) => match &value.kind {
                ExprKind::Lit(_) => self.expr(value, 0),
                ExprKind::Path(path, None) if path.segments.len() == 1 => self.expr(value, 0),
                _ => concat([text("{ "), self.expr(value, 0), text(" }")]),
            },
            TypeKind::Qualifier(types) => self.type_args(types),
            TypeKind::QPath(inner, tr, name, args) => {
                let mut parts = vec![self.qself(inner, tr), text("::"), name_doc(name.name)];
                if !args.is_empty() {
                    parts.push(self.type_args(args));
                }
                concat(parts)
            }
            TypeKind::QSelf(inner, tr) => self.qself(inner, tr),
        }
    }

    /// `<T as Trait>`.
    fn qself(&mut self, inner: &Type, tr: &TraitRef) -> Doc {
        concat([
            text("<"),
            self.ty(inner),
            text(" as "),
            self.trait_ref(tr),
            text(">"),
        ])
    }

    fn trait_object(&mut self, keyword: &str, traits: &[TraitRef]) -> Doc {
        let items: Vec<Doc> = traits.iter().map(|tr| self.trait_ref(tr)).collect();
        concat([text(format!("{keyword} ")), join(text(" + "), items)])
    }

    // ---- patterns ---------------------------------------------------------

    /// An or-pattern under `@` or `&` keeps its parentheses.
    fn grouped_pattern(&mut self, pattern: &Pattern) -> Doc {
        let doc = self.pattern(pattern);
        if matches!(pattern.kind, PatKind::Or(_)) {
            concat([text("("), doc, text(")")])
        } else {
            doc
        }
    }

    fn pattern(&mut self, pattern: &Pattern) -> Doc {
        match &pattern.kind {
            PatKind::Wild => text("_"),
            PatKind::Lit(lit) => self.lit(lit, pattern.span, true),
            PatKind::Range(start, end, inclusive) => {
                let bound = |this: &mut Self, bound: &Pattern| match bound.kind {
                    PatKind::Wild => text(""),
                    _ => this.pattern(bound),
                };
                concat([
                    bound(self, start),
                    text(if *inclusive { "..=" } else { ".." }),
                    bound(self, end),
                ])
            }
            PatKind::Bind(by_ref, mutability, ident, sub) => {
                let mut parts = Vec::new();
                match by_ref {
                    ByRef::Yes(shiba_ast::Mutability::Mut) => parts.push(text("ref mut ")),
                    ByRef::Yes(shiba_ast::Mutability::Not) => parts.push(text("ref ")),
                    ByRef::No => {}
                }
                if mutability.is_mut() {
                    parts.push(text("mut "));
                }
                parts.push(name_doc(ident.name));
                if let Some(sub) = sub {
                    parts.push(text(" @ "));
                    parts.push(self.grouped_pattern(sub));
                }
                concat(parts)
            }
            PatKind::Path(path) => self.path(path),
            PatKind::TupleStruct(path, patterns) => {
                let items: Vec<Doc> = patterns.iter().map(|pat| self.pattern(pat)).collect();
                concat([self.path(path), list("(", ")", items)])
            }
            PatKind::Struct(path, fields, rest) => {
                let mut items: Vec<Doc> = fields
                    .iter()
                    .map(|(name, pat)| {
                        let plain = matches!(
                            &pat.kind,
                            PatKind::Bind(ByRef::No, shiba_ast::Mutability::Not, bound, None)
                                if bound.name == name.name
                        );
                        if plain {
                            name_doc(name.name)
                        } else {
                            concat([name_doc(name.name), text(": "), self.pattern(pat)])
                        }
                    })
                    .collect();
                if *rest {
                    items.push(text(".."));
                }
                let body = join(text(", "), items);
                concat([self.path(path), text(" { "), body, text(" }")])
            }
            PatKind::Tuple(patterns) => {
                let items: Vec<Doc> = patterns.iter().map(|pat| self.pattern(pat)).collect();
                tuple(items)
            }
            PatKind::Slice(patterns) => {
                let items: Vec<Doc> = patterns.iter().map(|pat| self.pattern(pat)).collect();
                concat([text("["), join(text(", "), items), text("]")])
            }
            PatKind::Rest => text(".."),
            PatKind::Ref(mutability, inner) => {
                let mark = match mutability {
                    shiba_ast::Mutability::Mut => "&mut ",
                    shiba_ast::Mutability::Not => "&",
                };
                let own = matches!(inner.kind, PatKind::Range(..))
                    || matches!(inner.kind, PatKind::Bind(_, own, ..) if own.is_mut() && !mutability.is_mut());
                let inner = self.grouped_pattern(inner);
                if own {
                    return concat([text(mark), text("("), inner, text(")")]);
                }
                concat([text(mark), inner])
            }
            PatKind::Or(patterns) => {
                let items: Vec<Doc> = patterns.iter().map(|pat| self.pattern(pat)).collect();
                join(text(" | "), items)
            }
        }
    }

    // ---- statements and blocks --------------------------------------------

    /// Note the `return e` expressions that end `body` (SPEC §5.3).
    fn strip_returns(&mut self, body: &Block) {
        let source = self.sm.text(self.file);
        for found in shiba_ast::trailing_returns(body) {
            let rest = source.get(found.span.lo as usize..).unwrap_or("");
            if shiba_ast::return_prefix(rest).is_some() {
                self.strip.insert(found.id);
            }
        }
    }

    fn block(&mut self, block: &Block) -> Doc {
        let mut entries = Vec::new();
        for (at, stmt) in block.stmts.iter().enumerate() {
            self.grouped = block.lead != TailLead::Free && at + 1 == block.stmts.len();
            self.follows = at > 0;
            entries.push(self.stmt(stmt));
        }
        if let Some(tail) = &block.tail {
            let mut parts = vec![self.leading(tail.span.lo)];
            // Parentheses would make the rejected line a tail of its own.
            self.spaced = block.lead == TailLead::Continues && leads_ref_ref(tail);
            let mut doc = self.line_expr(tail);
            // Bare, it would continue the statement before.
            if (block.lead == TailLead::Apart && doc.first_text().starts_with(['-', '*', '&', '[']))
                || (!block.stmts.is_empty() && joins(&doc))
            {
                doc = concat([text("("), doc, text(")")]);
            }
            parts.push(doc);
            self.with_trailing(&mut parts, tail.span);
            entries.push(concat(parts));
        }
        entries.extend(self.take_before(block.span.hi.saturating_sub(1)));
        braced(entries)
    }

    fn stmt(&mut self, stmt: &Stmt) -> Doc {
        let grouped = std::mem::take(&mut self.grouped);
        let follows = std::mem::take(&mut self.follows);
        let mut parts = vec![self.leading(stmt.span.lo)];
        for (i, attr) in stmt.attrs.iter().enumerate() {
            if i > 0 {
                parts.push(self.leading(attr.span.lo));
            }
            parts.push(self.attr(attr));
            parts.push(hardline());
        }
        parts.push(match &stmt.kind {
            StmtKind::Let(_, None, Some(value)) | StmtKind::Expr(value)
                if let_else(value).is_some() =>
            {
                let (scrutinee, arms) = let_else(value).expect("checked");
                concat([
                    text("let "),
                    self.pattern(&arms[0].pat),
                    text(" = "),
                    self.expr(scrutinee, 0),
                    text(" else "),
                    self.block(&arms[1].body),
                ])
            }
            StmtKind::Let(pattern, ty, value) => {
                let mut parts = vec![text("let "), self.pattern(pattern)];
                if let Some(ty) = ty {
                    parts.push(text(": "));
                    parts.push(self.ty(ty));
                }
                // `let x: T` with no value is initialized later.
                if let Some(value) = value {
                    parts.push(text(" = "));
                    parts.push(self.line_expr(value));
                }
                concat(parts)
            }
            StmtKind::Expr(expr) => {
                let doc = self.line_expr(expr);
                if (grouped && expr.ends_statement(doc.first_text()))
                    || (follows && (joins(&doc) || is_index(expr)))
                {
                    concat([text("("), doc, text(")")])
                } else {
                    doc
                }
            }
            StmtKind::Item(item) => self.item(item),
        });
        self.with_trailing(&mut parts, stmt.span);
        concat(parts)
    }

    // ---- expressions ------------------------------------------------------

    /// An expression that ends a line: parenthesised when it ends in `>`,
    /// which would continue the expression onto the next line.
    fn line_expr(&mut self, expr: &Expr) -> Doc {
        let doc = self.expr(expr, 0);
        if self.ends_angle(expr) {
            concat([text("("), doc, text(")")])
        } else {
            doc
        }
    }

    /// True when the printed `expr` ends in `>`: a cast to a generic type.
    fn ends_angle(&mut self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Cast(_, ty) => doc::render(&self.ty(ty), WIDTH).ends_with('>'),
            ExprKind::Unary(_, inner) | ExprKind::Ref(_, inner) | ExprKind::Deref(inner) => {
                precedence(inner) >= PREC_UNARY && self.ends_angle(inner)
            }
            ExprKind::Binary(_, _, right) | ExprKind::Assign(_, _, right) => self.ends_angle(right),
            ExprKind::Range(_, Some(end), _) => self.ends_angle(end),
            ExprKind::Return(Some(value)) | ExprKind::Break(_, Some(value)) => {
                self.ends_angle(value)
            }
            _ => false,
        }
    }

    fn expr(&mut self, expr: &Expr, min: u8) -> Doc {
        let doc = self.expr_inner(expr);
        if precedence(expr) < min {
            concat([text("("), doc, text(")")])
        } else {
            doc
        }
    }

    /// One operand of a binary expression: parenthesised when precedence or
    /// the `&&`/`||` mixing rule requires it.
    fn operand(&mut self, expr: &Expr, min: u8, op: BinOp, force: bool) -> Doc {
        let doc = self.expr_inner(expr);
        if force || precedence(expr) < min || mixes_logical(op, expr) {
            concat([text("("), doc, text(")")])
        } else {
            doc
        }
    }

    /// An expression something follows, parenthesised when it ends in a
    /// `return` or `break`, which would take what follows as its value.
    fn left(&mut self, expr: &Expr, min: u8) -> Doc {
        let doc = self.expr_inner(expr);
        if precedence(expr) < min || ends_in_jump(expr) {
            concat([text("("), doc, text(")")])
        } else {
            doc
        }
    }

    fn expr_inner(&mut self, expr: &Expr) -> Doc {
        if self.json.contains(&expr.id) {
            return concat([text("json!("), self.json_value(expr), text(")")]);
        }
        match &expr.kind {
            ExprKind::Lit(lit) => self.lit(lit, expr.span, true),
            ExprKind::Path(path, args) => self.path_expr(path, args.as_deref()),
            ExprKind::Unary(op, inner) => {
                let symbol = match op {
                    UnOp::Neg => "-",
                    UnOp::Not => "!",
                };
                concat([text(symbol), self.expr(inner, PREC_UNARY)])
            }
            ExprKind::Binary(op, ..) if matches!(precedence(expr), 6 | 7) => {
                self.arith_chain(expr, *op)
            }
            ExprKind::Binary(op, left, right) => self.binary(expr, *op, left, right),
            ExprKind::Assign(op, left, right) => concat([
                self.left(left, PREC_ASSIGN + 1),
                text(format!(" {} ", assign_op_text(*op))),
                self.expr(right, PREC_ASSIGN),
            ]),
            ExprKind::Call(callee, args) => {
                if self.cfg_bang.contains(&expr.id) {
                    return concat([text("cfg!"), self.call_args(args, expr.span.hi)]);
                }
                if let Some(doc) = self.vec_literal(callee, args, expr.span) {
                    return doc;
                }
                if let Some(doc) = self.format_inline(callee, args, expr.span) {
                    return doc;
                }
                if let Some(doc) = self.assert_plain(callee, args, expr.span.hi) {
                    return doc;
                }
                // `(x.f)(..)` calls a field; without parentheses it is a method call.
                let callee = if matches!(callee.kind, ExprKind::Field(..)) {
                    concat([text("("), self.expr_inner(callee), text(")")])
                } else {
                    self.left(callee, PREC_POSTFIX)
                };
                let args = self.call_args(args, expr.span.hi);
                concat([callee, args])
            }
            ExprKind::MethodCall(receiver, name, generics, args) => {
                self.method_call(receiver, name, generics.as_deref(), args, expr.span.hi)
            }
            ExprKind::Field(receiver, name) => concat([
                self.left(receiver, PREC_POSTFIX),
                text("."),
                name_doc(name.name),
            ]),
            ExprKind::TupleField(receiver, index) => {
                concat([self.left(receiver, PREC_POSTFIX), text(format!(".{index}"))])
            }
            ExprKind::Index(receiver, index) => concat([
                self.left(receiver, PREC_POSTFIX),
                text("["),
                self.expr(index, 0),
                text("]"),
            ]),
            ExprKind::Try(inner) => concat([self.left(inner, PREC_POSTFIX), text("?")]),
            ExprKind::Cast(inner, ty) => {
                concat([self.left(inner, PREC_CAST), text(" as "), self.ty(ty)])
            }
            ExprKind::Ref(mutability, inner) => {
                let mut parts = vec![text("&")];
                if mutability.is_mut() {
                    parts.push(text("mut "));
                } else if std::mem::take(&mut self.spaced) {
                    parts.push(text(" "));
                }
                parts.push(self.expr(inner, PREC_UNARY));
                concat(parts)
            }
            ExprKind::Deref(inner) => concat([text("*"), self.expr(inner, PREC_UNARY)]),
            ExprKind::Tuple(items) if items.len() != 1 => {
                self.expr_list("(", ")", items, expr.span.hi)
            }
            ExprKind::Tuple(items) => {
                let docs: Vec<Doc> = items.iter().map(|item| self.expr(item, 0)).collect();
                tuple(docs)
            }
            ExprKind::Array(items) => self.array(items, expr.span),
            ExprKind::ArrayRepeat(value, count) => concat([
                text("["),
                self.expr(value, 0),
                text("; "),
                self.expr(count, 0),
                text("]"),
            ]),
            ExprKind::StructLit(path, args, fields, base) => {
                let path = self.path_expr(path, args.as_deref());
                self.struct_lit(&path, fields, base, expr.span)
            }
            ExprKind::Block(block) => self.block(block),
            ExprKind::If(condition, then, otherwise) => {
                self.if_expr(condition, then, otherwise.as_deref())
            }
            ExprKind::Match(scrutinee, arms)
                if arms.len() == 2 && arms[0].sugar == Sugar::IfLet =>
            {
                self.if_let(scrutinee, arms)
            }
            ExprKind::Match(scrutinee, arms) => {
                if let [arm @ Arm {
                    sugar: sugar @ Sugar::Assert { .. },
                    ..
                }] = arms.as_slice()
                {
                    if let Some(doc) = self.assert_call(scrutinee, arm, *sugar) {
                        return doc;
                    }
                }
                let head = concat([text("match "), self.head(scrutinee), text(" ")]);
                let mut entries: Vec<Doc> = (arms.iter().enumerate())
                    .map(|(at, arm)| self.arm(arm, arms.get(at + 1)))
                    .collect();
                entries.extend(self.take_before(expr.span.hi.saturating_sub(1)));
                concat([head, braced(entries)])
            }
            ExprKind::Loop(label, block) if while_let(block).is_some() => {
                let (scrutinee, arms) = while_let(block).expect("checked");
                let mut parts = label_prefix(label.as_ref());
                parts.push(text("while "));
                parts.push(self.let_head(scrutinee, &arms[0]));
                parts.push(self.block(&arms[0].body));
                concat(parts)
            }
            ExprKind::Loop(label, block) => {
                let mut parts = label_prefix(label.as_ref());
                parts.push(text("loop "));
                parts.push(self.block(block));
                concat(parts)
            }
            ExprKind::While(label, condition, block) => {
                let mut parts = label_prefix(label.as_ref());
                parts.push(text("while "));
                parts.push(self.head(condition));
                parts.push(text(" "));
                parts.push(self.block(block));
                concat(parts)
            }
            ExprKind::IfChain(conds, then, otherwise) => {
                let head = concat([text("if "), self.cond_parts(conds)]);
                self.if_tail(head, then, otherwise.as_deref())
            }
            ExprKind::WhileChain(label, conds, block) => {
                let mut parts = label_prefix(label.as_ref());
                parts.push(text("while "));
                parts.push(self.cond_parts(conds));
                parts.push(self.block(block));
                concat(parts)
            }
            ExprKind::For(label, pattern, iter, block) => {
                let mut parts = label_prefix(label.as_ref());
                parts.push(text("for "));
                parts.push(self.pattern(pattern));
                parts.push(text(" in "));
                parts.push(self.head(iter));
                parts.push(text(" "));
                parts.push(self.block(block));
                concat(parts)
            }
            ExprKind::Closure(is_move, params, ret, body) => {
                self.closure(*is_move, params, ret.as_ref(), body)
            }
            ExprKind::Return(value) => match value {
                Some(value) if self.strip.contains(&expr.id) => self.expr(value, 0),
                Some(value) => concat([text("return "), self.expr(value, 0)]),
                None => text("return"),
            },
            ExprKind::Break(label, value) => self.break_expr(label.as_ref(), value.as_deref()),
            ExprKind::Continue(label) => match label {
                Some(label) => text(format!("continue '{}", label.name.as_str())),
                None => text("continue"),
            },
            ExprKind::Underscore => text("_"),
            ExprKind::Unsafe(block) => concat([text("unsafe "), self.block(block)]),
            ExprKind::Range(start, end, inclusive) => {
                let mut parts = Vec::new();
                if let Some(start) = start {
                    parts.push(self.left(start, PREC_ASSIGN));
                }
                parts.push(text(if *inclusive { "..=" } else { ".." }));
                if let Some(end) = end {
                    parts.push(self.expr(end, PREC_ASSIGN));
                }
                concat(parts)
            }
        }
    }

    /// A binary operation outside an arithmetic chain.
    fn binary(&mut self, expr: &Expr, op: BinOp, left: &Expr, right: &Expr) -> Doc {
        let prec = precedence(expr);
        // Comparisons do not associate, so both sides need a tighter operand.
        let left_min = if prec == PREC_COMPARE { prec + 1 } else { prec };
        // `a as T < b` would read `<` as the start of generic arguments, and
        // `a as T << b` its `<<`.
        let force = (matches!(op, BinOp::Lt | BinOp::Shl | BinOp::Shr) && ends_in_cast(left))
            || ends_in_jump(left);
        let left_doc = self.operand(left, left_min, op, force);
        let right_doc = self.operand(right, prec + 1, op, false);
        let symbol = bin_op_text(op);
        if prec == PREC_COMPARE {
            concat([left_doc, text(format!(" {symbol} ")), right_doc])
        } else {
            group(concat([
                left_doc,
                text(format!(" {symbol}")),
                nest(INDENT, concat([line(), right_doc])),
            ]))
        }
    }

    fn method_call(
        &mut self,
        receiver: &Expr,
        name: &Ident,
        generics: Option<&[Type]>,
        args: &[Expr],
        end: u32,
    ) -> Doc {
        let mut parts = vec![
            self.left(receiver, PREC_POSTFIX),
            text("."),
            name_doc(name.name),
        ];
        if let Some(generics) = generics {
            parts.push(text("::"));
            parts.push(self.type_args(generics));
        }
        parts.push(self.call_args(args, end));
        concat(parts)
    }

    /// The expression of a control-flow head, where a struct literal needs
    /// parentheses: `Path {` would open the block.
    fn head(&mut self, expr: &Expr) -> Doc {
        let doc = self.expr(expr, 0);
        if exposes_struct_lit(expr) || ends_in_jump(expr) {
            concat([text("("), doc, text(")")])
        } else {
            doc
        }
    }

    fn if_expr(&mut self, condition: &Expr, then: &Block, otherwise: Option<&Expr>) -> Doc {
        let head = concat([text("if "), self.head(condition), text(" ")]);
        self.if_tail(head, then, otherwise)
    }

    /// `head { A }`, then ` else …`.
    fn if_tail(&mut self, head: Doc, then: &Block, otherwise: Option<&Expr>) -> Doc {
        let mut parts = vec![head, self.block(then)];
        if let Some(otherwise) = otherwise {
            parts.push(text(" else "));
            match &otherwise.kind {
                ExprKind::Block(block) => parts.push(self.block(block)),
                _ => parts.push(self.expr(otherwise, 0)),
            }
        }
        concat(parts)
    }

    /// `let P = e `, then `&& guard `: the head of `if let` and `while let`.
    fn let_head(&mut self, scrutinee: &Expr, arm: &Arm) -> Doc {
        let mut parts = vec![text("let "), self.pattern(&arm.pat), text(" = ")];
        parts.push(self.and_operand(scrutinee));
        if let Some(guard) = &arm.guard {
            parts.push(text(" && "));
            if matches!(guard.kind, ExprKind::Binary(BinOp::Or, ..)) {
                parts.extend([text("("), self.expr(guard, 0), text(")")]);
            } else {
                parts.push(self.head(guard));
            }
        }
        parts.push(text(" "));
        concat(parts)
    }

    /// An operand of a head's `&&`: the scrutinee ends at a `&&`.
    fn and_operand(&mut self, expr: &Expr) -> Doc {
        let value = self.expr(expr, PREC_BIT);
        if (exposes_struct_lit(expr) || ends_in_jump(expr)) && precedence(expr) >= PREC_BIT {
            concat([text("("), value, text(")")])
        } else {
            value
        }
    }

    /// A let-chain head, `let P = e && c && let Q = f `.
    fn cond_parts(&mut self, conds: &[CondPart]) -> Doc {
        let mut parts = Vec::new();
        for (at, cond) in conds.iter().enumerate() {
            if at > 0 {
                parts.push(text(" && "));
            }
            match cond {
                CondPart::Expr(value) => parts.push(self.and_operand(value)),
                CondPart::Let(pat, value) => {
                    parts.extend([text("let "), self.pattern(pat), text(" = ")]);
                    parts.push(self.and_operand(value));
                }
            }
        }
        parts.push(text(" "));
        concat(parts)
    }

    /// `if let P = e { A } else { B }`, which the parser built as a `match`.
    fn if_let(&mut self, scrutinee: &Expr, arms: &[Arm]) -> Doc {
        let mut parts = vec![
            text("if "),
            self.let_head(scrutinee, &arms[0]),
            self.block(&arms[0].body),
        ];
        let otherwise = &arms[1].body;
        let source = self.sm.text(self.file);
        let braced = source
            .get(otherwise.span.lo as usize..)
            .is_some_and(|rest| rest.starts_with('{'));
        match &otherwise.tail {
            // No `else` was written: the block is the parser's.
            None if otherwise.stmts.is_empty() && otherwise.span == arms[0].body.span => {}
            // `else if`: the parser's block around the chained `if`.
            Some(chained) if otherwise.stmts.is_empty() && !braced => {
                parts.push(text(" else "));
                parts.push(self.expr(chained, 0));
            }
            _ => {
                parts.push(text(" else "));
                parts.push(self.block(otherwise));
            }
        }
        concat(parts)
    }

    fn closure(
        &mut self,
        is_move: bool,
        params: &[Param],
        ret: Option<&Type>,
        body: &Block,
    ) -> Doc {
        let mut parts = Vec::new();
        if is_move {
            parts.push(text("move "));
        }
        parts.push(text("fn"));
        let items: Vec<Doc> = params.iter().map(|param| self.param(param)).collect();
        parts.push(list("(", ")", items));
        if let Some(ret) = ret {
            parts.push(text(" -> "));
            parts.push(self.ty(ret));
        }
        parts.push(text(" "));
        self.strip_returns(body);
        parts.push(self.closure_body(body));
        concat(parts)
    }

    /// A closure's body: one expression with no comment stays on the
    /// closure's line when it fits (SPEC §14).
    fn closure_body(&mut self, body: &Block) -> Doc {
        let commented = !self.quiet
            && self
                .comments
                .get(self.next)
                .is_some_and(|comment| comment.span.lo < body.span.hi);
        match &body.tail {
            Some(tail) if body.stmts.is_empty() && !commented => {
                braced_soft(vec![self.line_expr(tail)])
            }
            _ => self.block(body),
        }
    }

    fn break_expr(&mut self, label: Option<&Label>, value: Option<&Expr>) -> Doc {
        let mut parts = vec![text("break")];
        if let Some(label) = label {
            parts.push(text(format!(" '{}", label.name.as_str())));
        }
        if let Some(value) = value {
            parts.push(text(" "));
            parts.push(self.expr(value, 0));
        }
        concat(parts)
    }

    /// A left-associative `+ -` or `* / %` chain, flat so that a long one
    /// breaks after every operator instead of nesting.
    fn arith_chain(&mut self, expr: &Expr, op: BinOp) -> Doc {
        let prec = precedence(expr);
        let mut rights = Vec::new();
        let mut first = expr;
        while let ExprKind::Binary(op, left, right) = &first.kind {
            if precedence(first) != prec {
                break;
            }
            rights.push((*op, &**right));
            first = left;
        }
        rights.reverse();
        let mut parts = vec![self.operand(first, prec, op, ends_in_jump(first))];
        let last = rights.len() - 1;
        for (at, (op, right)) in rights.into_iter().enumerate() {
            let doc = self.operand(right, prec + 1, op, at < last && ends_in_jump(right));
            parts.push(text(format!(" {}", bin_op_text(op))));
            parts.push(nest(INDENT, concat([line(), doc])));
        }
        group(concat(parts))
    }

    /// A `json!` value in JSON syntax, from what the parser built of it.
    fn json_value(&mut self, expr: &Expr) -> Doc {
        match &expr.kind {
            ExprKind::Path(..) => text("null"),
            // An object, an array or `null` there would be JSON's own.
            ExprKind::MethodCall(inner, _, _, _) => {
                let doc = self.expr(inner, 0);
                let null = matches!(&inner.kind, ExprKind::Path(path, _)
                    if matches!(path.segments.as_slice(), [one] if one.name.as_str() == "null"));
                if null || doc.first_text().starts_with(['{', '[']) {
                    concat([text("("), doc, text(")")])
                } else {
                    doc
                }
            }
            ExprKind::Call(callee, args) => {
                let object = matches!(&callee.kind, ExprKind::Path(path, _)
                    if path.segments.last().is_some_and(|last| last.name.as_str() == "Object"));
                let (open, close) = if object { ("{", "}") } else { ("[", "]") };
                let Some(built) = args.first() else {
                    return text(format!("{open}{close}"));
                };
                let items = match &built.kind {
                    ExprKind::Call(_, inner) => match inner.first().map(|array| &array.kind) {
                        Some(ExprKind::Array(items)) => items.as_slice(),
                        _ => &[],
                    },
                    _ => &[],
                };
                let close_at = built.span.hi.saturating_sub(1);
                let mut entries = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    let lead = self.take_before(item.span.lo);
                    let doc = match &item.kind {
                        ExprKind::Tuple(pair) if object && pair.len() == 2 => concat([
                            self.expr(&pair[0], 0),
                            text(": "),
                            self.json_value(&pair[1]),
                        ]),
                        _ => self.json_value(item),
                    };
                    let next = items.get(i + 1).map_or(close_at, |next| next.span.lo);
                    let trail = self.trailing_doc(item.span, next);
                    entries.push(Entry { lead, doc, trail });
                }
                let dangling = self.take_before(close_at);
                list_entries(open, close, entries, dangling)
            }
            _ => self.expr(expr, 0),
        }
    }

    /// `vec![..]` for its long spelling (`Vec::from([a, b])`), unless a
    /// comment sits outside the items.
    fn vec_literal(&mut self, callee: &Expr, args: &[Expr], span: Span) -> Option<Doc> {
        match shiba_ast::vec_spelling(callee, args)? {
            shiba_ast::VecSpelling::List(array, items) => {
                if self.has_comment_in(span.lo, array.span.lo)
                    || self.has_comment_in(array.span.hi, span.hi)
                {
                    return None;
                }
                Some(concat([
                    text("vec!"),
                    self.expr_list("[", "]", items, array.span.hi),
                ]))
            }
            shiba_ast::VecSpelling::Elem(value, count) => {
                if self.has_comment_in(span.lo, span.hi) {
                    return None;
                }
                Some(concat([
                    text("vec!["),
                    self.expr(value, 0),
                    text("; "),
                    self.expr(count, 0),
                    text("]"),
                ]))
            }
        }
    }

    /// `assert(cond)` as written: the parser gives the call the message
    /// `assertion failed: <cond>` with a zero-width span, which is no argument
    /// the user wrote.
    fn assert_plain(&mut self, callee: &Expr, args: &[Expr], end: u32) -> Option<Doc> {
        let [condition, message] = args else {
            return None;
        };
        if !matches!(message.kind, ExprKind::Lit(Lit::Str(_)))
            || message.span.lo != message.span.hi
            || message.span.lo != condition.span.hi
        {
            return None;
        }
        let ExprKind::Path(path, None) = &callee.kind else {
            return None;
        };
        let [one] = path.segments.as_slice() else {
            return None;
        };
        (one.name.as_str() == "assert").then(|| {
            concat([
                self.left(callee, PREC_POSTFIX),
                self.call_args(&args[..1], end),
            ])
        })
    }

    /// A `std::fmt` call with each plain-identifier argument in its hole
    /// (`println("{} {}", a, b.c)` is `println("{a} {}", b.c)`), unless a
    /// comment sits in the call.
    fn format_inline(&mut self, callee: &Expr, args: &[Expr], span: Span) -> Option<Doc> {
        if !shiba_ast::is_format_callee(callee) {
            return None;
        }
        let entries = self.inline_entries(args, span)?;
        Some(concat([
            self.left(callee, PREC_POSTFIX),
            list_entries("(", ")", entries, Vec::new()),
        ]))
    }

    /// `assert_eq(a, b, message)` as written, not the `match` it parses to.
    fn assert_call(&mut self, scrutinee: &Expr, arm: &Arm, sugar: Sugar) -> Option<Doc> {
        let Sugar::Assert { eq, expr } = sugar else {
            return None;
        };
        let ExprKind::Tuple(sides) = &scrutinee.kind else {
            return None;
        };
        let [ExprKind::Ref(_, left), ExprKind::Ref(_, right)] =
            [&sides.first()?.kind, &sides.get(1)?.kind]
        else {
            return None;
        };
        let ExprKind::Call(_, call) = &arm.body.tail.as_deref()?.kind else {
            return None;
        };
        let ExprKind::Ref(_, report) = &call.get(1)?.kind else {
            return None;
        };
        let ExprKind::Call(_, report) = &report.kind else {
            return None;
        };
        let user = report.get(1)?;
        let mut entries = Vec::new();
        for side in [left, right] {
            entries.push(Entry {
                lead: Vec::new(),
                doc: self.expr(side, 0),
                trail: None,
            });
        }
        if expr {
            entries.push(Entry {
                lead: Vec::new(),
                doc: self.expr(user, 0),
                trail: None,
            });
        } else {
            let ExprKind::Call(_, rest) = &user.kind else {
                return None;
            };
            match self.inline_entries(rest, user.span) {
                Some(more) => entries.extend(more),
                None => {
                    for arg in rest {
                        entries.push(Entry {
                            lead: Vec::new(),
                            doc: self.expr(arg, 0),
                            trail: None,
                        });
                    }
                }
            }
        }
        let name = if eq { "assert_eq" } else { "assert_ne" };
        Some(concat([
            text(name),
            list_entries("(", ")", entries, Vec::new()),
        ]))
    }

    /// The template and the arguments of a `std::fmt` call, each plain
    /// identifier argument in its hole.
    fn inline_entries(&mut self, args: &[Expr], span: Span) -> Option<Vec<Entry>> {
        let (template, rest) = args.split_first()?;
        let ExprKind::Lit(Lit::Str(value) | Lit::RawStr(value)) = &template.kind else {
            return None;
        };
        let raw = matches!(template.kind, ExprKind::Lit(Lit::RawStr(_)));
        let names: Vec<Option<&str>> = rest.iter().map(shiba_ast::format_hole_name).collect();
        if names.iter().all(Option::is_none) || self.has_comment_in(span.lo, span.hi) {
            return None;
        }
        let filled = shiba_ast::fill_format_holes(value, false, &names)?;
        // The written text keeps its escapes; a name the parser took from a
        // hole (spanned as the template) is already in it.
        let written = self.sm.snippet(template.span);
        let source_names: Vec<Option<&str>> = rest
            .iter()
            .zip(&names)
            .filter(|(arg, _)| arg.span != template.span)
            .map(|(_, name)| *name)
            .collect();
        let template_text = shiba_ast::fill_format_holes(written, !raw, &source_names)
            .filter(|text| {
                // `\u{7b}` is a brace the parser's hole scan skips.
                !continues_line(text)
                    && !escapes_a_brace(written)
                    && shiba_lexer::literal::decode_string(text).as_ref() == Some(&filled)
            })
            .unwrap_or_else(|| {
                if raw {
                    raw_str(&filled)
                } else {
                    quote_str(&filled)
                }
            });
        let mut entries = vec![Entry {
            lead: Vec::new(),
            doc: text(template_text),
            trail: None,
        }];
        for (arg, name) in rest.iter().zip(&names) {
            if name.is_none() {
                entries.push(Entry {
                    lead: Vec::new(),
                    doc: self.expr(arg, 0),
                    trail: None,
                });
            }
        }
        Some(entries)
    }

    /// Comma-separated expressions; `end` is the span end of the whole node,
    /// whose last byte is the closing delimiter.
    /// Call arguments; a lone array hugs the parentheses, `f([` … `])`, as
    /// in rustfmt.
    fn call_args(&mut self, args: &[Expr], end: u32) -> Doc {
        if let [arg] = args {
            if matches!(arg.kind, ExprKind::Array(_))
                && !self.has_comment_in(0, arg.span.lo)
                && !self.has_comment_in(arg.span.hi, end)
            {
                return concat([text("("), self.expr(arg, 0), text(")")]);
            }
        }
        self.expr_list("(", ")", args, end)
    }

    fn expr_list(&mut self, open: &str, close: &str, items: &[Expr], end: u32) -> Doc {
        let close_at = end.saturating_sub(1);
        let mut entries = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let lead = self.take_before(item.span.lo);
            let doc = self.expr(item, 0);
            let next = items.get(i + 1).map_or(close_at, |next| next.span.lo);
            let trail = self.trailing_doc(item.span, next);
            entries.push(Entry { lead, doc, trail });
        }
        let dangling = self.take_before(close_at);
        list_entries(open, close, entries, dangling)
    }

    /// An array of short literals packs as many per line as fit, as
    /// rustfmt's `short_array_element_width_threshold` does; anything else is
    /// one element per line.
    fn array(&mut self, items: &[Expr], span: Span) -> Doc {
        let short = !items.is_empty()
            && items.iter().all(|item| {
                matches!(item.kind, ExprKind::Lit(_))
                    && item.span.hi.saturating_sub(item.span.lo) <= SHORT_ELEMENT
            });
        if !short || self.has_comment_in(span.lo, span.hi) {
            return self.expr_list("[", "]", items, span.hi);
        }
        let mut texts = Vec::with_capacity(items.len());
        for item in items {
            let doc = self.expr(item, 0);
            let Some(text) = flat_text(&doc) else {
                return self.expr_list("[", "]", items, span.hi);
            };
            texts.push(text);
        }
        group(concat([
            text("["),
            nest(INDENT, concat([softline(), fill(texts)])),
            if_break(text(","), nil()),
            softline(),
            text("]"),
        ]))
    }

    /// A path expression, with its turbofish.
    fn path_expr(&mut self, path: &Path, args: Option<&[Type]>) -> Doc {
        let (qualifier, args) = match args {
            Some([first, rest @ ..]) => match &first.kind {
                TypeKind::Qualifier(types) => (Some(types), rest),
                _ => (None, args.unwrap_or(&[])),
            },
            _ => (None, &[][..]),
        };
        let mut parts = Vec::new();
        // `<T as Trait>::f`: the path is the trait's and `f`.
        if let (Some(first), Some(last)) = (args.first(), path.segments.last()) {
            if let TypeKind::QSelf(inner, tr) = &first.kind {
                parts.push(self.qself(inner, tr));
                parts.push(text("::"));
                parts.push(name_doc(last.name));
                if args.len() > 1 {
                    parts.push(text("::"));
                    parts.push(self.type_args(&args[1..]));
                }
                return concat(parts);
            }
        }
        match (qualifier, path.segments.split_last()) {
            // `Buf::<16>::new`: the arguments sit before the last name.
            (Some(types), Some((last, head))) => {
                for segment in head {
                    parts.push(name_doc(segment.name));
                    parts.push(text("::"));
                }
                parts.push(self.type_args(types));
                parts.push(text("::"));
                parts.push(name_doc(last.name));
            }
            _ => parts.push(self.path(path)),
        }
        if !args.is_empty() {
            parts.push(text("::"));
            parts.push(self.type_args(args));
        }
        concat(parts)
    }

    /// A struct literal's base; `Underscore` is a bare `..`.
    fn base(&mut self, base: &Expr) -> Doc {
        match base.kind {
            ExprKind::Underscore => nil(),
            _ => self.expr(base, 0),
        }
    }

    fn struct_lit(
        &mut self,
        path: &Doc,
        fields: &[(Ident, Expr)],
        base: &Option<P<Expr>>,
        span: Span,
    ) -> Doc {
        let head = concat([path.clone(), text(" {")]);
        let total = fields.len() + usize::from(base.is_some());
        let commented = self.has_comment_in(span.lo, span.hi);
        if total == 0 && !commented {
            return concat([path.clone(), text(" {}")]);
        }
        if total == 1 && !commented {
            let entry = match (fields.first(), base) {
                (Some((name, value)), _) => {
                    if punned(name, value) {
                        name_doc(name.name)
                    } else {
                        concat([name_doc(name.name), text(": "), self.expr(value, 0)])
                    }
                }
                (None, Some(base)) => concat([text(".."), self.base(base)]),
                (None, None) => nil(),
            };
            return concat([head, text(" "), entry, text(" }")]);
        }
        // One written on one line stays there while it fits.
        let one_line = self
            .sm
            .text(self.file)
            .get(span.lo as usize..span.hi as usize)
            .is_some_and(|written| !written.contains('\n'));
        if one_line && !commented {
            let mut inner = Vec::new();
            for (at, (name, value)) in fields.iter().enumerate() {
                if at > 0 {
                    inner.push(text(","));
                    inner.push(line());
                }
                if punned(name, value) {
                    inner.push(name_doc(name.name));
                } else {
                    inner.extend([name_doc(name.name), text(": "), self.expr(value, 0)]);
                }
            }
            if let Some(base) = base {
                inner.extend([text(","), line(), text(".."), self.base(base)]);
            } else {
                inner.push(if_break(text(","), nil()));
            }
            return group(concat([
                head,
                nest(INDENT, concat([line(), concat(inner)])),
                line(),
                text("}"),
            ]));
        }
        let mut entries = Vec::new();
        for (name, value) in fields {
            let mut parts = vec![self.leading(name.span.lo), name_doc(name.name)];
            if !punned(name, value) {
                parts.extend([text(": "), self.expr(value, 0)]);
            }
            parts.push(text(","));
            self.with_trailing(&mut parts, value.span);
            entries.push(concat(parts));
        }
        if let Some(base) = base {
            let mut parts = vec![text(".."), self.base(base)];
            self.with_trailing(&mut parts, base.span);
            entries.push(concat(parts));
        }
        entries.extend(self.take_before(span.hi.saturating_sub(1)));
        concat([
            head,
            nest(INDENT, concat([hardline(), join(hardline(), entries)])),
            hardline(),
            text("}"),
        ])
    }

    fn arm(&mut self, arm: &Arm, next: Option<&Arm>) -> Doc {
        let mut parts = vec![self.leading(arm.pat.span.lo)];
        for (i, attr) in arm.attrs.iter().enumerate() {
            if i > 0 {
                parts.push(self.leading(attr.span.lo));
            }
            parts.push(self.attr(attr));
            parts.push(hardline());
        }
        parts.push(self.pattern(&arm.pat));
        if let Some(guard) = &arm.guard {
            parts.push(text(" if "));
            parts.push(self.expr(guard, 0));
        }
        parts.push(text(" => "));
        // An arm body written as an expression stays unbraced: the block it
        // lowers to holds nothing but that expression, and braces would be a
        // spelling the author did not write.
        match self.unbraced_arm(arm) {
            Some(tail) => {
                parts.push(self.expr(tail, 0));
                // Bare, a `&&` pattern would continue this line.
                if next.is_some_and(|next| next.attrs.is_empty() && joins(&self.pattern(&next.pat)))
                {
                    parts.push(text(","));
                }
            }
            None => parts.push(self.block(&arm.body)),
        }
        self.with_trailing(&mut parts, arm.span);
        concat(parts)
    }

    /// The expression of an arm written `P => expr`, when the source there is
    /// not a `{`.
    fn unbraced_arm<'b>(&self, arm: &'b Arm) -> Option<&'b P<Expr>> {
        if !arm.body.stmts.is_empty() {
            return None;
        }
        let tail = arm.body.tail.as_ref()?;
        let rest = self.sm.text(self.file).get(arm.body.span.lo as usize..)?;
        (!rest.starts_with('{')).then_some(tail)
    }
}

/// The scrutinee and arms of a `match` written `let P = e else { D }`.
fn let_else(value: &Expr) -> Option<(&Expr, &[Arm])> {
    match &value.kind {
        ExprKind::Match(scrutinee, arms) if arms.len() == 2 && arms[0].sugar == Sugar::LetElse => {
            Some((scrutinee, arms))
        }
        _ => None,
    }
}

/// The scrutinee and arms of a `loop` written `while let P = e { A }`.
fn while_let(block: &Block) -> Option<(&Expr, &[Arm])> {
    let ([stmt], None) = (block.stmts.as_slice(), &block.tail) else {
        return None;
    };
    match &stmt.kind {
        StmtKind::Expr(Expr {
            kind: ExprKind::Match(scrutinee, arms),
            ..
        }) if arms.len() == 2 && arms[0].sugar == Sugar::WhileLet => Some((scrutinee, arms)),
        _ => None,
    }
}

const PREC_RANGE: u8 = 1;
const PREC_ASSIGN: u8 = 2;
/// `& | ^ << >>` (SPEC §5.2).
const PREC_BIT: u8 = 4;
const PREC_COMPARE: u8 = 5;
const PREC_CAST: u8 = 8;
const PREC_UNARY: u8 = 9;
const PREC_POSTFIX: u8 = 10;

/// Binding power of an expression, tighter binds with a larger number.
fn precedence(expr: &Expr) -> u8 {
    match &expr.kind {
        ExprKind::Range(..) => PREC_RANGE,
        ExprKind::Assign(..) => PREC_ASSIGN,
        ExprKind::Binary(op, ..) => match op {
            BinOp::And | BinOp::Or => 3,
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => PREC_BIT,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => PREC_COMPARE,
            BinOp::Add | BinOp::Sub => 6,
            BinOp::Mul | BinOp::Div | BinOp::Rem => 7,
        },
        ExprKind::Unary(..) | ExprKind::Ref(..) | ExprKind::Deref(..) => PREC_UNARY,
        ExprKind::Call(..)
        | ExprKind::MethodCall(..)
        | ExprKind::Field(..)
        | ExprKind::TupleField(..)
        | ExprKind::Index(..)
        | ExprKind::Try(..) => PREC_POSTFIX,
        ExprKind::Cast(..) => PREC_CAST,
        _ => 10,
    }
}

/// True when `expr` is a logical operator other than `op`, which must be
/// parenthesised because `&&` and `||` may not be mixed (E0310).
fn mixes_logical(op: BinOp, expr: &Expr) -> bool {
    let ExprKind::Binary(inner, ..) = &expr.kind else {
        return false;
    };
    match (op, inner) {
        (BinOp::And, BinOp::Or) | (BinOp::Or, BinOp::And) => true,
        // A bitwise chain under a comparison or a logical operator needs its
        // parentheses: the levels may not be mixed (E0310).
        (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, inner) => {
            is_bit_op(*inner)
        }
        (BinOp::And | BinOp::Or, inner) => is_bit_op(*inner),
        // One bitwise chain may not mix two of its five operators.
        (op, inner) if is_bit_op(op) && is_bit_op(*inner) => op != *inner,
        // Nor hold a comparison.
        (op, inner) => is_bit_op(op) && is_comparison(*inner),
    }
}

/// Whether `op` is one of `== != < <= > >=`.
fn is_comparison(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    )
}

/// Whether `op` is one of `& | ^ << >>`.
fn is_bit_op(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
    )
}

/// True when the printed `expr` ends in an `as` cast, which a following `<`
/// would turn into generic arguments.
fn ends_in_cast(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Cast(_, ty) => type_ends_open(ty),
        ExprKind::Unary(_, inner) | ExprKind::Ref(_, inner) | ExprKind::Deref(inner) => {
            precedence(inner) >= PREC_UNARY && ends_in_cast(inner)
        }
        ExprKind::Binary(_, _, right) => ends_in_cast(right),
        _ => false,
    }
}

/// True when the printed `expr` ends in a `return` or `break`.
fn ends_in_jump(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Return(_) | ExprKind::Break(..) => true,
        ExprKind::Unary(_, inner) | ExprKind::Ref(_, inner) | ExprKind::Deref(inner) => {
            precedence(inner) >= PREC_UNARY && ends_in_jump(inner)
        }
        ExprKind::Binary(_, _, right)
        | ExprKind::Assign(_, _, right)
        | ExprKind::Range(_, Some(right), _) => ends_in_jump(right),
        _ => false,
    }
}

/// True when the printed type ends in a name that a `<` would give arguments.
fn type_ends_open(ty: &Type) -> bool {
    match &ty.kind {
        TypeKind::Path(_, args) => args.is_empty(),
        TypeKind::Ref(_, _, inner) | TypeKind::Ptr(_, inner) => type_ends_open(inner),
        TypeKind::FnPtr(_, Some(ret)) => type_ends_open(ret),
        TypeKind::Dyn(traits, None) | TypeKind::Impl(traits) => {
            traits.last().is_some_and(|tr| tr.args.is_empty())
        }
        _ => false,
    }
}

fn param_span(param: &Param) -> Span {
    match param {
        Param::Receiver(this) => this.span,
        Param::Named(named) => named.span,
    }
}

/// Where the item's keyword and name start, after any attributes.
fn kind_lo(kind: &ItemKind) -> u32 {
    match kind {
        ItemKind::Fn(decl) => decl.span.lo,
        ItemKind::Struct(decl) => decl.span.lo,
        ItemKind::Enum(decl) => decl.span.lo,
        ItemKind::Trait(decl) => decl.span.lo,
        ItemKind::Impl(decl) => decl.span.lo,
        ItemKind::Const(decl) => decl.span.lo,
        ItemKind::Static(decl) => decl.span.lo,
        ItemKind::TypeAlias(decl) => decl.span.lo,
        ItemKind::Use(decl) => decl.span.lo,
        ItemKind::Import(decl) => decl.span.lo,
        ItemKind::Extern(block) => block.span.lo,
        ItemKind::Mod(decl) => decl.span.lo,
    }
}

fn use_group(item: &Item) -> u8 {
    let ItemKind::Use(decl) = &item.kind else {
        return 1;
    };
    match decl
        .path
        .segments
        .first()
        .map(|segment| segment.name.as_str())
    {
        Some("std") => 0,
        Some("pkg") => 2,
        _ => 1,
    }
}

/// `doc` on one line, however long.
fn flat(doc: &Doc) -> String {
    doc::render(doc, 1_000_000)
}

/// A comma-separated list that stays on one line when it fits.
fn list(open: &str, close: &str, items: Vec<Doc>) -> Doc {
    if items.is_empty() {
        return text(format!("{open}{close}"));
    }
    // A lone type argument stays with its brackets.
    if open == "<" && items.len() == 1 {
        return concat([text(open), concat(items), text(close)]);
    }
    let last = items.len() - 1;
    let mut inner = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        inner.push(item);
        if i == last {
            inner.push(if_break(text(","), nil()));
        } else {
            inner.push(text(","));
            inner.push(line());
        }
    }
    group(concat([
        text(open),
        nest(INDENT, concat([softline(), concat(inner)])),
        softline(),
        text(close),
    ]))
}

/// Like [`list`], with comments before, after and at the end of the items.
fn list_entries(open: &str, close: &str, entries: Vec<Entry>, dangling: Vec<Doc>) -> Doc {
    if entries.is_empty() && dangling.is_empty() {
        return text(format!("{open}{close}"));
    }
    let count = entries.len();
    let mut inner = Vec::new();
    for (i, entry) in entries.into_iter().enumerate() {
        for comment in entry.lead {
            inner.push(comment);
            inner.push(hardline());
        }
        inner.push(entry.doc);
        if i + 1 == count {
            inner.push(if_break(text(","), nil()));
        } else {
            inner.push(text(","));
        }
        if let Some(trail) = entry.trail {
            inner.push(trail);
        }
        if i + 1 < count {
            inner.push(line());
        }
    }
    if !dangling.is_empty() {
        if count > 0 {
            inner.push(line());
        }
        inner.push(join(hardline(), dangling));
        inner.push(break_parent());
    }
    group(concat([
        text(open),
        nest(INDENT, concat([softline(), concat(inner)])),
        softline(),
        text(close),
    ]))
}

/// A tuple: one element needs a trailing comma to stay a tuple.
fn tuple(items: Vec<Doc>) -> Doc {
    if items.len() == 1 {
        return concat([text("("), join(nil(), items), text(",)")]);
    }
    list("(", ")", items)
}

/// A brace-delimited block of entries, one per line.
/// Blocks one per line, with a blank line before those that ask for one.
fn separated(blocks: Vec<(bool, Doc)>) -> Doc {
    let mut parts = Vec::new();
    for (i, (blank, doc)) in blocks.into_iter().enumerate() {
        if i > 0 {
            parts.push(hardline());
            if blank {
                parts.push(hardline());
            }
        }
        parts.push(doc);
    }
    concat(parts)
}

/// Whether `expr` prints a struct literal outside any bracket.
fn exposes_struct_lit(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::StructLit(..) => true,
        ExprKind::Binary(_, left, right) | ExprKind::Assign(_, left, right) => {
            exposes_struct_lit(left) || exposes_struct_lit(right)
        }
        ExprKind::Unary(_, inner)
        | ExprKind::Ref(_, inner)
        | ExprKind::Deref(inner)
        | ExprKind::Try(inner)
        | ExprKind::Cast(inner, _)
        | ExprKind::Field(inner, _)
        | ExprKind::TupleField(inner, _)
        | ExprKind::Index(inner, _)
        | ExprKind::Call(inner, _)
        | ExprKind::MethodCall(inner, ..) => exposes_struct_lit(inner),
        ExprKind::Range(start, end, _) => {
            start.as_deref().is_some_and(exposes_struct_lit)
                || end.as_deref().is_some_and(exposes_struct_lit)
        }
        _ => false,
    }
}

fn braced(entries: Vec<Doc>) -> Doc {
    if entries.is_empty() {
        return text("{}");
    }
    concat([
        text("{"),
        nest(INDENT, concat([hardline(), join(hardline(), entries)])),
        hardline(),
        text("}"),
    ])
}

/// Like [`braced`], but a single entry stays on the same line when it fits.
fn braced_soft(mut entries: Vec<Doc>) -> Doc {
    if entries.len() != 1 {
        return braced(entries);
    }
    let entry = entries.pop().expect("one entry");
    group(concat([
        text("{"),
        nest(INDENT, concat([line(), entry])),
        line(),
        text("}"),
    ]))
}

fn bin_op_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

fn assign_op_text(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Assign => "=",
        AssignOp::AddAssign => "+=",
        AssignOp::SubAssign => "-=",
        AssignOp::MulAssign => "*=",
        AssignOp::DivAssign => "/=",
        AssignOp::RemAssign => "%=",
        AssignOp::BitAndAssign => "&=",
        AssignOp::BitOrAssign => "|=",
        AssignOp::BitXorAssign => "^=",
        AssignOp::ShlAssign => "<<=",
        AssignOp::ShrAssign => ">>=",
    }
}

impl Fmt<'_> {
    /// A literal as written in the source (radix, `_`, exponent, escapes),
    /// falling back to a canonical form when the source cannot be matched.
    /// `first` picks the first literal token in `span`, else the last.
    fn lit(&self, lit: &Lit, span: Span, first: bool) -> Doc {
        let src = self.sm.snippet(span);
        let mut sink = shiba_diag::ErrorSink::new();
        let tokens = shiba_lexer::tokenize(span.file, src, &mut sink);
        let mut literals = tokens.iter().filter(|token| token.kind.is_literal());
        let token = if first {
            literals.next()
        } else {
            literals.next_back()
        };
        if let Some(token) = token {
            let written = shiba_lexer::token_text(src, token);
            if lit_matches(lit, written) {
                let neg = matches!(lit, Lit::NegInt { .. })
                    || matches!(lit, Lit::Float { value, .. } if value.is_sign_negative());
                return text(if neg {
                    format!("-{written}")
                } else {
                    written.to_string()
                });
            }
        }
        canonical_lit(lit)
    }
}

/// Printed on its own line, `doc` would join the line above: it starts `&&`.
fn joins(doc: &Doc) -> bool {
    doc.first_text().starts_with('&') && doc::render(doc, WIDTH).starts_with("&&")
}

/// Whether the line `expr` is `[e]`, which would index the line above.
fn is_index(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::Array(items) if items.len() == 1)
}

/// Whether `expr` starts with `& &`.
fn leads_ref_ref(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Ref(mutability, inner) => {
            !mutability.is_mut() && matches!(inner.kind, ExprKind::Ref(..))
        }
        ExprKind::Binary(_, left, _) | ExprKind::Cast(left, _) => leads_ref_ref(left),
        ExprKind::Range(Some(left), _, _) => leads_ref_ref(left),
        _ => false,
    }
}

/// True when the literal text `written` denotes exactly `lit`.
fn lit_matches(lit: &Lit, written: &str) -> bool {
    use shiba_lexer::literal;
    match lit {
        Lit::Int { value, suffix } | Lit::NegInt { value, suffix } => literal::parse_int(written)
            .is_some_and(|(v, s)| {
                v == *value
                    && s.map(shiba_lexer::IntSuffix::as_str) == suffix.as_ref().map(|s| s.as_str())
            }),
        Lit::Float { value, suffix } => literal::parse_float(written).is_some_and(|(v, s)| {
            v.to_bits() == value.abs().to_bits()
                && s.map(shiba_lexer::FloatSuffix::as_str) == suffix.as_ref().map(|s| s.as_str())
        }),
        Lit::Str(value) => {
            !continues_line(written) && literal::decode_string(written).as_ref() == Some(value)
        }
        Lit::RawStr(value) => literal::decode_string(written).as_ref() == Some(value),
        Lit::ByteStr(value) => {
            written.starts_with('b')
                && !continues_line(written)
                && literal::decode_bytes(written).is_some_and(|bytes| bytes == **value)
        }
        Lit::Char(value) => literal::decode_char(written) == Some(*value),
        Lit::Bool(value) => written == value.to_string(),
    }
}

/// True when a literal's written text continues onto the next line with a
/// `\`, which the canonical form joins.
fn continues_line(written: &str) -> bool {
    let bytes = written.as_bytes();
    bytes
        .windows(2)
        .any(|pair| pair == b"\\\n" || pair == b"\\\r")
}

fn canonical_lit(lit: &Lit) -> Doc {
    text(match lit {
        Lit::Int { value, suffix } => match suffix {
            Some(suffix) => format!("{value}{}", suffix.as_str()),
            None => value.to_string(),
        },
        Lit::NegInt { value, suffix } => match suffix {
            Some(suffix) => format!("-{value}{}", suffix.as_str()),
            None => format!("-{value}"),
        },
        Lit::Float { value, suffix } => {
            let mut text = float_text(*value);
            if let Some(suffix) = suffix {
                text.push_str(suffix.as_str());
            }
            text
        }
        Lit::Str(value) => quote_str(value),
        Lit::RawStr(value) => raw_str(value),
        Lit::ByteStr(value) => byte_str(value),
        Lit::Char(value) => quote_char(*value),
        Lit::Bool(value) => value.to_string(),
    })
}

/// A float literal that still lexes as a float.
fn float_text(value: f64) -> String {
    let text = if value != 0.0 && !(1e-5..1e16).contains(&value.abs()) {
        format!("{value:e}")
    } else {
        format!("{value}")
    };
    if text.contains('.') || text.contains('e') || text.contains('E') {
        text
    } else {
        format!("{text}.0")
    }
}

fn quote_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    escape_into(&mut out, value, '"');
    out.push('"');
    out
}

fn quote_char(value: char) -> String {
    let mut out = String::new();
    out.push('\'');
    let mut buffer = String::new();
    buffer.push(value);
    escape_into(&mut out, &buffer, '\'');
    out.push('\'');
    out
}

fn escape_into(out: &mut String, value: &str, quote: char) {
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch if (ch as u32) < 0x20 || ch as u32 == 0x7f => {
                out.push_str(&format!("\\u{{{:x}}}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
}

fn raw_str(value: &str) -> String {
    let mut hashes = 0;
    loop {
        let terminator = format!("\"{}", "#".repeat(hashes));
        if !value.contains(&terminator) {
            break;
        }
        hashes += 1;
    }
    let fence = "#".repeat(hashes);
    format!("r{fence}\"{value}\"{fence}")
}

fn byte_str(value: &[u8]) -> String {
    let mut out = String::from("b\"");
    for byte in value {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            b'\0' => out.push_str("\\0"),
            0x20..=0x7e => out.push(*byte as char),
            byte => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests;

/// `'label: ` before a loop, if it has one.
fn label_prefix(label: Option<&Label>) -> Vec<Doc> {
    label
        .map(|label| text(format!("'{}: ", label.name.as_str())))
        .into_iter()
        .collect()
}

/// Whether `written` spells a brace as `\u{7b}`/`\u{7d}`, which the
/// parser's hole scan skips; other `\u{..}` escapes keep the written text.
fn escapes_a_brace(written: &str) -> bool {
    written.split("\\u{").skip(1).any(|rest| {
        let hex = rest.split('}').next().unwrap_or("").replace('_', "");
        matches!(u32::from_str_radix(&hex, 16), Ok(0x7b | 0x7d))
    })
}

/// `P { x: x }` is written `P { x }` (field-init shorthand).
fn punned(name: &Ident, value: &Expr) -> bool {
    matches!(&value.kind, ExprKind::Path(path, None)
        if matches!(path.segments.as_slice(), [only] if only.name == name.name))
}

/// A name, with `r#` in front of the one kind that needs it — a keyword.
/// That is the one canonical form: `r#import` is written that way, and `r#foo`
/// (no keyword) formats to `foo`. `self` and `Self` take no `r#` (Rust's rule:
/// they are not names a raw identifier may spell).
fn name_doc(symbol: shiba_ast::Symbol) -> Doc {
    text(shiba_lexer::source_name(symbol.as_str()))
}
