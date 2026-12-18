# Oxide — Next Steps

Written 2026-12-16 after reading `HANDOFF.md`, `README.md`, the root `Cargo.toml` and `original-prompt.md`, and spot-checking the code at `f88eba0`. It turns HANDOFF §8 into an ordered plan with a definition of done for each item. HANDOFF stays the reference for how things work; this file is the plan for what to do next.

> **Status (2026-12-18):** Milestones 0–3 are done, except 1.6 (sandboxing on macOS and Linux). **Now: Phase 8 (real sites: Google and YouTube), section below; then Milestone 4, performance.** The limits of Phases 6 and 7 are listed in HANDOFF §6c, §6d and §8.1. Items marked ✅ were done after this plan was written; the "Where the project stands" section below describes the starting point.

## Where the project stands

- Phases 1–4 are done. Phase 5 has renderer processes, the Windows sandbox, the SQLite profile and the disk cache. Still missing from Phase 5: DevTools, a clear-browsing-data UI, and sandboxing on other platforms. (Hang detection was added after this plan was written.)
- About 24k lines in 9 crates. `cargo test --workspace` was re-run for this plan: **143 passed, 0 failed, 1 ignored**, matching HANDOFF §1.
- **Confirmed in code** (not just in the docs):
  - The HTTP cache ignores `Vary` (`oxide-net/src/cache.rs`).
  - The UI never sends `HostMsg::Resize`.
  - Nothing limits a runaway script: there's no heartbeat and no Boa runtime limit.
  - `cookies.rs::site_of` uses the last two host labels.
- **Risks that grow the longer they wait:**
  1. **No database schema versioning.** Any change to a table breaks existing profiles (HANDOFF §8.2).
  2. **No CI.** There's no `.github/`, and every guarantee ("tests pass, 0 clippy warnings") relies on someone remembering to run the commands.
  3. **The MSRV is only declared.** `rust-version = "1.88"` is set, but every build ran on 1.100.
  4. **`bincode = "1.3"` carries the IPC.** bincode 1.x is unmaintained (RUSTSEC advisory), and it now sits on a security boundary.
  5. **Parts of HANDOFF are out of date.** §2, §3.6 and §5 still say "oxide-js: stub", "IPC: none", "JS: none" and "Persistence: none". Those sections contradict §6/§6b and will mislead the next reader.

---

## Milestone 0 — Hygiene (≈1–2 days, do first)

Small, low-risk work that protects everything after it.

| # | Task | Done when |
|---|---|---|
| 0.1 | ✅ **CI** (`.github/workflows/ci.yml`): `windows-latest` runs `cargo clippy --workspace --all-targets -D warnings` and `cargo test --workspace`, including `crates/oxide/tests/renderer_process.rs`. A non-blocking `ubuntu-latest` `cargo check` job catches platform-specific build breaks early. | A PR shows green checks; a deliberate clippy warning fails the job. |
| 0.1b | ✅ **rustfmt** (done: `rustfmt.toml` with `max_width = 140`, the workspace reformatted, `cargo fmt --check` in CI): the code has never been formatted with rustfmt (about 1,000 diffs at default settings, about 250 at `max_width = 140`). Agree on a `rustfmt.toml`, reformat in one standalone commit, then add `cargo fmt --check` to CI. | `cargo fmt --check` passes in CI. |
| 0.2 | ✅ **MSRV**: 1.88 didn't build (Boa 0.22 needs 1.91; resvg, rusqlite and cosmic-text need 1.89). `rust-version` is now 1.91, and CI checks it by reading the value from `Cargo.toml`. | The declared MSRV is checked in CI. |
| 0.3 | ✅ **Schema versioning**: `oxide_net::schema::migrate` with `PRAGMA user_version` and an append-only `MIGRATIONS` list per DB. Tests cover v0 (pre-versioning) fixtures, refusal of too-new databases, and rollback. | A profile created by today's build opens after a schema change. |
| 0.4 | ✅ **IPC serialization** (done: `postcard`, plus a 20,000-frame hostile-input test): move `ipc.rs` from bincode 1 to `bincode 2` (serde mode) or `postcard`. Add a fuzz-style test that feeds random and truncated frames to the broker's decoder and expects an error, never a panic. | The renderer-process tests pass and the malformed-frame test passes. |
| 0.5 | ✅ **Dependency pins** (done: `ipc-channel`, `cssparser` and `crossbeam-channel` removed; `publicsuffix` replaced by `psl`): `ipc-channel` was replaced by the custom stdin/stdout framing, so remove it. `cssparser` is unused: decide whether to use it (see 4.3) or remove it. Mark the pins that are still deliberately planned (`quinn`, `h3`, `adblock`, `publicsuffix`). | Every `[workspace.dependencies]` entry is used or commented with the milestone that will use it. |
| 0.6 | ✅ **HANDOFF accuracy**: rewrite the stale lines in §2, §3.6 and §5 (or mark them as Phase 3 history), and point §8 to this file. | No section contradicts another. |

