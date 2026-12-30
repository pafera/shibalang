## 14. Canonical Formatting

`shibac fmt` formats any file that parses, and formatting twice changes nothing. Rules:

- 4-space indent, no tabs.
- One statement per line; one field per line in struct definitions longer than one field, and in struct literals longer than one field unless written on one line and fitting the width.
- Braces on the same line as the construct (a `{` on the next line is the accepted spelling `brace_next_line`, §2.1); `else` on the same line as the closing brace (one on the next line is the accepted spelling `else_next_line`, §2.1).
- A closure whose body is one expression with no comment stays on one line when it fits: `v.iter().map(fn(x) { *x * 2 })`.
- A `return x` that ends a body is printed as `x`. A bare `return` there is left for `shibac fix`.
- `if let`, `while let`, let-chains (parts joined by ` && `) and `let … else` are printed as written.
- Lines are at most 100 characters wide. A break comes after a comma or operator, never before.
- Imports are sorted: `std`, then other packages, then `pkg`. Each group is alphabetical, with one blank line between groups.
- No trailing whitespace, exactly one newline at EOF, exactly one blank line between items.

`shibac check --strict` rejects source that is not canonical with `E0901`.

## 15. Grammar

```ebnf
file        = { item } ;
item        = [ doc ] { attribute } [ visibility ] item_kind ;
visibility  = "pub" [ "(" "package" ")" ] ;
item_kind   = fn_item | struct_item | enum_item | trait_item | impl_item
            | const_item | static_item | type_item | use_item | extern_item | import_item | mod_item ;
mod_item    = "mod" ident "{" { item } "}" ;

fn_item     = [ "unsafe" ] [ "const" | "extern" string ] "fn" ident [ generics ] "(" [ params ] ")" [ "->" type ] [ where ] block ;
params      = param { "," param } [ "," ] ;
param       = self_param | ( ident | "_" ) ":" type ;
self_param  = [ "mut" ] "self" [ ":" type ] | "&" [ "mut" ] "self" ;
generics    = "<" generic { "," generic } ">" ;
generic     = lifetime [ ":" lifetime { "+" lifetime } ] | type_name | "const" ( TypeIdent | ConstIdent ) ":" type_name ;
where       = "where" ( bound | lifetime ":" lifetime { "+" lifetime } ) { "," ( bound | lifetime ":" lifetime { "+" lifetime } ) } ;
bound       = type_name [ "::" type_name ] ":" trait_ref { "+" trait_ref } ;

type_name   = TypeIdent | CONST_ID ;

struct_item = "struct" type_name [ generics ] [ where ] ( "{" { field } "}" | "(" type { "," type } ")" | NL ) ;
field       = [ visibility ] ident ":" type NL ;
enum_item   = "enum" type_name [ generics ] "{" { variant } "}" ;
variant     = type_name [ "(" type { "," type } ")" | "{" { field } "}" ] [ "=" expr ] NL ;
trait_item  = [ "unsafe" ] "trait" type_name [ generics ] [ ":" trait_ref { "+" trait_ref } ] "{" { trait_member } "}" ;
trait_member= fn_sig ( NL | block ) | "type" type_name [ generics ] NL | "const" CONST_ID ":" type NL ;
impl_item   = [ "unsafe" ] "impl" [ generics ] [ trait_ref "for" ] type [ where ] "{" { impl_member } "}" ;
impl_member = [ visibility ] fn_item | "type" type_name [ generics ] "=" type NL | "const" CONST_ID ":" type "=" expr NL ;
const_item  = "const" CONST_ID ":" type "=" expr NL ;
static_item = "static" [ "mut" ] CONST_ID ":" type "=" expr NL ;
type_item   = "type" type_name [ generics ] "=" type NL ;
use_item    = "use" path [ "::" "{" ident_or_type { "," ident_or_type } "}" ] [ "as" ident_or_type ] NL ;
extern_item = "extern" string "{" { [ attribute ] ( fn_sig NL | "static" [ "mut" ] ident ":" type NL ) } "}" ;
import_item = "import" ( "c" | "cpp" | "python" ) string "as" ident [ "{" { ident "=" literal [ "," ] } "}" ] NL ;

type        = path [ "<" type_arg { "," type_arg } ">" ]
            | "&" [ lifetime ] [ "mut" ] type
            | "*" ( "const" | "mut" ) type
            | "[" type [ ";" expr ] "]"
            | "(" [ type { "," type } ] ")"
            | "fn" "(" [ type { "," type } ] ")" [ "->" type ]
            | "dyn" ( trait_ref | lifetime ) { "+" ( trait_ref | lifetime ) }
            | "impl" trait_ref { "+" ( trait_ref | "'static" ) }  (* `+ 'a` is a §2.1 spelling *)
            | "!"
            | qself "::" TypeIdent
            | "_" ;                                             (* inside a function body only *)
qself       = "<" type "as" trait_ref ">" ;
type_arg    = type | lifetime | integer | "{" expr "}" ;   (* a const argument, §3.7 *)

block       = "{" NL { stmt } [ expr NL ] "}" ;
stmt        = let_stmt | expr_stmt | item ;
let_stmt    = "let" pattern [ ":" type ] [ "=" expr [ "else" block ] ] NL ;   (* the else block has type ! *)
expr_stmt   = expr NL ;

