# JavaScript engine trial: Boa, QuickJS-ng or V8

Date: 2026-12-22. **Outcome: V8 was adopted in Phase 11** (HANDOFF §6h has the measurements of the real integration). This is the trial's report as written, when the browser still used Boa. Its code, the `trials/js-engines` folder, and the patched Boa under `vendor/` were removed afterwards; both are in Git at commit `80b4c64`.

## Recommendation

**Move Oxide to V8.** On live loads of YouTube's results page, with Oxide's real sandboxed renderer and no change to the browser's code:

| Median of 7 loads | Boa (today) | QuickJS-ng | V8 | V8 without its JIT |
|---|---|---|---|---|
| First result shown | 5.6 s | 2.3 s | **1.8 s** | 1.9 s |
| All 20 results shown | 11.1 s | 4.1 s | **2.5 s** | 2.9 s |
| Page thread's CPU time | 14.7 s | 4.3 s | **1.7 s** | 2.2 s |
| Renderer's peak memory (working set) | 1,153 MB | 315 MB | 344 MB | 286 MB |

- V8 meets the goal of YouTube in a few seconds. It is also the only one of the three with WebAssembly and `Intl`.
- Most of the gain doesn't depend on the JIT. If the renderer sandbox later forbids generated code, `--jitless` keeps nearly all of it on this page, but removes WebAssembly.
- The price is a 38 MB larger `oxide.exe`, a prebuilt C++ library downloaded from GitHub at build time, and a new version to take about every month for security fixes.
- **QuickJS-ng is the fallback** if a prebuilt C++ library is unacceptable: 3.4 times less page-thread CPU than Boa, a smaller binary than today's, and everything built from source.
- Continuing to patch Boa isn't competitive. Reaching even QuickJS's result would need it to run 3 to 4 times faster across a flat profile.

## What was compared

| | Version |
|---|---|
| Boa | Oxide's patched 0.22.0 from `vendor/`, with the 3× GC threshold |
| QuickJS-ng | 0.18.0, through `rquickjs-sys` 0.15.0, built by MSVC with `/O2` |
| V8 | 15.8.62.23, through the `v8` crate 158.1.0 (its prebuilt release library) |
| V8 jitless | The same binary with `--jitless`: no machine code is generated |

Only `oxide-js` uses Boa. The trial has a stand-in `boa_engine` crate for each other engine, offering the part of Boa's API that `oxide-js` uses, so **the whole browser compiles unmodified on all three engines**. That is why page loads could be measured and not estimated.

**Method.** Release builds with the workspace's own profile, on a 12-core Windows 11 machine at about 2% CPU before the runs, with no build running. The engines took turns in a rotating order. Tables give the median, with the range in brackets where it matters. Small workloads and page loads ran 7 rounds, the bundle 5.

## 1. YouTube's main bundle (9.2 MiB)

Fetched at run time and never committed.

| Median of 5 | Boa | QuickJS-ng | V8 | V8 jitless |
|---|---|---|---|---|
| **Alone:** parse and compile | 2,032 ms | 381 ms | 136 ms | 136 ms |
| Alone: compile, then run to the point where it stops | 2,032 ms | 384 ms | 479 ms | 472 ms |
| Alone: peak working set | 813 MB | 127 MB | 113 MB | 113 MB |
| **In its page:** the page's 42 scripts before it | 440 ms | 166 ms | 60 ms | 58 ms |
| In its page: the bundle, compiled and run | 2,487 ms [2,484–2,492] | 508 ms [505–508] | 296 ms [291–305] | 295 ms [288–304] |

**How far it gets.**
- **Alone, it stops almost at once in every engine.** It needs an earlier script (`_._DumpException is not a function`), so the "alone" rows measure compiling, not running.
- **In its page, it completes in every engine with no script errors.** This run has Oxide's real DOM and prelude and the page's own scripts. YouTube's app element is registered and the page grows. Network answers are missing, so it isn't a full load; section 2 is.
- V8 compiles lazily: it only scans a function until it is first called. The "compile, then run" and "in its page" rows include that postponed work, so compare those.

## 2. Real loads of YouTube

`https://www.youtube.com/results?search_query=rust`, live, with scripts in the sandboxed renderer process.

