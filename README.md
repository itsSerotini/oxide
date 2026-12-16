# Oxide

A web browser written from scratch in Rust. **Phase 4: pages run JavaScript (Boa) against a live DOM, with an event loop per tab, on top of the Phase 3 fetch → style → layout → GPU paint pipeline.**

```
cargo run                                   # browser window (OXIDE_LOG=debug for more logging)
cargo run -- https://news.ycombinator.com   # open URLs at startup
cargo run -- --dump en.wikipedia.org        # headless: fetch, parse, style, lay out; print timings and the styled DOM
cargo run -- --dump <url> --js              # same, after page scripts have run and settled
cargo run -- --dump <url> --click 'a#x'     # also click an element through the page's JS and report the outcome
cargo test --workspace                      # add `-p oxide-net -- --ignored` for live-network tests
```

## Workspace

| Crate | Phase | Status |
|---|---|---|
| `oxide` | 1 | Binary entry point, `tracing` setup |
| `oxide-ui` | 1 | Design tokens, immediate-mode UI, chrome, command palette, window loop |
| `oxide-gfx` | 1 | wgpu renderer: SDF rounded rects / hairlines / shadows / capsule strokes + glyphon text, layered scenes |
| `oxide-core` | 1–2 | Browser model (workspaces, tabs, history, hibernation) and the page pipeline: fetch → decode → parse → stylesheets → cascade, on Tokio |
| `oxide-net` | 2 | HTTP/1.1 + HTTP/2 (hyper, rustls + aws-lc-rs with post-quantum key exchange), HTTPS-Only, redirects, RFC 9111 memory cache, partitioned cookie jar, charset sniffing |
| `oxide-html` | 2 | Byte-oriented HTML5 tokenizer, error-tolerant tree builder, arena DOM with interned names |
| `oxide-css` | 2 | CSS Syntax L3, Selectors L4 subset, Media Queries L4, `calc()`/`min()`/`max()`/`clamp()`, colours, shorthands, `var()`, cascade with rayon-parallel matching |
| `oxide-layout` | 3 | Box tree (anonymous blocks, `::before`/`::after`, replaced elements), block flow with margin collapsing and floats, inline layout with line breaking and baseline alignment, flexbox, automatic tables, relative/absolute/fixed positioning, overflow clipping, list markers, display list with link regions |
| `oxide-js` | 4 | Stub |

Every third-party crate is pinned once in the root `Cargo.toml`, later phases included
(hyper/rustls/quinn, cssparser, boa_engine, rusqlite, ipc-channel). Entries no member uses yet are not built.

## Design system (`crates/oxide-ui/src/tokens.rs`)

- Neutral surface ramp `bg-canvas / bg-sidebar / bg-surface / bg-elevated / bg-hover`, dark and light.
- One accent, oxidised copper `#D96B43`, used only for focus rings, primary actions and progress.
- Brand: `assets/icon/` (app icon, mark, small-size favicon cut) is the window, taskbar and `.exe` icon (`crates/oxide/build.rs` generates the `.ico`) and the mark on `oxide://newtab` and `oxide://about` (`crates/oxide-ui/src/brand.rs`). Chrome icons stay code-drawn strokes.
- 1px hairlines (`rgba(255,255,255,.08)` / `rgba(0,0,0,.08)`); shadows only on the command palette.
- 4px grid, enforced by unit tests; type scale 13/12/11 in the chrome, mono for URLs and badges.
- One easing curve, `cubic-bezier(0.2, 0, 0, 1)`, at 120/160/180 ms; animations retarget without jumping.
- States: hover +4% luminance, pressed −2% and 0.98 scale, focus-visible 2px accent ring.

Open `oxide://tokens` (the first tab, or *Open Design System* in the palette) for a live specimen.

## Shortcuts

