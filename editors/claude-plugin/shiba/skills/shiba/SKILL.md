# shiba

This project is written in shiba. The language server gives you diagnostics,
definitions, references, symbols, signature help and code actions; the tools
below give you the rest.

## Before writing code

Run `shibac primer` once per session. It prints the rules that differ from
Rust, the std surface
and the workflow. It is one call's worth of context, which is cheaper than
being wrong once; the size is whatever `shibac primer` prints, so this file
does not repeat it.

## The loop

1. `shibac check --json` reports every diagnostic as one JSON object with a
   stable `code`, byte spans and mechanical `fix`es. One run reports parse,
   resolve and type errors together, so read all of it.
2. `shibac fix` applies every fix the compiler is certain of, then re-check.
3. `shibac explain <CODE>` prints the page for a code that remains.

Run `SHIBA_DAEMON=auto shibac check --json` once per session: it starts the
package's resident compiler, and every later `build`/`check` here is served by
it (about half the wall time) until it idles out. `SHIBA_DAEMON=0` opts out.

## Before editing a public item

Ask the language server, not the file: `textDocument/references` (and
`textDocument/implementation` for a trait method) answer from the index, so
you see every use without reading the whole package.

## Style

Canonical form is the only form `--strict` accepts. Run `shibac fmt` rather
than matching the surrounding style by hand.
