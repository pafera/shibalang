//! C header bindings over libclang (SPEC §8.1).
//!
//! One header becomes one shiba module: functions as `extern "c"`
//! declarations, structs as `#[repr(c)]` types, enums as an `i32` alias with
//! their constants, typedefs as aliases, and object-like `#define`s that hold
//! an integer as constants. A declaration the language cannot express is left
//! out and listed, with the reason, in the generated file.
//!
//! Only declarations the named header itself holds are bound; what it
//! `#include`s is not, so importing `zlib.h` does not drag in `<stdio.h>`.

#![deny(clippy::undocumented_unsafe_blocks)]
#![allow(non_upper_case_globals)]
// The clang-sys API is one flat namespace of `CX…` types and `clang_…` calls.
#![allow(clippy::wildcard_imports)]

mod cx;
mod names;

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fmt;
use std::os::raw::c_uint;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use clang_sys::*;
use names::{Kind, Renamer};

/// Why a header could not be imported at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The sentence a diagnostic shows.
    pub message: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

fn failure(message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
    }
}

/// One declaration the generator could not represent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The C name.
    pub name: String,
    /// Why it was left out.
    pub reason: String,
}

/// The bindings of one header.
#[derive(Debug, Clone)]
pub struct Generated {
    /// The shiba source of the module.
    pub source: String,
    /// The declarations that were left out.
    pub skipped: Vec<Skipped>,
    /// The C++ source of the shims that give a mangled name a C symbol, empty
    /// for a C header.
    pub shims: String,
    /// Every file clang read: the header and what it includes.
    pub inputs: Vec<PathBuf>,
}

/// The language a header is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    C,
    Cpp,
}

impl Lang {
    /// The keyword the `import` declaration uses.
    #[must_use]
    pub fn keyword(self) -> &'static str {
        match self {
            Lang::C => "c",
            Lang::Cpp => "cpp",
        }
    }

    fn clang_language(self) -> &'static str {
        match self {
            Lang::C => "c",
            Lang::Cpp => "c++",
        }
    }

    fn standard(self) -> &'static str {
        match self {
            Lang::C => "-std=c11",
            Lang::Cpp => "-std=c++17",
        }
    }
}

/// Make libclang usable on this thread. It is loaded once and never unloaded:
/// it leaves callbacks that run when a thread exits.
fn load_clang() -> Result<(), Failure> {
    static LOADED: Mutex<Option<Arc<clang_sys::SharedLibrary>>> = Mutex::new(None);
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if loaded.is_none() {
        let library = clang_sys::load_manually().map_err(|why| {
            failure(format!(
                "libclang could not be loaded ({why}); set LIBCLANG_PATH to the directory that holds it"
            ))
        })?;
        *loaded = Some(Arc::new(library));
    }
    clang_sys::set_library(loaded.clone());
    Ok(())
}

/// Generate the bindings of `header`, searching `includes` for its own
/// includes. clang reads it for this system; `windows` is whether the build is for Windows.
pub fn generate(
    header: &Path,
    includes: &[PathBuf],
    lang: Lang,
    windows: bool,
) -> Result<Generated, Failure> {
    load_clang()?;
    let unit = TranslationUnit::parse(header, includes, lang)?;
    unit.check_diagnostics()?;
    let inputs = unit.inclusions();
    let mut generated = Generator::new(&unit, lang, windows).run()?;
    generated.inputs = inputs;
    Ok(generated)
}

// ---- clang's builtin headers ---------------------------------------------

/// The directory of clang's own headers (`<stddef.h>`, `<stdarg.h>`, ...) for
/// the loaded libclang. libclang finds it from its own path, except where it
/// cannot: Arch's (clang 23) resolves it against an empty install dir to the
/// relative `lib/clang/23`, so every header that includes `<stddef.h>` failed
/// with E1016. Passing it as `-resource-dir` is harmless where libclang would
/// have found the same directory anyway.
fn resource_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        // `generate` loaded libclang on this thread before parsing.
        let from_library = clang_sys::get_library().and_then(|library| {
            let path = std::fs::canonicalize(library.path()).ok()?;
            resource_dir_beside(path.parent()?, &cx::clang_version())
        });
        from_library.or_else(resource_dir_from_driver)
    })
    .as_deref()
}

/// `<libdir>/clang/<major>` (or a `<major>.x.y` directory, as older Xcode
/// names it) for a libclang in `libdir` reporting `version`, when it holds
/// `include/stddef.h`.
fn resource_dir_beside(libdir: &Path, version: &str) -> Option<PathBuf> {
    // "clang version 23.1.7", "Apple clang version 15.0.0 (clang-1500.3.9.4)".
    let major = version.split_whitespace().find_map(|word| {
        let head = word.split('.').next()?;
        (word.contains('.') && !head.is_empty() && head.bytes().all(|b| b.is_ascii_digit()))
            .then_some(head)
    })?;
    let root = libdir.join("clang");
    let exact = root.join(major);
    if has_builtin_headers(&exact) {
        return Some(exact);
    }
    let prefix = format!("{major}.");
    let mut versioned: Vec<PathBuf> = std::fs::read_dir(&root)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .map(|entry| entry.path())
        .filter(|dir| has_builtin_headers(dir))
        .collect();
    versioned.sort();
    versioned.pop()
}

/// What the `clang` driver on PATH reports, when it holds the headers.
fn resource_dir_from_driver() -> Option<PathBuf> {
    let output = std::process::Command::new("clang")
        .arg("-print-resource-dir")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let dir = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    has_builtin_headers(&dir).then_some(dir)
}

fn has_builtin_headers(dir: &Path) -> bool {
    dir.join("include").join("stddef.h").is_file()
}

// ---- the translation unit ------------------------------------------------

/// A parsed header.
struct TranslationUnit {
    unit: cx::Unit,
    /// The header as the caller named it, for the generated file's comment.
    header: String,
}

