# Oxide: history of the plan

What was planned and done in Milestones 0–5 and Phases 8–19, with the measurements, the reasons and the numbers of the gaps (such as 14-C). **What comes next is in [NEXT_STEPS.md](../NEXT_STEPS.md)**: every gap that is still open here has its place there. Until 2026-12-25 this file was `NEXT_STEPS.md`, and it is kept as it was written; branch names and "open" marks are from their time.

Written 2026-12-16 after reading `HANDOFF.md`, `README.md`, the root `Cargo.toml` and `original-prompt.md`, and spot-checking the code at `f88eba0`. It turns HANDOFF §8 into an ordered plan with a definition of done for each item. HANDOFF stays the reference for how things work; this file is the plan for what to do next.

> **Status (2026-12-24):** Milestones 0–3 are done, except 1.6 (sandboxing on macOS and Linux). **Phase 8 (real sites: Google and YouTube) is done as far as it goes, on branch `phase8`. Phase 9 (video playback) is done as far as it goes on branch `claude/phase9-464684` (MSE + progressive MP4 with picture, sound, controls and fullscreen; YouTube plays from the start, blocked past ~60 s / unbuffered seeks by site attestation). Phase 10 (speed, Web Workers, paint and CSS gaps) is done as far as it goes on branch `claude/phase10-7bb558`: benches, profiler, mimalloc, hang-bar fix, dedicated Workers, YouTube byline and badges, transition/animation events. Phase 11 (V8 replaces Boa) is done on branch `claude/phase11-5ab637`: YouTube's results show in 2.9 s instead of 11.1 s. Phase 12 (real-site compatibility) and Phase 13 (YouTube's watch page, memory) are done and on `main`. Phase 14 (using websites) is done and on `main`. Phase 15 (stronger security) is done and on `main`. Phase 16 (everyday features) is done on branch `claude/phase16-e4c0ac`. Phase 17 (smoothness) is done and on `main`. Phase 18 (settings) is done and on `main`. Phase 19: 19-1 is done on branch `claude/phase19-511c40`. Next: 19-2.** The limits of Phases 6, 7, 9 and 11 are listed in HANDOFF §6c, §6d, §6f, §6h and §8.1. Entries about Boa in Phases 8 and 10 are history. Items marked ✅ were done after this plan was written; the "Where the project stands" section below describes the starting point.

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
- ✅ Backstop for renderer *threads* (`OXIDE_SINGLE_PROCESS`), which can't be killed: a time limit of 20 s of script per task ends runaway loops (since Phase 11; Boa counted loop iterations).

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
- ✅ iframe content composited in paint order, srcdoc frames with their parent's origin (Phase 14); `target=_top`/`_blank` links in frames;
- non-blocking dynamic `import()` (today it blocks the page while the module loads);
- `adoptedStyleSheets`, `:defined`, `slotchange`, customized built-ins, shadow trees in DevTools;
- double/triple-click selection, `window.getSelection()`, `<select multiple>`, textarea Up/Down by visual lines;
- WebSocket `bufferedAmount` back-pressure;
- testing with a real IME and clipboard (the plumbing has unit and integration tests, but was not driven by hand).

## Phase 8 — Real sites: Google and YouTube

Goal: https://www.google.com/ (homepage and `/search?q=…`) and https://www.youtube.com/ (home page: masthead, guide, chips, a grid of real thumbnails; not playback) load fully. Done on branch `phase8`, one commit per blocker, each with a reduction test (`crates/oxide-js/src/compat_tests.rs` for Web APIs; layout, core and css tests next to their code). HANDOFF §6e describes what was built.

**How the gaps were found.** `oxide --dump <url> --js`, which now behaves like a tab: it follows script navigations, lays each snapshot out and sends the page its geometry, can resize the viewport after load (`--resize`), lists requests (`--net`) and evaluates expressions in the settled page (`--eval`). The real app was checked with window screenshots. Uncaught errors carry Boa's `line:col` and a stack; the site scripts were fetched and read at those positions. YouTube catches errors inside its scheduler and hands them to `yt.logging.errors.log`, so some blockers were found by calling the stuck component from `--eval` (the rich grid's `reflowContent()`), or with a temporary stack-logging hook in the prelude (never committed).

### Where it stands (2026-12-18)

- **Google homepage:** renders fully in the app. Google serves Oxide its basic-HTML homepage, not the one Chrome gets.
- **Google search:** the JS check page now runs to the end (it sets its `SG_SS` cookie and reloads). Google then answers **429 with its `/sorry` reCAPTCHA page**, and the "I'm not a robot" widget renders in its iframe. Per HANDOFF §8.2, Oxide doesn't disguise itself or try to get around the bot check; the legitimate path is the user solving the captcha. That needs **Web Workers** (`Worker is not defined` inside the reCAPTCHA frame), which Oxide doesn't have yet.
- **YouTube home:** the app boots (Polymer + ShadyDOM, ~1,600 elements). The masthead renders with its logo, icons, search box and Sign in, and the home feed shows the "Try searching to get started" nudge, which is what YouTube gives a signed-out visitor without history (Chrome shows the same; there is no video grid to show). The mini-guide (Home/Shorts/Subscriptions/More) is built and laid out but doesn't paint its labels (open, below).
- **YouTube search results** (`/results?search_query=…`, where a signed-out visitor does get a thumbnail grid): the results now show (20 `ytd-video-renderer`s, page ~7,800 px tall) with thumbnails (loaded as they near the viewport), titles, duration and "New"/"4K" badges, the summary card and the Shorts shelf. The channel name and view-count lines are built and laid out but not painted (22, below).
- **Load time:** YouTube's 9.8 MB `m=late,app` bundle now takes ~4 s (parse 2.2 s, compile 0.8 s, run 1.1 s; it took ~18 s to parse and compile before Boa's scopes were fixed). In the app the results' text shows ~10 s after opening the page and thumbnails by ~20 s; the renderer then keeps one core busy ~18 s more running YouTube's scheduled jobs, and the logo and icons appear at ~28 s (14, below).

### Gap analysis, in the order things blocked

