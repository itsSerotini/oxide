# What Oxide can do

The details, part by part. The short version is in the [README](../README.md), and the state of the code in [HANDOFF.md](../HANDOFF.md).

**Networking** (`oxide-net`)
- HTTP/1.1 and HTTP/2 over `hyper`, negotiated with ALPN, and HTTP/3 where a site offers it and the network lets it through; TLS via `rustls` with the `aws-lc-rs` provider and post-quantum key exchange (X25519MLKEM768) where the server supports it.
- HTTPS-Only mode by default: `http://` URLs and redirects are upgraded. It can be loosened for all sites or for one.
- Redirects (up to 20), timeouts, a 32 MiB body cap, streaming progress, and gzip/deflate/brotli/zstd decoding.
- HTTP cache with revalidation (`ETag`, `Last-Modified`) and `Vary`, with an answer for each kind of request: a 64 MiB in-memory LRU backed by a 256 MB on-disk tier.
- What a page says it will need (`preconnect`, `dns-prefetch`, `preload`, `modulepreload`) is asked for a moment sooner.
- Cookie jar partitioned by top-level site (registrable domain from the public-suffix list), with `SameSite`, `Secure`, `HttpOnly` and persistent cookies; cookies for a public suffix are refused.
- CORS for script requests, including preflights, whose answers are kept as long as the server says, and credentialed requests.
- WebSocket client connections (RFC 6455) for pages, made by the browser with the page's cookies, origin and HTTPS policy.
- Ad and tracker blocking for every kind of request, with EasyList, EasyPrivacy, 13 more lists to pick from and your own rules. The lists update themselves. The shield next to the star counts what was blocked; its panel says what and by which list, and turns it off for a site or everywhere.
- Private windows: nothing of them is kept but bookmarks and the files you save.
- Sites ask before they show notifications or read what you copied; the answer is kept for each site.
- A link another program opens (`mailto:`, `tel:`, …) asks first, every time, and names the program.
- Passwords: kept locked in a file of their own, offered where you sign in, made for new accounts. A main password if you want one, Windows Hello before one is shown. In from Chrome, Google, Edge, Firefox, Bitwarden, 1Password and Apple, and out as Google takes them. KeePassXC can take over (tried only with a stand-in for it so far).
- Charset detection: BOM, `Content-Type`, `<meta>` prescan, then UTF-8.

**HTML and CSS** (`oxide-html`, `oxide-css`)
- Byte-oriented HTML5 tokenizer and an error-tolerant tree builder producing an arena DOM, with a mutation API for scripts.
- CSS Syntax Level 3 tokenizer and parser; `@media`, `@supports`, `@layer`, `@scope`, `@container`, `@property`, `@counter-style` and `@import` (fetched concurrently).
- Selectors: type, class, id, attribute (all operators), combinators, structural pseudo-classes (also `:nth-child(… of S)`), `:not()`/`:is()`/`:where()`, `::before`/`::after`, and live `:hover`, `:active`, `:focus` and `:focus-visible`.
- Media Queries Level 4, including range syntax and `prefers-color-scheme`.
- `calc()`/`min()`/`max()`/`clamp()`, custom properties with `var()`, modern and legacy colour syntax up to `oklch()`, `color-mix()` and `light-dark()`.
- Cascade with origins, `!important`, presentational hints and quirks-mode table rules; selector matching runs in parallel with `rayon`. Hover and focus changes restyle incrementally.
- Rules in rules (nesting), and `font-feature-settings`, `font-variant` and `text-decoration` with its styles.
- Shadow DOM style scoping: each shadow tree's `<style>` sheets apply inside it only, with `:host`, `:host()`, `::slotted()` and `::part()`.

**Layout** (`oxide-layout`)
- Block flow with margin collapsing, floats and block formatting contexts.
- Inline layout: `white-space` modes, line breaking, baseline alignment, inline backgrounds and borders.
- Flexbox (row/column, wrap, grow/shrink, gaps, alignment) including `align-content`, CSS Grid (tracks with `fr`, `minmax()` and `repeat(auto-fill)`, named areas and lines, auto-placement, also `dense`, and `subgrid`), text in columns, automatic table layout with `colspan`, `rowspan` and `border-collapse`, and relative, absolute and fixed positioning with `z-index`.
- `text-align: justify`, `overflow-wrap` and `word-break`; scroll containers (`overflow: auto`) that scroll with the wheel.
- Layout runs on its own thread; media queries and viewport units follow the window size.
- CSS counters, also with styles of a page's own.
- Overflow clipping, list markers, replaced elements (images, form controls) and a flat display list with hit-testing regions.
- Iframes laid out and painted inside their box, in the page's paint order; modal dialogs on top of everything; shadow hosts render their flat tree (slots, fallback content).
- Multi-line `<textarea>` with wrapping, scrolling to the caret, selections and IME composition.

