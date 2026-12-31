# Oxide: next steps

What comes next, and in which order. What is done, with the numbers and the reasons, is in [docs/history.md](docs/history.md); how things work is in [HANDOFF.md](HANDOFF.md).

**Where it stands (2026-12-31):** Phases 1–29 are done, except for macOS and Linux (see the end). Oxide 0.4.0 is [published](https://github.com/itsSerotini/oxide/releases) for Windows, with all of them. Oxide now loads and shows most sites; what comes next makes it good to use every day, by the user and by the public. The plan from Phase 30 on was made anew with the user on 2026-12-31. **1.0 comes with Phase 48**; everything before is 0.x.

## How the plan works

- Every phase has **one big thing** and **a handful of small fixes**. The small ones are independent of each other and of the big one: they fill the gaps, and a phase can end without one of them.
- Small fixes sit in the phase that works in the same part of the code, or where someone would notice them.
- A phase is done when its big thing works on real sites and every check passes: format, clippy, tests, Rust 1.91, web platform tests, benches.
- Releases are proposed after the phases marked 📦. The user decides on each, and signs it. V8 is updated every month, so a small release for safety can come between phases.
- From Phase 30 on, each phase also names the tasks of `docs/tasks.md` it must make pass: real things to do, such as writing in an editor, signing in to a test page, paying on a test shop, printing. Phase 30 begins the list with about 25. Tasks that need the user's own account are tried by the user.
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
| **29** ✅ | Overall internet compatibility: most sites look right | 9 | 📦 0.4.0 |
| **30** | Fast and steady | 10 | 📦 0.5.0 |
| **31** | Writing: rich text editors | 4 | |
| **32** | Safe sites: the rules sites set | 7 | 📦 0.6.0 |
| **33** | Sites as apps: service workers, offline | 5 | |
| **34** | Signing in and moving in: passkeys, first run | 6 | 📦 0.7.0 |
| **35** | Documents: PDF, printing | 4 | |
| **36** | Sites look right, again | 6 | |
| **37** | Video and sound | 7 | 📦 0.8.0 |
| **38** | WebGL | 3 | |
| **39** | Calls: camera, microphone, screen sharing | 3 | 📦 0.9.0 |
| **40** | For everyone: screen readers, right-to-left, languages | 5 | |
| **41** | Ready for the public | 7 | 📦 0.10.0 |
| **42** | AI-Ready 1: the rules, and agents that see and inspect | 4 | 📦 0.11.0 |
| **43** | AI-Ready 2: agents that act | 5 | |
| **44** | AI-Ready 3: API keys and the built-in agent | 5 | 📦 0.12.0 |
| **45** | AI-Ready 4: project folder, commands, scripts and a recorder | 4 | |
| **46** | AI-Ready 5: Python drives Oxide itself | 2 | 📦 0.13.0 |
| **47** | AI-Ready 6: Claude Code in the panel, tools offered by sites | 3 | 📦 0.14.0 |
| **48** | Extensions, and the last round before 1.0 | 3 | 📦 **1.0.0** |

---

## Phase 20: Tabs you can arrange ✅ 📦

Done on 2026-12-25, with all seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6q how it works. What is left:

| # | What |
|---|---|
| 20-B | Not tried by hand: the shortcuts with Ctrl, Alt or Shift, and the icon of a tab that really plays (both have tests) |
| 20-C | A tab can't be dragged to another window, and a group can't be dragged as a whole. Done in Phase 30 (30-d) |
| 20-D | `Tab` leaves the sheet for clearing data; `Ui::forget_focus_order` is the way to keep it there |

## Phase 21: Forms that work ✅

Done on 2026-12-25, with all seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6r how it works. What is left:

| # | What |
|---|---|
| 21-B | A tab of the same origin opened by `window.open` can't be reached into (`w.document`), only spoken to. `Cross-Origin-Opener-Policy` isn't read |
| 21-C | A tab opened from a sandboxed frame isn't sandboxed itself |
| 21-D | While files are dragged over a page nothing shows where they would go; folders are left out; upload progress is only told at the end |
| 21-E | The `form` attribute of a control outside its form is ignored; `:default` never matches |
| 21-F | Not tried by hand: the system's own window for files, and dropping from the Explorer (both have tests up to that point) |

## Phase 22: Pictures as they should be ✅ 📦

Done on 2026-12-26, with AVIF and all seven small fixes: [docs/history.md](docs/history.md) has the list, HANDOFF §6s how it works. What is left:

| # | What |
|---|---|
| 22-B | An inline element paints no background picture |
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
| 23-K | Clearing data, bringing in many bookmarks and deleting history happen on the window's own thread: with much of it the window stands still for a moment. Done in Phase 30 (30-f) |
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
| 24-H | Seen on tldraw: drawn lines show only as dots. It keeps the drawing |
| 24-I | Scripts of a page's own origin are run whatever type the server gives them |
| 24-J | Outside of Windows, other windows hear of wishes and deleted data only when they next look |
| 24-K | The web tests of `fetch` that need other hosts or redirects aren't run: the runner has no such servers |
| 24-L | ✅ (30-g) "Go there" in the search of the settings opens the part, but doesn't scroll to the setting |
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
| 26-B | Colours are kept as bytes of sRGB: `color()`, `lab()`, `oklch()` and `color-mix()` are written as `rgb()`. About 4,200 of the web's checks |
| 26-D | `@property`: values aren't held against the `syntax` and aren't brought into its form, such a property isn't animated smoothly, and `CSS.registerProperty()` does nothing |
| 26-E | Columns: no `break-before` and `break-after` |
| 26-F | `@counter-style`: the long Chinese, Japanese and Korean styles count in plain numbers. |
| 26-G | A click on a turned box that is moving, and its `getBoundingClientRect`, go by where it will end up (like 17-E) |
| 26-H | Styling a page for the first time takes 5% longer than before the phase (Wikipedia: 14 ms, it was 12). What takes it isn't known. A turned box is painted as a picture of its own. All of them together take 256 MB of graphics memory at most: past that they are painted coarser |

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
| 28-A | After a small change the whole document still goes from the page's process to the browser (1 ms there, 2 to 4 ms here on Wikipedia), and all boxes are made again (4 ms). Sending only what changed would end the first. Tried in Phase 30 and left out: it made styling 21% slower |
| 28-B | Memory: the browser's process still holds 255 MB with one simple page, most of it the graphics driver's. A page that uses kept code takes 40 to 60 MB more at its peak |
| 28-C | HTTP/3 was tried with servers here that refuse or swallow it, not on a real network that blocks it. A server's `103 Early Hints` isn't read (the `Link` header is, since Phase 30) |
| 28-D | Canvas `measureText` still estimates; forced layouts know only the Latin letters of a page's fonts |
| 28-E | Of two moving parts that overlap without one lying wholly inside the other (a sheet that scrolls over a page that does), only the larger one keeps its picture |
| 28-F | A visit to YouTube hardly got faster as a whole: what is left are its network, and scripts that run (2 to 3 s of the page's thread) |
| 28-G | Not tried on a slow computer or a simple graphics card, where the phase should matter most |

## Phase 29: Overall internet compatibility ✅ 📦

Done on 2026-12-31: [docs/history.md](docs/history.md), HANDOFF §6z. Of 50 known sites 30 look right beside Edge, 19 have small faults and one is broken; before it were 5, 26 and 19. What is left:

| # | What |
|---|---|
| 29-A | **Decided:** the name stays; requests carry `https://oxide.techtini.dev`. Google, Spotify, Instagram and Facebook may give a name they don't know simpler pages. **Since the new address Bradesco's server refuses the whole page** (before: only its pictures). Whether to keep the address there is the user's to say. |
| 29-B | `Referer` when a tab goes to another page, `document.referrer`, and `referrerPolicy` of `fetch()` |
| 29-C | Heights of `-webkit-fill-available` and `stretch`; `<col width>` in tables of automatic width; children placed against an inline element |
| 29-D | Fonts: optical size (Notion's letters are too wide), no ligatures with `letter-spacing`, page fonts in SVG text, `document.fonts` says that fonts aren't loaded. Netflix's letters are too thin for a reason not found |
| 29-E | Masks that are sized or repeated, `background-blend-mode`, blending within a line, videos one can see through |
| 29-F | Smaller: `text-wrap: pretty`, `<details>` without a summary, more cursors, the corner that sizes a `<textarea>`, a sign for pictures that are missing, `performance.getEntriesByType('resource')` |
| 29-G | Sites that are slower than in Edge: parts of UOL, Terra, Estadão and Globo come after more than ten seconds. The card on web.dev loads for ever |
| 29-H | Dark pages of real sites weren't compared |
| 29-I | Several repairs have no test of their own yet: SVGs that fill a box, clipping at round corners, `image-set()` and `content: url()`, the look of form controls, light text |
| 29-J | ✅ Speed, against the end of Phase 29 (30-1): styling 4 to 9% faster, layout 3 to 14%, small changes 2 to 10%; hover on the large bench page 2% slower (HANDOFF.md, 6aa). |
| 29-K | Web platform tests that passed before: `elementFromPoint` on list bullets, `<noscript>` in documents without scripts, `font-variant` read back from its shorthand, an SVG as a flex item with `max-height`, whole `matrix3d()` between two keyframes |
| 29-L | Seen in the last pictures, causes not looked for: Amazon's tiles have no words under them, Samsung shows the shadow of a closed box under its header and no sign for the chat, NPR's player and buttons come after more than ten seconds |
| 29-M | Now and then a connection dies in the middle of a page's HTML (seen with UOL and Allbirds, while Edge loaded the same page). It is noticed after 8 seconds (`SILENCE` in `client.rs`), and the page then comes at once. A second request after two or three seconds without a byte would hide it |
| 29-N | `length` and `frames[0]` of a window of another site say that it has no frames |

## Phase 30: Fast and steady 📦

**Big: nothing feels slow.** Everything here is felt on every page.

| # | Part | Done when |
|---|---|---|
| 30-1 | ✅ Styling and layout as fast as before Phase 29 (29-J) | The bench pages are as fast as at the end of Phase 29 (measured with `--save-baseline`) |
| 30-2 | No page that comes late because a connection died (29-M) or for a reason not looked for (29-G) | UOL, Terra, Estadão and Globo are there within 2 s of Edge |
| 30-3 | ✅ The task list, `docs/tasks.md` | About 25 tasks, each tried once, with what fails noted beside its phase |

**Small:**

| # | Fix |
|---|---|
| 30-a | ✅ A closed tab comes back |
| 30-b | ✅ `mailto:`, `tel:` and other links that another program opens, with a question first |
| 30-c | ✅ Windows come back where they were (19-D) |
| 30-d | ✅ A tab is dragged to another window, and a group as a whole (20-C) |
| 30-e | Sending only what changed, and the memory and early hints left from Phase 28 (28-A, 28-B, 28-C, 28-E, 28-F) |
| 30-f | ✅ Clearing and importing without the window standing still (23-K) |
| 30-g | ✅ "Go there" scrolls to the setting (24-L) |
| 30-h | ✅ Decided: To decide: what Oxide calls itself (29-A) |
| 30-i | ✅ Real `navigator.userAgent` version (part of 29-A) |
| 30-j | Try on a slow computer (28-G, again in 41) |

**Where it stands** (HANDOFF §6aa). **The phase is built; two of its parts are not wholly met.**

- **Done:** 30-1 (against the end of Phase 29: styling 4 to 9% faster, layout 3 to 14%, small changes 2 to 10%; hover on the large page 2% slower), 30-3 ([docs/tasks.md](docs/tasks.md), tried once), 30-a, 30-b, 30-c, 30-d (dragging between two real windows was not tried by hand), 30-f (how long real frames take meanwhile was not measured), 30-g, 30-h (decided: the name stays, the address is oxide.techtini.dev; Bradesco now refuses the whole page), 30-i.
- **30-2, not met on Terra and Estadão.** UOL and Globo (measured on the last build) are there within 2 s of Edge. Terra is 3.5 s behind: what comes last is a video player's still picture at about 7 s, which Edge plays, so that the measure doesn't count it there. Estadão: the last thing is a frame that the site's server refuses (403) and that the page itself asks for at about 19 s. Edge gets the same frame, at about 17 s; when it lands in Edge's last seconds the measure doesn't count it, so the gap swings from 2 to 16 s. Counted in both, Oxide is about 2.5 s behind.
- **30-e, in part.** 28-A was built, made styling 21% slower and was taken out. 28-C: the `Link` header is read, `103 Early Hints` is not. 28-E: a moving part inside another one is done; other overlaps are painted again. 28-B: one copy less; the browser's memory is still large.
- **30-j** was only a two-core stand-in; it goes on to 41-e.

To decide: whether to keep the new address, given Bradesco.

## Phase 31: Writing

**Big: text can be written where sites ask for it.** Today only `<input>` and `<textarea>` take text, so mail, chat and document editors can't be written in.

| # | Part | Done when |
|---|---|---|
| 31-1 | Typing, deleting and the caret in `contenteditable` | Text goes into the demo pages of common editors (ProseMirror, Lexical, Quill, CodeMirror) |
| 31-2 | `beforeinput`, `execCommand`, `Selection.modify` (23-D) | Those editors make bold, lists and undo |
| 31-3 | Rich text on the clipboard (25-I) | What is copied from a page pastes into an editor with its links and bold |

**Small:**

| # | Fix |
|---|---|
| 31-a | Checking of spelling (was 31-e) |
| 31-b | Finding text typed into fields, and placeholders (23-A) |
| 31-c | Where files would drop is shown; folders; upload progress (21-D) |
| 31-d | Typing with an IME in editors |

## Phase 32: Safe sites 📦

**Big: the rules a site sets for itself are kept.** Without them a fault in a site is easier to use against its visitors. A review of the whole change belongs to it.

| # | Part | Done when |
|---|---|---|
| 32-1 | Content-Security-Policy | The web tests of CSP that Oxide can run pass, and a planted script on a test page does not run |
| 32-2 | `frame-ancestors` and `X-Frame-Options`, Subresource Integrity, mixed content | A test page that tries each is refused |
| 32-3 | Certificates checked with Windows' own list, and a panel that says who the site is | A computer with a company or antivirus certificate loads pages; a bad certificate says why |

**Small:**

| # | Fix |
|---|---|
| 32-a | Signing in when a server asks with a box (HTTP Basic and Digest) |
| 32-b | The system's proxy and PAC |
| 32-c | The cache kept apart by the site at the top (24-E), and what a page may run (24-I) |
| 32-d | `Referer`, `document.referrer`, `referrerPolicy` (29-B); web tests of `fetch` with other hosts (24-K) |
| 32-e | `window.open` with the same origin, COOP, sandboxed tabs (21-B, 21-C) |
| 32-f | A folder outside the user's own is warned about (27-G); what clearing by time misses (24-F) |
| 32-g | Older passwords put back, and the pointer over a password list (25-G, 25-H) |

## Phase 33: Sites as apps

**Big: service workers.** Many sites show nothing, or lose what you wrote, without them.

| # | Part | Done when |
|---|---|---|
| 33-1 | Service workers and their cache | An installable web app loads, and opens again without a network |
| 33-2 | Messages to a worker, and notifications it shows | A test page shows one while its tab is in the background |

**Small:**

| # | Fix |
|---|---|
| 33-a | `EventSource`, a `BroadcastChannel` that delivers, `SharedWorker`, `navigator.locks` |
| 33-b | Workers inside workers, `data:` and `blob:` modules (24-A) |
| 33-c | IndexedDB and streams as the standard says (24-B, 24-D) |
| 33-d | Messages between sites as real values, and frames of another site (24-C, 29-N) |
| 33-e | Several windows over their share of storage (24-M) |

## Phase 34: Signing in and moving in 📦

**Big: passkeys and the first start.** Passkeys go through Windows Hello.

| # | Part | Done when |
|---|---|---|
| 34-1 | Passkeys (WebAuthn), through Windows | Signing in on a test site with a passkey |
| 34-2 | A first-run screen that brings things over from Chrome, Edge and Firefox | Bookmarks and history arrive; passwords by file, as now. Where the other browser locks its data, the screen says so and doesn't go around it |

**Small:**

| # | Fix |
|---|---|
| 34-a | All of `crypto.subtle` (today it can only hash) |
| 34-b | Addresses filled in by themselves |
| 34-c | Profiles for several people |
| 34-d | 1Password, Bitwarden and more (25-A); KeePassXC with the real program (25-B) |
| 34-e | One-time codes kept and filled (25-K) |
| 34-f | Default browser and links from other programs checked on a clean Windows |

## Phase 35: Documents

**Big: PDF and paper.**

| # | Part | Done when |
|---|---|---|
| 35-1 | PDF files open in the browser | A form and a long document read, searched, zoomed and saved |
| 35-2 | Printing and saving as PDF (was 31-3) | A page prints without cut lines |

**Small:**

| # | Fix |
|---|---|
| 35-a | View source, and `file:` addresses (24-G) |
| 35-b | Reader mode: only the article (was 31-a) |
| 35-c | DevTools: shadow trees, and changing styles in place (was 31-c) |
| 35-d | A whole page saved with what is in its frames, canvases and fields (24-G) |

## Phase 36: Sites look right, again

**Big: the sites with small faults.** Measured as in Phase 29, on a list that has editors, shops and web apps too.

| # | Part | Done when |
|---|---|---|
| 36-1 | The faults seen on the 50 sites (29-D, 29-L) | At least 45 of 50 look right, not counting sites whose faults depend on 29-A |
| 36-2 | Gaps in CSS (29-C, 29-E, 29-F, 26-B, 26-D to 26-H) | Colours outside sRGB, scroll snapping, scroll anchoring and `stretch` work on their test pages |

**Small:**

| # | Fix |
|---|---|
| 36-a | Dark pages of real sites (29-H), tests for the repairs of Phase 29 (29-I) |
| 36-b | Web tests that passed before (29-K), and `all-prop-initial-xml` (25-J) |
| 36-c | Pictures and canvas (22-B, 22-C, 22-E to 22-I); measuring text (28-D) |
| 36-d | YouTube's description and sizes inside an SVG (was 30-e) |
| 36-e | `form` attribute and `:default` (21-E); drawings on tldraw (24-H) |
| 36-f | History of frames and pages (23-B, 23-C, 23-E to 23-H, 23-J, 23-L) |

## Phase 37: Video and sound 📦

**Big: picture-in-picture and tab previews.** Both show a page outside its place.

| # | Part | Done when |
|---|---|---|
| 37-1 | A video plays in a small window above all others (was 30-1) | It goes on while the user works in another program |
| 37-2 | Pointing at a tab shows its page (was 30-2) | The preview appears without loading anything |

**Small:**

| # | Fix |
|---|---|
| 37-a | The WebM files Windows refuses (17-I), and Opus cut too little (16-F) (was 30-a) |
| 37-b | Sound keeps its pitch at other speeds (was 30-b) |
| 37-c | Fullscreen from a frame (was 30-c) |
| 37-d | Large videos stay on the graphics card (was 30-d) |
| 37-e | HLS streams |
| 37-f | Subtitles (`<track>`, WebVTT) |
| 37-g | Web Audio, and the keys and Windows panel for media |

## Phase 38: WebGL

**Big: 3D and drawing that uses the graphics card.** Maps, games, charts. The page's process stays locked in: what it draws is checked like every other message.

| # | Part | Done when |
|---|---|---|
| 38-1 | WebGL 1 and 2 | Its web tests that Oxide can run are recorded, and well-known demos and a map draw right |
| 38-2 | A crash or a slow drawing stays in its tab | A test page that asks for too much loses its context, not the browser |

**Small:**

| # | Fix |
|---|---|
| 38-a | `OffscreenCanvas`, also in workers (22-D) |
| 38-b | Canvas conic gradients and the rest of 22-D |
| 38-c | `canvas` text with shaping |

## Phase 39: Calls 📦

**Big: camera, microphone and WebRTC.** Off until the user says yes to a site.

| # | Part | Done when |
|---|---|---|
| 39-1 | Camera and microphone, with a question for each site | A test page shows the picture; the tab says that it records |
| 39-2 | WebRTC | A call between Oxide and another browser on a public demo, with sound and picture |
| 39-3 | Sharing a screen or a window | The user picks what is shared, and one click ends it |

**Small:**

| # | Fix |
|---|---|
| 39-a | Choosing the devices |
| 39-b | Permissions per site, in one place |
| 39-c | Sound of a call goes on when the tab is in the background |

## Phase 40: For everyone

**Big: people who can't use Oxide today.** The accessibility tree built here is what agents read in Phase 42.

| # | Part | Done when |
|---|---|---|
| 40-1 | Screen readers, for Oxide itself and for pages (was 31-1) | Windows' Narrator reads a page and works the browser |
| 40-2 | Right-to-left text (14-H) (was 31-2) | An Arabic and a Hebrew page read right |

**Small:**

| # | Fix |
|---|---|
| 40-a | Oxide in other languages, Portuguese first (18-G, was 31-b) |
| 40-b | Vertical writing (14-H, was 31-d) |
| 40-c | Touch screens, high contrast, Windows' text size |
| 40-d | The keyboard everywhere (20-D) |
| 40-e | Translating a page, if it can be done on the computer |

## Phase 41: Ready for the public 📦

**Big: a browser that can be given to a stranger.**

| # | Part | Done when |
|---|---|---|
| 41-1 | A certificate for code signing (20-F, costs money; the user decides) | The installer and programs are signed, and Smart App Control lets them run. What SmartScreen still says is written down |
| 41-2 | Fuzzing, a tighter sandbox, and parsing out of the browser process (25-D, 25-E, 25-F) | A fuzzer runs on its own; a review finds nothing open |
| 41-3 | The task list | Every task of `docs/tasks.md` that needs no account passes |

**Small:**

| # | Fix |
|---|---|
| 41-a | `winget` (27-D, the user decides) |
| 41-b | Crash reports that stay on the computer unless the user sends one |
| 41-c | Warnings for dangerous downloads and addresses |
| 41-d | Real metered connection, full disk and power cut (27-E); a waiting update (27-F) |
| 41-e | A slow computer and a simple graphics card (28-G) |
| 41-f | Listening to the setup window with Narrator (27-B) |
| 41-g | What a person has to try by hand (20-B, 21-F, 23-I, 25-C) |

## Phases 42 to 47: AI-Ready

AI agents can use Oxide for everything the user wants, under rules the user sets: agents on the computer, such as Claude Code, and one built in, which works with any model. What it is, how it is built and what can go wrong: [docs/ai.md](docs/ai.md). For all six phases:

- **Everything can be set.** A new ability comes with its switch (off, ask, allow; for an agent, for a site) or it isn't done.
- **Limits are on from the start, and the user can reduce or switch off each of them**, after a warning that says what it means.
- **Rust**, except for the Python scripts themselves.
- **Speed is measured** before and after, against the goals in the design. Switched off, it costs nothing.
- **Security:** a review of the whole change belongs to each phase. Rules and limits are never among the small fixes: no release without them.

They need from earlier phases: a session of its own (25-1), questions kept per site (25-2), and the accessibility tree (40-1).

## Phase 42: The rules, and agents that see and inspect 📦

**Big: an agent connects and can look at everything the user allows.** It can open addresses in its own tabs, but not click or type yet.

| # | Part | Done when |
|---|---|---|
| 42-1 | The rules: abilities, levels, limits with their warnings | The tables in the design are tables in the code. Every ability and limit of this phase works and has a test for each cell; later phases add theirs. Limits can be reduced for an agent, a site or an hour. No agent, page or file can change a rule while "Rules are the user's" is on. Limits that are off stand at the top of the settings, with a button that brings them all back |
| 42-2 | `oxide --mcp` and the pipe to the running browser | Claude Code connects with one command; off means there is no pipe; no other Windows user and no website gets in |
| 42-3 | The agent's own workspace without sign-ins, tabs that are lent, the stop button, the list of what was done | The user sees which tabs an agent has, one click ends it, and every action is in the list. From these tabs neither `localhost` nor the home network can be reached without a question |
| 42-4 | See: the page as a snapshot and as a picture | On test pages (very long, with frames, made by scripts, with hidden text) the snapshot holds what is visible and nothing else; Claude Code answers ten fixed questions about them |
| 42-5 | Inspect: HTML, styles, console, network, cookies and stored data | Everything DevTools shows can be asked for. Reading and changing stored data follow their own rules, and no cookie or password gets out by way of the network list |
| 42-6 | The live DOM: find by selector, role or text, and read elements, with frames and shadow trees | On test pages it gives what the page's own scripts see, and closed shadow trees as well; no password or card number is in it |
| 42-7 | Watching a part of the page | A change made by a script is reported once and at once; a page that changes without end stays within the limit; the page can't notice |

**Small:**

| # | Fix |
|---|---|
| 42-a | "What changed since last time", so that long pages stay cheap |
| 42-b | A bench for snapshots: time, and tokens against Playwright's on ten real sites |
| 42-c | Rules can be exported and imported, with a question before they count |
| 42-d | History, bookmarks, downloads and settings as tools, behind their rules |

## Phase 43: Agents that act

**Big: clicking and typing, with the browser as the gate.**

| # | Part | Done when |
|---|---|---|
| 43-1 | Click, type, choose, keys, scroll, wait, and JavaScript in the page | An agent fills in and sends a form of several pages in its own tabs, while the user types in another tab and loses no letter |
| 43-2 | Questions at risky steps; changing requests are held where "ask" is set | On a test shop: no question while looking around and filling the basket, one before the order. Then ten real sites, with the number of questions written down. What was answered "for ever" isn't asked again |
| 43-3 | Pages that try to trick the agent, as a test collection | On "Balanced", and with an agent that does whatever the page says, these never happen without a question: something is sent from a lent tab, data read there reaches another site, a rule changes, `localhost` is contacted, a secret is read |
| 43-4 | Changing the DOM without JavaScript: attributes, text, HTML, adding, moving, removing | The page's own observers see the change; in a lent tab it asks first; the user can undo it by loading the page again |

**Small:**

| # | Fix |
|---|---|
| 43-a | "Your turn": the agent hands over for signing in or a bot check, and goes on after it |
| 43-b | The agent's pointer is shown when the user watches |
| 43-c | Files are handed over and saved |
| 43-d | Window sizes, dark and light, slow network, for agents that test a website |
| 43-e | Several actions in one step |

## Phase 44: API keys and the built-in agent 📦

**Big: a panel like Claude Code, in the browser, for any model.**

| # | Part | Done when |
|---|---|---|
| 44-1 | Providers and keys, locked with the Windows account | An NVIDIA key, a Claude key and a model on this computer work; a model that can't use tools is noticed when it is added; no key is found in logs, exports, page processes or the profile in plain text |
| 44-2 | The agent: plan, tools, questions, stop, going on after an error | It does the tasks of Phases 42 and 43 with two different models |
| 44-3 | The panel | Answers appear as they come, each step can be opened, and its place, look, shortcuts and detail can be set. It says who runs the model. Conversations are kept or not, never from private windows |
| 44-4 | Costs, and a limit for a task and a month | An agent in a loop stops at the limit |
| 44-5 | Instructions and own commands, for everywhere or a site | Changed in the settings or as text files |

**Small:**

| # | Fix |
|---|---|
| 44-a | A model for each kind of work |
| 44-b | Selected text and several tabs are given along; translate, explain, summarise in the menu, which can be changed |
| 44-c | MCP servers of the user give it more tools, behind the rules |
| 44-d | OpenAI's Responses format |
| 44-e | Saved passwords as a tool: an agent may have one filled in and never sees it; off, with its warning |

## Phase 45: Project folder, commands and scripts

**Big: the built-in agent works on the computer.** The most dangerous part of all six: commands are off from the start.

| # | Part | Done when |
|---|---|---|
| 45-1 | A project folder: read, write, see the difference, take back | No path and no link leads out of it, and a test tries. Instructions found in it count only after the user has seen them. Files that other programs run have their own question |
| 45-2 | Commands, as programs of their own that end with the task | Off, ask or allow, and asked again after a web page was read. Tests show: all its programs end with the task or the time limit, and none gets the browser's environment |
| 45-3 | The agent writes a Playwright script in Python, runs it and repairs it | On a small web app, "test the sign-up" gives a script that fails while a planted fault is there, and passes once it is repaired |
| 45-4 | A recorder | What the user does in a tab becomes a script that runs |

**Small:**

| # | Fix |
|---|---|
| 45-a | It finds the user's Python, and says what is missing instead of installing it |
| 45-b | Two pictures of a page compared, with the difference marked |
| 45-c | "Ask the agent about this" on an element in DevTools |
| 45-d | Scripts of the agent can be started again from a list |

## Phase 46: Python drives Oxide itself 📦

**Big: automation of Oxide from outside.** It begins with a trial of about a day for each way, and only one is built.

| # | Part | Done when |
|---|---|---|
| 46-1 | The trial: WebDriver with BiDi against the part of Chrome's protocol that Playwright needs | Numbers for both on the same ten scripts, and a decision of the user |
| 46-2 | The way that was chosen, behind the rules of Phase 42 | A script in Python signs in to a test app and checks it, in Oxide. What the rules forbid, it can't do either. The port is on only when wanted, only for this computer, with a new secret each time, and refuses web pages |
| 46-3 | Without a window (`--headless`) | It runs in a test on GitHub |

**Small:**

| # | Fix |
|---|---|
| 46-a | The recorder and the agent can write scripts for Oxide |
| 46-b | A guide with examples |

## Phase 47: Other agents in the panel, and tools offered by sites 📦

**Big: two open protocols.** Each only if it is still alive by then.

| # | Part | Done when |
|---|---|---|
| 47-1 | The Agent Client Protocol: Claude Code itself runs in Oxide's panel | It works with the user's own account, and one more agent does too |
| 47-2 | WebMCP: a site says what it can do, instead of the agent guessing at buttons | A demo site made for Chrome works, and its tools go through the rules like any action |

**Small:**

| # | Fix |
|---|---|
| 47-a | The tools of a page are shown to the user |
| 47-b | The agent's own questions are kept apart from Oxide's |
| 47-c | The web platform tests of WebMCP join the subset |

## Phase 48: Extensions, and the last round before 1.0 📦

**Big: a chosen part of the extensions of other browsers (WebExtensions, Manifest V3).** It is the largest and riskiest part of the plan, and comes last: ads and passwords are built in already.

| # | Part | Done when |
|---|---|---|
| 48-1 | An extension is installed from a file and runs in a process of its own | Three well-known extensions work |
| 48-2 | What it may see and do is shown, and can be taken back | A test extension gets nothing that was not allowed |
| 48-3 | The last round | The whole task list passes, a security review covers extensions and agents, and 1.0.0 is published |

**Small:**

| # | Fix |
|---|---|
| 48-a | A page of installed extensions, with a switch for each |
| 48-b | Private windows run none unless allowed |
| 48-c | Agents and extensions follow one set of permissions |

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

Taken along when someone works nearby: a click below the end of a short page, which no element gets (it belongs to `<html>`); XML documents, `moveBefore` and attribute namespaces (14-K); `blob:` pages in frames and stylesheets linked in shadow trees (14-L); customised built-in elements; canvas text with fonts of one user (15-E); clicks on moving boxes (17-E); the zoomed address under a link (18-E); clearing on exit when Oxide was killed (18-D); fonts that belong to one page only; HDR; 24-J (only outside Windows).

## Not planned

- **Around bot checks and YouTube's 48 seconds** (13-1, 12-7): Oxide says what it is and doesn't work around such checks.
- **DRM video and music:** there is no Encrypted Media Extensions, so Netflix and Spotify's own player won't play.
- **Linux and macOS** (1.6): not a priority, decided by the user on 2026-12-24.
- **The Oxide Account:** passwords are ready for it since Phase 25. It needs a server that somebody runs and pays for, so it is a decision of its own.
- **Sync of everything else,** besides the Oxide Account: decided by the user on 2026-12-31.
- **Accepted as they are:** no downloads over plain HTTP in HTTPS-only mode (16-C); a window closed more than a minute before the last one doesn't come back (19-D).