## Milestone 1 — Finish Phase 5 (≈2–3 weeks)

Do the correctness and security items first because they're small. DevTools is the biggest item, and it makes every later compatibility fix faster to diagnose.

### 1.1 ✅ Renderer hang detection (security/robustness, small)
- Done: ping/pong watchdog (`oxide-core/src/watchdog.rs`). After 10 s a "This page isn't responding — Wait / Stop page" bar appears. After 30 s, or on Stop, the renderer is killed and the tab shows "This page stopped responding". Process tests cover kill, Wait/Stop and no false alarms. Details are in HANDOFF §6b.
- The bar is shown for any unresponsive tab, background tabs included (they're only visible when selected). The 30 s auto-stop applies to all of them.
- ✅ Backstop for renderer *threads* (`OXIDE_SINGLE_PROCESS`), which can't be killed: Boa's loop-iteration limit of 2^28 (about 20 s) ends runaway loops.

### 1.2 ✅ Cookie site correctness: public-suffix list (security)
- Replace `site_of` with an eTLD+1 lookup via the public-suffix list (done with the `psl` crate, compiled in; `cookies.db` v2 recomputes stored partitions).
- Reject `Domain=` attributes that name a public suffix.
- **Tests:** `a.co.uk` and `b.co.uk` get separate partitions; a cookie with `Domain=co.uk` is rejected; `github.io` subdomains are isolated.
- Changing the partition key changes `cookies.db` contents, so do this **after 0.3**.

### 1.3 ✅ `Vary` in the HTTP cache (correctness)
- Store the request headers named by `Vary` with each entry and match on them. Treat `Vary: *` as uncacheable.
- Needs a schema change in `Cache/http.db`, so do it after 0.3.

### 1.4 ✅ Clear browsing data
- Add a command-palette entry ("Clear browsing data…") that opens a small sheet: a time range (last hour, day, all) and checkboxes for history, cookies and cache.
- It wires up the `Browser::clear_history`, `NetClient::clear_cache` and `NetClient::clear_cookies` methods, which already exist. Time ranges need `WHERE last_visit >= ?` variants.
- Styled from tokens only; the focus ring and primary button use the accent.

### 1.5 ✅ Docked DevTools (the main Phase 5 deliverable)
Build it in vertical slices, each one shippable on its own:
1. **Plumbing (no UI):**
   - A per-tab console ring buffer in the `Broker`, filled from `FromPage::Log`.
   - A `NetObserver` hook in `NetClient::fetch_inner` that records method, URL, status, bytes, timing, `from_cache` and the CORS verdict, keyed by tab.
   - Unit tests for both.
2. **Panel shell:** a third pane in `chrome::viewport`, docked right or bottom, with an animated split that reuses the split-view code. Toggle with `F12` / `Ctrl+Shift+I`, plus a palette command.
3. **Elements:** a DOM tree from `Page.document` (lazy expansion, virtualised rows) and computed styles from `Page.styles` for the selected `NodeId`. Hovering a node highlights its fragment rects in the page.
4. **Element picker:** `DisplayList::hit_at` selects the node in the tree.
5. **Console:** the log view, plus an eval input that sends a new `ToPage::Eval` to the renderer. Results come back as `FromPage::Log`, so the renderer never learns DevTools exists beyond eval.
6. **Network:** a waterfall list from the observer.
- **Rule:** DevTools state lives on the browser side only. Treat everything the renderer reports as untrusted (HANDOFF §8.2).

### 1.6 Non-Windows sandbox (can slip to after Milestone 2)
- **Linux:** seccomp-bpf plus namespaces, or Landlock.
- **macOS:** a Seatbelt profile. That also needs the macOS window path compiled for the first time.
- Network-level sandboxing is already structurally true: renderers have no sockets of their own and the broker fetches everything. Document it, and on Windows add an AppContainer token so the renderer can't open sockets.

**Phase 5 exit:** every README Phase 5 box is ticked except possibly 1.6, which then moves to its own line item.

✅ **Found while hardening the IPC (0.4):** the broker restyles a `Document` received from a renderer without checking its tree invariants. A compromised renderer could make it panic, and release builds abort on panic. Validate documents on receipt; this is small and belongs before Phase 6 work that adds more renderer→browser messages.

## Milestone 2 — Phase 6: Layout fidelity & responsiveness ✅

These fix the most visible "this page looks or acts broken" problems.

1. **Responsive re-evaluation.** On resize, recompute `MediaContext` and send `HostMsg::Resize`. Re-run the cascade only if a media query or `vw`/`vh` result changes; record which ones a sheet uses.
2. **Geometry APIs.**
   - After each layout, the UI sends a compact `NodeId → border-box rect` table (plus scroll offsets) to the renderer as `ToPage::Layout`.
   - `getBoundingClientRect`, `offset*`, `client*`, `scroll*` and `IntersectionObserver` then read the last table synchronously.
   - Bound the table size, and send it only for nodes the page has asked about, once the renderer subscribes to them.
3. **Off-thread layout.** Move `layout_document` to a layout thread per tab (or to the broker). The UI keeps painting the last `DisplayList` and swaps in the new one when it's ready. This fixes the ~90 ms Wikipedia hitch and makes item 2 cheap.
4. **Paint features:** `box-shadow`, linear and radial gradients (the quad shader already does two-stop vertical/horizontal), all four `border-radius` corners, `opacity` groups, then 2D `transform` (a paint-time matrix on fragments and hit-testing).
5. **`@font-face`.** Fetch, sanitize (or reject) and register fonts with cosmic-text's font database for that page only.
6. **CSS Grid**, at least explicit tracks, `fr`, `repeat()`, named areas and auto-placement. Today grid falls back to flex.
7. **Smaller layout gaps:** `text-align: justify`, `overflow-wrap`/`word-break`, `rowspan`, `border-collapse`, `align-content`, and scroll containers (`overflow: auto` inside the page).

**Measure:** keep a fixed list of pages (example.com, HN, Wikipedia plus 3–5 more that break today) with `--dump` timings, and add screenshot diffs once rendering is deterministic.

## Milestone 3 — Phase 7: Platform & input ✅

All done on branch `phase7` (one commit per item; HANDOFF §6d describes each and what's left).

1. **ES modules.** A module map and loader over `FromPage::LoadScript`; `type=module`, `import`, dynamic `import()`. Many modern sites need this.
2. **Iframes.** A nested document with its own renderer and browsing context. This is the start of real site isolation. It also lets users solve Google's reCAPTCHA legitimately (HANDOFF §8.2: never spoof the UA).
3. **Custom elements and Shadow DOM.** This includes the style scoping that Shadow DOM needs in the cascade.
4. **Input:**
   - text selection and copy
   - clipboard paste (`HostMsg::Text` already exists)
   - multi-line `<textarea>`
   - `<select>` popup as a chrome overlay
   - caret placement by click
   - keyboard scrolling
   - focus rings on inline elements
   - IME
5. **Missing APIs:** WebSockets (broker-side socket, with frames over IPC), real `localStorage` persisted per origin in the profile, binary-exact `fetch` bodies, and canvas 2D (start with fill/stroke rect and text).

**Follow-ups found in Phase 7** (details in HANDOFF §6d):
- canvas `drawImage` of `<img>`/`<video>` (decoded images are in the browser; send them to the renderer on demand), canvas shadows, patterns, text shaping and font fallback;
- iframe content composited in paint order (today it paints above whatever overlaps the iframe), `target=_top`/`_blank` links in frames, srcdoc frames with their parent's origin;
- non-blocking dynamic `import()` (today it blocks the page while the module loads);
- `adoptedStyleSheets`, `:defined`, `slotchange`, customized built-ins, shadow trees in DevTools;
- double/triple-click selection, `window.getSelection()`, `<select multiple>`, textarea Up/Down by visual lines;
- WebSocket `bufferedAmount` back-pressure;
- testing with a real IME and clipboard (the plumbing has unit and integration tests, but was not driven by hand).

## Phase 8 — Real sites: Google and YouTube

Goal: https://www.google.com/ (homepage and `/search?q=…`) and https://www.youtube.com/ (home page: masthead, guide, chips, a grid of real thumbnails; not playback) load fully. Work happens on branch `phase8`, one commit per blocker with a reduction test.

**How the gaps were found.** `oxide --dump <url> --js` (it now follows script navigations, lays each snapshot out and sends the page its geometry like a window does, and takes `--eval <js>`, `--net`, `--settle`, `--timeout`). The real app was checked with window screenshots. Uncaught errors carry Boa's `line:col`; the site scripts were fetched and read at those positions. YouTube swallows errors inside its scheduler (`yt.logging.errors.log`), so some blockers were found by calling the stuck component from `--eval` (for example `reflowContent()` on the rich grid).

### Gap analysis, in the order things blocked (2026-12-18, main at 5ce1207)

| # | Site | Symptom | Cause | Status |
|---|---|---|---|---|
| 1 | YouTube | The broker thread panicked (`index out of bounds` in `Document::node`) | A renderer's canvas frame named a node newer than the browser's copy of the DOM; the broker indexed with it unchecked | ✅ DOM sent before canvas frames; `Document::get_element` for untrusted ids |
| 2 | Google | Search stops at a 19-element page asking to navigate to `…&sei=…` | That page is Google's JS check: it runs a script VM, sets an `SG_SS` cookie and reloads. `--dump` didn't follow script navigations | ✅ followed. **Google then answers 429 with the `/sorry` reCAPTCHA page.** Per HANDOFF §8.2 Oxide doesn't disguise itself or get around bot checks; the legitimate path is the user solving the captcha (see 2b) |
| 2b | Google | The `/sorry` page's reCAPTCHA iframe | Needs the reCAPTCHA widget to work inside an iframe | open |
| 3 | YouTube | `TypeError` in an inline script (5:369) | `performance.timing` missing | ✅ `Performance` with timing, navigation, marks/measures |
| 4 | YouTube | `TypeError` in `webcomponents-all-noPatch.js` (291:440), then `Window is not defined` | ShadyDOM (forced on by YouTube) patches every interface prototype; we had no `CDATASection`, `ProcessingInstruction`, `Window`, and every element was a bare `Element` | ✅ platform-shaped interfaces (HTML*/SVG* classes), `DocumentFragment` as a Node, real `<template>.content`, `Window` |
| 5 | YouTube | ~20 s stall, then `not a callable function` ×24 in `_nameChanged` | String reflectors for `async`/`defer` sat on `Element.prototype`; Polymer only adds its own `async()` when the base has none | ✅ reflectors moved to their interfaces |
| 6 | YouTube | `Range is not defined`, `AnimationEvent is not defined` | Missing interfaces (named in type metadata) | ✅ `Range`/`StaticRange`/`Selection`, real `compareDocumentPosition`, ~17 event interfaces |
| 7 | YouTube | `not a callable function` in template code | `el.attributes` was an array of plain objects (`getNamedItem` missing); `el.style = …` threw | ✅ live `NamedNodeMap`/`Attr`; `style` forwards to `cssText` |
| 8 | YouTube | The rich grid stayed empty, no error | Errors in promise jobs vanished (no rejection tracking); the grid lays out only from `ResizeObserver`, which was a no-op | ✅ `unhandledrejection` + logging; `ResizeObserver` from layout geometry |
| 9 | YouTube | Icons and logo were grey boxes | No inline `<svg>` rendering | ✅ rasterised with resvg in the broker |
| 10 | YouTube | Icons washed out | `z-index: -1` backdrop painted over in-flow content | ✅ negative z-index paints under its stacking context's content |
| 11 | YouTube | Page unresponsive for ~20 s (the hang bar shows at 10 s; the watchdog kills at 30 s) | Boa parses the 9.8 MB `m=late,app` bundle at ~1.2 MB/s (8.4 s) and compiles it in 9.2 s; execution is small | open (performance; see below) |
| 12 | YouTube | Mini-guide (Home/Shorts/Subscriptions/You) not painted; search box corners; mic button | Layout/paint gaps still being narrowed down | open |
| 13 | YouTube | A signed-out, cookie-less visitor gets no video grid on the home page | Not a bug: YouTube serves a "Try searching to get started" nudge to new visitors (Chrome shows the same). Thumbnails are checked on `/results?search_query=…` instead | n/a |

## Milestone 4 — Performance (interleave with 2–3)

Targets from `original-prompt.md`: a frame in under 8.33 ms, fast startup, low memory per tab.

- **Incremental restyle** after DOM mutations (today every mutation re-runs a ~35 ms cascade), plus a Bloom filter for descendant selectors.
- **Large CSS:** YouTube's 3.8 MB takes ~2 s. Profile it first. Then either optimise the tokenizer or adopt `cssparser`, which is already pinned, and resolve 0.5 either way.
- **Compositor:** damage tracking, retained page layers or tiles so scrolling doesn't re-emit every item, an image atlas and mipmaps.
- **Benchmarks:** add a `--bench` mode or criterion benches for parse, cascade and layout on saved page fixtures, so regressions show up in CI.

## Milestone 5 — Remaining items from the original vision

These are in `original-prompt.md` and not built yet:
- **Network:** HTTP/3 (`quinn`/`h3`), the content blocker (`adblock`), DNS prefetch.
- **Browser features:** downloads, picture-in-picture, tab hover previews, IndexedDB.
- **Testing:** a **WPT subset runner**, starting with `css/`, `html/syntax` and `dom/` tests that the headless `--dump --js` path can already run.
- **Platforms:** macOS and Linux builds and packaging (`.icns`, `.desktop`), and an installer.

---

## Recommended next three PRs

1. ✅ **`ci-and-schema`:** 0.1 + 0.2 + 0.3 (CI, MSRV, `user_version` migrations). Unblocks 1.2 and 1.3 safely. The rustfmt pass (0.1b) is a separate PR.
2. ✅ **`renderer-watchdog`:** 1.1 hang detection, with the `while(true)` process test.
3. ✅ **`cookie-psl-and-vary`:** 1.2 + 1.3, the two correctness fixes that need the migrations from PR 1. (Done on `finish-phase5`, together with 0.1b, 0.4–0.6, 1.4 and 1.5.)

After those, start DevTools slice 1 (plumbing). Follow the repository workflow throughout: work on a branch, fast-forward `main` after approval, and add no attribution lines to commits.
