# Oxide — Handoff after Phase 3 (+ images)

Audited 2026-12-16 against the working tree. Everything below was checked in the code. Roadmap items not yet built are labelled as not built.

---

## 1. Project snapshot & current status

**What works end to end:** type a URL, or pass it on the command line. Oxide fetches it over HTTPS (HTTP/1.1 or HTTP/2), decodes the charset, parses the HTML5 into an arena DOM and fetches stylesheets and `@import`s concurrently. It then runs the cascade (parallel selector matching, `::before`/`::after`), builds the box tree and lays out block, inline, float, flex, table and positioned content. The result is a display list painted with wgpu inside the framed viewport. Images stream in after first paint and trigger a relayout. Links show hover feedback and navigate. Scrolling is smooth.

| Check (Windows 11, Rust 1.100.1, RTX 5060 Ti / Vulkan) | Result |
|---|---|
| `cargo check --workspace` | clean |
| `cargo test --workspace` | **100 passed**, 0 failed, 1 ignored (live-network test) |
| `cargo clippy --workspace --all-targets` | 0 warnings |
| Tests per crate | net 12 (+1 ignored) · html 20 · css 25 · layout 18 · gfx 2 · core 10 · ui 13 · js 0 · oxide (bin) 0 |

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
```

**Repository state:** git on `main` with a single commit (`first commit`). All Phase 2, Phase 3 and image work is **uncommitted** in the working tree (see `git status`). Commit before starting Phase 4.

---

## 2. Workspace & crate architecture

- **Edition / toolchain:** Rust edition 2024, `rust-version = "1.88"` (developed on 1.100.1), resolver 3.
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
    ├── oxide-ui/     src/{app,chrome,commands,fuzzy,icons,motion,pages,palette,shell,tokens,ui,webview}.rs
    ├── oxide-gfx/    src/{color,geom,image,quad,renderer,scene,text}.rs + quad.wgsl, image.wgsl
    ├── oxide-core/   src/{lib,loader,page,image}.rs       # browser model + page pipeline + image loading
    ├── oxide-net/    src/{lib,client,cache,cookies,charset}.rs
    ├── oxide-html/   src/{lib,dom,tokenizer,tree_builder,entities}.rs, tests/tree.rs
    ├── oxide-css/    src/{lib,tokenizer,parser,selector,media,values,style}.rs
    ├── oxide-layout/ src/{lib,boxes,layout,display,text}.rs
    └── oxide-js/     src/lib.rs                           # stub: ScriptEngine trait only
```

| Crate | Responsibility | Key deps (versions from root `Cargo.toml`) | Internal deps |
|---|---|---|---|
| `oxide` (bin) | entry point, CLI | tracing-subscriber 0.3, anyhow, url | ui, core, css, gfx, layout |
| `oxide-ui` | window, event loop, chrome, palette, page view, design tokens | winit 0.30.13, pollster 0.4 | core, gfx, css, net, layout, html |
| `oxide-gfx` | wgpu renderer: SDF quads, text (glyphon), images | wgpu 30.0.2, glyphon 0.12 (cosmic-text 0.19), bytemuck | — |
| `oxide-core` | `Browser` model (tabs/workspaces/history), load pipeline, `Loader` (Tokio), image fetch/decode | tokio 1.54, image 0.25 (png/jpeg/gif/webp/ico/bmp), resvg 0.51, base64 0.22, percent-encoding | net, html, css |
| `oxide-net` | HTTP client, TLS, cache, cookies, charset | hyper 1.13, hyper-util 0.1.22, hyper-rustls 0.27 (aws-lc-rs, http1+http2, webpki-roots), rustls 0.23 (`prefer-post-quantum`), url, cookie 0.18, encoding_rs, parking_lot | — |
| `oxide-html` | tokenizer, tree builder, arena DOM | string_cache 0.8, smallvec 1.15 | — |
| `oxide-css` | CSS syntax, selectors, media queries, values, cascade | rayon 1.12, smallvec | html |
| `oxide-layout` | box tree, layout algorithms, display list | — | html, css |
| `oxide-js` | stub (`ScriptEngine` trait) | — | — |

These are pinned in the root `Cargo.toml` but **not used by any crate yet** (they cost nothing until used):
- `boa_engine 0.22` (JavaScript)
- `rusqlite 0.44` (bundled SQLite)
- `ipc-channel 0.23`
- `quinn 0.11`, `h3 0.0.9` and `h3-quinn` (HTTP/3)
- `adblock 0.13`, `publicsuffix 2.3`
- `cssparser 0.38`
- `bumpalo`, `indexmap`, `crossbeam-channel`, `lru`, `unicode-segmentation`

