//! Safe wrappers over libclang. Every `unsafe` call in the crate is here.
//!
//! Handles (`CXCursor`, `CXType`, `CXFile`) are plain values that point into a
//! [`Unit`]. The crate keeps them only inside `generate`, which owns the unit
//! for their whole life, so a query on one never outlives what it reads.

use std::ffi::{c_void, CStr, CString};
use std::os::raw::{c_char, c_int, c_uint};

use clang_sys::*;

/// Safe queries returning a plain value.
macro_rules! query {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty = $call:ident;)*) => {$(
        pub fn $name($($arg: $ty),*) -> $ret {
            // SAFETY: the handles are valid (see the module docs) and the
            // call only reads them.
            unsafe { $call($($arg),*) }
        }
    )*};
}

/// Safe yes/no queries (libclang's non-zero `c_uint`).
macro_rules! flag {
    ($($name:ident($arg:ident: $ty:ty) = $call:ident;)*) => {$(
        pub fn $name($arg: $ty) -> bool {
            // SAFETY: as for `query!`.
            unsafe { $call($arg) != 0 }
        }
    )*};
}

/// Safe queries returning an owned libclang string.
macro_rules! text {
    ($($name:ident($arg:ident: $ty:ty) = $call:ident;)*) => {$(
        pub fn $name($arg: $ty) -> String {
            // SAFETY: as for `query!`; `take_string` consumes the result.
            take_string(unsafe { $call($arg) })
        }
    )*};
}

query! {
    cursor_kind(c: CXCursor) -> CXCursorKind = clang_getCursorKind;
    cursor_type(c: CXCursor) -> CXType = clang_getCursorType;
    cursor_result_type(c: CXCursor) -> CXType = clang_getCursorResultType;
    cursor_location(c: CXCursor) -> CXSourceLocation = clang_getCursorLocation;
    cursor_extent(c: CXCursor) -> CXSourceRange = clang_getCursorExtent;
    num_arguments(c: CXCursor) -> c_int = clang_Cursor_getNumArguments;
    argument(c: CXCursor, at: c_uint) -> CXCursor = clang_Cursor_getArgument;
    access_specifier(c: CXCursor) -> CX_CXXAccessSpecifier = clang_getCXXAccessSpecifier;
    enum_value(c: CXCursor) -> i64 = clang_getEnumConstantDeclValue;
    typedef_underlying(c: CXCursor) -> CXType = clang_getTypedefDeclUnderlyingType;
    canonical_type(t: CXType) -> CXType = clang_getCanonicalType;
    type_declaration(t: CXType) -> CXCursor = clang_getTypeDeclaration;
    pointee_type(t: CXType) -> CXType = clang_getPointeeType;
    array_element(t: CXType) -> CXType = clang_getArrayElementType;
    array_size(t: CXType) -> i64 = clang_getArraySize;
    size_of(t: CXType) -> i64 = clang_Type_getSizeOf;
    result_type(t: CXType) -> CXType = clang_getResultType;
    num_arg_types(t: CXType) -> c_int = clang_getNumArgTypes;
    arg_type(t: CXType, at: c_uint) -> CXType = clang_getArgType;
}

flag! {
    is_variadic(c: CXCursor) = clang_Cursor_isVariadic;
    is_static(c: CXCursor) = clang_CXXMethod_isStatic;
    is_pure_virtual(c: CXCursor) = clang_CXXMethod_isPureVirtual;
    is_const_method(c: CXCursor) = clang_CXXMethod_isConst;
    is_definition(c: CXCursor) = clang_isCursorDefinition;
    is_bit_field(c: CXCursor) = clang_Cursor_isBitField;
    is_function_like_macro(c: CXCursor) = clang_Cursor_isMacroFunctionLike;
    is_const_qualified(t: CXType) = clang_isConstQualifiedType;
    is_volatile_qualified(t: CXType) = clang_isVolatileQualifiedType;
}

text! {
    cursor_name(c: CXCursor) = clang_getCursorSpelling;
    cursor_usr(c: CXCursor) = clang_getCursorUSR;
    type_spelling(t: CXType) = clang_getTypeSpelling;
    type_kind_spelling(k: CXTypeKind) = clang_getTypeKindSpelling;
    file_name(f: CXFile) = clang_getFileName;
}

