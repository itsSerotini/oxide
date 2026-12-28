Oxide's second release: passwords, private windows, find in page, and many more pages that work.

**This is still an early version.** Many pages work well, others don't yet. Please don't rely on it for banking or anything else that matters.

**New**
- **Passwords.** Oxide keeps, fills and makes them, locked on your computer. Bring yours along from another browser or manager as a CSV file, set a main password if you like, or use KeePassXC instead (tried so far only against a stand-in for it).
- **Private windows** that forget everything when you close them, except files you download and bookmarks you make.
- **Find in page**, a history you can search and clean up, and bookmarks in folders or on a bar.
- **Tabs you can arrange:** pin them, group them by name and colour, drag them, and keep things apart in workspaces.
- **Sites have to ask** before they show notifications or read what you copied.

**Pages**
- Forms work with files, sliders, colours, dates and lists.
- Moving pictures, AVIF, and pictures in the right size and shape; those missing on Wikipedia are there.
- Sites can keep data for later (IndexedDB, Cache API), and workers can use the network.
- The ad blocker also takes tracking parameters out of addresses.

**Safer**
- An update installs exactly the file that was checked.
- Web fonts are unpacked in the page's locked-in process.

**Good to know**
- If you have 0.1.0, Oxide offers you this version by itself. You can't go back to 0.1.0 with the same profile afterwards.
- Your passwords are only on this computer; there is no sync yet.
- Windows Hello and connecting to the real KeePassXC haven't been tried by hand yet. If something is wrong there, please [open an issue](https://github.com/itsSerotini/oxide/issues).

**Installing**
- For Windows 11, 64 bit. Download `OxideSetup.exe` below and open it. It needs no administrator.
- Windows will warn that it doesn't know the program, as it has no paid certificate: choose *More info*, then *Run anyway*.
- If Windows' Smart App Control is on, it blocks Oxide completely, for the same reason.

`OxideUpdate.txt` is for Oxide itself; you don't need it.
