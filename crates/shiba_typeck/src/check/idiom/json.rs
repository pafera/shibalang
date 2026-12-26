//! Lints that replace hand-written JSON code.

use super::{
    bare_mark, comments_mark, distinct_keys, empty, field_base, is_local, json_case, json_members,
    json_names, lead_mark, literal_key, peel_refs, place_root_res, receiver_mark, same_place, sole,
    source_mark, tail_of, Ahead, Checker, DefId, DefKind, ExprKind, Fallback, Fix, HirBlock,
    HirExpr, HirPat, HirStmt, JsonReads, Lets, Lit, LocalId, Member, NodeId, PatKind, Res, Span,
    StmtKind, Texts, Through, Ty, TyKind, Uses, Visitor, Wraps,
};

impl Checker<'_, '_> {
    /// `S { a: v.get_str("a")…, b: v.get_i64("b")… }`: two or more fields
    /// read by literal key from one `json::Value` are what
    /// `#[derive(Deserialize)]` and `json::from_value::<S>(&v)` read.
    pub(super) fn idiom_json_derive(&mut self, expr: &HirExpr, closure: bool) {
        let ExprKind::StructLit(Res::Def(id), _, fields, None) = &expr.kind else {
            return;
        };
        let id = *id;
        if self.ctxt.pkg().def(id).kind != DefKind::Struct || self.idiom_std_def(id) {
            return;
        }
        let derived = self.ctxt.pkg().def(id).attrs.iter().any(|attr| {
            attr.name.name.as_str() == "derive"
                && attr
                    .args
                    .iter()
                    .any(|arg| arg.name.name.as_str() == "Deserialize")
        });
        if derived {
            return;
        }
        // Each field's literal-key read of a place, unless it also reads a
        // member of a member (`v.get("a")?.get_str("b")`, or through a
        // closure's parameter).
        let mut reads: Vec<Option<(&HirExpr, String)>> = Vec::new();
        let mut lets = Lets {
            pkg: self.ctxt.pkg(),
            found: Vec::new(),
        };
        lets.walk_expr(&self.ctxt.pkg().body(self.owner).value);
        // Whether a read goes through a helper fn or an earlier `let`.
        let mut tolerant = false;
        for (_, init) in fields {
            let mut found = JsonReads {
                pkg: self.ctxt.pkg(),
                lets: &lets.found,
                seen: Vec::new(),
                via: 0,
                reads: Vec::new(),
            };
            found.walk_expr(init);
            let json: Vec<_> = found
                .reads
                .into_iter()
                .filter(|(receiver, _, helper, _)| {
                    self.idiom_json_type(receiver.id).is_some()
                        && helper.is_none_or(|id| !self.idiom_std_def(id))
                })
                .map(|(receiver, key, helper, via)| {
                    tolerant |= helper.is_some() || via;
                    (receiver, key)
                })
                .collect();
            let plain = json.iter().all(|(receiver, _)| {
                place_root_res(receiver).is_some() && same_place(receiver, json[0].0)
            });
            reads.push(json.into_iter().next().filter(|_| plain));
        }
        let Some(root) = reads.iter().flatten().map(|(receiver, _)| *receiver).next() else {
            return;
        };
        // The key each field reads from `root`.
        let keys: Vec<Option<&String>> = reads
            .iter()
            .map(|read| {
                read.as_ref()
                    .filter(|(receiver, _)| same_place(receiver, root))
                    .map(|(_, key)| key)
            })
            .collect();
        let count = keys.iter().flatten().count();
        if count < 2 {
            return;
        }
        // The attributes each read field needs.
        let mut attrs: Vec<(shiba_ast::Symbol, Vec<String>)> = Vec::new();
        for ((name, init), key) in fields.iter().zip(&keys) {
            let Some(key) = key else {
                continue;
            };
            let mut options = Vec::new();
            if key.as_str() != name.name.as_str() {
                options.push(format!("rename = \"{key}\""));
            }
            let mut fallback = Fallback {
                pkg: self.ctxt.pkg(),
                found: false,
            };
            fallback.walk_expr(init);
            if fallback.found {
                options.push("default".to_string());
            }
            let optional = self
                .idiom_ty(init.id)
                .and_then(|ty| self.idiom_adt(ty))
                .is_some_and(|(owner, _)| owner == "Option");
            if optional {
                options.push("skip_if_none".to_string());
            }
            attrs.push((name.name, options));
        }
        let name = self.ctxt.pkg().def(id).name;
        let kind = self
            .idiom_json_type(root.id)
            .map_or("Value", |(kind, _)| kind);
        let mut message = format!(
            "`{name}` is built from {count} literal-key reads of one `json::{kind}`: `#[derive(Deserialize)]` reads it"
        );
        let wanted: Vec<String> = attrs
            .iter()
            .filter(|(_, options)| !options.is_empty())
            .map(|(field, options)| format!("`#[json({})]` on `{field}`", options.join(", ")))
            .collect();
        if !wanted.is_empty() {
            message.push_str(&format!(", with {}", wanted.join(", ")));
        }
        // A field read through a local enum's inverse of `as_str`.
        let mut blocked = false;
        for ((name, init), _) in fields.iter().zip(&keys).filter(|(_, key)| key.is_some()) {
            let call = match &init.kind {
                ExprKind::Try(inner) => inner,
                _ => init,
            };
            if let ExprKind::Call(callee, _) = &call.kind {
                if let ExprKind::Res(Res::Def(parse), _) = callee.kind {
                    if self.idiom_enum_parse(parse).is_some() {
                        let clause =
                            self.idiom_json_through_clause(name.name, Through::Enum(parse), true);
                        message.push_str(&clause);
                        blocked = true;
                    }
                }
            }
        }
        // A helper's defaults are its own: no fix.
        if tolerant {
            message.push_str("; the derive reads a missing or mistyped key as an error, `default` or `#[json(lenient)]`'s default, not as the helper or `let` does, so check each field");
        }
        if tolerant || blocked {
            self.idiom_emit(expr.span, "json_derive", message, Vec::new());
            return;
        }
        let fixes = self.idiom_json_fixes(id, root, &attrs, fields.len(), closure, expr);
        self.idiom_emit(expr.span, "json_derive", message, fixes);
    }