impl TranslationUnit {
    fn parse(header: &Path, includes: &[PathBuf], lang: Lang) -> Result<TranslationUnit, Failure> {
        let path = c_string(&header.to_string_lossy());
        let mut args = vec![
            c_string("-x"),
            c_string(lang.clang_language()),
            c_string(lang.standard()),
        ];
        for dir in includes {
            args.push(c_string(&format!("-I{}", dir.display())));
        }
        if let Some(dir) = resource_dir() {
            args.push(c_string("-resource-dir"));
            args.push(c_string(&dir.to_string_lossy()));
        }
        let Some(unit) = cx::Unit::parse(&path, &args) else {
            return Err(failure(format!(
                "`{}` could not be parsed",
                header.display()
            )));
        };
        Ok(TranslationUnit {
            unit,
            header: header.display().to_string(),
        })
    }

    /// The files the unit read, the header first.
    fn inclusions(&self) -> Vec<PathBuf> {
        let mut list: Vec<PathBuf> = vec![PathBuf::from(&self.header)];
        list.extend(self.unit.inclusions().into_iter().map(PathBuf::from));
        list.sort();
        list.dedup();
        list
    }

    /// The first error clang reported, if any.
    fn check_diagnostics(&self) -> Result<(), Failure> {
        let errors = self.unit.errors();
        match errors.len() {
            0 => Ok(()),
            1 => Err(failure(format!(
                "`{}` could not be parsed: {}",
                self.header, errors[0]
            ))),
            count => Err(failure(format!(
                "`{}` could not be parsed: {} (and {} more errors)",
                self.header,
                errors[0],
                count - 1
            ))),
        }
    }
}

// ---- the model -----------------------------------------------------------

/// One C function to bind.
#[derive(Clone)]
struct Function {
    c_name: String,
    /// The namespace it lives in, spelled `a::b::`, which the shim opens so
    /// that a type the header names unqualified still resolves.
    namespace: String,
    /// The C++ name including its namespace, which the shim calls.
    qualified: String,
    result: CXType,
    params: Vec<Param>,
    variadic: bool,
    /// Whether a C++ method is `const`, so its shiba receiver is `&self`
    /// rather than `&mut self`.
    is_const: bool,
}

/// One C record to bind.
struct Record {
    c_name: String,
    cursor: CXCursor,
    complete: bool,
    /// The name a typedef gave an anonymous record.
    alias: Option<String>,
}

/// One C++ class, bound as an opaque handle.
struct Class {
    c_name: String,
    /// The name including its namespace, which the shims use.
    qualified: String,
    namespace: String,
    /// The public constructors; at most one is bound.
    constructors: Vec<Function>,
    /// The public methods.
    methods: Vec<Function>,
}

/// One parameter of a function.
#[derive(Clone, Copy)]
struct Param {
    /// The type in the header, which a shim repeats.
    written: CXType,
    /// The type that is passed: a pointer for an array or a function.
    ty: CXType,
    /// It is of a method, whose class may have the names in `written`.
    member: bool,
}

/// One C enum to bind.
struct EnumDecl {
    c_name: String,
    cursor: CXCursor,
    constants: Vec<(String, i64)>,
    /// The name a typedef gave an anonymous enum.
    alias: Option<String>,
}

/// One typedef to bind.
struct Typedef {
    c_name: String,
    underlying: CXType,
    /// The record or enum this typedef names, when it names one.
    target: Option<String>,
}

/// One `#define` that holds an integer.
struct Macro {
    c_name: String,
    value: i64,
}

/// Walks one translation unit and writes the module.
struct Generator<'a> {
    unit: &'a TranslationUnit,
    lang: Lang,
    windows: bool,
    renamer: Renamer,
    functions: Vec<Function>,
    classes: Vec<Class>,
    records: Vec<Record>,
    enums: Vec<EnumDecl>,
    typedefs: Vec<Typedef>,
    macros: Vec<Macro>,
    skipped: Vec<Skipped>,
    /// The C++ shims, one per bound function.
    shims: String,
    /// The qualified names already bound, so an overload is skipped rather
    /// than reported as a clash.
    seen: HashSet<String>,
    /// The shiba name of each record, by its clang USR.
    record_names: HashMap<String, String>,
    /// The place in `records` of each struct, by its clang USR.
    record_at: HashMap<String, usize>,
    /// Why the fields of a record are left out, by its clang USR. A pointer to one is good;
    /// what holds one by value is left out as well.
    left_out: HashMap<String, String>,
    /// The shiba name of each enum, by its clang USR.
    enum_names: HashMap<String, String>,
    /// The shiba name of each typedef, by its C name.
    typedef_names: HashMap<String, String>,
}

