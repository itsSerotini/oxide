# Oxide — Handoff after Phase 29

> Phase 4 is in §6; Phase 5 (persistence, process isolation, hang detection, DevTools, clearing data, cookie and cache fixes) is in §6b; Phase 6 (layout fidelity and responsiveness) is in §6c; Phase 7 (modules, iframes, web components, input, storage, WebSockets, canvas) is in §6d; Phase 8 (real sites: Google and YouTube) is in §6e; Phase 9 (video playback) is in §6f; Phase 10 (speed, Web Workers, paint and CSS gaps) is in §6g; Phase 11 (V8 replaces the Boa engine) is in §6h; Phases 12 to 14 (real sites, YouTube's watch page, using websites) are in §6i to §6k; Phase 15 (stronger security) is in §6l; Phase 16 (everyday features) is in §6m; Phase 17 (smoothness) is in §6n; Phase 18 (settings) is in §6o; the first part of Phase 19 (downloads that go on, windows, default browser) is in §6p; Phase 20 (tabs) is in §6q; Phase 21 (forms) is in §6r; Phase 25 (private windows, permissions, passwords) is in §6v; Phase 26 (modern CSS) is in §6w; Phase 27 (the installer, updates by themselves) is in §6x; next steps and gotchas are in §8. Sections 1–5 describe the Phase 3 pipeline the later phases build on; where they changed it they say so inline. Phase 28 (faster starts, less memory) is in §6y; Phase 29 (sites beside Edge, and how the two were put together) is in §6z.

Audited 2026-12-16 against the working tree; §6d, §1 and §8 updated 2026-12-18 after Phase 7; §6e, §1 and §8 updated the same day for Phase 8; §6f, §1 and §8 updated 2026-12-19 for Phase 9; §6g, §1 and §8 updated 2026-12-20 for Phase 10; §6h, §1, §2 and §8 updated 2026-12-22 for Phase 11; §6i, §1 and §8 updated the same day for Phase 12, and §6j, §1 and §8 for Phase 13; §6k, §1 and §8 updated 2026-12-23 for Phase 14, §6l, §1 and §8 the same day for Phase 15, and §6m, §1, §6l's table and §8 for Phase 16; §6n, §1, §3.3–§3.5, §5 and §8 updated 2026-12-24 for Phase 17, §6o, §1, §3.1 and §8 for Phase 18, §6p, §1 and §8 for Phase 19's first part, §6q for Phase 20 and §6r for Phase 21. Sections 6–6g describe Boa where they say so: that engine is gone, and §6h says what took its place. Everything below was checked in the code. Roadmap items not yet built are labelled as not built.

---

## 1. Project snapshot & current status

**What works end to end:** type a URL, or pass it on the command line. Oxide fetches it over HTTPS (HTTP/1.1, HTTP/2 or HTTP/3), decodes the charset, parses the HTML5 into an arena DOM and fetches stylesheets and `@import`s concurrently. It then runs the cascade (parallel selector matching, `::before`/`::after`), builds the box tree and lays out block, inline, float, flex, table and positioned content. The result is a display list painted with wgpu inside the framed viewport. Images stream in after first paint and trigger a relayout. `<video>` and `<audio>` play via MSE, MP4 and WebM with hardware-isolated OS decoding, WASAPI audio output and fullscreen. Pages can start dedicated Web Workers, and CSS transitions, `@keyframes` animations and `element.animate()` run (§6n). Links show hover feedback and navigate, and files are saved. Ads and trackers are blocked. Scrolling is smooth. Nearly everything about the browser can be set on `oxide://settings` (§6o).

| Check (Windows 11, Rust 1.100.1, RTX 5060 Ti / Vulkan) | Result |
|---|---|
| `cargo check --workspace` | clean (MSRV 1.91 checked) |
| `cargo test --workspace` | **1,321 passed**, 0 failed, 1 ignored (live-network test) |
| `cargo clippy --workspace --all-targets` | 0 warnings |
| Tests per crate (after Phase 29) | net 88 (+1 ignored) · html 24 + 17 · css 136 · layout 165 · gfx 24 · media 44 · pass 56 · setup 33 + 1 + the whole way · core 206 + 50 (page thread, sandbox, stored data) · ui 204 · js 229 · bench 4 · wpt 5 · sites 1 · oxide (bin) 28 (renderer processes) |
| `cargo run --release -p oxide-wpt` | web platform tests: 61,824 of the 87,744 subtests in the pages it compares pass (§6k, §6n, §6s to §6w); CI fails when one that passed stops passing |
| `cargo bench -p oxide-bench` | criterion benches (§6g); CI runs them once with `-- --test` |

Run the live-network tests with `cargo test -p oxide-net -- --ignored`.

**Measured performance** (`oxide --dump`, 1280 px wide; images not included):

| Page | Fetch | HTML parse | Cascade | Layout cold / warm | Boxes / paint items |
|---|---|---|---|---|---|
| example.com | ~60 ms | 0.1 ms | 1 ms | 10 ms / 0.02 ms | 3 / 3 |
| news.ycombinator.com | 0.8–2.4 s (server) | 0.5–0.7 ms | 3 ms | 26 ms / 1 ms | 462 / 484 |
| en.wikipedia.org/wiki/Rust_(programming_language) | ~100 ms | 7–8.5 ms | 29–37 ms | ~85–97 ms / ~14 ms | ~1,715 / ~7,600 |

Wikipedia's 35 images finish about 200 ms after the page appears. The sidebar badge shows the CPU frame time (build + encode); it is typically 0.4–6 ms per frame. Rendering happens on demand (no continuous redraw); presentation is FIFO vsync.

**Commands**
```
cargo run                                         # browser window (OXIDE_LOG=debug|trace for logs)
cargo run -- news.ycombinator.com example.com     # open URLs in tabs at startup
cargo run -- --dump <url> [--width N] [--lines N] # headless fetch → parse → style → layout; prints timings + styled DOM
cargo run -- --dump <url> --js                    # same, through the real loader + script thread, after scripts settle
cargo run -- --dump <url> --click <selector>      # also click an element via page JS; prints navigations and hit-test result
cargo run -- --dump <url> --js --eval <js> --net    # evaluate in the settled page; list its requests (also --type TEXT, --wait, --settle, --timeout, --height, --resize WxH, --profile DIR, --no-follow; §6e–§6f, §6j)
OXIDE_TRACE_DOM=1 …                               # log destructive DOM operations from scripts (remove/move/innerHTML/textContent)
OXIDE_SINGLE_PROCESS=1 OXIDE_SAMPLE=prof.txt …     # sample the page thread (release build; §6g) and write its hottest functions to prof.txt
OXIDE_CAPTURE=shot.png …                          # off-screen window; writes its next frame when shot.png.want exists (§6j)
cargo bench -p oxide-bench                        # parse, style, restyle, layout and JavaScript benches on generated fixtures
```

**Repository state:** `main` is linear: `first commit` → Phases 2–3 → Phase 4 (`9c7e446`) → compatibility quick wins and Phase 5 persistence (`b7d4186`) → process isolation (`ca42360`) → Phases 5–6 (to `205afe2`) → Phase 7 (to `5ce1207`) → Phase 8 on branch `phase8` → Phase 9 on branch `claude/phase9-464684` → Phase 10 on branch `claude/phase10-7bb558` (all merged, `main` at `f3e8df3`) → Phase 11 on branch `claude/phase11-5ab637` → Phase 12 on branch `claude/phase12-934850` → Phase 13 on branch `claude/phase13-a5b353` (Phases 11 to 13 not merged into `main` when this was written). Phase 16 is on branch `claude/phase16-e4c0ac`, and Phase 19's first part on `claude/phase19-511c40`.

---

## 2. Workspace & crate architecture

- **Edition / toolchain:** Rust edition 2024, `rust-version = "1.91"` (checked in CI; developed on 1.100.1), resolver 3.
- **Lints:**
  - `[workspace.lints]` sets `unsafe_op_in_unsafe_fn = deny` and `clippy::dbg_macro = warn`.
  - `cargo::unused_workspace_dependencies = allow`, so later-phase dependencies can be pinned before any crate uses them.
  - Every crate has `[lints] workspace = true`.
- **Profiles:**
  - `dev`: `opt-level = 1`, with every dependency at `opt-level = 3`.
  - `release`: thin LTO, `codegen-units = 1`, `panic = abort`.

```
oxide/
├── Cargo.toml                 # workspace; ALL third-party deps pinned in [workspace.dependencies]
├── README.md                  # user-facing overview, shortcuts, per-phase status
├── HANDOFF.md                 # this file
├── .gitignore                 # /target, *.log
├── assets/icon/               # brand SVGs (see §7) — not yet referenced by code
└── crates/
    ├── oxide/        src/main.rs                          # binary `oxide`: tracing init, CLI (--dump), launches UI
    ├── oxide-ui/     src/{app,chrome,commands,fuzzy,icons,motion,pages,palette,select_popup,shell,tokens,ui,webview}.rs
    ├── oxide-gfx/    src/{color,geom,image,quad,renderer,scene,text}.rs + quad.wgsl, image.wgsl
    ├── oxide-core/   src/{lib,loader,page,image,script,renderer,ipc,sandbox,watchdog,profile,session,devtools,frames,storage,fonts}.rs
    │                                                      # browser model, page pipeline, broker, renderer processes, profile
    ├── oxide-net/    src/{lib,client,cache,cookies,charset,schema,websocket}.rs
    ├── oxide-html/   src/{lib,dom,tokenizer,tree_builder,entities,mutate,form,shadow}.rs, tests/tree.rs
    ├── oxide-css/    src/{lib,tokenizer,parser,selector,media,values,style}.rs
    ├── oxide-layout/ src/{lib,boxes,layout,display,text}.rs + layout/{grid,field}.rs
    └── oxide-js/     src/{lib,engine,natives,input,modules,worker,canvas}.rs + engine/v8.rs + *.js   # V8 runtime, DOM bindings, input
```

| Crate | Responsibility | Key deps (versions from root `Cargo.toml`) | Internal deps |
|---|---|---|---|
| `oxide` (bin) | entry point, CLI | tracing-subscriber 0.3, anyhow, url | ui, core, css, gfx, layout |
| `oxide-ui` | window, event loop, chrome, palette, page view, select popup, design tokens | winit 0.30.13, pollster 0.4, arboard 3.7 (clipboard) | core, gfx, css, net, layout, html |
| `oxide-gfx` | wgpu renderer: SDF quads, text (glyphon), images | wgpu 30.0.2, glyphon 0.12 (cosmic-text 0.19), bytemuck | — |
| `oxide-core` | `Browser` model (tabs/workspaces/history), load pipeline, `Loader` (Tokio), image fetch/decode, broker + renderer processes (IPC, sandbox, watchdog), SQLite profile, DevTools data | tokio 1.54, image 0.25 (png/jpeg/gif/webp/ico/bmp), rusty_av1d 1.3 (AVIF), resvg 0.51, base64 0.22, percent-encoding, serde + postcard (IPC), rusqlite 0.44, windows-sys | net, html, css, js |
| `oxide-net` | HTTP client, TLS, memory + disk cache, persistent partitioned cookies, charset, schema migrations | hyper 1.13, hyper-util 0.1.22, hyper-rustls 0.27 (aws-lc-rs, http1+http2, webpki-roots), rustls 0.23 (`prefer-post-quantum`), url, cookie 0.18, psl, encoding_rs, flate2, brotli-decompressor, rusqlite, parking_lot, tokio-tungstenite 0.28 + tokio-rustls 0.26 (WebSockets) | — |
| `oxide-html` | tokenizer, tree builder, arena DOM | string_cache 0.8, smallvec 1.15 | — |
| `oxide-css` | CSS syntax, selectors, media queries, values, cascade | rayon 1.12, smallvec | html |
| `oxide-layout` | box tree, layout algorithms, display list | — | html, css |
| `oxide-js` | V8 behind an engine interface (`engine.rs`), event loop primitives, DOM bindings (`natives.rs` + `prelude.js`), ES modules, workers, input, canvas 2D | v8 158.1.0 (V8 15.8, prebuilt), tiny-skia 0.12, fontdb 0.23, ttf-parser 0.25 | html, css |

Pinned in the root `Cargo.toml` but **not used by any crate yet** (each is commented with the milestone that will use it; they cost nothing until used):
- `quinn 0.11`, `h3 0.0.9` and `h3-quinn` (HTTP/3)
- `adblock 0.13` (content blocker)
- `bumpalo`, `indexmap`, `lru`, `unicode-segmentation`

> Sections 3.1–3.6 below describe the Phase 3 pipeline. Where a later phase changed something, the change is in §6 (Phase 4) or §6b (Phase 5), and the Phase 3 text says so.

---

## 3. Implemented features by subsystem

### 3.1 `oxide-ui` and the design system

**Tokens** (`crates/oxide-ui/src/tokens.rs`): all chrome visuals come from here, and widgets must not hard-code values. Since Phase 18 the user's settings change them (`settings/look.rs`, §6o); what follows are the defaults.
- **Structure:** `DesignTokens` holds:
  - `palette: Palette`
  - `space: Spacing`
  - `size: Sizes`
  - `radius: Radii`
  - `type_: Typography`
  - `icon: Iconography`
  - `state: States`
  - `motion: Motion`
- **Theme:** `Theme { mode: ThemeMode::{Dark, Light}, tokens }`. `Theme::interactive_fill(base, hover_t, press_t)` implements hover +4% luminance and pressed −2%. In light mode the direction is inverted.
- **`Palette::DARK` / `Palette::LIGHT`:**
  - `bg_canvas`, `bg_sidebar`, `bg_surface`, `bg_elevated`, `bg_hover`
  - `text_primary`, `text_secondary`, `text_tertiary`
  - `border` (8% hairline) and `border_strong` (12%)
  - `accent` (`ACCENT_COPPER = #D96B43` dark; `#C85A33` light) and `on_accent`
  - `danger` (`#C42B1C`, caption close button) and `on_danger`
  - `scrim`, `shadow` (shadows are only used on floating overlays)
  - `monogram[6]`: muted tints for favicon monograms
- **Spacing:** `Spacing` s1=4 … s12=48. `Spacing::snap()` snaps to the 4px grid.
- **Sizes:** titlebar 40, tab 32, omnibox 36, icon button 28, essential tile 44, sidebar 248 (range 200–400), caption button 48, viewport inset 4, palette 640 × input 52 / row 36, and so on. Unit tests assert that every size is on the 4px grid.
- **Typography** (`TextStyle`):
  - `title` 13/16 w500
  - `body` 13/20
  - `meta` 12/16
  - `url` 12/16 mono
  - `label` 11/16 w600, tracked
  - `badge` 11 mono
  - `input` 15/20
  - `heading` 20/28
  - `display` 28/36
- **Fonts:** UI and mono fonts are resolved in `oxide-gfx` `TextSystem::new()`:
  - UI: Inter → SF Pro → Segoe UI Variable → Segoe UI.
  - Mono: JetBrains Mono → Geist Mono → SF Mono → Cascadia → Consolas.
  - On this machine the result is Segoe UI and Cascadia Mono.
- **Motion:** `Motion` uses `CubicBezier::EASE_OUT_EXPO_LIKE` (0.2, 0, 0, 1) with fast 120 ms, base 160 ms and slow 180 ms; scroll 180 ms; caret blink 530 ms. `crates/oxide-ui/src/motion.rs` has `Animations::value(id, target, dur, curve, now)`, which retargets without jumping.

**Immediate-mode UI** (`ui.rs`):
- **Core types:**
  - `Ui<'a>` borrows `Scene`, `TextSystem`, `Theme`, `Input` and `UiState`.
  - `id(key)` hashes any key into an `Id`.
  - `Input` holds mouse, wheel `scroll`, press/release edges, `activate`, and `modifier_new_tab`.
  - `UiState` holds `hot`/`active`/`focus`/`focus_order` and the `Animations`.
  - `Response` reports hovered, pressed, press_started, clicked, focused, hover_t and press_t.
- **Hit testing:** hover resolves against the previous frame's topmost hit, so overlays registered later in a frame win.
- **Paint helpers:** `fill`, `panel`, `quad`, `quad_over`, `text_at`, `label` (fade-mask truncation), `icon`, `icon_button`, `focus_ring`, `image`, `push_clip`/`restore_clip`, `drag_region`.
- **Cursors:** `CursorKind::{Default, Text, ResizeEw, Pointer}`.

**Window and event loop** (`app.rs`):
- **Startup:** `run()` / `run_with(urls)` build an `EventLoop<Wake>`. `Wake` is a user event the network threads send through an `EventLoopProxy`.
- **Window:** winit, borderless (`with_decorations(false)`). On Windows: `with_undecorated_shadow`, round corners. On macOS: transparent titlebar with native traffic lights. This path is **uncompiled/untested**.
- **Window edges:** custom resize band (`Sizes::window_edge` 8 px, `drag_resize_window`). `drag_window` works in drag regions; double-click maximises.
- **First frame:** painted directly in `resumed` (hidden windows get no `RedrawRequested` on Windows), then `set_visible(true)`.
- **Frame flow:** `WindowState::frame()`:
  1. `browser.tick`
  2. `chrome::build`
  3. `Gfx::render`
  4. apply `Action`s
  5. `dispatch_loads()` hands `LoadRequest`s to the `Loader`
  6. `user_event` drains `LoadEvent`s and applies them
- **Redraw scheduling:** `ControlFlow::Wait` normally; `WaitUntil` for the caret blink while the palette is open.
- **Keyboard shortcuts** (`WindowState::on_key`):

  | Keys | Action |
  |---|---|
  | Ctrl+K | palette, results open in a new tab |
  | Ctrl+L | palette prefilled with the URL, navigates the current tab |
  | Ctrl+T | new tab (palette) |
  | Ctrl+W | close tab |
  | Ctrl+Shift+T | reopen what was closed |
  | Ctrl+R / F5 | reload |
  | Ctrl+B | toggle sidebar |
  | Ctrl+Alt+S / F11 | zen mode (fullscreen) |
  | Ctrl+\ | split view |
  | Ctrl+(Shift+)Tab | cycle tabs |
  | Alt+←/→ | back / forward |
  | Alt+1–3 | switch workspace |
  | Tab / Shift+Tab, Enter/Space | chrome focus traversal |
  | Esc | leave zen / clear focus |
  | Mouse back/forward buttons | history navigation |

**Chrome** (`chrome.rs`, all layout and paint, emitting `shell::Action`):
- **Sidebar** (`sidebar()`):
  - Nav row (toggle, back, forward, reload).
  - `omnibox_field` with a lock/shield icon and the host in mono.
  - Essentials grid (4 tiles with an audible dot).
  - Workspace header with a + button.
  - Tree-style `tab_list` (group headers with chevrons and counts, indented children with guide lines, close/mute on hover, hibernated tabs dimmed, scrollable).
  - Footer: workspace dots, frame-time/FPS badge, palette and theme buttons.
  - Draggable resize grip that snaps to 4px.
- **Compact top bar** (`top_bar()`): page title + URL, or full nav + omnibox when the sidebar is collapsed. Star (bookmark), split and more buttons. Drawn Windows caption buttons; close turns red on hover.
- **Viewport** (`viewport()`): 4px inset and 8px radius when the sidebar is open, edge-to-edge when collapsed or in zen. Split view shows two panes with an animated split; the focused pane gets an accent outline.
- **Command palette** (`palette()` + `palette.rs`):
  - Scrim, shadowed panel with a 0.98 → 1 scale-in, input with caret and select-all highlight.
  - Results ranked by `fuzzy::score` across: "Open"/"Search" for typed input (`oxide_core::resolve_input`, DuckDuckGo), tabs, `Command::PALETTE`, workspaces, bookmarks and history.
  - Footer keycaps.
  - `PaletteAction::{SwitchTab, Open, Run}`; `Target::{CurrentTab, NewTab}`.

**Commands** (`commands.rs`): `Command` enum with `title()`, `shortcut()` and `icon()`.

**Shell state** (`shell.rs`):
- `Shell` holds the `Browser`, theme override, sidebar open/width, zen, `Palette`, per-tab `page_scroll`/`page_height`, and `layouts: HashMap<TabId, webview::CachedLayout>`.
- `Shell::apply(Action)` → `Option<WindowAction>`.
- `Action` variants: `Run`, `Activate`, `Close`, `ToggleMute`, `ToggleGroup`, `ToggleBookmark`, `OpenPalette`, `ClosePalette`, `Palette`, `Window`, `SidebarWidth`, `Navigate { tab, url, new_tab }`.

**Pages** (`pages.rs`):
- `draw()` handles the animated page scroll per tab, the scrollbar, and the load progress bar (the accent colour's main use).
- Internal pages:
  - `oxide://tokens`: a live design-system specimen.
  - `oxide://newtab`
  - `oxide://about`
- Web tabs route to `webview::{layout_for, paint}`. Other states have their own views: `error_page` (with a "Try again" primary button), hibernated, and unloaded.

**Web view** (`webview.rs`):
- **Text bridge:** `PageMeasurer` implements `oxide_layout::TextMeasurer` on top of `TextSystem::measure_width` and `resolve_family`, so measuring and painting use one shaper.
- **Layout cache:** `layout_for()` caches per `(page ptr, floor(width), page.images.version())`.
- **Painting:** `paint()` culls by `PaintItem::y_range()` and maps clips to `ui.push_clip`. It paints:
  - text via `ui.text_at`
  - non-uniform borders as four edge fills
  - `<img>` via `node_image()` and `ui.image`
  - backgrounds and masks via `paint_background()` (CSS size/position/repeat into one quad with repeating UVs)
- **Links:** `DisplayList::link_at` gives the pointer cursor, a status pill (`status_pill`) and `Action::Navigate` on click (Ctrl-click opens a new tab).

### 3.2 `oxide-net`

**Client** (`client.rs`, `NetClient` is `Clone`/`Arc`; create it inside a Tokio runtime):
- **Protocols:** hyper-util legacy `Client` over `hyper_rustls::HttpsConnector<HttpConnector>`. HTTP/1.1 and HTTP/2 via ALPN. **No HTTP/3.**
- **Connections:** pool idle timeout 90 s, up to 8 idle connections per host, `TCP_NODELAY`, 10 s connect timeout. DNS uses hyper's default blocking `getaddrinfo` resolver with no prefetch.
- **TLS:** rustls 0.23 with the aws-lc-rs provider (`with_provider_and_webpki_roots`, Mozilla roots via webpki-roots). `prefer-post-quantum` enables X25519MLKEM768 where the server supports it.
- **Fetching:** `fetch(Request, progress)` follows up to 20 redirects (`Location` joined against the current URL). Overall timeout 30 s, body cap 32 MiB, streaming progress callback `(bytes, Option<content_length>)`.
- **Headers sent:**
  - `USER_AGENT` = `Mozilla/5.0 (Windows NT 10.0; Win64; x64) Oxide/<version> (+…)`
  - `Accept` set per `Destination::{Document, Style, Image, Script}`
  - `Accept-Language: en-US`
  - `Cookie`
  - conditional headers (see the cache)
  - **No `Accept-Encoding`**: compression isn't supported, so servers send identity encoding.
- **HTTPS-Only:** `upgrade()` turns http→https (also on redirects) under `HttpsMode::HttpsOnly` (the default) or `HttpsFirst`. A transport failure on an upgraded request becomes `NetError::HttpsOnly(host)`.
- **`NetError`:** InvalidUrl, UnsupportedScheme, Dns, Connect, Tls, HttpsOnly, TooManyRedirects, Timeout, BodyTooLarge, Http. Each has a `title()` for error pages.

**Cache** (`cache.rs`, `HttpCache`): in memory, 64 MiB LRU.
- Stores 200 responses unless `no-store`.
- Fresh while within `max-age`; `no-cache` always revalidates.
- Revalidation uses `If-None-Match`/`If-Modified-Since`; a 304 refreshes the entry.
- `Expires`, `Vary` and disk persistence are not implemented.

**Cookies** (`cookies.rs`, `CookieJar`): every cookie is partitioned by top-level site (`site_of` = last two host labels, **no public-suffix list**).
- Handles Domain/host-only, Path, Secure, HttpOnly, SameSite (default Lax; who asks decides, §6l) and Max-Age.
- `Expires` is ignored; cookies without Max-Age are session cookies.
- In memory only.

**Charset** (`charset.rs`): BOM → `Content-Type` charset → `<meta>` prescan of the first 1024 bytes → UTF-8, via encoding_rs.

**Misc** (`lib.rs`): `HttpsMode`, `SecurityState::{Secure, Insecure, Internal}`, `security_state_for(url)`. **No content blocker** (the `adblock` crate is pinned but unused).

### 3.3 `oxide-html` and `oxide-css`

**DOM** (`crates/oxide-html/src/dom.rs`):
- `Document { nodes: Vec<Node>, has_doctype }`. Node 0 is `Document::ROOT`.
- `NodeId(u32)` is an index. Each `Node` has parent, first/last child and prev/next sibling ids plus `NodeData::{Document, Doctype, Element(ElementData), Text(String), Comment}`.
- `ElementData { name: Atom (lower-case), attrs: SmallVec<[Attr;4]>, id: Option<Atom>, classes: SmallVec<[Atom;4]> }`, where `Atom = string_cache::DefaultAtom`.
- **Node ids are in creation order, and parents always precede children.** The cascade relies on this.
- *(Until Phase 4.)* **The DOM is immutable after parsing.** There is no removal or reparenting API; only `create`, `append` and `append_text` exist.

**Tokenizer** (`tokenizer.rs`): byte-oriented.
- Handles tags, attributes (first one wins on duplicates; unquoted values allowed), comments, doctype, CDATA as text, bogus comments.
- RCDATA (`title`, `textarea`), RAWTEXT (`style`, `script`, `xmp`, `iframe`, `noembed`, `noframes`) and PLAINTEXT. The tokenizer switches these modes itself after the start tag.
- CRLF is normalised.

**Character references** (`entities.rs`): about 250 named references (sorted for binary search; **not the full 2,231**), numeric references with the Windows-1252 C1 remap, and legacy semicolon-less forms (`&amp`, `&copy`, …).

**Tree builder** (`tree_builder.rs`): *rewritten in Phase 14 after the standard's insertion modes, so the list below is history; it has the adoption agency, formatting reconstruction, foster parenting, foreign content, `template` contents and quirks detection (§6k).*
- Implied `html`/`head`/`body`; head elements after `</head>` reopen the head.
- Void elements.
- Auto-close of `p` (button scope), `li` (list-item scope), `dd`/`dt`, `option`/`optgroup`, headings, nested `a` and `button`.
- Implied `tbody`/`tr` and cell closing.
- `</p>` with no open `p` inserts an empty one; `</br>` becomes a `br`.
- Block end tags pop to the matching element if it is in scope. Other end tags follow the spec's "any other end tag" steps.
- SVG/MathML honour `/>` but have no other foreign-content rules.
- **Missing:** adoption agency, active-formatting reconstruction, foster parenting, `template` contents, quirks detection beyond "has a doctype".

**CSS syntax** (`crates/oxide-css/src/tokenizer.rs` + `parser.rs`):
- A full CSS Syntax L3 tokenizer feeds `ComponentValue::{Token, Function, Block}`.
- `Rule::{Style(StyleRule), Media{media, rules}, Import{url, media}}`.
- `@supports`, `@layer`, `@container`, `@scope` and `@starting-style` contents are **always applied**.
- `@font-face`, `@keyframes`, `@page`, `@namespace` and `@counter-style` are dropped.
- Nested CSS rules are skipped.
- `!important` is detected.
- Entry points: `parse_stylesheet`, `parse_style_attribute`, `parse_values`.

**Selectors** (`selector.rs`):
- Supported: type, `*`, `#id`, `.class`, attribute selectors with all operators and the `i`/`s` flags.
- Pseudo-classes:
  - `:first/last/only-child`, `:first/last/only-of-type`
  - `:nth(-last)-child/-of-type(An+B)` (no `of S`)
  - `:root`, `:empty`, `:link`/`:any-link`, `:checked`, `:disabled`, `:enabled`
  - `:not()`, `:is()`/`:matches()`/`:any()`, `:where()` (the last two are forgiving)
- **State pseudo-classes parse as `Pseudo::Never`** (never match): `:hover`, `:focus`, `:active`, `:visited`, `:has()`, `:lang()`, `:dir()` and others. Unknown pseudo-classes make the whole rule invalid.
- Pseudo-elements: `::before`/`::after` (and legacy single-colon forms) are used; others parse but aren't rendered.
- Combinators: descendant, `>`, `+`, `~`.
- Specificity is packed `a<<20 | b<<10 | c`. Matching is right-to-left with backtracking, after a Bloom filter for ancestors (§6n).

**Media queries** (`media.rs`, `MediaList::matches(&MediaContext)`):
- Media types all/screen/print plus `not`/`only`, `and`/`or`/`not`.
- Features: `min-`/`max-` prefixes and range syntax (`a < width <= b`).
- Supported features: width/height, aspect-ratio, resolution/dppx, orientation, prefers-color-scheme, prefers-reduced-motion, hover/pointer, and others.
- Unknown features evaluate to false.
- `MediaContext { width, height, dark, device_pixel_ratio, reduced_motion }`.

**Values** (`values.rs`):
- **Lengths:**
  - `LengthPercentage { px, percent }` with `.resolve(basis)`.
  - `LengthPercentageAuto::{Auto, Lp}`.
  - Units: px pt pc in cm mm q em rem ex ch cap lh vw vh vmin vmax (and the s/l/d viewport variants).
  - `calc()`, `min()`, `max()`, `clamp()` with + − * / and nesting. min/max/clamp with percentages fall back to the first argument.
- **Colours** (`Rgba` u8):
  - hex 3/4/6/8 digits, all 148 named colours, `transparent`, `currentcolor`, system colours
  - `rgb()`/`rgba()`/`hsl()`/`hsla()`/`hwb()` in legacy and modern syntax
  - `light-dark()` (always the light value)
  - lab/oklch/color-mix are **invalid** (the declaration is dropped)

**Cascade** (`style.rs`, `compute_styles(doc, &[&Stylesheet], &StyleContext) -> Styles`; after a change, `style/restyle.rs` redoes only what it can affect, §6n):
- **Rule index:** a `RuleIndex` per target (elements, `::before`, `::after`), bucketed by the subject's id/class/tag plus a universal list. Media queries are evaluated while building the index.
- **Parallel matching:** rayon over all nodes.
- **Sequential cascade** in node order. Levels: UA normal 0 < author normal and presentational hints 1 (hints use specificity 0, order 0) < inline 2 < author `!important` 3 < inline important 4 < UA important 5. Within a level, specificity, then source order.
- **Custom properties and `var()`:** resolved first, with fallback and a depth limit of 16 (cycle guard). Invalid at computed-value time means `unset`.
- **Two passes:** font properties first, then the rest (so `em` sees the final font size).
- **Wide keywords:** `inherit`/`initial`/`unset`/`revert` are handled per longhand via `copy_longhand`.
- **UA stylesheet:** `UA_CSS`, a compact version of the HTML rendering section.
- **Quirks:** `QUIRKS_CSS` resets fonts and text-align on tables when there is no doctype.
- **Presentational hints** (`presentational_hints()`): `bgcolor`, `width`/`height`, `align` (`-webkit-center`, float, margin auto), `valign`, `nowrap`, `cellspacing`, `cellpadding`, table `border`, `<font color/face/size>`, `body text`, `hr size/noshade`, list `type`.
- **Computed-value fixups:** blockification (root, floats, absolutely positioned boxes, flex/grid children); border width 0 when the border style is none/hidden.

**`ComputedStyle` fields:**
- Box and position: display, position, float, clear, inset, z_index, box_sizing, width/height/min/max, margin, padding.
- Borders: border width/style/colour, border_radius (4 corners; layout uses the top-left only).
- Overflow, opacity, visibility.
- Colour and backgrounds: color, background_color, background_image/size/position/repeat, mask_image/size/position/repeat.
- Text: font family/size/weight/style, line_height, text_align, text_decoration line/colour, text_transform, text_indent, white_space, letter/word spacing, vertical_align, list style type/position, border_spacing.
- Flex: direction, wrap, grow, shrink, basis, order, justify/align items/self/content, row/column gap.
- `custom` (custom properties) and `content`.

**Shorthands:** margin, padding, inset, border(-side), border-width/style/color, overflow, gap, flex-flow, list-style, text-decoration, background, mask, flex, font, place-items/content, margin/padding-block/inline. `-webkit-mask*` and `-webkit-background-size` are unprefixed.

**`Styles` API:** `get`, `get_arc`, `before`, `after`, `element_count`, plus match/cascade timings.

### 3.4 `oxide-layout`

**Entry point:** `layout_document(doc, styles, viewport_w, viewport_h, &mut dyn TextMeasurer, sizes: ImageSizes) -> (DisplayList, LayoutStats)` in `crates/oxide-layout/src/layout.rs`.

**Box generation** (`boxes.rs`):
- `boxes::build()` produces a `LayoutBox { node, style: Arc<ComputedStyle>, kind, children, link }`.
- `BoxKind::{Block, Inline(Vec<InlineItem>), Flex, Table, TableRow, TableCell, Replaced(Replaced)}`.
- Anonymous blocks wrap inline runs; whitespace-only runs are dropped.
- **Block-in-inline:** the inline element is turned into a block (simplified; the spec splits it).
- `display: contents` is flattened.
- `InlineItem::{Text, Start, End, Atomic, Break}`.
- `::before`/`::after` boxes come from `Styles::before`/`after` and the `content` string.
- `Replaced::Image { width, height, intrinsic, node, is_img }` covers img, svg, video, canvas, iframe, embed, object, checkbox and radio.
- `Replaced::Control` covers text inputs, buttons, textarea and select.
- **`display: grid` / `inline-grid` are mapped to `BoxKind::Flex`.**

**Algorithms** (`layout.rs`, `Ctx`). Each box is laid out once into a `display::Fragment` with coordinates relative to its parent.
- **Block flow** (`block`, `block_children`):
  - `box-sizing`; min/max width and height; percentage heights only against definite heights.
  - Auto-margin centring and `-webkit-center`.
  - Sibling **and** parent–child margin collapsing through `collapsed_top`/`can_absorb_top`/`collapsed_bottom` (empty boxes don't collapse through).
  - Boxes that start a new formatting context avoid floats and contain them (`establishes_bfc`).
- **Floats:** `Bfc { floats }` with `place()`, `line_space()` and `clear_y()`; floats are shrink-to-fit. Lines are shortened by floats.
- **Inline** (`pieces`, `inline`):
  - Whitespace processing per `white-space` (normal, nowrap, pre, pre-wrap, pre-line, break-spaces).
  - text-transform.
  - Greedy line breaking at spaces and **around atomic inlines** (UAX #14 class ID).
  - Baseline alignment with strut, plus sub/super/middle/top approximations.
  - text-align left/right/center (**justify is treated as start**); text-indent.
  - Backgrounds and borders of inline elements per line (`span_rect`).
  - Decorations propagate from inline ancestors.
  - Pieces are cached per box (`Ctx::pieces`).
- **Flex** (`flex`):
  - Row and column, wrap, order.
  - Basis comes from `flex-basis` → `width` → max-content. Automatic minimum = min(min-content, width).
  - Single-pass grow/shrink with clamping.
  - Auto margins; `justify-content` (start/end/center/space-*); `align-items`/`align-self` (stretch, center, end).
  - row/column gap; reverse directions.
  - **No baseline alignment and no `align-content`.**
- **Tables** (`table_rows`, `table_columns`, `table`):
  - Automatic layout from cell min/max-content, with colspan distribution.
  - Width fixed or shrink-to-fit; border-spacing.
  - Row height = tallest cell; cell `vertical-align` via `Fragment::shift_content`.
  - Row backgrounds and captions.
  - **No rowspan, no `border-collapse`, no fixed table layout.**
- **Positioning:**
  - `relative`/`sticky`: a paint-time offset (`Fragment::rel`).
  - `absolute`: the nearest positioned ancestor's padding box, via the `AbsFrame` stack.
  - `fixed`: the initial containing block.
  - Insets, width from left + right, shrink-to-fit.
  - **The static position is approximated** (only exact when the parent is the containing block).
  - z-index stacking at paint time.
- **Overflow:** any value other than visible clips to the padding box (`Fragment::clip`). **No scroll containers inside the page.**
- **List markers** (`marker`): disc/circle/square/decimal/alpha/roman/disclosure, `ol start` and `li value`; outside or inside.
- **Intrinsic sizes** (`intrinsic`, memoised per box): min-content and max-content for every box kind.
- **Canvas:** the background propagates from the root or `body`. The page height is the bottom of the overflowing paint items (`display::flatten`).

**Text** (`text.rs`):
- `FontSpec { family: Arc<Vec<String>>, size, line_height, weight, italic, letter_spacing }` with `FontSpec::from_style`.
- The `TextMeasurer` trait has `width()` and `baseline()`.
- `FixedMeasurer` gives 0.5 em per character for tests.

**Shaping:**
- cosmic-text 0.19 via `oxide-gfx` `TextSystem`. Words are measured individually (a width cache with no buffers kept); painted runs are reshaped as whole strings.
- Font fallback: `TextSystem::resolve_family`:
  - generic families map to cosmic-text `Family::Serif`/`SansSerif`
  - system-ui maps to the UI font
  - monospace maps to the mono font
  - aliases: Helvetica→Arial, Linux Libertine→Georgia, Menlo→Consolas, …
  - otherwise the first installed family in the stack

**Viewport and resize:**
- The layout cache key is the floored width. Any width change (window resize, sidebar drag or animation, split view) triggers a **synchronous relayout on the UI thread**.
- `vw`/`vh` and media queries are evaluated once at **load** time (`app.rs` `dispatch_loads` passes a `MediaContext`). They are **not re-evaluated on resize**.

### 3.5 `oxide-gfx`

**`Gfx`** (`renderer.rs`):
- **Setup:** one wgpu `Instance` with a display handle; HighPerformance adapter; Vulkan on this machine.
- **Surface:** non-sRGB `Bgra8Unorm`/`Rgba8Unorm`, so compositing happens in sRGB space like browsers do. FIFO present mode, `desired_maximum_frame_latency = 1`. Opaque alpha.
- **Surface errors:** Suboptimal/Outdated reconfigure; Lost recreates the surface.
- **Frames:** `render(&Scene, clear)` returns `FrameStats { encode_ms, quads, texts, presented }`.

**Scene** (`scene.rs`):
- `Scene { layers: Vec<Layer> }`.
- `Layer { under: Vec<Quad>, images: Vec<(mark, ImageDraw)>, text: Vec<TextItem>, over: Vec<Quad> }`.
- **Paint order per layer:** `under` quads, interleaved with images (each image is drawn after the first `mark` quads), then text, then `over` quads (used for fade masks).
- The UI uses layer 0 for the base and layer 1 for overlays (`chrome::LAYER_BASE` and `LAYER_OVERLAY`).

**Quads** (`quad.rs` + `quad.wgsl`):
- A single instanced SDF pipeline (a triangle strip per instance, no vertex buffer, premultiplied blending).
- `Quad` kinds:
  - rounded rect with border (snapped to device pixels, border at least 1 device px) and horizontal or vertical gradient
  - soft shadow (blur)
  - capsule segment (used for icon strokes)
- Each quad carries its own clip rect (fragment discard).

**Images** (`image.rs` + `image.wgsl`):
- `ImagePipeline` with one texture and bind group per image id (`HashMap<u64, GpuTexture>`), at most 256 MiB beyond what is on the screen.
- `Rgba8Unorm`, premultiplied, linear filtering, repeat addressing (tiling via UVs outside 0–1).
- Rounded-corner clip and a **mask mode** (texture alpha × tint).
- Mipmaps for pictures shown much smaller than they are (§6s); no atlas.

**Text** (`text.rs`):
- glyphon 0.12 with **one shared glyph atlas** (`TextAtlas`, `ColorMode::Web`, trimmed every frame) and one `TextRenderer` per layer.
- `TextSystem` caches shaped `Buffer`s by a hash of style and text (`layout()`; evicted after 240 unused frames once there are more than 4,096 entries) and keeps a separate width-only cache (`measure_width()`, up to 200k entries).
- `TextStyle { size, line_height, weight, role: FontRole::{Ui, Mono, Family(u16)}, tracking, wrap, italic }`.
- `TextMetrics` include `baseline`.

**Damage tracking** (`damage.rs`, Phase 17, §6n): the last picture is kept, moved while something scrolls, and painted again only where the scene differs. Frames are only produced when something changes (input, animation, load progress, image arrival, caret blink).

**Scrolling** is not in `oxide-gfx`:
- Per-tab target offsets live in `Shell::page_scroll`.
- `pages.rs` animates them with `Animations`.
- `webview::paint` translates and culls display-list items.
- Each visible item is put into the scene every frame; what is painted of it is up to `damage.rs`. Text shaping is cached; glyph rasterisation is in the atlas.

### 3.6 `oxide-core` and `oxide-js`

**Browser model** (`crates/oxide-core/src/lib.rs`, single process):
- `Browser` holds `essentials: Vec<Tab>` (shared across workspaces), `workspaces: Vec<Workspace>`, `active_workspace`, `history`, `bookmarks`, `https_mode`, plus private `next_id`, `next_nav` and the `pending` load requests.
- `Workspace { name, tabs, groups: Vec<TabGroup>, active, split: Option<TabId> }`.
- `Tab { id, title, history: Vec<String>, cursor, group, audible, muted, hibernated, last_active, load: LoadState }`.
- `LoadState::{Unloaded, Loading{nav, started, progress}, Loaded(Arc<Page>), Failed(PageError)}`.
- **Navigation** (`open_tab`, `navigate`, `go_back`/`go_forward`, `reload`, `activate`, `switch_workspace`) queues a `LoadRequest { tab, nav, url }`; the UI drains them with `take_load_requests()`.
- Tabs load lazily on first activation.
- `apply_load_event` drops stale events by comparing `nav`.
- `tick()` hibernates background tabs after `HIBERNATE_AFTER` (10 min): it drops the `Page` and keeps the history.
- `Browser::with_demo_session()` is for tests and benches; the first start is an empty tab in each workspace (since Phase 19). Since Phase 5 the session, history and bookmarks persist in SQLite (§6b).
- Helpers: `resolve_input` (URLs as typed; bare hosts get https; everything else goes to DuckDuckGo search), `host_of`, `title_for_url`.

**Load pipeline** (`page.rs`):
- `load_page(&NetClient, Url, MediaContext, progress)` produces a `Page`. The steps:
  1. fetch the document (0–60% of the progress bar)
  2. decode and parse on `spawn_blocking`
  3. `collect_sheets` (`<style>` and `<link rel=stylesheet>` filtered by `media`, plus `<base href>`)
  4. `fetch_sheet` with recursive `@import`s (depth 4, at most 64 sheets), concurrently via `JoinSet`, keeping document order
  5. `absolutize()` rewrites every `url()` against its sheet's URL
  6. `compute_styles` on the blocking pool
- `Page { url, base, status, http_version, content_type, title, document, styles, stats: PageStats, images: ImageStore }`. The page is immutable apart from `images`.
- Non-HTML text types are shown in `<pre>`; other content types fail with `PageError::UnsupportedContent`.
- `load_blocking()` runs the pipeline for the CLI.
- `outline()` and `text_preview()` are left over from Phase 2 and are now only used by tests and the CLI.

**Loader** (`loader.rs`):
- `Loader` owns a Tokio multi-thread runtime (2 workers, up to 8 blocking threads) and a `NetClient`.
- `start(tab, nav, url, media)` aborts the tab's previous task.
- Events: `LoadEvent::{Progress, Done, ImagesUpdated}`, sent over `std::sync::mpsc` together with a `Waker` callback (the UI's event-loop proxy).
- Progress is throttled to 2% steps. After `Done`, the same task loads images and sends `ImagesUpdated` at most every 50 ms.

**Images** (`image.rs`): see §6s for decoding.
- `ImageStore` (`Mutex<HashMap<String, Arc<DecodedImage>>>` plus a version counter).
- `image_urls(page)` collects what each `<img>` chooses (§6s) and background/mask URLs of visible elements, at most 160.
- `load_images` runs 8 concurrent fetches via a semaphore; the page's process decodes them (§6s).

**JavaScript:** implemented in Phase 4. See §6. `Page` also gained `sheets`, `media` and `scripts` (`PageScript { node, name, source }`), and `images` is now an `Arc<ImageStore>` so snapshots share it.

**IPC / multi-process:** added in Phase 5 (§6b). Loading, parsing and styling still run in the browser process on Tokio and blocking threads, and the `Page` is shared with the UI thread via `Arc`; each page's DOM and scripts run in a sandboxed renderer process.

---

## 4. Core data structures & cross-crate contracts

```
URL ──► oxide_net::Request ──► NetClient::fetch ──► oxide_net::Response
        crates/oxide-net/src/client.rs
  └─► oxide_core::page::load_page (crates/oxide-core/src/page.rs)
        ├─ oxide_net::charset::decode → String
        ├─ oxide_html::parse(&str) → oxide_html::Document           crates/oxide-html/src/{lib,dom}.rs
        ├─ oxide_css::parse_stylesheet → Stylesheet (+ absolutize)   crates/oxide-css/src/parser.rs
        └─ oxide_css::compute_styles(&Document, &[&Stylesheet], &StyleContext) → Styles
                                                                     crates/oxide-css/src/style.rs
     → oxide_core::page::Page  (Arc, stored in Tab.load = LoadState::Loaded)
  └─► oxide_core::image::load_images → Page.images: ImageStore       crates/oxide-core/src/image.rs
  └─► oxide_ui::webview::layout_for (crates/oxide-ui/src/webview.rs)
        └─ oxide_layout::layout_document(&Document, &Styles, w, h, &mut dyn TextMeasurer, ImageSizes)
              ├─ boxes::build → LayoutBox tree                       crates/oxide-layout/src/boxes.rs
              ├─ Ctx::block/inline/flex/table → display::Fragment    crates/oxide-layout/src/layout.rs
              └─ display::flatten → DisplayList { items: Vec<PaintItem>, links, width, height, background }
                                                                     crates/oxide-layout/src/display.rs
  └─► oxide_ui::webview::paint → Ui::{fill,quad,text_at,image,push_clip} → oxide_gfx::Scene
  └─► oxide_gfx::Gfx::render(&Scene, clear) → wgpu frame            crates/oxide-gfx/src/renderer.rs
```

**Contracts to keep:**
- **`NodeId`:**
  - It is the join key everywhere: `Styles::get(NodeId)`, `LayoutBox.node`, `Fragment.node`/`link`, `PaintItem::Image{node}`, `DisplayList::link_at → NodeId`, `ImageSizes = &dyn Fn(NodeId) -> Option<(f32,f32)>`.
  - `Styles` is indexed by `NodeId.index()`, so it must be recomputed (or resized) whenever the DOM gains nodes.
- **Coordinates:** layout works in CSS px. `PaintItem` positions are page coordinates with the document origin at (0,0). `webview::paint` maps them to window logical px (`frame.x + x`, `frame.y + y - scroll`). `oxide-gfx` multiplies by the scale factor in its shaders.
- **Text:** layout must measure through the same `TextSystem` that paints (`PageMeasurer`). `PaintItem::Text.y` is the top of a `font.line_height` line box, and `baseline` is the offset inside it.
- **Threading:**
  - The `Page` is created on Tokio threads and shared read-only as `Arc<Page>`.
  - `ImageStore` is the only mutable part (a `Mutex`).
  - The `Browser` model and `TextSystem` live on the UI thread.
  - The `Loader` talks to the UI only through `LoadEvent` and `Wake`.
- **Load lifecycle:** `Browser` (model) → `take_load_requests()` → `Loader::start` → `LoadEvent` → `Browser::apply_load_event` → `Shell` layout cache invalidation (keyed by `Arc<Page>` pointer, width and `images.version()`).

---

## 5. Known limitations, stubs & technical debt

*This list was written after Phase 3; items fixed later are marked. Current JS and input gaps are in §6 ("Phase 4 gaps").*

- **Markers:** there is no `todo!()` or `unimplemented!()`. A few `unreachable!()` calls guard invariants (`rg 'unreachable!'` lists them).
- **JS:** *fixed in Phase 4* (§6; V8 since Phase 11, §6h).
- **Interactivity:** pointer, keyboard, focus, `:hover`/`:focus`/`:active` and form editing *were added in Phase 4*. Still missing: text selection, find-in-page, fragment (`#anchor`) scrolling, `target=_blank` handling, middle-click to open a tab.
- **DOM:** *mutable since Phase 4* (`mutate.rs`). `NodeId`s stay append-only (detached nodes remain in the arena), and each published `Page` snapshot is immutable inside an `Arc`.
- **HTML parser gaps** *(closed in Phase 14, §6k)*: adoption agency/formatting reconstruction, foster parenting, `<template>` contents, foreign-content rules, the full entity table, quirks/limited-quirks detection (only "has a doctype").
- **CSS gaps:**
  - Missing features: Grid layout (falls back to flex), transforms, transitions/animations *(added in Phases 10 and 17)*, gradients, box-shadow, text-shadow, filters, `@font-face` (no web fonts).
  - Missing properties: `columns`, `writing-mode`/`direction` (no RTL).
  - Partial or missing pseudo-classes: `:has()`, `:lang()`, `:nth-child(… of S)`.
  - `@supports` is always applied.
  - Counters in `content` aren't rendered, and nor is `attr()`.
- **Layout gaps:**
  - Text: no `text-align: justify`; no hyphenation or `overflow-wrap`/`word-break`.
  - Tables: no rowspan, `border-collapse` or fixed table layout.
  - Flex: no `align-content` or baseline alignment.
  - Inline: block-in-inline is approximated by turning the inline into a block.
  - Positioning: the static position of absolutely positioned boxes is approximate; `position: sticky` behaves like relative.
  - Only `border-radius` top-left is used.
  - No inline-SVG rendering, no `<iframe>` contents, no form-control intrinsic styling (e.g. the Wikipedia search-box icon is partly clipped).
- **Performance:**
  - Synchronous relayout on the UI thread for any width change. Wikipedia's cold layout (~90 ms) causes a visible hitch; dragging the sidebar or animating split view relayouts every frame (~14 ms warm on Wikipedia).
  - One draw call per image (no atlas).
  - *Since Phase 17* styles, layout and painting redo only what changed (§6n). The box tree and the display list are still built for the whole page, and the whole document travels between the processes.
- **Responsiveness:** media queries and `vw`/`vh` are evaluated once per load, not on resize.
- **Network:**
  - Missing: HTTP/3, DNS prefetch, (Compression, a content blocker (§6m), the disk cache, `Vary`, `Expires` on cookies, persistent cookies and the public-suffix list were added later.)
  - No `Sec-Fetch-*` headers (`Origin` is sent for CORS since Phase 4, `Referer` for what a page loads since Phase 29).
  - The user agent advertises Windows unconditionally.
- **Platform:** the macOS window attributes (`app.rs`) were never compiled; Linux is untested. Windows has an installer (§6m); other systems have none. (The app icon was added; §7.)
- **Persistence:** *added in Phase 5* (§6b).
- **Tooling gotchas** (Windows):
  - A running `target/debug/oxide.exe` locks the binary, so `cargo build` fails with "Access is denied"; kill the process first.
  - Commands that hit the network should be given timeouts.

---

## 6. Phase 4: JS runtime, event loop and DOM bindings (implemented)

**Threading model.**
- `Loader::drain` sees `LoadEvent::Done(Ok(page))`. If `page.scripts` is non-empty, it calls `script::spawn` (`crates/oxide-core/src/script.rs`).
- `spawn` starts a thread `oxide-js-{tab}` with a 16 MB stack. The thread owns an `oxide_js::Runtime`, which is `!Send`, and a mutable clone of the document.
- The UI keeps painting the immutable `Arc<Page>`. Whenever scripts dirty the DOM, the thread restyles its copy (`compute_styles` with `page.sheets`/`media`) and sends `LoadEvent::Updated { tab, nav, page }`. `Browser::apply_load_event` swaps the page in when `nav` still matches. Layout caches key on the `Arc`, so a snapshot relays out automatically.
- **Host lifetimes:**
  - The `Loader.hosts` map holds one `ScriptHandle` (an mpsc `Sender<HostMsg>`) per tab.
  - A host goes away when its tab navigates (`cancel`) or when it is reaped by `Loader::retain` in `app.rs::dispatch_loads`. Only tabs that are Loading or Loaded keep hosts, so closed and hibernated tabs stop their scripts.
  - Dropping the sender ends the thread.

**Event loop** (`Host::run`):
1. Run `page.scripts` in document order. Each script calls `mark_script` (sets `document.currentScript`) and then `service()`.
2. Call `lifecycle("interactive")` (`DOMContentLoaded`), then `lifecycle("complete")` (`load`), then publish.
3. Loop:
   1. `recv_timeout` until the next timer deadline.
   2. Drain the queued `HostMsg`s: `Click`, `Resize`, `FetchDone`, `ScriptLoaded`.
   3. `run_timers(now)`.
   4. `service()`.
   5. Publish if the DOM is dirty.

Microtasks (promises) run after each job, when `Engine::run_jobs` says so.

**Runtime API** (`crates/oxide-js/src/lib.rs`):
- Engine: V8 (§6h).
- `Runtime::new(doc, url, viewport)`
- `run_script`, `mark_script`, `lifecycle`
- `dispatch_click(node)`, `fire(node, kind)`
- `next_deadline`, `run_timers`
- `complete_fetch`, `run_loaded_script`
- `take_requests` → `HostRequest::{Navigate, Fetch, LoadScript}`
- `take_console`, `take_dirty`, `with_document`, `set_viewport`

The runtime never blocks. The host fulfils requests on the loader's Tokio runtime and feeds the results back as `HostMsg`s. Script errors go to the console as `Uncaught …` and never stop later scripts.

**DOM bindings** are in two layers:
1. **`natives.rs`:** about 45 primitives on a global `__oxide`. They work on `NodeId` integers and strings against a thread-local `State` (document, URL, viewport, timers heap, request queue, console buffer, dirty flag). Connected `<script src>` insertions queue a `LoadScript` exactly once.
2. **`prelude.js`:** builds the Web API in JS, with wrappers cached by id:
   - **Nodes and documents:** `Node`, `Element`, `Text`, `Comment`, `DocumentFragment`, `Document`, and a detached `Document` for `createHTMLDocument`/`DOMParser`. It is a separate `<html>` subtree in the same arena, so jQuery-style feature tests never touch the page.
   - **Events:** the full capture/target/bubble dispatch, `once`, `stopImmediatePropagation`, inline `on*` attributes and properties, `window.on*`.
   - **Element helpers:** `classList`, `dataset`, `style` (a Proxy over the style attribute), `innerHTML`/`outerHTML`, `insertAdjacent*`, `closest`/`matches`.
   - **Scheduling:** timers, `requestAnimationFrame` (16 ms), `requestIdleCallback`, `queueMicrotask`.
   - **Navigation:** `location`, `history.pushState`.
   - **Networking:** `URL`, `URLSearchParams`, `Headers`, `Response`, `fetch`, `XMLHttpRequest`.
   - **Globals:** `Storage` (in-memory), `btoa`/`atob`, `navigator`/`screen`/`performance`/`crypto`/`matchMedia`.
   - **Stubs:** observers (`IntersectionObserver` reports every target visible once).

**Mutable DOM** (`crates/oxide-html/src/mutate.rs`):
- Node operations: `detach`, `insert_before` (moves; rejects hierarchy errors), `create_*`, `set_attr`/`remove_attr` (keep the cached `id`/`classes` in sync), `set_text_content`.
- Copying: `clone_node`, `import`.
- HTML I/O: `set_inner_html` (the real parser), `serialize`.
- Ids are stable: detached nodes stay in the arena.
- **Consequence:** the cascade (`oxide-css/src/style.rs`) now walks in tree order, because a moved node can have a smaller id than its new parent. A regression test covers this.

**Input:**
- Hit testing: `DisplayList.hits` (element rects in paint order) and `hit_at(x, y)`. Text runs carry `Hit { link, node }`.
- Click routing: `webview.rs` emits `Action::PageClick { tab, node, link, new_tab }`. `WindowState::apply` (`app.rs`) routes it:
  - Ctrl-click on a link opens a new tab directly.
  - Otherwise, if the tab has a script host, the click goes to `HostMsg::Click`. The prelude dispatches pointer, mouse and click events, then runs the default action: follow the nearest `a[href]`, evaluate `javascript:` URLs, or treat `#hash` as a same-document navigation.
  - Without a host, links navigate as before.
- `LoadEvent::Navigate` from scripts goes through `Browser::navigate`.

**Measured:**
- Hacker News: 1 script, 13 ms.
- Wikipedia "Rust (programming language)": 4 scripts plus ResourceLoader modules (jQuery and friends), ~100 ms, then a full relayout of the snapshot. Link clicks still navigate.
- Verified in the window and by `--dump --click`.

**Interaction (Phase 4 polish).** Every loaded page now gets a page thread, scripts or not, because input is handled there.
- **Element state** (`oxide_css::ElementState { hover, active, focus, focus_visible }`, in `selector.rs`) is passed through `StyleContext.state` into matching. It lives outside the DOM.
  - `Styles` records the state it was computed with.
  - `restyle_for_state` diffs the old and new hover/active/focus ancestor chains. It re-matches only the state-dependent rules (a separate rule index) and restyles the subtrees whose matches changed.
  - It scans descendants only when a state selector reaches them (`.menu:hover .item`). Sibling-reaching state selectors are not covered.
- **`Page`** now shares `document: Arc<Document>`, `styles: Arc<Styles>` and `form: Arc<FormState>`. A state-only publish reuses the document Arc, and hovers that change no style aren't sent at all (`script.rs::publish`).
- **Form state** (`oxide_html::form`): `FormState { values, focus, caret }` holds dirty values; `is_text_field`, `is_focusable` and `default_value` are helpers.
  - Layout calls `layout_document_with(doc, styles, form, …)`, which draws values (masked for passwords), the caret and horizontal scrolling of long values.
  - `Replaced::Check` draws checkboxes and radios.
- **Runtime input** (`oxide-js/src/input.rs`):
  - Pointer: `pointer_move`, `pointer_down` (sets `:active`, focuses the nearest focusable ancestor), `pointer_up` and `click`.
  - Focus: `focus` and `focus_next` (Tab).
  - Keys: `key_down` (`keydown`, then the default action: editing, Tab, Enter/Space activation), `key_up` and `insert_text`.
  - The prelude implements the events, activation (checkbox and radio toggles with revert, labels, submit/reset buttons, `<summary>`), `doFocus` with `change`-on-blur, and GET form submission (POST is refused with a console warning).
- **UI routing:**
  - `webview.rs` emits `Action::PageInput { tab, event: Hover | Down | Up }` every frame the pointer is over a page. `app.rs::route_page_input` dedupes hover, sends `PointerMove(None)` when the pointer leaves, and gives the clicked page keyboard focus (`page_focus`).
  - `page_key` forwards keys that browser shortcuts didn't take, on press and on release.
  - CSS `cursor` picks the mouse cursor.
- **CSS additions:** `outline` (painted after content by `display.rs`) and `cursor`. UA rules: a copper `:focus-visible` ring and default cursors.
- **Measured** on Wikipedia: a hover restyle takes 1–12 ms (1 element), against ~37 ms for a full cascade. Relayout of the snapshot takes ~14 ms.

**Compatibility quick wins (after Phase 4):**
- **`oxide-net`:**
  - `Request` gained `method`, `body`, `headers` (page-set and filtered by `forbidden_header`), `browser_headers` (Oxide-only: `Origin` and preflight headers) and `credentials`; use `with_body`.
  - The body type is `Full<Bytes>`. Redirects follow Fetch §4.4 method rewriting, and only GET is cached.
  - `decode_body` handles gzip/deflate (zlib or raw)/br via `flate2` and `brotli-decompressor`.
  - The cookie jar gained `script_cookies`/`set_from_script` (`HttpOnly` filtered), exposed as `NetClient::document_cookie`/`set_document_cookie`.
- **`oxide-core`:**
  - `PostBody` travels through `LoadEvent::Navigate { post }`, `Browser::navigate_with`, `LoadRequest.post`, `Loader::start_with` and `load_page_with`. History stores only the URL, so going back reloads with GET.
  - `script.rs::js_fetch` enforces CORS (preflight, `Access-Control-Allow-Origin`/`-Credentials`, exposed-header filtering, opaque `no-cors`).
  - `JarAccess` implements `oxide_js::CookieStore`.
- **`oxide-js`:**
  - New `HostRequest::Submit` and an extended `HostRequest::Fetch` (bytes, headers, mode, credentials).
  - Mutation natives record `MutationRecord`s (with the ancestor path at mutation time) while observers exist. `Runtime::run_jobs` delivers them after promise jobs.
  - The prelude adds `TextEncoder`/`TextDecoder`, `Blob`/`File`/`FormData`, `Request`, `AbortController`, `TreeWalker`/`NodeIterator`, `MessageChannel`, `postMessage`, `Image`/`Audio`/`Option`, `createEvent` and a no-op canvas 2D context.

**Phase 4 gaps (next work):**
- **Input:**
  - Text fields are single-line: textarea line breaks render as spaces.
  - No selection, clipboard paste or IME. `HostMsg::Text` exists for paste/IME.
  - No `<select>` popup.
  - No focus ring on inline elements: `outline` paints only on fragments with boxes.
  - Keys don't scroll the page.
  - Caret placement by click position is missing: a click puts the caret at the end.
- **Unimplemented APIs:** geometry (`getBoundingClientRect`, `offset*`, `scroll*` return 0); no `document.write`, custom elements, Shadow DOM, iframes or WebSockets; canvas 2D is a no-op stub; `fetch` bodies are delivered as text.
- **Script support:** ES modules are skipped; `async`/`defer` run in document order.
- **Not re-evaluated:** media queries on resize. (Images added by scripts load since Phase 8; see §6e.) `HostMsg::Resize` exists, but the UI doesn't send it yet.
- **Timers:** background-tab timers aren't throttled.
- **Process model:** scripts share the browser process, with no sandbox or IPC. The per-tab thread with message-passing is the seam for Phase 5 renderer processes.
- **Off-thread layout:** still pending (first layout of a large page is ~90 ms on the UI thread).

---

## 6b. Phase 5: persistence, process isolation and tooling

- **`oxide-core/src/profile.rs`:** `Profile::default_dir()` (`OXIDE_PROFILE`, else `%LOCALAPPDATA%\Oxide\Profile` or the XDG data dir) and `Profile::open(dir)`, which opens `browser.db`. Tables:
  - `history(url PK, title, visits, last_visit)`
  - *(since schema 9, §6t)* `visits` (each visit with its time) and `marks` (bookmarks and folders, in order) in place of `bookmarks`
  - *(since schema 7, §6p: all by window)* `windows`, `session_workspaces`, `session_groups`, `session_tabs(ws = -1 for essentials, history = back/forward list, newline-joined)`

  Methods:
  - `begin()` (`windows.rs`, §6p) restores the saved session, or an empty one at the first start.
  - `apply(&[ProfileChange])` records changes.
  - `save_session(&Session)` writes the session, skipping it when unchanged.
- **`oxide-core/src/session.rs`:**
  - Plain-data `Session`/`SessionWorkspace`/`SessionTab`/`SessionGroup`.
  - `Browser::session()` and `Browser::from_session()`: tabs come back unloaded, the active tab is activated (so it loads), and empty workspaces get a new tab.
  - `ProfileChange::{Visit, Bookmark, ClearHistory}`, queued by `Browser` (visits in `apply_load_event`, `set_bookmark`, `clear_history`) and drained with `take_profile_changes()`.
- **`oxide-net`:**
  - `NetClient::with_storage(mode, Some(dir))` opens `cookies.db` (`CookieJar::open`: write-through for cookies with an expiry, expired rows dropped at start; `Expires` is parsed now) and `Cache/http.db` (`DiskCache`: one table with BLOB bodies, 256 MB budget, LRU eviction; ages are stored as wall-clock time and rebased onto `Instant` at load).
  - `HttpCache::get` falls through to disk and promotes hits to memory.
  - `clear_cache()`/`clear_cookies()` exist.
- **UI** (`app.rs`):
  - `create_window` opens the profile, builds the shell with `Shell::with_browser`, and passes the profile folder to `Loader::with_profile`.
  - `WindowState::persist(force)` runs every frame: it applies changes immediately and saves the session at most every 2 s, or always on close (`CloseRequested`, the close button).
  - Bookmark toggling goes through `Browser::set_bookmark`.
- **Verified:** a run with a scratch `OXIDE_PROFILE`, a graceful close and a second run restored the session with HN active and loaded. HN's CSS came from the disk cache in 2 ms instead of 1,511 ms.
**Process isolation (Phase 5):**
- **Renderer** (`renderer.rs`): `run_page(PageInit, Receiver<HostMsg>, Arc<dyn Link>)` is the page loop (the old script thread, minus networking and styling).
  - `Link::send(FromPage)` and `Link::get_cookie` are the renderer's only channel to the browser.
  - `renderer::main()` is the process entry (`oxide --renderer`, dispatched first in `crates/oxide/src/main.rs`). *Since Phase 15 the browser starts it confined (§6l).* It checks its sandbox, reads `ToPage::Init`, then pumps stdin. Cookie answers go to a dedicated channel so `document.cookie` can block.
- **IPC** (`ipc.rs`):
  - `ToPage { Init, Host(HostMsg), Cookie }`.
  - `FromPage { Ready(SandboxReport), Update { document?, url, state, form }, Navigate, Fetch, LoadScript, GetCookie, SetCookie, Log, ScriptsRan }`.
  - Frames are a `u32` length plus `postcard`, capped at 512 MB (128 MB from a renderer since Phase 15). DOM, form, element-state, key and fetch types derive serde.
- **Browser side** (`script.rs`):
  - `spawn(..., &RendererMode, Option<&Job>)` starts either a thread (`ThreadLink`) or a process (`launch`: `CREATE_NO_WINDOW`, assigned to the job, `Init` written to stdin, a reader thread feeding the broker).
  - The `Broker` thread coalesces updates, restyles (`compute_styles` / `restyle_for_state`) and publishes `LoadEvent::Updated`. It also performs fetches (CORS) and script loads, answers cookie requests only for the page's origin, ignores cross-origin URL changes, and turns an unexpected exit into `LoadEvent::Crashed`.
  - Dropping `ScriptHandle` marks the exit as expected and kills the child.
- **Sandbox** (`sandbox.rs`):
  - `Job`: kill on close, die on unhandled exception, a 4 GB per-process memory limit, and UI limits (desktop, display settings, exit Windows, global atoms, handles, clipboard read/write, system parameters).
  - `lower_current_process()`: `AdjustTokenPrivileges(DisableAll)`, integrity set to `WinLowLabelSid`, and a probe write to `%TEMP%` that must fail.
- **Modes:** `Loader::set_renderer(RendererMode::default_for_app())` uses processes unless `OXIDE_SINGLE_PROCESS` is set; `Loader::renderer_pid(tab)` reports a tab's renderer. A crash shows `PageError::Crashed` with "Try again".
- **Hang detection** (`watchdog.rs`, driven by the broker):
  - The broker sends `HostMsg::Ping(seq)`, one at a time, every 2 s. The renderer's page loop answers `FromPage::Pong(seq)` between tasks, so a script stuck in a loop never answers. Pongs for any other `seq` are ignored.
  - After 10 s without an answer the broker sends `LoadEvent::Unresponsive { unresponsive: true }`. `Browser::is_unresponsive` then makes `pages.rs` draw a floating bar on the overlay layer with *Wait* and *Stop page* (`Action::PageHang` → `Loader::wait_for` / `Loader::stop`). A late pong withdraws it.
  - *Wait* restarts both clocks. After 30 s, or on *Stop*, the broker sends `LoadEvent::Hung`. The loader drops that tab's `ScriptHandle`, which kills the process, and the tab shows `PageError::Stopped` ("This page stopped responding").
  - Timings come from `WatchdogConfig` (`Loader::set_watchdog`); tests shorten them.
  - The broker now wakes at least every 500 ms and ends when `closing` is set, since `ScriptHandle` holds a sender to it for *Wait*/*Stop*.
- **Tests:** `crates/oxide/tests/renderer_process.rs` runs the real binary. It covers a DOM change and hover over IPC, crash detection after `taskkill`, renderer replacement on navigation, no renderers left after the loader drops, and hang detection: report then kill, *Wait* then *Stop*, and no false alarm for a page that blocks 200 ms at a time.

**Cookies, cache and IPC hardening (after hang detection):**
- **Cookie sites** use the public-suffix list (`psl` crate, compiled in): `cookies.rs::site_of` returns the registrable domain, so `a.co.uk` and `b.co.uk` are separate partitions and `alice.github.io` is its own site. A `Domain` attribute naming a public suffix is refused unless it is the host itself (then the cookie is host-only). `cookies.db` v2 (a `Migration::Code` step) recomputes stored partitions and drops cookies set for a public suffix.
- **`Vary`**: the client builds its request headers before the cache lookup (`client.rs`, `outgoing`). `HttpCache::get_for` / `store_for` record the request headers a response's `Vary` names and only answer matching requests. One variant is kept per URL, and `Vary: *` is never stored. `Cache/http.db` v2 adds a `vary` column and drops pre-`Vary` entries whose responses vary.
- **Migrations** can be SQL (`Migration::Sql`) or Rust (`Migration::Code`, for changes SQL can't express).
- **IPC** frames are `postcard` (bincode 1.x was unmaintained). `read_frame` allocates only as bytes arrive and refuses trailing bytes. A test feeds it 20,000 mutated or random frames.
- **Time limit:** one task may run script for `oxide_js::SCRIPT_BUDGET` (20 s; §6h). It ends runaway loops in renderer *threads*, which the watchdog can't kill. `try/catch` can't swallow it.

**Clear browsing data** (`oxide-ui/src/clear_data.rs`, palette or `Ctrl+Shift+Del`):
- A modal sheet with a time range and three checkboxes: history, cookies and cached files.
- `Action::ClearData` → `WindowState::clear_browsing_data` (`app.rs`). History uses `ProfileChange::ClearHistory { since }`, and the in-memory list is then reloaded from the profile. The cache uses `NetClient::clear_cache_since`. Cookies have no creation time, so they are always cleared in full, and the sheet says so.

**DevTools** (`oxide-core/src/devtools.rs` for data, `oxide-ui/src/devtools.rs` for UI; `F12`, `Ctrl+Shift+I`, `oxide --devtools`):
- **Data:**
  - Each tab has a `TabLog` (console entries and `NetRecord`s, 1,000 of each at most) in `Loader.logs`. It starts fresh with each navigation.
  - The tab's load task and broker use `NetClient::with_observer`, so every request they make (document, styles, images, scripts, `fetch`) is recorded. `data:` URLs don't go through the client, so they aren't listed.
  - The broker appends `FromPage::Log`, `FromPage::EvalResult` and requests blocked by CORS.
- **Eval:** the UI calls `Loader::eval(tab, src)`, which logs the input and sends `HostMsg::Eval`. The renderer runs `Runtime::eval_console`, flushes the console, and answers `FromPage::EvalResult`. This is the only DevTools message the renderer sees.
- **UI:**
  - A dock under the viewport (`devtools::split`, resizable from its top edge) with Elements, Console and Network panels.
  - **Elements** walks `Page.document` (the tree rows are rebuilt each frame from the expanded set) and shows `devtools::computed_rows(Page.styles[node])` plus the box from `DisplayList.hits`.
  - **The picker** (`Ctrl+Shift+C`) runs in `devtools::page_overlay`, which `pages::web` calls after painting. It withdraws that frame's page actions, so the page gets no input while picking, and it outlines the hovered or selected element on the overlay layer.
  - **Console** keys (typing, Enter, Up/Down history, Esc) are handled in `app.rs::on_key` while `devtools.input_focused`.
  - **Network** shows status, method, name, type, size, time and a waterfall measured from the navigation's start.
- **Limits:** the console shows values as one line of text (`engine/v8/display.rs`), with no object inspection. There's no style editing. The tree is read-only.

- **Remaining for Phase 5:**
  - sandboxing on macOS and Linux, and an AppContainer token on Windows (renderers already have no network of their own: the broker makes every request)

---

## 6c. Phase 6: layout fidelity and responsiveness

Done on top of Phase 5, in `docs/history.md` Milestone 2 order. Each item has unit tests, and the end-to-end ones are in `crates/oxide-core/tests/script_host.rs` and `crates/oxide-layout/src/layout.rs`.

- **Renderer input checks (first, before Phase 6).** `Document::validate` checks ids, parent/child/sibling agreement and cycles. The broker runs it on every document a renderer sends, and also checks that the hover, active, focus and form ids exist (`script.rs::check_update`). A renderer that fails is stopped and the tab shows the crash page. Renderers also ignore node ids their own document doesn't have.
- **6.1 Media queries and viewport units follow the viewport.**
  - Sheets are kept with their `media` conditions (`Stylesheet::conditions`). Only sheets that can match no screen size (`media=print`) are dropped at load.
  - The UI reports each page's real size (`Action::PageViewport`, once per page and size), and the broker handles it in `Broker::resize`: it tells the renderer and re-runs the cascade only if `oxide_css::dependence::media_results` changed or the page uses viewport units.
- **6.2 Geometry APIs from real layout.**
  - **To the page:** after each layout, the UI sends every element's border box and the page size (`HostMsg::Layout`), and scroll changes (`HostMsg::Scroll`).
  - **In the prelude:** `getBoundingClientRect`, `offset*`, `client*`, `scroll*`, `scrollX`/`scrollY` and `IntersectionObserver` answer from these. Before the first layout, everything counts as visible, so headless runs behave as before.
  - **From the page:** `scrollTo`, `scrollIntoView` and setting `scrollTop` send `FromPage::ScrollTo`, which the window applies.
  - **Limits:** `offsetParent` is always the body, since the page has no computed styles.
- **6.3 Off-thread layout.**
  - `webview::LayoutWorker` lays pages out on the `oxide-layout` thread, using its own measurement-only `TextSystem`, and keeps only the newest job per tab.
  - The UI keeps the last layout of the same navigation until the new one lands. A new page shows its canvas first.
  - `CachedLayout` holds its `Arc<Page>` so a freed page's address can't be mistaken for a new one.
- **6.4 Paint.**
  - **Corners:** all four `border-radius` corners are drawn. The quad `line` field carries the four radii for rects and shadows.
  - **Gradients:** `oxide-css/paint.rs` parses `linear-`/`radial-gradient` and their `repeating-` forms, and `background-image` is now an `ImageSource` (URL or gradient). `oxide-ui/gradient.rs` rasterises gradients on the CPU into cached textures, which the image pipeline draws.
  - **Shadows:** outer `box-shadow` layers are drawn with the shadow quad.
  - **Transforms:** `transform` is reduced to scale and translation about `transform-origin`, and applied while flattening to everything the box paints, its hit and link regions, and positioned descendants (`display::Xf`).
  - **Not rendered:** rotation and skew, true opacity groups, and per-corner radii on gradients and images (they use the top-left radius).
- **6.5 Web fonts.**
  - The parser keeps `@font-face` rules. `oxide-core/fonts.rs` picks the first usable source (WOFF2, WOFF, TrueType, OpenType), fetches up to 32 per page after the page is shown, and decodes them (WOFF2 via `woff2-patched`, since Phase 29 `woff2.rs`, WOFF 1.0 via `flate2`).
  - `TextSystem::add_font` registers each font under its CSS family name in both the UI's and the worker's text systems. `Page.fonts.version()` is part of the layout key.
  - **Limits:** fonts are registered browser-wide (not scoped per page), and `unicode-range` and `font-display` are ignored.
- **6.6 CSS Grid.**
  - `oxide-css/grid.rs` handles the values. `oxide-layout/src/layout/grid.rs` does the layout, and grid containers share `BoxKind::Flex`, dispatched by `display`.
  - **Supported:** tracks (fixed, %, fr, auto, min-/max-content, `minmax`, `fit-content`, `repeat` with counts, `auto-fill`, `auto-fit`); line numbers, negative lines, spans and named areas; sparse row- or column-major auto-placement; fr resolution; stretch and alignment.
  - **Not supported:** named lines, `dense` packing, baseline alignment, and spanning items' contribution to column sizes.
- **6.7 Smaller layout gaps.**
  - **Text:** `text-align: justify`; `overflow-wrap: break-word | anywhere`; `word-break: break-all` (`Piece::Soft` break points).
  - **Tables:** `rowspan` (slot grid in `table_slots`); `border-collapse: collapse` (no spacing, shared inner borders).
  - **Flex:** `align-content` for wrapped lines.
  - **Scroll containers:** `PaintItem::PushScroll`, `DisplayList::scrollers`, per-tab offsets in `Shell::element_scroll`, and the wheel goes to the innermost scroller that can move.
  - **Scroll limits:** vertical only; `element.scrollTop` in scripts doesn't see these offsets; positioned descendants painted outside a scroller don't scroll with it.

## 6d. Phase 7: platform and input

Done on branch `phase7` in `docs/history.md` Milestone 3 order, one commit per item (the input sub-items each have their own, except caret placement and selection, which share code). Unit tests sit next to the code; end-to-end ones are in `crates/oxide-core/tests/script_host.rs` (thread mode) and `crates/oxide/tests/renderer_process.rs` (real processes).

- **7.1 ES modules** (`oxide-js/src/modules.rs`).
  - The engine's module hook must answer at once, and the renderer never blocks on the network. So a `<script type=module>` graph loads **in rounds**: the hook finds a module missing, requests it (`HostRequest::LoadModule` → `FromPage::LoadModule` → `HostMsg::ModuleLoaded`) and fails the load; each answer retries every waiting root. Siblings are fetched in parallel; each round discovers one level.
  - **`import()`** can't be retried (its promise is the page's), so a dynamic import of an unloaded module fetches it **synchronously** through `ModuleFetcher` (`FromPage::LoadModuleSync`, answered by `ToPage::Module(url, result)` on a separate channel, like cookies). The page blocks meanwhile (20 s timeout). *(Since Phase 24 it doesn't: V8 hands the import over, and the promise settles when the graph is there, §6u.)*
  - Each module keeps its URL, which gives relative resolution and `import.meta.url`. Import maps (`imports`, exact and prefix keys) resolve bare specifiers.
  - Parser-inserted modules are deferred, run in document order after classic scripts, and `DOMContentLoaded` waits for them (`run_page` loop). `nomodule` scripts no longer run.
  - The broker fetches modules in CORS mode and refuses non-JavaScript MIME types (`script.rs::fetch_module`).
  - Dynamically inserted inline scripts (classic and module) now run at the next checkpoint; inline scripts parsed by `innerHTML`/`DOMParser` never run.
- **7.2 Iframes** (`oxide-core/src/frames.rs`).
  - *Since Phase 14 (§6k), frames of the same origin share a renderer and `srcdoc` has its parent's origin.* Each `<iframe>` is a **frame**: a page loaded and run like a tab's, with its own renderer (so cross-origin frames are process-isolated), under an id from a range tabs never use (`FRAME_ID_BASE`, `is_frame`). The loader, layout cache, scroll maps and input routing treat frame ids like tab ids; only `FrameTree` knows where frames sit.
  - `FrameTree::sync(parent, parent_nav, page)` runs when a tab or frame page arrives or changes: new iframes load, changed `src` navigates, removed ones close with their descendants. Limits: depth 4, 16 frames per document. `srcdoc` loads as a `data:` URL (opaque origin).
  - Frames are partitioned by the tab's site: `Page::top` (and `Loader::start_frame`) carry the top-level URL for requests and cookies (`NetClient::document_cookie_in`); CORS still uses the frame's own origin (`js_fetch(page, top)`).
  - `postMessage`: the renderer names only a target (`MessageTarget::{Parent, Top, Child(node)}`) and a target origin. `FrameTree::route_message` checks the origin against the receiver's real page and gives the receiver the sender's real origin. `parent`/`top`/`contentWindow` are `RemoteWindow`s; `contentDocument` is `null`. The iframe element gets `load` (`HostMsg::FrameLoaded`).
  - UI: `webview::paint` lists `<iframe>` boxes as `Embed`s (they're `Replaced::Image { by_node: true }`), and `pages::frames` paints each frame's layout there, clipped, with its own scroll. `Shell::frame_rects` routes the wheel to the innermost frame. Links in frames load in the frame (`app.rs`).
- **7.3 Custom elements and Shadow DOM.**
  - DOM (`oxide-html/src/shadow.rs`): a shadow root is a parentless stand-in element (`oxide-shadow-root`) linked through `Document::shadows`/`hosts` maps, so document walks and selectors never enter it. `flat_children`/`flat_descendants`/`flat_parent` give the rendered tree (slots and fallback). `insert_before` refuses host-including ancestors; `validate` refuses inconsistent or looping shadow maps.
  - Cascade (`style.rs::Scopes`): one rule index per distinct set of shadow `<style>` sheets (parsed and cached by text). `:host`/`:host()` (a pseudo-class) and `::slotted()` (`Combinator::Slotted`) reach across with `Origin::Shadow`, ranked below the outer tree's normal rules. Inheritance follows the flat tree; `slot { display: contents }` in the UA sheet. Element-state restyles fall back to a full cascade when the document has shadow roots.
  - Layout builds boxes from `flat_children`.
  - JS: `attachShadow`, `ShadowRoot`, slots' `assignedNodes`, `getRootNode`, event retargeting across shadow roots (composed and trusted events cross). `customElements` (define/get/getName/whenDefined/upgrade) with upgrades, `connectedCallback`/`disconnectedCallback`/`attributeChangedCallback`; natives record connection changes of custom-element names (`State::ce_reactions`), flushed when the DOM call returns.
- **7.4 Input.**
  - **Text fields** (`oxide-layout/src/layout/field.rs`): inputs and textareas share one routine. Textareas wrap and scroll to the caret's line; `rows` sizes them. Every text field records its character geometry in `DisplayList::fields` (`TextField`, `caret_at`, `caret_rect`).
  - **Caret and selection:** a press in a field sends `HostMsg::Caret { node, caret, extend }`; `FormState::anchor` holds the selection; the layout paints it. Shift/arrows, Ctrl+A, typing over a selection, `selectionStart/End`, `setSelectionRange` and `select()` work.
  - **Page text selection** is the UI's (`webview::TextSelection`, per tab and frame in `Shell::selections`), found while painting; a drag is not a click.
  - **Clipboard:** only the UI process touches it (`arboard`). Copy/cut in fields fire `copy`/`cut` events, then `FromPage::Copy`, honoured only within 2 s of the user's Ctrl+C/X in that page (`WindowState::copy_request`). Paste: Ctrl+V reads the clipboard and sends `HostMsg::Paste` (a `paste` event, then `insertFromPaste`). Password fields never copy.
  - **`<select>`** (`oxide-ui/src/select_popup.rs`): the control shows the selected option with ▾; a click or Space/Enter/F4/Alt+↓ (`FromPage::OpenPicker`) opens a chrome overlay anchored with the layout's hit boxes and `Shell::views` (where each page was drawn this frame). The choice returns as `HostMsg::SelectOption`. Up/Down on a closed select step directly.
  - **Keyboard scrolling** is the renderer's default action for uncancelled keys outside fields (`input.rs::scroll_key`), sent through the existing `ScrollTo`. Keys now reach the active tab without a click (`WindowState::key_target`).
  - **Inline focus rings:** inline spans paint their outline per line, after the text (`layout.rs::span_rect`).
  - **IME:** the window enables IME while a page's (non-password) text field has the keyboard and places the candidate window at the caret (`app.rs::update_ime`). Pre-edit text is `HostMsg::Composition` → `FormState::preedit`, drawn underlined at the caret; commits are `HostMsg::Text` (`compositionend`, then insertion).
- **7.5 APIs.**
  - **Byte-exact `fetch`:** `FetchResponse::body` is `Vec<u8>` and reaches the page as a `Uint8Array`; `Response`/XHR keep bytes and decode with the native `decodeUtf8`.
  - **`localStorage`** (`oxide-core/src/storage.rs`): kept by the browser in `Local Storage.db` (schema-versioned), keyed by origin and partitioned by top-level site; opaque origins stay in memory. The renderer starts with a snapshot (`PageInit::local_storage`) for synchronous reads and sends writes (`FromPage::Storage`), which the broker applies to the page's real origin within a 5 Mi-unit quota. Brokers subscribe to their origin, so other tabs update and get `storage` events. Clear browsing data (cookies) also clears it.
  - **WebSockets** (`oxide-net/src/websocket.rs`): the browser connects over our own TCP/rustls streams (tungstenite only for framing), with the page's cookies, Origin and the HTTPS policy. The broker runs each socket as a task (`Connection::pump`) and relays by the page's socket id. Limits: 255 sockets per page, 64 MiB per message.
  - **Canvas 2D** (`oxide-js/src/canvas.rs`): bitmaps live in the renderer (tiny-skia), so `getImageData` is synchronous. The prelude's `CanvasRenderingContext2D` keeps state and device-space paths; text comes from system font outlines (fontdb + ttf-parser, loaded on first use inside the sandbox). Changed bitmaps go to the browser (`FromPage::Canvas`, validated: a canvas of the page, ≤ 4096², exact byte count) and are stored with `ImageStore::insert_quiet` under `image::canvas_key(node)`, so the page repaints without relayout.

**Phase 7 limits** (also in `docs/history.md` "Follow-ups found in Phase 7"):
- `import()` of an unloaded module blocks the page while it loads.
- `target=_top`/`_blank` links in frames load in the frame. (Iframes in paint order and srcdoc origins: fixed in Phase 14.)
- No `adoptedStyleSheets`, `:defined`, `slotchange`, customized built-ins, or shadow trees in DevTools.
- No double/triple-click selection or `window.getSelection()`; no `<select multiple>`; textarea Up/Down follow the text's lines, not the wrapped ones.
- Canvas can't draw `<img>`/`<video>`; no shadows, patterns, conic gradients, `isPointInPath`, text shaping or font fallback; large animated canvases send every changed frame over IPC.
- ~~WebSocket `bufferedAmount` is always 0.~~ (Phase 24)
- Not driven by hand in the app (no keyboard or mouse control was available while testing): clicks inside iframes, the select popup, drag selection, the clipboard, keyboard scrolling and a real IME. They have unit and integration tests; screenshots confirmed iframes, web components, textareas, the select control and canvas rendering.


## 6e. Phase 8: real sites (Google and YouTube)

Done on branch `phase8` (off `main` at 5ce1207), one commit per blocker, in the order the sites hit them. `docs/history.md` "Phase 8" has the gap analysis with how each was found, what still blocks, and the order to tackle it. Reduction tests for Web APIs are in `crates/oxide-js/src/compat_tests.rs`; the others sit next to their code.

**Where the sites stand.** Screenshots of each are in the session notes folder.
- **Google homepage:** renders fully. Google serves Oxide its basic-HTML variant.
- **Google search:** the JS check page runs to the end (sets `SG_SS`, reloads), then Google answers **429 with its `/sorry` reCAPTCHA page**. The widget renders in its iframe, but its script needs **Web Workers** (not built), so it can't be solved yet. Per §8.2, nothing here disguises Oxide or works around the check.
- **YouTube home:** the Polymer app boots under ShadyDOM. The masthead renders (logo, icons, search box, Sign in) and the feed shows the "Try searching to get started" nudge, which is what a signed-out visitor without history gets in Chrome too. The mini-guide is built but its entries don't paint.
- **YouTube results** (`/results?search_query=…`): the results show (20 `ytd-video-renderer`s: titles, badges, summary card, Shorts shelf) since `document.all` became a real `[[IsHTMLDDA]]` object; YouTube's binding sanitizer compares values with it. Thumbnails load as they near the viewport (image loading, IntersectionObserver and template-document fixes below); the channel name and view-count lines are laid out but don't paint.
- **YouTube load time:** the 9.8 MB `m=late,app` bundle parses in 2.2 s and compiles in 0.8 s (was 8.3 s + 9.4 s; see the Boa patch below), and runs in 1.1 s. The renderer then keeps a core busy ~18 s running YouTube's scheduled jobs in the interpreter (results ~10 s, thumbnails ~20 s, logo and icons ~28 s after opening the page). Since the `boa_gc` patch the GC takes ~13% of that instead of ~27%, and the logo appears at ~24 s.

**Robustness**
- **Broker panic:** a renderer could crash the broker thread by naming a canvas node newer than the broker's copy of the DOM (`Document::node` indexed out of bounds). The renderer now sends the DOM before canvas frames, and the broker uses `Document::get_element`, which returns `None` for unknown ids. Use it for every node id that comes from a renderer.

**DOM and Web APIs (`prelude.js`)**
- **Interfaces:** every element gets its real interface. `HTMLElement` is also the custom-element base; there are ~60 `HTML*Element` and ~30 `SVG*Element` classes (`htmlTags`/`svgTags` → `elementProto(id)`). An element is SVG when created with `createElementNS(SVG_NS, …)` (`svgCreated`) or parsed under an `<svg>`; SVG `tagName`/`localName` get their camelCase back. Members live where the platform has them: `give()` copies a descriptor from `Element.prototype` to the specific interfaces and the leftovers are deleted from `Element`; `reflect()` defines typed attribute reflection (bool, long, url, string). `DocumentFragment` is a `Node` with the ParentNode members; `CharacterData` has the data and ChildNode methods; `CDATASection`, `ProcessingInstruction`, `DocumentType` and `Window` exist (the global's prototype is `Window.prototype`).
- **`<template>`:** `content` is a real fragment. The parser leaves template contents as children, which move into the fragment on first access (`templateContents`). `cloneNode` keeps fragments as fragments and copies template contents; `importNode`/`adoptNode` exist. `elementsNamed` (custom-element upgrades) doesn't descend into templates.
- **Attributes:** `el.attributes` is a live `NamedNodeMap` (a Proxy for index access) of `Attr` nodes, cached per element. There are also `get/set/removeAttributeNode` and `createAttribute`. `el.style = "…"` forwards to `cssText`.
- **Other APIs:**
  - `Range`/`StaticRange`/`Selection`. Ranges aren't live, and the page's selection only holds ranges the page itself added.
  - A real `compareDocumentPosition`.
  - ~17 more event interfaces, with legacy `keyCode`/`which`; no `ontouch*` (no touch screen).
  - `Performance` with `timing` (lifecycle marks), `navigation`, User Timing and a navigation entry.
  - `CSS.supports` (native `cssSupports` → `oxide_css::supports`, which answers for what the cascade applies, with not/and/or/selector() conditions), `CSS.escape`.
  - Window and screen sizes are whole pixels (YouTube's API rejects 691.25).
  - `document.all` is a real `HTMLAllCollection` with `[[IsHTMLDDA]]` (native `allCollection`, from Boa's Annex B support): typeof "undefined", falsy, `== null`, but not `=== undefined`. YouTube's binding sanitizer relies on that last part; without it the search results were bound `hidden`. `item`/`namedItem`/`length` work, indexing doesn't.
  - A node's `ownerDocument` is its tree's document: the page, the inert template contents owner document (anything under a template's contents), or a `createHTMLDocument`/`DOMParser` document (`nodeDocument` in the prelude). Only the page upgrades custom elements on `createElement`; Polymer builds `<dom-repeat>`s in template contents and copies binding text onto them.
  - `IntersectionObserverEntry` exists with its members on the prototype (YouTube's W3C polyfill replaces the native observer otherwise), and `rootMargin` takes 1–4 px/% values.
- **Image loading** (`FromPage::LoadImage` → broker → `HostMsg::ImageLoaded`): an `<img>` asks for the URL it shows whenever it changes (src/srcset set, or created with one by the parser, `innerHTML` or a clone; not in template contents). The broker answers from `page.images` (which now records failures), waits for the page loader's own images, or fetches and decodes with `image::fetch_image`, repaints, and replies. The page fires `load`/`error` and sets `naturalWidth`/`naturalHeight`, `complete`, `currentSrc`, `decode()`. Each published snapshot's images (CSS backgrounds too) are fetched if nobody has; at most `MAX_PAGE_IMAGES` (2,000) per page.
- **Geometry for hidden boxes:** `DisplayList::boxes` holds element boxes that can't be hit (`visibility: hidden`, empty); `element_boxes` uses them for elements with no hit region, so scripts can measure and observe them. An atomic inline's percentage height resolves against its block container's definite height.
- **Boa patch** (`vendor/boa_ast`, wired in with `[patch.crates-io]`, excluded from the workspace; `vendor/README.md` says what changed and when to drop it): `boa_ast`'s `Scope` looked names up by scanning its bindings, so a function with N `var`s parsed and compiled in O(N²). YouTube's bundle is one such function. A name → position map makes it linear (test `a_function_with_many_vars_loads_in_linear_time`: 13.8 s unpatched, 0.9 s patched). `boa_engine`'s declaration instantiation still uses `Vec::contains` for names.
- **GC patch** (`vendor/boa_gc`): `used_space_percentage` 50 instead of 70, so the heap grows to 2× the live data between collections instead of 1.43×. (Phase 10 raised it to 3×: 33.) Measured on a headless YouTube load: CPU 35.7 s → 28.5 s, peak memory 1,149 → 1,169 MB; 3× gained nothing more.
- **Script timing:** `Runtime::run_script` parses, compiles (`Script::codeblock`) and evaluates in separate steps and logs each one's time (`eval_timed`, `SLOW_SCRIPT` = 100 ms).
- **ResizeObserver:** driven by layout geometry (`__oxide_geometry` → `recheckResizes`). A target is reported when observation starts, at 0×0 if it hasn't been laid out yet, and then on every border-box change. This differs from Chrome on purpose: layout here is asynchronous, and YouTube's grid ignores the first callback, so it must see the real size as a change.
- **Unhandled rejections:** Boa's host hook (`Hooks` in `lib.rs`) records rejected promises with no handler. At the end of each microtask checkpoint they fire `unhandledrejection` and, unless that is cancelled, log `Uncaught (in promise) …`. Promises Oxide inspects itself are marked handled (`modules::mark_handled`).
- **Engine limits:** Boa's value stack is raised to `VALUE_STACK_LIMIT` (1 Mi values); its default (10,240) killed Google's check in the app.

**Paint and layout**
- **Inline SVG** (`oxide-core/src/svg.rs`): the broker serialises each outermost `<svg>` and rasterises it with resvg into `page.images` under `svg::key(node)`, when the page loads and whenever a snapshot changes its markup (one hash per element). The serialiser restores SVG's camelCase names from the HTML spec's tables and turns `currentColor` into the computed `color`. Layout paints `<svg>` by node, sized from its attributes, else its viewBox, else 300×150. Not done: CSS `fill`/`stroke`, `<use>` references outside the `<svg>`, rasterising at the device size.
- **Negative z-index:** positioned boxes with `z-index < 0` paint right after their stacking context's own background, border and clip, before its in-flow content (`Flattener::paint_positioned`/`move_since`; hit regions move with them).

**Tooling (`oxide --dump`)**
- With `--js` it behaves like a tab. It follows script navigations (up to 5; `--no-follow` turns this off), lays out every snapshot and sends the geometry, and prints uncaught errors.
- `--eval <js>` (repeatable) evaluates in the settled page and prints the value; snapshots published meanwhile replace the printed page.
- `--net` lists the page's requests.
- `--height`, and `--resize WxH` sends a new viewport after load, as the window does.
- `--settle <ms>` and `--timeout <s>` set how long it waits.

**Phase 8 limits** (`docs/history.md` has the full list and the order):
- YouTube search results: the channel name and view-count lines don't paint.
- Mini-guide entries don't paint.
- No Web Workers.
- No CSS transition or animation events.
- Boa's parse and compile time for big bundles.
- Small paint gaps on YouTube: the search box's rounded end and the mic button.
- resvg prints `Rect '' has an invalid 'width'` warnings for some of YouTube's SVGs.

## 6f. Phase 9: video playback

Built on branch `claude/phase9-464684` (cut from `phase8`). `docs/history.md` "Phase 9" has the gap analysis and how each gap was found.

### Architecture decision

**Where things run.**

| Step | Process | Why |
|---|---|---|
| `HTMLMediaElement`, `MediaSource`, `SourceBuffer` (JS objects, states, events) | renderer, page thread (`prelude.js` + natives) | It's page state. Calls become `HostRequest::Media` commands, answered asynchronously, which is what MSE's `updateend` model expects anyway |
| Demux (fMP4/MP4, later WebM) and the sample queues behind each `SourceBuffer` | renderer, the media engine (`oxide-media`, on its own threads) | Container parsing is untrusted input; it stays in the sandbox. A page thread busy with YouTube's scheduler must not stall playback |
| Decode (H.264, AAC, …) | renderer, one decode thread per player | Decoders are the most exposed code (Media Foundation is native C++). In the low-integrity, privilege-stripped renderer a decoder bug can't reach the user's files. Chrome also keeps software decode out of the browser process |
| Frame queue, clock, audio output, frame upload | browser process: a `MediaSink` per player, shared with the UI through the `Page` (like `ImageStore`) | The renderer has no GPU and no audio device (sandbox job). The UI picks the frame for the clock at paint time, so presentation follows vsync and isn't disturbed by IPC jitter |

**Data across the IPC.** Compressed bytes never cross: SourceBuffer appends stay in the renderer. Decoded output crosses as `FromPage::MediaVideo` (NV12 planes, ~1.5 bytes per pixel: ~14 MB/s at 480p30, ~93 MB/s at 1080p30) and `FromPage::MediaAudio` (f32 PCM, ~384 KB/s for 48 kHz stereo). The decode thread stays at most ~1 s of video and ~2 s of audio ahead of the clock, which the browser reports back (`HostMsg::MediaClock`, every ~100 ms while playing). The broker checks every message as untrusted: the node must be a `<video>`/`<audio>` of the page, plane sizes must match the claimed dimensions (at most 4096×4096), and the queue per player is capped. Each seek starts a new epoch, so frames of an old position are dropped wherever they still are. Shared memory would remove the copy at high resolutions; it is a later optimisation, not needed for correctness.

**A/V sync.** The audio device is the master clock: position = epoch start + samples the device has consumed (minus its reported latency) ÷ rate. Without an audio track the clock is the wall clock × `playbackRate`. The UI shows the newest frame whose timestamp is ≤ the clock and drops older ones; it keeps redrawing while a video plays. Underruns stop the clock (audio) or are reported by the engine (`waiting`), which pauses the sink until data arrives.

**Decoders: the OS, not bundled codecs.** On Windows, decoding uses **Media Foundation** MFTs through the `windows` crate (0.62, MIT/Apache-2.0, MSRV 1.82; Microsoft's own bindings, no native code shipped by Oxide). Trade-offs:
- For: H.264 and AAC ship with every non-N Windows edition; VP9, AV1, HEVC and Opus are available through Store extensions (all present on the dev machine); hardware decode can be added later through the same API; codec patents and licensing are the OS's; nothing large is added to the build.
- Against: Windows only (macOS would use VideoToolbox, Linux needs a decision, likely FFmpeg or GStreamer, which is the user's call); codec availability varies per machine, so capability answers (`canPlayType`, `isTypeSupported`) are probed at runtime with `MFTEnumEx` rather than hard-coded; behaviour can differ slightly between Windows builds.
- Not chosen: bundling FFmpeg (large native dependency, LGPL/GPL care, a C attack surface we'd have to ship and update); pure-Rust decoders (no production-ready H.264 or VP9 decoder exists; `rav1d` covers AV1 only).

**Demuxers: our own, pure Rust** (`oxide-media::mp4`, later `webm`), with checked reads and fuzz-style tests. MSE needs incremental parsing (an init segment, then `moof`/`mdat` pairs that may be split across appends), and progressive MP4 needs sample tables; existing crates handle one or the other. No new dependency.

**Audio output: WASAPI directly** (shared mode, event-driven, through the same `windows` crate) in the browser process, rather than `cpal` (Apache-2.0, MSRV 1.70), because `cpal` 0.16 pulls a second, older copy of the `windows` crate and Oxide only targets Windows for media today. Swapping in `cpal` for other platforms is contained in `oxide-core::media::audio`.

**Colour conversion.** NV12 → RGBA happens in the browser when the UI picks a frame (only shown frames are converted). `oxide-media` is built at `opt-level = 3` in dev. A GPU conversion shader is a later optimisation.

**Textures.** A video keeps one image id per element and bumps a version per frame; `oxide-gfx` re-uploads into the existing texture when the version changes, instead of creating a texture per frame.

**New crate:** `oxide-media` (container parsing, MIME/codec parsing, Media Foundation decoders behind `cfg(windows)`, NV12 conversion). `oxide-js` depends on it only for MIME parsing and the capability answer; `oxide-core` runs the engine in the renderer and the sink in the browser.

### What was built

- **`oxide-media` crate:**
  - `mime.rs`: MIME/codec string parser (`canPlayType` and `MediaSource.isTypeSupported`), validating extra capability parameters (`width`, `height`, `framerate`, `bitrate`, `channels`, `eotf`) against runtime-probed `Caps`.
  - `mp4.rs`: bounds-checked pure-Rust ISO BMFF parser for init segments (`moov`), incremental MSE fragments (`moof` + `mdat` split across appends), top-level scanning (`scan_top_level`) and progressive sample tables (`Movie.tables`).
  - `buffer.rs`: per-track `TrackBuffer` (timestamp offsets, append windows, overlap/dependent removal, GOP eviction budgets, buffered range intersections).
  - `decode.rs` / `decode/mf.rs`: Windows Media Foundation MFT probe (`MFTEnumEx`) and H.264 + AAC decoders running inside the sandboxed renderer; `yuv.rs` for NV12→RGBA (BT.601/BT.709).
  - `audio.rs`: Windows WASAPI shared-mode event-driven audio output in the browser process; its consumed-sample count (minus device latency) drives A/V sync at rate 1.0.
  - `engine.rs` & `progressive.rs`: `Engine` driving MSE `SourceBuffer`s and progressive MP4 URLs (`Command::AttachUrl`, handling `moov` at start or end of file and multi-chunk `moov` boxes, feeding the same `TrackBuffer`s and per-player decode thread).
- **Browser & renderer plumbing (`oxide-core`, `oxide-net`):**
  - `MediaHub` (`media.rs`): validated browser-side sink per player (checks `<video>`/`<audio>` node, dimensions ≤ 4096², epoch filtering, queue cap), re-uploading frames into a stable texture id, reporting `HostMsg::MediaClock`.
  - Progressive byte-range fetching: `FromPage::MediaFetch` / `HostMsg::MediaData`. The broker treats URLs and ranges as untrusted (`http`/`https`/`data` only, capped at 4 MiB per range and 16 concurrent fetches per page), sends `Range` headers through `NetClient` (`Destination::Media`, bypassing the HTTP cache and requesting `Accept-Encoding: identity` on range requests), and parses `Content-Range` for `206`/`200`/`416`.
- **Web APIs, layout & UI (`oxide-js`, `oxide-css`, `oxide-layout`, `oxide-ui`):**
  - `HTMLMediaElement`, `MediaSource`, `SourceBuffer`, `TimeRanges`, `MediaError` in `prelude.js`, including `<source>` selection and fallback, full playback events, and progressive URL attachment.
  - Streams API (`ReadableStream` with default readers, `tee`, `pipeTo`, async iteration; `WritableStream`, `TransformStream`) and `Response.body` (so YouTube takes the fetch streaming path like Chrome).
  - Boa value stack raised to 4 Mi values (YouTube's attestation VM overflowed 1 Mi).
  - Layout: overflow clips apply to positioned descendants (`display.rs`, YouTube hides ended video with `top: -h`); `pointer-events: none` (`style.rs`, `boxes.rs`, `display.rs`) lets clicks pass through player overlays.
  - Pointer coordinates: `PageEvent::Pointer` → `HostMsg::PointerPos` → `pointermove`/`mousemove` and `clientX`/`offsetX`/etc. on all mouse events.
  - Fullscreen: `:fullscreen` (`ElementState.fullscreen` + UA rule), `requestFullscreen`/`exitFullscreen`/`fullscreenElement` (+webkit aliases), gesture-gated (within 5 s of click/key on active top-level tab) zen-mode window fullscreen; leaving zen notifies the page via `HostMsg::FullscreenExited`.
  - Tooling: `oxide --dump --wait <ms>` lets the page run between `--eval`s.

### Findings & what still differs from Chrome

- **YouTube watch page:** plays picture and sound from the start; play/pause, mute and volume work through YouTube's own controls (verified headless with `--eval` clicking `.ytp-play-button` etc., and visually in the app).
- **Progressive MP4:** verified end to end in unit tests (real H.264/AAC, faststart and `moov` at end) and headless against MDN's `flower.mp4` (`<video src>` and `<source>` selection, play, seek, `ended`).
- **Site protection (not worked around):** SABR responses carry `STREAM_PROTECTION_STATUS` (UMP part 58) = 2 (attestation pending) from the start and 3 (required) after a seek outside the buffered range; then seeks get no media and after ~60 s the player stops itself (removes `src`, shows "Something went wrong"). Oxide never contacts the WAA endpoints (`jnn-pa.googleapis.com`); Chrome sends a 92-byte PO token in the request's streamer context, Oxide a 10-byte placeholder. Phase 10 found the PO-token path uses none of IndexedDB, Web Workers or `crypto.subtle` (§6g).
- **YouTube UI quirks:** YouTube's control bar is laid out but not painted in the app (same family as Phase 8 gap 22); the `f` shortcut is ignored; fullscreen requests target `<html>` as in Chrome.
- **Differences from Chrome:** no time-stretching (playback rates ≠ 1 run on the wall clock, muted); NV12→RGBA runs on the CPU; no shared memory for decoded frames across IPC; Windows-only decoding (Media Foundation) and audio (WASAPI); no WebM demuxer (VP9/Opus not offered); no frame fullscreen; network response bodies aren't streamed incrementally into `ReadableStream`; no HDR.

## 6g. Phase 10: speed, Web Workers, paint and CSS gaps

Built on branch `claude/phase10-7bb558` (cut from `claude/phase9-464684`), one commit per change; speed commits record bench and profile numbers. `docs/history.md` "Phase 10" has the gap table.

**Benchmarks (`crates/oxide-bench`).** Criterion benches on generated fixtures (no saved pages, offline, deterministic): `pipeline` (HTML parse, CSS parse, `compute_styles`, hover and subtree restyle, layout with `FixedMeasurer`; a 50-card page with 200 rules and a 1,000-card page with 3,000 rules) and `js` (Boa parse, compile, run and eval of a 2,000-function bundle in one IIFE; call, `apply`, method/property, for-of and closure loops). Both use the browser's allocator. CI runs `cargo bench -p oxide-bench -- --test` (each bench once). Compare with `cargo bench -p oxide-bench -- --save-baseline x` / `--baseline x`.

**Profiling (`oxide-core/src/sampler.rs`).** `samply` and WPR need ETW and an elevated prompt. With `OXIDE_SAMPLE=<file>` (and `OXIDE_SINGLE_PROCESS=1`, since the sandboxed renderer can't write files) a thread suspends the page thread every ~1.5 ms, walks its stack with the unwind tables, and every 5 s rewrites `<file>` with the hottest functions, self and inclusive, symbolised from the PDB (use a release build). Windows x86-64 only.

**What the profile says (YouTube results page, release).** The page thread is busy ~17 s. Natives are <1%; it is Boa interpreting JS: timers 54% (YouTube's scheduler wraps jobs in `Function.prototype.apply`), promise jobs 20%, scripts 17% (parse 12.6%, compile 5%). Within that: the Windows heap took ~25–30% (fixed below), the GC ~22% (25 full collections per load; the live heap grows from 0.4 M to 1.5 M objects, the last collections take ~500 ms each, ~4.8 s in total), closure creation ~7%, array-iterator result objects ~10%.

**Speed changes**
- **mimalloc** is the global allocator (browser, renderers, benches): the heap's share fell to ~10%, page-thread busy time 15.8 → 14.6 s, HTML/CSS parse, style and layout benches 25–45% faster.
- **Hang detection no longer misfires on big scripts.** The renderer's inbox thread answers the watchdog's pings itself when the page finished a task since the ping, is idle, or is parsing or compiling a script (`oxide_js::Progress`). Running code never counts, so `while (true) {}` is still reported and stopped. Before, a multi-second bundle compile (or the initial scripts, which run before the page loop) could raise the "not responding" bar or the 30 s kill.
- **Boa patches (the user chose to vendor and patch Boa).** `vendor/boa_engine` is an unmodified copy of 0.22.0 (commit `b55fa97`) plus marked patches, each with spec checks in `crates/oxide-js/src/engine_tests.rs` and Boa's own 1,098 unit tests passing (run from a scratch copy: the vendored crate can't be tested as a non-member): declaration instantiation checks names in O(1); `for-of`/spread/destructuring over arrays skip the iterator result objects (−40% on `for-of`); `apply` copies dense argument arrays (−5%); updating an own data property writes its slot directly (−9…−28% on megamorphic sets). Back-to-back A/B runs show untouched paths unchanged. Rejected: popping native-call arguments into an inline array (7% slower with mimalloc). `vendor/README.md` lists each patch.
- **GC threshold 3× (the user's choice):** `vendor/boa_gc` now lets the heap grow to 3× the live data between collections (`used_space_percentage` 33, was 50). Measured on YouTube: GC 4.8 → 3.2 s per load, peak GC heap ~365 → ~500 MB. The GC costs two full-heap passes per collection (root counting and marking), so collecting less often is what helps.

**Web Workers (gap 15)**
- `new Worker(url)` runs a second Boa engine on its own thread of the renderer (`oxide-js/src/worker.rs`) with a worker global (`worker.js`): `self`, `location`, `navigator` (mirrors the page's), `EventTarget`, `MessageEvent`/`ErrorEvent`, timers, console, `TextEncoder`/`TextDecoder`, `Blob`/`File`, `URL`, `performance`, `crypto.getRandomValues`, `structuredClone`, `MessageChannel`, `postMessage`, `importScripts`, `close()`.
- Scripts: same-origin URLs (fetched by the broker like `<script src>`, through the blocking, id-matched `FromPage::LoadScriptSync`, so page and worker threads may ask at once) and `blob:` URLs the page made (the page hands over the source). `importScripts` takes http(s) and data: URLs, cross-origin too. Module workers: since Phase 24 (§6u).
- Messages: `messaging.js`, shared by page and workers, is a structured clone to a tagged JSON tree (cycles, shared references, Map/Set/Date/RegExp, ArrayBuffer and typed arrays sharing buffers, BigInt, Error, Blob/File, -0/NaN/undefined; DataCloneError for functions, symbols, nodes). The page's `structuredClone` used to be a JSON round trip.
- MessagePorts cross engines: a port id is owned by the engine that allocated it and moves with the message that transfers it; the `Hub` routes by owner. reCAPTCHA's handshake (its worker transfers a port to the page with `postMessage("recaptcha-setup", [port])`) works.
- Errors fire `error` at the worker global; unhandled ones are logged and fire an ErrorEvent at the `Worker` (a script that fails to load fires a plain Event). `terminate()` stops a worker before its next task; workers die with their page.
- `crypto.getRandomValues`/`randomUUID` (page and workers) now use the OS CSPRNG (`getrandom`); they used `Math.random()` and gave a `Uint32Array` only 8 random bits per element.

**Paint and layout**
- Percentage `min-width`/`max-width` count as unset when sizing intrinsically (they resolved against 0, so every `max-width: 100%` flex item was 0 px wide). This was gap 22: YouTube's byline, view counts and channel names now paint.
- A flex item's automatic minimum size uses its contents' min-content width, not its own `width`; percent-sized replaced elements (`<svg style="width: 100%">`) are compressible (min-content 0). YouTube's 24 px icon boxes in 12 px badges now fit.
- CSS `fill` is an inherited property and colours an inline SVG's root unless it has its own `fill` attribute; YouTube's `fill: currentcolor` icons no longer paint black.

**CSS transition and animation events (gap 19).** `oxide-css` parses the `transition-*` and `animation-*` longhands and shorthands into `ComputedStyle::motion` and keeps `@keyframes` names. The broker diffs each restyle (`oxide-core/src/motion.rs`) and schedules `transitionrun`/`transitionstart`/`transitionend` per changed property (37 animatable longhands, `all`, common shorthands) and `animationstart`/`animationend` for new animation names whose keyframes exist; due events go to the page as `HostMsg::Motion` and fire as trusted, bubbling `TransitionEvent`/`AnimationEvent`s. Values still jump to the end state. *(Phase 17 animates them; `oxide-core/src/motion.rs` gave way to `oxide-css/src/animate.rs`, §6n.)*

**Tooling.** `oxide --dump` prints an element's opacity and visibility when they aren't the defaults.

**Re-checked sites**
- **Google search:** still answers 429 with its `/sorry` reCAPTCHA page (Oxide doesn't disguise itself). The reCAPTCHA anchor frame now creates its worker at load (`webworker.js` → `importScripts` of the gstatic bundle) with no errors. Solving the challenge is the user's job in the app; it wasn't attempted.
- **YouTube attestation:** playback still stops after ~45–60 s. The bundles show the PO-token path doesn't use Workers, IndexedDB or `crypto.subtle`: it runs Google's BotGuard VM on the main thread (Oxide loads it: `/js/th/….js`, then posts `/youtubei/v1/att/log`) and would then call the WAA `Create`/`GenerateIT` endpoints over XHR, which Oxide never reaches. The likely cause is the BotGuard VM failing or never calling back in Boa; its error strings (`va`, `MDA:Timeout`, `BSO:Unknown`) didn't show up in `yt.logging.errors.log` within 70 s. Nothing here tries to get around it.

**Phase 10 limits** (`docs/history.md` has the full list):
- YouTube is still slow: ~17 s of page-thread work per load, nearly all in Boa's interpreter and GC.
- YouTube results show a duplicate byline above the channel row. YouTube's `isBylineHidden(data, radioMeta)` binding reads `noByline` without depending on it, so it sees a different property order in Oxide than in Chrome.
- The watch page's control bar still doesn't show. With YouTube's own CSS and the same classes it lays out correctly in a reduction, but in the live page it gets no box; this needs a hover check in the app.
- Mini-guide labels (gap 17) are hidden by YouTube itself (`no-labels`, `rail`, `hidden` on `.title`), in Chromium too: not a bug.
- The search box (gap 18) still lacks its rounded end and mic button, and duration badges paint twice ("2:292:29").
- `--dump` doesn't feed image sizes to layout (images there lay out 0 px tall); the app does.

## 6h. Phase 11: V8 replaces Boa

Built on branch `claude/phase11-5ab637`. The user approved the move after the [engine trial](docs/js-engine-trial.md): 88% or more of the page thread's time on YouTube's results was Boa itself. Boa, its patched copies under `vendor/` and the trial's code are gone (the trial's code is in Git at `80b4c64`).

**Result.** YouTube's results page (`/results?search_query=rust`), live, sandboxed renderer, release builds of `main` (`f3e8df3`) and of this branch taking turns on an idle machine; median of 7 [range]:

| | Boa | V8 |
|---|---|---|
| Document fetched | 1.18 s [1.10–1.29] | 1.20 s [1.15–1.57] |
| First result shown | 5.29 s [5.15–5.52] | **2.03 s** [1.97–2.40] |
| All 20 results shown | 11.14 s [10.60–11.94] | **2.86 s** [2.71–3.20] |
| 95% of the page's work done | 15.30 s [14.59–16.50] | **3.29 s** [3.13–3.59] |
| Page thread CPU | 14.34 s [13.50–15.70] | **1.59 s** [1.52–2.06] |
| Whole renderer CPU | 14.42 s [13.55–15.75] | 2.31 s [2.31–2.70] |
| Renderer's peak working set | 1,156 MB [1,110–1,252] | **311 MB** [302–394] |
| `oxide.exe` | 26.1 MB | 64.7 MB |
| Clean release build of `oxide`, one run each | 200 s | 127 s, with the 41 MB download |

No load had a console error, a crash or a "not responding" bar. Repeat it with `crates/oxide-bench/examples/page_load.rs`; YouTube sometimes sends only 18 or 19 results (Oxide shows all it gets), and the tool then waits for the 20th until its 75 s limit, so leave that load out.

### How it's built

- **`oxide-js/src/engine.rs` is Oxide's own interface to its engine**, and everything outside it is engine-neutral. Natives are `fn(&mut Call) -> Result<Value>`: arguments are read through `Call`, answers are plain data. They can't hold engine handles, so scopes and garbage collection stay inside the engine module.
- **`engine/v8.rs`** implements it on the [`v8`](https://crates.io/crates/v8) crate; `engine/v8/` has `platform.rs` (V8's own tasks), `limits.rs`, `modules.rs` and `display.rs` (console values).
- **An isolate is entered only while it's used**, so a thread can hold several `Runtime`s. The trial's stand-in couldn't, which is why `unsupported_sources_fail_with_an_error` failed there.
- **Tasks:** microtasks run only when Oxide asks. V8's foreground tasks (finished WebAssembly compiles, finalizers) queue per engine; `Runtime::wake_with` wakes the page loop (`Inbox::Engine`) and `next_deadline`/`run_timers` cover them.
- **`document.all`** needs V8's `MarkAsUndetectable`, which the crate doesn't wrap: `v8.rs` calls the C++ function by its symbol. An update that changes it fails to link.
- **`Intl`'s locale** is `en-US`, like `navigator.language`. The time zone is the system's, also inside the sandbox.
- **`WebAssembly.compileStreaming`/`instantiateStreaming`** are in the prelude (bodies arrive whole). `SharedArrayBuffer` is hidden, as in Chrome without cross-origin isolation.

### Limits: what a page can't do

| | Limit | What happens |
|---|---|---|
| One task's script time | `SCRIPT_BUDGET`, 20 s, not counting compiling and network waits | The task ends with an error `catch` can't see; the next one runs |
| Heap | 2 GiB per engine (`limits::HEAP_LIMIT`), below the sandbox job's 4 GB | The page ends: "the page ran out of memory". Other tabs and the browser go on. If script allocates another 2 GiB before it stops, V8 ends the renderer process |
| Stack | From the thread's real bounds, 8 MB at most | `RangeError` |
| A worker in an endless loop | — | `terminate()` or closing the page stops it at once |

- A thread per engine keeps the time (`oxide-js-budget`); it sleeps while no script runs. Hang detection (§6b) is unchanged and independent.
- **V8 bug worked around:** the loop-unrolling pass of V8 15.8's optimiser also removes interruption checks from loops it finds short, and it misjudged endless loops around a short one: `for (;;) new Array(1000)` couldn't be stopped by anything. `platform.rs` turns that pass off (`--no-turboshaft-loop-unrolling`). Measured cost: loops of a few fixed iterations take 1.5× as long; other loops, strings and objects the same.

### The two tests that failed in the trial

- `unsupported_sources_fail_with_an_error`: passes unchanged (several engines per thread, above).
- `a_page_compiling_a_big_script_is_left_alone`: same assertions, with 600,000 functions instead of 250,000: V8 compiled the old script within the threshold the test has to outlast.

### Profiler

`OXIDE_SAMPLE` crashed or hung in 3 of the trial's 6 runs. It used Windows' unwinder, which takes a lock the suspended thread may hold (V8 registers and frees code all the time) and reads wherever a wrong frame points. `sampler.rs` now unwinds by itself: a module list read while nothing is suspended, the modules' unwind tables, and only addresses inside the thread's stack. Frames of V8's generated code are followed by frame pointer and shown together as `[compiled JavaScript]`. 9 of 9 runs on YouTube were clean, three at a time.

### Build

- `v8 = "=158.1.0"` is pinned; its build script downloads the prebuilt library (41 MB) and checks the SHA-256 in `.cargo/config.toml`, which was compared with the one GitHub publishes. The Rust bindings come inside the crate. CI fetches the library once per version (`.github/actions/v8-library`).
- **Static C runtime** for the whole program, as in V8's library: this removed the trial's `LNK4098` warning.
- MSRV stays 1.91, checked. README "Updating V8" has the update steps; `licenses/V8.txt` the notices to ship.

### Checked by hand

**Pages.** 16 pages went through the sandboxed renderer with `--dump --js` on both builds: Google home and search, YouTube home, results and a watch page, Wikipedia, MDN, GitHub, BBC, Hacker News, DuckDuckGo, Stack Overflow, Reddit, the Guardian, react.dev and g1.globo.com. V8 broke none. The script errors left are the same on both and come from DOM features Oxide lacks (§8.1); DuckDuckGo gets further on V8 because it needs `Intl`. react.dev and the BBC show their own "client-side exception" message on both.

**On screen**, in the release app: Google home, YouTube home, results and a watch page, MDN and Wikipedia paint. What looks wrong was the same on Boa where compared (the watch page's grey boxes by Subscribe and missing title, MDN's black "In this article" list). Google search answers with its reCAPTCHA page; solving it is the user's to do and wasn't tried.

**Video:**
- YouTube's watch page plays with picture, captions and sound; one run was followed to 100 s.
- **The stop after 45–60 s is gone on both builds**: the Boa build had sound to 160 s in the same session. Something changed on YouTube's side, not in the engine.
- **Autoplay failed once** in 66 app starts on V8: the player stayed at its play button for the whole 160 s of that run. The likely cause is a bug in `prelude.js` found while looking for it: YouTube's `playing` handler loads another source, and Oxide then rejected the first `play()` promise with `AbortError`, which reads as "autoplay is blocked", and went on firing events for the old source. That is fixed (`a_playing_handler_can_load_something_else`), and 25 of 25 starts played afterwards. At one failure in 66 that doesn't prove the cause, and Boa's rate wasn't measured.
- **A plain MP4 plays with picture and sound but freezes after about 10 s**, on both builds: `readyState` falls to 2 and nothing more is buffered (W3C's 52 s Sintel trailer). Progressive WebM reports "unsupported media format".

**In the sandbox:** the JIT works, the time zone is right, and asynchronous WebAssembly runs. A page that allocates without end lost only its own renderer.

### Limits and open points

- **Security updates:** V8 needs a new version about every month. Nothing automates it.
- **JIT in the sandbox:** the renderer allows generated code. (Phase 15, §6l: AppContainer, no network, no user files.) If Windows' dynamic-code policy is added to the sandbox later, V8 needs `--jitless` (`OXIDE_V8_FLAGS` can try it) and WebAssembly goes away.
- **The crate's V8 is built without V8's own memory cage** ("V8 sandbox"). Oxide's process sandbox is what contains a V8 exploit; it doesn't cut off the network or reads of the user's files yet (Phase 5's open item), which matters more with a JIT.
- **Startup snapshot:** a new page still compiles and runs the prelude (about 7–10 ms).
- Linux and macOS stay untested.

---

## 6i. Phase 12: real-site compatibility

Survey, fix by the number of sites affected, survey again. The before/after table is in [`docs/history.md`](docs/history.md) (Phase 12). Every fix has a reduction test, in `crates/oxide-js/src/compat_tests.rs` for Web APIs and beside the code otherwise.

### What broke sites, and what changed

- **`defaultChecked` had no setter** (react.dev, npm, nextjs.org, Twitch, DuckDuckGo: React sets it). `checked` and `selected` are now state apart from the attribute: `oxide-html/src/checked.rs`.
- **Stylesheets added by scripts were ignored, and there was no CSSOM** (Twitch, BBC, MDN, Mercado Livre).
  - The document says which sheets it has (`oxide-html/src/sheets.rs`: scripts' rules, constructed and adopted sheets). `SheetStore` (`oxide-css/src/sheets.rs`) turns that into the cascade's list.
  - The broker re-assembles the list for every DOM snapshot, fetches what is missing and restyles. The renderer has a `SheetStore` too and asks the broker for a sheet's text only when a script needs rules or a computed style.
  - A sheet from another origin must say it is `text/css`: the renderer gets to read it.
  - `cssom.js` has the classes; `Resolver` (`oxide-css/src/style/resolve.rs`) computes one element's style for `getComputedStyle`.
- **`script.innerHTML = code` parsed the code as HTML** (BBC): `innerHTML` now follows the element it's set on.
- **Page scripts and our wrappers both used `__id`** (Reddit, Mercado Livre). Ours is `__oxideId`.
- **Percentage heights came to nothing** in boxes sized by `top` and `bottom` and in stretched flex and grid items. Column flexboxes didn't shrink, or grow into `min-height`. Once YouTube could move its player to its real place, the picture was 0 px high because of this. See "Layout" below.
- **`resize` fired before the new layout existed**, so YouTube kept its video at the old window's size. It now fires with the first layout at the new size, or after 200 ms.
- **Smaller ones:** `NodeList`, `HTMLCollection`, `DOMTokenList`, `DOMStringMap`, `form.elements.namedItem`, constraint validation, `reportError` and window `error` events, URL setters and live `searchParams`, `signal` in `addEventListener`, `matchMedia` change events, `crypto.subtle.digest`, `blob:` scripts and fetches, legacy text encodings, `<base>` for URLs made by scripts, `data:` stylesheets and fonts, empty `navigator.plugins`. `navigator.serviceWorker` and `mediaDevices` were present but undefined; now they are absent, which is how pages test for them.

### Media

- **The MP4 freeze:** appending a file in pieces split B-frames from the frames they precede in decode order, and the later piece evicted samples of the earlier one. Fixed in `oxide-media/src/buffer.rs`.
- **A video, sound or picture opened by itself** gets a page with a player (`file_document` in `page.rs`). For video and sound the document request stops at the headers.

### Layout

`Ctx::block_at_height` lays a box out at a height its container chose. When that height is known up front there is one pass. Otherwise an item is laid out again only if `uses_height` says its contents depend on it. Nested containers could multiply such passes, so a document has a budget (`redo_limit`, four times its boxes); past it, items get their height without a second pass.

### Checked by hand, in the release app

- `https://media.w3.org/2010/05/sintel/trailer.mp4` (52 s) played to its end: sound measured every second until second 53, its closing logo on screen at 48 s. It used to stop at about 10 s.
- YouTube's watch page: picture, and sound to the end of a 45 s run. Layouts ran in only 6 separate seconds of it, so the relayouts ten times a second seen in Phase 11 didn't show up.
- No other site was clicked through by hand.

### Lessons

- **The survey counts text and errors, not pictures.** Midway, YouTube's video had sound and no picture while the survey looked perfect. Look at the app after layout or style changes.
- **Don't wrap `page_load` in a short `timeout`:** killing it kills the renderer first, which prints as "crashed" with exit code 0x8f.
- **`Object.defineProperty` per object is slow** in anything pages create by the thousand (`DOMRect`, computed styles): it cost 0.4 s on YouTube. Use classes and plain fields.

---

## 6j. Phase 13: YouTube's watch page, and memory

The results are in [`docs/history.md`](docs/history.md) (Phase 13). Every fix has a reduction test beside the code or in `compat_tests.rs`.

### Why the watch page looked wrong

- **Which layout it ended in was a race.** YouTube narrows its sidebar and then measures the room left for the player. Geometry came from the browser's last layout, so the answer depended on whether one had come in between. Now such a measurement is laid out first (below). A second reason isn't a bug: YouTube serves visitors different page designs.
- **Custom elements** (title, badge): a copied element upgraded too late, and reactions didn't queue per element.
- **Layout:** transparent boxes lost their geometry; an SVG with a `viewBox` and one size lost its ratio; positioned boxes without offsets went to the wrong place; an SVG with nothing to draw painted a grey placeholder.
- **Flexbox:** items that overflow a centred box stick out on both sides; white space makes no item. **Buttons** are as wide as their contents and centre them. `margin: auto` centres boxes narrowed by `max-width`.
- **`text-overflow: ellipsis` and `-webkit-line-clamp`** were missing.
- **`onfullscreenchange`** didn't exist, and YouTube picks its event by looking for it.

### Layouts that scripts force (`oxide-js/src/measure.rs`)

- When a script measures a box that it restyled since the last layout, or that is inside such a box, or any box after a resize, the renderer runs the same cascade and layout itself before answering. The browser's own layout replaces that one soon after.
- `Document::revision` travels with every snapshot and comes back with its layout. That tells a late layout of an older document from a current one.
- **Budget:** 400 ms at once, then 5 % of the page's life; at least 250 ms after user input and 800 ms after a resize. Past it, the last layout answers. YouTube's results page forces 3 to 5.
- **Observers read finished layouts only** (`finishedRect`). When they went through the same call as scripts they caused two thirds of the forced layouts.
- Not covered: boxes that weren't in the last layout, and those moved by a change beside them. Text is measured with average letter widths.

### Memory

Peak in the renderer on YouTube's results page went from 423 to 345 MB. About 200 MB of it is V8's.

- **Parsed CSS** (4 MB of source): 114 to 14 MB. Declarations are parsed when first used, and selectors no longer keep room inline for parts few have.
- **The cascade** kept three 32-slot rule lists for every node ever made. Now only for nodes in the tree, each as long as it is.
- **Custom properties:** an element that set one copied all of its parent's. `CustomProperties` now holds its own and links to the inherited ones.
- `cargo run --release -p oxide-bench --example css_memory -- <file.css>` prints what a stylesheet costs.

### Grid

A `1fr` track was never smaller than its content. Items that scroll or have a `min-width` / `min-height` allow it to be (CSS Grid §6.6), and `auto` tracks stretch (§12.8). App shells depend on this: nothing in LinkedIn's could be scrolled.

### Tools

- **`OXIDE_CAPTURE=<file.png>`** keeps the window off-screen and out of fullscreen. Whenever `<file.png>.want` exists it writes the next frame to the file and removes the marker. The window takes posted mouse and key messages, so controls can be tried without disturbing the desktop. Sound goes out at volume 0, and system file/folder opens and Windows Hello prompts are logged and skipped.
- **Input orders in `<file.png>.want`** (`capture.rs`): `move`, `click`, `down`, `up`, `drag` (page logical px by default, or `window` px when prefixed with `window`, drags stepping one frame at a time), `type <text>`, `key <shortcut>` (reusing `settings::keys::Chord`), and `wait <ms>` (at most 30000, non-blocking) all feed through `on_cursor`, `on_mouse` and `press`.
- **`--dump`** keeps laying the page out between `--eval` steps, takes `--resize` there too, and `--profile <dir>` uses a copy of a browser profile (the same cookies, so the same YouTube design).

### Checked in the release app

- Watch page: title, badge, Subscribe, buttons, comments and related videos; every control in the table; the bar's size after leaving fullscreen.
- The MP4 trailer played to its end with sound (52 s). YouTube played with picture and sound until its server stopped it at about 48 s.

### Lessons

- **Post input to the window of class `Window Class`.** winit has a hidden helper window; messages sent there vanish, which looked like broken controls.
- **A fix for looks can cost memory.** Forced layouts took back all that smaller CSS had saved, until they were measured by switching them off.
- **Check unusual survey numbers against the cause.** Reddit's text halved because it asks for six-line previews.

---

## 6k. Phase 14: using websites

### Same-origin frames: the design

**The rule.** Scripts reach a frame's document exactly when both documents have the same origin. Any other pair can only exchange `postMessage`. Origins are kept apart by *processes*, not by checks in JavaScript: a document only ever enters a renderer whose documents all have its origin, so there is nothing of another origin there to reach.

**Whose a document is** (`oxide-core/src/origin.rs`). The browser gives every page a `Principal` from what it loaded, never from what a renderer says:
- `http(s)` documents: the origin of the final URL. `data:` documents: a new opaque origin.
- `about:blank` and `about:srcdoc`: the origin (and base URL) of the document that asked for them.
- Under `<iframe sandbox>` without `allow-same-origin`: a new opaque origin, whatever the URL. Without `allow-scripts`: no scripts, inline handlers or `document.write`. Nested frames inherit both.
- The attribute counts from the frame's next navigation on. A renderer that runs the parent too sends the attribute's current value with the navigation, since the browser's copy of the parent may be older; it can only take more away.
- Only a `srcdoc` document may load `about:srcdoc` again (a reload). A page the frame went to later doesn't get that content.

Cookies, storage partitions, CORS, `postMessage` origins and process sharing all use `page.principal`. **Never use `page.url.origin()` for a security decision:** a sandboxed page's URL looks like its site's.

**Where a document runs.** The loader decides when the document has arrived (`Loader::drain`): with its parent's principal it is *attached* to the parent's renderer (`ToPage::Open`), otherwise it gets a process of its own. `script::spawn` refuses to attach a different principal, whatever the caller asks. A frame that navigates keeps its document until the next one arrives, then may move either way.

**Messages.** Every message to or from a renderer carries a document number. `Documents` (`script.rs`) maps numbers to brokers per renderer process, so a compromised renderer can only speak for documents of its own origin; other numbers are dropped. Each document has its own broker (cookies, fetches, storage, restyling); only the page's own broker runs the hang watchdog.

**Inside the renderer** (`oxide-js`, `engine/v8/realms.rs`). One isolate, one V8 context (*realm*) per document, each with its own `natives::State`. A native call switches to the state of the realm it was made from, so `parent.document.title = 'x'` changes the parent's document. The contexts share a security token; that is safe because of the rule above.
- `contentWindow` keeps its identity over navigations: the next document's context reuses the global proxy.
- An iframe has its `about:blank` document as soon as a script asks. If the browser then opens `about:blank` or nothing else there, that document is adopted with what scripts put in it.
- Moving a node to another document (`appendChild`, `adoptNode`) moves the subtree between the arenas; its wrappers, listeners and expandos follow.
- When a frame shows another origin, its old window object turns into a remote one: `document` and `location` throw `SecurityError`, `postMessage` goes through the browser.

`document.open/write/writeln/close` work (`oxide-js/src/write.rs`), as frames are often filled that way.

**Tests.** `oxide-js/src/frame_tests.rs` (inside one renderer), `oxide-core/tests/script_host.rs` (`same_origin_frames_…`, `other_origins_and_sandboxed_frames_stay_closed`, `a_frame_may_change_origin_and_come_back`), `oxide/tests/renderer_process.rs` (`only_frames_of_the_same_origin_share_the_process`), and the unit tests of `origin.rs` and `script.rs`.

**Limits.** In A → B → A, the inner A can't reach the outer one (it runs apart). No `document.domain`, named windows (`frames.name`, `target=name`) or `window.open`. Setting a remote window's `location` isn't possible. At most 64 frame documents in a renderer. Properties set on the initial blank window are lost when a same-origin document replaces it. A moved node takes the prototypes of its new document, where Chrome keeps the old.

### Web platform tests (`crates/oxide-wpt`)

- `cargo run --release -p oxide-wpt [-- --update | -v | --jobs N | --dir CHECKOUT | FILTER…]`. `subset.txt` pins the commit and names the folders; git fetches them into `target/wpt`. Nothing of theirs is in this repository.
- Each page runs headless in a tab with a sandboxed renderer, as in the app. Only `testharness.js` pages run: comparing pictures would need a GPU, and pages needing simulated input are left out.
- `expectations.txt` lists, for each page, how it ends, its number of subtests and **the ones that fail** (`-`: none). A plain run (1.5–2.5 min) skips pages that passed nothing or time out, repeats a page that got worse, and fails if it still is. `--update` runs everything twice and takes about 7 min.
- `dom/events/EventTarget-dispatchEvent.html` sometimes times out; it is recorded as it normally ends. Look at the diff after `--update` for such pages.
- CI runs it on Windows with `--jobs 4`, with `target/wpt` cached.
- A gain can be a loss: six pages lost passes this phase that had been accidents.

### What stopped people from using sites, and what changed

- **Hit testing and painting disagreed.** Both now use one paint order. A box covers the text under it, frames are part of the stacking order, and `<dialog>` and its backdrop are above everything.
- **The parser** follows the standard's insertion modes. `<template>` contents are inert: `descendants` skips them, `descendants_and_contents` doesn't. Declarative shadow roots work when a document is parsed.
- **Session history.** Entries of one document (`pushState`, `#fragment`) belong to it; Back and Forward go there first (`popstate`, `hashchange`, scroll positions). At most 100. `load` waits for the first layout, so scripts measure real sizes, and for the frames in the page (§6l).
- **Node lists** are real `NodeList`s and `HTMLCollection`s, not arrays; the live ones are live. The prelude must not call array methods on them that only arrays have (use `[...list]`).
- **Missing APIs that took a whole feature down:** `TextDecoderStream`, `XMLSerializer` and `PerformanceNavigationTiming` (Reddit's endless list), `form.action`, `assignedNodes({flatten})`.
- **Media handler properties:** `onended`, `ontimeupdate` and the others didn't exist on elements, so handlers set that way never ran.
- **Layout:** `min-content`, `max-content` and `fit-content`; `table-layout: fixed`; grid columns as wide as their content, and all grid shorthands; auto margins between offsets; `translate` and `scale`; logical properties (`margin-inline-start`…), which are renamed to the physical ones in `unprefix`, so text is assumed to run left to right.
- **`overflow`:** beside an axis that scrolls, `visible` computes to `auto`. Without that, YouTube's results were sometimes 72 px too wide.
- **Looking up an undefined global** used to search the document for an element of that name each time. `State::names_seen` rules out names no element ever had.

### Forced layouts, again (`measure.rs`)

Changing the rules of a stylesheet now counts as a change. Rules that scripts add are collected and handed over later (`cssom.flush`), so the prelude flushes them before every native that measures. **A new measuring native must be added to that list** (after `__oxide_cssom` in `prelude.js`). Twitch adds a tag's rules and measures it at once; it got the width of an unstyled block and then decided that no tag fits.

The cost: +14% page thread CPU on YouTube, no visible delay. Forced layouts keep their time limits; once those are used up, a page gets the last layout's answer.

### Checked in the release app

`docs/history.md` has the table of sites and the numbers. The window was off-screen (`OXIDE_CAPTURE`) and got its input as posted messages. For video, a throwaway build with the output volume set to 0 was used, because the app's "Mute tab" doesn't mute (14-B).

Typing fast into IMDb's search box dropped letters in the app, in the old build too, but not with `--dump --type`. The likely cause is the way the test posted keys while the window was busy; that isn't proven.

### Lessons

- **Compare counts from the survey with the page itself.** Twitch's text fell by two thirds because its cards got their real height and the rest loads on scrolling; its category tags were really gone. The same number showed both.
- **Bisect with kept builds.** A copy of the app per commit showed in minutes which one lost Twitch's tags.

---

## 6l. Phase 15: stronger security

### Threat model

A page is hostile, and may take over its own process: V8 compiles code at run time, and a bug there is a matter of time. What must hold even then:

1. The process reads none of the user's files and reaches no network by itself. It gets what the browser hands it.
2. What it says to the browser is worth nothing until checked. It is told only what a page of its origin may know, and the browser alone decides which origin that is (`origin.rs`).
3. Neither it nor a page's plain content takes the browser down. The tab is what can be lost.

**Not covered:** bugs in Windows' kernel or in the parts of the browser process that take a page's bytes (HTML, CSS, fonts and layout run there, in safe Rust except for a few dependencies); what a process can learn by timing; a tab that uses CPU within its limits; two frames of one origin, which share a process on purpose (§6k); macOS and Linux, where there is no confinement at all (1.6).

### The sandbox (`sandbox.rs`)

`start` creates the renderer inside its confinement, so there is no moment without it:

- **An AppContainer of its own**, with no capability. Windows refuses it connections (loopback too), the user's files and registry, and other processes. Each renderer has a random identity, so they are strangers to each other.
- **The job object**, from the first instruction on: dies with the browser, 4 GB, no clipboard, desktop or global atoms.
- **Three inherited handles** (its pipes and error output), a few environment variables (`SYSTEMROOT`, …, `OXIDE_*`), no child processes, and Windows' mitigations that JIT code allows.
- **Then it checks** (`lower_current_process`): privileges removed, AppContainer and low integrity confirmed, a write refused. If anything is missing it exits with code 3 before it reads a page. If the browser can't create all this, the tab doesn't load. **There is no weaker fallback**; before, a renderer that couldn't be confined ran anyway with a line in the log.

*The container is a token, not an installed profile.* `CreateProcess` accepts an AppContainer only if `CreateAppContainerProfile` installed it: a folder and registry keys, about 10 ms for each page, and leftovers when the browser is ended. `NtCreateLowBoxToken` makes the same token and leaves nothing; it is undocumented, and Chromium uses it. Both ways gave the same answers in the test. No administrator is needed.

*One privilege stays:* `SeChangeNotifyPrivilege` (passing through folders). Dropping all of them, as before, works for an ordinary process; in an AppContainer it makes Windows' own files unreachable, and the first signs are Winsock error 10107 and a silent exit.

`crates/oxide-core/tests/sandbox.rs` starts itself the way renderers are started and tries: a file and the folder of the user's, writing, TCP and UDP on loopback, a program, the environment, the browser's memory. All of it works outside and is refused inside; video and audio decoders and optimised JavaScript are the same in both. An address on the internet was tried by hand (refused with error 10013).

**Limits:** files every program may read (`C:\Windows`, `Program Files`) can be read. Fonts installed for one user only aren't found by canvas text (pages' text is drawn by the browser, and has them). `win32k` calls aren't blocked, because Media Foundation needs them. A debug build's renderer has no console: its log shows only if the browser's error output is a file or pipe.

### Messages from a page's process (`guard.rs`, `script.rs`)

**Room.** Messages wait in a budget (64 MiB from each renderer, 64 MiB of events towards the window, 256 of a renderer's requests at a time): when it is used up the browser reads no further, and the renderer waits on its pipe. Towards the renderer a thread of its own writes (`Outbox`); one that doesn't read 256 MiB is stopped, where the window used to wait for it. A frame has at most 128 MiB, and a document 4 million nodes, counted while decoding.

| Message | What is checked |
|---|---|
| all | size, decoding, a document id that this process has; a bad one ends the process |
| `Ready` | hang detection starts with it; a process that doesn't send it within 60 s is stopped |
| `Update` | the tree is a tree and at most 512 deep; focus, hover, fullscreen, modals and form values name nodes there are; the caret is within the text; the URL has the page's origin, or the old one stays |
| `Navigate` | parsed; `http(s)`, `data`, `about` only; 256 KiB; the loader decides the new origin |
| `Navigate`, `OpenTab`, `Fetch` with files | a file by its id only, and only one that was given to a document of this process (they are of one origin); a form with any other isn't sent. The browser reads the files itself (§6r) |
| `OpenTab` | `http(s)` or `about:blank`; names up to 256 bytes. Which window a name means, and whether this page may show something there, is found in the browser's own tree of frames and list of opened tabs (`FrameTree::named`, `may_lead`); a new tab, or a frame of another site leading its tab, takes a click as below, and no sandbox without `allow-popups` / `allow-top-navigation` |
| `TellWindow` | a tab this very document opened, or (going somewhere) one of its own origin; only tabs that pages opened close themselves; `focus` takes a click |
| `ReadFileSync` | an id given to a document of this process, at most 16 MiB, 4 at a time; `None` if the file isn't what it was when it was chosen |
| `OpenTab`, `Fullscreen` | `http(s)`; an element there is; **a click or key within 5 s in that page or a frame of it** (it was: in any tab), which is used up by it; Escape doesn't count |
| `Download` | `http(s)`, 256 KiB, a name of at most 1,024 bytes that is made safe later (§6m); not from a sandboxed frame without `allow-downloads`; another origin's address is an ordinary `Navigate`. **A click or key within 5 s that counts for that page (§6m), used up by it**, or the user is asked |
| `SaveData` | the same click and sandbox; name 1,024 and type 256 bytes; counts against the renderer's room |
| `Menu` | only within 2 s of a right click in that page; a link and an image, `http(s)` |
| `History` | the page's own origin; the parsed URL is passed on, not the text; 200 changes in 10 s |
| `Ask` (all below that say so), `ClientLeft` | the number of the thread that asks (0: the page, others: its workers) and of the request only name things of that document; whoever asks has the document's origin, cookies, blocker and settings, whatever it says. A worker that ended takes its requests, sockets and connections with it |
| `Ask::Fetch` | the origin the browser knows, CORS and preflight **at every redirect**, `null` as origin after a second one, `Authorization` dropped; forbidden headers and methods |
| `LoadScript`, `LoadScriptSync` | another origin's body only if it can be a script: not JSON, HTML, XML, CSV or media, nor against `nosniff` |
| `LoadModule` | CORS |
| `LoadSheet`, `GetSheetSync` | another origin's body only as `text/css`, or untyped if it looks like CSS; own origin means the document's, not the tab's; 1,000 for a page, 64 MiB of text |
| `LoadImage` | only its size is told; 2,000 for a page, 2 GiB of pixels; past that the answer is "no picture" |
| `Picture`, `Frame`, `FrameEnd` | an answer to a job this process has, for its own page; sides up to 4,096, as many bytes as the size needs, finite sizes; a frame only if it was asked for, of the size of the first (§6s) |
| `ReadPictureSync` | a picture of this very page by its key, or what one of its videos shows; the browser adds whether the page may read it |
| `MediaFetch` | another origin's only if it isn't text, JSON, XML, HTML or PDF; 4 MiB, 16 at a time |
| `GetCookie`, `SetCookie` | the page's origin, never `HttpOnly`; 4 KiB, 180 for a site, 400 days |
| `Storage` | applied to the page's origin, whatever it says; quota |
| `Ask::FetchTook`, `Ask::FetchAbort` | a page can't say that it used more than it got; 4 MiB are on their way at most |
| `Ask::WsOpen`, `WsSend`, `WsClose` | the browser sets `Origin`; 64 MiB a message; codes a page may send; 255 sockets for a document with its workers, those that still connect included |
| `Ask::Idb` | whose data it is comes from the page's `principal` and the site at the top. Keys are read through and must be in their one form; stores have to be among those of the transaction; an operation that makes no sense ends the transaction. 256 MiB may wait, 1,000 connections, 50,000 transactions, 2,000 stores and indexes in a database, 1,000 databases, 1 GiB for a site (§6u) |
| `Canvas` | a `<canvas>` of the page; as many bytes as the size needs; 8,192 px a side |
| `MediaSink`, `MediaVideo`, `MediaAudio` | a `<video>` or `<audio>` of the page; sizes, rates and sample counts; 64 players, 90 pictures each, 1.5 GiB; 32 sound streams in 10 s; NaN and infinite numbers |
| `ScrollTo`, `Pointer` | finite numbers, nodes there are, 1,000 wheel listeners. The `revision` isn't checked: it only moves this page's own view |
| `OpenPicker` | what the control is comes from the browser's own copy of the page; the page is on screen and had a click or key within 5 s; one picker at a time. For files that click is used up |
| `Copy` | only right after the user pressed copy or cut in that page; 16 MiB |
| `PostMessage` | the browser says who sent it and compares the target's origin; 16 MiB |
| `Log`, `EvalResult` | text for the log, 64 KiB a line; the log has a limit |
| `Pong`, `ScriptsRan`, `OutOfMemory` | they speak about this process only |

`a_broker_takes_any_message` sends a real broker 9,600 messages with anything in them, a part with bits flipped: it is alive afterwards or has ended the page, and what it passes on is in order. Generated from fixed seeds, so it repeats; it is not a coverage-guided fuzzer.

**Leads that turned out harmless.** A sandboxed page's blank child runs in its parent's process for a moment: only there, with an opaque origin of its own as far as the browser is concerned (by reading the code). Running into V8's heap limit in three ways costs the tab, never the browser (`floods`).

### Deep and exploding pages

Three lines of defence; each held on its own in tests:

- **Limits where content comes in.** Elements 512 deep, as Chrome does (the rest become siblings, so nothing is lost); CSS values 128 deep, rules 100; selectors, `var()` (depth and size), SVG, `@import`, WOFF size, spans, table columns, canvas sides, glyph sizes. Lengths and numbers are finite.
- **Big stacks.** Threads that style, lay out or paint have 64 MiB (`oxide_css::style::STACK_SIZE`); the deepest trees the limits allow need less than 16.
- **Unwinding.** Release builds use `panic = "unwind"` again (cost: none measurable). A panic in a page's broker, layout or paint is caught there, and that tab shows the crash page. Renderers still end at any panic.

Work is limited too: a layout gives up after 10 s, a display list after 300 million steps or 4 million items.

`crates/oxide/tests/hostile_pages.rs` has the pages; each loads in a process that plays the browser, and an ordinary page must load after it.

### SVGs draw no files (`svg.rs`)

SVGs are drawn by `usvg` and `resvg`, since Phase 22 in the page's process (§6s). By default `usvg` opens whatever path an `<image href>` names, a network share too, so any page could have the then unconfined process read an SVG from the disk or contact another computer. Found when the phase was reviewed; as old as SVG support. `tree` now gives it a resolver that takes SVGs in `data:` addresses only, one level deep. **Never call `usvg` with its default resolvers.**

An SVG is measured before it is drawn (`expanded`). Every reference counts: several in one attribute, those in `style`, and those of `<style>` sheets, matched with `simplecss` as `usvg` does. Patterns that each use the one before twice doubled the time to draw with each level.

### Who asks: `SameSite` cookies (`oxide-net/src/cookies.rs`)

Every request says which site asks. For things in a page that is `Page::asker` (`Asker`): the tab's page, which partitions the jar, and the site of the document **if everything around it is of that site too**; otherwise nobody's, and only `SameSite=None` cookies go along or get set. `document.cookie` follows the same rule. For a tab's page it is `asked_by`, the site whose page led there (`None`: the user):

- another site's link gets `Lax` cookies, its form (any method but GET and the like) none of them. A cookie that says nothing of `SameSite` still goes with such forms for its first 2 minutes, because sign-ins that come back with a form need it. Other browsers do the same.
- **Redirects** (`Ask::led_by`): what a site or the user asks for itself, but over another site, is `Ask::Led`: no `Strict` cookies, and `Lax` ones only for a tab's page. Cookies that say nothing of `SameSite` still go along, because sign-ins and payments lead away and back. Firefox does the same; Chrome gives them all, after its stricter check broke sites. A cookie's row has an empty `same_site` if it said nothing; rows of an older Oxide say `Lax`. `script::js_fetch` follows redirects itself and passes `Request::way`.
- A history entry keeps its `asked_by`: going back, loading again and duplicating a tab ask as the first time.
- A frame's document is asked for by whoever navigates it. What it is afterwards depends on what is around it only.

**A new kind of request must pass the `Asker` on.** `None` means that the user asked; never use it because the site isn't at hand (an empty site is nobody's).

`only_a_site_itself_sends_its_same_site_cookies` tries all of this against a real server.

### `load` waits for frames, and since Phase 22 for images (`renderer.rs`)

From the inside out: a frame's `load`, the `<iframe>` element's, then the page's. It waits 10 s at most, and not for `loading=lazy`. Images asked for before `load` count the same way (`State::images_out`), so a script finds them ready to draw. Then it waits for a layout that knows them, up to 300 ms: layouts and `ImageLoaded` both carry the version of the page's pictures (`ImageStore::version`), so that a layout from just before doesn't count. An empty `<iframe>` whose `src` a script has already set gets no `load` for the empty page. Frames that fail to load count as loaded. For elements the browser shows nothing in (too deep, too many) `FrameTree::refuse` says so, or the page would wait for them; so does `FrameTree::without_frames`, for programs that read a page without its frames (`--dump`).

### V8 updates

`.github/workflows/v8-update.yml` (README, "Updating V8"). The jobs that run the new release's code can only read the repository; the one that pushes runs none of it and makes the change again itself. The Linux hash moved to `.github/v8-linux.sha256`, because a workflow's token can't change workflows. First run on GitHub (2026-12-23): it found nothing newer and stopped. Tried here: the script, from 158.0.0 to 158.1.0, which found both hashes the repository already had. **Not tried yet:** the jobs that build a newer release and push its branch.

### Checked

- Hostile pages in the release app, off screen: twelve of them, each beside an ordinary tab; the window lived and painted. The same pages with `--dump`: seven overflowed the stack of the build before, none do now.
- 17 pages with both builds, YouTube results by turns: numbers in `docs/history.md`. The watch page plays in both.
- "Mute tab" (14-B) sets the volume of the tab's sound streams to zero. Tested up to the volume that is set; nobody listened.

### Lessons

- **Write the table of checks early.** Writing down what `LoadSheet` may read showed that a frame could read the page around it.
- **Run the web platform tests for limits.** One nests `@scope` 90 deep; the first limit was 64.
- **Test a refusal together with its success outside.** Without it, a sandbox test passes when the probe itself is broken. It was, at first.

---

## 6m. Phase 16: everyday features

### Downloads (`oxide-net/src/download.rs`, `oxide-core/src/downloads.rs`, `downloads/names.rs`, `oxide-ui/src/downloads.rs`)

- **What becomes a file:** an answer with `Content-Disposition: attachment` or a type Oxide doesn't show (`PageError::File` hands its open connection over), `<a download>`, `blob:` and `data:` files that a script saves, and "Save" in the page's new context menu (`page_menu.rs`). The tab stays on the page it had.
- **On disk:** the body goes to a temporary name in the Downloads folder, gets the mark of the web, and only then its own name, never over another file (`a (2).txt`). `names::safe` drops paths, device names, characters that reorder or hide, and types that Explorer acts on by itself (`.lnk`, `.url`, `.scf`, …). It cuts long names and looks again: cutting can uncover a new ending.
- **Who may** (`oxide-ui/src/clicks.rs`): one click or key is good for one file; others wait for the user's answer. It counts for the page it was in, for the pages around that one, and for frames in it of the same origin: not for a frame of another site, nor for the page that comes next. A load has the click that was there when it began, so a server gains nothing by holding its answer back; what a page puts in a frame has that page's click. Only the left button and keys that do something count (the middle button still opens tabs). A page that goes back in the history doesn't become the user. A frame without `allow-downloads` can't, nor can a tab it opens. Opening a file is the user's own act, and programs ask first.
- **Compressed files** are decoded in steps of 4 KiB that may give 64 MiB each, with two codings at most, and end when all of it is more than 1 GiB and 200 times what came.
- The list is in the profile (`downloads`, schema 2; schema 4 keeps who asked, so that Retry after a restart sends the same cookies. Without that, it sends none). Ctrl+J opens the panel; closing the window with files on their way asks.

### Ad blocker (`oxide-net/src/filter.rs`, `oxide-core/src/hiding.rs`, `oxide-ui/src/shield.rs`)

- The `adblock` crate with EasyList and EasyPrivacy, about 142,000 rules, ready 50–110 ms after the start. They aren't shipped: the first start gets them from easylist.to into `<profile>/Filters`. A list is checked before it replaces the last good copy, and without a network that copy is used.
- **Every kind of request** passes `NetClient`, so the check is there: also at redirects, for frames, workers, fonts, media and WebSockets. `Request.document` is the page that asks, `top_level` the tab's. The user's own address is never blocked.
- **Hiding:** rules for a site and rules without a class or id go in at the start. The others go in when a class or id that they name first appears. Each selector is parsed alone, since one broken one would swallow the rest. The sheet has the browser's origin, so scripts don't see it.
- The shield in the title bar shows how much was stopped and turns it off for a site or everywhere (`settings`, schema 3). DevTools' network list marks what was stopped.
- **Cost:** style time per change is the same with and without it (Guardian 40.2 ms both, Wikipedia 22.2 and 22.8, CNN 59 and 57.7; one run each).

### WebM (`oxide-media/src/webm.rs`)

- VP8, VP9 and AV1 with Vorbis and Opus, as files and through MSE. Windows decodes the video, so a PC without its VP9 or AV1 decoder has no picture. Files without an index can be sought too: clusters are remembered as they pass.

### Windows installer (`crates/oxide-setup`)

(As it was until 0.2.0. Phase 27 changed how it looks, how updates come and how they are put in place: §6x.)

- **One file:** `oxide-pack build` puts `oxide.exe`, the setup program and the licences behind a small program. It installs for one user in `%LOCALAPPDATA%\Programs\Oxide`, without an administrator; pages' AppContainers work from there.
- **Replacing files:** the new ones are written and checked beside the old ones, then take their names one by one in single steps, and all go back if one fails. An attempt that was cut short is no obstacle for the next. One setup program runs at a time.
- **Removing** takes the program, the Start menu entry and the registry entry. It asks about the profile, and deletes only files it knows. A program or profile folder that is a link was moved by the user: Oxide's files behind it go, the folder there stays, and so does the link while something is left in it. Links *inside* the profile are left alone.
- **Updates** (`oxide-core/src/updates.rs`): a note signed with Ed25519 names the version, the size and the SHA-256 of the package. The browser checks both, holds the file open so that nobody changes it, and starts it when the user presses Restart. Older versions are refused. The public key and the address are compiled in; a release sets both (`release/release.ps1`, §19-3 in `docs/history.md`), other builds don't look for updates.

```
cargo build --release -p oxide -p oxide-setup
oxide-pack keygen <key file>                       # once; keep it safe and out of the repository
OXIDE_UPDATE_KEY=… OXIDE_UPDATE_URL=https://… cargo build --release -p oxide
oxide-pack build oxide.exe oxide-setup.exe OxideSetup.exe
oxide-pack sign <key file> OxideSetup.exe <its https address> <note file>
oxide-setup.exe … --root <folder>                  # tries it all in a throwaway folder
```
With a certificate, sign `oxide.exe` and `oxide-setup.exe` first, pack them, then sign the whole and make the note last.

### Checked

- 605 tests, clippy, Rust 1.91, and the web platform tests: 23,488 pass, and nothing that passed stopped.
- 12 real pages with this build and `main`'s, two loads each: the same content, and style times within what runs vary. CNN stops answering now and then in both.
- **Installer**, in a throwaway folder with `&`, `%` and a space in its name: install; update from the window with a signed 0.1.1, which reopened sandboxed; refusal while Oxide is open, of an older version, of three damaged packages and of a folder with other files; install over what a cut-short attempt leaves; removal with and without the profile.
- **Downloads** in the off-screen window, from a local server: an attachment, a zip, a program (asks before it opens), five files by script for one click (one was saved, the others ask), closing with a file on its way.
- **WebM:** clips with VP8, VP9 and AV1, Vorbis and Opus, played to the end and sought; also through MSE; a 90-minute one from Wikimedia started and sought.
- **`hostile_pages.rs`:** `floods` runs alone now, as its pages take gigabytes (a CI run on GitHub found no end to one within 90 s; that memory was the reason is likely, not proven). Six runs pass here; GitHub hasn't run it.
- **Two reviews of the whole diff and one of the fixes** found some thirty faults, mended or listed as open. **Not tried:** see 16-B in `docs/history.md`. Nobody listened.

### Lessons

- **Ask whose click it is.** The first rule let a click count for every frame below the page, so also for an advertisement of another site.
- **Bind permission to one thing.** "The user clicked lately" was good for two files, for another load of the tab and for a stale answer, until each click got the number of its load.
- **Look at the end result, not the steps.** A name was made safe and then cut, and the cut made it unsafe.
- **Ask what a power cut leaves.** The first installer refused its own leftovers.

---

## 6n. Phase 17: smoothness

### Restyling only what changed (`oxide-html/src/diff.rs`, `oxide-css/src/style/restyle.rs`)

- Node ids are never reused, so two snapshots of a page are compared node by node (`Document::changes_since`). `Features` say, for each class, id, attribute and state that selectors look at, where the subjects can be, seen from the element that has it. Only those are matched again, from the root down; a result that is what it was ends the change there, and children are redone only if inherited values differ.
- **Bloom filter:** a selector whose ancestors can't be there is thrown out before it is matched.
- `Restyler` lives in the broker, and in the page's process for scripts that ask for styles.

### Laying out only what changed (`oxide-layout/src/layout/memo.rs`)

- `Layouter` keeps the last box tree and each box's fragments with the conditions they were made under. A box that is the same, down to the last one in it, gets its fragment back. Floats, absolutely positioned boxes and clamped lines that it leaves to others are part of what is kept.
- `boxes.rs` puts everything layout needs into the box tree: **layout must not look at the document**, or the memo is wrong.

### Keeping the last picture (`oxide-gfx/src/damage.rs`)

- The window is painted into a texture that stays. The next scene is compared with the last one, item by item, and only the areas that differ are painted. While something scrolls (`Scroller`), its part of the picture is moved first. Nobody has to report damage: sticky headers, video, canvas, frames and overlays show up as items that differ.
- GPU memory: two pictures of the window's size, whatever the page's length. A resize or a new scale starts from nothing.
- Smooth scrolling goes by whole pixels of the screen, so that the picture can be moved.
- A page has as many scrollers as it likes: they are matched by their order, else through a map (50,000: 0.3 to 2.4 ms).

### Values that change over time (`oxide-css/src/animate.rs`, `easing.rs`)

- **The broker keeps a `Timeline` per page.** After each restyle it finds what starts and ends, sends the events, and hands out `Animations` with the page's snapshot. Whoever needs a style as it is now asks for it at that moment, on the `clock()` of the process:
  - `transform` and `opacity` when painting (`PaintItem::PushEffect`, `Effect::placed`): no layout.
  - Everything else in the layout worker, one layout per step, which the memo keeps small.
  - The page's process gets a copy for `getComputedStyle` and geometry (`oxide-js/src/motion.rs`).
- **A transition starts from the style a script last looked at**, even one the browser never had. So a script that looks has the page styled in its process, and the next update says what was seen (`MotionUpdate`). Looking has a time budget (400 ms at once, then 5%).
- **`element.animate()`** (`oxide-js/src/animations.js`): `Animation`, `KeyframeEffect`, `finished`, `cancel`, `reverse`, `playbackRate`, …
- **`prefers-reduced-motion`** follows Windows' setting and is read again when the window gets the focus. The page decides what it does; Oxide's own smooth scrolling stops.
- **Untrusted:** `MotionUpdate::check` and `ScriptEffect::is_valid` check all a page sends. At most 10,000 effects, 5,000 seen styles (with 16 MiB of lists) and 16 MiB of keyframes.
- **One budget for all animations of a page** (`Room`): 64 MiB of values, counted by their size (a `var()` makes thousands of shadows out of little), and per restyle some 16 million component values read, about 0.3 s. It is spent before the work is done. What has no room is at its end at once, and isn't tried again until its style changes.

### A page at rest takes no frames

- `Action::is_report`: what a page on screen reports each frame isn't "something happened". Until this phase it counted as that, so a window with any web page was drawn at the screen's full rate forever.
- Finished, paused, hidden and out-of-view animations ask for no frames, nor does a window that is put away. Steps that come later set a timer (`UiOutcome::wake`).
- **Whatever changes the window on its own must wake it.** The permanent drawing hid that; the DevTools log and the saving of the session needed their own wake.

### Measured (release; RTX 5060 Ti unless it says software)

| | Before | After |
|---|---|---|
| Styles, small change: YouTube (20,900 nodes, 25,800 rules) | whole cascade, 12.5 ms (~35 ms noted earlier) | 0.4 ms; new element 1.8–6.5 ms; body colour 3 ms |
| Styles, small change: Wikipedia (19,900 nodes) | whole cascade, 9.6–13.3 ms | 0.4 ms; body colour 9.3 ms |
| Layout, small change: YouTube / Wikipedia | 2.3 / 9 ms | 1.2 / 3 ms |
| Scrolling 1280×800, median / 99%: Wikipedia | 0.32–0.39 / 0.57–0.82 ms | 0.26–0.33 / 0.44–0.96 ms |
| … YouTube search | 0.20 / 0.74 ms | 0.22–0.26 / 0.46–0.87 ms |
| … 1000 generated cards | 0.27 / 0.47 ms | 0.19–0.22 / 0.29–0.40 ms |
| … software renderer: Wikipedia | 21 / 25–27 ms | 5.5 / 6.5–9.4 ms |
| … software renderer: YouTube search | 7.7 / 17.8 ms | 4.2 / 6.2–9.1 ms |
| … software renderer: 1000 cards | 30.8 / 33–34 ms | 5.6 / 7.2–7.5 ms |
| Memory, browser + page process: Wikipedia | 922 MB | 1,021 MB |
| … YouTube search | 1,156 MB | 1,252 MB |

- **A fast GPU was never the limit**, and there the differences are small. The gain is on slow ones, and the GPU's work: 10–25% of the pixels are painted while scrolling.
- **YouTube's channel page is slower without a GPU:** 9.9 / 22 ms, as 36% of it is painted each frame (0.28 / 0.55 ms with one). No figure from before.
- **Moving frames**, 1000 cards: three boxes by `transform` 0.17 ms, a thousand 0.9 ms (software: 4.6 and 26 ms). One box by its width: 0.85 ms and a layout of 4.9 ms off the window's thread; that layout is 5.3 ms on Wikipedia and 1.3 ms on YouTube.
- **Idle:** YouTube 0.00% of a core. A still page 1.4% in the captured window, which draws once a second and looks for a file. Wikipedia 15%: it has a dot that pulses forever, drawn at 165 Hz.
- **Memory grew by about 100 MB on such pages:** the kept box trees, fragments and scenes.

### Checked

- **Compared with doing it all again:** `OXIDE_CHECK_RESTYLE=1` and `OXIDE_CHECK_LAYOUT=1` compare each result in any program and panic at a difference. The web tests run with both without one, as do random changes (25,000 pages for styles, 80,000 for layout, 4,000 × 14 pictures); `OXIDE_SEEDS=n` runs more.
- 633 tests, clippy, Rust 1.91; web tests: 24,260 of 32,988 subtests in the pages compared. The subset has no `css-animations`, `css-transitions` or `web-animations` folder.
- `hostile_pages.rs` has floods of animations, keyframes, transitions, long values and scrollers.
- **A new size reaches the page's process before the layout of that size** (`ScriptHandle::set_viewport` sends it itself). When it went through the broker, the layout could overtake it, and `resize` and media queries' `change` came 200 ms late.
- In the off-screen window: transforms, fading, sizes, colours, transitions and `element.animate()`; YouTube and Wikipedia as before; an MP4 plays.
- **Not tried:** a real screen (tearing, how it feels), a second monitor with another scale, reduced motion switched in Windows while Oxide runs, a real minimised window, macOS and Linux.

### Tools

```
cargo run --release -p oxide-bench --example changes -- <url> 12              # what small changes cost
cargo run --release -p oxide-bench --example scroll -- <url> 12 [--software]  # frame times while scrolling
… --compare     # each tenth picture against one painted from nothing
… --moving      # boxes that animate instead
```

### Lessons

- **Compare, don't track.** Styles, layout and painting each compare the new input with the last. A cause of change that somebody forgot can't make a stale picture.
- **Test what "nothing" costs.** Everything looked right while the window drew 165 frames a second of the same picture.
- **Windows' software renderer** (`d3d10warp.dll`) crashes when several devices of one process paint at once: tests use one at a time.

---

## 6o. Phase 18: settings

Done on branch `claude/phase18-93ce7e`. `docs/history.md` has the tasks (18-1 to 18-9) and what stays open (18-A to 18-H).

### The store (`oxide-ui/src/settings/`)

- **`defs.rs` is the one list**: each setting has a key, section, title, words to find it by, `Kind`, default and, where it weakens protection, a warning. `Kind::clean` checks every value, wherever it comes from (the page, the profile, another window, a file). What doesn't pass doesn't count, and the default does. To add a setting: a line there, and code that reads it. The settings page, search, reset, export and sync follow by themselves.
- **`Settings`** keeps only what isn't the default, has a `revision` and the changes that aren't stored yet. `app/prefs.rs` stores them (at most every 250 ms, and again after a failure) and applies them: `apply_settings` runs at the start of each frame and before each action, and does nothing while the revision is the same.
- **In the profile:** `settings` for all, and `site_settings` (schema 5) for single sites, by the name `cookies::site_of` gives them. `Profile::watch` looks at SQLite's `data_version` once a second in a thread of its own and wakes the window when another one wrote. A window keeps its own changes that aren't stored yet.
- **For a site:** zoom, cookies, HTTPS, autoplay and pop-ups (`defs::SITE`); `Settings::for_site` says what counts.

### The page and the window

- `oxide://settings` (or `/<section>`) is `settings_page/`: `mod.rs` the frame and search, `rows.rs` a control for each `Kind`, `parts.rs` what has a shape of its own (themes, buttons, shortcuts, sites, lists, files). Text counts on Enter or on leaving the field. Two choices need a second yes: connections that needn't be secure (for all sites), and a downloads folder on another computer. Other switches, the ad blocker's and cookies too, count at once. The Info part (`/info`) has the version, the website and the update check; its wording is `updates::report`, the bar's own words, and while it is on screen the bar says only what the page doesn't (a restart that was refused, a note after an update). An answer read there clears `UpdateBar::asked` once the page is left or scrolled away.
- **Look** (`look.rs`): `look::theme(&Settings)` makes the design tokens, so everything that takes its values from them follows. Themes are values for the `look.*` keys.
- **Layout** (`layout.rs`): the buttons' places are lists of names; `chrome.rs` draws whatever they say. Tabs along the top have a second bar for the address. A window that has lost its gear still opens settings with Ctrl+comma, the palette and the address.
- **Shortcuts** (`keys.rs`): `Chord`s by key name, matched in `on_key` after text fields and before the page.
- **Zoom:** a page is laid out for `frame / zoom` px and everything between `Ui::begin_zoom` and `end_zoom` is drawn, clipped and pointed at in the page's px. `Shell::drawn`, `views` and `page_scroll` are in the page's px too; `Rect::zoomed` leads back to the window. `media_for` tells pages about size, zoom, dark, motion and text size.
- **Layers:** text is drawn over everything else of its layer, so what covers other text needs a layer of its own: notices, then panels, then the palette and dialogs.

### Network and pages

- `NetClient::set_policy(Policy)`: HTTPS, cookies, autoplay and languages, with exceptions per site. HTTPS: a request on a secure page is always secure; else the asked site's own setting counts, then the page's. "Secure if possible" tries HTTPS for 6 s, then goes without, and such a page gets its files the same way. A site whose cookies are blocked has none on other sites' pages either.
- Autoplay and `navigator.languages` reach a page's process as `Wants`. A click or key in the page ends the block on sound.
- **Pop-ups** (`popups.rs`): what a page opens without a click is kept (20 a page) and announced over it. The user opens it or allows the site.
- **Ad blocker:** 15 lists to pick from, lists by address and own rules (`Filters::set_lists`). Each list is an engine of its own, so that a block says whose rule it was; exceptions of one count for all. At most 32 lists by address count, and four are read at a time. A list that fails is asked for again alone, ever later; edits don't bring that forward. Lists come over HTTPS on every hop, whatever the user wants of pages (`NetClient::always_secure`).
- **Pages can't reach settings:** no `oxide:` address opens for a page (`Browser::open_tab_for`, `navigate_with`, `Popups::block`), and internal pages run no scripts.
- **Clearing on exit** is done by the last window of a profile: each holds `open.lock` shared, and the one that gets it alone clears, by what the profile says then: another window may have changed it a moment before.

- **Whose page it is:** `host_of` and `site_name` parse the address, so that neither `https://bank.com@evil.test/` nor a `data:` address shows a server that isn't asked. Use `shown_url` for whole addresses. A long name loses its start, not its end.
- **Web fonts** have names of their own in the font system (`web font <css name>: …`), and only pages find them.

### Files

One JSON file for all settings, another kind for a theme. A file is read like any input from outside (size, version, each value checked); before it counts, the page says how much it changes, and `news.rs` compares the settings before and after: what is less protected (also for single sites, and because the file leaves something out), and where it leads (searches, own engines, start, home and new tab pages, the downloads folder, lists and rules of the ad blocker). An export to a typed path never replaces a file.

### Checked

- **In the running app** (off screen, with a throwaway profile): every section of the page at 1360×860, the page and the ad blocker's panel in small windows too, light and dark, tabs left, right and along the top, the address in the top bar, themes, accent, zoom, dark pages, a blocked tab, a changed shortcut, typing in the search field. A change shows in another window within about a second and is there after a restart. A page at rest under a still pointer uses no processor time. History is cleared when the last of two windows closes.
- **By tests:** the Tab key reaches every setting, a second yes for connections that aren't secure, what an imported file gives up, clashing shortcuts, export and import, sites, damaged values, pages that ask for `oxide:` addresses.
- **Not:** the file and folder windows of the system, and the rest of `docs/history.md` 18-A.

### Lessons

- **Test a setting by what it does.** All were stored and shown long before the review found two that did nothing in one case.
- **A guard in a struct update lives to the end of the statement:** `f.set(X { a, ..lock().clone() })` waits for itself.

---

## 6p. Phase 19, part 1: what a new user would miss

### Downloads that go on (`oxide-net/src/resume.rs`, `oxide-core/src/downloads.rs`)

- **When two parts are joined:** only if the first answer named its version with a strong `ETag`, or a `Last-Modified` at least a minute older than the answer, and the second is a `206` for exactly the missing bytes, to the end, of the same length, version and address (without the query, after redirects). The request says `Range` and `If-Range`. A `200` is another file: the old part goes and this one is taken from its start. Compressed answers never go on.
- **What survives a restart:** the part file and, in the profile (schema 6), version, address and how many bytes are sure to be there. Every 5 s the part is written through to the disk before that number goes up; after a power cut anything beyond it is cut off. A part that can't go on is deleted at the start, and so is one whose entry goes. Paths from the profile are only touched if they are of a plain file that ends in `.oxide-part`.
- **Save as:** the server is asked first, for the file's name; the system's window opens then. Closing it cancels. The mark of the web, the safe names and the question before opening a program are as before.

### Windows (`oxide-core/src/windows.rs`)

- **Each window has a number** (schema 7: `windows`, and a `win` column on the session tables and `downloads`) and holds a lock on `<profile>/Windows/<number>.lock` while it runs. The system lets go of it however the process ends, so a crash needs no cleaning up. What was one session before is window 1's.
- **A start** (`Profile::begin`) decides in one `IMMEDIATE` transaction which windows come back, takes one itself and starts `oxide --window <number>` for each of the others, which takes that one or ends. With windows open, a start gets those that crashed, or a new empty window with the same pinned tabs.
- **Which come back:** those that never closed (crash, power cut, "Close All Windows", an update), and those closed within a minute of the last one. If `start.open` isn't "session", nothing is loaded and other windows' tabs are forgotten.
- **Closing:** the session is saved, then the window's lock goes before the process does, so a quick new start finds it all. Only the last window clears what the user wants cleared; that includes tab histories and downloads of windows that closed before it. `open.lock` is held before anything is read, so a start waits for that.
- **Words between windows** are rows in `inbox`, `Open(address)` and `Close`, with a named event as a bell, so that they arrive at once. Whoever deletes the row has it: a link that isn't fetched within 4 s opens in a window of its own, never in two.

### Default browser (`oxide-setup/src/browser.rs`, `oxide-core/src/default_browser.rs`)

- **What is written**, all under `HKEY_CURRENT_USER`: `Software\Clients\StartMenuInternet\Oxide`, `Software\Classes\OxideURL` and one value in `Software\RegisteredApplications`. The setup program does it, also when it updates, and takes it away on removal. **`UserChoice` is never written:** the button in the settings opens Windows' page, and only the user chooses there. A copy that isn't installed can't be chosen. One installed with `--root` writes to `Software\Oxide (trial)`, where Windows doesn't look.
- **An address from outside** comes as `oxide.exe --open-link "%1"`. That option counts only as the first argument and takes exactly one more, so an address that breaks out of its quotes is refused. It has to be `http` or `https` with a host (`link_from_outside`, checked again by the window that gets it). It counts as led to by an unknown site: no `SameSite=Strict` cookies, no `oxide:` pages, and a file asks before it is saved.

### Checked

- 741 tests, clippy, Rust 1.91, the benches once, and the web platform tests: 24,262 pass, and nothing that passed stopped.
- **In the running app** (off screen, throwaway profile, local server): a file cut off at 400,000 of 1,000,000 bytes, Oxide killed, started again, resumed: one request for the rest, and the same bytes. Two windows with their own tabs came back after both were killed, after both were closed one after the other, and after "Close All Windows"; one closed alone stayed closed. A link went to the window used last, and with none open came with the tabs of last time. An option in place of an address was refused. With "clear history" on, two windows closed at the same moment left none. The page menu, the panel with a stopped file, the question for a file from outside and the row in the settings were looked at.
- **Registry:** written, read and removed under a throwaway key in the tests. For real only in Windows Sandbox, where the whole way of a new user was tried: 19-A in `docs/history.md` has what was done and what was mended.
- The diff was reviewed for paths, addresses, the registry and races, by its author alone.

### A new window (`oxide-ui/src/app/fit.rs`)

- Windows chooses the place; before it is shown, the window is moved, and made smaller if need be, so that all of it is beside the taskbar. One the user starts comes to the front; last time's other windows don't. "Save As" names the file's ending as its type, as Windows may hide it and adds it only then to a name typed without one.

### Lessons

- **Let the system say who is alive.** A lock goes with its process; a flag in a database stays after a crash.
- **Try it on a computer that isn't yours.** Half an hour on a clean Windows with a smaller screen found what 741 tests and a large monitor hadn't.
- **Save before you know you are last.** What a closing window writes after it has let go can undo the clearing by the one that is last.

## 6q. Phase 20: tabs you can arrange

### The model (`oxide-core/src/arrange.rs`)

- **Everything goes through `move_tab(id, Spot)`** (`Pinned { before }`, `List { before, group }`) or a small function beside it, and ends in `settle()`: tabs of a group are together, empty groups go, and `active` and `split` of every workspace are tabs that exist. Code that takes a tab away has to call it.
- **Pinned tabs belong to the window**, not to a workspace, as before. Where one is in front, the saved `active` counts on past the workspace's own tabs into the pinned ones.
- **Schema 8:** `session_groups.color`. The colours are the muted tints that tabs without a picture have, so the accent is still the only strong one.
- `Browser::tick` looks after the tabs of all workspaces, not only those of the one that is shown.

### The window (`oxide-ui/src/arrange.rs`)

- `chrome.rs` notes in each frame where tabs, groups, pins and dots were drawn (`Places`). Menus open there, and `aim()` finds from it where a dragged tab would go. What is out of sight isn't in it: the end of what is seen isn't the end of the list.
- **Pages hear nothing** while something of it is open: they are drawn as `covered`, a full-size `block` is over them, `arrange_key` takes every key, and the wheel and input methods ask `is_open()`. No message of a page leads to a `Do`.
- `Ui::forget_focus_order()` keeps `Tab` within a panel. (The sheet for clearing data doesn't have it yet.)

### Small fixes

- **Asking again** (`oxide-net/src/client.rs`): once, on a new connection, only for methods that change nothing, and only if the connection had answered before and then ended (not for a bad answer or a timeout). HTTP/2 shares the next connection; HTTP/1 gets one that is surely new.
- **Sound** (`MediaHub::is_audible`): what really went to the speakers in the last 2 s, before the user's mute. Without a sound device nothing counts as sound.
- **Grid** (`oxide-css/src/grid.rs`): names of lines were thrown away, so items meant to lie between two of them went into the first free cell. That was MDN's page. Names in `repeat()`, `-start`/`-end` of areas and `2 name` work.

### Checked

- 772 tests, clippy, Rust 1.91, the benches once, and the web platform tests: 24,303 pass, and nothing that passed stopped.
- **In the running app** (off screen, throwaway profiles, dark and light, tabs left, right and along the top): menus by mouse and keys, naming with colours, dragging into a group, onto the pins, folding, a new workspace, removing one and keeping its tabs, all of it after a restart, and two windows with groups and pins of their own after "Close All Windows". MDN's page was looked at.
- Not tried by hand: shortcuts with Ctrl, Alt or Shift (posted keys have none; tests cover them), a tab that really plays sound, a real update.
- The diff was reviewed by another model. It found 15 things, and 6 more in a second look, all mended; among them: dragging the first tab of a group out did nothing, `Tab` left the panels, many workspaces left no room for tabs, and a tab let go under the last one in sight went to the end of the list.

---

## 6r. Phase 21: forms that work

### Files (`oxide-core/src/files.rs`, `oxide-net/src/upload.rs`)

- **A page knows files by a random 128-bit id**, with name, type, size and date. The table from id to path is the broker's; each document has its own part, which goes with it. A frame of another site, or the page that comes next, can do nothing with an id it has seen. `value` is `C:\fakepath\name`.
- **How they are chosen:** `OpenPicker` -> `WindowState::open_picker` -> the system's window on a thread of its own (`ask_path`, one at a time) -> `give_files` looks at tab, navigation and element once more -> `ScriptHandle::choose_files`. Dropped files go to the innermost page under the pointer (`scrolling::page_at`), as `HostMsg::DropFiles`.
- **Nothing is read whole.** Scripts read up to 16 MiB at a time (`ReadFileSync`). What is sent is a list of parts (`Upload`): bytes, or a stretch of a file, which goes out in pieces of 256 KiB straight from the disk. A file whose size or date has changed ends the upload. There is no limit on the size of a file; at most 1,000 are chosen at once, 20,000 for a document.
- **Tests answer for the user:** with `OXIDE_CAPTURE` set no window of the system opens; `OXIDE_CHOOSE=<path;path>` is what was "chosen".

### Controls

- Sliders, colours, list boxes and dates have their state in the page (`forms.js`, `forms.rs`); `oxide_html::form` reads what a page wrote (`slider`, `date_value`, `list_rows`) for both sides, with limits. Layout paints them from the box tree (`layout/controls.rs`): what they show has to be in `Replaced`, or the memo hands out old pictures.
- **Pickers** (`oxide-ui/src/pickers.rs`) are drawn by the window over the page. They read value and limits from the browser's copy as they open, and use up the click they were opened with. What is picked carries the navigation it was for (`nav`), as in the list of a `<select>`: the next page never gets it. That list has at most 10,000 rows. Dates are counted in days as `i64`, years 1 to 9999: nothing a page writes makes a loop longer.
- `:valid` and the like are flags of a node (`oxide-html/src/checked.rs`), set by the page's process. At most 5,000 controls are judged.
- `inert`, popovers and `command` are in `forms.js`; `inert` also keeps the pointer out (`style`).

### Windows (`frames.rs`, `clicks.rs`)

- `window.open` answers at once with a `RemoteWindow` if the user has just done something in the page; the browser may still say no, and then `closed` is true. All such windows are treated as another site's, also when they are of the same origin: messages, `close`, `focus`, `closed`, and an address that can be set but not read.
- `FrameTree::opened` knows who opened what. The user going elsewhere by themselves ends it at once, in either of the two tabs (`unlink`, as the load starts). A tab opens, or comes to the front, only for a page that is on screen itself. An opener of another origin can't be led anywhere by the tab it opened (stricter than the standard).

### Small fixes

- **Up and Down** in a `<textarea>`: the window sends the lines around the caret (`HostMsg::Rows`) before the key.
- **Save As** begins in `downloads.save-as`, a setting.
- **"Open without protection"** is drawn by `error_page`, for `NetError::HttpsOnly` only. A bad certificate has no such button. No message of a page leads to `Action::AllowPlain`.

### Checked

- 823 tests, clippy, Rust 1.91, the benches once, and the web platform tests: 26,117 pass, and nothing that passed stopped. New among them: the folders for constraints, inputs, popovers and `FormData`. (Run them with nothing else going on: some go by the clock. After `--update`, look at the lines that lost a check: a page that is right only sometimes is recorded as it happened to be.)
- **In the running app** (release build, off screen, throwaway profiles, a server on this computer, dark and light): the button for a site without protection, one file and two files, slider, colour, date and list box with mouse and keys, and what the server got of them.
- Not tried by hand: the system's own window for files, dropping from the Explorer, and keys with Ctrl or Shift (posted keys have none; tests cover them).
- The diff was reviewed by another model, twice: 15 findings, then 6, all mended but one that wasn't a mistake (a button with `command` and no `type` does nothing in a form: so the standard has it). Among them: files dropped on an enlarged page went to the wrong frame, a tab kept its opener when the user had gone elsewhere, a list of a million options stopped the window, and a click counted for a page that was no longer in front.


## 6s. Phase 22: pictures as they should be

### Decoding (`oxide-core/src/picture.rs`, `image.rs`)

- **No picture is decoded in the browser's process any more**, SVGs included. The browser fetches the file and gives it to the page's process (`PictureJob::Decode`, `Desk`: at most 64 jobs or 64 MiB at a time, 256 MiB waiting), where threads called `oxide-picture` decode it. A panic there costs the picture, not the page. Only Oxide's own icons still go through `own_svg`.
- What comes back is checked before anything is made of it (`checked`): sides up to 4,096, exactly as many bytes as they need, finite sizes; answers and frames nobody asked for are dropped.
- **AVIF** (`picture/avif.rs`): `rusty_av1d` 1.3 (dav1d in Rust, BSD-2-Clause), without its assembly, so it needs no NASM. The container is read by our own parser, with a limit on entries (their extents can take no bytes) and on tiles. It handles 8, 10 and 12 bits, alpha, grids, turning, mirroring and cropping. `rusty_av1d` panics at some broken files, which is expected, and its debug checks *abort*: `[profile.dev.package.rusty_av1d]` turns them off. HDR is shown as if it were sRGB, and of a sequence only the first picture.

### Moving pictures

- The first frame comes like any picture. The browser asks for the others as it is about to show them (`Reel`, `PictureJob::Frames`), 2 to 8 ahead (16 MiB). `ImageStore::show` says what is seen now and when that changes; the window sleeps until then (`Ui::animate_at`), and nothing is laid out again.
- **Limits:** 32 MiB of frames kept per picture, so that a small one needn't be decoded at each turn; from 128 MiB for all pages no picture keeps what it has shown; past 256 MiB none gets more and it stands still until there is room (asked again once a second). Room is taken when frames are asked for, not when they come. A picture nobody has seen for 10 s lets go of its frames and starts over. In the page's process: 256 MiB of files, 256 MiB of decoders.
- Times up to 10 ms mean 100 ms. A late frame doesn't hurry the ones after it. Out of view, in a tab behind or in a minimised window it stands still; with "reduced motion" the first frame stays.
- One texture per picture: a new frame is written over the old one.

### Which picture (`oxide-css/src/srcset.rs`)

`choose` is the one place that decides, for the browser (`image::Sources`) and for the page (`O.imgSource`), so both name the same address and nothing is fetched twice. The page is told its window and its scale before its first line runs (`Runtime::with_media`), as it would otherwise choose for scale 1 first. The scale is the zoom times what the user has set for the screen (`media_for`). The key of a picture also says how it was fetched (`crossorigin`). The old picture stays until the new one is there. The `<source>`s count for the first `<img>` of a `<picture>`, within its first 256 nodes. The chosen address gets the same checks as `src`: content blocker, HTTPS policy, cookies. (There is no CSP, no `Referer` header and no `loading=lazy` in Oxide, for either.) What `<source type>` accepts and what `Accept` says is the same list.

### CSS

- **`aspect-ratio`** in blocks, flex and grid; a box still grows with what is in it. `object-fit` and `object-position` for pictures, videos and canvases.
- **Backgrounds** are lists (`Layers`): at most 64; stops of a gradient and shadows of a box at most 1,000. All of it is parsed for every element, so a list without an end costs memory times the elements. Tiles with room between them are drawn one by one, at most 4,096 per layer and 65,536 per frame; all others are one quad.
- **Colours** (`color.rs`): `lab()`, `lch()`, `oklab()`, `oklch()`, `color()`, `color-mix()`, brought into sRGB. `settle` puts the right side of `light-dark()` in before a value is read; nesting is limited.
- **Canvas background:** the root's if it has a colour or a picture, else the body's; then the body paints none. A page that says `color-scheme: dark` gets a dark one.
- **Lone table parts** get an anonymous table in `block_level_children`.

### Drawing (`oxide-gfx`)

- **Mipmaps** are made on the graphics card (`mip.wgsl`), only for a picture that is shown smaller than two thirds. They count in the 256 MiB for textures, and textures of closed tabs go at once (`trim_images`).
- **Inner shadows** are a kind of quad (`KIND_INSET`): a box but for a rounded hole.

### Canvas (`oxide-js/src/canvas.rs`)

- Scripts never hold pixels, only the numbers of bitmaps. Each `Bitmap` knows whether the page may read it, and a canvas that draws one that isn't `clean` is shut for good: `getImageData`, `toDataURL` and `toBlob` throw `SecurityError`. This is decided in Rust; a page that forges numbers or changes prototypes only reaches bitmaps that are marked.
- **Who may read is decided by the browser**, from every address the file came through (`way`) and the origin it knows of the page, never from what the page says. `DecodedImage::clean`; `MediaHub::taint` for videos, also for the frame that shows already.
- Bitmaps of scripts: 256 MiB; patterns are let go first. V8 is told of them (`held_outside`), never below zero: it ends the process.

### Checked

- 889 tests, clippy, Rust 1.91, the benches once, and the web platform tests: 36,080 of 50,578 pass, and no page that was there before passes fewer. New among them: the folders for backgrounds, colours, images, `aspect-ratio`, `<canvas>` and `<img>`. Three pages have other numbers for their subtests, two as there are more properties now, and `presentational-hints-rollback` as `revert` is right now and `revert-layer` isn't (22-H).
- In the release app, off-screen, with generated pictures from a local server, dark and light: GIF, WebP and APNG at two moments; `srcset` at 100 and 200 % (each address fetched once); AVIF with 8 and 10 bits and with alpha; all of `object-fit`; backgrounds, colours, shadows; a canvas, which throws `SecurityError` once it has another origin's picture.
- An idle page took 5 ms of processor time a second and one with four moving pictures 3 ms, both in the noise (before the phase: 2 ms).
- Against the version before: scrolling 0.22 ms a frame, the same; layout the same; the cascade of a page of 900 elements 0.55 instead of 0.50 ms, as elements have more properties.
- Three independent reviews (memory and hostile files, canvas and origins, CSS and layout). No way was found to read another origin's pixels. What they found is fixed or in `NEXT_STEPS.md`.

---

## 6t. Phase 23: find in page, history and bookmarks

### Text knows where it comes from (`oxide-layout/src/texts.rs`)

Every run of text in a display list carries its text node and the characters it shows (`Source`), through collapsed blanks, `text-transform`, soft hyphens and hyphenation. Finding, selecting and `getSelection()` all speak in *node and character*, so a hit or a selection stays where it is when the page is laid out again.

### Find in page (`oxide-ui/src/find.rs`)

- It works on the display lists in the browser, for the tab and every frame in it, whichever process those run in. **The page isn't told:** no change of the DOM, no event, nothing in `getSelection()`. It hears only that it scrolled, as with the wheel. For the same reason nothing is scrolled that the user couldn't scroll: the page would learn what is looked for.
- The search has a thread (`Searcher`), so a huge page doesn't hold the window up; a newer search ends the one before. A page that keeps changing is searched again every 250 ms at most.
- **Where keys go** is decided in one place, `Shell::key_target`, `Find::takes_keys` and `focus_search`: between asking for a field and drawing it, typed keys already belong to the field. A page gets a `keyup` only for a key whose `keydown` it got.

### Selection and ranges (`oxide-js/src/ranges.rs`, `Selection` in `prelude.js`)

- The ends of live ranges are kept beside the document, in Rust, and every change of the tree moves them. The selection is one of them. Ranges in other windows' documents and in attributes stay in JavaScript.
- The browser tells the page what the user selected (`HostMsg`), and the page tells the browser what a script selected (`PointerAsk::Select`). The browser checks that for the nodes and characters that are really there.

### History (`oxide-core/src/past.rs`, `profile.rs`, `oxide-ui/src/library/history.rs`)

- **Schema 9:** `visits` has every visit; `history` stays what the address bar uses (5,000 in memory). The page asks the database, on a thread, and shows the first 200.
- **Deleted is deleted:** the databases have `secure_delete` on, and `schema::settle` empties the journal afterwards; a test looks for the address in the files. The title goes with the visit it was from. Suggestions and visited links follow at once.

### Bookmarks (`oxide-core/src/bookmarks.rs`, `bookmark_file.rs`, `oxide-ui/src/library/{bookmarks,bar}.rs`)

- `Bookmarks` is a flat list with parents; `Edit` is all that can be done to it, and what is saved is the edit, not the list: windows would overwrite each other's. At most 50,000, 16 folders deep.
- **A file from another browser is hostile input:** at most 32 MiB and 20,000 entries, with no recursion, and only `http` and `https` come in. The note says how many didn't.

### The window's own pages

`oxide://history` and `oxide://bookmarks` are drawn by the window, like the settings: there is no document, no renderer and no message that could reach them, and pages can't open or frame `oxide:` addresses. Titles and addresses are drawn as text, on one line.

### The address bar (`palette.rs`, `complete`)

An address counts by its visits and by how long ago they were (`weight`). What is completed is always what opens: with a scheme or `www.` typed, only addresses that have it. A page visited once is completed only up to its site.

### Steps of frames (`frames.rs`, `Browser::frame_changed`)

- A step in a frame is an entry of the tab (`Place::step`). **It counts only for a click in that frame, once per click**; otherwise it takes the place of the one before, or a frame could fill the list and keep the user from leaving. `history.go()` from a frame leaves its own steps only if it has the tab's origin and its sandbox allows that.
- `history.state` is kept by the browser (at most 8 MiB per tab, and as much for its frames), only for the same origin.

### Scrolling

Pages have an `x` now, like elements. A smooth scroll is a `Glide` in the window; the page hears positions as they come. The wheel stops it. `scrollIntoView` counts in how far the inner boxes have yet to go.

### Between windows (`windows.rs`)

Every window is a process. `stamps` says what changed (bookmarks, history, downloads), and the others read it again. New words in the `inbox`: `Download` (cancel, retry or forget one of yours) and `Cleared` (cookies or cache were deleted: forget what you have in memory; the disk is done).

### Checked

- 956 tests, clippy, Rust 1.91, the benches once, and the web platform tests: 36,371 of 50,686 pass, and no page that was there before passes fewer. Two pages (`all-prop-initial-xml`, `all-prop-revert-layer`) have other numbers for the same failures, as there are more properties now. 13 pages are new in the record. `layer-cssom-order-reverse` loads fonts and fails now and then (about 1 in 6 alone); its record is unchanged.
- In the release app, off-screen: find, the bookmarks bar with its menus and the bookmarks page in light and dark, in a page of 4,000 lines with a frame of its own origin and one of another, with a script that watches for selections, keys, focus and changes and noticed nothing; the history in both; the import in dark; words and paragraphs; an address finished while typing; a file saved in a second window, in the list of the first; an entry deleted from the history and gone from the database.
- Reviews of all of it, and of what was then changed. What they found is fixed or in `NEXT_STEPS.md`.

### Lessons

- **Everything that waits has to be told apart by navigation,** not by tab alone: selections, hits and glides of one page showed up in the next.
- **`&s[..n]` on what a user types** is a crash waiting for an accent. Use `split_once`, `strip_prefix` or `get`.
- **Windows come back in processes of their own.** A script that tries the app must close all of them, and two windows with one `OXIDE_CAPTURE` write to the same file.

---

## 6u. Phase 24: sites that keep data

### Where it is (`oxide-core/src/sitedata/`)

- `<profile>/Site Data/` has `index.db`, which says whose each database is, and one SQLite file for each (`<id>.db`). So one site's data goes by deleting files, and a damaged file costs only one database. The profile's own schema stayed at 9.
- **The browser decides whose it is:** `StorageKey` is made of the page's `principal` and the site at the top, as for cookies and `localStorage`. A renderer names a database only by the name the page gave it. Opaque origins have none; with "Block all cookies" there is none for anybody, nor `localStorage`.
- One thread (`Service`) orders things, four others read and write (`Pool`), 8 ms at a time for each transaction. Nothing of it runs on the window's thread. **No thread waits for a renderer:** the transaction of a page that doesn't read its answers is put off and looked at again every 25 ms. One top-level site has two of the four at most, so there is always one for others.
- **Transactions:** those that write run one after another in a database (SQLite), those that read see a state of their own and wait only for writers of the same stores that came before. Every operation is a savepoint: what fails leaves nothing behind, and the page may go on.
- **Limits:** 1 GiB for a top-level site, 10 GiB in all (then the sites not used for the longest time go), 1 GiB left free on the disk. The log of a database counts too, while it grows and also for what is undone, as a reader can keep it from being written back. What transactions add and what is in the catalogue change in one step (`Growth`), so nobody sees room in between. Operations that wait: 256 MiB for a document, 1 GiB for all.

### Several windows

Every window is a process. `<id>.lock` is shared by all that have a database open and is had alone by who upgrades or deletes it; `<id>.gate` lets one in at a time, so that nobody comes in between. Wishes for another version stand in `index.db` (`asks`); the others are woken, and their pages get `versionchange`. Who can't have the lock lets go of the gate at once, or two windows wait for each other for ever. Whoever opens a database that is open here already needs the gate too: if another window is at it, they come after it.

### Deleting

"Clear browsing data" (all, or by time), clearing on exit, deleting one site's data (new, in the settings under Privacy and sites) and the uninstaller include it. Rows are *doomed* first, so nobody finds them; the files go as soon as nobody has them open, and are tried again, also at the next start. Pages that were using them hear `close`. Other windows are told with `Word::Cleared` and `Word::ClearedSite`.

### In the page (`oxide-js/src/idb.js`, `idb.rs`, `caches.js`)

- `idb.js` has the objects of IndexedDB, for pages and workers alike. Keys become bytes that sort as the keys do; the browser checks them. Values are the structured clone of `messaging.js`, with the bytes of buffers and Blobs beside it.
- **The Cache API** is JavaScript on top of a database of its own kind, which pages can't open: limits, clearing and windows are the same.
- **Handed-over buffers** are moved: the bytes leave the sender (`detached`), and cross between threads without a copy.

### Asking (`oxide-core/src/asks.rs`)

- The page and its workers ask the same way: `FromPage::Ask(client, …)`, `HostMsg::Answer(client, …)`. The answers go straight to the worker's thread, so a busy page doesn't hold its workers up.
- **Responses arrive in parts.** The browser sends 4 MiB ahead at most; the page says what it has used, and the server waits meanwhile. `Content-Encoding` is undone as the bytes come (`oxide-net/src/download.rs`), with the guard against bombs.
- Only so many requests go at a time, but a response that stands still for 2 s (the page doesn't read it, or the server has nothing to say) gives up its place, and isn't kept for the cache any more.
- The script a worker begins with must be of the page's own origin, after every redirect, and JavaScript.
- `bufferedAmount` counts down as the socket really sends.
- Module workers, `import()` in pages and workers without standing still, synchronous XHR in workers.

### Saving a page (`oxide-core/src/downloads/whole.rs`)

What is saved is the page as it is now, with sheets, pictures and the fonts it had loaded in a folder `<name>_files` beside it. **No script comes along,** and the first thing in the file is a policy that lets none run: the file opens in another browser, with that browser's rights for files. The tree comes from a renderer, so names are checked and nothing is written that a parser would read as something else. An SVG picture with scripts in it stays on the web: opened by itself it would be a page.

### Checked

- 1,005 tests, clippy, Rust 1.91, the benches once. Web platform tests: 42,779 of 58,251 pass (36,371 of 50,686 before; IndexedDB, the Cache API, workers, streams and most of `fetch` are new), and no page that was there before passes fewer.
- In the release app, off-screen, light and dark: a web app of its own with IndexedDB, a module worker that loads and keeps data, and the Cache API, over several restarts; its data deleted for one site and on closing, and gone from the disk; all cookies blocked; the page saved, and opened from another place. Excalidraw kept a drawing over a restart and made its three databases. tldraw kept its document, but draws lines only as dots (24-H). MDN's to-do list stops before it opens its database, for want of `Notification` (Phase 25).
- `scrolling-quirks-vs-nonquirks` has two frames that finish in either order, and its results are numbered as they come: the record allows for both.
- Two reviews, and three more afterwards. What they found is fixed or in `NEXT_STEPS.md`.

### Lessons

- **One thread for all sites may wait for none of them.** The first version waited for a slow renderer there, which would have stopped the storage of every site and the end of the program.
- **SQLite writes nothing for bytes that stay the same,** and a folder's listing has old sizes for open files: a test of how the log grows needs other bytes each time, and must ask the file itself.
- **A quota on what a file holds isn't one on what it takes:** SQLite's log grows as long as someone reads.
- **A click posted to the off-screen window** needs a move, a moment, and then move, press and release at once: Windows says that the pointer has left as soon as it can.

---

## 6v. Phase 25: private windows, permissions and passwords

### Private windows
- `oxide --private` is a process of its own (`Loader::private`): cookies, cache, `localStorage` and IndexedDB are in memory, no history, session, updates or logs. Settings start as the profile's and changes count only there. Bookmarks and downloaded files stay on purpose. Two private windows share nothing.
- "Allow" for notifications and the clipboard isn't taken over from the profile, "block" is. Notifications are always refused. The ad blocker's lists are read from the profile and never written (`Filters::reader`).
- Test: `crates/oxide/tests/private_window.rs` looks for traces on the disk. What it can't see to: Windows' page file, Windows' own list of places in file dialogs, and files the user exports.
- The page with all passwords works in a private window as anywhere, and what the user changes there by hand is kept.

### Asking (`oxide-ui/src/questions.rs`, `notices.rs`)
- One question at a time for a page, once per page and power, and only with a fresh click. Closing it is no answer. Frames of another origin are always refused. Answers are kept per site.
- `Shown`: clicks count only once a question has stood in one place for 600 ms (`Ui::settle` takes away a press that began before). The password list and the save question use it too.
- Reading the clipboard takes a fresh click even where it is allowed. `writeText` takes one, and no question.

### The store (`crates/oxide-pass`)
- `Passwords.db` beside the profile. Every entry is one AES-256-GCM box, bound to the store, its number, version, device and "deleted" mark. One random key opens all; it lies in the file locked by one *protector*: DPAPI, or Argon2id (64 MiB, 3 passes) with a main password.
- Setting or removing the main password makes a **new key** and locks all entries anew in one transaction (the plan had said that wouldn't be needed, but then the old key, which the Windows account opens, would still open everything). `secure_delete` and `VACUUM` clear the old rows; the journal's old sectors on the disk aren't overwritten.
- A file that is damaged, or of another account, is never written to. The user can put it aside under another name.
- `Store::reading` and `change` compare the key's number inside the transaction: another window may have changed it.
- Not protected from: a program under the same Windows account (the settings say so), and somebody who can write the file putting back an older copy of a row or the whole file.
- `Keeper` is the one thread that has the passwords. `Keep::prove` asks Windows Hello, then the Windows password, or the main password; good for a minute. Turning that question off takes the proof too, and a file of settings can't do it.

### In pages (`oxide-ui/src/passwords/`)
- `fields.rs` finds the fields in the browser's copy of the page, `mod.rs` decides, `draw.rs` draws, `hub.rs` talks to the thread. The page's process gets `HostMsg::Fill` with the chosen values for the chosen frame, after the page, its navigation, origin and field were looked at again.
- The list opens by itself only where the user clicked or tabbed to (`Passwords::came`). Otherwise a page could focus a field and tell by what the list covers whether there is an entry. That is still possible to some extent after a real click in the field.
- A question is asked only about fields the user typed in (`typed_in`), was given a password for, or had one made for. A page that sets values itself gets none, since the lack of a question would say "known".
- "Signed in" means: something was sent, and the fields are gone or another page came.
- What was asked about is remembered as long as the page stays (`Passwords::done`): a page may only hide its fields, and what is in them would count as typed again.
- With "on the whole site" an entry of another host is offered, but never changed from here.

### Other managers
- `PasswordSource` is the interface; `source.rs` has Oxide's own, `keepassxc.rs` KeePassXC. A new one is one more `Kind`.
- KeePassXC: named pipe, X25519 and XSalsa20-Poly1305. Anybody can make a pipe of that name, so `verify::is_served_by_us` checks that its server runs as the same user and isn't a low-integrity process. The link's key lies in `KeePassXC.link`, locked with DPAPI.
- **Tested only against a stand-in** (`keepassxc::stand_in`, feature `stand-in`), written from the protocol's description. The real program hasn't been tried.
- `csv.rs` reads files by the names of their columns; `write` gives Google's form. Values that begin with `=` aren't changed on the way out: a spreadsheet could run them, but another manager needs them as they are. An entry with several addresses becomes one entry for each origin. What stays behind (secrets of one-time codes, notes past 10,000 characters, lines without a password or a web address) is counted and said before anything comes in, and then the user isn't simply told to delete the file.
- `sync.rs`: `join` and `SyncTarget`. Nothing in the program uses it yet.

### Small fixes
- Fonts (WOFF, WOFF2) are unpacked in the page's process like pictures (`PictureKind::Font`). The TrueType file that comes out is still read in the browser process.
- `updates::hand_over` gives the installer the open handle of the file that was checked. `oxide-pack` stops if a crate has no licence text (`licenses/missing.txt`).
- The ad blocker: `Verdict::Without` for `removeparam`, `:style()` with plain declarations only, and hiding in shadow trees.

### Lessons
- **Less privileged AppContainers don't help with 25-c.** Tried with `PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY`: a page process read the same seven test files in `C:\Windows` and `Program Files` with and without it.
- A text field keeps its text in `UiState::fields`, also after it is no longer drawn. Secret ones are now dropped then: a main password had come back into its field.
- Try pages that hide things as well as pages that remove them. The trial in the real window found that no question came after signing up on a page that hid its form; the tests only knew one that removed it. A `Bench` lays pages out only with `Bench::text`.
- Tests of fields need `PointerDown`/`PointerUp`; a `Click` gives no focus. In the real window a posted key needs about 25 ms between down and up.
- Real-window tests against `http://127.0.0.1` need `privacy.https` off.

### Checked
- 1,094 tests, clippy, Rust 1.91, the benches once.
- Web platform tests: 42,783 of 58,251 pass in one full run with nothing worse; 42,780 in the two after it, which end with an error for `css/css-cascade/all-prop-initial-xml.html` (126 of 129). That page isn't worse than before: it asks for sizes in a frame that may or may not have been laid out by `onload`. On a quiet computer the code from before the phase loses the same way (17 of 18 runs, now 16 of 18); on a busy one it mostly passes. The record now expects only the 126 that always pass, as `--update` does for whatever doesn't pass twice, so the check no longer fails by chance; the cause is open (25-J).
- The release program off-screen, light and dark, with a profile thrown away: a private window, the question for notifications, signing up with a password made by Oxide, keeping it, starting again, filling it in, and changing to KeePassXC (which wasn't there). No password could be read in the files of the profile.

## 6w. Phase 26: modern CSS

### Conditions
- **`@supports`** (`oxide-css/src/supports.rs`) asks the cascade itself: a declaration counts if `style::supports_value` does something with it, a selector if rules with it are applied. So a new property needs nothing extra here. Rules that don't count are dropped by the parser.
- **An honest answer has consequences.** Sites take the way for older browsers where Oxide says no, and what they need for that has to work: Tailwind 4 sets the first values of its variables by `@property`, with a second way only for browsers it knows to lack that. Compare real sites after each change of an answer.
- **`@container`** (`oxide-css/src/container.rs`): `oxide_layout::settled` lays out, asks `Restyler::settle` whether a container has a size that some condition or unit answers otherwise, and lays out again if so. A container's size never depends on what is in it, so each round settles one level more; there is a limit besides. A page that asks for nothing goes round once.
- The UI's layout thread does this for the window. The sizes also go to the broker (`BrokerMsg::Containers`), whose styles go by them from then on, and the page's process does the same in its own forced layouts (`measure.rs`).
- Each style has a link to the containers around its children (`ComputedStyle::containers`), so ordinary inheritance finds what has to be styled again.
- **Layers, scopes, `@import`:** the order of layers is in `LayerOrder`; `IndexedRule` has a rule's layer and how near its scope is. `named()` picks the `@keyframes`, `@counter-style` or `@property` that counts among several of one name.
- **`@property`:** `CustomProperties::registered`. What doesn't inherit is kept apart (`single`), and a child that sets nothing gets a new map only if its parent has some of those.

### Turned boxes
- `oxide-css/src/transform.rs` has `Affine` and what is between two transforms. A box that is only moved or scaled is laid out and painted as before.
- Anything else makes a **space** of its own, like a scroll container (`SpaceKind::Turned`): the places in it are as if it were upright, and the space says where they end up. `Geometry::hit_at_scrolled`, `placed`, `box_of` and the geometry for scripts go through the spaces, so clicks, scrolling, selection, carets, find in page and `getBoundingClientRect` agree.
- The painter draws what is in it into a picture of its own (`Ui::begin_turn`, `Scene`'s groups) and puts that up turned. The picture is drawn anew only when what is in it changed, so an animated `rotate` costs one image per frame.
- Something that has to go between what a turned part shows (a frame, a video) ends the picture and starts another (`Ui::interrupt`, `again`).
- **Not in space:** `rotateX()` and the like are read and do nothing.

### Layout
- **Grid** (`layout/grid.rs`): tracks grow for items over one track first, then for those over two, and so on. A `subgrid` asks for room in the grid around it (`Around`) and is laid out with the tracks that came of it. `Ctx::grid_areas` has where absolutely positioned children go.
- **Columns** (`layout/columns.rs`): everything is laid out as one long column, then cut into pieces that can't be divided, which go to the columns in turn.
- **Counters** (`oxide-layout/src/counters.rs`): one walk through the document, only if some style counts or a list has numbers of its own. `oxide-css/src/counters.rs` writes them.

### Computed values
- `serialize.rs` writes them; `Used` has what only layout knows (size, insets, gaps, tracks). `goes_by_layout()` says which properties need a layout first: asking for one of those makes the page's process lay out, as in other browsers.
- `PROPERTIES` has to stay in alphabetical order: a web test looks.

### Animations
- The time of animations is taken once per task and frame (`motion.rs`), and stands still while a script runs.
- `getAnimations()` gives objects for the browser's own transitions and animations. What a script does with one (pause, seek, cancel, another speed) is sent to the browser (`Control`), which plays it that way.

### Lessons
- `Rng`-driven tests found what thinking didn't: add each new kind of style to the lists in `restyle.rs` and `layout/memo.rs`, and run them with `OXIDE_SEEDS=2500`.
- A web test that got "worse" can be one with more checks than before: the record goes by their numbers. Look at how many pass.
- Take pictures of the old build before starting. Three of five differences in the comparison were the sites' own (YouTube changes its widths from visit to visit, a font came late); running the old build again showed it.

### Checked
- 1,145 tests, clippy, Rust 1.91, the benches once.
- Web platform tests: 59,354 of the 85,640 checks in the pages that are compared pass, with nothing worse. Seven more folders are in the subset. On the pages that were in it before, 44,440 pass; it was 43,089. Nine checks are no longer expected: they had passed only because two values were written the same way (transitions between pictures) or never said `auto` (`min-width` of a box whose `position` is animated, which Oxide does not do). Some pages ask for styles hundreds of times in a row and ran into the time a script gets for forced layouts (`measure.rs`), so how much of them passed depended on the computer, and GitHub's failed. Since 0.3.0 the test program lifts that limit for itself (`oxide_js::measure::unlimited`); the browser never does. Two pages take too long that way: `has-complexity.html` and `update-and-send-events-replacement.html`.
- The release program off-screen, light and dark, on 14 pages before and after: Wikipedia, GitHub, YouTube, MDN, BBC, Guardian, Tailwind, Stripe, Apple, Bootstrap, web.dev, Hacker News, Vercel, CSS-Tricks. Vercel works now, GitHub has its icons and narrow layout, Tailwind fits the window; nothing got worse. In CSS-Tricks' dark theme the big box is black now: it is see-through only for browsers with `border-shape`.
- Speed, old and new build in turn: a frame while scrolling 0.25 ms (0.23), a small change on Wikipedia as before, laying out as before, styling a whole page 5% slower (26-H).

## 6x. Phase 27: a modern installer, and updates by themselves

### The design

**On disk.** Oxide's folder keeps one `oxide.exe` at one address (shortcuts, taskbar pins and Windows' list of browsers point at it), and no program in front of it that every start would have to go through. Beside it:

| What | For |
|---|---|
| `Updates\` | what is being downloaded: a package or a patch, and `….part` |
| `Next\` | the files of the next version, unpacked and checked, with the signed note that names them. The note is written last: with it, the version is ready |
| `Previous\` | the files of the version before (all but its setup program), until the new one has proved itself |
| `trial.txt` | which version is on trial, which one was before it, how often it was started, and the profiles it opened |
| `refused.txt` | a version that didn't start here. It isn't taken by itself again |
| `choices.txt` | how updates come, as chosen while installing. The first start puts it into the settings |
| `running.lock` | held (shared) by every window's process; whoever changes the files holds it alone |

**From one version to the next**
1. A window finds a newer signed note, gets a patch or the package, builds `Next\` in the background at low priority, and compares every file with its hash in the note.
2. **Changing over** needs Oxide closed: as the last window closes, or else at the next start before a window opens. `Next\setup.exe` does it. It reads the note itself, checks its signature and that the version is newer, and opens each file so that nobody else can write, move or delete it. It hashes that open file and renames *it*, by its handle: nothing can be swapped between check and use. `oxide.exe` is last, and is replaced in one step.
3. The new `oxide.exe --self-test` runs before anyone needs it (scripts, database, text). If that fails, the old one is back at once.
4. The first starts are **on trial**. A second program watches (`setup.exe --watch`): if the window's process ends badly, or shows no window within 90 s, the old version comes back and is opened. Three starts that nobody saw succeed count as failure, too (a power cut takes the watcher along).
5. It has **proved itself** 30 s after a window was shown with its profile open. The window's own loop has to notice that: one that hangs proves nothing. Closing it earlier proves nothing either, but doesn't count against it. Then `Previous\`, `trial.txt` and the copies of the profile go. They don't stay longer, as they hold what the user may have deleted since.

**The profile.** Only a database whose format changes needs keeping. While a version is on trial, `oxide_net::schema::migrate` copies a database (`VACUUM INTO`, `<name>.before`) before its first step; without room for the copy it doesn't migrate, and the version fails its trial. Going back puts the copies in place, and only then the old program: so at no moment does an old Oxide meet a new profile. Most updates change no format, copy nothing and lose nothing when they go back. A profile is noted in `trial.txt` before it is opened, and copies left there from an earlier trial go first.

**Power cuts.** Every step can be done again: `trial.txt` is written before the first file moves; a file that has moved already is checked where it is; a return that was begun is written down first and finished before any window opens.

**Two notes.** `OxideUpdate.txt` stays as it is, for 0.1.0 and 0.2.0. Newer copies read `OxideRelease.txt` (`oxide-release 2`): version, channel, package, the hash of every installed file, and patches from earlier versions. It may be signed with the present key or with one in reserve. A note for the early channel says so in what is signed: served in the other's place, it is refused by those who didn't ask for it.

**The setup window** is made of Windows' own controls (buttons, tick boxes, an edit field), so the keyboard and screen readers work as everywhere. They are drawn with Oxide's colours and measures by Direct2D, in software. Oxide's own renderer was measured instead: 8.2 MB for a bare window (3.2 MB packed, and twice in each package), it needs a graphics driver that works, and has nothing for screen readers yet.

### Where it is

| File | What |
|---|---|
| `oxide-setup/src/release.rs` | both notes: written, read, signature first. `VERSION` is this program's (`OXIDE_TRY_VERSION` only for trying out) |
| `package.rs`, `delta.rs` | the package, and patches (bsdiff's steps, packed): read and written in pieces, so that 83 MB never have to be in memory |
| `stage.rs` | `Next\` from a package or a patch. Only the names in `FILES`, each once: a package can't name a path |
| `install.rs` | installing, changing over, going back, removing. `cut()` is where the tests cut the power |
| `trial.rs`, `start.rs` | what is known of a trial, and what the browser does with it: `begin()` before a window, `shown()`, `proved()`, `end()` |
| `window/` | the setup window. `flow.rs` is what it asks and says, without a window |
| `metered.rs` | whether the connection costs by use, as Windows knows it |
| `oxide-core/src/updates.rs` | looking, downloading, `Wishes` (the settings), `State` (what the bar says) |
| `oxide-net/src/schema.rs` | `keep_copies()`, `failed_on_trial()` |
| `oxide-ui/src/updates.rs` | the bar: when it says something, and what |
| `release/try.ps1` | the whole way with two real builds |

- **Quiet by default.** With *by themselves*, the bar says nothing until a version has waited for three days (for those who never close Oxide). After the first start that worked, it says once which version this is.
- **Getting it** is slow on purpose: 2 MB a second at most, unpacked by a thread with Windows' background priority, in one window at a time (`getting.lock`), 45 s after the start at the earliest. Asked for by hand, it goes at full speed.
- **On trial nothing new is got:** there is only one version to go back to.
- **Turning updates off** (*never*) throws away one that waits. Who had turned them off before 0.3.0 (`updates.auto`) has *never* now; the old key is kept in step, so that an older version still understands it.
- **An older version can't be installed** over a newer one, by hand either. Going back is only for what was just replaced.
- **What the setup program ends with:** 0, 1 (failed), 2 (Oxide is open), 3 (the user said no). `winget` knows the last two.
- **`--root <folder>`** puts everything there, under *Oxide (trial)* in the registry. One trial at a time: they share a lock.

- **Only what was chosen counts:** `choices.txt` is written if the user picked something while installing. What the window only showed must not turn on again what an old profile has turned off.

### Lessons
- An update that is only tested piece by piece isn't tested. The first trial with two real builds found what 40 tests hadn't: as Oxide comes, every address is asked over HTTPS only, the server of the trial too, and the tests had used another mode. Now the updater has a rule of its own: HTTPS on every hop whatever is set, and plain only on this computer.
- A program can't remove the folder it runs from: `setup.exe` in `Next\` stays until the next version is made ready, or a file at a time goes.
- A form of a file that an old version reads can never change. So the new note has a name of its own.

### Checked
- 1,175 tests, clippy, Rust 1.91, the benches once. `crates/oxide-setup/tests/whole_way.rs` drives the setup program itself: installing, an update as 0.1.0 and 0.2.0 ask for it, one that fails its self-test, one that ends badly, an unsigned one, going back, removing. The tests of `install.rs` stop after every single step, as a power cut would, and go on from there.
- Web platform tests: nothing that passed stopped. This run counted 59,088 of 85,640, 1,192 more than Phase 26 wrote down. Nothing in this phase touches pages: it is as with the pages under §6w that depend on how fast the computer is.
- **The whole way with two real builds** (`release/try.ps1`, off-screen, in a folder of its own), beginning with 0.2.0's setup program: the update was found 45 s after the start, only the patch was downloaded, the new version was in place at once after the window was closed, proved itself 30 s later and kept the tabs. Ended by force in its first seconds, the one before was back and open within a second.
- **Not tried:** a person with a screen reader (the names and roles were read by UI Automation), a real metered connection, a real full disk or power cut (27-B, 27-E).

| Measured | |
|---|---|
| Start, until the profile is open (16 times each, in turn) | 25.4 ms installed, 25.3 ms not installed, 25.0 ms before the phase |
| Making a version ready from a patch | 0.3 s in the background, no more memory than before (at a glance every quarter of a second) |
| Package | 36.3 MB (it was 35.6) |
| Setup program | 2.28 MB (it was 1.84) |
| Patch between two builds of the same code | 81 KB |
| Patch across this whole phase | 3.3 MB |

---

## 6y. Phase 28: faster starts, less memory

### The design

**The snapshot (28-1).** Every page and worker ran 630 KB of Oxide's own scripts before its first line: about 14 ms on a quiet computer, 24 ms on a busy one (7–10 ms in Phase 11, when there were fewer web APIs).
- `oxide-js/build.rs` runs these scripts once, while Oxide is built, and keeps the heap they leave: one context for pages, one for workers. It uses the very V8 library the program links, so the two always fit. The snapshot (2.2 MB) is part of `oxide.exe`: no file that could be missing, old or swapped, nothing new for installed copies, and Windows shares its memory between all page processes.
- While it is made there is no page. So Oxide's scripts may ask the natives nothing as they load: what depends on the page is done in `__oxide_begin()`, which runs in each new realm. A native that is called too early fails the build.
- Natives are in the snapshot by their place in `natives.txt`. If that list, the version of V8 or its flags don't match, the scripts are run as before.

**Compiled scripts are kept (28-1).** V8 believes what is in its code cache: whoever can write there runs what they like. A page's process may be taken over by the page, so it never writes, and is never asked.
- The browser gives a script's text, as it came from the network, to a **process of its own** that only compiles (`oxide --compile`): the same sandbox as a page's, one script, then it ends. It does so 4 s after the script came, so that the page has loaded by then. A script that breaks the compiler gets no further than its own entry.
- An entry belongs to the exact text (SHA-256), whether it is a module, the site at the top (like cookies, so that no site can measure what another one had loaded), Oxide's version, V8's version and flags. A SHA-256 over the code is checked before use, and V8 checks version, flags and length again. What doesn't fit is compiled as before.
- It is kept as rows of the HTTP cache (`Cache/http.db`), under keys no address can have, up to 96 MB: "clear data" and older versions of Oxide treat them like any other entry, without a new file or format. Only scripts from 24 KB to 16 MB that may be cached themselves. Private windows keep none.

**HTTP/3 (28-2).** `quinn` and `h3`, with the certificate checks and roots of the other connections.
- A server is asked over it only after it said so (`Alt-Svc`) over a connection that was checked, for the same host and port, at the address that said it: a page can't send Oxide anywhere this way. Offers are in memory only.
- It goes in where a request that already passed the blocker, the HTTPS rule, cookies and the cache is sent, so all of these hold.
- The connection is opened **beside** the ordinary one, and requests move to it once it stands. So a network that lets no UDP through costs nothing: nobody waits. Only where one stood before does a new one get 150 ms. One that dies on the way is given up after 3 s without an answer, and requests that may be sent twice go over TCP again. A host where it failed is left alone for 5 minutes to an hour; after four such hosts it is taken for blocked everywhere.
- Closed after 60 s without use.

**Ahead of time (28-2).** `preconnect`, `dns-prefetch`, `preload` and `modulepreload` in the page's own HTML, seen by the browser: with the same rules (addresses, blocker, cookies, partitions) as a request the page makes, so a site learns no more from them than from an `<img>`. At most 8 connections and 24 files for a page. Scripts are fetched beside the style sheets now, not after them.

**Memory (28-3).** Measured first. The most was in the browser's process and had little to do with pages:
- **Graphics memory** was taken in blocks of 64 to 256 MB. Small blocks (`MemoryHints::MemoryUsage`) are 175 MB less, for each window.
- **The heap** (mimalloc) took whole pages of 64 KB and more at once, used or not. Now it takes memory as it fills (`thrifty_heap()` in `main.rs`; the option is asked for by its number, and a test checks that it is still the one meant): 50 to 120 MB less.
- **Kept twice:** a page's first document, styles and scripts stayed with its broker for as long as the page was open, and the HTTP cache held bodies in memory that were on the disk as well. Bodies over 128 KB are on the disk only, where there is one.

### The small fixes
- **28-a, sleep.** Tabs in other workspaces slept already: the clock looks at all of them. New is doing it by hand (*Put to Sleep* in a tab's menu, a command, a shortcut of one's own). `Browser::can_sleep` says which tabs may.
- **28-b, calm.** An endless animation of something up to 96 px moves 30 times a second, one that turns or moves 60 times (`calmly()` in `oxide-css/src/animate.rs`). *Look → Motion → Draw little endless animations less often* turns it off.
- **28-c, forced layouts** measure with the widths of the page's own fonts (`FontWidths`: Latin letters, up to 64 fonts), which the browser tells the page's process. The fonts themselves stay out of it. Canvas `measureText` still estimates.
- **28-d, small changes.** Two styles that are the same one aren't compared any more, and anonymous boxes share theirs.
- **28-e, the cache** keeps an answer for each kind of request (`Vary`): the newest under the address, the others under keys of their own, which older versions never ask for. Answers to CORS questions are kept for as long as the server says, two hours at most (5 s if it says nothing), for the site at the top, the origin, the address and with or without cookies; in memory (`preflight.rs`).
- **28-f, `zstd`:** `ruzstd` decodes it, in Rust. The usual library is C, and what comes from the network is decoded in the browser's process. A body may refer back 8 MB at most, as RFC 9659 says.
- **28-h, moving parts:** up to four that don't overlap keep their picture, each its own way (`damage.rs`).

### New crates

| Crate | Licence | Why |
|---|---|---|
| `quinn`, `h3`, `h3-quinn` | MIT / Apache-2.0, MIT | HTTP/3, on the `rustls` that is there already |
| `ruzstd` | MIT | `zstd` in Rust |

### Lessons
- What a page seems to cost may be the graphics driver's. Half of what Phase 28 gave back was neither page nor picture, but room in blocks nobody used.
- A page of 10 MB of scripts says little about small savings: YouTube's visits differ by more than a second from one to the next. The compiling of each script, which the log shows, says it at once.
- `slow script … kept=true` in the log is the way to see whether kept code was used.

### Measured

Oxide 0.3.1 against the end of the phase, in turn, on the same evening. Phase 29 was being built on the same computer during some of it.

| | 0.3.1 | Now |
|---|---|---|
| A page's scripts are ready (30 times, three runs) | 14.6, 14.6, 14.1 ms | 2.9, 2.9, 3.2 ms |
| The same, for the first page of a process | 24.6, 19.7, 21.5 ms | 8.1, 6.1, 6.0 ms |
| A new page process | 33.1, 31.5, 31.0 ms | 18.5, 19.0, 19.0 ms |
| A worker | 39.0, 39.0, 38.5 ms | 21.0, 23.0, 20.9 ms |
| YouTube's main script (9.6 MB) on a second visit: compiled in | 229, 179 ms | 55, 50 ms |
| … and run in | 268, 213 ms | 173, 175 ms |
| Memory of a window with example.com (private, two runs) | 505, 523 MB | 277, 282 MB |
| … Hacker News | 547, 550 MB | 314, 312 MB |
| … Wikipedia | 1,019, 978 MB | 659, 645 MB |
| … YouTube's results | 1,294, 1,282 MB | 972, 960 MB |
| Wikipedia at rest, with its dot | 18.1% of a core | 8.0% |
| A small change on Wikipedia, laid out in (median of six kinds, two runs) | 10.9, 9.3 ms | 7.2, 5.9 ms |
| Scrolling Wikipedia, a frame (median; 99%) | 0.33, 0.28 ms; 0.64, 0.87 | 0.30, 0.29 ms; 0.63, 0.73 |
| Three lists that scroll at once: painted again | 61% of the window | 10% |
| Browser start, until the first picture (median) | 0.92 s | 0.87 s |
| `oxide.exe` / packed | 83.1 / 32.7 MB | 87.2 / 33.9 MB |

- **A visit to YouTube as a whole** got faster by less than it varies: all results after 2.3–2.7 s before and 2.7 s now in one series, 2.8–4.6 s and 2.9–5.7 s in another. An earlier series on a quiet computer had 2.49/2.54/2.59 s before and 2.23/2.40/2.57 s after. Its network is what takes the time.
- **A page that uses kept code** takes 40–60 MB more at its peak: the code comes whole, where V8 would have compiled only what runs.
- **HTTP/3:** 28 of 69 files on YouTube came over it, 46 of 48 on Cloudflare's site. Wikipedia offers none.
- **Three lists at once** take the same time on this graphics card (0.4 ms); it should matter on slower ones, which weren't tried.

### Checked
- 1,205 tests, clippy, Rust 1.91, the benches once. Among them: kept code that was changed, cut short, or made for another text or version; a compile process that isn't confined; a snapshot of something else, and starts without one; servers over HTTP/3 that go silent, that no UDP gets through to, or that have a wrong certificate; `zstd` that is broken, cut short, asks for 2 GB of window or grows without end.
- Web platform tests: 59,625 of 85,640 subtests, 271 more than before, and nothing that passed stopped. The list of expectations wasn't changed: some depend on how fast the computer is.
- **Blocked UDP** was tried with servers on this computer that refuse it and that swallow it, not on a real network that does.

---

## 6z. Phase 29: overall internet compatibility

Fifty known sites were put beside Edge, before and after. Repairs are for what the web asks, never for one site: no names of sites in the code, no other user agent, no way around checks for bots. (Phase 28, §6y, was done at the same time on a branch of its own.)

| | Right | Small faults | Broken |
|---|---|---|---|
| Before (`0129043`) | 5 | 26 | 19 |
| After | 30 | 19 | 1 |

### Comparing (`crates/oxide-sites`)

- `cargo run --release -p oxide-sites` opens the sites of `sites.txt` in Edge and in Oxide at 1280 × 800, takes pictures at 0, 1600 and 4000 px and writes `target/sites/index.html` with Edge on the left. Names as arguments take some sites; `name=address` any other page. Local pages work too, which is the quickest way to try one rule.
- `marks.txt` holds the marks, given by looking at the pictures. Pictures and pages of others stay out of the repository.
- Edge must run `--inprivate`: with only an empty profile it signs in with the account of Windows by itself.
- Oxide runs with `OXIDE_CAPTURE`, a profile of its own and the ad blocker off, as Edge has none.
- "Looks Wrong Here" in a page's menu (`looks_wrong.rs`) keeps picture, page and sizes under `Oxide looks wrong` in the downloads folder. Nothing is sent.

### What was wrong, by how many sites it touched

| Cause | Where it is now |
|---|---|
| Web fonts: weights, characters missing in a font, names, WOFF2 with packed tables | `oxide-gfx/faces.rs` picks a font for each character as CSS says; `oxide-core/woff2.rs` replaces `woff2-patched` |
| Line heights, line breaking, what is out of flow within a line | `layout/lines.rs` |
| Flex and grid: basis, largest and least sizes, baselines, order, tracks | `layout/flex.rs` (new), `layout/grid.rs` |
| Signs: SVG in pages, `::before` with pictures, masks, `currentcolor` | `oxide-core/svg.rs`, `style/svg.rs`, `oxide-html/svg_names.rs` |
| Order of scripts, a picture's `load` reaching the window (this hung Reddit, Globo and Netflix), orders for pictures and scrolling that got lost | `renderer.rs`, `prelude.js` |
| Shadow trees: slots, `::part()`, rules that got out | `shadow.rs`, `selector.rs` |
| Nesting, dotted and dashed lines, conic gradients, text filled with a background, `filter`, `clip-path`, `backdrop-filter`, blending, turning in space | `look.rs`, `transform.rs`, `oxide-ui/lines.rs`, `gradient.rs`, `image.wgsl` |
| Servers that give pictures only to their own pages | `oxide-net/referrer.rs` |
| Tables: collapsed borders, shares of columns | `collapse.rs` |
| Boxes measured by scripts before they were laid out again (CNN's menu never came to an end) | `oxide-js/measure.rs` |

### Things to know

- **A box a script measures** (`bring_up_to_date`) is laid out again if something in it changed. If the change was elsewhere, only while a small share of the time went into it. After 16 old answers in a row one layout is let through, and then after twice as many: loops that wait for a size come to an end.
- **`style.setProperty`** leaves what was there when a script sets something the property doesn't know.
- **Colours** in gradients are mixed where they are told to. Computed styles still give `rgb()` for `oklch()`, `lab()` and `color-mix()`.
- **`-webkit-fill-available` and `stretch`** count for widths. As heights they are `auto`.
- **`Referer`** is sent with what a page loads, by its policy. Going to another page in a tab sends none, and `document.referrer` stays empty.
- **The user agent says Oxide.** Google, Spotify, Instagram and Facebook choose simpler pages or other style sheets by it, and Bradesco's server refuses its pictures because of the web address in it. Nothing was done about that: it is a decision, not a repair.

### Put together with Phase 28

Both phases began at `0129043` and changed the same files. What came of it:

- **Measuring in the page's process.** `FontWidths` (28) also carry a font's `lines`, so a script's own layout has the same line heights as the browser's (29). `PageMeasurer` notes them as it lays out. If a page's fonts change (`TextSystem::scope`), what was known of it is forgotten.
- **Fonts are waited for.** `document.fonts.load()` and `ready` used to resolve once the page's own request was through, which said nothing about the browser's. Now `Geometry::fonts_coming` says whether `FontStore` still expects some, and `fontsThere()` in `prelude.js` waits for a layout of the present document without any. It gives up after two seconds, for pages that nobody looks at. One that can't be had counts as come.
- **Which `@font-face` counts** follows the cascade: `oxide_css::style::font_faces` gives those that apply, by layer and order, and `FontStore::all` goes by what the page declares now. This was the web test that failed one time in six (`layer-cssom-order-reverse`).
- **A silent connection** is tried again over HTTP/3, too, and an answer that breaks off is asked for once more if that is safe.
- **HTTP/3 that only seems to work.** `www.ikea.com` offers HTTP/3 and then answers every request for a style sheet or script over it with `400`, whatever its headers, so the page stood there bare. A safe request that gets 400 or 421 that way is asked again over TCP; if the answer is another one there, the host isn't asked over HTTP/3 for an hour (`Http3::refuses`). No test of either phase could show this: only the pictures did.
- **A new connection that is reset** (seen with gov.br, now and then) used to show "Network error" at once. What changes nothing is now asked for once more after a quarter of a second (`RESET_PAUSE`).
- **Six requests at once** for a server that speaks HTTP/1.1, as in other browsers (`lanes.rs`). Oxide used to open a connection for each file, 45 for gov.br, whose firewall then dropped some without a word: the page waited for up to 30 seconds, or was refused. Time in the queue doesn't count towards a request's timeout. What is taken bit by bit (videos, downloads, streams) leaves its place once the answer begins, so it holds up nobody. A server nobody has spoken to yet isn't limited, as it may speak HTTP/2.
- **Windows above a frame** are one object each. In a frame of another site `parent` and `top` were always two, also where they are the same window, so `parent !== top`. Scripts for consent and ads climb from `parent` to `parent` until they are at `top`, and never got there: they kept a core busy until the watchdog ended them. A page now knows how deep it is (`Page::depth`), and `prelude.js` makes the chain of windows from it (`above`).
- **`Referer`** goes with early requests by the page's policy. A `preload` of a picture with a `referrerpolicy` of its own is left alone.
- **Speed.** Every kind of pseudo-element used to go through all rules again to make its index, and Phase 29 had made six of three: they are made in one go now (`Indexing`). The layouts kept for a box take room for one, not four. On the bench page styling is 5 to 8 % slower than in Phase 28 alone, layout 10 to 20 %.
- **Checked together:** 1,321 tests, 61,824 of 87,744 web checks (287 more than Phase 29 alone, and nothing that passed stopped); the test above 50 times out of 50.
- **`natives.txt`** must have the natives in the order of the tables. If the snapshot test fails after a merge, it prints the right list.

### Lessons

- **Look at pictures before anything else.** Nearly every cause was found by cutting a page down until the fault was alone, not by reading the code.
- **Ten seconds are part of the comparison.** Several small faults left are only things that come later than in Edge.
- **Compare a page with itself first.** Sites change from one minute to the next, and show different things to different visitors.

### Checked

All of it on the last commit of the phase that changes code (`c2601f5`), on Windows:

- Format, clippy without a warning, 1,287 tests, `cargo +1.91 check --workspace --all-targets`, the benches once.
- Web platform tests: 61,537 of the 87,744 checks in the pages that are compared pass (59,354 of 85,640 before). `css/css-nesting` is new in the subset. **65 pages pass fewer or other checks than before and were recorded so.** Most passed for a wrong reason: `style.setProperty()` kept any nonsense, so a test that sets a value and reads it back passed without Oxide knowing the value, and turning in space did nothing. Others (`position-absolute-in-inline*`) count on the width of a test font while a script measures, which is estimated here; Phase 28 measures with the page's fonts. Real losses that are left: 29-K in [NEXT_STEPS.md](NEXT_STEPS.md).
- All fifty sites were photographed again with the last code. Nothing got worse, but three marks had been too kind: Amazon, NPR and Samsung have small faults (29-L), which the pictures from before show too. So 30 are right, not 33 as an earlier commit says.

**Speed**, beside the commit the phase began with, both built the same way:

| | Layout, again | Styling |
|---|---|---|
| Rust docs, `Vec` (6,617 boxes) | 45.6 → 46.5 ms | 15.6 → 18.3 ms |
| Wikipedia, Rust (1,929 boxes) | 16.0 → 17.8 ms | 10.7 → 12.6 ms |
| Hacker News | 0.70 → 0.77 ms | 1.7 → 2.1 ms |
| Bench page, large | 39.9 → 46.4 ms | 205 → 214 ms |
| Bench page, small | 1.02 → 1.28 ms | 1.22 → 1.35 ms |

It is still slower than before, more so on the bench pages, where measuring text costs nothing. At first it was much worse (the `Vec` page took 72 ms in the first comparison, made with a quicker kind of build): the features of a font were put together for every word. A `ComputedStyle` has grown from 1,240 to 1,328 bytes, and it is copied for every element (29-J). `Fragment`, `Item` and `Piece` in layout are moved about by the ten thousand as well: put what is rare in a `Box`.

**A comparison of speed needs the same build on both sides.** Without link-time optimization the same code is about a quarter slower. To look for the cause, call `oxide_core::sampler::start_if_requested()` before a loop of `layout_document` and set `OXIDE_SAMPLE`.


## 6aa. Phase 30: fast and steady (first part)

### Styling (30-1)

- `oxide-css/src/usual.rs`: `Usual<T>` holds what few elements set, shared with its usual value until something writes another. `ComputedStyle` keeps those fields in `Rare`, reached through `Deref`, and went from 1328 to 616 bytes. Write to such a field only where the value differs (`put!` and `set!` in `style.rs`): any write makes the element's own copy. `what_few_set_is_not_copied_for_the_rest` and `a_style_stays_small` hold this.
- `Fragment` got the same (`FragmentRare`): under 320 bytes instead of 488. A write to one of those fields makes the box its own copy, so write only what isn't there (`put!` in `layout.rs`). `Item` and `Piece` were left.
- Against the end of Phase 29 (criterion, `--save-baseline`, 2026-12-31): styling 4% (large) to 9% faster, layout 3% to 14%, relayout 3% to 10%, hover 2% faster on the small page and 2% slower on the large one.

### Pages that come late (30-2)

- A page's first picture waits for style sheets and for classic scripts in `<head>` without `defer`. The others come through `Page::coming` and `HostMsg::PageScript`, and each document runs them in order from its queue (`renderer.rs`, `run_ready`). All of them are marked as started at once, so a page that moves one doesn't run it early; one loaded on its own can't `document.write`. A `Page` can be run once: whoever needs all scripts first calls `all_scripts`.
- A request a server is silent about is sent again on a new connection (`oxide-net/src/second.rs`): 2.5 s without body bytes, or 4 s without headers for style sheets and scripts. One per request, two per server, no lane. A page's second answer counts at once only if it is surely the same page (same strong ETag, or same length and beginning); otherwise it is kept for when the first stays silent for 10 s more. **Not covered:** what is fetched ahead (`preload`) and module scripts.
- `cargo run --release -p oxide-sites -- --times 5 <name>...` says how long until a page is there, Edge and Oxide in turn. Three runs each on 2026-12-31, old build and new on a quiet machine, medians in seconds, Edge / Oxide: UOL 4.6 / 5.6 and then 2.0 / 5.2; Terra 4.6 / 7.6 and 0.6 / 8.1; Estadão 16.6 / 19.4 and 2.6 / 17.1; Globo 6.8 / 7.1 and 19.6 / 6.6. Edge's own figure swings by up to 15 s from run to run (ads, video), so **no difference between the old and the new build can be told from this, and "within 2 s of Edge" is **not met on UOL and Terra**.** On UOL, Edge's pictures never load there, and what changes last in Oxide is a weather box Edge doesn't show; Oxide lacks the lead video box and the top ad, a fault of its own. Estadão's scripts in `<head>` arrive within 30 ms: what keeps it late comes after the first picture.

### Links of other programs (30-b)

- `oxide-core/src/external.rs` says which addresses another program may open (never what Oxide opens or fetches itself, nor `file`, `ms-*`, `search-ms` and the like; 2,048 characters at most, escaped), who opens them and how (`ShellExecuteW`, never a command line). Under `OXIDE_CAPTURE` nothing is started: the address is written beside the picture.
- The broker sends a page's `Navigate`, `window.open` and `window.location` of such an address as `LoadEvent::External`; the page hears nothing back. The window asks every time (`questions.rs`, `What::Link`): a page only right after a click in it or in a frame of its origin; what the user types or chooses needs none. Typed text counts only as `mailto:`, `tel:`, or a `://` address that a program is registered for.

### Where windows were (30-c)

- Profile **v10**: `windows.place` (`x y w h maximized`, physical pixels, of the window when it isn't maximized; anything odd reads as none). `begin` gives a window that comes back its own, a further one a step beside the one used last. `onto_screen` runs after it, so no screen that is gone keeps a window. Private and captured windows neither read nor write it. A window that another one brings back is maximized when the user gets to it, so that it doesn't come to the front.
- **An older Oxide can't open a v10 profile** (the user accepted that). Not tried by hand: two screens with different scales, and maximize/close/open/restore in a real window.

### Clearing while the window goes on (30-f)

- Measured first (release, this SSD): removing 200,000 visits blocks for 0.5 s, emptying a full 500 MB cache for 0.27 s, importing 20,000 bookmarks for 23 ms. So only the first two left the window's thread; the import, deleting a day or single entries, cookies and `localStorage` stay on it.
- `Profile::apart` runs on a thread `oxide-profile` with a connection of its own. History goes in steps of 1,000 visits, each a transaction: 3.2 s for 200,000, and a write of another connection waits 30 ms at most. What is visited meanwhile stays (the steps stop at the moment of the order).
- The order is noted in `stamps` (`clear since`, `clear until`): a browser that ends first finishes at its next start. Closing the window waits for the thread. Clearing on exit does it all at once, as before.
- Not measured: frames of a real window while it runs, and a second window saving its session meanwhile (stood in for by a second connection writing).

### Tabs to another window (30-d)

- A group is dragged as a whole (`Dragged`, `move_group`, `move_group_to_workspace`), never into another group or the pinned tabs.
- By menu ("Move to New Window", "Move to Other Window": the one used last) or by letting go outside the window: over another window of the profile they go there, else into a new one (`under_pointer`: `WindowFromPoint`).
- The tabs are written as the session of a window that doesn't run (`park`), and the other window gets the word `tabs` with its number. It reads and deletes them in the transaction that takes the word; only then they are closed here. Not taken in 1 s: the rows go and the tabs stay. A new window starts with that number; its row is left alone for a minute until it has begun, and goes if it cannot be started.
- Pages load again there: what was typed into them is lost. Pinned tabs and a window's only tab stay. Private windows neither send nor receive (they have no profile).
- **Not tried by hand:** dragging between two real windows and two screens.

### Sending only what changed (28-A): tried, left out

- Today a change on a long Wikipedia article (4,575 nodes, 509 KiB as bytes, `examples/changes.rs`) costs about 1 ms of copying: to bytes 0.25, back 0.59, checking 0.06, comparing 0.09.
- The design's first step, the document's nodes in shared pieces, was built and measured: with pieces of 64 or of 256 nodes, styling the large bench page is **21% slower** (small page 2%), and layout up to 22% with 64. The plan's limit was 1%, so it was taken out again: it would cost every page more than it saves on a change.
- What could be tried instead: patches built from a list of changed nodes, the arena staying as it is. That list is what the design was to avoid, as one forgotten write makes a wrong picture.

### Early hints (28-C)

- A page's own `Link` header (`preload`, `modulepreload`, `preconnect`, `dns-prefetch`) is followed as soon as the headers are there, before the body (`ahead.rs`, `of_header`), with the document's `<link>`s to the same limits together. Not for frames.
- **Not done:** `103 Early Hints`. Over HTTP/2 hyper gives them to nobody, and most servers send them that way; over HTTP/1.1 and HTTP/3 they could be read.

### Phase 28's leftovers (28-B, 28-E)

- **28-E:** a part that scrolls wholly inside another one is cut out of it, and both move their own pixels (eight pieces at most, `damage.rs`). Parts that overlap otherwise are still painted again.
- **28-B:** kept code is opened without a second copy. **Not done:** the two smaller copies (`Blob::visit_bytes`, the start of `ipc::frame`), and letting go of the second window picture while nothing scrolls (about 8 MB at 1920x1080). The browser's memory with one YouTube video (measured later, release build, private bytes): 268 MB with a new tab, about 520 to 550 MB while it plays (plus about 440 to 500 MB for the page), 446 MB twenty seconds after the tab is closed. With fourteen tabs and a long video it reached 1.5 GB. What holds it was not looked for. The same video's page is there (top of the page, `--times 3`) after 3.6 s in Oxide and 1.7 s in Edge (28-F).

### What still comes late (30-2)

- **Terra:** the last thing to appear is a video player's still picture; its script is first asked for at about 7 s, after some hundred advertising requests. Edge's player plays, so the measure (`times.rs` leaves out what changes in the last seconds) doesn't count it there.
- **Estadão:** the last thing is `assets.estadao.com.br/modal/modal-lgpd.html`, which the page asks for at about 19 s and the server answers with 403. Edge gets it too, at about 17 s; `times.rs` leaves it out when it lands in Edge's last seconds, so the measured gap swings (Edge 3.6 to 17.1 s, Oxide 19.3 to 19.8 s). Apart from it, Oxide is shown a subscription pop-up that Edge is not (why was not found). Nothing was fixed for 30-2 after the first part.

### Orders for a captured window, and the task list (30-3)

- `capture.rs` takes `move`, `click`, `down`, `up`, `drag`, `type`, `key` and `wait`; they go through the same functions as real input. A captured window is silent, opens no file or folder and asks Windows for nothing.
- [docs/tasks.md](docs/tasks.md) is filled with them. Seen there and not looked into: OpenStreetMap's map stays blank behind the route, typing very fast into a spreadsheet lost the first character, dragging over Stack Overflow's code selected the left column, and a live MP3 stream never starts, and `Ctrl+B` in an editor goes to Oxide's sidebar.

### A slow computer (30-j, a stand-in only)

Two cores (`start /affinity 3`) beside all, this computer, medians in ms: a page's runtime 2.9 / 3.9, a page in its own process 18.5 / 22.0, a worker 22.0 / 24.5; a scrolled frame 0.25 / 0.28 to 0.32. Neither a slow processor nor a simple graphics card: the row goes on to 41-e.

### Facts for the name (30-h, for the user to decide)

- The user keeps the name Oxide and chose `https://oxide.techtini.dev` as the address requests carry (scripts see no address). The site doesn't answer yet.
- **Bradesco, checked with the new address (2026-12-31): the server now refuses the whole page** ("Access Denied", two loads out of two); with the old address the same day it gave the page without its pictures. The new code with the old address got the page, so **the address is the cause**; what in it the server dislikes isn't known.
- An address with `+` is what crawlers write, which Bradesco's server refused already (Phase 29). Google, Spotify, Instagram and Facebook send simpler pages to a name they don't know.
- Choices: keep it; leave the address out of the user agent (likely repairs Bradesco, not tried); or the usual `Chrome/<n> ... Oxide/<version>` form, as Edge does, which needs the rule "never spoof the user agent" looked at again.

### Small

- Ctrl+Shift+T brings back what was closed (`oxide-core/src/closed.rs`), in memory only. A reopened tab, like a duplicated one, loses "may not save files" (`oxide-ui/src/clicks.rs`, `never`).
- "Go there" in the settings search scrolls to the setting. `navigator.userAgent` names the version Oxide has.

## 7. Icon assets & icon rendering

### 7.1 Asset inventory (`assets/icon/`)

| File | Format | Canvas / declared size | Contents |
|---|---|---|---|
| `oxide-icon.svg` | SVG 1.1 (4,490 B) | `viewBox 0 0 1024 1024`, 1024×1024 | **App icon.** Dark titanium "chassis": rounded square at x=32, rx=228, vertical gradient `#1C1D21→#0F1013`, radial glow, rim highlight. The copper "Oxide" mark sits on it with a `feDropShadow`. |
| `oxide-mark.svg` | SVG (2,043 B) | `viewBox 0 0 512 512`, 512×512 | **Mark only**, with no chassis or shadow: the same geometry scaled 0.8 (outer diameter 473.6). |
| `oxide-favicon.svg` | SVG (748 B) | `viewBox 0 0 512 512`, declared 16×16 | **Small-size variant** for 16–24 px (tabs, favicons, menu bars). Recut for legibility: channel 64, inner r 136, scale 0.84, flat two-tone fills (`#E07A52` top, `#A3441F` bottom), no chamfer or highlights. |
| `preview.html` | HTML (7,911 B) | — | Standalone preview page: dark and light sections plus a simulated dock. It uses `oxide-favicon.svg` as its own `<link rel=icon>`. |

**Mark geometry** (documented in the SVG comments):
- Centre 512,512; outer R 296; face R 176; inner r 152.
- A 32-unit horizontal "cut channel" splits it into two half-rings.
- The whole mark is rotated −45° (the channel runs bottom-left to top-right).
- Key light from the top-left.

**Copper palette:**
- lit `#E8835C → #D96B43 → #B54E2A`
- shadow `#9A3F20 → #6E2914`
- chamfers `#8A381C`/`#C85C36`
- bevel `#F4A98B`

The middle stop `#D96B43` equals `tokens::ACCENT_COPPER`.

**Naming:** `oxide-<role>.svg` with roles `icon` (full app icon), `mark` (logo glyph) and `favicon` (small-size cut). There are no PNG, ICO, ICNS, SDF or atlas files.

### 7.2 Loading & rendering pipeline: current state (wired up)

- **`crates/oxide-ui/src/brand.rs`:**
  - Embeds the three SVGs with `include_bytes!`, via `enum Brand { Icon, Mark, Favicon }`.
  - `Brand::mark_for(size)` picks the favicon cut at 24 px and below.
  - `raster(brand, px)` caches rasters per thread, keyed by `(brand, px)`. It uses `oxide_core::image::own_svg(svg, px)`, for Oxide's own SVGs only.
  - `draw(ui, brand, rect, opacity)` rasterises at 3× the logical size, bucketed to powers of two (32–1024), and fits the image with its aspect preserved.
  - `window_icon()` produces a 256 px straight-alpha `winit::window::Icon`.
- **Window and taskbar:** `App::create_window` calls `.with_window_icon(brand::window_icon())`.
- **Windows `.exe` icon** (`crates/oxide/build.rs`):
  - Rasterises the SVGs with resvg at 16/20/24 (favicon cut) and 32/40/48/64/256 px (full icon).
  - Writes `oxide.ico` with `image`'s `IcoEncoder` and embeds it with `winresource`.
  - A missing resource compiler only produces a build warning.
- **In-app surfaces:**
  - The new-tab page shows a 56 px mark above "Oxide".
  - The about page puts the mark beside the display title; its text was updated for Phase 4.
  - Internal-page favicons in the sidebar and tab strip use `oxide://newtab` and `oxide://about` (`chrome.rs::favicon`).
  - `oxide://tokens` keeps its `Layers` stroke icon.
- **Test:** `brand::tests::brand_assets_rasterise` checks that each asset parses and draws opaque pixels, and that the window icon builds.
- **Not done:** macOS bundle icons (`.icns`) and Linux desktop files.

### 7.3 Design-system integration: UI icons vs brand assets

- **UI/chrome icons are not files.**
  - They are vector strokes defined in code in `crates/oxide-ui/src/icons.rs`: the `enum Icon` has 32 variants, including the 4 caption-button glyphs.
  - `Icon::ALL` lists the 28 general icons and `Icon::name()` gives kebab-case names.
  - Geometry is authored on a 24-unit grid (`strokes()`, built with the `Pen` helper: line/closed/arc/ellipse_arc/rrect/rays/dot).
  - Geometry is cached per thread and drawn as SDF capsule `Quad::segment`s via `icons::draw()`.
  - A test keeps all points inside 1..23.
- **Tokens** (`Iconography`):
  - `size` 16, `small` 12
  - `stroke` 1.5 px (scaled with size, minimum ×0.75); caption glyphs use 1 px at 0.75× size
  - `rest_opacity` 0.7 → `hover_opacity` 1.0
- **Rendering:** `Ui::icon(icon, rect, color, opacity, bg)` pre-flattens translucent colours over the known background (`Color::over`), so overlapping stroke joints don't darken. `Ui::icon_button` adds hover fill (+4%), pressed 0.98 scale and the focus ring.
- **Tinting:** icons always use `text_primary` at token opacity. Caption close turns `on_danger` on a `danger` background on hover. Only the accent token is used for focus, primary actions and progress.
- **Favicons for web pages:** there is no network favicon fetching yet. `chrome.rs::favicon()` draws monogram tiles (first letter of the host on a `Palette::monogram` tint, chosen by a hash of the host). Internal pages use `Icon::Layers`/`Search`/`Shield`.
- **Rules for future sessions:**
  - Add new chrome icons as `Icon` variants in `icons.rs`, using the same 24-grid stroke style. Don't add icon files, emoji or icon fonts.
  - Use `assets/icon/*` only for brand surfaces: the window/app icon, the internal-page logo and about/new-tab branding. Use `oxide-favicon.svg` below 24 px and `oxide-mark.svg`/`oxide-icon.svg` above.
  - Don't create placeholder logos.
  - Load the SVGs through the existing resvg path (`oxide_core::image::decode`) rather than adding another SVG stack.

---

## 8. Next steps & attention points

### 8.1 Next steps

[`NEXT_STEPS.md`](NEXT_STEPS.md) has the plan from Phase 21 on: one big thing and several small fixes per phase. The limits listed in §6c–§6y have their places there. [`docs/history.md`](docs/history.md) has the finished phases and explains the numbers of the gaps (14-C, 19-F).

### 8.2 Attention points (gotchas)

**Editing and building**
- **CRLF line endings.** Source files are CRLF after checkout. Multi-line `perl`/`sed` patterns built around `\n` silently match nothing. Use the Edit tool or single-line anchored patterns, and normalise generated files with `sed -i 's/\r$//; s/$/\r/'`.
- **A running `oxide.exe` locks `target/debug/oxide.exe`.** Building or testing the `oxide` crate then fails with "Access is denied". Close the app, or run `cargo test --workspace --exclude oxide`. Don't point `CARGO_TARGET_DIR` at a fresh folder to dodge the lock: that rebuilds every dependency and looks frozen for many minutes.
- **Method shadowing.** `Arc<Document>` implements serde's `Serialize`, so `arc_doc.serialize(node, include_self)` resolves to the serde method and fails to compile. Call `Document::serialize(&doc, node, include_self)`.

**Renderer processes**
- **Entry point.** The renderer is the same executable started with `--renderer`, dispatched first in `crates/oxide/src/main.rs`, before UI or tracing setup.
- **stdout is the IPC channel.** Never `println!` anything in code that can run in a renderer: it corrupts the frame stream and the browser reports a crash. Diagnostics go to stderr through `tracing`.
- **Low integrity.** Renderers can't write to the user's files or registry. Anything a page feature needs from disk or the network must go through a `FromPage` request that the broker performs.
- **Treat `FromPage` as untrusted input.** The broker already checks origins for cookie reads and writes and for URL changes, and frames are capped at 512 MB. Keep that discipline for every new message: never trust a URL, origin or size the renderer claims.
- **Test coverage of the two modes.** `oxide-core` tests use single-process (thread) mode. Only `crates/oxide/tests/renderer_process.rs` exercises real processes, because it needs the `oxide` binary through `CARGO_BIN_EXE_oxide`. Run both after touching `ipc.rs`, `renderer.rs`, `script.rs` or `sandbox.rs`.
- **Release build is GUI-subsystem.** `oxide.exe` has no console, so stdout and stderr aren't visible when launched by double-click. Renderer pipes still work. Use `--dump` or a debug build for logs.

**DevTools and debugging**
- **`oxide --devtools`** opens DevTools at startup, which is handy when testing the UI without a keyboard.
- **Logs are per navigation.** A tab's DevTools log is replaced by `Loader::start_with`. Code that wants to log for a tab should get it with `Loader::devtools_log(tab)` at the time, not keep an old one.
- **Picker input.** While the picker is on, `devtools::page_overlay` truncates the page's actions for that frame. A new page-input path added in `webview::paint` is withdrawn automatically. One added elsewhere must check `shell.devtools.picking` itself.

**Layout and paint (Phase 6)**
- **Layout runs off the UI thread.** Anything that needs a page's `DisplayList` must cope with `layout_for` returning the previous layout, or `None` for a new page. Hit testing must use the list that is on screen.
- **Two text systems.** The UI's and the layout worker's `TextSystem` must see the same fonts. New font sources go through `webview::register_fonts`, which both call.
- **Scroll offsets.** Hit testing inside scroll containers must use `hit_at_scrolled` / `link_at_scrolled` with the tab's `element_scroll`; the plain `hit_at` ignores scrollers.
- **Untrusted fonts.** Fonts are decoded in the browser process. `woff2.rs` is our own, with checked reads, but a panic there would abort a release build. Consider decoding in the renderer if that becomes a concern.

**Phase 7**
- **Frame ids are tab ids.** Anything keyed by `TabId` (layouts, scroll, selections, hosts, DevTools logs) also sees frames. Check `frames::is_frame` before treating an id as a browser tab, and route new per-page events through `FrameTree::dispatch` in `app.rs`.
- **New renderer → browser messages** follow the same rule as before: the broker decides whose origin, storage, socket or canvas it is. Never accept an origin, URL partition or element type from the renderer (see `FromPage::Storage`, `WsOpen`, `Canvas`, `PostMessage`).
- **The module hook (`engine::Loader`) is synchronous.** V8 asks for every import while it links a graph: `Modules` must have the sources by then (graphs load in rounds, §6d).
- **The clipboard belongs to the UI process.** Renderers can't reach it (sandbox job), and a renderer's `Copy` is only honoured right after the user's Ctrl+C/X.
- **Whatever changes the window on its own must wake it** (`Wake`, `request_redraw`, `UiOutcome::wake`): a page at rest takes no frames (§6n).
- **Layout reads the box tree, never the document**, or `layout/memo.rs` hands out old fragments (§6n). Try changes with `OXIDE_CHECK_RESTYLE=1 OXIDE_CHECK_LAYOUT=1`.
- **Canvas bitmaps don't bump `ImageStore::version`** (`insert_quiet`), so animations don't relayout. Anything that affects layout must still use `insert`.
- **Line endings again.** `cargo fmt` and multi-line `perl` edits can leave files with LF or mixed endings; Git normalizes them, but later CRLF-anchored patterns then miss. Normalize touched files (`sed -i 's/\r$//; s/$/\r/'`) or write patterns with `\r?\n`.

**Phase 10**
- **Geometry is lazy.** The browser sends element boxes only for nodes the page has asked about. A one-shot `--eval` of `getBoundingClientRect()` on a node nothing measured before returns zeros: evaluate twice with a `--wait` in between.
- **Reductions:** `--dump` doesn't load `file://`. Pass a `data:text/html,…` URL (PowerShell: `[uri]::EscapeDataString`), which can still link real stylesheets.
- **Profiling:** a release build plus `OXIDE_SINGLE_PROCESS=1 OXIDE_SAMPLE=<file>`. dbghelp needs the PDB next to the exe (`target/release/oxide.pdb`).
- **Worker threads** share nothing with the page engine: everything crosses through the `Hub`, as a string and the bytes beside it. New worker APIs go in `worker.js` with natives in `worker.rs`; anything a page and a worker share (structured clone, ports) goes in `messaging.js`.
- **The page loop doesn't answer pings anymore;** the inbox thread does, from `oxide_js::Progress`. Code that does long non-JS work on the page thread should count as a task (`call_global`) or mark itself, or the watchdog will report the page.
- **Compare with Chromium** in the desktop app's built-in browser (its JS tool reads YouTube's DOM and classes), before assuming a YouTube difference is Oxide's bug (the mini-guide labels weren't).

**Phase 11**
- **Natives never hold engine handles.** They take a `Call` and return plain data (`Value`) or an `Error`. Keep it that way: it's why nothing outside `engine/v8*` needs V8's scopes or unsafe code.
- **Anything slow that isn't script** inside a task (network waits, compiling) goes through `Limits::exempt`, or it uses up the page's time limit.
- **Don't re-enable `--turboshaft-loop-unrolling`** without `the_time_limit_stops_every_kind_of_loop` passing: with it, V8 15.8 compiles some endless loops with no way to stop them.
- **The whole program links the static C runtime** (`.cargo/config.toml`), as V8's library does. `RUSTFLAGS` in the environment replaces that setting and brings `LNK4098` back.
- **An engine out of memory is finished.** `Runtime::out_of_memory` turns true and no script runs again; the page loop must end the page.

**Profile and persistence**
- **Profile location.** It defaults to `%LOCALAPPDATA%\Oxide\Profile`. When launched from the Claude desktop app, `%LOCALAPPDATA%` may be virtualised to the app's private copy. Set `OXIDE_PROFILE` to a fixed folder when the session must be shared between launches.
- **Schema versioning.** `browser.db`, `cookies.db`, `Cache/http.db` and `Local Storage.db` keep their version in `PRAGMA user_version`, applied by `oxide_net::schema::migrate` from each store's `MIGRATIONS` list (`profile.rs`, `cookies.rs`, `cache.rs`, `storage.rs`). A step is SQL or Rust (`Migration::Code`).
  - To change a table, **append** a migration. Never edit one that has shipped.
  - Migration 1 is the pre-versioning schema (`IF NOT EXISTS`), so profiles from before versioning (version 0) upgrade in place.
  - A database newer than the build is refused untouched: the profile and cookie jar fall back to memory and the disk cache is disabled for that run.
- **Save timing.** The session is saved at most every 2 s and on a clean close; a crash or kill loses the last couple of seconds. History and bookmarks are written immediately.

**Web compatibility**
- **Phase 8 debugging recipes.** `--dump --js --eval` runs in the live page after it settles; give slow pages `--settle 45000 --timeout 240` (settled means no new DOM snapshot for that long, and YouTube publishes nothing during its ~20 s compile). YouTube catches errors inside its scheduler (`yt.logging.errors.log`): if something silently doesn't render, call the component's method from `--eval` to surface the error. A temporary `console.log(new Error().stack)` in the prelude finds who sets an attribute; don't commit it. Fetch the site's scripts with curl to read code at an error's `line:col`. The renderer logs each classic script's size and parse, compile and run time ("slow script" at info when over 100 ms, else "script" at debug).
- **Answer feature tests for what is implemented.** `CSS.supports`, `canPlayType`, missing interfaces: pages pick code paths from them, and claiming support for something Oxide doesn't render (clip-path, transitions) sends them down paths that wait forever (YouTube's guide waited for `transitionend`).
- **Interfaces belong on their prototypes.** Polyfills (ShadyDOM, Polymer) read and patch descriptors on specific interface prototypes, and some only define a method when the base lacks it. New element members go on the interface that has them in the spec (`give`/`reflect` in the prelude), not on `Element.prototype`.
- **Oxide's own scripts run while it is built** (§6y): nothing of a page is there yet. What asks a native belongs in `__oxide_begin()`, and a new native changes `natives.txt`.
- **`restyle_for_state` (incremental hover/focus restyle)** doesn't cover state selectors that reach siblings (`a:hover + b`). Those need a full `compute_styles`.
- **Google search** first serves a JS check page; Oxide now runs it to the end, and Google then answers with a 429 `/sorry` page whose reCAPTCHA widget renders in an iframe. Don't try to disguise Oxide (user-agent spoofing, faking fingerprints) or otherwise get around bot detection. The legitimate path is letting the user solve the captcha in the app (its worker runs since Phase 10).
- **Debugging pages headless:**
  - `oxide --dump <url> --js` loads a page and runs its scripts with no window.
  - `--click <selector>` clicks an element through the page's JS.
  - `OXIDE_LOG=info,js=debug` logs page console output.
  - `OXIDE_TRACE_DOM=1` logs destructive DOM operations.
  - Uncaught errors name the script and carry a stack (`OXIDE_LOG=debug` logs it).

**Repository conventions**
- **Commits never include Claude attribution** (no `Co-Authored-By` lines); this is the owner's standing rule. The workflow has been: work on `main`, branch before committing, then fast-forward `main` and delete the branch once approved.
- **`original-prompt.md`** is the owner's untracked file. Don't commit it.