**Rendering** (`oxide-gfx`)
- A single instanced SDF pipeline for rounded rectangles, borders, gradients, soft shadows and stroked icons.
- Text shaping and rasterisation through `glyphon` / cosmic-text, with a shared glyph atlas and shaping caches.
- Images as GPU textures with mipmaps: PNG, JPEG, GIF, WebP, AVIF, ICO, BMP, SVG via `resvg`, and `data:` URLs, all decoded in the page's sandboxed process. GIF, WebP and APNG move, only while they are seen, and not with reduced motion.
- `<picture>`, `srcset` with `sizes`, `object-fit` and `object-position`; several backgrounds on one box, with size, position, repeat, origin, clip and attachment; `mask-image`.
- Linear, radial, conic and repeating gradients, mixed in the colour space they ask for, outer and inner `box-shadow`, per-corner `border-radius`, `transform` (also `translate`, `rotate` and `scale`), also in space with `perspective`, and `@font-face` web fonts (WOFF2, WOFF, TrueType, OpenType).
- `filter`, `backdrop-filter`, `mix-blend-mode`, `clip-path`, text shadows, text filled with a background, and dotted, dashed, double and wavy lines.
- CSS transitions, `@keyframes` animations and `element.animate()`; `transform` and `opacity` move without a layout.
- On-demand rendering with FIFO (vsync) presentation; an idle window draws nothing, and only what changed is painted again.

**JavaScript and interaction** (`oxide-js`, `oxide-core`)
- V8, which starts from a snapshot with Oxide's own scripts in it. Compiled scripts are kept for the next visit; they are made apart from pages, so that no page can leave code for another.
- A per-page event loop: timers, `requestAnimationFrame`, promises and microtasks, `DOMContentLoaded` and `load`.
- WebAssembly (including streaming compilation), `Intl`, and dedicated Web Workers, which can use the network and storage.
- IndexedDB and the Cache API, kept apart for each top-level site.
- A time limit per script task and a memory limit per page: a runaway page fails alone.
- ES modules (`<script type=module>`, `import`, dynamic `import()`, import maps), custom elements and Shadow DOM.
- DOM bindings for nodes, events (capture and bubble), `classList`, `dataset`, `style`, `innerHTML`, `MutationObserver`, `fetch`/`XMLHttpRequest` with byte-exact bodies, `URL`, `FormData`, `Blob`, `TextEncoder`/`TextDecoder`, `localStorage` (persisted per origin), `WebSocket`, canvas 2D (with pictures, videos, patterns, shadows and `ImageBitmap`) and more.
- Iframes: frames of the page's own origin share its renderer and can be reached by scripts; other origins and sandboxed frames run in their own process, and `postMessage` to them goes through the browser, which checks origins.
- `document.write`, `<dialog>`, the session history (`pushState`, `popstate`, Back and Forward within a page), and typing in date and time fields.
- Pointer, focus and keyboard events routed to the page; editable text fields with click-to-place caret, selection, copy/cut/paste and IME; a `<select>` popup and list boxes; sliders; pickers for colours, dates, weeks, months and times; choosing and dropping files, sent straight from the disk; popovers; keyboard scrolling; checkboxes, radios, labels and GET/POST form submission, also into named frames and tabs.

**Process isolation and persistence**
- Each loaded tab runs its DOM and scripts in a separate renderer process (`oxide --renderer`) that talks to the browser over length-prefixed `postcard` frames, which the browser decodes as untrusted input. On Windows that process has no network and can't read your files. Networking, cookies, styling, layout and painting stay in the browser process.
- On Windows, renderers drop their privileges, run at Low integrity and sit in a job object with memory and UI limits. A crashed renderer shows a recovery page without affecting other tabs; a hung one is flagged after 10 s (Wait / Stop page) and stopped after 30 s.
- A SQLite profile stores history, bookmarks, the open session (workspaces, pinned tabs, tab groups with their colours, back/forward lists), persistent cookies and each site's `localStorage` (partitioned by top-level site). The tabs of every window are restored on start. Its databases are schema-versioned and migrate in place. "Clear Browsing Data" removes history, cached files, cookies and site storage, all or for a time range, in every open window.

