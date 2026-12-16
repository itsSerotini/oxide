# Project: Oxide — High-Performance Modern Web Browser in Rust

## 1. Objective & Vision
Build **Oxide**, a modern, high-performance web browser written from scratch in **Rust**. The primary engineering goals are:
- **Zero-cost abstractions & Memory Safety:** Reduce memory bugs and data races across rendering and networking pipelines.
- **High Concurrency & Parallelism:** Leverage Rust's ownership model and async/multi-threaded runtimes (`tokio`, `rayon`) for parallel parsing, layout, and compositing.
- **Low Memory Footprint & Fast Startup:** Minimal overhead per tab, efficient arena allocation for DOM/Layout trees, and hardware-accelerated rendering.
- **Bespoke, Content-First Modern UI:** A sleek, high-craft interface inspired by modern desktop browsers (Arc, Zen Browser, Dia, Orion) that maximizes screen real estate and avoids generic, cluttered, or "AI-generated" UI tropes.

---

## 2. Core Architecture & Workspace Structure
Organize the project as a **Cargo Workspace** with clean separation of concerns:

1. **`oxide-net` (Networking & Security)**
   - Async HTTP/1.1, HTTP/2, and HTTP/3 (QUIC) support (`hyper`, `rustls`, `quinn`).
   - DNS prefetching, connection pooling, and disk/memory caching (`Cache-Control`, `ETag`).
   - Built-in ad/tracker blocking engine (filter-list parser) and strict HTTPS-Only mode.
   - Cookie jar with `SameSite`, `HttpOnly`, and partition isolation.

2. **`oxide-html` & `oxide-css` (Parsing & Style Engine)**
   - **HTML5 Tokenizer & Tree Builder:** Spec-compliant parser capable of handling malformed HTML gracefully, producing a compact, arena-allocated DOM tree.
   - **CSS3 Parser & Cascade Engine:** Parallel selector matching (inspired by Servo/Stylo), specificity calculation, inheritance, custom properties (CSS variables), and media queries.

3. **`oxide-layout` (Layout Engine)**
   - Transform DOM + Computed Styles into a Layout Tree / Box Model.
   - Support for Block, Inline, Flexbox, and CSS Grid formatting contexts.
   - Text shaping, line breaking, and font fallback (`cosmic-text` or `harfbuzz` bindings).

4. **`oxide-gfx` (GPU Compositor & Rendering)**
   - Hardware-accelerated 2D/3D rendering pipeline built on **`wgpu`** (Vulkan/Metal/DX12/WebGPU).
   - Display list generation, layer tree compositing, damage tracking (dirty-rect redrawing), and smooth 120Hz+ scrolling/animations.

5. **`oxide-js` (JavaScript Runtime & Web APIs)**
   - Embed a fast JS engine (`boa_engine` for pure Rust, or `v8`/`quickjs` bindings) behind a clean trait abstraction.
   - Event loop implementation (microtasks, macrotasks, `requestAnimationFrame`).
   - Core Web APIs: DOM manipulation, `fetch`, `localStorage`/`IndexedDB`, `WebSockets`, `Timers`, and `console`.

6. **`oxide-core` (Multi-Process Architecture & Sandboxing)**
   - **Browser Process:** Manages UI, tabs, bookmarks, history, downloads, and persistent storage (SQLite).
   - **Renderer Process(es):** Isolated per-site/tab (Site Isolation) communicating via fast IPC (`ipc-channel` or shared memory).
   - OS-level sandboxing primitives (seccomp on Linux, AppContainer on Windows, Seatbelt on macOS).

7. **`oxide-ui` (Browser Chrome & Modern UX)**
   - GPU-accelerated custom UI layer (`wgpu`-backed UI toolkit or custom retained-mode UI engine) designed for sub-millisecond input latency.
   - Core features:
     - **Adaptive Layout:** Collapsible Vertical Sidebar (tree-style tabs, pinned essentials, workspaces/profiles) + optional compact top bar, plus a distraction-free Reader/Zen mode (`Ctrl+Alt+S` / `F11` hides all chrome).
     - **Command Palette / Floating Omnibox (`Ctrl+L` / `Ctrl+K`):** Raycast/Spotlight-style centered floating bar with fuzzy search across open tabs, history, bookmarks, browser commands, and search engines.
     - **Split View & Picture-in-Picture:** Side-by-side tiled web views within a single tab frame.
     - **Smart Tab Management:** Tab hibernation/discarding after inactivity, audio indicators, hover previews, and tab groups.
     - **Built-in Developer Tools:** Dockable or floating DOM inspector, Computed CSS viewer, Console, and Network waterfall.

---

## 3. Modern UI & Human-Crafted Design System Rules
To ensure **Oxide** looks like an intentional, industrial-grade desktop product rather than a generic or "AI-generated" mockup, strictly enforce these visual and UX rules in `oxide-ui`:

### A. Anti-"AI Slop" & Visual Restraint Rules
- **NO generic dark-mode clichés:** Avoid neon purple/cyan/pink gradients, glowing rainbow borders, excessive glassmorphism blur everywhere, or arbitrary drop shadows on every container.
- **Restrained, Neutral Surface Palette:** Use a cohesive, low-contrast neutral ramp with subtle luminance steps (e.g., 4–5 distinct surface tokens: `bg-canvas`, `bg-sidebar`, `bg-surface`, `bg-elevated`, `bg-hover`) paired with a single, disciplined brand accent color (e.g., oxidized copper/terracotta `#D96B43` or muted slate-blue) used *only* for active focus rings, primary actions, and progress bars.
- **Hairline Borders over Heavy Shadows:** Define visual hierarchy using crisp `1px` hairline borders (`rgba(255,255,255,0.08)` in dark mode, `rgba(0,0,0,0.08)` in light mode) and subtle background tone shifts rather than heavy elevation shadows. Reserve shadows strictly for floating overlays (Omnibox modal, context menus, tooltips).
- **Content-First Framing:** The web viewport is the hero. Frame the active web page inside a subtle rounded container (`border-radius: 8px`) inset slightly from the window chrome (`4px–6px` padding) when the sidebar is open, collapsing seamlessly to edge-to-edge (`0px`) in fullscreen or compact mode.