| Median of 7 [range] | Boa | QuickJS-ng | V8 | V8 jitless |
|---|---|---|---|---|
| Document fetched | 0.99 s | 0.96 s | 0.93 s | 0.99 s |
| First result shown | 5.59 [5.42–5.77] | 2.28 [2.18–2.34] | 1.82 [1.74–1.85] | 1.86 [1.78–1.94] |
| All 20 results shown | 11.09 [10.23–11.49] | 4.13 [3.35–4.27] | 2.53 [2.46–3.01] | 2.92 [2.74–3.43] |
| 95% of the page's work done | 15.61 [13.96–16.23] | 5.43 [4.33–5.64] | 2.98 [2.92–3.40] | 3.53 [3.43–3.93] |
| Page thread CPU | 14.70 [13.06–15.55] | 4.27 [3.08–4.45] | 1.73 [1.64–2.14] | 2.16 [2.08–2.64] |
| Whole renderer CPU | 14.73 [13.14–15.59] | 4.33 [3.12–4.48] | 2.83 [2.42–3.16] | 2.66 [2.41–3.03] |
| Peak working set | 1,153 MB | 315 MB | 344 MB | 286 MB |

All 28 loads showed at least 20 results, with no console errors, renderer crashes or "not responding" bars. V8 also compiles and collects garbage on background threads; the "whole renderer" row includes that.

### How much of the load is engine time?

- **Measured:** the same page and browser code need 1.73 s of page-thread CPU with V8, and that still includes V8's own work. So at least 13.0 of Boa's 14.7 s (88%) is time spent in the engine.
- **Measured:** a new `OXIDE_SAMPLE` profile of Boa puts about 15% of busy time in the GC, 13% in the parser and 4% in the bytecode compiler. The rest is spread thinly, with no single function above 3.5%.
- **Estimated:** scaling the ~17 s recorded in NEXT_STEPS by the ratios above gives about 5 s with QuickJS-ng, 2 s with V8 and 2.5 s with V8 jitless. The ~17 s came from a different harness.

## 3. Interpreter work

`oxide-bench`'s JavaScript workloads, in ms. All engines returned the same results.

| | Boa | QuickJS-ng | V8 | V8 jitless |
|---|---|---|---|---|
| **First run, new context** | | | | |
| 200k plain calls | 29.0 | 10.5 | 0.83 | 3.5 |
| 100k `apply` calls | 28.2 | 13.2 | 1.6 | 3.6 |
| 100k method calls with property updates | 29.3 | 11.6 | 1.7 | 3.6 |
| `for-of` over 100k elements | 22.4 | 7.5 | 2.2 | 3.1 |
| 100k megamorphic property sets | 43.1 | 9.5 | 2.0 | 4.5 |
| 100k rounds of native calls | 57.5 | 27.8 | 4.0 | 8.7 |
| 20k closures | 7.8 | 4.3 | 0.55 | 0.88 |
| Synthetic bundle, 2,000 functions | 150 | 26 | 14 | 13 |
| **Repeated in one context** | | | | |
| Plain calls | 20.4 | 8.8 | 0.09 | 3.3 |
| `apply` calls | 24.2 | 10.2 | 0.70 | 3.1 |
| Megamorphic sets | 38.9 | 8.8 | 0.85 | 4.3 |
| **YouTube-shaped jobs**, 300 rounds | 777 | 259 | 38 | 61 |

- V8's repeated times are so low because its JIT inlines these tiny functions. Real pages don't speed up that much; use section 2 for that.
- The jobs are our own code, shaped like YouTube's scheduler: ES5 classes, `apply`, promise chains, hand-stepped iterators, `Map`, `Set` and JSON.

## 4. Calls between JavaScript and Rust

**Each engine's own API**, on a host object, in ns per operation including the loop:

| | Boa | QuickJS-ng | V8 | V8 jitless |
|---|---|---|---|---|
| Empty loop | 57 | 35 | 1.3 | 8.8 |
| Method with two numbers | 133 | 56 | 30 | 40 |
| Number getter / setter | 111 / 84 | 58 / 50 | 18 / 16 | 26 / 26 |
| String getter / setter | 138 / 128 | 73 / 70 | 27 / 29 | 40 / 37 |

**Oxide's real DOM**, through its prelude and natives, in ns:

