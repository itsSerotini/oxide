# JavaScript engine trial: Boa, QuickJS-ng, V8

Runs Oxide's own code on three JavaScript engines so they can be compared with real numbers. The results and the recommendation are in [`docs/js-engine-trial.md`](../../docs/js-engine-trial.md).

This is a trial, not part of the browser. The main workspace doesn't include it, its default build, tests and CI never touch it, and each package has its own lockfile.

## How it works

Oxide uses Boa only inside `oxide-js`. The two `facade-*` crates are named `boa_engine` and offer the part of Boa's API that `oxide-js` uses, on top of V8 or QuickJS-ng. `[patch.crates-io]` swaps them in, so **the whole browser compiles unmodified** on each engine.

| Folder | What it is |
|---|---|
| `boa/`, `quickjs/`, `v8/` | One package per engine. Each builds `oxide` (the browser) and `engine-bench`, and runs `oxide-js`'s and the renderer process's own tests. |
| `facade/api.rs` | The shared Boa-shaped API |
| `facade-v8/`, `facade-quickjs/` | The engine-specific half |
| `bench/` | `engine-bench`: workloads, host calls, startup, page loads, feature checks |

`boa/` uses the patched Boa in `vendor/`, as Oxide does.

## Building

Needs only Rust and the Visual C++ build tools that Oxide already needs. The `v8` crate's build script downloads V8's prebuilt library (41 MB) from `github.com/denoland/rusty_v8`; QuickJS-ng is compiled from the C source in its crate.

Run in Git Bash, from this folder:

```bash
for e in boa quickjs v8; do (cd $e && cargo build --release --bins); done
```

## Measuring

Close other programs, and don't build at the same time.

```bash
./fetch.sh          # YouTube's page and bundle, into .cache (git-ignored: never commit them)
./run.sh micro      # workloads, YouTube-shaped jobs, host calls, startup, memory
./run.sh bundle     # YouTube's 9.7 MB bundle: alone, and inside its page
./run.sh youtube 5  # real, live loads of YouTube's results page
```

Each writes `results/<set>.tsv` and `results/<set>.summary.txt` (median, range, count). The engines take turns, in a rotating order. To run fewer: `./run.sh youtube 5 v8 quickjs`.

One case at a time: `v8/target/release/engine-bench.exe features`. Run it without arguments to see the list.

Oxide's own tests on an engine:

```bash
cd v8 && RUST_MIN_STACK=16777216 cargo test --release
```

## Settings

| Variable | Effect |
|---|---|
| `OXIDE_V8_FLAGS` | V8 flags, for example `--jitless` |
| `OXIDE_JS_STACK=1` | Prints the stack of uncaught script errors |
| `OXIDE_QJS_STACK` | QuickJS's stack limit in bytes |
| `TRIAL_TARGETS` | For `run.sh`: a folder holding `t-<engine>` target folders |
