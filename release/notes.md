Oxide's third release, corrected: a proper installer, updates that come by themselves, and modern CSS.

**What 0.3.2 corrects:** on a slow or busy computer, Oxide could think that a new version doesn't work there. An update then went back to the version before, and the setup program reported a failure although everything was in place. If that happened to you, this version comes by itself; there is nothing you have to do.

**What 0.3.1 corrected:** updating from 0.1.0 or 0.2.0 to 0.3.0 ended with the message "Oxide couldn't be updated", although it had worked. If you saw it, nothing is wrong with your Oxide: close the message, and this version comes by itself. Everything below is new since 0.2.0.

**This is still an early version.** Many pages work well, others don't yet. Please don't rely on it for banking or anything else that matters.

**New**
- **A setup window** in Oxide's own look, with one button to install. Behind *Options*: the folder, shortcuts, the default browser, and how updates come.
- **Updates by themselves.** Oxide gets new versions in the background and uses them once you have closed all its windows. It never restarts on its own. In the settings you can choose to be asked first, only told, or neither.
- **A way back.** If a new version doesn't start on your computer, the one before returns, with your tabs, passwords and settings as they were.
- **Smaller updates.** From this version on, only what changed is downloaded, and never over a metered connection unless you allow it.

**Pages**
- Sites are told correctly what Oxide can do and how wide a box is (`@supports`, container queries), so more of them show their real design.
- Turned, slanted and mirrored boxes are drawn, clicked and scrolled where they are seen.
- Better grids, text in columns, numbered counters, style layers, and animations that scripts control.

**Good to know**
- **If you have 0.1.0 or 0.2.0**, Oxide finds this version by itself and asks you to restart. That is the last time it has to ask. Once this version works on your computer, you can't go back to an older version with the same profile.
- If you had turned off looking for new versions, that stays so.
- Not there yet: turning in 3D, nested CSS rules, conic gradients.
- On a computer you share, keep the folder the installer suggests: others may be able to change one like `C:\Oxide`.
- If something is wrong, please [open an issue](https://github.com/itsSerotini/oxide/issues).

**Installing**
- For Windows 11, 64 bit. Download `OxideSetup.exe` below and open it. It needs no administrator.
- Windows will warn that it doesn't know the program, as it has no paid certificate: choose *More info*, then *Run anyway*.
- If Windows' Smart App Control is on, it blocks Oxide completely, for the same reason.

`OxideRelease.txt` and `OxideUpdate.txt` are for Oxide itself; you don't need them.
