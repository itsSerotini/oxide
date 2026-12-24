<div align="center">

<img src="assets/icon/oxide-icon.svg" alt="Oxide" width="128" height="128">

# Oxide

A web browser engine and shell written from scratch in Rust, with a GPU rendering pipeline built on `wgpu`.

[![Rust 2024](https://img.shields.io/badge/rust-2024_edition-orange?logo=rust)](https://doc.rust-lang.org/edition-guide/rust-2024/)
[![MSRV 1.91](https://img.shields.io/badge/MSRV-1.91-orange)](Cargo.toml)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue)](LICENSE.txt)
![Status: pre-alpha](https://img.shields.io/badge/status-pre--alpha-lightgrey)

</div>

---

## Overview

Oxide is an experimental browser in which every stage of the page pipeline, from the HTML tokenizer to the layout engine, is written for this project. Third-party crates supply the foundations — `hyper` and `rustls` for transport, `wgpu` and `glyphon` for the GPU and text, V8 for JavaScript and WebAssembly, SQLite for storage — while parsing, the cascade, layout, painting and the browser UI are Oxide's own.

The browser chrome is a custom immediate-mode UI drawn by the same `wgpu` renderer as page content: a collapsible, resizable sidebar with tree-style tabs and workspaces, a floating command palette, split view and a zen mode. All chrome visuals come from a single set of design tokens.

Oxide is a pre-alpha project. Real pages such as Hacker News and Wikipedia load, run their scripts and respond to input, but large parts of the web platform are still missing (see [Known limitations](#known-limitations)). Development and testing happen on Windows 11; other platforms have not been verified.

## Download

Releases for Windows 11 (64 bit) are on the [releases page](https://github.com/itsSerotini/oxide/releases): get `OxideSetup.exe` and open it. It installs for you alone, without an administrator. Windows warns that it doesn't know the program, as the package has no certificate. How a release is made: [release/README.md](release/README.md).

## Features

What is implemented today, by subsystem.

**Networking** (`oxide-net`)
- HTTP/1.1 and HTTP/2 over `hyper`, negotiated with ALPN; TLS via `rustls` with the `aws-lc-rs` provider and post-quantum key exchange (X25519MLKEM768) where the server supports it.
- HTTPS-Only mode by default: `http://` URLs and redirects are upgraded. It can be loosened for all sites or for one.
- Redirects (up to 20), timeouts, a 32 MiB body cap, streaming progress, and gzip/deflate/brotli decoding.
- HTTP cache with revalidation (`ETag`, `Last-Modified`) and `Vary`: a 64 MiB in-memory LRU backed by a 256 MB on-disk tier.
- Cookie jar partitioned by top-level site (registrable domain from the public-suffix list), with `SameSite`, `Secure`, `HttpOnly` and persistent cookies; cookies for a public suffix are refused.
- CORS for script requests, including preflights and credentialed requests.
- WebSocket client connections (RFC 6455) for pages, made by the browser with the page's cookies, origin and HTTPS policy.
- Ad and tracker blocking for every kind of request, with EasyList, EasyPrivacy, 13 more lists to pick from and your own rules. The lists update themselves. The shield next to the star counts what was blocked; its panel says what and by which list, and turns it off for a site or everywhere.
- Charset detection: BOM, `Content-Type`, `<meta>` prescan, then UTF-8.

**HTML and CSS** (`oxide-html`, `oxide-css`)
- Byte-oriented HTML5 tokenizer and an error-tolerant tree builder producing an arena DOM, with a mutation API for scripts.
- CSS Syntax Level 3 tokenizer and parser; `@media` and `@import` (fetched concurrently).
- Selectors: type, class, id, attribute (all operators), combinators, structural pseudo-classes, `:not()`/`:is()`/`:where()`, `::before`/`::after`, and live `:hover`, `:active`, `:focus` and `:focus-visible`.
- Media Queries Level 4, including range syntax and `prefers-color-scheme`.
- `calc()`/`min()`/`max()`/`clamp()`, custom properties with `var()`, modern and legacy colour syntax.
- Cascade with origins, `!important`, presentational hints and quirks-mode table rules; selector matching runs in parallel with `rayon`. Hover and focus changes restyle incrementally.
- Shadow DOM style scoping: each shadow tree's `<style>` sheets apply inside it only, with `:host`, `:host()` and `::slotted()`.

**Layout** (`oxide-layout`)
- Block flow with margin collapsing, floats and block formatting contexts.
- Inline layout: `white-space` modes, line breaking, baseline alignment, inline backgrounds and borders.
- Flexbox (row/column, wrap, grow/shrink, gaps, alignment) including `align-content`, CSS Grid (tracks with `fr`, `minmax()` and `repeat(auto-fill)`, named areas, auto-placement), automatic table layout with `colspan`, `rowspan` and `border-collapse`, and relative, absolute and fixed positioning with `z-index`.
- `text-align: justify`, `overflow-wrap` and `word-break`; scroll containers (`overflow: auto`) that scroll with the wheel.
- Layout runs on its own thread; media queries and viewport units follow the window size.
- Overflow clipping, list markers, replaced elements (images, form controls) and a flat display list with hit-testing regions.
- Iframes laid out and painted inside their box, in the page's paint order; modal dialogs on top of everything; shadow hosts render their flat tree (slots, fallback content).
- Multi-line `<textarea>` with wrapping, scrolling to the caret, selections and IME composition.

**Rendering** (`oxide-gfx`)
- A single instanced SDF pipeline for rounded rectangles, borders, gradients, soft shadows and stroked icons.
- Text shaping and rasterisation through `glyphon` / cosmic-text, with a shared glyph atlas and shaping caches.
- Images as GPU textures: PNG, JPEG, GIF (first frame), WebP, ICO, BMP, SVG via `resvg`, and `data:` URLs; `background-image` and `mask-image` with size, position and repeat.
- Linear, radial and repeating gradients, `box-shadow`, per-corner `border-radius`, 2D `transform` (translate and scale) and `@font-face` web fonts (WOFF2, WOFF, TrueType, OpenType).
- CSS transitions, `@keyframes` animations and `element.animate()`; `transform` and `opacity` move without a layout.
- On-demand rendering with FIFO (vsync) presentation; an idle window draws nothing, and only what changed is painted again.

**JavaScript and interaction** (`oxide-js`, `oxide-core`)
- V8 with a per-page event loop: timers, `requestAnimationFrame`, promises and microtasks, `DOMContentLoaded` and `load`.
- WebAssembly (including streaming compilation), `Intl`, and dedicated Web Workers.
- A time limit per script task and a memory limit per page: a runaway page fails alone.
- ES modules (`<script type=module>`, `import`, dynamic `import()`, import maps), custom elements and Shadow DOM.
- DOM bindings for nodes, events (capture and bubble), `classList`, `dataset`, `style`, `innerHTML`, `MutationObserver`, `fetch`/`XMLHttpRequest` with byte-exact bodies, `URL`, `FormData`, `Blob`, `TextEncoder`/`TextDecoder`, `localStorage` (persisted per origin), `WebSocket`, canvas 2D and more.
- Iframes: frames of the page's own origin share its renderer and can be reached by scripts; other origins and sandboxed frames run in their own process, and `postMessage` to them goes through the browser, which checks origins.
- `document.write`, `<dialog>`, the session history (`pushState`, `popstate`, Back and Forward within a page), and typing in date and time fields.
- Pointer, focus and keyboard events routed to the page; editable text fields with click-to-place caret, selection, copy/cut/paste and IME; a `<select>` popup; keyboard scrolling; checkboxes, radios, labels and GET/POST form submission.

**Process isolation and persistence**
- Each loaded tab runs its DOM and scripts in a separate renderer process (`oxide --renderer`) that talks to the browser over length-prefixed `postcard` frames, which the browser decodes as untrusted input. On Windows that process has no network and can't read your files. Networking, cookies, styling, layout and painting stay in the browser process.
- On Windows, renderers drop their privileges, run at Low integrity and sit in a job object with memory and UI limits. A crashed renderer shows a recovery page without affecting other tabs; a hung one is flagged after 10 s (Wait / Stop page) and stopped after 30 s.
- A SQLite profile stores history, bookmarks, the open session (workspaces, tab groups, back/forward lists), persistent cookies and each site's `localStorage` (partitioned by top-level site). The tabs of every window are restored on start. Its databases are schema-versioned and migrate in place. "Clear Browsing Data" removes history and cached files for a time range, and cookies with site storage.

**Video and sound** (`oxide-media`)
- MP4 (H.264, AAC) and WebM (VP8, VP9, AV1; Vorbis, Opus) files and Media Source Extensions, decoded by Windows in hardware where it can. VP9 and AV1 need Windows' decoder for them.

**Browser UI** (`oxide-ui`)
- Collapsible, resizable sidebar with navigation controls, omnibox, pinned essentials, workspaces and tree-style tab groups.
- Floating command palette (`Ctrl+K` / `Ctrl+L`) with fuzzy search over open tabs, commands, workspaces, bookmarks and history; text that isn't a URL is searched with the engine you choose (DuckDuckGo by default), and an engine's keyword picks another for one search.
- Split view, zen (fullscreen) mode, dark and light themes, background-tab hibernation after 10 minutes.
- Downloads (`Ctrl+J`): progress, cancel, open and show in folder. One that broke off goes on where it stopped, also after a restart, if the server can tell that it still has the same file; otherwise it starts over. Links, images and pages can be saved under a name you choose. No existing file is overwritten unless you say so, and a page that saves several files at once has to ask.
- Several windows (`Ctrl+N`), each with its own tabs. All that were open come back on the next start, also after a crash. "Close All Windows" closes them together.
- **Settings** (`oxide://settings`, the gear next to the star, or `Ctrl+,`), with a search. They apply at once, in every window, and one file takes them all to another profile:
  - Look: themes, every colour, fonts, sizes, corners and motion; save, export and import a theme.
  - Layout: tabs left, right or along the top, where the address is, and which buttons are where.
  - Shortcuts for every command.
  - Search engines, what opens at start, the new-tab and home pages, downloads, page zoom, page fonts and languages.
  - Cookies, HTTPS, autoplay, pop-ups and clearing on exit, with exceptions for single sites.
- Page zoom (`Ctrl++`, `Ctrl+-`, `Ctrl+0`, or `Ctrl` and the wheel), kept for each site.
- Tabs that a page opens by itself are blocked and announced; you can let them through.
- A context menu for links, images and the page itself.
- Can be the default browser (Windows): the installer puts Oxide on the system's list, and *Settings → General* leads to the system's page where you choose it. Links from other programs open in the window you used last.
- Internal pages: `oxide://newtab`, `oxide://about`, and `oxide://tokens`, a live specimen of the design system.
- Docked DevTools (`F12`): an Elements panel with the DOM tree, computed styles and an element picker; a Console that shows the page's output and runs JavaScript in it; and a Network panel with a waterfall. `oxide --devtools` opens it at startup.

## Architecture

```
URL ─► oxide-net ─► oxide-html ─► oxide-css ─► oxide-layout ─► DisplayList ─► oxide-gfx ─► wgpu
       fetch,       tokenize,     parse,       box tree,       paint items,   quads, text,
       TLS, cache   tree build    cascade      block/inline/   hit regions    images
                                               flex/table
```

`oxide-core` drives this pipeline: it fetches and parses the document, loads stylesheets and images, and runs the cascade on a Tokio runtime. The resulting `Page` is shared with the UI thread, which lays it out and paints it through `oxide-gfx`. Scripts run in a per-tab renderer process; a broker thread in the browser applies their DOM updates, restyles, and publishes new page snapshots for layout.

| Crate | Responsibility |
|---|---|
| [`oxide`](crates/oxide) | Binary entry point: CLI, logging, renderer-process dispatch, Windows `.exe` icon |
| [`oxide-ui`](crates/oxide-ui) | Window and event loop (`winit`), design tokens, immediate-mode UI, sidebar, command palette, internal pages, page view |
| [`oxide-gfx`](crates/oxide-gfx) | `wgpu` renderer: SDF quads, text via `glyphon`, image textures, layered scenes |
| [`oxide-core`](crates/oxide-core) | Browser model (tabs, workspaces, history), load pipeline, image loading, renderer processes, IPC, sandbox, profile storage |
| [`oxide-net`](crates/oxide-net) | HTTP client, TLS, HTTP cache, cookie jar, charset decoding |
| [`oxide-html`](crates/oxide-html) | HTML tokenizer, tree builder, arena DOM and its mutation API, form state |
| [`oxide-css`](crates/oxide-css) | CSS tokenizer and parser, selectors, media queries, values, cascade |
| [`oxide-layout`](crates/oxide-layout) | Box generation, layout algorithms, display list |
| [`oxide-media`](crates/oxide-media) | MP4 and WebM demuxers, Media Source buffers, decoding and sound output |
| [`oxide-setup`](crates/oxide-setup) | Windows installer, the package format and signed release notes |
| [`oxide-js`](crates/oxide-js) | JavaScript runtime on V8 behind Oxide's own engine interface, native DOM primitives and the JS prelude that builds the Web API |

All third-party dependencies are pinned once in the root [`Cargo.toml`](Cargo.toml) and inherited by the member crates.

## Getting started

### Prerequisites

- **Rust** 1.91 or newer (edition 2024), installed via [rustup](https://rustup.rs).
- **A C compiler.** `aws-lc-rs` (TLS) and the bundled SQLite are compiled from C sources: MSVC Build Tools on Windows, Xcode Command Line Tools on macOS, `gcc` or `clang` on Linux.
- **Internet access for the first build.** The `v8` crate's build script downloads V8 as a prebuilt library (41 MB) from [denoland/rusty_v8](https://github.com/denoland/rusty_v8/releases), using `curl`, Python or Deno. Its SHA-256 is pinned in [`.cargo/config.toml`](.cargo/config.toml), and a file that doesn't match fails the build. To build offline, put the file somewhere and set `RUSTY_V8_ARCHIVE` to its path.
- **A GPU driver supported by `wgpu`:** Vulkan or DirectX 12 on Windows, Metal on macOS, Vulkan on Linux.
- **Linux only:** the `winit` windowing libraries, for example on Debian/Ubuntu:
  ```sh
  sudo apt install libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev mesa-vulkan-drivers
  ```

> **Platform status.** Oxide is developed and tested on Windows 11. On another platform or CPU, set `RUSTY_V8_ARCHIVE_SHA256` to the hash of that platform's V8 file (the pinned one is for x86-64 Windows). The macOS window code has not been compiled, Linux is untested, and the renderer sandbox is applied only on Windows.

### Build and run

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
| `OXIDE_CAPTURE` | Testing: keep the window off-screen and write its next frame to this PNG whenever `<file>.want` exists |
| `OXIDE_V8_FLAGS` | Flags for V8, e.g. `--jitless` |

### Tests

```sh
cargo test --workspace                     # unit and integration tests
cargo test -p oxide-net -- --ignored       # tests that need the live network
cargo clippy --workspace --all-targets
cargo run --release -p oxide-wpt           # web platform tests, compared with the recorded results
```

The last one runs a pinned subset of [web-platform-tests](https://github.com/web-platform-tests/wpt), which it fetches into `target/wpt` the first time. It fails when a test that passed stops passing. `-- dom/nodes -v` runs some of them and prints why they fail; `-- --update` records new results in `crates/oxide-wpt/expectations.txt`.

On Windows, a running `oxide.exe` locks the binary and makes builds of the `oxide` crate fail with "Access is denied"; close the browser first, or use `cargo test --workspace --exclude oxide`.

### Updating V8

V8 gets security fixes about once a month, and a browser should follow them. On the third of each month (or when started by hand: *Actions → V8 update → Run workflow*) a GitHub workflow looks for a newer release, does steps 1 to 3 below, and leaves the result on a branch `v8-update/<version>` with a summary in its commit message, whether the checks passed or not. It merges nothing: steps 4 to 6 and the merge are for a person. A red run means that a check failed. To update by hand:

1. In the root `Cargo.toml`, set `v8 = "=<version>"` to the newest [`v8` release](https://crates.io/crates/v8).
2. On that version's [GitHub release](https://github.com/denoland/rusty_v8/releases), copy the published SHA-256 of `rusty_v8_release_x86_64-pc-windows-msvc.lib.gz` into `.cargo/config.toml`, and that of `librusty_v8_release_x86_64-unknown-linux-gnu.a.gz` into `.github/v8-linux.sha256` (or `python .github/scripts/v8_update.py find`, then `apply`).
3. Run `cargo update -p v8`, `cargo test --workspace`, clippy, the web platform tests and `cargo +1.91 check --workspace --all-targets`. The crate declares no minimum Rust version, so an update can raise it.
4. Try without `--no-turboshaft-loop-unrolling` in `crates/oxide-js/src/engine/v8/platform.rs`: if `the_time_limit_stops_every_kind_of_loop` passes, V8 fixed that bug and the flag can go.
5. Check that [`licenses/V8.txt`](licenses/V8.txt) still covers what the library contains, and update the version in it.
6. Load a few real sites, and play a video.

### Windows installer

```bash
cargo build --release -p oxide -p oxide-setup
target/release/oxide-pack build target/release/oxide.exe target/release/oxide-setup.exe OxideSetup.exe
```

`OxideSetup.exe` installs Oxide for the current user, without administrator rights. It is removed in Windows' settings under *Installed apps*, which asks whether to delete history, bookmarks and the rest of the profile too. It also adds Oxide to the browsers Windows offers for links; removing Oxide takes it off that list. No release is published yet, and the file isn't signed, so Windows warns about it. How signed updates work is in [`HANDOFF.md`](HANDOFF.md) §6m.

### Keyboard shortcuts

These are the defaults; each can be changed under *Settings → Shortcuts*.

| Keys | Action |
|---|---|
| `Ctrl+K` | Command palette; results open in a new tab |
| `Ctrl+L` | Command palette prefilled with the current URL; navigates the current tab |
| `Ctrl+T` | New tab (opens the palette) |
| `Ctrl+N` | New window |
| `Ctrl+W` | Close tab |
| `Ctrl+R` / `F5` | Reload |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Alt+←` / `Alt+→` | Back / forward (mouse back/forward buttons also work) |
| `Ctrl+J` | Downloads |
| `Ctrl+,` | Settings |
| `Ctrl+D` | Bookmark the page |
| `Alt+Home` | Home page |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Page zoom |
| `Ctrl+B` | Collapse or expand the sidebar |
| `Ctrl+\` | Toggle split view |
| `Ctrl+Alt+S` / `F11` | Zen mode (fullscreen, chrome hidden) |
| `Alt+1` – `Alt+3` | Switch workspace |
| `Tab` / `Shift+Tab`, `Enter` / `Space` | Move keyboard focus through the chrome, activate |
| `F12` / `Ctrl+Shift+I` | Toggle DevTools |
| `Ctrl+Shift+C` | Inspect an element (DevTools picker) |
| `Ctrl+Shift+Del` | Clear browsing data |
| `Esc` | Leave zen mode, clear focus |
| `Ctrl+click` on a link | Open in a new tab |

Inside the command palette, `↑`/`↓` or `Tab` move the selection, `Enter` opens it and `Esc` closes the palette. Keys not claimed by a browser shortcut go to the page that was clicked last (or the active tab): `Ctrl+C`/`Ctrl+X`/`Ctrl+V` copy, cut and paste, arrows, `Page Up`/`Page Down`, `Space` and `Home`/`End` scroll, and an open `<select>` popup takes `↑`/`↓`, `Enter` and `Esc`.

## Roadmap

- [x] **Phase 1 — Shell and rendering foundation:** `winit` window, `wgpu` renderer, text, design tokens, immediate-mode UI, sidebar, tabs and workspaces, command palette, split view, zen mode.
- [x] **Phase 2 — Networking and parsing:** HTTP/1.1 and HTTP/2 with TLS, HTTPS-Only, cache, cookies, HTML5 parsing, CSS parsing and the cascade.
- [x] **Phase 3 — Layout and painting:** block, inline, float, flex, table and positioned layout, display list, GPU painting, images, links.
- [x] **Phase 4 — JavaScript and interaction:** script runtime (Boa then, V8 since Phase 11), per-tab event loop, DOM bindings, pointer/keyboard/focus events, form controls and submission, CORS.
- [x] **Phase 5 — Isolation, persistence and tooling** *(sandboxing beyond Windows still open)*
  - [x] Renderer processes with IPC and crash recovery
  - [x] Windows sandbox (Low integrity, dropped privileges, job object; since Phase 15 an AppContainer without network or access to your files)
  - [x] SQLite profile: history, bookmarks, session restore, persistent cookies
  - [x] Disk-backed HTTP cache
  - [x] Docked DevTools (DOM tree, computed styles, element picker, console, network log)
  - [x] UI for clearing browsing data
  - [x] Renderer hang detection
  - [ ] Sandboxing on macOS and Linux
- [x] **Phase 6 — Layout fidelity and responsiveness:** media queries on resize, geometry APIs from real layout, off-thread layout, gradients, shadows, transforms, web fonts, CSS Grid, justify, word breaking, `rowspan`, `border-collapse`, scroll containers.
- [x] **Phase 7 — Platform and input:** ES modules, iframes with their own renderers, custom elements and Shadow DOM, multi-line text areas, caret placement, text selection, clipboard, a `<select>` popup, keyboard scrolling, inline focus rings, IME, WebSockets, persistent `localStorage`, byte-exact `fetch` bodies and canvas 2D.
- [x] **Phases 8–10 — Real sites, video and speed:** Google and YouTube, H.264/AAC playback with Media Source Extensions, dedicated Web Workers, benchmarks.
- [x] **Phase 11 — V8:** replaces the Boa engine; YouTube's results show in about a quarter of the time.
- [x] **Phase 12 — Real sites:** styles added by scripts, the CSSOM and many smaller Web APIs; plain MP4 files play to the end, and video, sound and picture files open by themselves.
- [x] **Phase 13 — YouTube's watch page:** its title, buttons and player controls show and work; ellipses, line clamping and grids that scroll; less memory for pages with much CSS.
- [x] **Phase 14 — Using websites:** menus, dialogs, search boxes and lists that load more work on real sites; scripts reach frames of their own origin; web platform tests in CI.
- [x] **Phase 15 — Stronger security:** page processes without network or access to your files, checks on all they say, pages that can't end the browser, and a monthly V8 update job.
- [x] **Phase 16 — Everyday features:** downloads, an ad blocker, WebM video, and a Windows installer with signed updates (no release published yet).
- [x] **Phase 17 — Smoothness:** only what changed is styled, laid out and painted again; CSS values animate.
- [x] **Phase 18 — Settings:** a settings page for the look, layout, shortcuts, behaviour and privacy, and the ad blocker's panel.

- [ ] **Phase 19 — First release:** downloads that go on, every window's tabs back after a restart, and Oxide as the default browser are done; trying it on a clean Windows and publishing it are next (see [`NEXT_STEPS.md`](NEXT_STEPS.md)).

## Known limitations

A non-exhaustive list; [`HANDOFF.md`](HANDOFF.md) documents the current state in detail.

- **CSS:** no rotated or skewed transforms, inset shadows or multiple background layers; Grid has no named lines or `dense` packing; `lab()`/`oklch()`/`color-mix()` are not supported.
- **Layout:** no inline SVG; scroll containers scroll vertically only.
- **JavaScript:** `import()` of a module that isn't loaded yet blocks the page until it arrives; no customized built-in elements, popover API or WebGL; `window.open` returns nothing; canvas can't draw `<img>` or `<video>` and has no shadows, patterns or text shaping.
- **Input:** no double-click word selection or `window.getSelection()`; no `<select multiple>` list box; textarea Up/Down follow the text's own lines, not the wrapped ones.
- **Network:** no HTTP/3; a saved page is its HTML alone, without its images and styles; the HTTP cache keeps one `Vary` variant per URL.
- **Platforms:** see [Platform status](#prerequisites) above.

## Contributing

Oxide is at an early stage, and the internal APIs change often. Before larger changes, please open an issue to discuss the approach.

- Read [`HANDOFF.md`](HANDOFF.md) first: it describes the architecture, the cross-crate contracts (such as `NodeId` as the join key and the coordinate spaces) and the known pitfalls.
- Keep `cargo test --workspace` passing and `cargo clippy --workspace --all-targets` free of warnings.
- Add third-party dependencies only through `[workspace.dependencies]` in the root `Cargo.toml`.
- Chrome visuals come from the design tokens in `crates/oxide-ui/src/tokens.rs`, and UI icons are code-drawn strokes in `crates/oxide-ui/src/icons.rs`; don't add icon files or hard-coded colours.
- Treat messages from renderer processes as untrusted input, and never write to stdout from code that can run in a renderer: stdout carries the IPC stream.
- After changes to IPC, the renderer, the broker or the sandbox, run both `oxide-core`'s tests (single-process mode) and `crates/oxide/tests/renderer_process.rs` (real processes).

## License

Oxide is licensed under the [Mozilla Public License 2.0](LICENSE.txt). It contains V8, whose licences are in [`licenses/V8.txt`](licenses/V8.txt); ship that file with every build.
