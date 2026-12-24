# rs_sqlparser

SQL text to a syntax tree and back, with the API of the Rust crate `sqlparser`
0.63, for programs made by `shibac import`. The source is that crate's own, converted by
`shibac import`; `tools/prepare.py` is what was changed before.

```shiba
use rs_sqlparser::ast::Statement
use rs_sqlparser::dialect::PostgreSqlDialect
use rs_sqlparser::parser::Parser

fn main() {
    let sql = "select a, b from t where a > 1"
    let statements = Parser::parse_sql(&PostgreSqlDialect {}, sql).unwrap()
    for statement in &statements {
        if let Statement::Query(_) = statement {
            println("{statement}")
        }
    }
}
```

- `parser::Parser`, `tokenizer::Tokenizer` with token locations, `keywords`,
  and the tree in `ast`, with its `Display`, `Debug`, `Clone` and `==`.
- `ast::visit_expressions`, `visit_relations`, `visit_statements`, and the
  `Visit` and `Visitor` traits behind them.

It is large: a first build of a program that uses it takes tens of seconds longer.

## Differences from Rust

- The dialects are `AnsiDialect`, `GenericDialect` and `PostgreSqlDialect`.
  `dialect_from_str` finds no other, and `dialect_of!` and `dialect_is!` are
  not exported: a dialect says what it is with `Dialect::kind`.
- `VisitMut` and its functions, and the features `serde`, `bigdecimal`,
  `json_example` and `derive-dialect` are left out.
- `Dialect::dialect`, `<dyn Dialect>::is`, `Vec::from` a `Comments`, and `len` of
  the iterator of a `OneOrManyWithParens` are left out.
- An error from `write_char` in the helpers that indent the output is dropped. The
  other writes return theirs.
- The message for a number that cannot be parsed says "as a number", not the Rust type.
