# html

An HTML5 parser in pure shiba. It is a port of html5ever 0.38 and gives the
same tokens and the same tree.

```toml
[dependencies]
html = "0.1"
```

```shiba
use html::NodeData

fn main() {
    let dom = html::parse_document("<p>a<b>b<p>c")
    let root = dom.children(dom.document())[0]
    let body = dom.children(root)[1]
    for &child in dom.children(body) {
        if let NodeData::Element { name, .. } = &dom.node(child).data {
            println("{}", name.local)   // p, p
        }
    }
}
```

## Tree

| item | what it does |
|---|---|
| `parse_document(&str) -> Dom` | parses a whole page |
| `parse_document_bytes(&[u8]) -> Dom` | the same; bytes that are not UTF-8 are replaced |
| `parse_fragment(&str) -> Dom`, `parse_fragment_bytes(&[u8])` | parses what goes into a `<div>`, by the rules of html5ever 0.40 with scripting on |
| `document()`, `node(id)`, `children(id)`, `parent(id)`, `len()` | walk the `Dom` by `NodeId` |
| `template_contents(id)` | what is inside a `<template>` |
| `Dom::quirks_mode` | the quirks mode of the page |
| `NodeData` | `Document`, `Doctype`, `Text`, `Comment`, `Element` or `ProcessingInstruction` |
| `dump_tree(&dom, sort)`, `dump_html5lib(&dom)` | the tree as text, for tests |

## Tokens

To read tokens without building a tree, implement `TokenSink` and pass it to a
`Tokenizer`:

| item | what it does |
|---|---|
| `Tokenizer::new(sink, TokenizerOpts::default())` | a tokenizer that calls `sink` |
| `feed(&mut BufferQueue) -> TokenizerResult` | reads the queued text; call again after `Script` |
| `end()` | the input is complete |
| `sink()`, `sink_mut()`, `into_sink()` | your sink |
| `Token` | `Doctype`, `Tag`, `Comment`, `Characters`, `NullCharacter`, `EOF` or `ParseError` |
| `TokenSinkResult` | what your sink returns: `Continue`, or a request to change state |

Tag names are lowercase. If an attribute appears twice, the first one wins.
Text may arrive in more than one `Characters` token.

## Limits

- Input is UTF-8 only. The parser does not detect other encodings.
- A fragment is always parsed as inside a `<div>`.
- In a document scripting is off, so the content of `<noscript>` is parsed as markup.
- Bad input never fails or panics.

## Development

The files in `fixtures/` come from the real html5ever. The programs in `tools/`
write them; each one says how to run it. Set `SHIBA_HTML_CORPUS` to a folder
made by `gen_tree corpus` to test with more pages.

This package is a port. See [NOTICE](NOTICE).
