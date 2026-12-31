Oxide's fourth release: most sites look right now, pages start faster, and Oxide needs much less memory.

**This is still an early version.** Many pages work well, others don't yet. Please don't rely on it for banking or anything else that matters.

**Sites look right**
- We put 50 well-known sites beside Microsoft Edge. 30 of them look right now, 19 have small faults and one is broken. Before this version it was 5, 26 and 19.
- Reddit, Globo and Netflix no longer stop responding while they load, and neither do the hidden frames many news sites have, which kept the processor busy.
- Fonts have the right weight and size, and characters a font lacks are taken from another one instead of being shown as empty boxes.
- Nested CSS rules, dotted and dashed lines, conic gradients, text filled with a picture, blurred backgrounds, cut-out shapes, blending, and boxes turned in 3D.
- Forms say at the field what is missing.
- Pictures further down a page are fetched when you get near them.
- **Looks Wrong Here**, in the menu of a page, keeps a picture of it on your computer, so you can show us what is wrong. Nothing is sent.

**Faster, and lighter**
- A page is ready for its scripts in a fraction of the time, and scripts of sites you come back to don't have to be prepared again.
- 250 to 450 MB less memory for each window, on the pages we measured.
- HTTP/3, and connections that are opened before they are needed. Older servers aren't asked for more than six files at once any more, which some took for an attack.
- Tabs can be put to sleep by hand.

**Good to know**
- **If you have 0.3.0 or later**, this version comes by itself. From 0.1.0 or 0.2.0, Oxide finds it and asks you to restart. Once it works on your computer, you can't go back to an older version with the same profile.
- Working out how a page looks takes a little longer than in 0.3.2, as there is more to work out. We are on it.
- Some sites, such as Google, Instagram and Spotify, give Oxide a simpler page because they don't know it.
- On a computer you share, keep the folder the installer suggests: others may be able to change one like `C:\Oxide`.
- If something is wrong, please [open an issue](https://github.com/itsSerotini/oxide/issues).

**Installing**
- For Windows 11, 64 bit. Download `OxideSetup.exe` below and open it. It needs no administrator.
- Windows will warn that it doesn't know the program, as it has no paid certificate: choose *More info*, then *Run anyway*.
- If Windows' Smart App Control is on, it blocks Oxide completely, for the same reason.

`OxideRelease.txt`, `OxideUpdate.txt` and the `.patch` files are for Oxide itself; you don't need them.
