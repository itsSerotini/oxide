<div align="center">

<img src="assets/icon/oxide-icon.svg" alt="" width="112" height="112">

# Oxide

**A web browser written from scratch in Rust.**<br>
Its own HTML parser, CSS engine, layout and GPU painting. Not another Chromium.

[**Download for Windows**](https://github.com/itsSerotini/oxide/releases/latest) · [What works](#what-works-and-what-doesnt) · [What comes next](#what-comes-next) · [Build it](#build-it-yourself) · [How it works](#how-it-works)

[![Release](https://img.shields.io/github/v/release/itsSerotini/oxide?color=c2552d)](https://github.com/itsSerotini/oxide/releases/latest)
[![CI](https://github.com/itsSerotini/oxide/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/itsSerotini/oxide/actions/workflows/ci.yml)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue)](LICENSE.txt)

<img src="docs/images/oxide.png" alt="Oxide showing the Wikipedia article about Rust, with its tabs in a dark sidebar" width="900">

</div>

> [!WARNING]
> **Oxide is young.** Many sites work well, others look wrong or don't work yet. Please don't use it for banking or anything else that matters.

## Install

You need Windows 11, 64 bit.

1. Download **`OxideSetup.exe`** from the [latest release](https://github.com/itsSerotini/oxide/releases/latest).
2. Open it. Windows warns that it doesn't know the program, because Oxide has no paid certificate: choose *More info*, then *Run anyway*.
3. That's all. It installs for you alone and needs no administrator.

If Windows' **Smart App Control** is on, it blocks Oxide and offers no *Run anyway*, for the same reason. You can see whether it is on under *Windows Security → App & browser control*. Turning it off makes Windows less strict with every program, so think about whether you want that.

Oxide gets new versions itself, in the background, and uses them once you have closed it: it never restarts on its own. It accepts only those signed with its own key, and if one doesn't start on your computer, the version before comes back. In the settings you can have it ask first, only tell you, or never look. (0.1.0 and 0.2.0 still ask you to press *Restart*.) To remove it, use *Installed apps* in Windows' settings.

## What you get

- **Tabs where you want them.** In a sidebar, or along the top. Pin the ones you always need, group others by name and colour, and drag them where they belong, to another window too. Workspaces keep things apart, and split view shows two pages side by side.
- **One box for everything.** `Ctrl+K` finds open tabs, history, bookmarks and commands, opens addresses and searches the web. It finishes the addresses you know.
- **Finding things again.** Find in page, a history you can search and clean up, and bookmarks in folders or on a bar. Bring them along from another browser.
- **An ad and tracker blocker, built in.** It's on from the start. The shield shows what was blocked, and turns it off for a site.
- **Your look.** Themes, colours, fonts, sizes, corners and a shortcut for every command, all in the settings and without a restart.
- **Private by default.** HTTPS only, cookies kept apart for each site, and pop-ups blocked. Sites have to ask before they show notifications or read what you copied. Private windows forget everything when you close them, except files you download and bookmarks you make.
- **A password manager.** Oxide Password Manager keeps, fills and makes passwords, locked on your computer. Bring yours along from Google, Chrome, Firefox, Bitwarden and others with a file. If you like another manager better, switch right at the password field: KeePassXC today, more later.
- **The everyday things.** Downloads that go on where they stopped, video and sound, page zoom, and all your windows and tabs back after a restart.
- **Pages that do more.** Forms with files, sliders, colours and dates, moving pictures and AVIF, and sites that keep data for later.
- **Developer tools.** `F12` shows the page's elements, styles, console and network.

<table>
<tr>
<td width="50%"><img src="docs/images/themes.png" alt="The appearance settings, with eight themes to choose from"></td>
<td width="50%"><img src="docs/images/tabs-on-top.png" alt="Oxide in its light theme, with the tabs along the top"></td>
</tr>
<tr>
<td align="center"><sub>Themes, and everything they are made of</sub></td>
<td align="center"><sub>Light, with the tabs along the top</sub></td>
</tr>
</table>

### Shortcuts to start with

| Keys | What they do |
|---|---|
| `Ctrl+K` | Search, open or run anything |
| `Ctrl+L` | Change the address of this tab |
| `Ctrl+T` / `Ctrl+W` | Open / close a tab |
| `Ctrl+Shift+T` | Reopen a closed tab |
| `Ctrl+Tab` | Next tab |
| `Ctrl+F` | Find in the page |
| `Ctrl+H` | History |
| `Ctrl+Shift+O` | Bookmarks |
| `Ctrl+Shift+N` | Private window |
| `Ctrl+\` | Split view |
| `Ctrl+B` | Show or hide the sidebar |
| `F11` | Only the page |
| `Ctrl+J` | Downloads |
| `Ctrl+,` | Settings, with all the other shortcuts |

## What works, and what doesn't

Sites such as Wikipedia, Hacker News, MDN and the Rust documentation load, run their scripts and can be used. Of 50 known sites that were put beside Edge on 2026-12-31, 30 looked right, 19 had small faults and one was broken ([the list](crates/oxide-sites/marks.txt)). Every change is checked against a chosen part of the browser makers' shared [web platform tests](https://github.com/web-platform-tests/wpt): 61,824 single checks pass there today, and none of them may stop passing. It is far from all of the web.

Good to know before you try it:

- **YouTube** plays, but its server may stop a video after about a minute.
- **Google and other sites** may ask you to prove that you aren't a robot.
- **Passwords** stay on this computer: there is no sync yet. Google's manager lets no other browser on Windows connect to it, so its passwords come over as a file. KeePassXC was tried only against a stand-in so far.
- **Not there yet:** typing into rich text editors (many mail, chat and document sites), service workers, passkeys, the security rules sites set (such as Content-Security-Policy), PDF viewing, printing, WebGL, calls, extensions, sync and support for screen readers.
- **Only Windows.** On macOS and Linux it has never been tried, and pages wouldn't be locked in there.

The full list is in [docs/features.md](docs/features.md). Something broken? [Open an issue](https://github.com/itsSerotini/oxide/issues) with the page's address and what you expected.

## What comes next

Phases 1 to 29 are done. These are planned, in this order; plans can change. Version 1.0 comes at the end.

| Phase | What it brings |
|---|---|
| **30–31** | **Fast, and writable:** no slow or late pages, and typing into mail, chat and document editors |
| **32–34** | **Safe and at home:** the security rules sites set, web apps that work offline, passkeys, and bringing your things over |
| **35–37** | **Documents and media:** PDF and printing, more sites that look right, picture-in-picture and subtitles |
| **38–39** | **3D and calls:** WebGL, camera, microphone and screen sharing |
| **40–41** | **For everyone:** screen readers, right-to-left, other languages, and ready for the public |
| **42–47** | **AI-Ready:** see below |
| **48** | **Extensions,** and 1.0 |

**Also thought of, without a date:** an Oxide Account that keeps passwords the same on several computers (the groundwork is there, the service isn't). DRM video, such as Netflix, isn't planned.

### AI-Ready

AI agents will be able to use Oxide for whatever you want, under rules you set. **None of it is built yet.** The design is in [docs/ai.md](docs/ai.md).

- **Agents on your computer**, such as Claude Code, connect to Oxide: first to see and inspect pages and their live DOM, then to click, type and change things.
- **An agent built into the browser**, for any model you have a key for, or one that runs on your computer.
- **Work with code:** a project folder, commands, and browser automation in Python that the agent writes, runs and repairs.
- **You decide.** It is off until you turn it on. Every ability can be off, ask or allow, and risky steps ask first. Each limit can be loosened or switched off, after a warning about what that means.

The whole plan, with every small fix, is in [NEXT_STEPS.md](NEXT_STEPS.md).

## How it works

```mermaid
flowchart LR
    subgraph Browser
        net[Network<br>TLS, cache, cookies, blocker]
        look[HTML and CSS]
        place[Layout]
        paint[Painting<br>on the GPU]
        net --> look --> place --> paint
    end
    subgraph Page["One locked-in process per page"]
        js[DOM and scripts<br>V8]
    end
    look <-->|checked messages| js
```

Every page runs in a process of its own. On Windows that process has no network and can't read your files. It can only send the browser messages, and the browser treats every one of them as if an attacker had written it. If a page crashes, only that page is gone.

- **Written for Oxide:** the HTML parser, the CSS engine, layout, painting, the DOM, the sandbox, the password store and the whole user interface.
- **Not written for Oxide:** [V8](https://v8.dev) runs JavaScript and WebAssembly, [`hyper`](https://hyper.rs) and [`rustls`](https://github.com/rustls/rustls) speak to servers, [`wgpu`](https://wgpu.rs) speaks to the graphics card, [SQLite](https://sqlite.org) stores your data, and Windows decodes video.

## Build it yourself

You need [Rust](https://rustup.rs) 1.91 or newer, the MSVC build tools, and internet for the first build.

```sh
git clone https://github.com/itsSerotini/oxide.git
cd oxide
cargo run --release
```

Tests, running without a window, the crates and all the switches are in [docs/development.md](docs/development.md).

## Contributing

Bug reports with a page's address help most. For code, please open an issue before a larger change, as much still moves. Then read [docs/development.md](docs/development.md) and [HANDOFF.md](HANDOFF.md), which describes the inside in detail. What comes next is in [NEXT_STEPS.md](NEXT_STEPS.md).

## License

[Mozilla Public License 2.0](LICENSE.txt). V8's licences are in [licenses/V8.txt](licenses/V8.txt). The pictures show pages of [Wikipedia](https://en.wikipedia.org/wiki/Rust_(programming_language)) (text under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)) and of [The Rust Programming Language](https://doc.rust-lang.org/book/).