### B. Spatial Rhythm, Typography & Iconography
- **Strict 4px/8px Spatial Grid:** Every padding, margin, gap, and component height must be a multiple of `4px` (e.g., `28px` or `32px` tab item height, `36px` omnibox height, `8px` inner padding, `12px` section spacing).
- **Intentional Typography Hierarchy:**
  - Use clean, legible system-grade UI sans-serif fonts (`Inter`, `SF Pro`, or `Segoe UI Variable`) for chrome labels and monospace (`JetBrains Mono` or `Geist Mono`) for URLs, DevTools, and memory/FPS badges.
  - Enforce strict typographic scale: `13px` (medium weight) for tab titles and primary controls, `12px` for secondary metadata/URLs, `11px` uppercase tracked labels for workspace headers.
  - Proper text truncation (`text-overflow: ellipsis`) with smooth fade masks on long tab titles — never let text wrap awkwardly or clip abruptly.
- **Consistent Stroke Iconography:** Use a single unified vector icon set (e.g., Lucide or Phosphor icons rendered via SVG/SDF) with consistent `1.5px` or `1.75px` stroke width, `16px x 16px` bounding boxes, and `0.7` default opacity rising to `1.0` on hover/active states. Never mix filled and outlined icons arbitrarily or use emojis as UI icons.

### C. Micro-Interactions, Motion & Ergonomics
- **Physics-Based, Snappy Motion:** UI transitions (sidebar collapse, tab reordering, hover highlights, Omnibox entrance) must feel instantaneous (`120ms–180ms` duration with `cubic-bezier(0.2, 0.0, 0.0, 1.0)` ease-out curves). Never use bouncy, sluggish, or gratuitous animations.
- **Clear Interactive States:** Every clickable element must have distinct, subtle states: `default` -> `hover` (+4% luminance) -> `active/pressed` (-2% luminance + `0.98` micro-scale) -> `focus-visible` (`2px` accent ring).
- **Progressive Disclosure:** Keep the default interface clean and quiet. Hide secondary tab actions (mute, pin, close) until hover (except on the active tab), and surface advanced controls through the Command Palette or clean contextual menus.
- **Native Window Integration:** Custom borderless window titlebar with native OS window controls (traffic lights on macOS, crisp caption buttons on Windows/Linux), unified drag regions, and seamless system light/dark theme synchronization.

---

## 4. Engineering & Code Quality Standards
- **Performance First:** Avoid unnecessary heap allocations (`Box`, `Vec`, `String` cloning) in hot paths (parsing, layout, frame rendering). Prefer `SmallVec`, string interning (`string_cache`), and arena allocators (`bumpalo`).
- **Design Tokens in Code:** Implement a centralized `Theme` & `DesignTokens` struct in `oxide-ui` (colors, spacing scale, corner radii, typography sizes, animation curves) so no magic numbers or hardcoded hex values exist inside UI widgets.
- **Observability:** Integrate `tracing` and profiling spans across the critical rendering path (`Parse -> Style -> Layout -> Paint -> Composite`) to measure frame times (< 8.33ms target for 120 FPS).
- **Testing:** Unit tests for parsers/layout, integration tests for networking, and support for running Web Platform Tests (WPT) subsets.

---

## 5. Execution Plan (Start Here)
Do **not** attempt to implement everything in a single pass. Follow this phased roadmap strictly:

1. **Phase 1 — Foundation, Design System & UI Shell:**
   - Initialize the Cargo workspace with the crates defined above.
   - Implement `oxide-ui`'s `DesignTokens` (Dark & Light neutral palettes with the oxidized copper accent, 4px spacing grid, typography setup).
   - Set up a `wgpu` borderless window rendering the modern browser chrome: collapsible vertical sidebar with workspace/tab list, floating `Ctrl+K` Command Palette/Omnibox overlay, navigation controls, and framed viewport canvas at 120 FPS.
2. **Phase 2 — Networking & Basic HTML/CSS Pipeline:**
   - Implement `oxide-net` to fetch HTML/CSS over HTTPS.
   - Build the initial HTML tokenizer/DOM builder and basic CSS parser/cascade.
3. **Phase 3 — Layout & GPU Text/Box Rendering:**
   - Implement block/inline/flexbox layout and text shaping, rendering static web pages (e.g., `example.com`, Hacker News, Wikipedia) inside the framed viewport via `wgpu`.
4. **Phase 4 — Interactivity, JS & Multi-Tab:**
   - Integrate the JS runtime, event loop, DOM bindings, split-view tabs, and multi-tab state management.
5. **Phase 5 — Isolation, DevTools & Polish:**
   - Add process isolation, caching, history/bookmarks persistence, and docked DevTools.

**Immediate Action:** Analyze the environment, propose the exact `Cargo.toml` workspace dependencies (selecting battle-tested crates for Rust 2024 edition), and scaffold **Phase 1** with a runnable, compilable baseline showcasing the `oxide-ui` design system.