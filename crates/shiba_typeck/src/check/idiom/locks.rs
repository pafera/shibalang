//! Lints on lock guards.

use super::{
    after, codes, place_of, source_mark, Body, Checker, Diagnostic, DropCalls, ExprKind, Fix,
    GuardCalls, HirBlock, HirExpr, HirStmt, LocalId, PatKind, Place, StmtKind, TyKind, Visitor,
    WaitCalls, WaitSite,
};

impl Checker<'_, '_> {
    /// `W0011`: a lock guard alive across a statement that waits.
    ///
    /// A guard bound with `let` lives to the end of its block, as in Rust, so a
    /// channel `send`/`recv`, a `Notify` wait, a `sleep`, a `Command` spawn or
    /// wait, or a second `lock()` on the same mutex blocks for as long as the
    /// far side needs the lock the guard holds.
    ///
    /// No fix: the rewrite moves a statement into a block, and a rewrite that
    /// guesses where the block ends would drop a value the caller reads.
    pub(super) fn idiom_lock_guard(&mut self, body: &Body) {
        if self.idiom_in_test() {
            return;
        }
        let ExprKind::Block(block) = &body.value.kind else {
            return;
        };
        let mut live: Vec<(LocalId, Place)> = Vec::new();
        self.lock_scan_block(block, &mut live);
    }

    /// Walk `block`'s statements in order, reporting a wait that happens while a
    /// guard is live, and tracking the guards this block binds and drops.
    ///
    /// `live` is each guard's local beside the local its lock came from, so a
    /// `lock()` on a *different* mutex is not reported.
    pub(super) fn lock_scan_block(&mut self, block: &HirBlock, live: &mut Vec<(LocalId, Place)>) {
        let mark = live.len();
        for stmt in &block.stmts {
            // A wait anywhere in this statement — a nested block included — is
            // a wait while the guards bound so far are still alive.
            let mut waits = WaitCalls {
                pkg: self.ctxt.pkg(),
                found: Vec::new(),
            };
            waits.walk_stmt(stmt);
            // A guard this same statement drops is not held across it.
            let dropped = self.lock_dropped(stmt);
            self.lock_report(&waits.found, &dropped, live);
            // `drop(g)` ends a guard early.
            for local in self.lock_dropped(stmt) {
                live.retain(|(guard, _)| *guard != local);
            }
            // `let g = m.lock()` starts one.
            if let StmtKind::Let(pat, _, Some(value)) = &stmt.kind {
                if let PatKind::Bind(_, _, local, None) = &pat.kind {
                    if self.lock_guard_of(value) {
                        let base = match &value.kind {
                            ExprKind::MethodCall(receiver, _, _, _) => place_of(receiver),
                            _ => Place::Other,
                        };
                        live.push((*local, base));
                    }
                }
            }
        }
        // The tail expression is not a statement, and a wait there is held too.
        if let Some(tail) = &block.tail {
            let mut waits = WaitCalls {
                pkg: self.ctxt.pkg(),
                found: Vec::new(),
            };
            waits.walk_expr(tail);
            self.lock_report(&waits.found, &[], live);
        }
        live.truncate(mark);
    }

