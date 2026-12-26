//! The C header, Python module and Rust crate of an exported library
//! (SPEC §8.6).
//!
//! Only the `#[export]` surface crosses the boundary: the functions whose
//! signature `E0601` accepted, plus the `#[repr(c)]` structs they mention.

use std::fmt::Write as _;

use shiba_ast::Lit;
use shiba_hir::{
    DefId, DefKind, FloatTy as HirFloat, IntTy as HirInt, ItemKind, Package, PrimTy, Res, TypeKind,
    UintTy as HirUint,
};
use shiba_typeck::GlobalCtxt;
use shiba_types::{FloatTy, IntTy, Ty, TyKind, UintTy};

/// One exported function.
pub struct ExportFn {
    /// The symbol the library exports.
    pub symbol: String,
    pub params: Vec<Ty>,
    pub result: Ty,
}

/// One `#[repr(c)]` struct an export mentions.
pub struct ExportStruct {
    pub name: String,
    /// Each field's name and its C type.
    pub fields: Vec<(String, String)>,
}

/// The functions a shared library must export by their plain names: every
/// `#[export]` function, and (as Rust's `#[no_mangle]`) every
/// `#[unsafe_no_mangle]` one, each with the span of its definition. A Windows
/// DLL exports only the names its link lists, where an ELF or Mach-O library
/// exports every global.
#[must_use]
pub fn linker_exports(ctxt: &GlobalCtxt<'_>, package: &Package) -> Vec<(String, shiba_span::Span)> {
    let mut names: Vec<(String, shiba_span::Span)> = Vec::new();
    for (id, data) in package.iter_defs() {
        let marked = data
            .attrs
            .iter()
            .any(|attr| matches!(attr.name.name.as_str(), "export" | "unsafe_no_mangle"));
        if data.kind != DefKind::Fn || !marked || !ctxt.generics_of(id).params.is_empty() {
            continue;
        }
        if let Some(symbol) = shiba_mono::raw_name(ctxt, id) {
            if !names.iter().any(|(seen, _)| *seen == symbol) {
                names.push((symbol, data.span));
            }
        }
    }
    names.sort_by(|left, right| left.0.cmp(&right.0));
    names
}

/// Whether a `.def` file's `EXPORTS` list can carry `name` as one token: a C
/// identifier (a Windows symbol may also hold `@`, `?` and `$`).
#[must_use]
pub fn is_exportable_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '?' | '$'))
        && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// Whether link.exe reads `name` in a `.def` file as a keyword.
#[must_use]
pub fn is_def_keyword(name: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "APPLICATION",
        "BASE",
        "CODE",
        "CONSTANT",
        "DATA",
        "DESCRIPTION",
        "DEV2",
        "DISCARDABLE",
        "DYNAMIC",
        "EXECUTEONLY",
        "EXECUTEREAD",
        "EXETYPE",
        "EXPORTS",
        "FIXED",
        "FUNCTIONS",
        "HEAPSIZE",
        "IMPORTS",
        "IMPURE",
        "INCLUDE",
        "INITINSTANCE",
        "IOPL",
        "LIBRARY",
        "LOADONCALL",
        "LONGNAMES",
        "MOVABLE",
        "MOVEABLE",
        "MULTIPLE",
        "NAME",
        "NEWFILES",
        "NODATA",
        "NOIOPL",
        "NONAME",
        "NONCONFORMING",
        "NONDISCARDABLE",
        "NONE",
        "NONSHARED",
        "NOTWINDOWCOMPAT",
        "OBJECTS",
        "OLD",
        "PRELOAD",
        "PRIVATE",
        "PROTMODE",
        "PURE",
        "READONLY",
        "READWRITE",
        "REALMODE",
        "RESIDENT",
        "RESIDENTNAME",
        "SECTIONS",
        "SEGMENTS",
        "SHARED",
        "SINGLE",
        "STACKSIZE",
        "STUB",
        "VERSION",
        "WINDOWAPI",
        "WINDOWCOMPAT",
        "WINDOWS",
    ];
    KEYWORDS
        .iter()
        .any(|keyword| name.eq_ignore_ascii_case(keyword))
}

/// What a package offers to other languages.
pub struct Surface {
    /// The package, which names the library.
    pub name: String,
    /// The library file a Python module loads.
    pub library: String,
    pub functions: Vec<ExportFn>,
    pub structs: Vec<ExportStruct>,
}