| | |
|---|---|
| `Ctrl K` / `Ctrl T` | Command palette, results open in a new tab |
| `Ctrl L` | Palette prefilled with the current URL, navigates this tab |
| `Ctrl B` | Collapse/expand the sidebar (viewport goes edge-to-edge) |
| `Ctrl Alt S` / `F11` | Zen mode: all chrome hidden, fullscreen |
| `Ctrl \` | Split view |
| `Ctrl W`, `Ctrl R`, `Alt ←/→`, `Ctrl Tab` | Close, reload, back/forward, cycle tabs |
| `Alt 1–3` | Switch workspace |
| `Tab` / `Shift Tab`, `Enter` | Keyboard focus through the chrome |

## Rendering notes

- Frames render on demand: input, a running animation, a page load or the caret timer schedule the next frame. An idle window draws nothing.
- Present mode is FIFO (vsync), so animations run at the display's refresh rate (120 Hz+ where available).
- Composition happens in sRGB space, as browsers do, so token alphas match their CSS meaning.
- Spans `ui.build`, `gfx.prepare`, `gfx.encode`, `text.shape` cover the frame. The sidebar badge shows CPU frame time, plus FPS while animating.

## Phase 2 status

Measured with `oxide --dump` on this machine:

| Page | Elements | Style rules | Parse | Cascade |
|---|---|---|---|---|
| example.com | 10 | 2 | 0.1 ms | 1 ms |
| news.ycombinator.com | 779 | 98 | 0.7 ms | 3 ms |
| en.wikipedia.org/wiki/Rust_(programming_language) | 9,839 | 1,470 | 8.5 ms | 37 ms |

Known gaps: no adoption-agency algorithm or foster parenting in the tree builder; only the
commonly used named character references; `:has()` and `:visited` parse but never match;
`@supports` blocks are always applied; no HTTP/3 or content blocking yet.

## Phase 3 status

Layout runs on the UI thread with the same shaper that paints (cosmic-text via glyphon), cached
per tab and viewport width. Measured with `oxide --dump` (first layout / re-layout):

| Page | Boxes | Paint items | Layout (cold / warm) |
|---|---|---|---|
| example.com | 3 | 3 | 10 ms / 0.02 ms |
| news.ycombinator.com | 462 | 484 | 26 ms / 1 ms |
| Wikipedia "Rust (programming language)" | 1,715 | 7,637 | ~90 ms / ~14 ms |

Painting culls to the viewport; links show a status pill and navigate on click (Ctrl-click opens
a new tab). Pages without a doctype get the quirks-mode table rule; legacy attributes
(`bgcolor`, `width`, `align`, `valign`, `cellpadding`, `cellspacing`, `<font>`, …) map to CSS.

Images load after the page is shown (up to 8 at a time) and are drawn as GPU textures: PNG, JPEG,
GIF (first frame), WebP, ICO and BMP via `image`, SVG via `resvg` at 2x, plus `data:` URLs.
`background-image` (size, position, repeat) and `mask-image` are painted; layout uses intrinsic
image sizes and keeps aspect ratios under `max-width`.

Known gaps: no gradients, multiple background layers, animated GIFs, `srcset` density selection
or inline `<svg>` rendering; CSS Grid is laid out as flexbox; no `rowspan`, `border-collapse`, `text-align:
justify` or `vertical-align` beyond the common cases; absolutely positioned
boxes use an approximate static position; the first layout of a large page (~90 ms) happens on
the UI thread.

## Phase 4 status

Every loaded page gets its own page thread (`oxide-core/src/script.rs`), scripts or not. The thread
owns a Boa context and a mutable copy of the DOM. Classic scripts (inline, `src`, `defer`/`async`
treated as in-order, `nomodule` fallbacks) run after first paint. Then `DOMContentLoaded` and
`load` fire, and the thread runs an event loop: timers, `requestAnimationFrame`, fetch completions,
dynamically inserted `<script src>`, and page clicks. Each time the DOM changes, the thread restyles
it and sends the UI a new page snapshot.

The DOM API is two layers: about 45 native primitives on node ids (`oxide-js/src/natives.rs`), and
a JS prelude (`prelude.js`) that builds the Web API on top. That prelude covers:

- nodes, elements, fragments, events (capture and bubble), inline `on*` handlers
- `classList`, `dataset`, `style`, `innerHTML`/`outerHTML`, selectors
- timers, `fetch`/`XMLHttpRequest` (GET), `URL`, `location`/`history`, storage
- `DOMParser` and `createHTMLDocument`

Clicks hit-test the display list to the element under the pointer. A click goes through the
page's handlers first, then the default action, such as following a link (unless
`preventDefault`).

| Page | Scripts | Run time |
|---|---|---|
| news.ycombinator.com | 1 | ~13 ms |
| Wikipedia "Rust (programming language)" | 4 (+ ResourceLoader modules) | ~100 ms |

Known gaps:

- **Input:** text fields are single-line (textarea line breaks show as spaces); no text selection, clipboard paste or IME; no `<select>` popup; no focus ring on inline elements (links); keys don't scroll the page.
- **APIs:** geometry APIs (`getBoundingClientRect`, `offset*`) return 0; no `document.write`, custom elements, Shadow DOM, iframes or WebSockets; canvas is a no-op stub; `fetch` response bodies are text (binary responses aren't byte-exact).
- **Not run or loaded:** ES modules are skipped; images inserted by script aren't fetched.
- **Viewport:** media queries are not re-evaluated on resize.
- **Styling:** `:hover`/`:focus` rules that reach siblings (`a:hover + b`) aren't restyled incrementally.
- **Process model:** scripts share the browser process (no sandbox yet).

### Interaction (Phase 4 polish)

- **Element state:** `:hover`, `:active`, `:focus`, `:focus-within` and `:focus-visible` match real state (plus `:required`/`:optional`/`:read-only`/`:read-write`). State lives outside the DOM; a hover publishes an incremental restyle that reuses the document (Wikipedia: 1–12 ms instead of a ~37 ms full cascade), and hovers that change no style publish nothing.
- **Pointer events:** the UI hit-tests every frame and sends hover, press and release to the page thread, which fires `mouseover`/`out`/`enter`/`leave`, `pointerdown`/`up`, `mousedown`/`up` and `click`. CSS `cursor` picks the mouse cursor.
- **Focus and keys:** a click focuses the nearest focusable element (with `focus`/`blur`/`focusin`/`focusout`), and Tab / Shift+Tab move through focusable elements. Keys not taken by browser shortcuts go to the last page clicked (`keydown`/`keypress`/`keyup`). The UA focus ring is a 2px copper `outline` (the `outline` property is new).
- **Text fields:** typing, Backspace/Delete (Ctrl for words), arrows, Home/End and `maxlength`, with `input` and `change` events and a caret; passwords are masked. Values live in a `FormState` next to the DOM (`.value` reads and writes it).
- **Forms:** checkboxes and radios toggle (and revert if the click is cancelled), labels forward clicks, Enter submits, and GET forms navigate with an `application/x-www-form-urlencoded` query. Checkboxes and radios are drawn natively in the accent colour.

### Compatibility quick wins

- **Compression:** requests advertise `gzip, deflate, br`, and responses are decoded (stacked codings too). Wikipedia's document now downloads in about half the time.
- **Requests with bodies:** `fetch`/XHR support any method, request headers (browser-controlled ones such as `Cookie` and `Host` are ignored) and bodies: strings, `URLSearchParams`, `FormData` (multipart), `Blob` and typed arrays. POST forms submit `application/x-www-form-urlencoded`, `multipart/form-data` or `text/plain`, and 303 (or 301/302 after POST) redirects continue as GET.
- **Same-origin policy:** same-origin requests send cookies. Cross-origin requests send `Origin`, and send cookies only with `credentials: 'include'` (which then needs `Access-Control-Allow-Credentials`). Non-simple cross-origin requests get an `OPTIONS` preflight. Responses are exposed only with a matching `Access-Control-Allow-Origin`, cross-origin headers are filtered to the safelist plus `Access-Control-Expose-Headers`, and `no-cors` responses are opaque.
- **Cookies for scripts:** `document.cookie` reads and writes the real (partitioned) cookie jar, minus `HttpOnly` cookies, which scripts can neither see nor overwrite.
- **New APIs:**
  - `MutationObserver` (real records, `subtree`, old values, async delivery)
  - `TextEncoder`/`TextDecoder` (UTF-8)
  - `Blob`, `File`, `FormData`, `Request`, `AbortController`/`AbortSignal`
  - `TreeWalker`/`NodeIterator`/`NodeFilter`, `MessageChannel`/`MessagePort`, same-window `postMessage`
  - `new Image()`/`Audio()`/`Option()`, `document.createEvent` with `init*Event`
  - a no-op canvas 2D context
- **Measured:** YouTube's script errors went from 6 (4 of them missing APIs) to 3. The remaining 3 are its Polymer/custom-elements bootstrap, which needs custom elements and Shadow DOM.

## Phase 5 status: persistence and disk cache

Phase 5 is process isolation, caching, persisted history and bookmarks, and DevTools. Done so far:

- **Profile folder:** `%LOCALAPPDATA%\Oxide\Profile` (Windows) or `~/.local/share/oxide/profile`; `OXIDE_PROFILE` overrides it. It holds SQLite databases (bundled `rusqlite`, WAL mode):
  - `browser.db`: history (visit counts, last visit), bookmarks, and the open session (workspaces, groups, essentials, every tab's back/forward list, active and split tabs, mute state).
  - `cookies.db`: persistent cookies (`Max-Age`/`Expires`), restored at start. Session cookies stay in memory, as in other browsers. `Expires=` dates are now honoured; previously only `Max-Age` was.
  - `Cache/http.db`: the HTTP cache's disk tier (256 MB, least-recently-used eviction). Memory misses fall through to it, and freshness carries across restarts.
- **Restore:** at start the last session comes back, with tabs unloaded and the active one loading immediately. The first run gets the demo session, with its history and bookmarks seeded into the profile.
- **Saving:** history and bookmark changes are written as they happen. The session is saved at most every 2 s when it changed, and on close.
- **Measured:** after a restart, Hacker News's stylesheet comes from disk in 2 ms instead of 1.5 s from the network.

Still to do in Phase 5: docked DevTools. There's no UI yet for clearing history, cookies or the cache (`NetClient::clear_cache`/`clear_cookies` and `Browser::clear_history` exist).

### Process isolation

Each loaded tab's page runs in its own renderer process, `oxide.exe --renderer`. The renderer holds the page's DOM and JavaScript and nothing else:

- **Browser side:** networking (with CORS), the cookie jar, styling, layout and painting stay in the browser. A per-tab broker thread restyles each update from the renderer off the UI thread: a full cascade after DOM changes, incremental after hover, focus or typing.
- **IPC:** length-prefixed `bincode` frames over the renderer's stdin/stdout. The renderer sends DOM snapshots, interaction state, and fetch, script-load and cookie requests. The browser answers cookie requests only for the page's own origin.
- **Sandbox (Windows):** a job object kills all renderers when the browser exits, caps each at 4 GB, and blocks clipboard, desktop and global-atom access. Before touching page content, each renderer disables its privileges and drops to Low integrity, so it can't write to the user's files. At startup it reports this; the log line is `renderer ready low_integrity=true privileges_dropped=true writes_blocked=true`.
- **Crashes:** a renderer that dies shows "This page crashed" with *Try again*; the browser and other tabs keep running.
- **Single process:** `OXIDE_SINGLE_PROCESS=1` runs pages as threads, as before (tests use this mode).
- **Measured:** Wikipedia's scripts run in about 70 ms in the renderer, against about 100 ms before, because styling moved off the page's thread. A renderer starts in about 10 ms.

Not yet: hang detection (a renderer stuck in a script loop isn't killed), no network-level sandbox (renderers simply have no network code, but aren't blocked from sockets), and sandbox restrictions only on Windows.