---

## 3. Implemented features by subsystem

### 3.1 `oxide-ui` and the design system

**Tokens** (`crates/oxide-ui/src/tokens.rs`): all chrome visuals come from here, and widgets must not hard-code values.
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
  - `USER_AGENT` = `Mozilla/5.0 (Windows NT 10.0; Win64; x64) Oxide/0.1.0 (+…)`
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
- Handles Domain/host-only, Path, Secure, HttpOnly, SameSite (default Lax; cross-site requests only send `SameSite=None`) and Max-Age.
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
- **The DOM is immutable after parsing.** There is no removal or reparenting API; only `create`, `append` and `append_text` exist.

**Tokenizer** (`tokenizer.rs`): byte-oriented.
- Handles tags, attributes (first one wins on duplicates; unquoted values allowed), comments, doctype, CDATA as text, bogus comments.
- RCDATA (`title`, `textarea`), RAWTEXT (`style`, `script`, `xmp`, `iframe`, `noembed`, `noframes`) and PLAINTEXT. The tokenizer switches these modes itself after the start tag.
- CRLF is normalised.

**Character references** (`entities.rs`): about 250 named references (sorted for binary search; **not the full 2,231**), numeric references with the Windows-1252 C1 remap, and legacy semicolon-less forms (`&amp`, `&copy`, …).

**Tree builder** (`tree_builder.rs`):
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
- Specificity is packed `a<<20 | b<<10 | c`. Matching is right-to-left with backtracking (no Bloom filter).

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

**Cascade** (`style.rs`, `compute_styles(doc, &[&Stylesheet], &StyleContext) -> Styles`):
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

**Shorthands:** margin, padding, inset, border(-side), border-width/style/color, overflow, gap, flex-flow, list-style, text-decoration, background (one layer), mask, flex, font, place-items/content, margin/padding-block/inline. `-webkit-mask*` and `-webkit-background-size` are unprefixed.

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
- `ImagePipeline` with one texture and bind group per image id (`HashMap<u64, GpuTexture>`). Textures unused for 600 frames are evicted once there are more than 256.
- `Rgba8Unorm`, premultiplied, linear filtering, repeat addressing (tiling via UVs outside 0–1).
- Rounded-corner clip and a **mask mode** (texture alpha × tint).
- **No mipmaps and no atlas.**

**Text** (`text.rs`):
- glyphon 0.12 with **one shared glyph atlas** (`TextAtlas`, `ColorMode::Web`, trimmed every frame) and one `TextRenderer` per layer.
- `TextSystem` caches shaped `Buffer`s by a hash of style and text (`layout()`; evicted after 240 unused frames once there are more than 4,096 entries) and keeps a separate width-only cache (`measure_width()`, up to 200k entries).
- `TextStyle { size, line_height, weight, role: FontRole::{Ui, Mono, Family(u16)}, tracking, wrap, italic }`.
- `TextMetrics` include `baseline`.

**Damage tracking: none.** Every frame repaints the whole window, but frames are only produced when something changes (input, animation, load progress, image arrival, caret blink).

**Scrolling** is not in `oxide-gfx`:
- Per-tab target offsets live in `Shell::page_scroll`.
- `pages.rs` animates them with `Animations`.
- `webview::paint` translates and culls display-list items.
- There's no layer or texture caching of page content: each visible item is re-emitted every frame. Text shaping is cached; glyph rasterisation is in the atlas.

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
- `Browser::with_demo_session()` seeds the demo tabs. **Nothing is persisted** (no SQLite yet).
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

**Images** (`image.rs`): see §7 for decoding.
- `ImageStore` (`Mutex<HashMap<String, Arc<DecodedImage>>>` plus a version counter).
- `image_urls(page)` collects `<img src | first srcset candidate>` and background/mask URLs of visible elements, at most 160.
- `load_images` runs 8 concurrent fetches via a semaphore and decodes on the blocking pool.

**JavaScript** (`crates/oxide-js/src/lib.rs`): only `pub trait ScriptEngine { type Error; fn eval(&mut self, source: &str) -> Result<String, Self::Error>; }`. No engine, event loop or DOM bindings. `<script>` content is parsed as raw text and ignored. `boa_engine 0.22` is pinned in the root `Cargo.toml`.

**IPC / multi-process: none.** There are no renderer processes, sandboxing or `ipc-channel` use. The page pipeline runs in-process on Tokio and blocking threads, and the `Page` is shared with the UI thread via `Arc`.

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