impl Surface {
    /// The `#[export]` surface of `package`.
    #[must_use]
    pub fn of(ctxt: &GlobalCtxt<'_>, package: &Package, name: &str, library: &str) -> Surface {
        let mut functions = Vec::new();
        let mut wanted: Vec<DefId> = Vec::new();
        for (id, data) in package.iter_defs() {
            if data.kind != DefKind::Fn {
                continue;
            }
            let Some(attr) = data
                .attrs
                .iter()
                .find(|attr| attr.name.name.as_str() == "export")
            else {
                continue;
            };
            let Some(sig) = ctxt.fn_sig(id) else {
                continue;
            };
            let symbol = attr
                .args
                .iter()
                .find_map(|arg| match &arg.value {
                    Some(Lit::Str(text) | Lit::RawStr(text)) => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| data.name.to_string());
            for ty in sig.inputs.iter().chain([&sig.output]) {
                collect_adts(ctxt, *ty, &mut wanted);
            }
            functions.push(ExportFn {
                symbol,
                params: sig.inputs.clone(),
                result: sig.output,
            });
        }
        functions.sort_by(|left, right| left.symbol.cmp(&right.symbol));
        let mut structs = Vec::new();
        for def in wanted {
            let Some(ItemKind::Struct(decl)) = package.item(def) else {
                continue;
            };
            let fields = decl
                .fields
                .iter()
                .map(|field| {
                    (
                        package.def(field.def_id).name.to_string(),
                        hir_c_type(ctxt, &field.ty),
                    )
                })
                .collect();
            structs.push(ExportStruct {
                name: package.def(def).name.to_string(),
                fields,
            });
        }
        Surface {
            name: name.to_string(),
            library: library.to_string(),
            functions,
            structs,
        }
    }

    /// The C header a consumer compiles against.
    #[must_use]
    pub fn header(&self, ctxt: &GlobalCtxt<'_>) -> String {
        let guard = format!(
            "SHIBA_{}_H",
            self.name.to_uppercase().replace(['.', '-'], "_")
        );
        let mut out = String::new();
        let _ = writeln!(
            out,
            "/* Generated by shibac from `{}`; do not edit. */",
            self.name
        );
        let _ = writeln!(out, "#ifndef {guard}");
        let _ = writeln!(out, "#define {guard}\n");
        let _ = writeln!(out, "#include <stdint.h>");
        let _ = writeln!(out, "#include <stdbool.h>\n");
        for item in &self.structs {
            let _ = writeln!(out, "typedef struct {} {{", item.name);
            for (field, ty) in &item.fields {
                let _ = writeln!(out, "    {ty} {field};");
            }
            let _ = writeln!(out, "}} {};\n", item.name);
        }
        for function in &self.functions {
            let params = if function.params.is_empty() {
                String::from("void")
            } else {
                function
                    .params
                    .iter()
                    .enumerate()
                    .map(|(at, ty)| format!("{} arg{at}", c_type(ctxt, *ty)))
                    .collect::<Vec<String>>()
                    .join(", ")
            };
            let _ = writeln!(
                out,
                "{} {}({});",
                c_type(ctxt, function.result),
                function.symbol,
                params
            );
        }
        let _ = writeln!(out, "\n#endif");
        out
    }

    /// A Python module over the library, through `ctypes`.
    #[must_use]
    pub fn python(&self, ctxt: &GlobalCtxt<'_>) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "\"\"\"Generated by shibac from `{}`; do not edit.\"\"\"",
            self.name
        );
        let _ = writeln!(out, "import ctypes\n");
        let _ = writeln!(out, "_lib = ctypes.CDLL({})\n", py_string(&self.library));
        for item in &self.structs {
            let _ = writeln!(out, "class {}(ctypes.Structure):", item.name);
            let _ = writeln!(out, "    _fields_ = [");
            for (field, ty) in &item.fields {
                let _ = writeln!(out, "        ({}, {}),", py_string(field), py_type(ty));
            }
            let _ = writeln!(out, "    ]\n");
        }
        for function in &self.functions {
            let args: Vec<String> = function
                .params
                .iter()
                .map(|ty| py_type(&c_type(ctxt, *ty)))
                .collect();
            let _ = writeln!(out, "_{} = _lib.{}", function.symbol, function.symbol);
            let _ = writeln!(out, "_{}.argtypes = [{}]", function.symbol, args.join(", "));
            let _ = writeln!(
                out,
                "_{}.restype = {}\n",
                function.symbol,
                py_type(&c_type(ctxt, function.result))
            );
            let params: Vec<String> = (0..function.params.len())
                .map(|at| format!("arg{at}"))
                .collect();
            let _ = writeln!(
                out,
                "def {}({}):",
                self.python_name(&function.symbol),
                params.join(", ")
            );
            let _ = writeln!(
                out,
                "    return _{}({})",
                function.symbol,
                params.join(", ")
            );
            out.push('\n');
        }
        out
    }

