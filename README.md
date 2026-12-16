# Oxide

A web browser written from scratch in Rust. **Phase 3: real pages are fetched, parsed, styled, laid out and painted on the GPU inside the Phase 1 shell.**

```
cargo run                                   # browser window (OXIDE_LOG=debug for more logging)
cargo run -- https://news.ycombinator.com   # open URLs at startup
cargo run -- --dump en.wikipedia.org        # headless: fetch, parse, style, lay out; print timings and the styled DOM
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
commonly used named character references; `:hover`/`:focus`/`:has()` parse but never match;
`@supports` blocks are always applied; no HTTP/3, disk cache, content blocking or compression yet.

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
justify`, `vertical-align` beyond the common cases, or `:hover` restyling; absolutely positioned
boxes use an approximate static position; the first layout of a large page (~90 ms) happens on
the UI thread.