/// The file a location expands to, null when it has none.
pub fn expansion_file(location: CXSourceLocation) -> CXFile {
    let mut file = std::ptr::null_mut();
    // SAFETY: `file` is a valid out-slot; the null out-pointers are allowed.
    unsafe {
        clang_getExpansionLocation(
            location,
            &raw mut file,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
    file
}

/// libclang's version line, e.g. `clang version 23.1.7`.
pub fn clang_version() -> String {
    // SAFETY: no arguments; the returned `CXString` is owned and disposed by
    // `take_string`.
    take_string(unsafe { clang_getClangVersion() })
}

/// Own a `CXString` as a `String`, disposing it.
fn take_string(text: CXString) -> String {
    // SAFETY: `text` came from libclang and is disposed exactly once, after
    // the copy; the pointer is null-checked and NUL-terminated.
    unsafe {
        let pointer = clang_getCString(text);
        let owned = if pointer.is_null() {
            String::new()
        } else {
            CStr::from_ptr(pointer).to_string_lossy().into_owned()
        };
        clang_disposeString(text);
        owned
    }
}

/// The children of one cursor, in source order.
pub fn children(cursor: CXCursor) -> Vec<CXCursor> {
    extern "C" fn visit(
        cursor: CXCursor,
        _parent: CXCursor,
        data: CXClientData,
    ) -> CXChildVisitResult {
        // SAFETY: `data` is the `Vec` `children` passes below, alive for the
        // whole (synchronous) visit and used by no one else.
        let list = unsafe { &mut *data.cast::<Vec<CXCursor>>() };
        list.push(cursor);
        CXChildVisit_Continue
    }

    let mut list: Vec<CXCursor> = Vec::new();
    // SAFETY: `visit` matches the visitor type and `list` outlives the call.
    unsafe {
        clang_visitChildren(cursor, visit, (&raw mut list).cast::<c_void>());
    }
    list
}

/// A libclang index, disposed on drop.
struct Index(CXIndex);

impl Index {
    fn new() -> Index {
        // SAFETY: no arguments to get wrong; the result is owned by `Index`.
        Index(unsafe { clang_createIndex(0, 0) })
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        // SAFETY: created by `clang_createIndex`, disposed once, after the
        // unit parsed from it (see `Unit`'s field order).
        unsafe { clang_disposeIndex(self.0) };
    }
}

/// A parsed translation unit, disposed with the index that made it.
pub struct Unit {
    tu: CXTranslationUnit,
    // Drops after `tu`, which `Drop for Unit` disposes first.
    _index: Index,
}

impl Drop for Unit {
    fn drop(&mut self) {
        // SAFETY: `tu` is non-null (checked in `parse`) and disposed once;
        // `_index` drops after this body.
        unsafe { clang_disposeTranslationUnit(self.tu) };
    }
}

impl Unit {
    /// Parse `path` with the clang command line `args`, `None` on failure.
    pub fn parse(path: &CString, args: &[CString]) -> Option<Unit> {
        let pointers: Vec<*const c_char> = args.iter().map(|arg| arg.as_ptr()).collect();
        let index = Index::new();
        // SAFETY: `path` and `pointers` (into `args`) are NUL-terminated and
        // outlive the call; the length matches; no unsaved files are passed.
        let tu = unsafe {
            clang_parseTranslationUnit(
                index.0,
                path.as_ptr(),
                pointers.as_ptr(),
                pointers.len() as c_int,
                std::ptr::null_mut(),
                0,
                CXTranslationUnit_DetailedPreprocessingRecord,
            )
        };
        if tu.is_null() {
            return None;
        }
        Some(Unit { tu, _index: index })
    }

    pub fn root(&self) -> CXCursor {
        // SAFETY: `self.tu` is live.
        unsafe { clang_getTranslationUnitCursor(self.tu) }
    }

    /// The names of the files the unit read.
    pub fn inclusions(&self) -> Vec<String> {
        extern "C" fn visit(
            file: CXFile,
            _stack: *mut CXSourceLocation,
            _depth: c_uint,
            data: CXClientData,
        ) {
            // SAFETY: `data` is the `Vec` `inclusions` passes below, alive for
            // the whole (synchronous) visit and used by no one else.
            let list = unsafe { &mut *data.cast::<Vec<String>>() };
            list.push(file_name(file));
        }
        let mut list: Vec<String> = Vec::new();
        // SAFETY: `visit` matches the visitor type; `list` outlives the call.
        unsafe {
            clang_getInclusions(self.tu, visit, (&raw mut list).cast::<c_void>());
        }
        list
    }

    /// The text of every error or fatal diagnostic.
    pub fn errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        // SAFETY: `self.tu` is live.
        let count = unsafe { clang_getNumDiagnostics(self.tu) };
        for at in 0..count {
            // SAFETY: `at` is below the count; the diagnostic is disposed
            // below and not used after.
            let diagnostic = unsafe { clang_getDiagnostic(self.tu, at) };
            // SAFETY: `diagnostic` is live until the dispose below.
            let severity = unsafe { clang_getDiagnosticSeverity(diagnostic) };
            if severity == CXDiagnostic_Error || severity == CXDiagnostic_Fatal {
                // SAFETY: as above; `take_string` consumes the result.
                errors.push(take_string(unsafe {
                    clang_formatDiagnostic(diagnostic, clang_defaultDiagnosticDisplayOptions())
                }));
            }
            // SAFETY: `diagnostic` came from `clang_getDiagnostic`, disposed once.
            unsafe { clang_disposeDiagnostic(diagnostic) };
        }
        errors
    }

    /// The spellings of the tokens in `range`, `None` when there are none.
    pub fn token_spellings(&self, range: CXSourceRange) -> Option<Vec<String>> {
        let mut tokens: *mut CXToken = std::ptr::null_mut();
        let mut count: c_uint = 0;
        // SAFETY: `self.tu` is live and both out-slots are valid.
        unsafe { clang_tokenize(self.tu, range, &raw mut tokens, &raw mut count) };
        if tokens.is_null() {
            return None;
        }
        let spellings = (0..count)
            .map(|at| {
                // SAFETY: `at` is below the `count` tokens `clang_tokenize`
                // returned, still alive until the dispose below.
                take_string(unsafe { clang_getTokenSpelling(self.tu, *tokens.add(at as usize)) })
            })
            .collect();
        // SAFETY: `tokens` and `count` are exactly what `clang_tokenize` gave.
        unsafe { clang_disposeTokens(self.tu, tokens, count) };
        Some(spellings)
    }
}