    /// A `-sys` crate: `Cargo.toml` and `src/lib.rs`, as `(path, text)` pairs.
    #[must_use]
    pub fn rust(&self, ctxt: &GlobalCtxt<'_>) -> Vec<(String, String)> {
        let mut toml = String::new();
        let _ = writeln!(
            toml,
            "# Generated by shibac from `{}`; do not edit.",
            self.name
        );
        let _ = writeln!(toml, "[package]");
        let _ = writeln!(toml, "name = \"{}-sys\"", self.name);
        let _ = writeln!(toml, "version = \"0.1.0\"");
        let _ = writeln!(toml, "edition = \"2021\"\n");
        let _ = writeln!(toml, "[lib]");
        let _ = writeln!(toml, "path = \"src/lib.rs\"");

        let mut out = String::new();
        let _ = writeln!(
            out,
            "// Generated by shibac from `{}`; do not edit.",
            self.name
        );
        let _ = writeln!(out, "// Link with `-L<dir of {}>`.\n", self.library);
        for item in &self.structs {
            let _ = writeln!(out, "#[repr(C)]");
            let _ = writeln!(out, "pub struct {} {{", item.name);
            for (field, ty) in &item.fields {
                let _ = writeln!(out, "    pub {field}: {},", rust_type(ty));
            }
            let _ = writeln!(out, "}}\n");
        }
        // rustc adds `.lib` for the import library, `<name>.dll.lib`.
        let _ = writeln!(
            out,
            "#[cfg_attr(windows, link(name = \"{}.dll\"))]",
            self.name
        );
        let _ = writeln!(
            out,
            "#[cfg_attr(not(windows), link(name = \"{}\"))]",
            self.name
        );
        let _ = writeln!(out, "extern \"C\" {{");
        for function in &self.functions {
            let params: Vec<String> = function
                .params
                .iter()
                .enumerate()
                .map(|(at, ty)| format!("arg{at}: {}", rust_type(&c_type(ctxt, *ty))))
                .collect();
            let _ = writeln!(
                out,
                "    pub fn {}({}) -> {};",
                function.symbol,
                params.join(", "),
                rust_type(&c_type(ctxt, function.result))
            );
        }
        let _ = writeln!(out, "}}");
        vec![
            (String::from("Cargo.toml"), toml),
            (String::from("src/lib.rs"), out),
        ]
    }

    /// The Python name of an exported symbol: the package's own prefix and
    /// `shiba_` are dropped, so `app_add` is `add`.
    fn python_name(&self, symbol: &str) -> String {
        let prefixed = format!("{}_", self.name);
        let name = symbol
            .strip_prefix(&prefixed)
            .or_else(|| symbol.strip_prefix("shiba_"))
            .unwrap_or(symbol);
        name.chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect()
    }
}

/// Every `#[repr(c)]` struct `ty` mentions.
fn collect_adts(ctxt: &GlobalCtxt<'_>, ty: Ty, out: &mut Vec<DefId>) {
    match ctxt.tcx().kind(ty) {
        TyKind::Adt(def, _) => {
            if !out.contains(&def) {
                out.push(def);
            }
        }
        TyKind::Ptr(_, inner) => collect_adts(ctxt, inner, out),
        _ => {}
    }
}

