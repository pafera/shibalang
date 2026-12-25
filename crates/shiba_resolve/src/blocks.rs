//! A block that declares a type, trait, impl or module becomes a hidden
//! inline module of the module around it, which the block's names resolve
//! through. A block of only functions, constants and `use`s stays as it is.

use shiba_ast::visit::{MutVisitor, Visitor};
use shiba_ast::{Block, File, Ident, Item, ItemKind, ModDecl, Stmt, StmtKind, Symbol, Vis};

/// Move every such block's items out of `file`'s bodies. The block keeps an
/// empty `mod` of the hidden module's name.
pub(crate) fn hoist(file: &mut File) {
    let mut hoister = Hoister {
        found: Vec::new(),
        next: 0,
    };
    hoister.module(&mut file.items);
}

struct Hoister {
    /// The hidden modules of the module or hoisted block being walked.
    found: Vec<Item>,
    next: usize,
}

impl Hoister {
    fn module(&mut self, items: &mut Vec<Item>) {
        let outer = std::mem::take(&mut self.found);
        for item in items.iter_mut() {
            self.item(item);
        }
        items.append(&mut self.found);
        self.found = outer;
    }

    fn item(&mut self, item: &mut Item) {
        match &mut item.kind {
            ItemKind::Mod(decl) => self.module(&mut decl.items),
            ItemKind::Fn(decl) => Walk(self).walk_fn(decl),
            ItemKind::Impl(decl) => Walk(self).walk_impl(decl),
            ItemKind::Trait(decl) => Walk(self).walk_trait(decl),
            ItemKind::Enum(decl) => Walk(self).walk_enum(decl),
            ItemKind::Const(decl) => Walk(self).walk_const(decl),
            ItemKind::Static(decl) => Walk(self).walk_static(decl),
            _ => {}
        }
    }

    fn block(&mut self, block: &mut Block) {
        let outer = std::mem::take(&mut self.found);
        for stmt in &mut block.stmts {
            match &mut stmt.kind {
                StmtKind::Item(item) => self.item(item),
                _ => Walk(self).walk_stmt(stmt),
            }
        }
        if let Some(tail) = &mut block.tail {
            Walk(self).walk_expr(tail);
        }
        let inner = std::mem::replace(&mut self.found, outer);
        let items = || {
            block.stmts.iter().filter_map(|stmt| match &stmt.kind {
                StmtKind::Item(item) => Some(item),
                _ => None,
            })
        };
        // What an inner hidden module names may be declared here.
        if !(items().any(hoisted) || !inner.is_empty() && items().next().is_some()) {
            self.found.extend(inner);
            return;
        }
        let mut members = Vec::new();
        let mut stmts = Vec::new();
        for stmt in std::mem::take(&mut block.stmts) {
            match stmt.kind {
                StmtKind::Item(mut item) => {
                    // The parser gave a statement's attributes to the statement.
                    let own = std::mem::replace(&mut item.attrs, stmt.attrs);
                    item.attrs.extend(own);
                    members.push(item);
                }
                _ => stmts.push(stmt),
            }
        }
        members.extend(inner);
        let name = Ident {
            name: Symbol::intern(&format!("{}{}}}", shiba_hir::BLOCK_MODULE, self.next)),
            span: block.span,
        };
        self.next += 1;
        let (id, span) = (block.id, block.span);
        let item = |items| Item {
            id,
            span,
            doc: None,
            attrs: Vec::new(),
            vis: Vis::Private,
            kind: ItemKind::Mod(ModDecl {
                name: name.clone(),
                items,
                span,
            }),
        };
        self.found.push(item(members));
        block.stmts.push(Stmt {
            id,
            span,
            attrs: Vec::new(),
            kind: StmtKind::Item(item(Vec::new())),
        });
        block.stmts.extend(stmts);
    }
}

struct Walk<'h>(&'h mut Hoister);

impl<'ast> MutVisitor<'ast> for Walk<'_> {
    fn walk_item(&mut self, item: &'ast mut Item) {
        self.0.item(item);
    }

    fn walk_block(&mut self, block: &'ast mut Block) {
        self.0.block(block);
    }
}

fn hoisted(item: &Item) -> bool {
    matches!(
        item.kind,
        ItemKind::Struct(_)
            | ItemKind::Enum(_)
            | ItemKind::Trait(_)
            | ItemKind::Impl(_)
            | ItemKind::TypeAlias(_)
            | ItemKind::Extern(_)
            | ItemKind::Mod(_)
    )
}

/// Whether a block in `item` becomes a hidden module: its text is then part
/// of the package's interface, like an inline module's.
#[must_use]
pub fn declares_types(item: &Item) -> bool {
    let mut found = Declares(false, hoisted);
    found.walk_item(item);
    found.0
}

/// Whether a block or an inline module in `item` holds an impl.
#[must_use]
pub fn declares_impl(item: &Item) -> bool {
    fn of(item: &Item) -> bool {
        matches!(item.kind, ItemKind::Impl(_)) || declares_impl(item)
    }
    if let ItemKind::Mod(decl) = &item.kind {
        return decl.items.iter().any(of);
    }
    let mut found = Declares(false, of);
    found.walk_item(item);
    found.0
}

/// [`declares_types`] for a function's body.
#[must_use]
pub fn body_declares_types(body: &Block) -> bool {
    let mut found = Declares(false, hoisted);
    found.walk_block(body);
    found.0
}

/// Whether some block holds an item that the function takes.
struct Declares(bool, fn(&Item) -> bool);

impl<'ast> Visitor<'ast> for Declares {
    fn walk_block(&mut self, block: &'ast Block) {
        for stmt in &block.stmts {
            self.0 |= matches!(&stmt.kind, StmtKind::Item(item) if self.1(item));
            self.walk_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            self.walk_expr(tail);
        }
    }
}