| # | Site | Symptom | Cause | Status |
|---|---|---|---|---|
| 1 | YouTube | The broker thread panicked (`index out of bounds` in `Document::node`) | A renderer's canvas frame named a node newer than the browser's copy of the DOM; the broker indexed with it unchecked | ✅ DOM sent before canvas frames; `Document::get_element` for untrusted ids |
| 2 | Google | Search stops at a 19-element page asking to navigate to `…&sei=…` | Google's JS check (a script VM sets `SG_SS` and reloads); `--dump` didn't follow script navigations | ✅ followed; Google then answers 429 + reCAPTCHA (see 15) |
| 3 | YouTube | `TypeError` in an inline script (5:369) | No `performance.timing` | ✅ `Performance` (timing, navigation, marks/measures, entries) |
| 4 | YouTube | `TypeError` in `webcomponents-all-noPatch.js`, then `Window is not defined` | ShadyDOM (forced on by YouTube) patches every interface prototype; there was no `CDATASection`, `ProcessingInstruction` or `Window`, and every element was a bare `Element` | ✅ platform-shaped interfaces, `DocumentFragment` as a Node, real `<template>.content`, `Window` |
| 5 | YouTube | ~24 × `not a callable function` in `_nameChanged` | String reflectors for `async`/`defer` sat on `Element.prototype`; Polymer only adds its own `async()` when the base lacks one | ✅ reflectors moved to their interfaces |
| 6 | YouTube | `Range is not defined`, `AnimationEvent is not defined` | Missing interfaces (named in type metadata) | ✅ `Range`/`StaticRange`/`Selection`, real `compareDocumentPosition`, ~17 event interfaces |
| 7 | YouTube | `not a callable function` in template code; `cannot set non-writable property: style` | `el.attributes` was an array of plain objects; `el.style = …` threw | ✅ live `NamedNodeMap`/`Attr`; `style` forwards to `cssText` |
| 8 | YouTube | The rich grid stayed empty, no error | Promise rejections vanished (no tracking); the grid lays out only from `ResizeObserver`, a no-op | ✅ `unhandledrejection` + logging; `ResizeObserver` from layout geometry |
| 9 | YouTube | Icons and logo were grey boxes | No inline `<svg>` rendering | ✅ rasterised with resvg by the broker |
| 10 | YouTube | Icons washed out | A `z-index: -1` backdrop painted over in-flow content | ✅ negative z-index paints under its stacking context's content |
| 11 | YouTube | Mini-guide empty; `/youtubei/v1/guide` answered 400 | `screen.height` was 691.25; the API wants an int32 | ✅ window and screen sizes are whole pixels |
| 12 | YouTube | Animated guide path waited for `transitionend` forever | `CSS` global missing; YouTube animates only if `CSS.supports('clip-path', …)` | ✅ `CSS.supports` answers for what Oxide implements (no clip-path), `CSS.escape` |
| 13 | Google | In the app, the check died with `RuntimeLimitError: reached the maximum stack size` | Boa's default value stack (10,240 values) | ✅ raised to 1 Mi values |
| 14 | YouTube | Slow load: the page stays busy ~25 s | (a) Boa's scopes found names with a linear scan, so a function with N `var`s parsed and compiled in O(N²); YouTube's bundle is one function: 8.3 s parse + 9.4 s compile. (b) After it, ~18 s of YouTube's scheduled jobs (timer callbacks) run in Boa's interpreter. Measured: natives take ~1% of that, the prelude's DOM layer a minority (its time includes the callbacks it runs), publishing snapshots <5%; debug assertions in dependencies make no difference | (a) ✅ `vendor/boa_ast` patch: 2.2 s + 0.8 s; per-script timings are logged ("slow script"). (b) profiled (an in-process sampler: samply needs xperf and admin on Windows): Boa's GC took ~27% of the busy time, because it collected again at 1.43× the live heap; `vendor/boa_gc` lets it grow to 2× (GC ~13%, CPU 35.7 s → 28.5 s, logo at ~24 s instead of ~28 s). The rest is spread over ordinary interpreter work (calls, `Function.prototype.apply` ~20% inclusive, property get/set, iterators): no single hot spot left |
| 15 | Google | reCAPTCHA can't be solved | `Worker is not defined` in the reCAPTCHA frame | open: dedicated Workers (a second Boa runtime per worker in the renderer, `postMessage` between them) |
| 16 | YouTube | Search results built but not shown | The results container's `hidden="[[data.hideContents]]"` binding got a truthy value. YouTube's binding sanitizer (polymer-resin) passes falsy values through with `v \|\| v === document.all ? check(v) : v`; `document.all` was undefined, so `undefined` was "sanitized" into the placeholder `"zClosurez"` | ✅ `document.all` is a real `[[IsHTMLDDA]]` `HTMLAllCollection` (Boa's Annex B support) |
| 17 | YouTube | Mini-guide entries don't paint | Built and laid out (64×46 each), `yt-icon` hidden by YouTube in its `rail` style, the label span laid out (27×16) but not painted | open |
| 18 | YouTube | Small paint differences | Search box missing its rounded left end and the voice-search button; `Rect '' has an invalid 'width'` warnings from SVGs with empty sizes | open |
| 19 | all | Transition/animation events never fire | No CSS transitions or animations (values jump; `transitionend`/`animationend` never come) | open: fire the events from the broker's restyle diff even before animating |
| 20 | YouTube | Home has no video grid | Not a bug: signed-out visitors without history get the nudge in Chrome too | n/a |
| 21 | YouTube | Search results have no thumbnails, channel names or view counts | Four causes. (a) Template contents shared the page's `ownerDocument`, so Polymer's `<dom-repeat>`s (built with `content.ownerDocument.createElement`) upgraded at once and read `[[…]]` binding text as data. (b) YouTube always loads the W3C IntersectionObserver polyfill, which replaced Oxide's observer because there was no `IntersectionObserverEntry`; `rootMargin: '10%'` was also read as 10 px. (c) The thumbnail `<img>` (no `src` yet, `visibility: hidden`) had no geometry, so no observer could see it. (d) Images added by scripts were never fetched, and no `<img>` ever fired `load`, which YouTube waits for before showing a thumbnail | ✅ inert template contents owner document; `IntersectionObserverEntry` and percentage margins; geometry for hidden and empty boxes; the broker fetches images pages show and answers with `load`/`error` and natural sizes |
| 22 | YouTube | Channel name and view-count lines don't paint | In the DOM and the laid-out tree with text (`ytd-channel-name` → "Welyn", `#metadata-line` → "226K", "21h ago"), color #606060, but nothing is painted; the channel avatar shows only a sliver | open: likely a clip or zero-size box around the byline (compare their boxes with `--dump` geometry) |

### What's left

Phase 8 stops here. Its open gaps (14b, 15, 17, 18, 19, 22) move to **Phase 10**, below.

## Phase 9 — Video playback

Goal: `<video>` plays on any website, mainly YouTube's watch page (`/watch?v=…`): picture, sound, the site's own controls (play/pause, seek, volume, fullscreen) and its events. Built on branch `claude/phase9-464684` (cut from `phase8`, which is what makes YouTube's app boot at all). HANDOFF §6f has the architecture and what was built.

**How the gaps were found.** `oxide --dump https://www.youtube.com/watch?v=jNQXAC9IVRw --js --net --settle 30000 --timeout 300` with `OXIDE_LOG=info,js=debug`. The first run showed the player's error text ("Your browser can't play this video") and its QoE report (`error=…html5.missingapi::…nocodecs.1`). A second run used a temporary logging `MediaSource` stub in the prelude (never committed) that answered `isTypeSupported` for H.264 and AAC in MP4: it printed every capability probe, every `addSourceBuffer` and every `appendBuffer` size, and `--net` showed the media requests. A small Media Foundation probe (`MFTEnumEx` per codec) listed the OS decoders on the dev machine.

**Where it stands (2026-12-19).**
- **YouTube watch page:** plays picture and sound from the start; play/pause, mute and volume work through YouTube's own controls (verified headless with `--eval` clicking `.ytp-play-button` etc., and visually in the app).
- **Progressive MP4 pages:** `<video src=…mp4>`, `<audio src>` and `<source>` play over broker byte-range requests (`moov` at start or end of file), verified with unit tests (real H.264/AAC) and headless against MDN's `flower.mp4`.
- **Site protection (not worked around):** SABR responses carry `STREAM_PROTECTION_STATUS` (UMP part 58) = 2 (attestation pending) from the start and 3 (required) after a seek outside the buffered range; seeks there get no media and after ~60 s the player stops itself (removes `src`, shows "Something went wrong"). Oxide never contacts YouTube's WAA endpoints (`jnn-pa.googleapis.com`); Chrome sends a 92-byte PO token in the SABR streamer context, Oxide a 10-byte placeholder. Likely needs IndexedDB / Web Workers / `crypto.subtle` for the PO-token minter; this is the user's decision for a later phase.

### Gap analysis, in the order things block

| # | Symptom | Cause | Status |
|---|---|---|---|
| 1 | YouTube's player shows "Your browser can't play this video" 28 ms after it starts | No `MediaSource`; `canPlayType` answers `""` for everything (`html5.missingapi`, `nocodecs`) | ✅ `MediaSource`, `SourceBuffer`, `HTMLMediaElement` and `oxide-media` |
| 2 | With a stub MSE, the player probes ~40 types and picks `video/mp4; codecs="avc1.4D400C"` + `audio/mp4; codecs="mp4a.40.2"` when only those answer yes; it also asks about `vp09`, `av01` and `opus` | `isTypeSupported` must answer for what Oxide can really demux and decode, including YouTube's extra parameters (`width`, `height`, `framerate`, `bitrate`, `channels`, `eotf`); nonsense values like `width=99999` or `eotf=catavision` must answer no | ✅ MIME/codec parser + runtime `MFTEnumEx` capability probe |
| 3 | Media requests work: SABR `POST …googlevideo.com/videoplayback?…sabr=1` answers 200 (UMP framing, parsed by the player in JS); the player appends a 739-byte video and a 632-byte audio init segment, then ~100–160 KB media segments | Nothing: the network path already works through `fetch` (and now `Response.body` Streams) | ✅ (found working; Streams API added so YouTube uses the fetch streaming path) |
| 4 | After three media segments the player stops fetching and calls `endOfStream()` every second | `SourceBuffer.buffered` stays empty and `currentTime` never moves, so the player sees nothing buffered and nothing playing | ✅ real `SourceBuffer`s (`oxide-media` fMP4 demux, `TrackBuffer`, ranges, `remove`, `timestampOffset`, append windows) |
| 5 | Nothing could be shown even with samples | No decoders. Media Foundation on Windows 11 has software MFTs for H.264, HEVC, VP9, AV1, AAC, Opus and MP3 on the dev machine (VP9/AV1/HEVC come from Store extensions, so presence varies) | ✅ Media Foundation H.264 and AAC decoders in the sandboxed renderer |
| 6 | No picture | `<video>` is a plain 300×150 replaced box, never painted by node | ✅ `MediaHub` + NV12→RGBA on CPU + stable texture id re-uploaded in place (`object-fit: contain`), overflow clips on positioned descendants |
| 7 | No sound | No audio output in the browser process | ✅ WASAPI shared-mode output in the browser process; audio device is the master clock (rates ≠ 1 run on wall clock, muted) |
| 8 | Player UI doesn't advance | No media events (`loadedmetadata`, `canplay`, `playing`, `timeupdate`, `waiting`, `seeking`/`seeked`, `ended`, `volumechange`, `ratechange`) and no real `currentTime`/`readyState`/`paused` | ✅ full media events, clock sync, `pointer-events: none` and pointermove/mouse coordinates |
| 9 | Fullscreen button does nothing | `requestFullscreen`, `document.fullscreenElement`, `fullscreenchange` and `:fullscreen` aren't implemented (only a no-op `exitFullscreen`) | ✅ `:fullscreen`, Fullscreen API (+webkit aliases), gesture-gated zen mode (no frame fullscreen yet) |
| 10 | Plain `<video src=…mp4>` pages | No progressive loading: media bytes need range requests through the broker, outside `fetch` | ✅ `AttachUrl`, broker byte-range `MediaFetch`/`MediaData`, `scan_top_level` + `parse_moov` (`moov` at start or end) and `<source>` fallback |
| 11 | Plain `<video src=…webm>` pages | No WebM (Matroska) demuxer; VP9/Opus decode depends on the OS having those MFTs | open (after MP4) |
| 12 | YouTube attestation VM overflowed Boa's 1 Mi value stack; player fell back to XHR path without Streams | Missing Streams API (`ReadableStream`/`Response.body`) and 1 Mi value stack limit | ✅ Streams API + `Response.body`, Boa value stack raised to 4 Mi, `--wait` added to `--dump` |
| 13 | YouTube stops after ~60 s and unbuffered seeks get no media ("Something went wrong") | Site protection (not worked around): SABR carries `STREAM_PROTECTION_STATUS` (UMP part 58) = 2 then 3; Oxide never contacts `jnn-pa.googleapis.com` WAA endpoints and sends a 10-byte placeholder instead of Chrome's 92-byte PO token | open (user decision: likely needs IndexedDB / Web Workers / `crypto.subtle`) |
| 14 | YouTube's control bar doesn't paint in the app; `f` shortcut ignored | Control bar is laid out but not painted (same family as Phase 8 gap 22); fullscreen request goes to `<html>` as in Chrome | open (moves to Phase 10 alongside gap 22) |

Out of scope: EME/DRM (Widevine). Only content that plays without DRM is the target, and nothing here special-cases a hostname.

## Phase 10 — Fast page loads, and what Phase 8 left

Goal: real sites load fast. YouTube should show its content in a few seconds (today text shows at ~10 s and the logo at ~24 s) without keeping a core busy afterwards, and the hang bar should never appear on a normal page. Built on branch `claude/phase10-7bb558` (cut from `claude/phase9-464684`); HANDOFF §6g has what was built.

### Where it stands (2026-12-21)

- **Speed: partly.** Benchmarks and an in-process profiler exist now. mimalloc cut the page thread's busy time on YouTube from 15.8 to 14.6 s and made parsing, style and layout 25–45% faster. The hang bar no longer misfires on long script compiles. But YouTube still keeps the page thread busy ~17 s, almost all of it in Boa's interpreter (54% timers, 20% promise jobs, 17% scripts) and its GC (~22%). The user chose to vendor and patch Boa (below); four patches are in, with large gains on the paths they target but no step change on YouTube, whose profile is flat.
- **Web Workers: done** (dedicated workers, structured clone, ports across threads, `importScripts`, `blob:`). reCAPTCHA's worker now starts with no errors; solving the captcha is left to the user in the app.
- **YouTube attestation: still stops after ~45–60 s.** Its PO-token path doesn't need Workers, IndexedDB or `crypto.subtle`: it runs Google's BotGuard VM on the main thread and would then call WAA over XHR, which Oxide never reaches. Next is finding which standard behaviour the VM misses in Boa, without working around the check.
- **Paint: byline and badges fixed;** the mini-guide is YouTube's own icon-only design. The control bar, a duplicate byline and the search box remain.
- **Transitions/animations:** the events fire on time; values don't animate yet.

### The JavaScript engine: vendored and patched Boa (chosen 2026-12-21, replaced by V8 in Phase 11)

`vendor/boa_engine` (0.22.0, commit `b55fa97`) carries marked patches, each with spec checks in `crates/oxide-js/src/engine_tests.rs` and Boa's 1,098 unit tests passing:

| Patch | Effect (A/B, criterion) |
|---|---|
| Declaration names in hash sets | 40k vars + 40k functions: 6.8 → 5.3 s |
| Array iterator fast path (for-of, spread, destructuring) | `for_of_array` −40% |
| `apply` copies dense argument arrays | `apply_calls` −5% |
| Own data property updates write the slot | `mega_set` −9…−28% |
| (rejected) inline native-call arguments | 7% slower with mimalloc |

Not moved: plain calls, method calls, closures, native calls. YouTube's profile after the patches: GC ~22%, parse ~11%, `apply` re-entering the interpreter, property lookups, iterator results its ES5 code asks for with `.next()`. Next in this route (the GC threshold is now 3×): `boa_parser`, lazy compilation, lazy `prototype` objects, then the dispatch loop. The options considered when choosing:

| Option | Gain on YouTube (estimate) | Cost and risk |
|---|---|---|
| Keep Boa, vendor `boa_engine` and patch it (lazy function compilation; fewer allocations per call; `apply` and array-iterator fast paths; cheaper closures; `HashSet` instead of `Vec::contains` in declaration instantiation) | ~1.5–2× in the interpreter; parse+compile of big bundles mostly deferred | A 154k-line copy under `vendor/` (as with `boa_ast`/`boa_gc`) with small marked patches; must be rebased on each Boa release |
| Raise Boa's GC threshold to 3× live (one-line `vendor/boa_gc` change) | GC 4.8 → 3.2 s per YouTube load | Peak heap ~365 → ~500 MB per such tab |
| Switch to QuickJS-ng (rquickjs) | Several times faster interpreter, low memory | Rewrite `oxide-js`'s natives (~1.7k lines) and Boa-specific parts (`[[IsHTMLDDA]]` for `document.all`, module loader hooks, job queue, unhandled rejections); C dependency built with `cc`; the prelude and worker JS stay |
| Switch to V8 (rusty_v8) | JIT: an order of magnitude on hot code | Same rewrite; a large prebuilt C++ static library, slower builds, sandbox review of a JIT in the renderer |

**Measured since (2026-12-22):** a trial ran the unmodified browser on all three engines. YouTube's results took 11.1 s of loading on Boa, 4.1 s on QuickJS-ng and 2.5 s on V8. It recommended V8, and the user chose it: Phase 11, below. See [docs/js-engine-trial.md](js-engine-trial.md).

### Gap analysis

| # | Symptom | Cause | Status |
|---|---|---|---|
| M4 | No way to measure speed changes | — | ✅ `crates/oxide-bench` (criterion, generated fixtures), run once in CI with `-- --test` |
| 14b | YouTube busy ~18 s after load | Boa's interpreter and GC; the Windows heap took ~27% | partly: mimalloc (heap ~27% → ~10%); profiler `OXIDE_SAMPLE`; four Boa patches (above); GC threshold 3× (GC 4.8 → 3.2 s per load); parser and lazy compilation next |
| — | "Page isn't responding" could appear on a normal page | Pings were answered only between tasks; a multi-second compile, or initial scripts, held them | ✅ inbox thread answers pings when the page made progress, is idle or is compiling |
| 15 | `Worker is not defined` (reCAPTCHA) | No workers | ✅ dedicated workers; reCAPTCHA's worker starts; the captcha itself is the user's to solve |
| — | `crypto.getRandomValues` weak | `Math.random()`, 8 bits per element | ✅ OS CSPRNG |
| 22 | Results byline and view counts don't paint | Percentage `max-width` resolved against 0 px while sizing intrinsically, so flex items were 0 px wide | ✅ |
| — | Verified badges: big black circles | Flex items didn't shrink below their own width; `width: 100%` SVGs weren't compressible; CSS `fill` ignored | ✅ |
| 17 | Mini-guide labels don't paint | YouTube hides them (`no-labels`, `hidden`), in Chromium too | n/a |
| 19 | `transitionend`/`animationend` never fire | No transitions | ✅ events from the restyle diff (values don't animate) |
| P9-14 | Watch-page control bar doesn't show | Lays out with YouTube's CSS in a reduction; no box in the live page | open: needs a hover check in the app |
| — | Duplicate byline above the channel row (results) | YouTube's `isBylineHidden(data, radioMeta)` reads `noByline` without depending on it; Oxide sets bound properties in a different order | open |
| 18 | Search box end and mic button; duration badges paint twice | not investigated | open |
| P9-13 | YouTube stops after ~45–60 s | BotGuard VM likely fails or stalls in Boa; WAA endpoints never called | open (no workaround; find the missing standard behaviour) |

### What's still slow or different from Chrome

- YouTube: ~17 s of page-thread work per load (Chrome: a few hundred ms of JIT-compiled work); parse ~4–5 MB/s; GC marks the whole heap 25 times per load.
- Style: no Bloom filter or incremental restyle after DOM mutations (`style/large` ~1 s for 12k elements × 3k rules).
- Workers: no fetch/XHR, IndexedDB or WebSockets inside workers; no module or shared workers; transferred ArrayBuffers are copied, not detached; ~~a worker stuck in a loop runs until Boa's loop limit~~ (Phase 11: `terminate()` stops it).
- Transitions don't animate values; no `transitioncancel` or `animationiteration`.

## Phase 11 — V8 replaces Boa

Goal: YouTube in a few seconds, with nothing else getting worse. Done on branch `claude/phase11-5ab637`; HANDOFF §6h has the design, limits, checks and full measurements.

| YouTube results, median of 7 | Boa | V8 |
|---|---|---|
| First result shown | 5.29 s | 2.03 s |
| All 20 results shown | 11.14 s | 2.86 s |
| Page thread CPU | 14.34 s | 1.59 s |
| Renderer's peak memory | 1,156 MB | 311 MB |
| `oxide.exe` | 26.1 MB | 64.7 MB |

**Open, in the order worth doing:**

| # | Gap | Notes |
|---|---|---|
| 11-1 | ✅ (Phase 12) Plain MP4 files freeze after ~10 s | Existed before V8. `media.w3.org/2010/05/sintel/trailer.mp4`: `readyState` falls to 2, nothing more is buffered. YouTube (MSE) isn't affected |
| 11-2 | ✅ (Phase 12) Missing DOM features that break real sites | `defaultChecked` setter (react.dev, DuckDuckGo), `CSSStyleSheet` constructor and `adoptedStyleSheets` (MDN), `form.elements.namedItem` (Reddit), `reportError`, `DOMTokenList`, iterable `document.fonts` |
| 11-3 | ✅ (Phase 15) Monthly V8 updates | For security. By hand today (README, "Updating V8"); a scheduled CI job could open the update |
| 11-4 | ✅ (Phase 15) The sandbox doesn't cut off the network or reading the user's files | Known since Phase 5; matters more now that pages run through a JIT |
| 11-5 | Transferred `ArrayBuffer`s are copied, not detached | V8 has `ArrayBuffer.prototype.transfer` |
| 11-6 | Progressive WebM | "unsupported media format" |

Not touched, and not changed by V8: the watch page's control bar, the duplicate byline, animated values, incremental restyle.

## Phase 12 — Real-site compatibility

Goal: popular sites load and work. 24 pages were surveyed with one release build before the work and one after it (2026-12-22, `oxide --dump <url> --js`), and what broke most of them was fixed first. Done on branch `claude/phase12-934850`; HANDOFF §6i has the causes, the design and the checks.

| Site | Before | After |
|---|---|---|
| react.dev | "client-side exception" page | loads, no errors |
| nextjs.org/docs | "couldn't load" page | loads, no errors |
| npmjs.com package page | blank | loads, no errors |
| reddit.com/r/rust | blank | posts show; one error from its video player, Google sign-in refused |
| x.com | blank | login page shows; Google sign-in refused |
| twitch.tv | error page | channel list shows, no errors |
| imdb.com title page | content, then replaced by an exception | loads, no errors |
| bbc.com/news | content, but its app had crashed | loads, no errors |
| developer.mozilla.org | content; menus and search broken | loads, no errors |
| instagram.com | partial login page | login page, no errors |
| github.com repository | loads, 5 errors | loads, no errors |
| theguardian.com | loads in 29 s, two modules failed | loads, no errors |
| g1.globo.com | loads, 4 kinds of error | loads; errors left are an ad script's and its own server's (no CORS headers on a 404) |
| open.spotify.com | loads, not signed in | the same; a React hydration error |
| youtube.com results | loads | loads |
| youtube.com watch page | plays; player stuck in the page's placeholder | plays in its real place |
| linkedin.com | loads | loads; one of the two versions it serves can't be scrolled (12-3) |
| Wikipedia, Hacker News, Google home | load | load |
| mercadolivre.com.br | asks for an account check | the same, script error gone |
| duckduckgo.com results | script error on its bot check | bot check shows: **blocked** |
| stackoverflow.com | Cloudflare check: **blocked** | the same |
| amazon.com search | HTTP 503: **blocked** | the same |

"Loads" means the main content is there and no script failed. It doesn't mean every control was tried or that the page looks as in Chrome. Bot checks were left alone.

| YouTube results, median of 5, alternating | Phase 11 | Phase 12 |
|---|---|---|
| First result shown | 2.32 s | 2.39 s |
| All 20 results shown | 3.2 s (4 runs; one never got there) | 3.38 s |
| Page thread CPU | 2.00 s | 2.27 s |
| Renderer's peak memory | 303 MB | 435 MB |

Both builds are slower than Phase 11's own figures (2.03 s and 2.86 s) by about the same amount: the page or the network changed, not the engine. The extra memory is mostly not explained yet; a second copy of the page's 4 MB of CSS, which `getComputedStyle` needs in the renderer, is the likely part (12-4).

**Open, in the order worth doing:**

| # | Gap | Notes |
|---|---|---|
| 12-1 | YouTube's watch page still looks wrong in places | A grey box beside Subscribe, no title, a stretched "verified" badge, a missing control bar. Which layout the page ends in varies from load to load |
| 12-2 | Scripts can't reach into same-origin and `about:blank` frames | `contentWindow` only has `postMessage`. Ads need it (globo's error), and so do some editors and payment forms |
| 12-3 | One version of LinkedIn's front page can't be scrolled | Its shell has `overflow: clip` and Oxide gives it the height of the window. Not from this phase's layout changes; the cause isn't known |
| 12-4 | Memory: +130 MB on YouTube | Measure first, then share or drop the renderer's copy of the rules |
| 12-5 | Progressive WebM | "unsupported media format" (was 11-6) |
| 12-6 | API stubs that do nothing | `element.animate()`, the clipboard, `insertRule` keeps selectors Oxide doesn't know, a select's `selectedIndex = -1` isn't drawn |
| 12-7 | Google's sign-in script | `accounts.google.com/gsi/client` answers 403 to Oxide's user agent and 200 to Chrome's. Their choice, not a bug; Oxide keeps saying what it is |

Next to these, and separate pieces of work: a Web Platform Tests runner (the reductions in `compat_tests.rs` show how much small gaps cost), 11-3, 11-4 and 11-5 above, and incremental restyle.

## Phase 13 — YouTube's watch page, and memory

Goal: the watch page looks and works right, and YouTube's memory comes back down. Done on branch `claude/phase13-a5b353` (2026-12-22); HANDOFF §6j has the causes, the design and the checks.

| Watch page | Before | After |
|---|---|---|
| Title | missing | shows |
| Grey box beside Subscribe | there | gone |
| "Verified" badge | stretched | right size |
| Control bar | missing | shows on hover |
| Player's size | varied from load to load | the same in every load checked |
| Play/pause, time, mute and volume, fullscreen and Esc | couldn't be reached | work |
| Seeking | couldn't be reached | works in the part that has loaded (13-1) |
| Playback past about 48 s | stops | stops (13-1) |

| YouTube results, medians, alternating | Phase 11 | Phase 12 | Phase 13 |
|---|---|---|---|
| Complete loads of 10 | 5 (its renderer crashed in the others) | 10 | 10 |
| First result shown | 2.02 s | 2.15 s | 2.09 s |
| All 20 results shown | 2.68 s | 2.89 s | 2.92 s |
| Page thread CPU | 1.66 s | 1.86 s | 1.83 s |
| Renderer's peak memory (range) | 308 MB (301–404) | 423 MB (413–428) | 345 MB (334–370) |

The time added since Phase 11 is mostly work it didn't do: `getComputedStyle` answers for real (~50 ms) and scripts can force a layout (~40 ms).

The Phase 12 survey was run again on both builds: no site lost content and the script errors are the same. Reddit and IMDb show less text because `-webkit-line-clamp` now works; LinkedIn's page can be scrolled in both of its versions (12-3).

Closed: 12-1, 12-3, 12-4.

**Open, in the order worth doing:**

| # | Gap | Notes |
|---|---|---|
| 13-1 | YouTube stops at about 48 s with "Something went wrong" | Its server refuses the rest of the video (HTTP 403). The Phase 12 build stops at the same point on the same day, so it's YouTube's attestation again, not a bug here. Not worked around |
| 12-2 | Scripts can't reach into same-origin and `about:blank` frames | As in Phase 12 |
| 13-2 | One load in about 60 ran away: YouTube kept loading results (196 of them, 15 s of CPU) | Seen once in a build made during this phase, never explained. Observers saw half-finished layouts then and no longer do; it hasn't come back in about 35 loads since, which is too few to be sure |
| 13-3 | `document.elementFromPoint` always answers `null`; `scrollHeight` and `scrollWidth` of an element that scrolls are its visible size | Menus, drag and drop, and lists that load more use them |
| 13-4 | A forced layout measures text by average letter widths | The page's fonts are in the browser process. A box as wide as its text can be some pixels off until the next layout |
| 13-5 | Small things on the watch page | The description's "more" is at the end of the wrong line; elements inside an SVG measure 0×0 |
| 12-5, 12-6, 12-7 | WebM, API stubs, Google's sign-in script | As in Phase 12 |

Separate pieces of work: the Web Platform Tests runner (two of this phase's bugs, `1fr` tracks and auto margins, are plain CSS that such tests would have caught), 11-3 to 11-5, and incremental restyle, which would make forced layouts cheap too.

## Phases 14–20 — the plan (14–17 registered 2026-12-23, 18–20 on 2026-12-24)

In this order. Numbers in brackets are the gaps listed above.

| Phase | Goal | Why now |
|---|---|---|
| **14 — Using websites** | Pages work when people use them, not only when they load | Phases 12 and 13 checked mostly loading; the gaps left are in clicking, menus, long lists and frames |
| **15 — Stronger security** | A page process that has been taken over can't read the user's files or use the network by itself | Before everyday browsing or signing in to accounts: pages run through a JIT now |
| **16 — Everyday features** | Downloads, ad blocker, WebM video, an installer | What people miss first when they use Oxide every day |
| **17 — Smoothness** | Only what changed is restyled, laid out and painted again | Every change to a page still restyles all of it |
| **18 — Settings** | Everything about the browser can be changed from a settings menu, and the ad blocker has a real pop-up | Almost nothing can be changed today: two ad blocker switches are saved, the rest is fixed in code |
| **19 — First release** | Other people can install Oxide | Better once it feels smooth and can be set up to taste |
| **20 — More of the web** | IndexedDB, HTTP/3, picture-in-picture, tab previews | Fewer sites need these than what comes before |

Linux and macOS are **not a priority** (the user, 2026-12-24) and have no phase: see 1.6 and Milestone 5.

### Phase 14 — Using websites

| # | Task | Done when |
|---|---|---|
| 14-1 | Hit testing and scroll sizes for scripts: `elementFromPoint`, `elementsFromPoint`, `scrollWidth`/`scrollHeight` (13-3) | They give the right answers for overlapping, clipped, scrolled and transformed boxes; menus, drag and drop and lists that load more work on real sites |
| 14-2 | Scripts reach into same-origin and `about:blank` frames (12-2) | `contentWindow`, `contentDocument` and `parent` work within an origin; other origins stay closed to them, with tests for both |
| 14-3 | Web Platform Tests runner for a chosen subset: `css/`, `html/syntax`, `dom/` | One command runs it headless; the known results are recorded, and CI fails when a test that passed stops passing |
| 14-4 | A hands-on check of about 10 sites, without signing in: search, open menus, scroll, fill in forms | A table with what works on each before and after; the most common failures are fixed |

**Done** on branch `claude/phase14-c43072` (2026-12-23). HANDOFF §6k has the design, the causes and the checks.

- **14-1:** `elementFromPoint`, `elementsFromPoint`, `scrollWidth`/`scrollHeight`, `scrollTop`, `scrollIntoView` and `offsetParent` answer from the same boxes that are painted.
- **14-2:** documents of one origin share a renderer and reach each other's `window` and `document`. Other origins, and sandboxed frames, are in another process, so there is nothing to reach.
- **14-3:** `cargo run --release -p oxide-wpt` runs the web platform tests; CI fails when something that passed stops passing.
- **14-4:** the table below.

**14-4, by hand in the release app** (an off-screen window, driven by real mouse and key messages; nobody signed in, nothing was submitted except httpbin's test form):

| Site | Before | After |
|---|---|---|
| YouTube, results | The page's text showed through the search suggestions | Clean; typing a search, opening a video's page and Back work |
| Wikipedia | Half-drawn icons; the search button did nothing; `#Section` addresses stayed at the top | Icons whole; live suggestions and Enter work; sections are scrolled to |
| GitHub, a repository | "About" lay over the files; the Products and Code menus didn't open | Laid out right; both menus open |
| BBC News | The menu button did nothing; the news was missing at first sight | The menu opens; the news shows |
| g1.globo, The Guardian | The page showed through menus and the cookie banner | Clean |
| Reddit | No highlights, Join button or sort row; scrolling ended in "error loading the next page" | They show; scrolling keeps loading (3 → 27 posts) |
| MDN | Search box over the page, black blocks | Laid out right; the search dialog opens with live results. The header's search button is still drawn wrong |
| Next.js docs | The article was missing; the search dialog was half outside the window | Both right; Enter opens a result |
| react.dev | The page showed through the search dialog | Clean |
| IMDb | The page showed through popups and the search list | Clean; a search leads to its results |
| Twitch | No category pictures; the home page couldn't be scrolled | Pictures show; it scrolls and loads more |
| httpbin's form | Text, choices and submitting worked; the time field took no typing | All of it works |
| Hacker News | Fine | Fine |

Sites that answer Oxide with a bot check or an error: DuckDuckGo's results, Stack Overflow, Amazon, npm (at times), w3schools, GitHub's sign-up page. Not worked around.

**Web platform tests.** The commit is pinned in `crates/oxide-wpt/subset.txt`, which also names the folders. They were chosen for what broke sites in Phases 12 and 13: the cascade, variables, selectors, flexbox, positioning, the CSS object model and geometry, DOM events, nodes and ranges, and the HTML parser.

| Folder | Subtests that pass |
|---|---|
| `css/css-cascade` | 588 of 1,081 |
| `css/css-flexbox` | 1,542 of 4,813 |
| `css/css-position` | 598 of 1,611 |
| `css/css-variables` | 303 of 593 |
| `css/cssom` | 2,394 of 3,909 |
| `css/cssom-view` | 759 of 1,810 |
| `css/selectors` | 4,436 of 5,796 |
| `dom` (abort, collections, events, lists, nodes, ranges, traversal) | 6,804 of 16,557 |
| `html/syntax` | 5,831 of 6,552 |
| **All** | **23,255 of 42,722 (54%)**, in 2,189 pages |

`html/syntax` stood at 2,187 before the new parser. `dom/ranges` (149 of 5,796) weighs most among the failures.

**Regressions.** YouTube's results page, 6 loads of each build in turn (medians):

| | Phase 13 | Phase 14 |
|---|---|---|
| First result shown | 1.79 s | 1.79 s |
| All 20 results shown | 2.54 s | 2.61 s |
| Page thread CPU | 1.78 s | 2.03 s |
| Renderer CPU, all threads | 2.63 s | 3.57 s |
| Renderer's peak memory | 341 MB | 346 MB |

It takes as long, but costs more CPU: scripts that measure right after a change now get a real layout (14-A). The watch page plays, pauses and resumes; the 52 s MP4 trailer plays to its end. Both ran with the sound output at zero, so sound itself wasn't listened to again. In the Phase 12 survey no site lost content.

Closed: 12-2, 13-3, and the runner.

**Open, in the order worth doing:**

| # | Gap | Notes |
|---|---|---|
| 14-A | Forced layouts lay out the whole page | +14% page thread CPU and +36% renderer CPU on YouTube. Phase 17-1 makes them cheap |
| 14-B | ✅ (Phase 15) "Mute tab" only changes its icon | Nothing reads `Tab::muted`, so the tab still sounds. Older than this phase; small |
| 14-C | The popover API (`popover`, `popovertarget`) and `command`/`commandfor` | More and more menus use them. `inert` is only reflected |
| 14-D | Ranges (`dom/ranges`) and the selection built on them | Editors use them |
| 14-E | History: a frame's navigations aren't steps of the tab's history; `history.length` counts only the document's own entries; state is lost on reload | Also `window.open` returns `null`, and `target` naming a frame is ignored |
| 14-F | ✅ (Phases 23 and 26) `rotate` and skewed transforms aren't drawn; `scroll-behavior: smooth` jumps; pages scroll only vertically by script | |
| 14-G | ✅ (Phase 26) Grid: named lines, and items that span columns don't widen them. Flex rows' `min-content` ignores items that can't shrink. `min-width: min-content` behaves as `auto` | |
| 14-H | Right-to-left text and vertical writing: logical properties assume left to right | |
| 14-I | ✅ (Phases 21 and 26, but for namespaces) Selectors `:valid`, `:invalid`, `:target`, `:indeterminate`, `:nth-child(… of S)`, namespaces; `@scope`, `@counter-style` and `counter()` in `content`; conditions and layers on `@import` | |
| 14-J | Date and time fields have no picker and take only the ISO form | The form is shown as a hint |
| 14-K | DOM: XML documents, processing instructions, `moveBefore`, attribute namespaces, `document.characterSet` (always UTF-8), `caches`; node lists have extra array methods | |
| 14-L | Frames: `blob:` pages; stylesheets linked inside shadow trees aren't loaded; at most 6 open modal dialogs | |
| 14-M | ✅ (Phase 26, but for colours) Computed values: insets aren't resolved to pixels, values aren't always written in the standard's form | Most of what fails in `css/cssom` |
| 13-1, 13-2, 13-4, 13-5, 12-5 to 12-7 | As above | Unchanged |

### Phase 15 — Stronger security

| # | Task | Done when |
|---|---|---|
| 15-1 | ✅ The renderer's sandbox cuts off the network and reading the user's files (11-4) | A test process inside the sandbox can't open a socket or a file of the user's; video, audio and fonts still work |
| 15-2 | ✅ V8 updates (11-3) | A scheduled job prepares the monthly update for review |
| 15-3 | ✅ Messages from page processes are treated as hostile | Every message is checked against what that page may ask for, and the decoding is fuzzed |
| 15-4 | ✅ A page can't take the whole browser down with deep nesting. Found while reviewing Phase 14, and older than it: 1,000 nested `<div>`s, or thousands of nested `calc()`, `var()`, `:is()` or `:has()` (1,000 for `:has(:is(`), overflow the stack of `oxide --dump`'s browser process (CSS parsing and selectors on the `oxide-broker` thread, and the main thread after the page's scripts). Not tried in the window | Nesting is limited where HTML and CSS are parsed, as other browsers do, and hostile pages of each kind lose at most their own tab |

Done on branch `claude/phase15-b1e736` (2026-12-23); HANDOFF §6l has the threat model, the design, the check for every message and the limits. Its goal holds on Windows: a taken-over page process reads none of the user's files, has no network, and can end its own tab at most.

- **15-1:** each page process starts in an AppContainer of its own. A test shows files, sockets (loopback too), programs and the browser's memory refused inside and working outside.
- **15-2:** the workflow is written, and its script was tried here. **GitHub hasn't run it**; that takes `main`.
- **15-3:** every message has its check, room for messages is limited, and thousands of random ones do no harm. Found on the way: a fetch redirected to another site gave the page its body; a `Max-Age` near the largest number ended the browser (by reading, not reproduced); a click in one tab let another open tabs; a frame could read the page around it as a style sheet.
- **15-4:** of twelve hostile pages, seven ended the old build's `--dump`; none ends the new one, nor the window.

**Regressions.** YouTube's results page, 5 loads of each build in turn (medians). It gave both builds 15 to 19 results this time, and the script watches from the start of the page, so compare the columns with each other and not with Phase 14's table:

| | Phase 14 | Phase 15 |
|---|---|---|
| First result shown | 0.96 s | 0.81 s |
| All results shown | 1.93 s | 1.79 s |
| Renderer CPU, all threads | 3.55 s | 3.30 s |
| Renderer's peak memory | 382 MB | 378 MB |
| Browser CPU | 4.09 s | 3.48 s |
| Browser's peak memory | 307 MB | 310 MB |

The differences are within what single runs vary; nothing got slower. A page process is ready after 11 ms (10 before). Of 17 pages, none lost content, and YouTube's watch page plays in both builds. nytimes.com and amazon.com show their bot checks to both.

**Open, in the order worth doing:**

| # | Gap | Notes |
|---|---|---|
| 15-A | ✅ The first run of the V8 workflow | Started by hand on 2026-12-23: it found 158.1.0 to be the newest and stopped. Trying a newer release has still not run on GitHub |
| 15-B | The browser process parses what pages send | HTML, CSS, images, fonts and SVG. Moving image and font decoding out would shrink what a hostile file can reach |
| 15-C | Renderers can make `win32k` calls and read files every program may | Media Foundation needs the first; a less privileged AppContainer doesn't help with the second (tried in Phase 25) |
| 15-D | No coverage-guided fuzzing | The message test repeats fixed seeds |
| 15-E | Canvas text can't use fonts installed for one user | The browser would have to hand them over |
| 15-F | ✅ (19-H) Text straight inside `display: table` isn't shown | Older than this phase; found with nested tables |
| 15-G | ✅ One web platform test page failed now and then | A bug of ours: a page's `load` didn't wait for its frames, so scripts found them empty by chance. 24 of 24 runs are the same now (HANDOFF §6l) |
| 15-H | ✅ `SameSite` cookies ignored who asks | Worse than noted: besides frames, any site's form or link got `Strict` and `Lax` cookies. The jar now knows the site that asks (HANDOFF §6l). Redirects over other sites count too since 18-H. Left, as in other browsers: a restored session counts as asked by the user |
| 15-I | ✅ Smaller points from the review | Untyped files must look like CSS; a process that isn't ready within 60 s is stopped; only a page on screen opens a list; one click or key is good for one fullscreen, and Escape for none; 64 MiB of CSS for a page |
| 1.6 | macOS and Linux | No confinement at all |

### Phase 16 — Everyday features ✅

| # | Task | Done when |
|---|---|---|
| ✅ 16-1 | Downloads | A file can be saved, followed, cancelled and opened from the UI |
| ✅ 16-2 | Ad blocker (`adblock`) | Filter lists load and update; it can be turned off per site |
| ✅ 16-3 | WebM video (12-5) | WebM files and streams play with sound |
| ✅ 16-4 | Windows installer | Installs, updates and removes Oxide cleanly |

How it is built, and what was checked, is in HANDOFF §6m.

**Open, in the order worth doing:**

| # | Gap | Notes |
|---|---|---|
| 16-A | ✅ (19-3) No release | The update key, the address, a certificate and a first package are the user's decisions. Without a key and address compiled in, a build never looks for updates; without a certificate, SmartScreen warns |
| 16-B | Tried only in parts by hand | Windows' own *Installed apps* page and the setup program's dialogs; opening a file, "show in folder" and Retry in the real window; nobody listened to the sound of WebM |
| 16-C | Downloads | ✅ Resume and "save as" in 19-1 (HANDOFF §6p). **Accepted:** no download over plain HTTP in HTTPS-only mode (that is what the mode is for; it can be loosened for one site), and no retry of a file that a form asked for (it would send the form again) |
| 16-D | Ad blocker | Nothing is hidden inside shadow trees. Scriptlets, replacement resources, `removeparam`, CSP, procedural and `:style()` rules are ignored. Some sites keep blank room for ads. On a very slow start, the first page may show ads until it is reloaded |
| 16-E | Several windows | ✅ 19-1: each window keeps its own tabs, and all come back (HANDOFF §6p) |
| 16-F | WebM | Opus' first and last few milliseconds that should be cut are played |
| 16-G | Links to a named frame | `<a target=name>` opens in the page itself instead of the frame. Older than this phase |
| 16-H | The update between check and start | The checked file is held open until the setup program runs, but that program opens itself again by its path to read what it carries. Another program of the same user could swap it in between; such a program could change Oxide's folder anyway |
| 16-I | Installer | ✅ Oxide can be chosen as the default browser since 19-1, to be tried on a clean Windows (19-2). Still open: updates are always whole packages, there is no switch for looking for them, an empty link stays if the user had moved Oxide's folder to another drive, and 12 libraries name their licence without its text |

### Phase 17 — Smoothness

| # | Task | Done when |
|---|---|---|
| 17-1 ✅ | Incremental restyle and layout, with a Bloom filter for descendant selectors | A small change on YouTube costs a fraction of today's ~35 ms cascade |
| 17-2 ✅ | Retained layers and damage tracking in the compositor | Scrolling a big page stays under 8.33 ms a frame |
| 17-3 ✅ | CSS values animate (transitions, animations, `element.animate()`) | Values change over time, not only the events |

**Done 2026-12-24** (HANDOFF §6n has the design and the numbers). A small change on YouTube restyles in 0.4 ms instead of 12.5; scrolling stays under 8.33 ms on a GPU and, on most pages, without one; a page at rest takes no frames.

**Open, in the order worth doing:**

| # | Gap | Notes |
|---|---|---|
| 17-A | Not tried on a real screen | How scrolling and animations feel, several monitors with different scales, a minimised window, and reduced motion switched while Oxide runs |
| 17-B | Memory | About 100 MB more on a page like Wikipedia or YouTube, for the kept boxes, fragments and scenes |
| 17-C | Still for the whole page after each change | Building and comparing boxes, the display list (1–3 ms on real pages) and sending the document between the processes (about 4 ms on YouTube) |
| 17-D | Animations, not built | (Phase 26 built `animationiteration`, `getAnimations()`, rotation and skew) `animationiteration`, `composite` and other timelines, `getAnimations()` for CSS animations, custom properties and `@layer` order in `@keyframes`, discrete transitions (`allow-discrete`), `onwebkittransitionend`, opacity on inline boxes, rotation and skew |
| 17-E | Animations, not exact | (Phase 26 gave shadow trees their own names) Clicks go where a moving box will end up. Shadow trees share the names of `@keyframes`. A frame inside a box that scales keeps its size. A script that looks at styles too often for its time budget may miss a transition |
| 17-F | ✅ (Phase 26) Web tests | `css-animations`, `css-transitions` and `web-animations` aren't in the subset |
| 17-G | Keeping the picture | Only the largest scrolling part is moved, others are painted again; at scales like 125% only steps of whole screen pixels keep it. Without a GPU, picture-heavy pages (a YouTube channel: 10 ms, 22 at worst) and full repaints (25–110 ms) miss 8.33 ms |
| 17-H | Pulsing dots | An endless animation in view is drawn at the full rate of the screen (Wikipedia: 15% of a core at 165 Hz) |
| 17-I | Some WebM files don't play (older than this phase) | Wikimedia's transcoded `Big_Buck_Bunny_4K.webm` (480p and 720p, VP9): Windows' decoder refuses it (`SetInputType`, 0xC00D36B4). Which of its tracks, and why, isn't known |

### Phase 18 — Settings

The user's request (2026-12-24): a full configuration menu, "completely customizable (in all senses)", and an ad blocker pop-up, both opened from buttons in the top bar next to the star.

**Before:** the `settings` table holds only `blocker.on` and `blocker.off-sites`. The theme and the layout are forgotten on exit. Search engine, start page, HTTPS-only, filter lists, shortcuts, colours, fonts and the order of the buttons are fixed in code. There is no page zoom. The shield left of the star opens a small panel, but it is a plain icon without a number, and the user didn't find it. Pop-ups that are blocked vanish without a word.

| # | Task | Done when |
|---|---|---|
| 18-1 ✅ | One settings store: every setting has a type, a default and a check, is saved in the profile and applies at once in every window | A setting changed in one window shows in the others and is there after a restart; a damaged value falls back to its default |
| 18-2 ✅ | Settings page (`oxide://settings`) with search and "reset", opened by a **gear in the top bar next to the star**, by Ctrl+comma and from the palette | Every setting below can be found and changed there, with the mouse or the keyboard alone |
| 18-3 ✅ | **Ad blocker pop-up**, from the shield in the top bar next to the star | The shield shows how many requests were blocked. The pop-up lists what was blocked and by which list, turns blocking off for the site or everywhere, picks the lists, takes the user's own rules and leads to the full settings |
| 18-4 ✅ | Look: themes and every colour, accent, fonts and sizes, density, corners, motion; save, import and export a theme | The whole browser window follows a changed theme without a restart |
| 18-5 ✅ | Layout: which buttons the top bar and sidebar hold and in which order, sidebar left or right, or tabs along the top; the address bar's place | Buttons can be moved, hidden and brought back, and the layout survives a restart |
| 18-6 ✅ | Keyboard shortcuts | Any command can get another shortcut; clashes are shown; a reset brings the defaults back |
| 18-7 ✅ | Behaviour: search engines (own ones too), start and new-tab page, what opens at start, downloads folder and "ask where to save", page zoom (also per site), fonts of pages, language | Each does what it says after a restart as well |
| 18-8 ✅ | Privacy and sites: cookies, HTTPS-only, clearing data on exit, autoplay, pop-ups; exceptions per site | Each can be set for all sites and for one; a blocked pop-up is announced and can be let through |
| 18-9 ✅ | Export and import all settings as one file | Another profile takes them over; the file is checked like any other untrusted input |

**Limits.** Web pages can never read or change settings: `oxide://settings` is drawn by the browser itself, like the other internal pages. The sandbox and the separation of sites are not settings. Turning off secure connections for all sites, and a downloads folder on another computer, ask first. A settings file says what it would loosen before it counts.

How it is built: HANDOFF §6o. Open:

| # | What | Detail |
|---|---|---|
| 18-A | Not tried by hand | The file and folder windows of the system (they would have opened on the user's screen), a real IME in the new text fields, shortcuts with Ctrl, Alt or Shift in the running app (covered by unit tests), AltGr on a keyboard layout that has it, several monitors |
| 18-B | "Block all" cookies | Blocks cookies only: `localStorage` still works on the page |
| 18-C | Dark pages | Sites that follow `prefers-color-scheme` go dark; a page without colours of its own stays white (`color-scheme` isn't applied to the canvas) |
| 18-D | Clearing on exit | Doesn't happen when Oxide is killed or the computer goes off. Open tabs stay, without their back lists |
| 18-E | Zoom | The address shown for a link under the pointer grows with the page. `devicePixelRatio` has the zoom, not the screen's scale (as before; both since Phase 22) |
| 18-F | "Only secure" | Its error page has no button to allow the site: that is under Privacy and sites |
| 18-G | Language | Of pages only: Oxide itself speaks English |
| 18-H | ✅ Older faults found on the way | Fixed before Phase 19: a site gets no `Strict` cookies (nor `Lax` ones for things in a page) once a redirect led over another site (HANDOFF §6l); an IP address or a trailing dot in a cookie's `Domain`; a damaged date in the list of downloads; timers with enormous delays, in workers too; the waiting wheel turn in split view; the background of `<body>` fills the page, and fields have a text colour of their own |

### Phase 19 — First release

| # | Task | Done when |
|---|---|---|
| 19-1 ✅ | The gaps of Phase 16 a new user would meet: 16-C (resume, "save as"), 16-E (every window's tabs come back), 16-I (default browser) | Each is closed or written down as accepted: below |
| 19-2 ✅ | The parts nobody tried by hand (16-B, 19-A) | Tried on a clean Windows: 19-A |
| 19-3 ✅ | The release itself (16-A) | A package is published and an installed copy updates to it. **Decided by the user on 2026-12-24:** version 0.1.0, they keep the update key, updates come from GitHub Releases, no certificate for now. How: `release/README.md`. **0.1.0 was published on 2026-12-24.** A real update from GitHub can only be tried with 0.1.1: Phase 20 |

**What 19-1 leaves** (HANDOFF §6p has the design):

| # | Area | Gap |
|---|---|---|
| 19-A | Tried in Windows Sandbox on 2026-12-24 (Windows 11, build 26100) | ✅ The setup program's dialogs, the page of Windows' settings with its one button *Set default*, and what Oxide's settings say after it; links from other programs in the open window, in one that was minimised, and with none open; *Save As* with a yes and a no; opening a file and its folder; a second window; an update while Oxide is open, which keeps tabs, windows and the choice of browser; removing it through *Installed apps*, with nothing of Oxide's left and links back in Edge. **Mended there:** a new window could reach behind the taskbar, with the buttons of its last row; a name typed in *Save As* lost its ending; Oxide opened behind other windows after installing; the setup program had no icon, and Windows wrote "oxide". **Not tried:** links from Mail and Word (the Sandbox has neither), the download of an update from a real server (19-3), the sound of WebM. One page failed once with "Site not found" right after the update; ten starts after it had no such fault |
| 19-E | The first start | ✅ One empty tab in each of the three workspaces: no demo tabs, pinned sites, history or bookmarks. **Still missing:** a way to pin a site, to make a group of tabs, and to add, name or remove a workspace. Until now only the demo had them |
| 19-F | Connections that just ended | If a server ends a kept connection at the moment Oxide asks on it again, the request fails. Other browsers ask once more on a new one, for requests that change nothing |
| 19-G | DuckDuckGo's check for bots | ✅ Its pictures show, so a person can answer it. Each square gets its height from a float; the items of flex containers and grids didn't keep their floats, and boxes as high as a share of an item had no height if the item was stretched to the height it had |
| 19-H | Photos missing on Wikipedia | ✅ Not the same cause as 19-G: a photo is loose content in a `display: table` box, and that was dropped. It gets a cell now, in tables, row groups and rows. `caption-side: bottom` works, and a table cell with hidden overflow no longer cuts off its text (Hacker News). **Still missing:** a table around a lone `display: table-cell` or `table-row` box |
| 19-I | MDN's page for a wrong address | https://developer.mozilla.org/en-US/docs/Web/CSS/table (it doesn't exist): the title is one letter wide and the text sits in narrow columns. MDN's other pages are fine |
| 19-B | Downloads | Each window has a list of its own: clearing it in one leaves the others'. The place chosen in "Save As" isn't kept over a restart: the file then finishes in that folder under its own name, or in the usual folder if the server has another file by then. If a server answers with another file, what was there is dropped before the new one has come. A signed address that has expired can't go on |
| 19-C | Save page | Only the HTML, asked for again: a page that came from a form isn't saved, nor what scripts made of it, nor its images and styles. No Ctrl+S, as many web apps have one of their own |
| 19-D | Windows | **Accepted:** a window closed more than a minute before the last one doesn't come back ("Close All Windows" is for that). Where windows were and how large isn't kept. An Oxide from before this change can't open the profile any more |

### Phase 20 — More of the web

| # | Task | Done when |
|---|---|---|
| 20-1 | IndexedDB, kept per site and cleared with the site's data | Its tests in web-platform-tests run, and a web app that needs it works |
| 20-2 | HTTP/3 (`quinn`/`h3`) | A site that offers it is loaded over it, and falls back when it is blocked |
| 20-3 | Picture-in-picture | A video plays in a small window of its own above the others |
| 20-4 | Tab previews | Pointing at a tab shows a picture of its page |

(This list was sorted anew on 2026-12-25: `NEXT_STEPS.md` has the phases as they are now. On 2026-12-30 Phase 36, the installer, became 27, and 27 to 35 became 28 to 36. Later that day "Overall internet compatibility" came in as 29, and 29 to 36 became 30 to 37. Older notes and commits use the old numbers.)

### Phase 20 as it was done (2026-12-25) — tabs you can arrange

How it is built and what was checked: HANDOFF §6q.

| # | Part | Result |
|---|---|---|
| 20-1 ✅ | A menu on every tab | Pin, mute, duplicate, move to a group or workspace, close, close others. Right button, the menu key, `Shift+F10`, or `Ctrl+Shift+M` for the tab in front. Groups and workspaces have menus too |
| 20-2 ✅ | Pinned sites | From the menu or by dragging; kept over a restart |
| 20-3 ✅ | Groups | Made, named, seven colours, folded, undone, closed. A folded group still shows the tab in front |
| 20-4 ✅ | Workspaces | Up to 50: added, named, moved, removed with a question about the tabs. `Alt+1` to `Alt+9`; the menu has all of them |
| 20-5 ✅ | Dragging | In the list, into and out of groups, onto the pins and onto a workspace's dot, in the sidebar on both sides and along the top |
| 20-a ✅ (19-F) | Ask once more when a kept connection just ended | Only for requests that change nothing |
| 20-b ✅ | Tabs know that they play sound | The icon shows, and they aren't put to sleep |
| 20-c ✅ | Double-click selects a word in Oxide's own fields | |
| 20-d ✅ | No more `image/avif` in `Accept` | |
| 20-e ✅ (16-I) | A switch for looking for updates | *Settings → General*; "Check for Updates" works without it |
| 20-f ✅ (19-I) | MDN's page for a wrong address | Named grid lines were ignored |
| 20-g ✅ | Four unused crates dropped | |


**Not in a phase, because it isn't ours to fix:** YouTube refusing the rest of a video after about 48 s (13-1) and Google's sign-in script (12-7). Oxide says what it is and doesn't work around such checks.

### Phase 21 as it was done (2026-12-25) — forms that work

How it is built and what was checked: HANDOFF §6r.

| # | Part | Result |
|---|---|---|
| 21-1 ✅ | Choosing files | Windows' own window, one or several, `accept`, dropping, `File`, `FileList`, `FormData`, multipart. Read from the disk as they are sent; the page never learns where they are |
| 21-2 ✅ | Sliders and colours | Mouse, keyboard, `min`, `max`, `step`; a picker with hue, saturation, lightness and the code |
| 21-3 ✅ (14-J) | Dates and times | A calendar for days, weeks and months, sliders for the time |
| 21-4 ✅ | List boxes | Click, Shift, Ctrl, dragging, keyboard, typing |
| 21-a ✅ (14-I) | `:valid`, `:invalid`, `:indeterminate`, `:target` | |
| 21-b ✅ (14-C) | Popovers, `command`, `inert` | |
| 21-c ✅ (12-6) | A select without a choice looks like it | |
| 21-d ✅ | Up and Down follow the lines as they are shown | Home and End too |
| 21-e ✅ (16-G, 14-E) | Names of frames and tabs | Links, forms and `window.open`, which returns the window; `opener`, `close()` |
| 21-f ✅ (19-B) | "Save As" remembers its place | A setting, *Settings → Downloads* |
| 21-g ✅ (18-F) | "Open without protection" | Only on Oxide's own error page, only for that error |

### Phase 22 as it was done (2026-12-26) — pictures as they should be

How it is built and what was checked: HANDOFF §6s.

| # | Part | Result |
|---|---|---|
| 22-1 ✅ | Moving pictures | GIF, WebP and APNG, in `<img>` and backgrounds, at their own speed and as often as they say; still when out of view or with reduced motion; memory limited |
| 22-2 ✅ | `<picture>`, `srcset`, `sizes` | `x` and `w`, `media`, `type`, `currentSrc`; another picture when window or zoom change. One function decides for browser and page |
| 22-3 ✅ | AVIF | `rusty_av1d` (BSD-2-Clause), in the page's process, like every other picture now |
| 22-4 ✅ | `object-fit`, `object-position`, `aspect-ratio` | Also in flex and grid |
| 22-a ✅ | Inset shadows | |
| 22-b ✅ | Several backgrounds, `-clip`, `-origin`, `-attachment`, `space` and `round`, radial gradient sizes | |
| 22-c ✅ | `oklch()`, `oklab()`, `lab()`, `lch()`, `color()`, `color-mix()`, `light-dark()` | Shown in sRGB |
| 22-d ✅ (18-C) | Dark pages | `color-scheme` reaches the canvas |
| 22-e ✅ | Mipmaps | |
| 22-f ✅ | Canvas: pictures, videos, patterns, shadows, `createImageBitmap` | Shut by what another origin's picture touches |
| 22-g ✅ (19-H) | Lone table cells and rows | |

### Phase 23 as it was done (2026-12-26) — find in page, history and bookmarks

How it is built and what was checked: HANDOFF §6t. What is left: `NEXT_STEPS.md`, 23-A to 23-I.

| # | Part | Result |
|---|---|---|
| 23-1 ✅ | `Ctrl+F` | Counts, marks and steps, in frames of other sites too, on a thread of its own. Pages aren't told |
| 23-2 ✅ | `oxide://history` | Every visit with its time, by day; search; delete one, those chosen, or a day |
| 23-3 ✅ | Bookmarks | Folders, `oxide://bookmarks`, a bar with menus, drag to put in order, files of other browsers in and out |
| 23-a ✅ | Words and paragraphs by clicks | |
| 23-b ✅ (14-D) | `getSelection()` is what the user sees; live ranges | Kept by the document, in Rust |
| 23-c ✅ | The address bar finishes addresses | Often and lately visited first; can be turned off |
| 23-d ✅ (14-E) | Steps of frames; `history.state` over a reload | A step needs a click, so that a frame can't trap the user |
| 23-e ✅ (14-F) | Sideways scrolling, `scroll-behavior: smooth` | |
| 23-f ✅ (19-B) | One list of downloads | Each window still runs its own |
| 23-g ✅ | Cookies and site storage by time | In all windows |

### Phase 24 as it was done (2026-12-27) — sites that keep data

How it is built and what was checked: HANDOFF §6u. What is left: `NEXT_STEPS.md`, 24-A to 24-L.

| # | Part | Result |
|---|---|---|
| 24-1 ✅ | IndexedDB | One SQLite file for each database, per site and per site at the top; 1 GiB for a site; in several windows; cleared with the rest, by time, on exit, or for one site |
| 24-2 ✅ | Workers with a network | `fetch`, XHR, WebSockets, IndexedDB, the Cache API, module workers and `import()` |
| 24-3 ✅ | The Cache API | On top of the same databases |
| 24-a ✅ (11-5) | Handed-over `ArrayBuffer`s are moved | The sender's is empty afterwards |
| 24-b ✅ | `Response.body` arrives in parts | The server waits for a page that doesn't read |
| 24-c ✅ | `import()` no longer stops the page | |
| 24-d ✅ (18-B) | "Block all cookies" blocks all storage | |
| 24-e ✅ | WebSocket `bufferedAmount` | |
| 24-f ✅ (19-C) | Saving a page takes its pictures and styles along | As the page is now, without its scripts |

### Phase 25 as it was done (2026-12-27) — private windows, permissions and passwords

How it is built and what was checked: HANDOFF §6v. What is left: `NEXT_STEPS.md`, 25-A to 25-J.

| # | Part | Result |
|---|---|---|
| 25-1 ✅ | Private windows | Everything in memory; a test looks for traces on the disk |
| 25-2 ✅ | A question for notifications and reading the clipboard | Asked once, kept per site; a click counts only after the question has stood still |
| 25-3 ✅ | Oxide Password Manager | Saves, fills, makes and changes. Each entry is locked by itself; a main password gives the store a new key |
| 25-4 ✅ | Another manager in one choice | KeePassXC, tested against a stand-in, not the real program |
| 25-5 ✅ | Import and export | Chrome and Google, Edge, Firefox, Bitwarden, 1Password, Apple; a look before anything is kept |
| 25-6 ✅ | Skeleton for syncing | Two stores become the same through a server that sees only locked entries. Used only in tests |
| 25-a ✅ (12-6) | `clipboard.writeText` after a click | |
| 25-b ✅ (15-B) | Pictures and fonts are unpacked outside the browser process | The unpacked font is still read there |
| 25-c (15-C) | Fewer system files for page processes | **Not done.** The less privileged AppContainer was tried and reads the same files |
| 25-d (15-D) | Fuzzing by coverage | **Not done** |
| 25-e ✅ (16-H) | The update can't be swapped after the check | The installer gets the open file |
| 25-f ✅ (16-D) | Ad blocker: shadow trees, `removeparam`, `:style()` | |
| 25-g ✅ (16-I) | All licence texts | A release stops if one is missing |

### Phase 26 as it was done (2026-12-29) — modern CSS

How it is built and what was checked: HANDOFF §6w. What is left: `NEXT_STEPS.md`, 26-A to 26-I.

| # | Part | Result |
|---|---|---|
| 26-1 ✅ | `@supports` and `@container` are answered | `@supports` by what the cascade does with it. For containers, styles and layout take turns until they agree; a page without them pays nothing. Vercel no longer asks for a newer browser |
| 26-2 ✅ (14-F, 17-D) | `rotate()`, `skew()` and mirroring | Drawn, clicked, scrolled, selected in, searched and animated, also with frames, videos and canvases in them. Not in space (26-A) |
| 26-a ✅ (14-G) | Grid: named lines, `dense`, items over several columns, `subgrid` | Also: absolutely positioned children go by its lines, rows can be shares of the grid's own height |
| 26-b ✅ (14-G) | `min-content`, `max-content` and `fit-content` as sizes, also in flex rows | |
| 26-c ✅ (14-I) | `counter()`, `counters()`, `@counter-style` | |
| 26-d ✅ (14-I) | `:nth-child(… of S)`, `@scope`, layers and conditions on `@import` | `@layer` counted for nothing before, now it does |
| 26-e ✅ | Text in columns | With rules between them, `column-span` and `break-inside: avoid` |
| 26-f ✅ (14-M) | Computed values in the standard's form | As layout made them: insets, margins, grid tracks. Colours outside sRGB aren't (26-B) |
| 26-g ✅ (17-D, 17-E) | `animationiteration`, `getAnimations()` for CSS, `@keyframes` for each shadow tree | |
| 26-h ✅ (17-F) | `css-animations`, `css-transitions` and `web-animations` are in the subset | And `css-transforms`, `css-grid`, `css-multicol` and `css-counter-styles` |
| 26-i ✅ | Time stands still for animations while a script runs | The four checks of `background-position-interpolation.html` are expected again |
| New ✅ | `@property` | Found when real sites were compared: since `@supports` tells the truth, Tailwind's pages rely on it. Without it they had lost their lines and shadows |

### Phase 27 as it was done (2026-12-30) — a modern installer, and updates by themselves

How it is built and what was checked: HANDOFF §6x. What is left: `NEXT_STEPS.md`, 27-A to 27-F.

| # | Part | Result |
|---|---|---|
| 27-1 ✅ | A setup window in Oxide's look | Windows' own controls, drawn in Oxide's colours: the keyboard and screen readers work, and it needs no graphics driver. Oxide's own renderer would have added 3.2 MB twice to each package |
| 27-2 ✅ | Updates by themselves | Got in the background, put in place when Oxide is closed. Tried with two real builds and a server on the same computer, not yet through GitHub. A start takes no longer |
| 27-3 ✅ | A way back | A new version is on trial until it has run for 30 seconds. Ending badly, showing no window or not reading the profile brings the one before back, with its profile |
| 27-a ✅ | "What's new" after an update | Once, with a button that turns it off |
| 27-b ✅ (16-I) | Smaller downloads | Patches from earlier versions; the whole package if none fits |
| 27-c ✅ | Downloads go on where they stopped | And wait on metered connections |
| 27-d ✅ | A channel for early versions | Chosen in the settings, after a warning |
| 27-e ✅ | A second key in reserve | The code knows one, `release/README.md` says how. The user makes the key itself |
| 27-f (in part) | Oxide in `winget` | The manifests are made and checked; nothing was submitted |
| 27-g ✅ | A script tries the whole way | `release/try.ps1`. Tried in a folder of its own, not yet in Windows Sandbox |

### Phase 28 as it was done (2026-12-30) — faster starts, less memory

How it is built, all numbers and what was checked: HANDOFF §6y. What is left: `NEXT_STEPS.md`, 28-A to 28-G.

| # | Part | Result |
|---|---|---|
| 28-1 ✅ | V8 starts from a snapshot, compiled scripts are kept | Oxide's scripts are ready in 3 ms instead of 14; a page process starts in 19 ms instead of 32. YouTube's main script compiles in 50 ms on a second visit instead of 200. Its visits as a whole vary more than that |
| 28-2 ✅ | HTTP/3, and connections opened ahead | YouTube and Cloudflare come over it. A network that blocks it costs no time |
| 28-3 ✅ (17-B) | Memory of open pages | 230 to 370 MB less for each window. Most of it was room the graphics driver and the heap held without using it. Scrolling and small changes didn't get slower |
| 28-a ✅ | Tabs put to sleep by hand | Those in other workspaces slept already |
| 28-b ✅ (17-H) | Endless little animations are drawn less often | Wikipedia's dot: 8% of a core instead of 18% |
| 28-c ✅ (13-4) | Forced layouts know the page's own fonts | As widths of Latin letters. Canvas text still estimates |
| 28-d (in part; 17-C, 14-A) | Less work after a small change | The layout takes 6 to 7 ms instead of 9 to 11 on Wikipedia. The whole document still goes from one process to the other |
| 28-e ✅ | Several `Vary` variants; answers to CORS questions are kept | |
| 28-f ✅ | `zstd` | With a decoder in Rust |
| 28-h ✅ (17-G) | Up to four parts that move at once keep their picture | 10% of the window is painted instead of 61%. No time gained on a fast graphics card |

### Phase 29 as it was done (2026-12-31) — overall internet compatibility

How it is built, and the causes: HANDOFF §6z. What is left: `NEXT_STEPS.md`, 29-A to 29-N.

| # | Part | Result |
|---|---|---|
| 29-1 ✅ | 50 sites beside Edge | `cargo run --release -p oxide-sites`; the marks are in `crates/oxide-sites/marks.txt`. Sites that only showed a check to both browsers were replaced |
| 29-2 ✅ | Repairs, the most frequent causes first | Right: 5 before, 30 after. Small faults: 26, then 19. Broken: 19, then 1 (Bradesco, whose server refuses pictures because of Oxide's name) |
| 29-3 ✅ | Pages that stop responding | Reddit, Globo and Netflix hung on a picture's `load` event that reached the window. CNN's menu waited for a size that never changed |
| 29-4 ✅ (26-A, 26-C, 22-B) | Nesting, dotted and dashed lines, conic gradients, `background-clip: text`, `image-set()`, turning in space | And `filter`, `backdrop-filter`, `mix-blend-mode`, `clip-path`, text shadows. `css-nesting` is in the web tests' subset |
| 29-a ✅ | Interfaces scripts stumbled over | `DOMMatrix`, `navigator.connection`, `javaEnabled()`, `removeAttribute` on styles; also XML documents |
| 29-b ✅ | Signs in another font | Each character looks for its font as CSS says |
| 29-c ✅ (22-A) | Pictures further down come when they are near | |
| 29-d ✅ (21-A) | A form says what is missing | At the field, drawn by the browser |
| 29-e ✅ (26-E) | Grid: tracks before the first line, baselines, empty tracks, `fit-content()` | |
| 29-f ✅ (26-I) | `@media (scripting)`, `load` of `<style>` | |
| 29-g (in part) (26-B) | Gradients mix where they are told to | Computed colours are still written as `rgb()` |
| 29-h ✅ (24-H, 20-E) | tldraw's buttons, words on MDN | Pictures that share one file show the part the address names. That lines on tldraw show as dots wasn't looked at (24-H) |
| 29-i ✅ | "Looks Wrong Here" | Picture and page in the downloads folder; nothing is sent |

## Phase 30 — Fast and steady (2026-12-31)

Styling and layout faster than at the end of Phase 29 (30-1), scripts and silent connections that no longer hold up a page (30-2), closed tabs that come back (30-a), links that another program opens, asked about first (30-b), windows that come back where they were (30-c, profile v10), "Go there" in the settings (30-g), the real version in `navigator.userAgent` (30-i) and the new web address in the user agent.

Then: clearing history and the cache without the window standing still (30-f), tabs and groups that go to another window or to one of their own (30-d), a page's `Link` header acted on before its body, moving parts inside moving parts that keep their pictures, input orders for a captured window, and the everyday tasks of [tasks.md](tasks.md), each tried once. Not met: within 2 s of Edge on Terra and Estadão. Details in HANDOFF §6aa; what is left in NEXT_STEPS.

## Milestone 4 — Performance (interleave with 2–3)

Targets from `original-prompt.md`: a frame in under 8.33 ms, fast startup, low memory per tab.

- ✅ **Incremental restyle** after DOM mutations and a Bloom filter for descendant selectors (Phase 17), and layout that keeps what stays the same.
- ✅ **Large JavaScript (found in Phase 8):** V8 (Phase 11) compiles lazily; YouTube's whole results page takes 1.6 s of page-thread time. A startup snapshot, and compiled scripts that are kept, since Phase 28.
- **Large CSS:** YouTube's 3.8 MB now parses and styles in ~150 ms (measured 2026-12-18), down from the ~2 s noted earlier; re-measure before working on it. `cssparser` is still pinned and unused.
- **Compositor:** ✅ damage tracking and a kept picture that scrolling moves (Phase 17). Mipmaps since Phase 22. Left: an image atlas.
- ✅ **Benchmarks:** `crates/oxide-bench` (Phase 10): criterion benches for parse, cascade, restyle, layout and JavaScript on generated fixtures, run once in CI.

## Milestone 5 — Remaining items from the original vision

These are in `original-prompt.md` and not built yet:
- **Network:** ✅ HTTP/3 and DNS prefetch (Phase 28), ✅ the content blocker.
- **Browser features:** ✅ downloads (Phase 16), ✅ IndexedDB (Phase 24); left: picture-in-picture, tab hover previews.
- **Testing:** ✅ (Phase 14) a **WPT subset runner**, starting with `css/`, `html/syntax` and `dom/` tests that the headless `--dump --js` path can already run.
- **Platforms:** macOS and Linux builds and packaging (`.icns`, `.desktop`), and an installer.

---

## Recommended next three PRs

1. ✅ **`ci-and-schema`:** 0.1 + 0.2 + 0.3 (CI, MSRV, `user_version` migrations). Unblocks 1.2 and 1.3 safely. The rustfmt pass (0.1b) is a separate PR.
2. ✅ **`renderer-watchdog`:** 1.1 hang detection, with the `while(true)` process test.
3. ✅ **`cookie-psl-and-vary`:** 1.2 + 1.3, the two correctness fixes that need the migrations from PR 1. (Done on `finish-phase5`, together with 0.1b, 0.4–0.6, 1.4 and 1.5.)

After those, start DevTools slice 1 (plumbing). Follow the repository workflow throughout: work on a branch, fast-forward `main` after approval, and add no attribution lines to commits.