- **Markers:** there is no `todo!()` or `unimplemented!()`. Four `unreachable!()` calls guard invariants:
  - `crates/oxide-html/src/tree_builder.rs:233`
  - `crates/oxide-layout/src/boxes.rs:162` and `:327`
  - `crates/oxide-layout/src/layout.rs:395`
- **JS:** none. `<script>` is ignored, `<noscript>` content is rendered (scripting is treated as disabled), and the `scripting: none` media feature is true.
- **Interactivity:**
  - Only link clicks reach the page; there are no page-level mouse or keyboard events.
  - `:hover`, `:focus` and `:active` never match.
  - Forms are drawn as static boxes: you can't type in them or submit them.
  - No text selection, find-in-page, fragment (`#anchor`) scrolling or `target=_blank` handling. Middle-click doesn't open a tab.
- **DOM:** immutable after parsing (no removal or reparent API; `NodeId`s are dense and append-only). `Page` is immutable inside an `Arc`.
- **HTML parser gaps:** adoption agency/formatting reconstruction, foster parenting, `<template>` contents, foreign-content rules, the full entity table, quirks/limited-quirks detection (only "has a doctype").
- **CSS gaps:**
  - Missing features: Grid layout (falls back to flex), transforms, transitions/animations, gradients, box-shadow, text-shadow, outline, filters, `@font-face` (no web fonts), multiple background layers.
  - Missing properties: `background-origin`/`clip`/`attachment`, `object-fit`, `aspect-ratio`, `columns`, `writing-mode`/`direction` (no RTL).
  - Partial or missing pseudo-classes: `:has()`, `:lang()`, `:nth-child(… of S)`.
  - `@supports` is always applied and `light-dark()` always takes the light value.
  - Counters in `content` aren't rendered, and nor is `attr()`.
  - There's no Bloom filter for descendant selectors.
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
  - No damage tracking and no retained page layers or tiling.
  - One draw call per image (no atlas); no mipmaps (large images shrunk on screen alias).
  - Cascade and layout are full recomputations (no incremental restyle or relayout).
- **Responsiveness:** media queries and `vw`/`vh` are evaluated once per load, not on resize.
- **Network:**
  - Missing: HTTP/3, response compression, DNS prefetch, a disk cache, `Vary`/`Expires`, a content blocker, the public-suffix list (cookie site = last two labels), persistent cookies.
  - No `Referer`, `Origin`, or `Sec-Fetch-*` headers.
  - The user agent advertises Windows unconditionally.
- **Platform:** the macOS window attributes (`app.rs`) were never compiled; Linux is untested. The window has no app icon (§7). There's no installer or bundling.
- **Persistence:** none (history, bookmarks, session and cookies are lost on exit).
- **Tooling gotchas** (Windows):
  - A running `target/debug/oxide.exe` locks the binary, so `cargo build` fails with "Access is denied"; kill the process first.
  - Commands that hit the network should be given timeouts.

---

## 6. Phase 4 readiness & entry points (JS runtime, event loop, DOM bindings, split view, multi-tab)

**Already in place:**
- **Multi-tab and split view:** split is modelled in `Workspace.split` with `Browser::toggle_split` and rendered as two panes in `chrome::viewport()`, with click-to-focus. Each pane has its own layout cache and scroll position, keyed by `TabId`.
- **Tabs:** per-tab load states, lazy loading, hibernation, tab groups, workspaces, essentials.
- **Engine abstraction:** the `ScriptEngine` trait in `crates/oxide-js/src/lib.rs`.
- **Wake-up plumbing:** a way to wake the UI from other threads (`Waker` / `EventLoopProxy<Wake>`), plus stale-event protection through `nav` ids.

**Recommended order:**

1. **Make the DOM mutable** (`crates/oxide-html/src/dom.rs`):
   - Add `remove`, `insert_before`, `set_attr` (keeping `ElementData.id`/`classes` in sync) and `set_text`. Keep `NodeId`s stable; removed slots become tombstones.
   - Add a `generation`/dirty flag per node.
   - Then change `Page` (`crates/oxide-core/src/page.rs`) from immutable-in-`Arc` to an owned per-tab document. Either:
     - a `PageState` behind `Arc<RwLock<…>>`, or
     - move the document to a per-tab "renderer" thread that owns the DOM, JS and style, and ships a `DisplayList` back to the UI. This is the better match for the Phase 5 process model.
2. **Incremental style and layout:**
   - `compute_styles` currently recomputes everything. Add `restyle(&Document, &mut Styles, dirty: &[NodeId])`, starting with whole-document recompute guarded by a dirty flag.
   - Extend `Styles` when node count grows. Its storage is `styles: Vec<Option<Arc<ComputedStyle>>>`, indexed by node.
   - Make `webview::layout_for`'s cache key include a document generation.