| | Boa | QuickJS-ng | V8 | V8 jitless |
|---|---|---|---|---|
| `getAttribute` | 469 | 209 | 128 | 146 |
| `setAttribute` | 2,656 | 1,328 | 193 | 406 |
| `firstChild` | 583 | 227 | 61 | 87 |
| `querySelector` | 1,250 | 795 | 632 | 655 |
| Create, append and remove an element | 9,674 | 4,890 | 1,877 | 2,490 |
| `classList.toggle` | 24,271 | 9,965 | 2,281 | 2,737 |
| `dispatchEvent` | 23,181 | 8,639 | 1,449 | 3,017 |

The stand-in layer copies arguments and strings, which costs QuickJS and V8 time that direct bindings wouldn't.

## 5. Memory and GC pauses

| | Boa | QuickJS-ng | V8 | V8 jitless |
|---|---|---|---|---|
| 8 idle pages in one process, peak working set | 158 MB | 42 MB | 59 MB | 58 MB |
| YouTube jobs, peak working set | 47 MB | 16 MB | 54 MB | 49 MB |
| Bundle in its page, peak working set | 866 MB | 246 MB | 260 MB | 234 MB |
| Forced full collection after that page | 325 ms | 108 ms | 40 ms | 37 ms |
| Longest pause while it ran | not reported | not reported | 2.9 ms | 2.7 ms |

- Boa's and QuickJS's pauses aren't exposed, so the forced collection is the nearest comparison. Boa collects the whole heap each time, so that row is close to a pause a page would feel.
- QuickJS frees most objects at once by reference count, and needs collections only for cycles.

## 6. Startup

| | Boa | QuickJS-ng | V8 | V8 jitless |
|---|---|---|---|---|
| Bare engine | 0.14 ms | 0.09 ms | 0.81 ms | 0.80 ms |
| First page in a process (`Runtime::new`) | 41.9 ms | 12.4 ms | 10.4 ms | 10.5 ms |
| Later pages | 34.8 ms | 10.7 ms | 6.7 ms | 6.6 ms |

`prelude.js`, `messaging.js` and `worker.js` run unmodified on all three. Two of V8's seven first pages took over 25 ms. A V8 startup snapshot of the prelude could cut its figure further; that wasn't tried.

## 7. Cost to the project

Measured one build at a time, for the `oxide` program.

| | Boa | QuickJS-ng | V8 |
|---|---|---|---|
| Clean release build | 200 s | 115 s | 122 s, including the 41 MB download |
| Release rebuild after touching `oxide-js` | 69 s | 44 s | 45 s |
| Clean debug build | 216 s | 169 s | 184 s |
| Debug rebuild after touching `oxide-js` | 6–7 s | 5–9 s | 6–10 s |
| `oxide.exe`, release | 26.0 MB | 20.7 MB | 64.2 MB |
| Licences | Unlicense or MIT | MIT | MIT (crate), BSD-3 (V8), plus bundled notices |
| Built from | Rust source | C source, by `cc` | A prebuilt static library |
| Windows MSVC | yes | yes, VS 2022 17.5 or later | yes |
| Releases | — | every 1–2 months | about monthly or more often |

Each clean build is a single run.

- **Rust 1.91:** all three versions of the browser pass `cargo check` on 1.91. The `v8` crate declares no minimum version, so a later release could raise it without notice.
- **V8's library** comes from `github.com/denoland/rusty_v8/releases`. The crate doesn't pin its hash by default. Set `RUSTY_V8_ARCHIVE_SHA256`, or host a copy and set `RUSTY_V8_MIRROR`.
- **V8's notices** aren't in the crate's package and must be collected from upstream before shipping.
- **V8's security fixes** arrive as new crate versions. No long-term-support or backport policy was found, so Oxide would need to follow releases.
- **QuickJS-ng** has no private channel for security reports and issues no CVEs, according to its `SECURITY.md`.
- The linker prints `LNK4098` (mixed C runtimes) for V8. It caused no failure here, but should be resolved.

## 8. Sandbox and features

**Sandbox: all three run in Oxide's renderer sandbox.** The renderer reported `low_integrity=true privileges_dropped=true writes_blocked=true` for each.

**V8's JIT works there.** Inside that sandbox, `fib(30)` took 6 ms with the JIT, 39 ms with `--jitless`, 83 ms on QuickJS-ng and 290 ms on Boa (single runs). It works because Oxide's sandbox doesn't set Windows's dynamic-code policy (ACG). Adding ACG later would require `--jitless` or a separate JIT process.