impl<'a> Generator<'a> {
    fn new(unit: &'a TranslationUnit, lang: Lang, windows: bool) -> Generator<'a> {
        Generator {
            unit,
            lang,
            windows,
            renamer: Renamer::new(),
            functions: Vec::new(),
            classes: Vec::new(),
            records: Vec::new(),
            enums: Vec::new(),
            typedefs: Vec::new(),
            macros: Vec::new(),
            skipped: Vec::new(),
            shims: String::new(),
            seen: HashSet::new(),
            record_names: HashMap::new(),
            record_at: HashMap::new(),
            left_out: HashMap::new(),
            enum_names: HashMap::new(),
            typedef_names: HashMap::new(),
        }
    }

    fn run(mut self) -> Result<Generated, Failure> {
        self.collect();
        self.assign_names()?;
        let source = self.emit()?;
        if self.lang == Lang::Cpp && !self.shims.is_empty() {
            let mut head = format!("#include \"{}\"\n", self.unit.header);
            if self.shims.contains("::shiba_cpp_") {
                head.push_str(CPP_HELPERS);
            }
            self.shims.insert_str(0, &head);
        }
        Ok(Generated {
            source,
            skipped: self.skipped,
            shims: self.shims,
            inputs: Vec::new(),
        })
    }

    // ---- reading the header ---------------------------------------------

    fn collect(&mut self) {
        self.collect_scope(self.unit.unit.root(), "");
    }

    /// Read the declarations of one scope, prefixing a nested namespace's
    /// names with its path.
    fn collect_scope(&mut self, scope: CXCursor, namespace: &str) {
        for cursor in cx::children(scope) {
            if !self.in_header(cursor) {
                continue;
            }
            match cx::cursor_kind(cursor) {
                CXCursor_Namespace => {
                    let nested = format!("{namespace}{}::", cx::cursor_name(cursor));
                    self.collect_scope(cursor, &nested);
                }
                CXCursor_FunctionDecl => self.read_function(cursor, namespace),
                CXCursor_ClassDecl => self.read_class(cursor, namespace),
                CXCursor_StructDecl => self.read_record(cursor),
                CXCursor_UnionDecl => {
                    self.skip(cx::cursor_name(cursor), "a union has no shiba layout");
                }
                CXCursor_EnumDecl => self.read_enum(cursor),
                CXCursor_TypedefDecl => self.read_typedef(cursor),
                CXCursor_MacroDefinition => self.read_macro(cursor),
                CXCursor_FunctionTemplate | CXCursor_ClassTemplate => {
                    self.skip(
                        cx::cursor_name(cursor),
                        "a template is not instantiated in v0.2",
                    );
                }
                _ => {}
            }
        }
    }

    /// Whether `cursor` is declared by the header itself, not by what it
    /// includes.
    fn in_header(&self, cursor: CXCursor) -> bool {
        let location = cx::cursor_location(cursor);
        let file = cx::expansion_file(location);
        if file.is_null() {
            return false;
        }
        same_file(&cx::file_name(file), &self.unit.header)
    }

    fn read_function(&mut self, cursor: CXCursor, namespace: &str) {
        let function = self.function_of(cursor, namespace);
        self.functions.push(function);
    }

    /// The model of one callable declaration.
    fn function_of(&self, cursor: CXCursor, namespace: &str) -> Function {
        let mut params = Vec::new();
        let count = cx::num_arguments(cursor);
        let function = cx::canonical_type(cx::cursor_type(cursor));
        let member = matches!(
            cx::cursor_kind(cursor),
            CXCursor_Constructor | CXCursor_CXXMethod
        );
        for at in 0..count.max(0) {
            let written = cx::cursor_type(cx::argument(cursor, at as c_uint));
            // `int p[4]` and `int f(int)` are pointers. libclang gives them as written, but for
            // the canonical type of the function.
            let ty = match cx::canonical_type(written).kind {
                CXType_ConstantArray
                | CXType_IncompleteArray
                | CXType_VariableArray
                | CXType_DependentSizedArray
                | CXType_FunctionProto
                | CXType_FunctionNoProto => cx::arg_type(function, at as c_uint),
                _ => written,
            };
            params.push(Param {
                written,
                ty,
                member,
            });
        }
        let name = cx::cursor_name(cursor);
        Function {
            qualified: format!("{namespace}{name}"),
            namespace: namespace.to_string(),
            c_name: name,
            result: cx::cursor_result_type(cursor),
            params,
            variadic: cx::is_variadic(cursor),
            is_const: true,
        }
    }

    fn read_class(&mut self, cursor: CXCursor, namespace: &str) {
        let c_name = cx::cursor_name(cursor);
        let mut constructors = Vec::new();
        let mut methods = Vec::new();
        for child in cx::children(cursor) {
            if !self.in_header(child) {
                continue;
            }
            if cx::access_specifier(child) != CX_CXXPublic {
                continue;
            }
            match cx::cursor_kind(child) {
                CXCursor_Constructor => constructors.push(self.function_of(child, namespace)),
                CXCursor_CXXMethod => {
                    // A static method has no receiver, so its shim is a free
                    // function's; a pure virtual one has no body to call.
                    if cx::is_static(child) {
                        continue;
                    }
                    if cx::is_pure_virtual(child) {
                        self.skip(cx::cursor_name(child), "a pure virtual method has no body");
                        continue;
                    }
                    methods.push(self.function_of(child, namespace));
                    let at = methods.len() - 1;
                    methods[at].is_const = cx::is_const_method(child);
                }
                _ => {}
            }
        }
        self.classes.push(Class {
            qualified: format!("{namespace}{c_name}"),
            namespace: namespace.to_string(),
            c_name,
            constructors,
            methods,
        });
    }

    /// One record for each struct, however often the header declares it.
    fn read_record(&mut self, cursor: CXCursor) {
        let complete = cx::is_definition(cursor);
        let usr = cx::cursor_usr(cursor);
        if let Some(at) = self.record_at.get(&usr) {
            if complete {
                self.records[*at].cursor = cursor;
                self.records[*at].complete = true;
            }
            return;
        }
        self.record_at.insert(usr, self.records.len());
        self.records.push(Record {
            c_name: cx::cursor_name(cursor),
            cursor,
            complete,
            alias: None,
        });
    }

    fn read_enum(&mut self, cursor: CXCursor) {
        let mut constants = Vec::new();
        for child in cx::children(cursor) {
            if cx::cursor_kind(child) != CXCursor_EnumConstantDecl {
                continue;
            }
            constants.push((cx::cursor_name(child), cx::enum_value(child)));
        }
        self.enums.push(EnumDecl {
            c_name: cx::cursor_name(cursor),
            cursor,
            constants,
            alias: None,
        });
    }

    fn read_typedef(&mut self, cursor: CXCursor) {
        let underlying = cx::typedef_underlying(cursor);
        let canonical = cx::canonical_type(underlying);
        // The declaration the canonical type names, which is how a typedef of
        // an anonymous struct finds the record it names.
        let declaration = cx::type_declaration(canonical);
        let target = match cx::cursor_kind(declaration) {
            CXCursor_StructDecl | CXCursor_EnumDecl => {
                let usr = cx::cursor_usr(declaration);
                (!usr.is_empty()).then_some(usr)
            }
            _ => None,
        };
        self.typedefs.push(Typedef {
            c_name: cx::cursor_name(cursor),
            underlying,
            target,
        });
    }

    fn read_macro(&mut self, cursor: CXCursor) {
        if cx::is_function_like_macro(cursor) {
            return;
        }
        let Some(value) = self.macro_value(cursor) else {
            return;
        };
        self.macros.push(Macro {
            c_name: cx::cursor_name(cursor),
            value,
        });
    }

    /// The integer a `#define` stands for, when it is one.
    fn macro_value(&self, cursor: CXCursor) -> Option<i64> {
        let range = cx::cursor_extent(cursor);
        let spellings = self.unit.unit.token_spellings(range)?;
        // The first token is the macro's own name.
        let rest = spellings.get(1..)?;
        match rest {
            [value] => parse_integer(value),
            [sign, value] if sign == "-" => parse_integer(value).map(|value| -value),
            _ => None,
        }
    }

    // ---- naming ----------------------------------------------------------

    fn assign_names(&mut self) -> Result<(), Failure> {
        // A typedef names the anonymous record or enum it points at, which is
        // how `typedef struct { … } Point;` gets a type.
        let typedefs: Vec<(String, Option<String>)> = self
            .typedefs
            .iter()
            .map(|typedef| (typedef.c_name.clone(), typedef.target.clone()))
            .collect();
        let record_usrs: Vec<String> = self.records.iter().map(record_usr).collect();
        let enum_usrs: Vec<String> = self.enums.iter().map(enum_usr).collect();
        for (c_name, target) in &typedefs {
            let Some(usr) = target else { continue };
            // `typedef _GoString_ GoString;` names the type it aliases: the
            // alias and the type would be one shiba name, so the alias is
            // dropped rather than reported as a clash.
            let candidate = names::candidate(c_name, Kind::Type);
            let aliased = self
                .record_names
                .get(usr)
                .or_else(|| self.enum_names.get(usr))
                .cloned();
            if aliased.as_deref() == Some(candidate.as_str()) {
                self.typedef_names.insert(c_name.clone(), candidate);
                continue;
            }
            let name = self.renamer.name(c_name, Kind::Type).map_err(failure)?;
            self.typedef_names.insert(c_name.clone(), name.clone());
            if let Some(at) = record_usrs.iter().position(|record| record == usr) {
                self.records[at].alias = Some(name.clone());
                self.record_names.insert(usr.clone(), name);
                continue;
            }
            if let Some(at) = enum_usrs.iter().position(|decl| decl == usr) {
                self.enums[at].alias = Some(name.clone());
                self.enum_names.insert(usr.clone(), name);
            }
        }
        for (at, usr) in record_usrs.iter().enumerate() {
            if self.record_names.contains_key(usr) {
                continue;
            }
            let c_name = self.records[at].c_name.clone();
            let name = self.renamer.name(&c_name, Kind::Type).map_err(failure)?;
            self.record_names.insert(usr.clone(), name);
        }
        for (at, usr) in enum_usrs.iter().enumerate() {
            if self.enum_names.contains_key(usr) {
                continue;
            }
            let c_name = self.enums[at].c_name.clone();
            let name = self.renamer.name(&c_name, Kind::Type).map_err(failure)?;
            self.enum_names.insert(usr.clone(), name);
        }
        for (c_name, target) in &typedefs {
            if self.typedef_names.contains_key(c_name) {
                continue;
            }
            // `typedef _GoString_ GoString;` names the type it aliases: the
            // alias and the type would be one shiba name, so the alias is
            // dropped rather than reported as a clash.
            let candidate = names::candidate(c_name, Kind::Type);
            let aliased = target
                .as_ref()
                .and_then(|usr| {
                    self.record_names
                        .get(usr)
                        .or_else(|| self.enum_names.get(usr))
                })
                .cloned();
            if aliased.as_deref() == Some(candidate.as_str()) {
                self.typedef_names.insert(c_name.clone(), candidate);
                continue;
            }
            let name = self.renamer.name(c_name, Kind::Type).map_err(failure)?;
            self.typedef_names.insert(c_name.clone(), name);
        }
        Ok(())
    }

    // ---- writing the module ---------------------------------------------

    fn emit(&mut self) -> Result<String, Failure> {
        // The declarations are written first: a skip is discovered while
        // emitting, and the header comment lists them.
        let mut body = String::new();
        self.leave_out_records();
        for at in 0..self.records.len() {
            self.emit_record(at, &mut body);
        }
        for at in 0..self.enums.len() {
            self.emit_enum(at, &mut body);
        }
        for at in 0..self.typedefs.len() {
            self.emit_typedef(at, &mut body);
        }
        for at in 0..self.macros.len() {
            self.emit_macro(at, &mut body);
        }
        let mut functions = String::new();
        for at in 0..self.classes.len() {
            self.emit_class(at, &mut body, &mut functions);
        }
        for at in 0..self.functions.len() {
            self.emit_function(at, &mut functions);
        }
        if !functions.is_empty() {
            body.push_str("pub extern \"c\" {\n");
            body.push_str(&functions);
            body.push_str("}\n");
        }
        let mut out = String::new();
        out.push_str(&format!(
            "// Generated by shibac from `{}`; do not edit.\n",
            self.unit.header
        ));
        if !self.skipped.is_empty() {
            out.push_str("//\n");
            for skip in &self.skipped {
                out.push_str(&format!("// Skipped `{}`: {}.\n", skip.name, skip.reason));
            }
        }
        out.push_str(&body);
        Ok(out)
    }

    /// Find the records that shiba cannot hold, and those that need one of them.
    fn leave_out_records(&mut self) {
        let mut order: Vec<usize> = (0..self.records.len()).collect();
        loop {
            let before = self.left_out.len();
            for &at in &order {
                let usr = record_usr(&self.records[at]);
                if self.records[at].complete && !self.left_out.contains_key(&usr) {
                    if let Err(why) = self.record_fields(at) {
                        self.left_out.insert(usr, why);
                    }
                }
            }
            if self.left_out.len() == before {
                return;
            }
            // A chain of structs is mostly in one direction or the other.
            order.reverse();
        }
    }

    /// The fields of a record as shiba writes them, or why it cannot.
    fn record_fields(&mut self, at: usize) -> Result<Vec<String>, String> {
        let mut fields = Vec::new();
        for child in cx::children(self.records[at].cursor) {
            if cx::cursor_kind(child) != CXCursor_FieldDecl {
                continue;
            }
            if cx::is_bit_field(child) {
                return Err("a bitfield has no shiba layout".to_string());
            }
            let name = cx::cursor_name(child);
            let Ok(ty) = self.type_name(cx::cursor_type(child)) else {
                return Err(format!("the field `{name}` has a type shiba cannot hold"));
            };
            let name = self.renamer.name(&name, Kind::Field)?;
            fields.push(format!("    pub {name}: {ty}"));
        }
        Ok(fields)
    }

    fn emit_record(&mut self, at: usize, out: &mut String) {
        let c_name = self.records[at].c_name.clone();
        let usr = record_usr(&self.records[at]);
        let Some(name) = self.record_names.get(&usr).cloned() else {
            return;
        };
        if !self.records[at].complete {
            out.push_str(&format!(
                "/// `{c_name}` is declared but not defined in the header.\npub struct {name}\n\n"
            ));
            return;
        }
        if let Some(why) = self.left_out.get(&usr).cloned() {
            out.push_str(&format!(
                "/// `{c_name}` has fields that shiba cannot hold.\npub struct {name}\n\n"
            ));
            self.skip(c_name, &why);
            return;
        }
        let Ok(fields) = self.record_fields(at) else {
            return;
        };
        if fields.is_empty() {
            out.push_str(&format!(
                "/// `{c_name}` has no fields.\npub struct {name}\n\n"
            ));
            return;
        }
        out.push_str(&format!(
            "/// `{c_name}`.\n#[repr(c)]\npub struct {name} {{\n"
        ));
        for field in fields {
            out.push_str(&field);
            out.push('\n');
        }
        out.push_str("}\n\n");
    }

    fn emit_enum(&mut self, at: usize, out: &mut String) {
        let c_name = self.enums[at].c_name.clone();
        let usr = enum_usr(&self.enums[at]);
        let Some(name) = self.enum_names.get(&usr).cloned() else {
            return;
        };
        let constants = self.enums[at].constants.clone();
        let mut lines = String::new();
        for (constant, value) in constants {
            let constant_name = match self.renamer.name(&constant, Kind::Const) {
                Ok(constant_name) => constant_name,
                Err(why) => {
                    self.skip(c_name, &why);
                    return;
                }
            };
            lines.push_str(&format!("pub const {constant_name}: {name} = {value}\n\n"));
        }
        let header = if c_name.is_empty() {
            "/// The constants of an anonymous C enum.\n".to_string()
        } else {
            format!("/// `{c_name}`: the constants of a C enum.\n")
        };
        out.push_str(&format!("{header}pub type {name} = i32\n\n"));
        out.push_str(&lines);
    }

    fn emit_typedef(&mut self, at: usize, out: &mut String) {
        let c_name = self.typedefs[at].c_name.clone();
        let Some(name) = self.typedef_names.get(&c_name).cloned() else {
            return;
        };
        // `typedef struct Point Point;` needs no alias: the record has the name.
        if let Some(usr) = &self.typedefs[at].target {
            if self.record_names.get(usr) == Some(&name) || self.enum_names.get(usr) == Some(&name)
            {
                return;
            }
        }
        let underlying = self.typedefs[at].underlying;
        let opaque = self.opaque_record(underlying);
        let Some(ty) = opaque.or_else(|| self.type_name(underlying).ok()) else {
            self.skip(c_name, "its type has no shiba form");
            return;
        };
        if ty == name {
            return;
        }
        out.push_str(&format!("/// `{c_name}`.\npub type {name} = {ty}\n\n"));
    }

    fn emit_macro(&mut self, at: usize, out: &mut String) {
        let c_name = self.macros[at].c_name.clone();
        let name = match self.renamer.name(&c_name, Kind::Const) {
            Ok(name) => name,
            Err(why) => {
                self.skip(c_name, &why);
                return;
            }
        };
        let value = self.macros[at].value;
        out.push_str(&format!(
            "/// `#define {c_name} {value}`.\npub const {name}: i64 = {value}\n\n"
        ));
    }

    fn emit_function(&mut self, at: usize, out: &mut String) {
        let c_name = self.functions[at].c_name.clone();
        let qualified = self.functions[at].qualified.clone();
        if self.lang == Lang::Cpp && !self.seen.insert(qualified.clone()) {
            self.skip(qualified, "an overloaded function has no single signature");
            return;
        }
        let result_type = self.functions[at].result;
        let params_types: Vec<CXType> = (self.functions[at].params.iter())
            .map(|param| param.ty)
            .collect();
        if self.functions[at].variadic {
            self.skip(c_name, "a variadic function cannot be called from shiba");
            return;
        }
        if self.by_value_record(result_type) {
            self.skip(
                c_name,
                "a struct returned by value has no ABI match; return a pointer instead",
            );
            return;
        }
        let Ok(result) = self.type_name(result_type) else {
            self.skip(c_name, "its result type has no shiba form");
            return;
        };
        let mut params = Vec::new();
        for (index, ty) in params_types.iter().enumerate() {
            if self.by_value_record(params_types[index]) {
                self.skip(
                    c_name,
                    "a struct passed by value has no ABI match; pass a pointer instead",
                );
                return;
            }
            let Ok(ty) = self.type_name(*ty) else {
                self.skip(c_name, "a parameter's type has no shiba form");
                return;
            };
            params.push(format!("arg{index}: {ty}"));
        }
        let name = match self.renamer.name(&c_name, Kind::Fn) {
            Ok(name) => name,
            Err(why) => {
                self.skip(c_name, &why);
                return;
            }
        };
        // A C++ function has a mangled symbol, so a shim gives it a C one.
        let symbol = if self.lang == Lang::Cpp {
            let shim = format!("shiba_cpp_{at}");
            let source = self.shim_source(at, &shim);
            self.shims.push_str(&source);
            shim
        } else {
            c_name.clone()
        };
        if name != symbol {
            out.push_str(&format!("    #[export(name = \"{symbol}\")]\n"));
        }
        let head = if result == "()" {
            String::new()
        } else {
            format!(" -> {result}")
        };
        out.push_str(&format!("    fn {name}({}){head}\n", params.join(", ")));
    }

    /// A C++ class becomes an opaque handle: `new`, its public methods and a
    /// `Drop` that deletes it.
    fn emit_class(&mut self, at: usize, out: &mut String, externs: &mut String) {
        let c_name = self.classes[at].c_name.clone();
        let qualified = self.classes[at].qualified.clone();
        let namespace = self.classes[at].namespace.clone();
        let name = match self.renamer.name(&c_name, Kind::Type) {
            Ok(name) => name,
            Err(why) => {
                self.skip(c_name, &why);
                return;
            }
        };
        // The constructor to bind: the first public one with a shiba
        // signature, or none when the class declares none and `new Foo()` is
        // the only way to make one.
        let mut constructor = None;
        for function in self.classes[at].constructors.clone() {
            if function.variadic || self.shiba_params(&function).is_none() {
                self.skip(function.c_name, "its parameter types have no shiba form");
                continue;
            }
            constructor = Some(function);
            break;
        }
        let ctor_params = constructor.as_ref().map_or_else(Vec::new, |function| {
            self.shiba_params(function).unwrap_or_default()
        });
        let mut ctor_args = String::new();
        let mut ctor_shiba = String::new();
        for (param, ty) in &ctor_params {
            ctor_args.push_str(&format!(", {param}"));
            ctor_shiba.push_str(&format!(", {param}: {ty}"));
        }
        // The shim's own signature needs the C++ spelling of each parameter.
        let mut ctor_cpp_decl = String::new();
        if let Some(function) = &constructor {
            for (index, param) in function.params.iter().enumerate() {
                let spelling = cpp_param(param);
                ctor_cpp_decl.push_str(&format!(", {spelling} arg{index}"));
            }
        }
        let new_shim = format!("shiba_cpp_new_{at}");
        externs.push_str(&format!(
            "    #[export(name = \"{new_shim}\")]\n    fn {new_shim}({}) -> *mut u8\n",
            ctor_shiba.trim_start_matches(", ")
        ));
        let drop_shim = format!("shiba_cpp_drop_{at}");
        externs.push_str(&format!(
            "    #[export(name = \"{drop_shim}\")]\n    fn {drop_shim}(pointer: *mut u8)\n"
        ));
        let mut body = String::new();
        let mut bound: Vec<(String, Function)> = Vec::new();
        for (index, function) in self.classes[at].methods.clone().into_iter().enumerate() {
            let Some(params) = self.shiba_params(&function) else {
                self.skip(function.c_name, "its parameter types have no shiba form");
                continue;
            };
            let Some(result) = self.shiba_result(&function) else {
                self.skip(function.c_name, "its result type has no shiba form");
                continue;
            };
            let Ok(method) = self.renamer.name(&function.c_name, Kind::Fn) else {
                self.skip(function.c_name, "its name is not a shiba name");
                continue;
            };
            let shim = format!("shiba_cpp_m{at}_{index}");
            let mut args = String::new();
            let mut shiba_params = String::new();
            for (param, ty) in &params {
                args.push_str(&format!(", {param}"));
                shiba_params.push_str(&format!(", {param}: {ty}"));
            }
            let head = if result == "()" {
                String::new()
            } else {
                format!(" -> {result}")
            };
            externs.push_str(&format!(
                "    #[export(name = \"{shim}\")]\n    fn {shim}(pointer: *mut u8{shiba_params}){head}\n"
            ));
            let call = format!("{shim}(self.pointer{args})");
            let statement = if result == "()" {
                format!("        unsafe {{ {call} }}\n")
            } else {
                format!("        return unsafe {{ {call} }}\n")
            };
            let receiver = if function.is_const {
                "&self"
            } else {
                "&mut self"
            };
            body.push_str(&format!(
                "    /// Call `{}`'s `{}`.\n    pub fn {method}({receiver}{shiba_params}){head} {{\n{statement}    }}\n",
                c_name, function.c_name
            ));
            bound.push((shim, function));
        }
        out.push_str(&format!(
            "/// `{c_name}` is an opaque C++ handle; `{name}::new` allocates it.\npub struct {name} {{ pointer: *mut u8 }}\n\nimpl {name} {{\n    /// Allocate a `{c_name}`.\n    pub fn new({}) -> {name} {{\n        return {name} {{ pointer: unsafe {{ {new_shim}({}) }} }}\n    }}\n{body}}}\n\nimpl Drop for {name} {{\n    fn drop(&mut self) {{\n        unsafe {{ {drop_shim}(self.pointer) }}\n    }}\n}}\n\n",
            ctor_shiba.trim_start_matches(", "),
            ctor_args.trim_start_matches(", ")
        ));
        // The shims: allocate, dispatch each method, delete.
        let mut shims = String::new();
        let new_body = format!("new {qualified}({})", ctor_args.trim_start_matches(", "));
        shims.push_str(&format!(
            "extern \"C\" void* {new_shim}({}) {{ return {new_body}; }}\n",
            ctor_cpp_decl.trim_start_matches(", ")
        ));
        for (shim, function) in bound {
            let result = cpp_type(function.result);
            let mut decl = String::new();
            let mut args = String::new();
            for (at, param) in function.params.iter().enumerate() {
                decl.push_str(&format!(", {} arg{at}", cpp_param(param)));
                args.push_str(&format!(", arg{at}"));
            }
            let call = format!(
                "static_cast<{qualified}*>(self)->{}({})",
                function.c_name,
                args.trim_start_matches(", ")
            );
            let statement = if result == "void" {
                format!("{call};")
            } else {
                format!("return {call};")
            };
            shims.push_str(&format!(
                "extern \"C\" {result} {shim}(void* self{decl}) {{ {statement} }}\n"
            ));
        }
        shims.push_str(&format!(
            "extern \"C\" void {drop_shim}(void* self) {{ delete static_cast<{qualified}*>(self); }}\n"
        ));
        let namespace = namespace.trim_end_matches("::");
        if namespace.is_empty() {
            self.shims.push_str(&shims);
        } else {
            self.shims
                .push_str(&format!("namespace {namespace} {{\n{shims}}}\n"));
        }
    }

    /// The shiba parameters of `function`, or `None` when one has no form.
    fn shiba_params(&self, function: &Function) -> Option<Vec<(String, String)>> {
        let mut params = Vec::new();
        for (index, Param { ty, .. }) in function.params.iter().enumerate() {
            if self.by_value_record(*ty) {
                return None;
            }
            let name = self.type_name(*ty).ok()?;
            cpp_adjusted(&function.params[index])?;
            params.push((format!("arg{index}"), name));
        }
        Some(params)
    }

    /// The shiba return type of `function`, or `None` when it has no form.
    fn shiba_result(&self, function: &Function) -> Option<String> {
        if self.by_value_record(function.result) {
            return None;
        }
        self.type_name(function.result).ok()
    }

    /// The C++ shim that gives `functions[at]` a C symbol.
    fn shim_source(&self, at: usize, shim: &str) -> String {
        let function = &self.functions[at];
        let result = cpp_type(function.result);
        let mut params = Vec::new();
        let mut args = Vec::new();
        for (index, param) in function.params.iter().enumerate() {
            params.push(format!("{} arg{index}", cpp_param(param)));
            args.push(format!("arg{index}"));
        }
        let call = format!("{}({})", function.qualified, args.join(", "));
        let body = if result == "void" {
            format!("{call};")
        } else {
            format!("return {call};")
        };
        let shim = format!(
            "extern \"C\" {result} {shim}({}) {{ {body} }}\n",
            params.join(", ")
        );
        // Inside the function's own namespace, a type the header spells
        // without its namespace still resolves; `extern "C"` keeps the symbol.
        let namespace = function.namespace.trim_end_matches("::");
        if namespace.is_empty() {
            return shim;
        }
        format!("namespace {namespace} {{\n{shim}}}\n")
    }

    fn skip(&mut self, name: String, reason: &str) {
        if name.is_empty() {
            return;
        }
        self.skipped.push(Skipped {
            name,
            reason: reason.to_string(),
        });
    }

    // ---- types -----------------------------------------------------------

    /// Whether `ty` is a struct that would cross the boundary by value, which
    /// shiba's aggregate ABI does not match C's for.
    fn by_value_record(&self, ty: CXType) -> bool {
        cx::canonical_type(ty).kind == CXType_Record
    }

    /// The name of the struct `ty` whose fields are left out.
    fn opaque_record(&self, ty: CXType) -> Option<String> {
        let canonical = cx::canonical_type(ty);
        if canonical.kind != CXType_Record {
            return None;
        }
        let usr = cx::cursor_usr(cx::type_declaration(canonical));
        self.left_out.get(&usr)?;
        self.record_names.get(&usr).cloned()
    }

    fn type_name(&self, ty: CXType) -> Result<String, String> {
        let canonical = cx::canonical_type(ty);
        let kind = canonical.kind;
        let scalar = match kind {
            CXType_Bool => Some("bool"),
            CXType_Char_S | CXType_SChar => Some("i8"),
            CXType_Char_U | CXType_UChar => Some("u8"),
            CXType_Short => Some("i16"),
            CXType_UShort => Some("u16"),
            CXType_Int => Some("i32"),
            CXType_UInt => Some("u32"),
            // 32 bits on Windows. clang of another system has 64, and its `size_t` is one.
            CXType_Long if self.windows && cx::size_of(canonical) == 4 => Some("i32"),
            CXType_ULong if self.windows && cx::size_of(canonical) == 4 => Some("u32"),
            CXType_Long | CXType_LongLong => Some("i64"),
            CXType_ULong | CXType_ULongLong => Some("u64"),
            CXType_Float => Some("f32"),
            CXType_Double => Some("f64"),
            _ => None,
        };
        if let Some(scalar) = scalar {
            return Ok(scalar.to_string());
        }
        match kind {
            CXType_Void => Ok("()".to_string()),
            CXType_Pointer => {
                let pointee = cx::pointee_type(canonical);
                let inner_kind = cx::canonical_type(pointee).kind;
                // A C function pointer is a pointer to a function, which a
                // shiba `fn` type already is: passing it on needs no `*mut`.
                if inner_kind == CXType_FunctionProto {
                    return self.type_name(pointee);
                }
                let shared = cx::is_const_qualified(pointee);
                let opaque = self.opaque_record(pointee);
                // SPEC §8.1: `const char *` is `*const u8`, and `void *` too.
                let inner = match inner_kind {
                    CXType_Void | CXType_Char_S | CXType_Char_U | CXType_SChar | CXType_UChar => {
                        "u8".to_string()
                    }
                    _ if opaque.is_some() => opaque.unwrap_or_default(),
                    _ => self.type_name(pointee)?,
                };
                Ok(format!("*{} {inner}", if shared { "const" } else { "mut" }))
            }
            CXType_Record | CXType_Enum => {
                let decl = cx::type_declaration(canonical);
                let usr = cx::cursor_usr(decl);
                if let Some(why) = self.left_out.get(&usr) {
                    return Err(why.clone());
                }
                let names = if kind == CXType_Record {
                    &self.record_names
                } else {
                    &self.enum_names
                };
                names.get(&usr).cloned().ok_or_else(|| {
                    format!("`{}` is not declared in the header", cx::cursor_name(decl))
                })
            }
            CXType_ConstantArray => {
                let element = cx::array_element(canonical);
                let count = cx::array_size(canonical);
                Ok(format!("[{}; {count}]", self.type_name(element)?))
            }
            CXType_FunctionProto => {
                let result = cx::result_type(canonical);
                let count = cx::num_arg_types(canonical);
                let mut params = Vec::new();
                for at in 0..count.max(0) {
                    let param = cx::arg_type(canonical, at as c_uint);
                    params.push(self.type_name(param)?);
                }
                let result = self.type_name(result)?;
                let head = if result == "()" {
                    String::new()
                } else {
                    format!(" -> {result}")
                };
                Ok(format!("fn({}){head}", params.join(", ")))
            }
            other => Err(format!(
                "the C type `{}` is not supported",
                cx::type_kind_spelling(other)
            )),
        }
    }
}

/// Names a type whose spelling goes around a name, `int (*)[2]`, and the element of an array.
const CPP_HELPERS: &str = "\
template <class T> struct shiba_cpp_type { typedef T type; };
template <class T> struct shiba_cpp_element;
template <class T> struct shiba_cpp_element<T[]> { typedef T type; };
template <class T, __SIZE_TYPE__ N> struct shiba_cpp_element<T[N]> { typedef T type; };
";

/// `ty` as a shim writes it before a name. The space keeps `<::` from being a digraph.
fn cpp_type(ty: CXType) -> String {
    let spelling = cx::type_spelling(ty);
    if spelling.contains("(*") {
        format!("::shiba_cpp_type< {spelling} >::type")
    } else {
        spelling
    }
}

/// The type of `param` in a shim, before its name.
fn cpp_param(param: &Param) -> String {
    cpp_adjusted(param).unwrap_or_else(|| cpp_type(param.written))
}

/// [`cpp_param`] of an array or a function; the type as written of any other. `None` in a
/// method for a type that has no name outside of its class.
fn cpp_adjusted(param: &Param) -> Option<String> {
    let spelling = cx::type_spelling(param.written);
    let helper = match cx::canonical_type(param.written).kind {
        CXType_ConstantArray | CXType_IncompleteArray => "element",
        CXType_FunctionProto => "type",
        _ => return Some(cpp_type(param.written)),
    };
    let written = (!param.member).then(|| format!("::shiba_cpp_{helper}< {spelling} >::type *"));
    cpp_name(param.ty).or(written)
}

/// `ty` in full, as it is known in every scope, or `None` for a type with more to it than
/// names, pointers, arrays and plain functions.
fn cpp_name(ty: CXType) -> Option<String> {
    let mut ty = cx::canonical_type(ty);
    let (mut constant, mut volatile) = (false, false);
    let mut sizes = String::new();
    // clang says `const` of an array, not of its element.
    loop {
        constant |= cx::is_const_qualified(ty);
        volatile |= cx::is_volatile_qualified(ty);
        if ty.kind != CXType_ConstantArray {
            break;
        }
        sizes.push_str(&format!("[{}]", cx::array_size(ty)));
        ty = cx::array_element(ty);
    }
    let spelling = cx::type_spelling(ty);
    let name = match ty.kind {
        CXType_Void..=CXType_LongDouble => {
            let plain = spelling.trim_start_matches("const ");
            plain.trim_start_matches("volatile ").to_string()
        }
        CXType_Record | CXType_Enum => {
            let decl = cx::type_declaration(ty);
            let name = cx::type_spelling(cx::cursor_type(decl));
            let name = name.replace("(anonymous namespace)::", "");
            if name.contains('(') {
                return None;
            }
            // With its tag, no function or variable of the same name hides it. A type that only
            // a typedef names has none, which its USR tells: `@SA@`.
            let usr = cx::cursor_usr(decl);
            let untagged = ["@SA@", "@EA@", "@UA@"]
                .iter()
                .any(|mark| usr.contains(mark));
            let tag = match cx::cursor_kind(decl) {
                _ if untagged => "",
                CXCursor_EnumDecl => "enum ",
                CXCursor_UnionDecl => "union ",
                CXCursor_ClassDecl => "class ",
                _ => "struct ",
            };
            format!("{tag}::{name}")
        }
        CXType_Pointer if !spelling.ends_with("restrict") => {
            format!("{} *", cpp_name(cx::pointee_type(ty))?)
        }
        CXType_FunctionProto
            if !["...", "noexcept", "__attribute__"]
                .iter()
                .any(|more| spelling.contains(more)) =>
        {
            let params: Option<Vec<String>> = (0..cx::num_arg_types(ty).max(0))
                .map(|at| cpp_name(cx::arg_type(ty, at as c_uint)))
                .collect();
            let result = cpp_name(cx::result_type(ty))?;
            format!(
                "::shiba_cpp_type< {result} ({}) >::type",
                params?.join(", ")
            )
        }
        _ => return None,
    };
    // After the name, where they also fit a pointer.
    let constant = if constant { " const" } else { "" };
    let volatile = if volatile { " volatile" } else { "" };
    let name = format!("{name}{constant}{volatile}");
    if sizes.is_empty() {
        return Some(name);
    }
    Some(format!("::shiba_cpp_type< {name}{sizes} >::type"))
}

fn record_usr(record: &Record) -> String {
    cx::cursor_usr(record.cursor)
}

fn enum_usr(decl: &EnumDecl) -> String {
    cx::cursor_usr(decl.cursor)
}

// ---- clang helpers -------------------------------------------------------

fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', " ")).unwrap_or_default()
}

