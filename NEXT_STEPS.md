# Oxide: next steps

What comes next, and in which order. What is done, with the numbers and the reasons, is in [docs/history.md](docs/history.md); how things work is in [HANDOFF.md](HANDOFF.md).

**Where it stands (2026-12-30):** Phases 1–28 are done, except for macOS and Linux (see the end). Oxide 0.3.2 is [published](https://github.com/itsSerotini/oxide/releases) for Windows, with everything up to Phase 27; Phase 28 comes with the next release. 0.3.1 corrected the end of the update from 0.1.0 and 0.2.0, which 0.3.0 reported as failed. 0.3.2 corrected the self-test, which failed on busy computers, so that updates were taken back. The user chose the number 0.3.0 on 2026-12-28; the marks of the later releases moved with it.

## How the plan works

- Every phase has **one big thing** and **a handful of small fixes**. The small ones are independent of each other and of the big one: they fill the gaps, and a phase can end without one of them.
- Small fixes sit in the phase that works in the same part of the code, or where someone would notice them.
- A phase is done when its big thing works on real sites and every check passes: format, clippy, tests, Rust 1.91, web platform tests, benches.
- Releases are proposed after the phases marked 📦. The user decides on each, and signs it.
- Numbers in brackets (14-C, 19-F) are the old ones, explained in the history. "New" was found in the code on 2026-12-25 and stood in no list.

| Phase | The big thing | Small fixes | |
|---|---|---|---|
| **20** ✅ | Tabs you can arrange: pins, groups, workspaces | 7 | |
| **21** ✅ | Forms that work: choosing files, sliders, colours, dates | 7 | |
| **22** ✅ | Pictures as they should be: moving, sharp, right shape | 7 | |
| **23** ✅ | Find in page, history and bookmarks | 7 | |
| **24** ✅ | Sites that keep data: IndexedDB, workers with a network | 6 | |
| **25** ✅ | Private windows, permissions and passwords | 7 | 📦 0.2.0 |
| **26** ✅ | Modern CSS: container queries, rotation | 9 | |
| **27** ✅ | A modern installer, and updates by themselves | 7 | 📦 0.3.0 |
| **28** ✅ | Faster starts, less memory | 7 | |
| **29** | Overall internet compatibility: most sites look right | 9 | |
| **30** | Video in a window of its own, tab previews | 6 | 📦 0.4.0 |
| **31** | For everyone: screen readers, right-to-left, printing | 5 | |
| **32** | AI-Ready 1: the rules, and agents that see and inspect | 4 | 📦 0.5.0 |
| **33** | AI-Ready 2: agents that act | 5 | |
| **34** | AI-Ready 3: API keys and the built-in agent | 5 | 📦 0.6.0 |
| **35** | AI-Ready 4: project folder, commands, scripts and a recorder | 4 | |
| **36** | AI-Ready 5: Python drives Oxide itself | 2 | 📦 0.7.0 |
| **37** | AI-Ready 6: Claude Code in the panel, tools offered by sites | 3 | 📦 0.8.0 |

---

## Phase 20: Tabs you can arrange ✅ 📦

Done on 2026-12-25, with all seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6q how it works. What is left:

| # | What |
|---|---|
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

## Phase 23: Find in page, history and bookmarks ✅

Done on 2026-12-26, with all seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6t how it works. What is left:

| # | What |
|---|---|
| 23-A | Finding: text typed into fields, placeholders and the marks of lists aren't found. A hit in something the user can't scroll (`overflow: hidden`) is counted, but not brought into view |
| 23-B | Steps of a frame: one that the page makes without a click, or by changing `src`, is none, and one click counts for one. They are lost once the tab goes to another page or reloads. `history.length` counts only the document's own entries |
| 23-C | `history.state` survives a reload, not a restart of Oxide |
| 23-D | `Selection.modify()` and `document.execCommand()` do nothing; `Range.getBoundingClientRect()` is the box of the element around it |
| 23-E | History: of visits before the update only the last time is known; deleting an entry forgets that address on all days; the Back lists of open tabs keep what was deleted from the history |
| 23-F | Clearing by time: cookies and site storage from before the update count as set on the day of the update; `localStorage` goes for a whole origin if it changed in that time |
| 23-G | A download that runs in another window shows its progress as it was last saved |
| 23-H | Turning the wheel in a box that scrolls also stops the smooth scrolling of what is around it |
| 23-I | Not tried by hand: shortcuts with Ctrl (tests cover them), the system's own windows for a bookmarks file, a bookmarks file made by a real browser |
| 23-J | A page can fill the list for Back by itself with `pushState`, without a click. Other browsers pass over such entries |
| 23-K | Clearing data, bringing in many bookmarks and deleting history happen on the window's own thread: with much of it the window stands still for a moment |
| 23-L | What is selected in a component without a place for it (no `slot`) isn't marked. The frames of a tab share the room for `history.state`, so a frame can push out what another kept |

## Phase 24: Sites that keep data ✅ 📦

Done on 2026-12-27, with all six small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6u how it works. What is left:

| # | What |
|---|---|
| 24-A | Workers: none inside workers, no `SharedWorker`, none from `data:` addresses, no `import` of `blob:` addresses. An `import()` that fails to compile gives a `TypeError`, and what a module throws after its first `await` at the top isn't reported. No `OffscreenCanvas`, and pictures (`ImageBitmap`) can't be handed to them |
| 24-B | IndexedDB: in one database, two transactions that write run one after another, also when their stores differ. Kept objects of a frame that is gone can't be used. No storage buckets |
| 24-C | Messages to a window of another site (`RemoteWindow.postMessage`) still go as plain JSON |
| 24-D | Streams: enough for responses, but not all of the standard (its web tests are in the record): writers don't wait for a slow target (`ready`, `desiredSize`). `Response.body` can't be read into the page's own buffers |
| 24-E | The cache of the network isn't kept apart by the site at the top: a site can find out by timing whether an address was loaded elsewhere |
| 24-F | On a page without protection (`http:`), a request to its own site that Oxide moves to `https:` still counts as one to its own origin |
| 24-G | Saved pages: what is in frames, in canvases and typed into fields isn't in them. Oxide can't open `file:` addresses, so they open in other programs only |
| 24-H | Seen on tldraw: drawn lines show only as dots, and the pictures on its buttons are missing. It keeps the drawing |
| 24-I | Scripts of a page's own origin are run whatever type the server gives them |
| 24-J | Outside of Windows, other windows hear of wishes and deleted data only when they next look |
| 24-K | The web tests of `fetch` that need other hosts or redirects aren't run: the runner has no such servers |
| 24-L | "Go there" in the search of the settings opens the part, but doesn't scroll to the setting |
| 24-M | A site that is open in several windows can go over its share by what they write at the same moment |

## Phase 25: Private windows, permissions and passwords ✅

Done on 2026-12-27, with five of the seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6v how it works. What is left:

| # | What |
|---|---|
| 25-A | More managers through the same interface: 1Password and Bitwarden (command-line tools), Proton Pass, Dashlane (only reads) |
| 25-B | KeePassXC was tried only against a stand-in. **Try the real program:** connect, fill, save, change, a locked database |
| 25-C | Try by hand: Windows Hello and the Windows password before a password is shown, a real notification, sign-ins on real sites |
| 25-D | (25-c, 15-C) Page processes still read what every program may. Less privileged AppContainers change nothing (measured); it needs a restricted token or a broker for system files |
| 25-E | (25-d, 15-D) Fuzzing that looks for new paths by itself. It needs a nightly compiler |
| 25-F | Unpacked fonts, HTML, CSS and SVG are still read in the browser process (15-B) |
| 25-G | Whoever can write `Passwords.db` can put back an older copy of an entry or of the file. A signed list of all versions would show the first |
| 25-H | After a click in a password field a page can still guess from the pointer whether a list is over it |
| 25-I | `execCommand('copy')` still says no, though `writeText` works |
| 25-J | `css/css-cascade/all-prop-initial-xml.html` passes or fails three subtests by chance, before Phase 25 too: whether a frame is laid out by its `onload` is left to luck. The record doesn't expect them any more; settle the cause |
| 25-K | One-time codes: a file's `otpauth` secrets are counted and left behind. Keeping them, and filling the codes in, would make Oxide a whole replacement for other managers |

**Passwords, as decided** (by the user on 2026-12-27): Oxide's own by default, easy to change, ready to sync later. Agents never get one (`docs/ai.md`, "Secrets stay secret").

| Manager | Can another browser use it? | Now |
|---|---|---|
| Oxide | It is ours | Default |
| KeePassXC | Yes: an open protocol over a pipe of the computer, and the user says yes in KeePassXC | Yes |
| Google | **No.** Google closed the way in to other browsers in 2021 and offers none for programs on Windows. If that changes, it is one more source | Import and export by file |
| 1Password | Yes, through its command-line tool, with Windows Hello | Later (25-A) |
| Bitwarden | Through its command-line tool, with the main password each time. Its local server is out: any program on the computer could ask it | Later (25-A) |
| Proton Pass, Dashlane | Through their tools; Dashlane's only reads | Later (25-A) |
| Windows | No common interface for passwords, only for passkeys | No |

## Phase 26: Modern CSS ✅

Done on 2026-12-29, with all nine small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6w how it works. What is left:

| # | What |
|---|---|
| 26-A | Turning in space: `rotateX()`, `rotateY()`, `perspective`, `backface-visibility`. They are read and do nothing, and `@supports` doesn't say so |
| 26-B | Colours are kept as bytes of sRGB: `color()`, `lab()`, `oklch()` and `color-mix()` are written as `rgb()`, and gradients mix only there. About 4,200 of the web's checks |
| 26-C | Rules in rules (CSS nesting) aren't read at all, conic gradients aren't drawn, and `border-style: dotted` and `dashed` are drawn as solid lines |
| 26-D | `@property`: values aren't held against the `syntax` and aren't brought into its form, such a property isn't animated smoothly, and `CSS.registerProperty()` does nothing |
| 26-E | Grid: no tracks before the first line, no baseline alignment, `auto-fit` keeps empty tracks, `fit-content()` is taken for `minmax(auto, …)`. Columns: no `break-before` and `break-after` |
| 26-F | `@counter-style`: the long Chinese, Japanese and Korean styles count in plain numbers. `url()` in `content` shows nothing |
| 26-G | A click on a turned box that is moving, and its `getBoundingClientRect`, go by where it will end up (like 17-E) |
| 26-H | Styling a page for the first time takes 5% longer than before the phase (Wikipedia: 14 ms, it was 12). What takes it isn't known. A turned box is painted as a picture of its own. All of them together take 256 MB of graphics memory at most: past that they are painted coarser |
| 26-I | `@media (scripting)` says that there are no scripts, though there are. `<style>` with an `@import` fires no `load` |

## Phase 27: A modern installer, and updates by themselves ✅ 📦

Done on 2026-12-30, with the small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6x how it works. Published as 0.3.0, 0.3.1 and 0.3.2. Both real ways through GitHub were tried on 2026-12-30: 0.3.0 got 0.3.1 by itself with the 427 KB patch, and 0.2.0 became 0.3.1 after *Restart*, without a message (20-A, 27-C). What must not break: 0.1.0 and 0.2.0 find new versions only through `OxideUpdate.txt`, so that file stays with every release (`release/README.md`).

**For the user:**

| # | What |
|---|---|
| 27-B | Someone listens to the setup window with Narrator. The rest was done in Windows Sandbox on 2026-12-30: `try.ps1` beginning with 0.2.0, and installing, updating while Oxide is open and removing with the keyboard alone |
| 20-F | **A certificate for code signing** (costs money every year; the user's decision). Without one Windows warns about the new installer as about the old, and where Smart App Control is on it blocks Oxide completely: seen in Windows Sandbox on 2026-12-28 |

What is left:

| # | What |
|---|---|
| 27-D | `winget` (27-f): the manifests are ready. Handing them in is a step in public that the user decides on; whether they take a package without a certificate isn't known |
| 27-E | A real metered connection, a full disk and a real power cut weren't tried: only what the code does when it is told of them, or stops between any two steps |
| 27-F | Whoever never closes Oxide hears of a new version after three days, and has to press *Restart*. What was typed into pages is lost then; keeping it would need forms to be saved |
| 27-G | A folder outside the user's own, such as `C:\Oxide`, can be changed by the other users of the computer: they could put another program there. The setup window lets the user choose one and says nothing. It should warn, or take that right away from them |

## Phase 28: Faster starts, less memory ✅

Done on 2026-12-30: [docs/history.md](docs/history.md) has the list, HANDOFF §6y how it works, with all numbers. What is left:

| # | What |
|---|---|
| 28-A | After a small change the whole document still goes from the page's process to the browser (1 ms there, 2 to 4 ms here on Wikipedia), and all boxes are made again (4 ms). Sending only what changed would end the first |
| 28-B | Memory: the browser's process still holds 255 MB with one simple page, most of it the graphics driver's. A page that uses kept code takes 40 to 60 MB more at its peak |
| 28-C | HTTP/3 was tried with servers here that refuse or swallow it, not on a real network that blocks it. A server's `103 Early Hints` and `Link` header aren't read |
| 28-D | Canvas `measureText` still estimates; forced layouts know only the Latin letters of a page's fonts |
| 28-E | Of two moving parts that overlap (a sheet that scrolls over a page that does), only the larger one keeps its picture |
| 28-F | A visit to YouTube hardly got faster as a whole: what is left are its network, and scripts that run (2 to 3 s of the page's thread) |
| 28-G | Not tried on a slow computer or a simple graphics card, where the phase should matter most |

## Phase 29: Overall internet compatibility

**Big: most sites look as their makers meant them to.** Wished for by the user on 2026-12-30. Looks come first here. What a site does with a click counts where it can't be used otherwise.

| # | Part | Done when |
|---|---|---|
| 29-1 | A list of 50 sites, and a way to compare | One command takes pictures of each site in Oxide and in Edge, at the same size, at the top and further down, and puts them side by side. Each site gets a mark: *right*, *small faults* or *broken*. The marks from before the phase are written down |
| 29-2 | What is wrong there is repaired, the most frequent causes first | At least 45 of the 50 are *right* or have *small faults*, at least 30 of them are *right*, and none has text over text, missing pictures or empty areas because of Oxide. Each cause has a test |
| 29-3 | Pages that stop responding | Reddit, Globo and Netflix load without "This page isn't responding" when they are opened at the same time as others |
| 29-4 | CSS that sites use and Oxide doesn't know | Rules in rules (nesting), dotted and dashed borders, conic gradients (26-C), `background-clip: text` and `image-set()` (22-B), and turning in space (26-A) work, with their web tests in the subset |

**Repairs are for the web, never for one site:** no special cases for names of sites. Sites that ask for a sign-in or check for bots count with what they show, and are marked as such. They are replaced if there is nothing to see.

**Small:**

| # | Fix |
|---|---|
| 29-a | Parts of the web's interface that scripts stumbled over: `DOMMatrix`, `navigator.connection`, `navigator.javaEnabled()`, `removeAttribute` on an element's style (jQuery) |
| 29-b | Signs a page's font doesn't have are found in another font, instead of an empty box |
| 29-c | Pictures further down are only fetched when they are near (22-A) |
| 29-d | A form says at the field what is missing, and isn't sent until then (21-A) |
| 29-e | Grid: tracks before the first line, baselines, empty `auto-fit` tracks, `fit-content()` (26-E) |
| 29-f | `@media (scripting)` says that there are scripts, and `<style>` with an `@import` fires `load` (26-I) |
| 29-g | Colours are kept as they were written, and gradients mix where they are told to (26-B) |
| 29-h | The missing pictures on tldraw's buttons (24-H), and the words for screen readers on MDN (20-E) |
| 29-i | "Looks wrong here": a menu entry that saves the picture and the page on the computer, to be looked at later. Nothing is sent |

**What was seen on 2026-12-30** with 0.3.1, on 16 sites, about 30 seconds after they were opened, eight at a time:

| How | Sites |
|---|---|
| Right, or nearly | GitHub, BBC, LinkedIn, Booking |
| Faults | **Amazon:** no field for searching, the bar at the top is see-through, empty cards. **Microsoft:** the big picture is missing, the cookie bar is too wide. **UOL:** pictures stay grey. **Apple:** empty boxes instead of signs. **X:** a box lies over the heading. **Instagram:** the start picture stays over the sign-in, the fields have no borders. **Reddit:** signs are missing |
| Stopped responding | Reddit, Globo, Netflix |
| Showed a check or a sign-in only | New York Times, Stack Overflow, Mercado Livre |

The causes aren't known yet, except for those in 29-a, which were in the log of Apple, Globo and Amazon. Whether the three also stop when each is opened alone wasn't tried.

## Phase 30: Video and previews 📦

**Big: picture-in-picture and tab previews.** Both show a page outside its place.

| # | Part | Done when |
|---|---|---|
| 30-1 | Picture-in-picture | A video plays in a small window above all others |
| 30-2 | Tab previews | Pointing at a tab shows its page |

**Small:**

| # | Fix |
|---|---|
| 30-a | The WebM files Windows refuses (17-I), and the few milliseconds of Opus that should be cut (16-F) |
| 30-b | Sound keeps its pitch at other speeds |
| 30-c | Fullscreen from a frame |
| 30-d | Large videos stay on the graphics card |
| 30-e | YouTube's description: "more" on the right line; sizes inside an SVG (13-5) |
| 30-f | Windows come back where they were (19-D) |

## Phase 31: For everyone

**Big: people who can't use Oxide today.**

| # | Part | Done when |
|---|---|---|
| 31-1 | Screen readers, for Oxide itself and for pages | Windows' Narrator reads a page and works the browser |
| 31-2 | Right-to-left text (14-H) | An Arabic and a Hebrew page read right |
| 31-3 | Printing and saving as PDF | A page prints without cut lines |

**Small:**

| # | Fix |
|---|---|
| 31-a | Reader mode: only the article |
| 31-b | Oxide in other languages (18-G), Portuguese first |
| 31-c | DevTools: shadow trees, and changing styles in place |
| 31-d | Vertical writing (14-H) |
| 31-e | Checking of spelling |

## Phases 32 to 37: AI-Ready

AI agents can use Oxide for everything the user wants, under rules the user sets: agents on the computer, such as Claude Code, and one built in, which works with any model. What it is, how it is built and what can go wrong: [docs/ai.md](docs/ai.md). For all six phases:

- **Everything can be set.** A new ability comes with its switch (off, ask, allow; for an agent, for a site) or it isn't done.
- **Limits are on from the start, and the user can reduce or switch off each of them**, after a warning that says what it means.
- **Rust**, except for the Python scripts themselves.
- **Speed is measured** before and after, against the goals in the design. Switched off, it costs nothing.
- **Security:** a review of the whole change belongs to each phase. Rules and limits are never among the small fixes: no release without them.

They need from earlier phases: a session of its own (25-1), questions kept per site (25-2), and the accessibility tree (31-1).

## Phase 32: The rules, and agents that see and inspect 📦

**Big: an agent connects and can look at everything the user allows.** It can open addresses in its own tabs, but not click or type yet.

| # | Part | Done when |
|---|---|---|
| 32-1 | The rules: abilities, levels, limits with their warnings | The tables in the design are tables in the code. Every ability and limit of this phase works and has a test for each cell; later phases add theirs. Limits can be reduced for an agent, a site or an hour. No agent, page or file can change a rule while "Rules are the user's" is on. Limits that are off stand at the top of the settings, with a button that brings them all back |
| 32-2 | `oxide --mcp` and the pipe to the running browser | Claude Code connects with one command; off means there is no pipe; no other Windows user and no website gets in |
| 32-3 | The agent's own workspace without sign-ins, tabs that are lent, the stop button, the list of what was done | The user sees which tabs an agent has, one click ends it, and every action is in the list. From these tabs neither `localhost` nor the home network can be reached without a question |
| 32-4 | See: the page as a snapshot and as a picture | On test pages (very long, with frames, made by scripts, with hidden text) the snapshot holds what is visible and nothing else; Claude Code answers ten fixed questions about them |
| 32-5 | Inspect: HTML, styles, console, network, cookies and stored data | Everything DevTools shows can be asked for. Reading and changing stored data follow their own rules, and no cookie or password gets out by way of the network list |
| 32-6 | The live DOM: find by selector, role or text, and read elements, with frames and shadow trees | On test pages it gives what the page's own scripts see, and closed shadow trees as well; no password or card number is in it |
| 32-7 | Watching a part of the page | A change made by a script is reported once and at once; a page that changes without end stays within the limit; the page can't notice |

**Small:**

| # | Fix |
|---|---|
| 32-a | "What changed since last time", so that long pages stay cheap |
| 32-b | A bench for snapshots: time, and tokens against Playwright's on ten real sites |
| 32-c | Rules can be exported and imported, with a question before they count |
| 32-d | History, bookmarks, downloads and settings as tools, behind their rules |

## Phase 33: Agents that act

**Big: clicking and typing, with the browser as the gate.**

| # | Part | Done when |
|---|---|---|
| 33-1 | Click, type, choose, keys, scroll, wait, and JavaScript in the page | An agent fills in and sends a form of several pages in its own tabs, while the user types in another tab and loses no letter |
| 33-2 | Questions at risky steps; changing requests are held where "ask" is set | On a test shop: no question while looking around and filling the basket, one before the order. Then ten real sites, with the number of questions written down. What was answered "for ever" isn't asked again |
| 33-3 | Pages that try to trick the agent, as a test collection | On "Balanced", and with an agent that does whatever the page says, these never happen without a question: something is sent from a lent tab, data read there reaches another site, a rule changes, `localhost` is contacted, a secret is read |
| 33-4 | Changing the DOM without JavaScript: attributes, text, HTML, adding, moving, removing | The page's own observers see the change; in a lent tab it asks first; the user can undo it by loading the page again |

**Small:**

| # | Fix |
|---|---|
| 33-a | "Your turn": the agent hands over for signing in or a bot check, and goes on after it |
| 33-b | The agent's pointer is shown when the user watches |
| 33-c | Files are handed over and saved |
| 33-d | Window sizes, dark and light, slow network, for agents that test a website |
| 33-e | Several actions in one step |

## Phase 34: API keys and the built-in agent 📦

**Big: a panel like Claude Code, in the browser, for any model.**

| # | Part | Done when |
|---|---|---|
| 34-1 | Providers and keys, locked with the Windows account | An NVIDIA key, a Claude key and a model on this computer work; a model that can't use tools is noticed when it is added; no key is found in logs, exports, page processes or the profile in plain text |
| 34-2 | The agent: plan, tools, questions, stop, going on after an error | It does the tasks of Phases 32 and 33 with two different models |
| 34-3 | The panel | Answers appear as they come, each step can be opened, and its place, look, shortcuts and detail can be set. It says who runs the model. Conversations are kept or not, never from private windows |
| 34-4 | Costs, and a limit for a task and a month | An agent in a loop stops at the limit |
| 34-5 | Instructions and own commands, for everywhere or a site | Changed in the settings or as text files |

**Small:**

| # | Fix |
|---|---|
| 34-a | A model for each kind of work |
| 34-b | Selected text and several tabs are given along; translate, explain, summarise in the menu, which can be changed |
| 34-c | MCP servers of the user give it more tools, behind the rules |
| 34-d | OpenAI's Responses format |
| 34-e | Saved passwords as a tool: an agent may have one filled in and never sees it; off, with its warning |

## Phase 35: Project folder, commands and scripts

**Big: the built-in agent works on the computer.** The most dangerous part of all six: commands are off from the start.

| # | Part | Done when |
|---|---|---|
| 35-1 | A project folder: read, write, see the difference, take back | No path and no link leads out of it, and a test tries. Instructions found in it count only after the user has seen them. Files that other programs run have their own question |
| 35-2 | Commands, as programs of their own that end with the task | Off, ask or allow, and asked again after a web page was read. Tests show: all its programs end with the task or the time limit, and none gets the browser's environment |
| 35-3 | The agent writes a Playwright script in Python, runs it and repairs it | On a small web app, "test the sign-up" gives a script that fails while a planted fault is there, and passes once it is repaired |
| 35-4 | A recorder | What the user does in a tab becomes a script that runs |

**Small:**

| # | Fix |
|---|---|
| 35-a | It finds the user's Python, and says what is missing instead of installing it |
| 35-b | Two pictures of a page compared, with the difference marked |
| 35-c | "Ask the agent about this" on an element in DevTools |
| 35-d | Scripts of the agent can be started again from a list |

## Phase 36: Python drives Oxide itself 📦

**Big: automation of Oxide from outside.** It begins with a trial of about a day for each way, and only one is built.

| # | Part | Done when |
|---|---|---|
| 36-1 | The trial: WebDriver with BiDi against the part of Chrome's protocol that Playwright needs | Numbers for both on the same ten scripts, and a decision of the user |
| 36-2 | The way that was chosen, behind the rules of Phase 32 | A script in Python signs in to a test app and checks it, in Oxide. What the rules forbid, it can't do either. The port is on only when wanted, only for this computer, with a new secret each time, and refuses web pages |
| 36-3 | Without a window (`--headless`) | It runs in a test on GitHub |

**Small:**

| # | Fix |
|---|---|
| 36-a | The recorder and the agent can write scripts for Oxide |
| 36-b | A guide with examples |

## Phase 37: Other agents in the panel, and tools offered by sites 📦

**Big: two open protocols.** Each only if it is still alive by then.

| # | Part | Done when |
|---|---|---|
| 37-1 | The Agent Client Protocol: Claude Code itself runs in Oxide's panel | It works with the user's own account, and one more agent does too |
| 37-2 | WebMCP: a site says what it can do, instead of the agent guessing at buttons | A demo site made for Chrome works, and its tools go through the rules like any action |

**Small:**

| # | Fix |
|---|---|
| 37-a | The tools of a page are shown to the user |
| 37-b | The agent's own questions are kept apart from Oxide's |
| 37-c | The web platform tests of WebMCP join the subset |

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

Taken along when someone works nearby: a click below the end of a short page, which no element gets (it belongs to `<html>`); XML documents, `moveBefore` and attribute namespaces (14-K); `blob:` pages in frames and stylesheets linked in shadow trees (14-L); customised built-in elements and `slotchange`; canvas text with fonts of one user (15-E); clicks on moving boxes (17-E); the zoomed address under a link (18-E); clearing on exit when Oxide was killed (18-D); fonts that belong to one page only; HDR.

## Not planned

- **Around bot checks and YouTube's 48 seconds** (13-1, 12-7): Oxide says what it is and doesn't work around such checks.
- **Linux and macOS** (1.6): not a priority, decided by the user on 2026-12-24.
- **The Oxide Account:** passwords are ready for it since Phase 25. It needs a server that somebody runs and pays for, so it is a decision of its own.
- **Extensions, sync of everything else and WebGL:** each is as large as several phases. Worth a decision now that Phase 25 is done.
- **Accepted as they are:** no downloads over plain HTTP in HTTPS-only mode (16-C); a window closed more than a minute before the last one doesn't come back (19-D).