**Video and sound** (`oxide-media`)
- MP4 (H.264, AAC) and WebM (VP8, VP9, AV1; Vorbis, Opus) files and Media Source Extensions, decoded by Windows in hardware where it can. VP9 and AV1 need Windows' decoder for them.

**Browser UI** (`oxide-ui`)
- Collapsible, resizable sidebar with navigation controls, omnibox and workspaces.
- Tabs you can arrange: pin them, put them in groups with a name and a colour that fold, and in as many as 50 workspaces, which can be added, renamed, moved and removed (you are asked what happens to the tabs). A tab or a whole group can also go to another window or to one of its own. By dragging, in the sidebar and along the top, or from the menu of a tab, a group or a workspace (right button, or the keyboard's menu key).
- Floating command palette (`Ctrl+K` / `Ctrl+L`) with fuzzy search over open tabs, commands, workspaces, bookmarks and history; text that isn't a URL is searched with the engine you choose (DuckDuckGo by default), and an engine's keyword picks another for one search.
- The address bar finishes addresses you know while you type, those you visit often first. What you typed, visited and bookmarked stays on your computer.
- Find in page (`Ctrl+F`): counts and marks every hit, also inside frames, and goes from one to the next. The page can't tell that you search.
- History (`Ctrl+H`): every visit by day, with a search; delete one, several or a whole day.
- Bookmarks (`Ctrl+Shift+O`) in folders, which you can put in order by dragging, rename and search; a bookmarks bar (`Ctrl+Shift+B`); import from another browser's bookmarks file, and export.
- Split view, zen (fullscreen) mode, dark and light themes, and tabs that go to sleep after 10 minutes in the background, or when you say so.
- Downloads (`Ctrl+J`), one list for all windows: progress, cancel, open and show in folder. One that broke off goes on where it stopped, also after a restart, if the server can tell that it still has the same file; otherwise it starts over. Links, images and pages can be saved under a name you choose. No existing file is overwritten unless you say so, and a page that saves several files at once has to ask.
- Several windows (`Ctrl+N`), each with its own tabs. All that were open come back on the next start, also after a crash, each where it was and as large. "Close All Windows" closes them together.
- **Settings** (`oxide://settings`, the gear next to the star, or `Ctrl+,`), with a search. They apply at once, in every window, and one file takes them all to another profile:
  - Look: themes, every colour, fonts, sizes, corners and motion; save, export and import a theme.
  - Layout: tabs left, right or along the top, where the address is, and which buttons are where.
  - Shortcuts for every command.
  - Search engines, what opens at start, the new-tab and home pages, downloads, page zoom, page fonts and languages.
  - Cookies, HTTPS, autoplay, pop-ups and clearing on exit, with exceptions for single sites.
  - *Info*: the installed version, Oxide's website, and *Check for updates* with the answer beside it (a build that doesn't update itself says why).
- "Looks Wrong Here" in a page's menu keeps a picture and the page in your downloads folder, for a report. Nothing is sent.
- Forms say at the field what is missing, before they are sent.
- Page zoom (`Ctrl++`, `Ctrl+-`, `Ctrl+0`, or `Ctrl` and the wheel), kept for each site.
- Tabs that a page opens by itself are blocked and announced; you can let them through.
- A context menu for links, images and the page itself.
- New versions come by themselves (Windows, installed): found, downloaded and checked in the background, and used once all windows were closed. Usually only what changed is downloaded; a download that was cut short goes on where it stopped, and none starts over a connection that costs by use. If a new version doesn't start, the one before comes back, with the profile as it was. *Settings → General → New versions*: by themselves, ask me first, only tell me, or never; early versions for those who want them; and whether Oxide says so once after an update.
- A setup program in Oxide's look, light and dark, for installing, repairing and removing: one button, with choices behind *Options* (folder, shortcuts, default browser, updates). It needs no administrator, and works with the keyboard and with screen readers. `--quiet` does it without a window.
- Can be the default browser (Windows): the installer puts Oxide on the system's list, and *Settings → General* leads to the system's page where you choose it. Links from other programs open in the window you used last.
- Internal pages: `oxide://newtab`, `oxide://about`, `oxide://history`, `oxide://bookmarks`, `oxide://passwords` and `oxide://tokens`, a live specimen of the design system.
- Docked DevTools (`F12`): an Elements panel with the DOM tree, computed styles and an element picker; a Console that shows the page's output and runs JavaScript in it; and a Network panel with a waterfall. `oxide --devtools` opens it at startup.