/// Whether two paths name the same file, comparing them as written when
/// either cannot be resolved.
fn same_file(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// The value of an integer literal, with C's suffixes and radix.
fn parse_integer(text: &str) -> Option<i64> {
    let digits = text.trim_end_matches(['u', 'U', 'l', 'L']);
    if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        return i64::from_str_radix(hex, 16).ok();
    }
    if let Some(octal) = digits.strip_prefix('0') {
        if !octal.is_empty() {
            return i64::from_str_radix(octal, 8).ok();
        }
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_are_read_with_their_suffixes() {
        assert_eq!(parse_integer("42"), Some(42));
        assert_eq!(parse_integer("0x10"), Some(16));
        assert_eq!(parse_integer("0x10UL"), Some(16));
        assert_eq!(parse_integer("010"), Some(8));
        assert_eq!(parse_integer("0"), Some(0));
        assert_eq!(parse_integer("(1)"), None);
    }

    #[test]
    fn the_resource_dir_is_found_beside_libclang_by_major_version() {
        let root = std::env::temp_dir().join(format!("shiba_cimport_rd_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let make = |rel: &str| {
            let include = root.join(rel).join("include");
            std::fs::create_dir_all(&include).unwrap();
            std::fs::write(include.join("stddef.h"), "").unwrap();
        };
        make("clang/23");
        make("clang/22");
        std::fs::create_dir_all(root.join("clang/24")).unwrap(); // no headers
        assert_eq!(
            resource_dir_beside(&root, "clang version 23.1.7"),
            Some(root.join("clang/23"))
        );
        // A version with no usable directory: none, not a neighbour.
        assert_eq!(resource_dir_beside(&root, "clang version 24.0.0"), None);
        assert_eq!(resource_dir_beside(&root, "clang version 25.0.0"), None);
        // Xcode's `<major>.x.y` naming, and its version line.
        make("clang/15.0.0");
        assert_eq!(
            resource_dir_beside(&root, "Apple clang version 15.0.0 (clang-1500.3.9.4)"),
            Some(root.join("clang/15.0.0"))
        );
        assert_eq!(resource_dir_beside(&root, "no version here"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_header_including_stddef_parses() {
        let dir = std::env::temp_dir().join(format!("shiba_cimport_stddef_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let header = dir.join("uses_stddef.h");
        std::fs::write(
            &header,
            "#include <stddef.h>\nsize_t shiba_len(const char *s);\n",
        )
        .unwrap();
        let generated = generate(&header, &[], Lang::C, false);
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(failure) = generated {
            assert!(!failure.message.contains("stddef.h"), "{failure}");
        }
    }

    #[test]
    fn a_missing_header_is_a_failure() {
        let dir = std::env::temp_dir();
        let failure = generate(&dir.join("no_such_header_xyz.h"), &[], Lang::C, false)
            .expect_err("a missing header");
        assert!(failure.message.contains("could not be parsed"), "{failure}");
    }
}
