# shibalang runtime exception

Version 1.1

This exception is an additional permission under section 7 of the GNU General
Public License, version 3 ("GPLv3"). It applies to the "Runtime Library", which
is:

- the files in `std/`, `runtime/` and `packages/`;
- `crates/shiba_link/src/wasi_run.mjs`;
- code that `shibac` itself writes into its output, such as project templates,
  bindings and shims.

Work from another project keeps its own licence and copyright notice. The
`NOTICE` files in `std/`, `runtime/nsis/` and each package list that work. Its licences allow use
in programs under any terms, but most of them ask you to include the notice.

## Permission

When you use `shibac` to compile a program or library, or to make an installer
or another bundle of a program with `shibac bundle`, the result can contain
parts of the Runtime Library, in source or compiled form. The copyright holders
of the Runtime Library give you permission to copy, link and convey that result
under terms of your choice, even if the Runtime Library would otherwise require
the GPLv3 for it.

This permission does not cover the Runtime Library on its own. If you convey the
Runtime Library itself, changed or not, other than as part of a program or
library that you compiled or a bundle that you made, the GPLv3 applies to it.

## Your changes

If you change the Runtime Library, you may give this exception for your version,
but you do not have to. If you do not, delete this exception from your version.

## What it does not cover

The rest of this repository is under the GPLv3 or later without this exception.
That includes the compiler, `shibac`.
