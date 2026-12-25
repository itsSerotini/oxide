# Oxide: next steps

What comes next, and in which order. What is done, with the numbers and the reasons, is in [docs/history.md](docs/history.md); how things work is in [HANDOFF.md](HANDOFF.md).

**Where it stands (2026-12-25):** Phases 1–19 are done, except for macOS and Linux (see the end). Oxide 0.1.0 is [published](https://github.com/itsSerotini/oxide/releases/tag/v0.1.0) for Windows. The fixes made since then (pictures on Wikipedia, text on Hacker News) are on `main` and wait for 0.1.1.

## How the plan works

- Every phase has **one big thing** and **a handful of small fixes**. The small ones are independent of each other and of the big one: they fill the gaps, and a phase can end without one of them.
- Small fixes sit in the phase that works in the same part of the code, or where someone would notice them.
- A phase is done when its big thing works on real sites and every check passes: format, clippy, tests, Rust 1.91, web platform tests, benches.
- Releases are proposed after the phases marked 📦. The user decides on each, and signs it.
- Numbers in brackets (14-C, 19-F) are the old ones, explained in the history. "New" was found in the code on 2026-12-25 and stood in no list.

| Phase | The big thing | Small fixes | |
|---|---|---|---|
| **20** | Tabs you can arrange: pins, groups, workspaces | 7 | 📦 0.1.1 |
| **21** | Forms that work: choosing files, sliders, colours, dates | 7 | |
| **22** | Pictures as they should be: moving, sharp, right shape | 7 | 📦 0.2.0 |
| **23** | Find in page, history and bookmarks | 7 | |
| **24** | Sites that keep data: IndexedDB, workers with a network | 6 | 📦 0.3.0 |
| **25** | Private windows and permissions | 7 | |
| **26** | Modern CSS: container queries, rotation | 8 | 📦 0.4.0 |
| **27** | Faster starts, less memory | 8 | |
| **28** | Video in a window of its own, tab previews | 6 | 📦 0.5.0 |
| **29** | For everyone: screen readers, right-to-left, printing | 5 | |

---

## Phase 20: Tabs you can arrange 📦

**Big: pins, groups and workspaces.** The data, the saving and the drawing exist; there is no way to make any of them (19-E).

| # | Part | Done when |
|---|---|---|
| 20-1 | A menu on every tab: pin, mute, duplicate, move to a group or workspace, close, close others | It opens with the right button and from the keyboard, and each entry works |
| 20-2 | Pinned sites | A tab can be pinned and unpinned; pins are there after a restart |
| 20-3 | Groups | They can be made, named, coloured, folded and undone |
| 20-4 | Workspaces | They can be added, named, moved and removed; removing one asks what to do with its tabs. Shortcuts for more than three |
| 20-5 | Dragging | Tabs move within the list, into groups and onto the pins, in the sidebar and along the top |

**Small:**

| # | Fix | Why |
|---|---|---|
| 20-a | Ask once more when a kept connection just ended, for requests that change nothing (19-F) | A page fails now and then for no reason the user can see |
| 20-b | Tabs know that they play sound | New: nothing sets it, so the sound icon never shows, and a tab playing music in the background can be put to sleep |
| 20-c | Double-click selects a word in Oxide's own text fields | New: the click is never passed on |
| 20-d | Stop telling servers that Oxide reads AVIF, until it does (22-3) | New: a server that listens sends pictures Oxide can't show |
| 20-e | A switch for looking for updates (16-I) | It always looks, and can't be turned off |
| 20-f | MDN's page for a wrong address (19-I) | Other pages may break the same way |
| 20-g | Drop the unused `bumpalo`, `indexmap`, `lru` and `unicode-segmentation` from `Cargo.toml` | New: nothing uses them |

**Then 0.1.1**, which is also the first real update from GitHub: an installed 0.1.0 has to find it, check it and become it.

## Phase 21: Forms that work

**Big: the fields that are missing.** Today nobody can choose a file to upload, or move a slider.

| # | Part | Done when |
|---|---|---|
| 21-1 | `<input type=file>` with Windows' own window, several files, dropping files on it, and `File`/`FormData` | A picture can be uploaded to a real site. The page process only ever gets the files that were chosen |
| 21-2 | Sliders (`range`) and colours (`color`) | They can be used with mouse and keyboard, and look like the rest |
| 21-3 | Pickers for dates and times (14-J) | A date can be picked without typing |
| 21-4 | `<select multiple>` and list boxes | Several entries can be chosen |

**Small:**

| # | Fix |
|---|---|
| 21-a | `:valid`, `:invalid`, `:indeterminate`, `:target` (part of 14-I) |
| 21-b | Popovers, `command`/`commandfor`, and `inert` that really blocks (14-C) |
| 21-c | A select's `selectedIndex = -1` is drawn (12-6) |
| 21-d | Up and Down in a `<textarea>` follow the wrapped lines |
| 21-e | `<a target=name>` and `window.open` reach a named frame; `window.open` returns the window (16-G, 14-E) |
| 21-f | "Save As" remembers its place over a restart (19-B) |
| 21-g | The "only secure" error page gets a button to allow the site (18-F) |

## Phase 22: Pictures as they should be 📦

**Big: every kind of picture, in the right size.**

| # | Part | Done when |
|---|---|---|
| 22-1 | Moving pictures: GIF, WebP and APNG | They move at their own speed, stop when out of view, and follow "reduced motion" |
| 22-2 | `<picture>`, `sizes` and the whole of `srcset` | New: only the first address is used, so pictures are blurred or needlessly large |
| 22-3 | AVIF | Decoded in the page's locked-in process, if a decoder fits; otherwise written down as left out |
| 22-4 | `object-fit`, `object-position` and `aspect-ratio` | Thumbnails are no longer squeezed |

**Small:**

| # | Fix |
|---|---|
| 22-a | Inset shadows, drawn |
| 22-b | Several backgrounds on one box; `background-clip`, `-origin`, `-attachment`; sizes of radial gradients |
| 22-c | `oklch()`, `lab()`, `color-mix()`; `light-dark()` follows the theme |
| 22-d | A page without colours of its own goes dark when it says it can (18-C) |
| 22-e | Mipmaps, so that shrunk pictures don't shimmer |
| 22-f | Canvas: `drawImage` of pictures and videos, shadows, patterns |
| 22-g | A lone `display: table-cell` or `table-row` gets its table (19-H) |

## Phase 23: Find in page, history and bookmarks

**Big: finding things again.**

| # | Part | Done when |
|---|---|---|
| 23-1 | `Ctrl+F` | It counts, marks and steps through the hits, in long pages and in frames, without scripts of the page noticing |
| 23-2 | A history page | Search, by day, delete one or many |
| 23-3 | Bookmarks: folders, rename, delete, a page and a bar | They can be put in order, and brought over from another browser's file |

**Small:**

| # | Fix |
|---|---|
| 23-a | Double-click takes a word, triple-click a paragraph, in pages |
| 23-b | `getSelection()` is what the user sees selected; ranges follow changes in the page (14-D) |
| 23-c | The address bar finishes a known address while it is typed, and puts often visited ones first |
| 23-d | A frame's steps count in Back and Forward; `history.state` survives a reload (14-E) |
| 23-e | Pages scroll sideways; `scroll-behavior: smooth` (14-F) |
| 23-f | One list of downloads for all windows (19-B) |
| 23-g | "Clear browsing data" honours the time range for cookies |

## Phase 24: Sites that keep data 📦

**Big: IndexedDB and complete workers.** Web apps such as editors and mail need them.

| # | Part | Done when |
|---|---|---|
| 24-1 | IndexedDB, kept per site with a limit, cleared with the site's data | Its web platform tests run, and a web app that needs it works |
| 24-2 | Workers: `fetch`, XHR, WebSockets and IndexedDB, modules | A script that loads data in a worker works |
| 24-3 | The Cache API | As a first step towards service workers, which are not part of this |

**Small:**

| # | Fix |
|---|---|
| 24-a | Handed-over `ArrayBuffer`s are moved, not copied (11-5) |
| 24-b | `Response.body` arrives in parts |
| 24-c | `import()` no longer stops the page while it loads |
| 24-d | "Block all cookies" also blocks `localStorage` (18-B) |
| 24-e | WebSocket `bufferedAmount` |
| 24-f | Saving a page takes its pictures and styles along (19-C) |

## Phase 25: Private windows and permissions

**Big: more say over what is kept and what sites may do.** All of it is security work: a review of the whole change belongs to it.

| # | Part | Done when |
|---|---|---|
| 25-1 | Private windows | Nothing of them is left on the disk, a test looks for it, and they share no cookies with other windows |
| 25-2 | A question before a site may do more: notifications, reading the clipboard | Asked once, kept per site, changed under Privacy and sites |
| 25-3 | Passwords | **To be decided first:** store them ourselves (locked with the Windows account), or work with a password manager the user has |

**Small:**

| # | Fix |
|---|---|
| 25-a | `navigator.clipboard.writeText` after a click (12-6) |
| 25-b | Pictures and fonts are decoded outside the browser process (15-B) |
| 25-c | Page processes see fewer files of the system (15-C) |
| 25-d | Fuzzing that looks for new paths by itself (15-D) |
| 25-e | The update's file can't be swapped between check and start (16-H) |
| 25-f | The ad blocker hides in shadow trees, and knows `removeparam` and `:style()` (16-D) |
| 25-g | The texts of the 12 licences that are only named (16-I) |

## Phase 26: Modern CSS 📦

**Big: rules that depend on something, and boxes that turn.**

| # | Part | Done when |
|---|---|---|
| 26-1 | `@supports` and `@container` are answered | New: today their rules always count, so pages get rules meant for other browsers or other widths |
| 26-2 | `rotate()` and `skew()`, drawn, clicked and animated (14-F, 17-D) | A turned box looks and reacts right |

**Small:**

| # | Fix |
|---|---|
| 26-a | Grid: named lines, `dense`, items over several columns widen them, `subgrid` (14-G) |
| 26-b | `min-content` in flex rows and as `min-width` (14-G) |
| 26-c | `counter()`, `@counter-style` (14-I) |
| 26-d | `:nth-child(… of S)`, `@scope`, layers and conditions on `@import` (14-I) |
| 26-e | Text in columns (`columns`) |
| 26-f | Computed values in the standard's form (14-M) |
| 26-g | `animationiteration`, `getAnimations()` for CSS, `@keyframes` per shadow tree (17-D, 17-E) |
| 26-h | The web platform tests of animations join the subset (17-F) |

## Phase 27: Faster starts, less memory

**Big: do less, and do it only once.** Measured before and after on the same pages.

| # | Part | Done when |
|---|---|---|
| 27-1 | V8 starts from a snapshot, and compiled scripts are kept | A page's start loses the 7–10 ms, and a second visit to YouTube compiles next to nothing |
| 27-2 | HTTP/3, and connections opened ahead (`preconnect`, `preload`, DNS) | A site that offers it is loaded over it, and falls back when it is blocked |
| 27-3 | Memory of open pages (17-B) | Wikipedia and YouTube give back most of the 100 MB that Phase 17 added |

**Small:**

| # | Fix |
|---|---|
| 27-a | Tabs in other workspaces sleep too, and a tab can be put to sleep by hand |
| 27-b | Endless little animations are drawn less often (17-H) |
| 27-c | Forced layouts measure text with the page's own fonts (13-4) |
| 27-d | Less work for the whole page after a small change (17-C, 14-A) |
| 27-e | Several `Vary` variants of one address; answers to CORS questions are kept |
| 27-f | `zstd` |
| 27-g | Updates that carry only what changed (16-I) |
| 27-h | More than one moving part keeps its picture (17-G) |

## Phase 28: Video and previews 📦

**Big: picture-in-picture and tab previews.** Both show a page outside its place.

| # | Part | Done when |
|---|---|---|
| 28-1 | Picture-in-picture | A video plays in a small window above all others |
| 28-2 | Tab previews | Pointing at a tab shows its page |

**Small:**

| # | Fix |
|---|---|
| 28-a | The WebM files Windows refuses (17-I), and the few milliseconds of Opus that should be cut (16-F) |
| 28-b | Sound keeps its pitch at other speeds |
| 28-c | Fullscreen from a frame |
| 28-d | Large videos stay on the graphics card |
| 28-e | YouTube's description: "more" on the right line; sizes inside an SVG (13-5) |
| 28-f | Windows come back where they were (19-D) |

## Phase 29: For everyone

**Big: people who can't use Oxide today.**

| # | Part | Done when |
|---|---|---|
| 29-1 | Screen readers, for Oxide itself and for pages | Windows' Narrator reads a page and works the browser |
| 29-2 | Right-to-left text (14-H) | An Arabic and a Hebrew page read right |
| 29-3 | Printing and saving as PDF | A page prints without cut lines |

**Small:**

| # | Fix |
|---|---|
| 29-a | Reader mode: only the article |
| 29-b | Oxide in other languages (18-G), Portuguese first |
| 29-c | DevTools: shadow trees, and changing styles in place |
| 29-d | Vertical writing (14-H) |
| 29-e | Checking of spelling |

---

## To try by hand, whenever it suits

A person has to look or listen: these can't be closed by a test.

- How scrolling and animations feel; monitors with different scales; reduced motion switched while Oxide runs (17-A).
- The sound of WebM (16-B), and links from Mail and Word (19-A).
- Typing with a real IME, AltGr, and shortcuts with Ctrl, Alt and Shift (18-A).

## Watch

- **V8** gets an update every month, prepared by a job on GitHub. The first one that finds a newer version still has to be watched.
- **13-2:** YouTube once kept loading results without end. Not seen again.

## Small and in no phase

Taken along when someone works nearby: XML documents, `moveBefore` and attribute namespaces (14-K); `blob:` pages in frames and stylesheets linked in shadow trees (14-L); customised built-in elements and `slotchange`; canvas text with fonts of one user (15-E); clicks on moving boxes (17-E); the zoomed address under a link (18-E); clearing on exit when Oxide was killed (18-D); fonts that belong to one page only; HDR.

## Not planned

- **Around bot checks and YouTube's 48 seconds** (13-1, 12-7): Oxide says what it is and doesn't work around such checks.
- **Linux and macOS** (1.6): not a priority, decided by the user on 2026-12-24.
- **Extensions, sync and WebGL:** each is as large as several phases. Worth a decision once Phase 25 is done.
- **Accepted as they are:** no downloads over plain HTTP in HTTPS-only mode (16-C); a window closed more than a minute before the last one doesn't come back (19-D).
