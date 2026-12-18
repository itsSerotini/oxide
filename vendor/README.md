# Patched dependencies

Crates here replace their crates.io release through `[patch.crates-io]` in the root
`Cargo.toml`. They are excluded from the workspace, so Oxide's formatting and lints don't
apply to them. Keep each patch small and marked, and drop it once upstream has the fix.

## `boa_ast` 0.22.0

The crates.io source of `boa_ast` 0.22.0 (license: Unlicense OR MIT, as in its
`Cargo.toml`) with one change, in `src/scope.rs`, marked "Oxide patch":

- `Scope` keeps a name → position map (`names`) beside its `bindings` `Vec`, and every
  lookup (`lookup`, `has_binding`, `access_binding`, `create_*_binding`, …) uses it.
  Upstream scans the `Vec` for each lookup, so a function with N `var`s takes O(N²) to
  parse (scope analysis) and to compile.

Why it matters: bundlers wrap a whole app in one function. YouTube's 9.8 MB
`m=late,app` bundle is one function with thousands of `var`s; Boa took 8.3 s to parse
and 9.4 s to compile it, and with this patch 2.2 s and 0.8 s.

Still quadratic upstream, but not hit hard by real bundles yet: `boa_engine`'s
declaration instantiation (`bytecompiler/declarations.rs`) checks names with
`Vec::contains`.

To update Boa: if the new `boa_ast` still scans in `Scope`, copy its crates.io source
here and reapply the change; otherwise delete this directory and the
`[patch.crates-io]` entry.