/// The C spelling of a signature type.
fn c_type(ctxt: &GlobalCtxt<'_>, ty: Ty) -> String {
    match ctxt.tcx().kind(ty) {
        TyKind::Int(IntTy::I8) => "int8_t".into(),
        TyKind::Int(IntTy::I16) => "int16_t".into(),
        TyKind::Int(IntTy::I32) => "int32_t".into(),
        TyKind::Int(IntTy::I64 | IntTy::Isize) => "int64_t".into(),
        TyKind::Int(IntTy::I128) => "void *".into(),
        TyKind::Uint(UintTy::U8) => "uint8_t".into(),
        TyKind::Uint(UintTy::U16) => "uint16_t".into(),
        TyKind::Uint(UintTy::U32) => "uint32_t".into(),
        TyKind::Uint(UintTy::U64 | UintTy::Usize) => "uint64_t".into(),
        TyKind::Uint(UintTy::U128) => "void *".into(),
        TyKind::Float(FloatTy::F32) => "float".into(),
        TyKind::Float(FloatTy::F64) => "double".into(),
        TyKind::Bool => "bool".into(),
        TyKind::Char => "uint32_t".into(),
        TyKind::Unit => "void".into(),
        TyKind::Ptr(_, inner) => format!("{} *", c_type(ctxt, inner)),
        TyKind::FnPtr(..) => "void *".into(),
        TyKind::Adt(def, _) => ctxt.pkg().def(def).name.to_string(),
        _ => "void *".into(),
    }
}

/// The C spelling of a struct field's type, which HIR still holds.
fn hir_c_type(ctxt: &GlobalCtxt<'_>, ty: &shiba_hir::HirType) -> String {
    match &ty.kind {
        TypeKind::Res(Res::Prim(prim), _) => match prim {
            PrimTy::Int(HirInt::I8) => "int8_t".into(),
            PrimTy::Int(HirInt::I16) => "int16_t".into(),
            PrimTy::Int(HirInt::I32) => "int32_t".into(),
            PrimTy::Int(HirInt::I64 | HirInt::Isize) => "int64_t".into(),
            PrimTy::Int(HirInt::I128) => "void *".into(),
            PrimTy::Uint(HirUint::U8) => "uint8_t".into(),
            PrimTy::Uint(HirUint::U16) => "uint16_t".into(),
            PrimTy::Uint(HirUint::U32) => "uint32_t".into(),
            PrimTy::Uint(HirUint::U64 | HirUint::Usize) => "uint64_t".into(),
            PrimTy::Uint(HirUint::U128) => "void *".into(),
            PrimTy::Float(HirFloat::F32) => "float".into(),
            PrimTy::Float(HirFloat::F64) => "double".into(),
            PrimTy::Bool => "bool".into(),
            PrimTy::Char => "uint32_t".into(),
            PrimTy::Unit | PrimTy::Str | PrimTy::Never => "void *".into(),
        },
        TypeKind::Res(Res::Def(id), _) => ctxt.pkg().def(*id).name.to_string(),
        TypeKind::Ptr(_, inner) => format!("{} *", hir_c_type(ctxt, inner)),
        _ => "void *".into(),
    }
}

/// The `ctypes` type of a C type.
fn py_type(c_type: &str) -> String {
    match c_type {
        "int8_t" => "ctypes.c_int8".into(),
        "int16_t" => "ctypes.c_int16".into(),
        "int32_t" => "ctypes.c_int32".into(),
        "int64_t" => "ctypes.c_int64".into(),
        "uint8_t" => "ctypes.c_uint8".into(),
        "uint16_t" => "ctypes.c_uint16".into(),
        "uint32_t" => "ctypes.c_uint32".into(),
        "uint64_t" => "ctypes.c_uint64".into(),
        "float" => "ctypes.c_float".into(),
        "double" => "ctypes.c_double".into(),
        "bool" => "ctypes.c_bool".into(),
        "void" => "None".into(),
        other if other.ends_with('*') => "ctypes.c_void_p".into(),
        // A struct the module defines a class for.
        other => other.to_string(),
    }
}

/// The Rust spelling of a C type.
fn rust_type(c_type: &str) -> String {
    match c_type {
        "int8_t" => "i8".into(),
        "int16_t" => "i16".into(),
        "int32_t" => "i32".into(),
        "int64_t" => "i64".into(),
        "uint8_t" => "u8".into(),
        "uint16_t" => "u16".into(),
        "uint32_t" => "u32".into(),
        "uint64_t" => "u64".into(),
        "float" => "f32".into(),
        "double" => "f64".into(),
        "bool" => "bool".into(),
        "void" => "()".into(),
        other if other.ends_with('*') => {
            let inner = other.trim_end_matches('*').trim();
            format!("*mut {}", rust_type(inner))
        }
        // A struct the crate declares itself.
        other => other.to_string(),
    }
}

/// A Python string literal for `text`.
fn py_string(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}