    /// The likely fixes of [`Self::idiom_json_derive`]: only when every field
    /// is read from a `Value`, and `S` is a plain struct of this package.
    pub(super) fn idiom_json_fixes(
        &mut self,
        id: DefId,
        root: &HirExpr,
        attrs: &[(shiba_ast::Symbol, Vec<String>)],
        fields: usize,
        closure: bool,
        expr: &HirExpr,
    ) -> Vec<Fix> {
        let Some(shiba_hir::ItemKind::Struct(decl)) = self.ctxt.pkg().item(id) else {
            return Vec::new();
        };
        let by_ref = match self.idiom_json_type(root.id) {
            Some(("Value", by_ref)) => by_ref,
            _ => return Vec::new(),
        };
        if attrs.len() != fields
            || decl.fields.len() != fields
            || !decl.generics.params.is_empty()
            || decl.kind != shiba_hir::StructKind::Named
        {
            return Vec::new();
        }
        let Some(mut fixes) = self.idiom_derive_fixes(id, decl, attrs, "Deserialize", false) else {
            return Vec::new();
        };
        let data = self.ctxt.pkg().def(id);
        let tail = if closure {
            ".unwrap()"
        } else {
            self.idiom_json_tail()
        };
        let value = if by_ref {
            source_mark(root.span)
        } else {
            format!("&{}", source_mark(root.span))
        };
        fixes.push(
            Fix::replace(
                expr.span,
                format!("std::json::from_value::<{}>({value}){tail}", data.name),
            )
            .likely(),
        );
        fixes
    }