3. **JS engine** (`crates/oxide-js`):
   - Add `boa_engine.workspace = true` and implement `ScriptEngine` for a `BoaEngine`.
   - Run `<script>` elements in document order once parsing is done. External scripts need `oxide_net::Destination::Script` (it exists) fetched in `page.rs`; there's no async/defer ordering yet.
   - Host objects (`window`, `document`, `console`, timers) bound to the mutable DOM by `NodeId`.
4. **Event loop:** a per-tab task queue, a microtask checkpoint, `setTimeout`/`setInterval`, and `requestAnimationFrame` tied to UI frames.
   - The UI already renders on demand; wake it with the existing `Waker` and a new `LoadEvent` variant, or a dedicated `PageEvent` channel next to `crates/oxide-core/src/loader.rs`.
5. **Input → DOM events:**
   - Replace link-only hit testing with fragment-based hit testing. Keep `NodeId`s for all boxes in `DisplayList` (today `display::flatten` only records link rects), or add a `hit_test(x, y) -> Option<NodeId>` over the fragment tree.
   - Route mouse and keyboard events from `webview::paint` / `app.rs::on_mouse`/`on_key` into the page.
   - Implement `:hover`/`:focus`/`:active` by giving `Pseudo::Never` real state checks in `crates/oxide-css/src/selector.rs::pseudo_matches`, via an element-state set passed into matching.
6. **Forms and focus:** turn `Replaced::Control` (`crates/oxide-layout/src/boxes.rs`) into real editable controls with in-page focus (separate from the chrome's `UiState.focus`).
7. **Split view and multi-tab:**
   - Per-pane `MediaContext` (media queries are evaluated once at load in `app.rs::dispatch_loads`; re-evaluate on pane resize).
   - Per-tab JS lifetimes tied to hibernation (`Browser::tick` already drops the `Page`).
   - Background-tab timer throttling.
   - Ctrl-click and middle-click already map to `Action::Navigate { new_tab: true }` (`crates/oxide-ui/src/shell.rs`).
8. **Off-thread layout:** move `layout_document` off the UI thread. It needs a thread-local `TextSystem`/font database, because `PageMeasurer` borrows the UI's. That removes the ~90 ms cold-layout hitch and pairs with step 1.

**Files Phase 4 will touch first:**
- `crates/oxide-js/src/lib.rs`
- `crates/oxide-html/src/dom.rs`
- `crates/oxide-core/src/{page.rs,loader.rs,lib.rs}`
- `crates/oxide-css/src/{style.rs,selector.rs}`
- `crates/oxide-layout/src/display.rs`
- `crates/oxide-ui/src/{webview.rs,app.rs,shell.rs}`
- root `Cargo.toml` (`boa_engine` is already pinned)

---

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

### 7.2 Loading & rendering pipeline: current state

- **Not referenced anywhere in the code.** There is no `include_bytes!`, no `build.rs`, no winit `with_window_icon`, no Windows `.ico` resource and no macOS bundle. The window and taskbar use the OS default icon.
- The tools to use them exist:
  - `resvg 0.51` is a dependency of `oxide-core`: `crates/oxide-core/src/image.rs::decode()` → `decode_svg()` rasterises SVG at 2× into premultiplied RGBA. Note that `resvg` has `default-features = false`, so SVG `<text>` is unavailable; these assets have none.
  - GPU upload goes through `oxide_gfx::ImageDraw` / `Ui::image()`.
  - The asset SVGs use linear/radial gradients and `feDropShadow`, all of which resvg supports.
- **To wire up:**
  - **Window/taskbar icon:**
    1. `include_bytes!("../../../assets/icon/oxide-icon.svg")` in `crates/oxide-ui/src/app.rs`.
    2. Rasterise with `oxide_core::image::decode(bytes, Some("image/svg+xml"), "oxide-icon.svg")` at 256 px.
    3. Un-premultiply, because winit expects straight RGBA.
    4. `winit::window::Icon::from_rgba` → `.with_window_icon(Some(icon))` in `App::create_window`.
  - **Windows .exe icon:** a `build.rs` in `crates/oxide` with `winres`/`embed-resource` and a generated `.ico` (16/24/32/48/256 px, using `oxide-favicon.svg` for ≤24 px and `oxide-icon.svg` above).
  - **In-app brand mark:**
    - Draw `oxide-mark.svg` (or `oxide-favicon.svg` at ≤24 px) via `Ui::image` on `oxide://newtab` (currently the word "Oxide" in `pages.rs::new_tab`) and `oxide://about`.
    - As favicons for internal pages in `chrome.rs::favicon()`, which uses stroke icons today.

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