## Keyboard shortcuts

These are the defaults; each can be changed under *Settings → Shortcuts*.

| Keys | Action |
|---|---|
| `Ctrl+K` | Command palette; results open in a new tab |
| `Ctrl+L` | Command palette prefilled with the current URL; navigates the current tab |
| `Ctrl+T` | New tab (opens the palette) |
| `Ctrl+N` | New window |
| `Ctrl+Shift+N` | New private window |
| `Ctrl+W` | Close tab |
| `Ctrl+Shift+T` | Reopen the closed tab, group or workspace |
| `Ctrl+R` / `F5` | Reload |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Alt+←` / `Alt+→` | Back / forward (mouse back/forward buttons also work) |
| `Ctrl+J` | Downloads |
| `Ctrl+,` | Settings |
| `Ctrl+D` | Bookmark the page |
| `Ctrl+F` | Find in the page |
| `F3` / `Shift+F3`, `Ctrl+G` / `Ctrl+Shift+G` | Next / previous hit |
| `Ctrl+H` | History |
| `Ctrl+Shift+O` | Bookmarks |
| `Ctrl+Shift+B` | Show or hide the bookmarks bar |
| `Alt+Home` | Home page |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Page zoom |
| `Ctrl+B` | Collapse or expand the sidebar |
| `Ctrl+\` | Toggle split view |
| `Ctrl+Alt+S` / `F11` | Zen mode (fullscreen, chrome hidden) |
| `Ctrl+Shift+M` | Menu of the tab: pin, mute, group, move, close others |
| `Ctrl+Shift+Page Up` / `Page Down` | Move the tab, also into and out of groups |
| `Alt+1` – `Alt+9` | Switch workspace |
| `Tab` / `Shift+Tab`, `Enter` / `Space` | Move keyboard focus through the chrome, activate |
| Menu key, `Shift+F10` | Menu of the tab, group or workspace that has the focus |
| `F12` / `Ctrl+Shift+I` | Toggle DevTools |
| `Ctrl+Shift+C` | Inspect an element (DevTools picker) |
| `Ctrl+Shift+Del` | Clear browsing data |
| `Esc` | Leave zen mode, clear focus |
| `Ctrl+click` on a link | Open in a new tab |
| Double-click, triple-click in a page | Select a word, a paragraph |

Inside the command palette, `↑`/`↓` or `Tab` move the selection, `Enter` opens it and `Esc` closes the palette. Keys not claimed by a browser shortcut go to the page that was clicked last (or the active tab): `Ctrl+C`/`Ctrl+X`/`Ctrl+V` copy, cut and paste, arrows, `Page Up`/`Page Down`, `Space` and `Home`/`End` scroll, and an open `<select>` popup takes `↑`/`↓`, `Enter` and `Esc`.

## What is missing

Not everything, but what is most often noticed.

- **CSS:** `background-blend-mode`; masks that are sized or repeated; heights of `stretch`; colours outside sRGB are brought into it; writing goes only from left to right and top to bottom.
- **JavaScript:** `import()` of a module that isn't loaded yet blocks the page until it arrives; no customized built-in elements or WebGL; a tab opened by `window.open` can be spoken to, but its document can't be reached; canvas has no text shaping, no conic gradients and no `OffscreenCanvas`.
- **Pictures:** HDR is shown like any other picture; an AVIF never moves.
- **Browser:** a tab or group that goes to another window loads its page again there; no PDF viewing, printing, extensions or sync, no sign-in box of a server, no passkeys, no import straight from another browser, and no support for screen readers.
- **Writing:** only `<input>` and `<textarea>` take text, so rich text editors can't be written in.
- **Web apps:** no service workers, `EventSource`, `SharedWorker` or locks; a `BroadcastChannel` delivers nothing; `crypto.subtle` can only hash.
- **Security rules of sites:** Content-Security-Policy, `frame-ancestors`, `X-Frame-Options` and Subresource Integrity aren't applied.
- **Media:** no camera, microphone, calls or screen sharing, no HLS or subtitles, a live MP3 radio stream did not start, no DRM.
- **Finding text:** not in what is typed into fields; editors that rely on `document.execCommand` don't work.
- **Network:** a saved page lacks what is in frames and canvases.
- **Platforms:** only Windows 11 is tested; see [development.md](development.md#prerequisites).