expr        = assign ;
assign      = logical [ ( "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>=" ) logical ] ;
logical     = compare { ( "&&" | "||" ) compare } ;            (* mixing && and || without parens is E0310 *)
compare     = bitwise [ cmp_op bitwise ] ;                      (* mixing a bitwise op with a comparison is E0310 *)
bitwise     = arith { ( "&" | "^" | "|" | "<<" | ">>" ) arith } ;  (* mixing two of these is E0310 *)
arith       = term { ( "+" | "-" ) term } ;
term        = unary { ( "*" | "/" | "%" ) unary } ;
unary       = ( "-" | "!" | "*" | "&" [ "mut" ] ) unary | postfix ;
postfix     = primary { "." ident [ turbofish ] [ call_args ] | "." integer | "[" expr "]" | call_args | "?" | "as" type } ;
primary     = literal | path [ turbofish [ "::" path [ turbofish ] ] ] | ( qself | "<" type ">" ) "::" ident [ turbofish ]
            | "(" expr ")" | tuple | array | struct_lit
            | block | if_expr | match_expr | loop_expr | closure | "return" [ expr ]
            | "break" [ label ] [ expr ] | "continue" [ label ] | "unsafe" block | "_" ;
if_expr     = "if" cond block [ "else" ( if_expr | block ) ] ;
cond        = expr | "let" pattern "=" compare [ "&&" expr ] | cpart "&&" cpart { "&&" cpart } ;
cpart       = "let" pattern "=" compare | compare ;    (* a chain: a second `let`, or one not first *)
plit        = [ "-" ] ( int | float ) | literal ;
pbound      = plit | path ;
match_expr  = "match" expr "{" { pattern [ "if" expr ] "=>" ( block | expr ) NL } "}" ;
loop_expr   = [ label ":" ] ( "loop" block | "while" cond block | "for" pattern "in" expr block ) ;
closure     = [ "move" ] "fn" "(" [ cparam { "," cparam } ] ")" [ "->" type ] block ;
cparam      = [ "mut" ] ident [ ":" type ] | "_" [ ":" type ] ;
struct_lit  = path "{" { ident ":" expr [ "," ] } [ ".." [ expr ] ] "}" ;

pattern     = "_" | plit | pbound ( ".." | "..=" ) pbound | [ "ref" [ "mut" ] | "mut" ] ident [ "@" pattern ]
            | path [ "(" [ pattern { "," pattern } ] ")" | "{" { ident ":" pattern [ "," ] } [ ".." ] "}" ]
            | "(" [ pattern { "," pattern } ] ")" | "[" [ pattern { "," pattern } ] "]" | ".."
            | "&" [ "mut" ] pattern | pattern "|" pattern ;

path        = ( "std" | "pkg" | ident ) { "::" ident_or_type } ;
attribute   = "#[" ident [ "(" attr_args ")" ] "]" ;
```

The grammar is LL(2).

## 16. Example Program

```
use std::fs
use std::json

#[derive(Debug, Serialize, Deserialize)]
struct Config {
    name: String
    threads: u32
}

enum Mode {
    Fast
    Safe
}

trait Run {
    fn run(&self, cfg: &Config) -> Result<u64, Error>
}

struct Counter {
    mode: Mode
}

impl Run for Counter {
    fn run(&self, cfg: &Config) -> Result<u64, Error> {
        let mut total: u64 = 0
        for i in 0..cfg.threads {
            let step: u64 = match self.mode {
                Mode::Fast => { 2 }
                Mode::Safe => { 1 }
            }
            total = total + step
        }
        Ok(total)
    }
}

fn load(path: &str) -> Result<Config, Error> {
    let text = fs::read_to_string(path)?
    let cfg: Config = json::from_str(&text)?
    Ok(cfg)
}

fn main() -> Result<(), Error> {
    let cfg = load("config.json")?
    let c = Counter { mode: Mode::Fast }
    let n = c.run(&cfg)?
    println(format("{} ran {n} steps", cfg.name))
    Ok(())
}
```

## 17. Versioning and Stability

- Language editions are named by year (`edition = "2026"`). The compiler supports all editions, and packages of different editions work together.
- Error codes, the JSON diagnostic schema, the `shibac --json` output and `shiba.toml` are stable from 1.0.
- Before 1.0, a minor version may make breaking changes.

## 18. Design Rationale (AI-specific)

| Decision | Reason |
|---|---|
| One canonical spelling per construct | A model has no choice to make, and diffs stay small |
| Rust spellings are accepted and rewritten (§2.1) | Models know Rust, so what they write compiles; the canonical form stays unique |
| Types are required on `fn` parameters | A signature can be read alone, without another file. A closure's types come from the call it is passed to |
| Required parentheses where operator mixtures are easy to misread | Models often get precedence wrong |
| JSON diagnostics with mechanical fixes | A tool or model can act on compiler output directly |
| `shibac api` | A dependency's whole API fits in a model's context, without its source |
| Canonical formatting is enforced | No effort goes into style, and diffs show only real changes |
| Errors are ordered by dependency, root cause first | The first error is the one to fix |
| No macros | The grammar is closed, so every token has a fixed meaning. The `name!` spellings of std functions are accepted (§2.1). A local that cannot be called and is named like one (`let format = "zip"`) does not shadow the call |
| Case is enforced in identifiers | A name's case shows whether it is a type, a value or a constant |
| `std::json` is in std | Programs often exchange JSON |
| A panicking thread unwinds under either profile: it drops its values, releases its locks and disconnects its channels. On the main thread it ends the program, and drops first only with `panic = "unwind"` | A server survives a panicking worker, and unwinding costs nothing until a panic |