    /// What follows `from_value(…)`: `?` where the function's `Result` takes
    /// a `JsonError`, `.ok()?` in one returning an `Option`, else `.unwrap()`.
    pub(super) fn idiom_json_tail(&mut self) -> &'static str {
        let Some(sig) = self.ctxt.fn_sig(self.owner) else {
            return ".unwrap()";
        };
        let output = self.infcx.resolve(sig.output);
        let TyKind::Adt(id, substs) = self.tcx().kind(output) else {
            return ".unwrap()";
        };
        match self.ctxt.lang_name(id) {
            Some("Option") => ".ok()?",
            Some("Result") => {
                let Some(error) = substs.tys().nth(1) else {
                    return ".unwrap()";
                };
                let Some(source) = crate::probe::named(self.ctxt, "JsonError", DefKind::Struct)
                    .filter(|id| self.idiom_std_def(*id))
                else {
                    return ".unwrap()";
                };
                let source = self
                    .tcx()
                    .intern(TyKind::Adt(source, shiba_types::Substs::empty()));
                let converts = error == source
                    || self
                        .obligation("From", error, &[source])
                        .is_some_and(|obligation| {
                            self.solver().select(&obligation, &self.param_env).is_ok()
                        });
                if converts {
                    "?"
                } else {
                    ".unwrap()"
                }
            }
            _ => ".unwrap()",
        }
    }

    /// `std::json`'s `Value` or `Object` behind any `&`, and whether a `&`
    /// was there.
    pub(super) fn idiom_json_type(&self, id: NodeId) -> Option<(&'static str, bool)> {
        let mut ty = self.idiom_ty(id)?;
        let mut by_ref = false;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            ty = self.infcx.resolve(inner);
            by_ref = true;
        }
        let TyKind::Adt(adt, _) = self.tcx().kind(ty) else {
            return None;
        };
        if !self.idiom_std_def(adt) {
            return None;
        }
        let name = self.ctxt.pkg().def(adt).name;
        let parent = self.ctxt.pkg().def(adt).parent?;
        if self.ctxt.pkg().def(parent).name.as_str() != "json" {
            return None;
        }
        match name.as_str() {
            "Value" => Some(("Value", by_ref)),
            "Object" => Some(("Object", by_ref)),
            _ => None,
        }
    }

    /// `let mut o = Object::new()` then two or more `o.insert("k", s.f…)`
    /// of one struct value `s`: what `#[derive(Serialize)]` writes.
    pub(super) fn idiom_json_build(&mut self, block: &HirBlock, at: usize, json: &mut Vec<Span>) {
        let stmt = &block.stmts[at];
        let StmtKind::Let(pat, _, Some(init)) = &stmt.kind else {
            return;
        };
        let PatKind::Bind(_, _, object, None) = pat.kind else {
            return;
        };
        let ExprKind::Call(callee, args) = &init.kind else {
            return;
        };
        let ExprKind::Res(Res::Def(new), _) = &callee.kind else {
            return;
        };
        if !args.is_empty()
            || self.ctxt.pkg().def(*new).name.as_str() != "new"
            || !self.idiom_std_def(*new)
            || self.idiom_json_type(init.id) != Some(("Object", false))
        {
            return;
        }
        let mut members = Vec::new();
        let mut end = at + 1;
        while let Some(HirStmt {
            kind: StmtKind::Expr(expr),
            ..
        }) = block.stmts.get(end)
        {
            let Some(member) = self.idiom_json_insert(expr, object, None) else {
                break;
            };
            members.push(member);
            end += 1;
        }
        if members.is_empty() {
            return;
        }
        let span = Span::new(stmt.span.file, stmt.span.lo, block.stmts[end - 1].span.hi);
        // The fix wants `o`'s one use left to be `Value::Object(o)` next.
        let (next, next_lo) = match block.stmts.get(end) {
            Some(HirStmt {
                kind: StmtKind::Expr(expr),
                span,
                ..
            }) => (Some(expr), span.lo),
            Some(HirStmt {
                kind: StmtKind::Let(_, _, Some(expr)),
                span,
                ..
            }) => (Some(expr), span.lo),
            Some(other) => (None, other.span.lo),
            None => (block.tail.as_deref(), block.span.hi),
        };
        let next_lo = block
            .tail
            .as_ref()
            .filter(|_| end == block.stmts.len())
            .map_or(next_lo, |tail| tail.span.lo);
        let mut uses = Uses {
            pkg: self.ctxt.pkg(),
            local: object,
            count: 0,
        };
        for stmt in &block.stmts[end..] {
            uses.walk_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            uses.walk_expr(tail);
        }
        let mut wraps = Wraps {
            pkg: self.ctxt.pkg(),
            local: object,
            found: Vec::new(),
        };
        if let Some(next) = next {
            wraps.walk_expr(next);
        }
        let wrap = wraps
            .found
            .into_iter()
            .find(|call| self.idiom_json_wrap(call).is_some());
        let fix = wrap.filter(|_| uses.count == 1).map(|wrap| {
            (
                Some(Span::new(stmt.span.file, stmt.span.lo, next_lo)),
                wrap.span,
            )
        });
        // The values move to `wrap`: none may read `o`, nor a local or static
        // the rest of `next` names, which may run first and write it.
        let pkg = self.ctxt.pkg();
        let values = json_names(
            pkg,
            block.stmts[at + 1..end]
                .iter()
                .filter_map(|stmt| match &stmt.kind {
                    StmtKind::Expr(HirExpr {
                        kind: ExprKind::MethodCall(_, _, _, args),
                        ..
                    }) => args.get(1),
                    _ => None,
                }),
        );
        let around = json_names(pkg, next.into_iter());
        let shared = values.locals.contains(&object)
            || values
                .locals
                .iter()
                .any(|local| *local != object && around.locals.contains(local))
            || values.defs.iter().any(|(id, _)| {
                matches!(pkg.def(*id).kind, DefKind::Static | DefKind::ExternStatic)
                    && around.defs.iter().any(|(other, _)| other == id)
            });
        let ahead = wrap.is_some_and(|wrap| {
            let plain = |expr: &HirExpr| self.idiom_plain_access(expr);
            let mut ahead = Ahead {
                pkg,
                wrap,
                plain: &plain,
                found: false,
            };
            if let Some(next) = next {
                ahead.walk_expr(next);
            }
            ahead.found
        });
        let fix = fix.filter(|_| !shared && !ahead);
        if let Some((Some(delete), wrap)) = fix {
            self.idiom_json_run(&block.stmts[at + 1..end], delete, wrap, json);
        }
        self.idiom_json_object(span, &members, fix);
    }

    /// Whether a field access reaches its field, or a method call's
    /// receiver its method, without a user `Deref` (std's run no user code).
    pub(super) fn idiom_plain_access(&self, expr: &HirExpr) -> bool {
        let (ExprKind::Field(base, _)
        | ExprKind::TupleField(base, _)
        | ExprKind::MethodCall(base, ..)) = &expr.kind
        else {
            return false;
        };
        let Some(&ty) = self.results.expr_ty.get(&self.hir(base.id)) else {
            return false;
        };
        let mut ty = self.infcx.resolve(ty);
        for _ in 0..crate::probe::AUTODEREF_STEPS {
            if let ExprKind::MethodCall(..) = expr.kind {
                if let Some(next) = crate::probe::deref_once(self.ctxt, ty) {
                    ty = self.infcx.resolve(next);
                    continue;
                }
                let std =
                    matches!(self.tcx().kind(ty), TyKind::Adt(id, _) if self.idiom_std_def(id));
                match self.solver().overloaded_deref(ty, &self.param_env) {
                    None => return true,
                    Some((next, _)) if std => {
                        ty = self.infcx.resolve(next);
                        continue;
                    }
                    Some(_) => return false,
                }
            }
            let own = match &expr.kind {
                ExprKind::Field(_, name) => {
                    crate::probe::own_field(self.ctxt, ty, name.name).is_some()
                }
                ExprKind::TupleField(_, index) => {
                    crate::probe::own_tuple_field(self.ctxt, ty, *index).is_some()
                }
                _ => false,
            };
            if own {
                return true;
            }
            let Some(next) = crate::probe::deref_once(self.ctxt, ty) else {
                return false;
            };
            ty = self.infcx.resolve(next);
        }
        false
    }

    /// `json_literal`: an `Object::new()` and `o.insert("k", v)` run with
    /// distinct keys, then `Value::Object(o)` at `wrap`, is `json!({..})`.
    pub(super) fn idiom_json_run(
        &mut self,
        run: &[HirStmt],
        delete: Span,
        wrap: Span,
        json: &mut Vec<Span>,
    ) {
        let mut nested = Vec::new();
        let mut members = Vec::new();
        for stmt in run {
            let StmtKind::Expr(HirExpr {
                kind: ExprKind::MethodCall(_, name, None, args),
                ..
            }) = &stmt.kind
            else {
                return;
            };
            let [key, value] = args.as_slice() else {
                return;
            };
            if name.name.as_str() != "insert" {
                return;
            }
            let Some(member) = self.idiom_json_member(key, value, &mut nested) else {
                return;
            };
            members.push(member);
        }
        if !distinct_keys(&members) {
            return;
        }
        json.extend(nested);
        let text = json_members(&members);
        self.idiom(
            wrap,
            "json_literal",
            "this `Object` built by `insert` is `json!({..})`".to_string(),
            vec![
                Fix::replace(wrap, format!("json!({text})")),
                Fix::replace(delete, ""),
            ],
        );
    }

    /// `json_literal`: `Value::Object(Object::from([("k", v), …]))` (or
    /// `Value::object(..)`) whose values are `x.to_json()`, `Value::Null`
    /// or such literals is `json!({..})`.
    pub(super) fn idiom_json_literal(&mut self, expr: &HirExpr, json: &mut Vec<Span>) {
        if json.contains(&expr.span) || self.idiom_json_wrap(expr).is_none() {
            return;
        }
        let mut nested = Vec::new();
        let Some(text) = self.idiom_json_lit(expr, &mut nested) else {
            return;
        };
        json.extend(nested);
        self.idiom(
            expr.span,
            "json_literal",
            "this `Value` is `json!({..})`".to_string(),
            vec![Fix::replace(expr.span, format!("json!({text})"))],
        );
    }

    /// The `json!` text of a `Value`, recording each object it holds.
    pub(super) fn idiom_json_lit(&self, expr: &HirExpr, nested: &mut Vec<Span>) -> Option<String> {
        match &expr.kind {
            ExprKind::MethodCall(receiver, name, None, args)
                if args.is_empty() && name.name.as_str() == "to_json" =>
            {
                // `{`, `[` and a local `null` mean something else in `json!`.
                let body = self.ctxt.pkg().body(self.owner);
                let local = matches!(receiver.kind, ExprKind::Res(Res::Local(id), _)
                    if body.local(id).name.is_some_and(|name| name.as_str() == "null"));
                let open = matches!(
                    receiver.kind,
                    ExprKind::Block(_) | ExprKind::Array(_) | ExprKind::ArrayRepeat(..)
                );
                (!local && !open).then(|| source_mark(receiver.span))
            }
            ExprKind::Res(Res::Def(id), _) => {
                let data = self.ctxt.pkg().def(*id);
                (data.kind == DefKind::Variant
                    && data.name.as_str() == "Null"
                    && self.idiom_std_def(*id)
                    && self.idiom_json_type(expr.id) == Some(("Value", false)))
                .then(|| "null".to_string())
            }
            ExprKind::Call(callee, args) => {
                let [arg] = args.as_slice() else {
                    return None;
                };
                // A `json!` the parser built spans its callee over the rest.
                if callee.span.hi > arg.span.lo {
                    return None;
                }
                let ExprKind::Call(inner, items) = &arg.kind else {
                    return None;
                };
                let ExprKind::Res(Res::Def(build), _) = inner.kind else {
                    return None;
                };
                if !self.idiom_std_def(build) {
                    return None;
                }
                let build = self.ctxt.pkg().def(build);
                let items = match (build.name.as_str(), items.as_slice()) {
                    ("new", []) => &[][..],
                    ("from", [array]) => match &array.kind {
                        ExprKind::Array(items) if !items.is_empty() => items.as_slice(),
                        _ => return None,
                    },
                    _ => return None,
                };
                if self.idiom_json_wrap(expr).is_some() {
                    let mut members = Vec::new();
                    for item in items {
                        let ExprKind::Tuple(pair) = &item.kind else {
                            return None;
                        };
                        let [key, value] = pair.as_slice() else {
                            return None;
                        };
                        members.push(self.idiom_json_member(key, value, nested)?);
                    }
                    if !distinct_keys(&members) {
                        return None;
                    }
                    nested.push(expr.span);
                    return Some(json_members(&members));
                }
                let ExprKind::Res(Res::Def(id), _) = callee.kind else {
                    return None;
                };
                let data = self.ctxt.pkg().def(id);
                let vec = self
                    .idiom_std_adt(arg.id)
                    .is_some_and(|(name, _)| name == "Vec");
                if data.kind != DefKind::Variant
                    || data.name.as_str() != "Array"
                    || !self.idiom_std_def(id)
                    || self.idiom_json_type(expr.id) != Some(("Value", false))
                    || !vec
                {
                    return None;
                }
                let texts: Option<Vec<String>> = items
                    .iter()
                    .map(|item| self.idiom_json_lit(item, nested))
                    .collect();
                Some(format!("[{}]", texts?.join(", ")))
            }
            _ => None,
        }
    }

    /// A `"k"` key and its value's `json!` text.
    pub(super) fn idiom_json_member(
        &self,
        key: &HirExpr,
        value: &HirExpr,
        nested: &mut Vec<Span>,
    ) -> Option<(String, String, String)> {
        let name = literal_key(key)?;
        // Not `f("k")`: only `String::from` and the like keep the key.
        let lit = match &key.kind {
            ExprKind::Lit(_) => key,
            ExprKind::MethodCall(inner, ..) => inner,
            _ => return None,
        };
        Some((
            name,
            source_mark(lit.span),
            self.idiom_json_lit(value, nested)?,
        ))
    }

    /// `Value::Object(Object::from([("k", s.f…), …]))`, or the bare
    /// `Object::from`: the pairs form of [`Self::idiom_json_build`].
    pub(super) fn idiom_json_pairs(&mut self, expr: &HirExpr, done: &mut Vec<Span>) {
        let (inner, wrapped) = match self.idiom_json_wrap(expr) {
            Some(inner) => (inner, true),
            None => (expr, false),
        };
        if done.contains(&inner.span) {
            return;
        }
        let ExprKind::Call(callee, args) = &inner.kind else {
            return;
        };
        let ([arg], ExprKind::Res(Res::Def(id), _)) = (args.as_slice(), &callee.kind) else {
            return;
        };
        if self.ctxt.pkg().def(*id).name.as_str() != "from"
            || !self.idiom_std_def(*id)
            || self.idiom_json_type(inner.id) != Some(("Object", false))
        {
            return;
        }
        let ExprKind::Array(items) = &arg.kind else {
            return;
        };
        let mut members = Vec::new();
        for item in items {
            let ExprKind::Tuple(pair) = &item.kind else {
                return;
            };
            let [key, value] = pair.as_slice() else {
                return;
            };
            members.push(Member {
                key: literal_key(key),
                field: self.idiom_json_field(value, None).map(|(field, _)| field),
                optional: false,
                conditional: false,
                value,
            });
        }
        done.push(inner.span);
        let fix = wrapped.then_some((None, expr.span));
        self.idiom_json_object(inner.span, &members, fix);
    }

    /// `Value::Object(o)`, `Value::from(o)` or `Value::object(o)` of an
    /// `Object`: `o`.
    pub(super) fn idiom_json_wrap<'hir>(&self, expr: &'hir HirExpr) -> Option<&'hir HirExpr> {
        let ExprKind::Call(callee, args) = &expr.kind else {
            return None;
        };
        let ([arg], ExprKind::Res(Res::Def(id), _)) = (args.as_slice(), &callee.kind) else {
            return None;
        };
        let data = self.ctxt.pkg().def(*id);
        let named = matches!(
            (data.kind, data.name.as_str()),
            (DefKind::Variant, "Object") | (DefKind::AssocFn, "from" | "object")
        );
        (named
            && self.idiom_std_def(*id)
            && self.idiom_json_type(expr.id) == Some(("Value", false))
            && self.idiom_json_type(arg.id) == Some(("Object", false)))
        .then_some(arg)
    }

    /// One statement of a build: `o.insert(k, v)`, or that alone under
    /// `if let Some(x) = &s.f`.
    pub(super) fn idiom_json_insert<'hir>(
        &self,
        expr: &'hir HirExpr,
        object: LocalId,
        bound: Option<(LocalId, &'hir HirExpr)>,
    ) -> Option<Member<'hir>> {
        match &expr.kind {
            ExprKind::MethodCall(receiver, name, _, args)
                if is_local(receiver, object) && name.name.as_str() == "insert" =>
            {
                let [key, value] = args.as_slice() else {
                    return None;
                };
                let field = self.idiom_json_field(value, bound);
                Some(Member {
                    key: literal_key(key),
                    // Under `if let`, only the bound value is the field.
                    field: field
                        .filter(|(_, via)| *via == bound.is_some())
                        .map(|(field, _)| field),
                    optional: bound.is_some(),
                    conditional: false,
                    value,
                })
            }
            // `if cond { o.insert(…) }`: `skip_if` leaves it out.
            ExprKind::If(_, then, None) if bound.is_none() => {
                let member = self.idiom_json_insert(sole(then)?, object, None)?;
                Some(Member {
                    conditional: true,
                    ..member
                })
            }
            ExprKind::Match(scrutinee, arms) if bound.is_none() => {
                let [some, none] = arms.as_slice() else {
                    return None;
                };
                let [HirPat {
                    kind: PatKind::Bind(_, _, local, None),
                    ..
                }] = self.idiom_pat(&some.pat, "Option", "Some")?
                else {
                    return None;
                };
                let other = matches!(none.pat.kind, PatKind::Wild)
                    || self.idiom_pat(&none.pat, "Option", "None").is_some();
                if some.guard.is_some() || none.guard.is_some() || !other || !empty(&none.body) {
                    return None;
                }
                let field = self.idiom_json_option(scrutinee)?;
                self.idiom_json_insert(sole(&some.body)?, object, Some((*local, field)))
            }
            _ => None,
        }
    }

    /// The field `s.f` a value is written from (`s.f.to_json()`,
    /// `Value::from(s.f)`, `Value::uint(s.f as u64)`, …), and whether it was
    /// reached through `bound`'s local.
    pub(super) fn idiom_json_field<'hir>(
        &self,
        mut expr: &'hir HirExpr,
        bound: Option<(LocalId, &'hir HirExpr)>,
    ) -> Option<(&'hir HirExpr, bool)> {
        let mut via = false;
        let int = |id: NodeId| {
            self.idiom_ty(id).is_some_and(|ty| {
                matches!(self.tcx().kind_ref(ty), TyKind::Int(_) | TyKind::Uint(_))
            })
        };
        loop {
            expr = match &expr.kind {
                ExprKind::MethodCall(receiver, name, None, args) if args.is_empty() => {
                    match name.name.as_str() {
                        "to_json" | "clone" | "into" => receiver,
                        "to_string" | "to_owned" | "as_str"
                            if self.idiom_json_text(receiver.id) =>
                        {
                            receiver
                        }
                        _ => return None,
                    }
                }
                ExprKind::Ref(_, inner) | ExprKind::Deref(inner) => inner,
                ExprKind::Cast(inner, _) if int(expr.id) && int(inner.id) => inner,
                ExprKind::Call(callee, args) => {
                    let ([arg], ExprKind::Res(Res::Def(id), _)) = (args.as_slice(), &callee.kind)
                    else {
                        return None;
                    };
                    let built = self
                        .idiom_std_adt(expr.id)
                        .is_some_and(|(name, _)| matches!(name, "Value" | "Number" | "String"));
                    if !self.idiom_std_def(*id) || !built {
                        return None;
                    }
                    arg
                }
                ExprKind::Res(Res::Local(local), _) if !via => match bound {
                    Some((found, field)) if found == *local => {
                        via = true;
                        field
                    }
                    _ => return None,
                },
                ExprKind::Field(base, _) => {
                    return self.idiom_json_struct(base).map(|_| (expr, via));
                }
                _ => return None,
            };
        }
    }

    /// `s.f` of `if let Some(x) = &s.f` (or `s.f.as_ref()`, `.clone()`,
    /// `.as_deref()`), an `Option` field.
    pub(super) fn idiom_json_option<'hir>(&self, mut expr: &'hir HirExpr) -> Option<&'hir HirExpr> {
        loop {
            expr = match &expr.kind {
                ExprKind::Ref(_, inner) => inner,
                ExprKind::MethodCall(receiver, name, None, args)
                    if args.is_empty()
                        && matches!(name.name.as_str(), "as_ref" | "clone" | "as_deref") =>
                {
                    receiver
                }
                ExprKind::Field(base, _) => {
                    let option = self
                        .idiom_ty(expr.id)
                        .and_then(|ty| self.idiom_adt(ty))
                        .is_some_and(|(name, _)| name == "Option");
                    return (option && self.idiom_json_struct(base).is_some()).then_some(expr);
                }
                _ => return None,
            };
        }
    }

    /// A `String` or `str` behind any `&`.
    pub(super) fn idiom_json_text(&self, id: NodeId) -> bool {
        let Some(mut ty) = self.idiom_ty(id) else {
            return false;
        };
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            ty = self.infcx.resolve(inner);
        }
        matches!(self.tcx().kind_ref(ty), TyKind::Str) || self.is_string(Some(ty))
    }

    /// The struct of this package a local or `self` place is, behind any
    /// `&`, and that type.
    pub(super) fn idiom_json_struct(&self, base: &HirExpr) -> Option<(DefId, Ty)> {
        place_root_res(base)?;
        let mut ty = self.idiom_ty(base.id)?;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            ty = self.infcx.resolve(inner);
        }
        let TyKind::Adt(id, _) = self.tcx().kind(ty) else {
            return None;
        };
        (self.ctxt.pkg().def(id).kind == DefKind::Struct && !self.idiom_std_def(id))
            .then_some((id, ty))
    }

    /// The field `s.f` a member's value writes through a local enum's
    /// `as_str`-shaped method, or through a helper fn of this package.
    pub(super) fn idiom_json_through<'hir>(
        &self,
        mut expr: &'hir HirExpr,
    ) -> Option<(&'hir HirExpr, Through)> {
        loop {
            expr = match &expr.kind {
                ExprKind::MethodCall(receiver, name, None, args)
                    if args.is_empty()
                        && matches!(
                            name.name.as_str(),
                            "to_json" | "into" | "to_string" | "to_owned"
                        ) =>
                {
                    receiver
                }
                ExprKind::MethodCall(receiver, _, None, args) if args.is_empty() => {
                    let method = self.results.method_resolutions.get(&self.hir(expr.id))?.def;
                    self.idiom_enum_text(method)?;
                    return Some((self.idiom_json_place(receiver)?, Through::Enum(method)));
                }
                ExprKind::Ref(_, inner) => inner,
                ExprKind::Call(callee, args) => {
                    let ([arg], ExprKind::Res(Res::Def(id), _)) = (args.as_slice(), &callee.kind)
                    else {
                        return None;
                    };
                    if self.idiom_std_def(*id) {
                        arg
                    } else if matches!(
                        self.ctxt.pkg().def(*id).kind,
                        DefKind::Fn | DefKind::AssocFn
                    ) {
                        return Some((self.idiom_json_place(arg)?, Through::Helper(*id)));
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
        }
    }

    /// `s.f` behind `&`, `*`, `.clone()` or `.as_ref()`, `s` a struct of
    /// this package.
    pub(super) fn idiom_json_place<'hir>(&self, mut expr: &'hir HirExpr) -> Option<&'hir HirExpr> {
        loop {
            expr = match &expr.kind {
                ExprKind::Ref(_, inner) | ExprKind::Deref(inner) => inner,
                ExprKind::MethodCall(receiver, name, None, args)
                    if args.is_empty() && matches!(name.name.as_str(), "clone" | "as_ref") =>
                {
                    receiver
                }
                ExprKind::Field(base, _) => {
                    return self.idiom_json_struct(base).map(|_| expr);
                }
                _ => return None,
            };
        }
    }

    /// A local enum's `as_str`-shaped fn `id`, `match self` of every unit
    /// variant to a distinct literal: the enum and each variant's text.
    pub(super) fn idiom_enum_text(&self, id: DefId) -> Option<(DefId, Texts)> {
        let pkg = self.ctxt.pkg();
        let body = pkg.bodies.get(&id).filter(|_| !self.idiom_std_def(id))?;
        let ExprKind::Match(scrutinee, arms) = &tail_of(&body.value).kind else {
            return None;
        };
        if !matches!(peel_refs(scrutinee).kind, ExprKind::Res(Res::SelfValue, _)) {
            return None;
        }
        let mut texts = Vec::new();
        for arm in arms {
            let pat = match &arm.pat.kind {
                PatKind::Ref(_, inner) => inner,
                _ => &arm.pat,
            };
            let (PatKind::Res(Res::Def(variant)), None) = (&pat.kind, &arm.guard) else {
                return None;
            };
            let ExprKind::Lit(Lit::Str(text)) = &sole(&arm.body)?.kind else {
                return None;
            };
            texts.push((*variant, text.clone()));
        }
        self.idiom_enum_variants(texts)
    }

    /// A local enum's inverse of [`Self::idiom_enum_text`]: `match text`
    /// of distinct literals to unit variants (or `Some` of them), and the
    /// variant a final `_` arm reads, if any.
    pub(super) fn idiom_enum_parse(
        &self,
        id: DefId,
    ) -> Option<(DefId, Texts, Option<shiba_ast::Symbol>)> {
        let pkg = self.ctxt.pkg();
        let body = pkg.bodies.get(&id).filter(|_| !self.idiom_std_def(id))?;
        let [(
            _,
            HirPat {
                kind: PatKind::Bind(_, _, text, None),
                ..
            },
        )] = body.params.as_slice()
        else {
            return None;
        };
        let ExprKind::Match(scrutinee, arms) = &tail_of(&body.value).kind else {
            return None;
        };
        if !is_local(peel_refs(scrutinee), *text) {
            return None;
        }
        let variant = |expr: &HirExpr| {
            let expr = self
                .idiom_call(expr, "Option", "Some")
                .or_else(|| self.idiom_call(expr, "Result", "Ok"))
                .unwrap_or(expr);
            match expr.kind {
                ExprKind::Res(Res::Def(id), _) if pkg.def(id).kind == DefKind::Variant => Some(id),
                _ => None,
            }
        };
        let mut texts = Vec::new();
        let mut other = None;
        for (at, arm) in arms.iter().enumerate() {
            let value = sole(&arm.body)?;
            match &arm.pat.kind {
                PatKind::Lit(Lit::Str(text)) if arm.guard.is_none() => {
                    texts.push((variant(value)?, text.clone()));
                }
                PatKind::Wild if at + 1 == arms.len() => other = variant(value),
                _ => return None,
            }
        }
        let other = other.map(|id| pkg.def(id).name);
        let (owner, texts) = self.idiom_enum_variants(texts)?;
        Some((owner, texts, other))
    }

    /// The enum of `texts`' unit variants, all of one local enum, with
    /// distinct variants and texts.
    pub(super) fn idiom_enum_variants(
        &self,
        texts: Vec<(DefId, String)>,
    ) -> Option<(DefId, Texts)> {
        let pkg = self.ctxt.pkg();
        let owner = pkg.def(texts.first()?.0).parent?;
        let Some(shiba_hir::ItemKind::Enum(decl)) = pkg.item(owner) else {
            return None;
        };
        let distinct = texts.iter().enumerate().all(|(at, (id, text))| {
            texts[..at]
                .iter()
                .all(|(other, seen)| other != id && seen != text)
        });
        let unit = texts.iter().all(|(id, _)| {
            decl.variants
                .iter()
                .any(|v| v.def_id == *id && v.kind == shiba_hir::VariantKind::Unit)
        });
        (distinct && unit).then(|| {
            let texts = texts
                .into_iter()
                .map(|(id, text)| (pkg.def(id).name, text))
                .collect();
            (owner, texts)
        })
    }

    /// The clause naming what writes (or reads) `field` as the derive
    /// would: the enum's derive and options, or `with`.
    pub(super) fn idiom_json_through_clause(
        &self,
        field: shiba_ast::Symbol,
        how: Through,
        read: bool,
    ) -> String {
        let pkg = self.ctxt.pkg();
        let (verb, does) = if read {
            ("read", "reads")
        } else {
            ("written", "writes")
        };
        let id = match how {
            Through::Helper(id) => {
                let name = pkg.def(id).name;
                return format!(
                    "; `{field}` is {verb} by `{name}`: `#[json(with = \"m\")]` on `{field}`, `m` a module whose `to_json` and `from_json` do what `{name}` does, {does} it"
                );
            }
            Through::Enum(id) => id,
        };
        // The texts, and the variant a wildcard reads: from `id`, or from
        // the inverse beside `id` in its impl.
        let (owner, texts, other) = match self.idiom_enum_text(id) {
            Some((owner, texts)) => {
                let other = pkg
                    .def(id)
                    .parent
                    .into_iter()
                    .flat_map(|parent| pkg.children(parent))
                    .filter_map(|sibling| self.idiom_enum_parse(*sibling))
                    .find(|(found, _, _)| *found == owner)
                    .and_then(|(_, _, other)| other);
                (owner, texts, other)
            }
            None => match self.idiom_enum_parse(id) {
                Some(found) => found,
                None => return String::new(),
            },
        };
        let mut parts = Vec::new();
        if texts.iter().any(|(name, text)| name.as_str() != text) {
            let rule = [
                "lowercase",
                "snake_case",
                "camelCase",
                "kebab-case",
                "SCREAMING_SNAKE_CASE",
            ]
            .into_iter()
            .find(|rule| {
                texts
                    .iter()
                    .all(|(name, text)| json_case(rule, name.as_str()) == *text)
            });
            match rule {
                Some(rule) => parts.push(format!("`#[json(rename_all = \"{rule}\")]`")),
                None => parts.extend(
                    texts
                        .iter()
                        .filter(|(name, text)| name.as_str() != text)
                        .map(|(name, text)| format!("`#[json(rename = \"{text}\")]` on `{name}`")),
                ),
            }
        }
        if let Some(other) = other {
            parts.push(format!("`#[json(other)]` and `#[default]` on `{other}`"));
            if read {
                parts.push(format!("`#[json(default)]` on `{field}`"));
            }
        }
        let with = if parts.is_empty() {
            String::new()
        } else {
            format!(" with {}", parts.join(", "))
        };
        // `#[default]` and `#[json(default)]` need `Default`.
        let derives = if other.is_some() {
            "Serialize, Deserialize, Default"
        } else {
            "Serialize, Deserialize"
        };
        format!(
            "; `{field}` is {verb} through `{}::{}`: `#[derive({derives})]` on `{}`{with} {does} it",
            pkg.def(owner).name,
            pkg.def(id).name,
            pkg.def(owner).name
        )
    }

    /// The `json_derive` hint of a build at `span`, with likely fixes
    /// (`fix`: the statements to delete, and the `Value` built, which
    /// becomes `s.to_json()`) only when every field is inserted once and
    /// nothing else is. Each blocker is a clause naming what unblocks it.
    pub(super) fn idiom_json_object(
        &mut self,
        span: Span,
        members: &[Member],
        fix: Option<(Option<Span>, Span)>,
    ) {
        let base = field_base;
        let Some(root) = members
            .iter()
            .find_map(|member| member.key.as_ref().and(member.field).and_then(base))
            .map(|(root, _)| root)
        else {
            return;
        };
        let reads: Vec<(shiba_ast::Symbol, &String, bool, bool)> = members
            .iter()
            .filter_map(|member| {
                let (at, name) = base(member.field?)?;
                let key = member.key.as_ref()?;
                same_place(at, root).then_some((name, key, member.optional, member.conditional))
            })
            .collect();
        if reads.len() < 2 {
            return;
        }
        let Some((id, ty)) = self.idiom_json_struct(root) else {
            return;
        };
        // Every member that is a field of `root`, in build order.
        let mut wire: Vec<(shiba_ast::Symbol, &String)> = Vec::new();
        let mut through: Vec<(shiba_ast::Symbol, Through)> = Vec::new();
        for member in members {
            let Some(key) = member.key.as_ref() else {
                continue;
            };
            if let Some((at, name)) = member.field.and_then(base) {
                if same_place(at, root) {
                    wire.push((name, key));
                }
                continue;
            }
            let Some((field, how)) = self.idiom_json_through(member.value) else {
                continue;
            };
            if let Some((_, name)) = base(field).filter(|(at, _)| same_place(at, root)) {
                wire.push((name, key));
                through.push((name, how));
            }
        }
        let data = self.ctxt.pkg().def(id);
        let derives = |name: &str| {
            data.attrs.iter().any(|attr| {
                attr.name.name.as_str() == "derive"
                    && attr.args.iter().any(|arg| arg.name.name.as_str() == name)
            })
        };
        let derived = derives("Serialize");
        let ord = ["Ord", "PartialOrd"].into_iter().find(|name| derives(name));
        let repr = data.attrs.iter().any(|attr| {
            attr.name.name.as_str() == "repr"
                && attr
                    .args
                    .iter()
                    .any(|arg| arg.name.name.as_str().eq_ignore_ascii_case("c"))
        });
        let declared: Vec<shiba_ast::Symbol> = match self.ctxt.pkg().item(id) {
            Some(shiba_hir::ItemKind::Struct(decl))
                if decl.kind == shiba_hir::StructKind::Named && decl.generics.params.is_empty() =>
            {
                decl.fields.iter().map(|field| field.name).collect()
            }
            _ => Vec::new(),
        };
        let once = wire
            .iter()
            .enumerate()
            .all(|(at, (name, _))| wire[..at].iter().all(|(other, _)| other != name));
        // A whole build of only fields of `root`, each once: a view writes it.
        let shaped = fix.is_some() && !declared.is_empty() && once && wire.len() == members.len();
        let subset = shaped && wire.len() < declared.len();
        let reordered = shaped
            && reads.len() == members.len()
            && wire.len() == declared.len()
            && wire
                .iter()
                .map(|(name, _)| *name)
                .ne(declared.iter().copied());
        let view = || {
            let list: Vec<String> = wire
                .iter()
                .map(|(name, key)| {
                    if key.as_str() == name.as_str() {
                        name.as_str().to_string()
                    } else {
                        format!("{name} = \"{key}\"")
                    }
                })
                .collect();
            format!(
                "`#[json(view(<name>({})))]` on `{}` and `.to_json_<name>()` write it",
                list.join(", "),
                data.name
            )
        };
        if derived {
            // A second shape of a derived struct.
            if reads.len() == members.len() && (subset || reordered) {
                let shape = if subset { "a subset" } else { "another order" };
                let message = format!(
                    "`{}` is written out as {} literal-key inserts of {shape} of its fields into one `json::Object`: {}",
                    data.name,
                    reads.len(),
                    view()
                );
                self.idiom_emit(span, "json_derive", message, Vec::new());
            }
            return;
        }
        let attrs: Vec<(shiba_ast::Symbol, Vec<String>)> = reads
            .iter()
            .map(|(name, key, optional, conditional)| {
                let mut options = Vec::new();
                if key.as_str() != name.as_str() {
                    options.push(format!("rename = \"{key}\""));
                }
                if *optional {
                    options.push("skip_if_none".to_string());
                }
                if *conditional {
                    options.push("skip_if = \"<path>\"".to_string());
                }
                (*name, options)
            })
            .collect();
        let mut message = format!(
            "`{}` is written out as {} literal-key inserts of its fields into one `json::Object`: `#[derive(Serialize)]` and `.to_json()` write it",
            data.name,
            reads.len()
        );
        // A view renames for itself.
        let wanted: Vec<String> = attrs
            .iter()
            .map(|(field, options)| {
                let options: Vec<&String> = options
                    .iter()
                    .filter(|option| !subset || !option.starts_with("rename"))
                    .collect();
                (field, options)
            })
            .filter(|(_, options)| !options.is_empty())
            .map(|(field, options)| {
                let options: Vec<&str> = options.iter().map(|option| option.as_str()).collect();
                format!("`#[json({})]` on `{field}`", options.join(", "))
            })
            .collect();
        if !wanted.is_empty() {
            message.push_str(&format!(", with {}", wanted.join(", ")));
        }
        for (field, how) in &through {
            message.push_str(&self.idiom_json_through_clause(*field, *how, false));
        }
        let refused = reordered && (ord.is_some() || repr);
        if subset {
            message.push_str(&format!("; it writes a subset of the fields: {}", view()));
        } else if refused {
            let why = ord.map_or("is `repr(c)`".to_string(), |ord| format!("derives `{ord}`"));
            message.push_str(&format!(
                "; it writes them in another order, and `{}` {why}, so its fields keep theirs: {}",
                data.name,
                view()
            ));
        }
        let mut fixes = Vec::new();
        if let Some((delete, value)) = fix {
            if reads.len() == members.len() && !refused && !reads.iter().any(|read| read.3) {
                fixes = self.idiom_json_serialize(id, ty, root, &attrs, delete, value);
            }
        }
        if reordered && !refused && !fixes.is_empty() {
            message.push_str(&format!(
                "; the derive writes declaration order, so the fix also reorders `{}`'s fields",
                data.name
            ));
        }
        self.idiom_emit(span, "json_derive", message, fixes);
    }

    /// The likely fixes of [`Self::idiom_json_object`]: `S` a plain named
    /// struct of this package, with no `json` attributes and no
    /// `Serialize`, whose every field is written once.
    pub(super) fn idiom_json_serialize(
        &mut self,
        id: DefId,
        ty: Ty,
        root: &HirExpr,
        attrs: &[(shiba_ast::Symbol, Vec<String>)],
        delete: Option<Span>,
        value: Span,
    ) -> Vec<Fix> {
        let Some(shiba_hir::ItemKind::Struct(decl)) = self.ctxt.pkg().item(id) else {
            return Vec::new();
        };
        let once = decl
            .fields
            .iter()
            .all(|field| attrs.iter().filter(|(name, _)| *name == field.name).count() == 1);
        let keys: Vec<String> = attrs
            .iter()
            .map(|(name, options)| {
                options
                    .first()
                    .filter(|option| option.starts_with("rename"))
                    .map_or_else(|| name.as_str().to_string(), Clone::clone)
            })
            .collect();
        let distinct = keys
            .iter()
            .enumerate()
            .all(|(at, key)| !keys[..at].contains(key));
        if !once
            || !distinct
            || attrs.len() != decl.fields.len()
            || !decl.generics.params.is_empty()
            || decl.kind != shiba_hir::StructKind::Named
        {
            return Vec::new();
        }
        let serialize = self
            .obligation("Serialize", ty, &[])
            .is_some_and(|obligation| self.solver().select(&obligation, &self.param_env).is_ok());
        if serialize {
            return Vec::new();
        }
        // The derive writes declaration order: the fields take the build's.
        let reorder = attrs
            .iter()
            .map(|(name, _)| *name)
            .ne(decl.fields.iter().map(|field| field.name));
        let Some(mut fixes) = self.idiom_derive_fixes(id, decl, attrs, "Serialize", reorder) else {
            return Vec::new();
        };
        if let Some(delete) = delete {
            fixes.push(Fix::replace(delete, comments_mark(delete)).likely());
        }
        fixes.push(Fix::replace(value, format!("{}.to_json()", receiver_mark(root.span))).likely());
        fixes
    }

    /// `#[derive(name)]` on struct `id` and each field's `#[json(…)]` of
    /// `attrs`; `None` when a field is missing from `attrs` or the struct
    /// already has `json` attributes. `reorder` puts the fields in the
    /// order of `attrs`, each with the comments before it.
    pub(super) fn idiom_derive_fixes(
        &self,
        id: DefId,
        decl: &shiba_hir::StructDef,
        attrs: &[(shiba_ast::Symbol, Vec<String>)],
        name: &str,
        reorder: bool,
    ) -> Option<Vec<Fix>> {
        let pkg = self.ctxt.pkg();
        let json = |def: DefId| {
            pkg.def(def)
                .attrs
                .iter()
                .any(|attr| attr.name.name.as_str() == "json")
        };
        if json(id) || decl.fields.iter().any(|field| json(field.def_id)) {
            return None;
        }
        let data = pkg.def(id);
        let start = data
            .attrs
            .iter()
            .map(|attr| attr.span.lo)
            .chain([data.span.lo])
            .min()
            .unwrap_or(data.span.lo);
        let mut fixes = vec![Fix::insert(
            Span::new(data.span.file, start, start),
            format!("#[derive({name})]\n"),
        )
        .likely()];
        let spans: Vec<Span> = decl
            .fields
            .iter()
            .map(|field| pkg.def(field.def_id).span)
            .collect();
        if reorder {
            let (first, last) = (spans.first()?, spans.last()?);
            // What precedes each field, from the `{` (the generics' end).
            let gaps: Vec<Span> = spans
                .iter()
                .enumerate()
                .map(|(index, span)| {
                    let lo = index
                        .checked_sub(1)
                        .map_or(decl.generics.span.hi, |prev| spans[prev].hi);
                    Span::new(first.file, lo, span.lo)
                })
                .collect();
            let mut text = String::new();
            for (at, (name, options)) in attrs.iter().enumerate() {
                let index = decl.fields.iter().position(|field| field.name == *name)?;
                // The separator of this place, then the field with its comments.
                text.push_str(&bare_mark(gaps[at]));
                text.push_str(&lead_mark(gaps[index]));
                if !options.is_empty() {
                    text.push_str(&format!("#[json({})] ", options.join(", ")));
                }
                text.push_str(&source_mark(spans[index]));
            }
            let fields = Span::new(first.file, gaps[0].lo, last.hi);
            fixes.push(Fix::replace(fields, text).likely());
            return Some(fixes);
        }
        for field in &decl.fields {
            let (_, options) = attrs.iter().find(|(name, _)| *name == field.name)?;
            if !options.is_empty() {
                let at = pkg.def(field.def_id).span;
                fixes.push(
                    Fix::insert(
                        Span::new(at.file, at.lo, at.lo),
                        format!("#[json({})] ", options.join(", ")),
                    )
                    .likely(),
                );
            }
        }
        Some(fixes)
    }
}