**Oxide's own tests**, unmodified:

| | Boa | QuickJS-ng | V8 |
|---|---|---|---|
| `oxide-js` (79 tests) | 79 | 78 | 78 |
| Renderer process (9 tests) | 9 | 8 | 8 |

Both failures are the same on both engines, and neither is a missing engine feature:
- `unsupported_sources_fail_with_an_error` keeps two runtimes on one thread. The trial's stand-in layer allows one.
- `a_page_compiling_a_big_script_is_left_alone` requires a script to take more than 700 ms to compile. It took about 690 ms on both, so the test needs a bigger script.

`script_host.rs` and the other crates' tests weren't run on the other engines.

| Feature | QuickJS-ng | V8 |
|---|---|---|
| `document.all` (`[[IsHTMLDDA]]`) | Works: C API | Works, but the `v8` crate doesn't wrap `MarkAsUndetectable`; the trial calls the C++ symbol directly |
| Modules, import maps, `import()`, `import.meta` | Works. Imports resolve during compilation, so a module with imports is compiled twice | Works |
| Microtasks run only when Oxide asks | Works | Works |
| Unhandled rejections | Works | Works |
| Stopping a runaway script | Works, by time: stopped at 201 ms for a 200 ms limit | The same, through a watchdog thread |
| One engine per thread, for workers | Works | Works |
| Structured clone | Works: Oxide's own JavaScript | The same |
| Finalizing host objects | 100 of 100, at once | 100 of 100, after a collection |
| `Intl`, WebAssembly | Missing | Present; `--jitless` removes WebAssembly |

- **Stack:** the MSVC build of QuickJS uses about 3 KB of native stack per nested call. The trial had to give it 14 of the page thread's 16 MB.
- **Tracing host objects** wasn't needed: Oxide's DOM wrappers are JavaScript objects holding node numbers.
- **Profiler:** `OXIDE_SAMPLE` isn't safe with V8. Three of 6 profiled runs crashed or hung, against none of 8 without it. The likely cause is that its stack walker doesn't understand JIT frames.

## 9. Migration plan

**What changes:** about 465 lines that touch Boa, in 8 files.

| File | Work |
|---|---|
| `oxide-js/src/natives.rs` | 108 natives: the bulk of the work, mostly mechanical |
| `oxide-js/src/worker.rs` | 14 natives, worker setup |
| `oxide-js/src/lib.rs`, `modules.rs`, `input.rs` | Context, limits, module loading, calls |
| `oxide-js/src/engine_tests.rs`, `oxide-bench` (2 files) | Boa-specific tests and benches |

**What stays:** all of `oxide-core`, `prelude.js`, `worker.js`, `messaging.js` and the other tests. `vendor/boa_*` goes at the end.

**Order**, with a working browser after each step:

1. **Bring the V8 stand-in into the workspace** as a normal crate, behind a build option, with Boa still the default. Pin the library's hash. Run every test on both engines in CI. The trial's version is about 1,300 lines and already runs YouTube.
2. **Fix what the trial found:** the two tests, the profiler, the linker warning and the licence notices. Propose `MarkAsUndetectable` upstream or carry the direct call.
3. **Review the sandbox** with a JIT inside it, and decide whether `--jitless` is a setting.
4. **Check real sites** in the app, including Google, YouTube's watch page and reCAPTCHA. This trial loaded only YouTube's results page.
5. **Make V8 the default**, keeping Boa as an option for one release.
6. **Replace the stand-in with direct V8 calls**, one group of natives at a time.
7. **Remove Boa** and `vendor/boa_*`.

Steps 1 to 5 deliver the speed. Steps 6 and 7 are cleanup and further gains.

## Limits of these measurements

- One machine, one page of one site. The video player, Google and other sites weren't tried.
- Page loads use the live network. The document's fetch time was similar for every engine.
- Pages were laid out but not painted: the measuring program has no window.
- QuickJS-ng was built with MSVC, where it can't use its faster instruction dispatch. No clang was installed, so a faster build is possible but unmeasured.
- The stand-in layer replaces Boa's iteration and recursion limits with time and stack limits. Its strings turn lone surrogates into U+FFFD.
