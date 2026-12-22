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

## `boa_gc` 0.22.0

The crates.io source of `boa_gc` 0.22.0 (license: Unlicense OR MIT) with one change, in
`src/lib.rs`, marked "Oxide patch": `GcConfig::used_space_percentage` is 33 instead of 70.

After each collection the next one is due when the heap reaches live / percentage: at
70 that's ~1.43× the live data, so a big app re-marks its whole heap every time it
allocates another 43% of it. YouTube's renderer spent ~27% of its busy time in
`Collector::collect`. At 50 (2× live) that halved to ~13%, total CPU for a headless
YouTube load fell from 35.7 s to 28.5 s, and peak memory rose 20 MB (1,149 → 1,169 MB).
Phase 8 measured 33 (3×) as saving nothing more for ~90 MB more. Phase 10 re-measured
with per-collection timings (25 full collections per YouTube load, ~500 ms each at the
end): at 33 the GC took 3.2 s instead of 4.8 s per load, with the peak heap ~365 → ~500 MB
(shallow GC bytes). The user chose 3× (2026-12-22).

Upstream has no way to configure this ("TODO: Add a configure later" in `GcConfig`).
To update Boa: if `GcConfig` is configurable, set it from `oxide-js` and delete this
copy; otherwise copy the new source here and reapply the change.

## `boa_engine` 0.22.0

The crates.io source of `boa_engine` 0.22.0 (license: Unlicense OR MIT), vendored in
Phase 10 to speed up the interpreter: YouTube keeps the page thread busy ~17 s, nearly
all in Boa (HANDOFF §6g). Each change is marked "Oxide patch" in the source and listed
here; `crates/oxide-bench` measures them (`cargo bench -p oxide-bench --bench js`).

To update Boa: copy the new crates.io source here, reapply each marked change that
upstream hasn't made, and re-run the benches and `cargo test --workspace`.

Patches (each marked "Oxide patch" in the source):

1. **Declaration names as hash sets** (`bytecompiler/declarations.rs`): the name lists of
   global, eval and function declaration instantiation are `NameSet`s (ordered `Vec` plus
   `FxHashSet`) instead of `Vec<Sym>` searched with `contains`, which was O(N²) in the
   names of one script or function. Measured: a function with 40,000 `var`s and 40,000
   function declarations loads in 5.3 s instead of 6.8 s.
2. **Array iterator fast path** (`builtins/iterable/mod.rs`, `builtins/array/array_iterator.rs`,
   `native_function/mod.rs`, `vm/opcode/iteration/iterator.rs`): when an iterator record's
   `next` is the original `%ArrayIteratorPrototype%.next` (`NativeFunction::is_pointer`)
   and the iterator is an `ArrayIterator`, `IteratorRecord::step` runs
   `ArrayIterator::fast_next` directly: no JS call and no `{ value, done }` object per
   element (dense elements are read without a property lookup). The `IteratorResult`
   opcode builds the object on demand (`last_result_object`). A replaced `next`, typed
   arrays, holes, getters and array-likes behave as before. Measured: `for-of` over
   100,000 elements 54.7 → 34.4 ms (−37%).
3. **`apply` copies dense storage** (`object/operations.rs`, `create_list_from_array_like`):
   for an array or unmapped `arguments` object whose dense storage covers its whole
   length, the argument list is a copy of that storage instead of a generic `Get` and an
   eight-way type check per element. Mapped `arguments`, holes, accessors, array-likes,
   typed arrays and proxies keep the generic path. Small gain (~5% on 2-argument `apply`
   calls; more with long lists): most of `apply`'s cost is re-entering the interpreter.
4. **Property updates write the slot** (`object/internal_methods/mod.rs`, `ordinary_set`):
   when an ordinary object (ordinary `[[GetOwnProperty]]` and `[[DefineOwnProperty]]`)
   updates its own writable data property with a non-index key, the value goes straight
   into the slot the first lookup found, as the inline cache would write it, instead of a
   second and third lookup and a descriptor validation. Measured: a megamorphic
   `o.v = x` site 82.5 → 59.3 ms (−28%).
