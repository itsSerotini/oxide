# Working on Oxide

How to build, test and change it. What the browser can do is in [features.md](features.md).

## Prerequisites

- **Rust** 1.91 or newer (edition 2024), installed via [rustup](https://rustup.rs).
- **A C compiler.** `aws-lc-rs` (TLS) and the bundled SQLite are compiled from C sources: MSVC Build Tools on Windows, Xcode Command Line Tools on macOS, `gcc` or `clang` on Linux.
- **Internet access for the first build.** The `v8` crate's build script downloads V8 as a prebuilt library (41 MB) from [denoland/rusty_v8](https://github.com/denoland/rusty_v8/releases), using `curl`, Python or Deno. Its SHA-256 is pinned in [`.cargo/config.toml`](../.cargo/config.toml), and a file that doesn't match fails the build. To build offline, put the file somewhere and set `RUSTY_V8_ARCHIVE` to its path.
- **A GPU driver supported by `wgpu`:** Vulkan or DirectX 12 on Windows, Metal on macOS, Vulkan on Linux.
- **Linux only:** the `winit` windowing libraries, for example on Debian/Ubuntu:
  ```sh
  sudo apt install libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev mesa-vulkan-drivers
  ```

> **Platform status.** Oxide is developed and tested on Windows 11. On another platform or CPU, set `RUSTY_V8_ARCHIVE_SHA256` to the hash of that platform's V8 file (the pinned one is for x86-64 Windows). The macOS window code has not been compiled, Linux is untested, and the renderer sandbox is applied only on Windows.

## Build and run

```sh
git clone https://github.com/itsSerotini/oxide.git
cd oxide

cargo build --release
cargo run --release                                   # open the browser window
cargo run --release -- news.ycombinator.com example.com   # open URLs in tabs at startup
cargo run --release -- --open-link https://example.com    # as another program does: in an open window if there is one
```

Debug builds (`cargo run`) are usable: workspace crates build at `opt-level = 1` and dependencies at `opt-level = 3`.

Headless mode loads a page without a window and prints timings and the styled DOM, which is useful for debugging:

```sh
cargo run -- --dump <url> [--width N] [--lines N]   # fetch, parse, style and lay out
cargo run -- --dump <url> --js                      # also run the page's scripts until they settle
cargo run -- --dump <url> --click <selector>        # also click an element through the page's JS
cargo run -- --dump <url> --js --type <text>        # also type into the focused element
```

| Environment variable | Effect |
|---|---|
| `OXIDE_LOG` | Log filter, e.g. `debug`, `trace` or `info,js=debug` (page console output) |
| `OXIDE_PROFILE` | Profile folder (default: `%LOCALAPPDATA%\Oxide\Profile` on Windows, the XDG data directory elsewhere) |
| `OXIDE_SINGLE_PROCESS` | Run pages on threads instead of renderer processes |
| `OXIDE_TRACE_DOM` | Log destructive DOM operations performed by scripts |
| `OXIDE_SAMPLE` | Profile the page thread into this file (Windows release builds, with `OXIDE_SINGLE_PROCESS=1`) |
| `OXIDE_CAPTURE` | Testing: keep the window off-screen and write its next frame to this PNG whenever `<file>.want` exists. The file may hold orders (`open`, `click`, `drag`, `type`, `key`, `wait` and more, see `crates/oxide-ui/src/capture.rs`) |
| `OXIDE_SETUP_LOOK` | Testing, with `OXIDE_CAPTURE`, which counts for the setup program too: `dark` or `light` |
| `OXIDE_CHOOSE` | Testing, with `OXIDE_CAPTURE`: the files a page gets when it asks for some (`path;path`), instead of a window of the system |
| `OXIDE_V8_FLAGS` | Flags for V8, e.g. `--jitless` |

## Tests

```sh
cargo test --workspace                     # unit and integration tests
cargo test -p oxide-net -- --ignored       # tests that need the live network
cargo clippy --workspace --all-targets
cargo run --release -p oxide-wpt           # web platform tests, compared with the recorded results
cargo run --release -p oxide-sites         # 50 sites in Oxide and in Edge, side by side (Windows, live network)
cargo run --release -p oxide-sites -- --times 5 uol terra   # how long until a page is there, Edge and Oxide in turn
```

The last but one runs a pinned subset of [web-platform-tests](https://github.com/web-platform-tests/wpt), which it fetches into `target/wpt` the first time. It fails when a test that passed stops passing. `-- dom/nodes -v` runs some of them and prints why they fail; `-- --update` records new results in `crates/oxide-wpt/expectations.txt`.

On Windows, a running `oxide.exe` locks the binary and makes builds of the `oxide` crate fail with "Access is denied"; close the browser first, or use `cargo test --workspace --exclude oxide`.

## The crates

```
URL ─► oxide-net ─► oxide-html ─► oxide-css ─► oxide-layout ─► DisplayList ─► oxide-gfx ─► wgpu
       fetch,       tokenize,     parse,       box tree,       paint items,   quads, text,
       TLS, cache   tree build    cascade      block/inline/   hit regions    images
                                               flex/table
```

`oxide-core` drives this pipeline: it fetches and parses the document, loads stylesheets and images, and runs the cascade on a Tokio runtime. The resulting `Page` is shared with the UI thread, which lays it out and paints it through `oxide-gfx`. Scripts run in a per-tab renderer process; a broker thread in the browser applies their DOM updates, restyles, and publishes new page snapshots for layout.

| Crate | Responsibility |
|---|---|
| [`oxide`](../crates/oxide) | Binary entry point: CLI, logging, renderer-process dispatch, Windows `.exe` icon |
| [`oxide-ui`](../crates/oxide-ui) | Window and event loop (`winit`), design tokens, immediate-mode UI, sidebar, command palette, internal pages, page view |
| [`oxide-gfx`](../crates/oxide-gfx) | `wgpu` renderer: SDF quads, text via `glyphon`, image textures, layered scenes |
| [`oxide-core`](../crates/oxide-core) | Browser model (tabs, workspaces, history), load pipeline, image loading, renderer processes, IPC, sandbox, profile storage |
| [`oxide-net`](../crates/oxide-net) | HTTP client, TLS, HTTP cache, cookie jar, charset decoding |
| [`oxide-html`](../crates/oxide-html) | HTML tokenizer, tree builder, arena DOM and its mutation API, form state |
| [`oxide-css`](../crates/oxide-css) | CSS tokenizer and parser, selectors, media queries, values, cascade |
| [`oxide-layout`](../crates/oxide-layout) | Box generation, layout algorithms, display list |
| [`oxide-media`](../crates/oxide-media) | MP4 and WebM demuxers, Media Source buffers, decoding and sound output |
| [`oxide-setup`](../crates/oxide-setup) | Windows installer, the package format and signed release notes |
| [`oxide-bench`](../crates/oxide-bench) | Benchmarks |
| [`oxide-wpt`](../crates/oxide-wpt) | Runs the web platform tests and compares them with the recorded results |
| [`oxide-sites`](../crates/oxide-sites) | Takes pictures of known sites in Oxide and in Edge and puts them side by side; `marks.txt` says how they looked |
| [`oxide-js`](../crates/oxide-js) | JavaScript runtime on V8 behind Oxide's own engine interface, native DOM primitives and the JS prelude that builds the Web API |

All third-party dependencies are pinned once in the root [`Cargo.toml`](../Cargo.toml) and inherited by the member crates.

## Rules of the house

- Read [`HANDOFF.md`](../HANDOFF.md) first: it describes the architecture, the cross-crate contracts (such as `NodeId` as the join key and the coordinate spaces) and the known pitfalls.
- Keep `cargo test --workspace` passing and `cargo clippy --workspace --all-targets` free of warnings.
- Add third-party dependencies only through `[workspace.dependencies]` in the root `Cargo.toml`.
- Chrome visuals come from the design tokens in `crates/oxide-ui/src/tokens.rs`, and UI icons are code-drawn strokes in `crates/oxide-ui/src/icons.rs`; don't add icon files or hard-coded colours.
- Treat messages from renderer processes as untrusted input, and never write to stdout from code that can run in a renderer: stdout carries the IPC stream.
- After changes to IPC, the renderer, the broker or the sandbox, run both `oxide-core`'s tests (single-process mode) and `crates/oxide/tests/renderer_process.rs` (real processes).

## The Windows installer, and releases

`OxideSetup.exe` installs Oxide for the current user and adds it to the browsers Windows offers for links. To make one, and to publish a release: [release/README.md](../release/README.md). How updates work: [HANDOFF.md](../HANDOFF.md) §6x.

A build of your own never looks for updates: it knows no key and no address. `release\try.ps1` makes two that do, with a key of their own and a server on your computer, and tries installing, updating, going back and removing in a folder of its own. `oxide --self-test` is what the setup program asks a new version before anyone uses it: it shows a page to itself, without a window or a profile, and ends with 0 if that went well.

## Measuring

Build with `cargo build --release -p oxide -p oxide-bench --examples --bins`: the examples start the `oxide.exe` beside them. Measure two builds in turn and several times, with nothing else building.

| Example | What it measures |
|---|---|
| `starts` | How long a page, its process and a worker take to start |
| `page_load <url> <selector> <count> [profile]` | A visit. With the same profile twice, the second one has a cache |
| `scroll [url] [seconds]` | Frames while scrolling; `--parts`, `--moving`, and `--compare` checks that nothing is painted wrong |
| `changes <url>` | Small changes of a page |

`OXIDE_LOG=info` shows how long each large script took to compile and run, and whether it was kept (`slow script … kept=true`).

## Updating V8

V8 gets security fixes about once a month, and a browser should follow them. On the third of each month (or when started by hand: *Actions → V8 update → Run workflow*) a GitHub workflow looks for a newer release, does steps 1 to 3 below, and leaves the result on a branch `v8-update/<version>` with a summary in its commit message, whether the checks passed or not. It merges nothing: steps 4 to 6 and the merge are for a person. A red run means that a check failed. To update by hand:

1. In the root `Cargo.toml`, set `v8 = "=<version>"` to the newest [`v8` release](https://crates.io/crates/v8).
2. On that version's [GitHub release](https://github.com/denoland/rusty_v8/releases), copy the published SHA-256 of `rusty_v8_release_x86_64-pc-windows-msvc.lib.gz` into `.cargo/config.toml`, and that of `librusty_v8_release_x86_64-unknown-linux-gnu.a.gz` into `.github/v8-linux.sha256` (or `python .github/scripts/v8_update.py find`, then `apply`).
3. Run `cargo update -p v8`, `cargo test --workspace`, clippy, the web platform tests and `cargo +1.91 check --workspace --all-targets`. The crate declares no minimum Rust version, so an update can raise it.
4. Try without `--no-turboshaft-loop-unrolling` in `crates/oxide-js/src/engine/v8/platform.rs`: if `the_time_limit_stops_every_kind_of_loop` passes, V8 fixed that bug and the flag can go.
5. Check that [`licenses/V8.txt`](../licenses/V8.txt) still covers what the library contains, and update the version in it.
6. Load a few real sites, and play a video. The snapshot of Oxide's own scripts is made anew by the build, and what was kept of the scripts of sites no longer counts: nothing to do for either.