    /// Report each wait in `found` that a live guard is held across.
    pub(super) fn lock_report(
        &mut self,
        found: &[WaitSite<'_>],
        dropped: &[LocalId],
        live: &[(LocalId, Place)],
    ) {
        let held: Vec<(LocalId, Place)> = live
            .iter()
            .filter(|(guard, _)| !dropped.contains(guard))
            .copied()
            .collect();
        if held.is_empty() {
            return;
        }
        for site in found {
            let Some((what, base, is_lock)) = self.wait_kind(site) else {
                continue;
            };
            // A second lock on the same place only: two different mutexes taken
            // in sequence are not a deadlock. Every other wait holds no lock of
            // its own, so the guard is always in the way.
            let hit = held.iter().find(|(_, guard_base)| {
                if !is_lock {
                    return true;
                }
                base != Place::Other && base == *guard_base
            });
            let Some(&(guard, _)) = hit else {
                continue;
            };
            let name = self
                .ctxt
                .pkg()
                .body(self.owner)
                .local(guard)
                .name
                .map_or_else(String::new, |name| format!("`{}`", name.as_str()));
            let message = format!(
                "{name} holds a lock across {what}: the guard lives to the end of the block"
            );
            let diag = Diagnostic::warning(codes::W0011, site.span, message)
                .with_extra("idiom", "lock_guard_across_wait")
                .with_extra(
                    "note",
                    "end the guard's scope first: put it in a block, `drop` it, or bind only the value it protects",
                );
            self.sink.emit(diag);
        }
    }

    /// What kind of wait `site` is, decided by its receiver's *type*: the text
    /// to report, the local a lock is on, and whether the wait takes a lock.
    ///
    /// The type matters, not the name: a `SecretStore::write` is a file write,
    /// and `Condvar::wait_timeout(&mut g, ..)` is the correct idiom that
    /// *releases* the guard, so neither is a wait a guard is held across.
    pub(super) fn wait_kind(&self, site: &WaitSite<'_>) -> Option<(&'static str, Place, bool)> {
        let name = site
            .receiver
            .and_then(|receiver| self.idiom_ty(receiver.id))
            .and_then(|ty| match self.ctxt.tcx().kind(ty) {
                TyKind::Adt(id, _) => Some(self.ctxt.pkg().def(id).name.as_str().to_string()),
                _ => None,
            });
        let base = site.receiver.map_or(Place::Other, place_of);
        match (site.name, name.as_deref()) {
            // The correct idiom: the wait releases the guard and re-acquires it.
            ("wait" | "wait_timeout", Some("Condvar")) => None,
            ("lock", Some("Mutex")) => Some(("a second lock", base, true)),
            ("read" | "write", Some("RwLock")) => Some(("a second lock", base, true)),
            ("send" | "recv" | "recv_timeout" | "send_timeout", _) => {
                Some(("a channel `send`/`recv`", Place::Other, false))
            }
            ("notified" | "notified_timeout", Some("Notify")) => {
                Some(("a `Notify` wait", Place::Other, false))
            }
            ("wait" | "wait_timeout", Some("Child")) => {
                Some(("a `Command` wait", Place::Other, false))
            }
            ("spawn", Some("Command")) => Some(("a `Command` spawn", Place::Other, false)),
            ("sleep", None) => Some(("a `sleep`", Place::Other, false)),
            _ => None,
        }
    }

    /// The guard locals a statement `drop`s.
    pub(super) fn lock_dropped(&self, stmt: &HirStmt) -> Vec<LocalId> {
        let mut drops = DropCalls {
            pkg: self.ctxt.pkg(),
            found: Vec::new(),
        };
        drops.walk_stmt(stmt);
        drops.found
    }

    /// Whether `expr` is a call that returns a `MutexGuard`/`RwLock*Guard`.
    pub(super) fn lock_guard_of(&self, expr: &HirExpr) -> bool {
        let ExprKind::MethodCall(_, _, _, _) = &expr.kind else {
            return false;
        };
        let Some(ty) = self.idiom_ty(expr.id) else {
            return false;
        };
        let TyKind::Adt(id, _) = self.ctxt.tcx().kind(ty) else {
            return false;
        };
        matches!(
            self.ctxt.pkg().def(id).name.as_str(),
            "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard"
        ) && self.idiom_std_def(id)
    }

    /// `W0008` `guard_deref`: std's `MutexGuard`/`RwLock*Guard` `.value()`
    /// and `.value_mut()` are what `*` gives.
    pub(super) fn idiom_guard_deref(&mut self, body: &Body) {
        let mut calls = GuardCalls {
            pkg: self.ctxt.pkg(),
            found: Vec::new(),
        };
        calls.walk_expr(&body.value);
        for (call, parent) in calls.found {
            let ExprKind::MethodCall(receiver, name, _, _) = &call.kind else {
                continue;
            };
            let Some(resolution) = self.results.method_resolutions.get(&self.hir(call.id)) else {
                continue;
            };
            let pkg = self.ctxt.pkg();
            let guard = pkg
                .def(resolution.def)
                .parent
                .and_then(|id| self.ctxt.type_of(id))
                .and_then(|ty| match self.tcx().kind(ty) {
                    TyKind::Adt(id, _) => Some(pkg.def(id).name.as_str().to_string()),
                    _ => None,
                });
            let guard = guard.is_some_and(|name| {
                matches!(
                    name.as_str(),
                    "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard"
                )
            });
            if !guard || !self.idiom_std_def(resolution.def) {
                continue;
            }
            let (Some(receiver_ty), Some(value_ty)) =
                (self.idiom_ty(receiver.id), self.idiom_ty(call.id))
            else {
                continue;
            };
            // `*g` needs `g` to be the guard, not a reference to it.
            let owned = matches!(self.tcx().kind_ref(receiver_ty), TyKind::Adt(..));
            let mutable = name.name.as_str() == "value_mut";
            let drop = Fix::replace(after(receiver.span, call.span), "");
            let fix = match parent.map(|parent| (parent, &parent.kind)) {
                Some((_, ExprKind::Field(_, field))) => {
                    // A field of the guard itself would be read instead.
                    if crate::probe::own_field(self.ctxt, receiver_ty, field.name).is_some() {
                        continue;
                    }
                    drop
                }
                Some((_, ExprKind::TupleField(..))) => drop,
                Some((parent, ExprKind::MethodCall(_, method, _, _))) => {
                    // The guard's own method, or another found first, would
                    // be called instead.
                    let Some(called) = self.results.method_resolutions.get(&self.hir(parent.id))
                    else {
                        continue;
                    };
                    let solver = self.solver();
                    let on_guard =
                        solver.method_candidates(receiver_ty, method.name, &self.param_env);
                    let on_value = solver.method_candidates(value_ty, method.name, &self.param_env);
                    let same = |a: &crate::probe::Candidate, b: &crate::probe::Candidate| {
                        a.def == b.def && a.substs == b.substs
                    };
                    let [found] = on_guard.as_slice() else {
                        continue;
                    };
                    let [natural] = on_value.as_slice() else {
                        continue;
                    };
                    if found.def != called.def || !same(found, natural) {
                        continue;
                    }
                    drop
                }
                Some((_, ExprKind::Deref(_))) if owned => drop,
                // Indexing does not go through `Deref`.
                Some((_, ExprKind::Index(..))) if owned => {
                    Fix::replace(call.span, format!("(*{})", source_mark(receiver.span)))
                }
                None if owned => {
                    let borrow = if mutable { "&mut *" } else { "&*" };
                    Fix::replace(call.span, format!("{borrow}{}", source_mark(receiver.span)))
                }
                _ => continue,
            };
            let whole = parent.map_or(call.span, |parent| parent.span);
            if self.idiom_touched(whole) {
                continue;
            }
            let star = if mutable { "`*`/`DerefMut`" } else { "`*`" };
            self.idiom(
                call.span,
                "guard_deref",
                format!(
                    "a lock guard reaches its value through {star}: `.{}()` is not needed",
                    name.name
                ),
                vec![fix],
            );
        }
    }
}
