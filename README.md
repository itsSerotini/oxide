# Oxide

A web browser written from scratch in Rust. **Phase 2: HTTPS networking, HTML5 parsing and the CSS cascade, behind the Phase 1 GPU shell.**

```
cargo run                                   # browser window (OXIDE_LOG=debug for more logging)
cargo run -- https://news.ycombinator.com   # open URLs at startup
cargo run -- --dump en.wikipedia.org        # headless: fetch, parse, style, print the styled DOM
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
| `oxide-layout`, `oxide-js` | 3–4 | Stubs |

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

Web tabs currently show a report of the loaded document (response, per-stage timings, heading
outline with computed typography, text preview) until layout and painting land in Phase 3.

Known gaps: no adoption-agency algorithm or foster parenting in the tree builder; only the
commonly used named character references; `:hover`/`:focus`/`:has()` parse but never match;
`@supports` blocks are always applied; no HTTP/3, disk cache, content blocking or compression yet.
