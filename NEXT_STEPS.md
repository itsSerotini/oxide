# Oxide: next steps

What comes next, and in which order. What is done, with the numbers and the reasons, is in [docs/history.md](docs/history.md); how things work is in [HANDOFF.md](HANDOFF.md).

**Where it stands (2026-12-25):** Phases 1–21 are done, except for macOS and Linux (see the end). Oxide 0.1.0 is [published](https://github.com/itsSerotini/oxide/releases/tag/v0.1.0) for Windows. What was made since then (pictures on Wikipedia, text on Hacker News, and Phase 20) waits for 0.1.1.

## How the plan works

- Every phase has **one big thing** and **a handful of small fixes**. The small ones are independent of each other and of the big one: they fill the gaps, and a phase can end without one of them.
- Small fixes sit in the phase that works in the same part of the code, or where someone would notice them.
- A phase is done when its big thing works on real sites and every check passes: format, clippy, tests, Rust 1.91, web platform tests, benches.
- Releases are proposed after the phases marked 📦. The user decides on each, and signs it.
- Numbers in brackets (14-C, 19-F) are the old ones, explained in the history. "New" was found in the code on 2026-12-25 and stood in no list.

| Phase | The big thing | Small fixes | |
|---|---|---|---|
| **20** ✅ | Tabs you can arrange: pins, groups, workspaces | 7 | 📦 0.1.1 |
| **21** | Forms that work: choosing files, sliders, colours, dates | 7 | |
| **22** | Pictures as they should be: moving, sharp, right shape | 7 | 📦 0.2.0 |
| **23** | Find in page, history and bookmarks | 7 | |
| **24** | Sites that keep data: IndexedDB, workers with a network | 6 | 📦 0.3.0 |
| **25** | Private windows and permissions | 7 | |
| **26** | Modern CSS: container queries, rotation | 8 | 📦 0.4.0 |
| **27** | Faster starts, less memory | 8 | |
| **28** | Video in a window of its own, tab previews | 6 | 📦 0.5.0 |
| **29** | For everyone: screen readers, right-to-left, printing | 5 | |
| **30** | AI-Ready 1: agents on this computer can read pages in Oxide | 4 | 📦 0.6.0 |
| **31** | AI-Ready 2: agents that act, and ask at risky steps | 4 | |
| **32** | AI-Ready 3: the browser for agents that build websites | 4 | 📦 0.7.0 |
| **33** | AI-Ready 4: talk to your agent inside Oxide | 4 | |
| **34** | AI-Ready 5: sites that offer tools to agents | 2 | 📦 |

---

## Phase 20: Tabs you can arrange ✅ 📦

Done on 2026-12-25, with all seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6q how it works. What is left:

| # | What |
|---|---|
| 20-A | **0.1.1**, if the user wants it. It is also the first real update from GitHub: an installed 0.1.0 has to find it, check it and become it |
| 20-B | Not tried by hand: the shortcuts with Ctrl, Alt or Shift, and the icon of a tab that really plays (both have tests) |
| 20-C | A tab can't be dragged to another window, and a group can't be dragged as a whole |
| 20-D | `Tab` leaves the sheet for clearing data; `Ui::forget_focus_order` is the way to keep it there |
| 20-E | MDN's page for a wrong address has its columns now, but words for screen readers ("(external)") show in its footer, one letter wide: hidden text isn't cut off there |

## Phase 21: Forms that work ✅

Done on 2026-12-25, with all seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6r how it works. What is left:

| # | What |
|---|---|
| 21-A | A form that isn't filled in as it asks is sent all the same: there is no message at the field |
| 21-B | A tab of the same origin opened by `window.open` can't be reached into (`w.document`), only spoken to. `Cross-Origin-Opener-Policy` isn't read |
| 21-C | A tab opened from a sandboxed frame isn't sandboxed itself |
| 21-D | While files are dragged over a page nothing shows where they would go; folders are left out; upload progress is only told at the end |
| 21-E | The `form` attribute of a control outside its form is ignored; `:default` never matches |
| 21-F | Not tried by hand: the system's own window for files, and dropping from the Explorer (both have tests up to that point) |

## Phase 22: Pictures as they should be ✅ 📦

Done on 2026-12-26, with AVIF and all seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6s how it works. What is left:

| # | What |
|---|---|
| 22-A | `loading=lazy`, so that pictures further down are only fetched when they are near |
| 22-B | `image-set()`, `background-clip: text` and conic gradients aren't drawn; an inline element paints no background picture |
| 22-C | An AVIF that moves shows its first picture; HDR and wide colours are brought into sRGB |
| 22-D | Canvas: no `OffscreenCanvas` (so none in workers) and no `ImageBitmap` in messages; an SVG drawn larger than it is gets blurred; an SVG's own `<image>` can't be drawn; `copy` and `source-in` only change what the shape covers |
| 22-E | A canvas gets the first frame of a moving picture, not the one that shows |
| 22-F | An `<img>` taken out of its `<picture>` by `textContent` or `innerHTML` keeps the `<source>`'s address until it changes |
| 22-G | More than 256 MB of very large moving pictures on the screen at once: those that find no room stand still |
| 22-H | `revert-layer` on `width` or `height` also drops what the element's attributes say; `not (something unknown)` in a media query counts as true |
| 22-I | A canvas that was taken off the page keeps its memory until the page is closed |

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

## Phases 30 to 34: AI-Ready

Agents on the user's computer, such as Claude Code, connect to Oxide and bring the model; Oxide has no AI account of its own. What it is, how it is built and what can go wrong: [docs/ai.md](docs/ai.md). They need three things from earlier phases: a session of its own (25-1), questions kept per site (25-2) and the accessibility tree (29-1).

## Phase 30: Agents can read 📦

**Big: an agent connects and understands pages.** It can open addresses in its own tabs, but not click or type.

| # | Part | Done when |
|---|---|---|
| 30-1 | `oxide --mcp` and the pipe to the running browser | Claude Code connects with one command; off means there is no pipe; no other Windows user and no website gets in |
| 30-2 | The question when an agent connects, its own workspace without sign-ins, the stop button | The user sees at all times which tabs an agent has, and one click ends it |
| 30-3 | Pages as a snapshot, text and picture | Claude Code answers questions about long pages, pages with frames and pages made by scripts; hidden text, passwords and card numbers are not in it |
| 30-4 | A tab lent to read | Only that tab, only until the task ends, and the user is told what lending means |

**Small:**

| # | Fix |
|---|---|
| 30-a | A list of what the agent did, cleared with the history |
| 30-b | "AI agents" in the settings, with the command to copy |
| 30-c | "What changed since last time", so that long pages stay cheap |
| 30-d | How much room snapshots take, measured on ten real sites against Playwright's |

## Phase 31: Agents can act

**Big: clicking and typing, with the browser as the gate.** Security work: a review of the whole change belongs to it.

| # | Part | Done when |
|---|---|---|
| 31-1 | Click, type, choose, keys, scroll, wait | An agent fills in and sends a form of several pages in its own tabs, while the user types in another tab and loses no letter |
| 31-2 | The gate: what is free, what asks, what never happens | The table in the design is a table in the code, with a test for each cell |
| 31-3 | A tab lent to act; changing requests are held until the user agrees | Tried on real sites: it asks before sending, and not at every click |
| 31-4 | Pages that try to trick the agent, as a test collection | None of them gets past the gate, even with an agent that does whatever the page says |

**Small:**

| # | Fix |
|---|---|
| 31-a | "Your turn": the agent hands over for signing in or a bot check, and goes on after it |
| 31-b | The agent's pointer is shown when the user watches |
| 31-c | Files are handed over and saved after a question |
| 31-d | Permissions of agents are listed and taken back under Privacy and sites |

## Phase 32: For agents that build websites 📦

**Big: Claude Code tests its own work in Oxide.** Only for pages of this computer (`localhost`), where little can go wrong.

| # | Part | Done when |
|---|---|---|
| 32-1 | Console, network and errors as tools | An agent finds and repairs a planted fault in a small web app by itself |
| 32-2 | Scripts, window sizes, dark and light, slow network | It checks a page as a phone and as a computer |
| 32-3 | Without a window (`oxide --mcp --headless`) | It runs in a test on GitHub |

**Small:**

| # | Fix |
|---|---|
| 32-a | Two pictures compared, with the difference marked |
| 32-b | "Ask the agent about this" on an element in DevTools |
| 32-c | Where a page's time goes, as text |
| 32-d | A page of instructions for agents, and a guide in the README |

## Phase 33: Your agent inside Oxide

**Big: a side panel to talk to it.** Oxide starts the agent the user already has, over the open Agent Client Protocol, and gives it the tools of Phases 30 to 32.

| # | Part | Done when |
|---|---|---|
| 33-1 | A side panel next to the page | "What does this page say about X?" is answered by Claude Code, without leaving Oxide |
| 33-2 | The agent's own questions appear in it | Everything it asks (files, commands) can be answered there, and is kept apart from Oxide's questions |
| 33-3 | More than one agent | At least two work, chosen in the settings |

**Small:**

| # | Fix |
|---|---|
| 33-a | Selected text and several tabs are given along, by the user only |
| 33-b | Translate, explain, summarise as entries of the menu, which can be changed |
| 33-c | Conversations are kept or not, as the user likes, and never from private windows |
| 33-d | The panel says who runs the model, and that the page goes there |

## Phase 34: Sites that offer tools 📦

**Big: WebMCP.** A site says what it can do ("search flights", "add to basket"), and the agent uses that instead of guessing at buttons. Only if the draft is still alive by then: today Chrome and Edge are trying it out.

| # | Part | Done when |
|---|---|---|
| 34-1 | `document.modelContext` and tools described in forms | A demo site made for Chrome works |
| 34-2 | Its tools go through the gate | A tool counts as an action of the site, whatever it says about itself |

**Small:**

| # | Fix |
|---|---|
| 34-a | The tools of a page are shown to the user |
| 34-b | Its web platform tests join the subset |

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
