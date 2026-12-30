# Making a release

A release on GitHub is made of:

| File | For |
|---|---|
| `OxideSetup.exe` | the package: people download it, and so does an Oxide that has no patch |
| `OxideRelease.txt` | the signed note that tells installed copies since 0.3.0 about it |
| `OxideUpdate.txt` | the same for 0.1.0 and 0.2.0, which read nothing else |
| `Oxide-<version>-from-….patch` | what changed since an earlier version: a much smaller download |

Installed copies look for the notes at
`https://github.com/itsSerotini/oxide/releases/latest/download/`. **Every** release needs both, under these names, or
the copies that look for them find nothing and stay as they are for ever.

## Once: the keys

```powershell
oxide-pack keygen <key file> release\update-key.txt
```

- The **key file** proves that an update is from Oxide's makers. It never goes into the repository, a chat or a
  synchronised folder. Keep a copy on something that isn't this computer. If someone else has it, they can make updates
  that Oxide accepts.
- `release\update-key.txt` is its public half. It is committed, and never changes.

### A key in reserve

If the key is lost, copies that know only that one can never be updated again. So versions since 0.3.0 can know a
second one, which lies somewhere else and isn't used until then. **You make it yourself**, once, and before the version
that is to know it:

1. Plug in a USB stick that you keep for this, `E:` here.
2. `cargo run --release -p oxide-setup --bin oxide-pack -- keygen E:\oxide-reserve.key release\reserve-key.txt`
3. Copy the file to another stick, too. Keep both where the first key is not. Never
   copy it to this computer, and don't show it to an assistant.
4. Commit `release\reserve-key.txt`, the public half. `release.ps1 build` finds it there; without it, it warns.

If the first key is ever lost: `release.ps1 sign -Key E:\oxide-reserve.key -Reserve`. Copies since the first version
that knew the reserve take it. 0.1.0 and 0.2.0 know only the first key: publish the last `OxideUpdate.txt` that was
signed with it, which brings them to that version, and that one knows the reserve. Then make a new pair of keys: a
version signed with the reserve can bring them along.

If the first key was **stolen**, that doesn't help: whoever has it can still sign. Then a new version, signed at once,
has to be built with new keys, and people have to be told.

## Each time

1. Raise `version` in `Cargo.toml`, write `release\notes.md`, commit, and wait until GitHub's check of it is green.
2. Try the whole way (below).
3. `release\release.ps1 build` makes `dist\OxideSetup.exe`.
4. `release\release.ps1 patch -From <old OxideSetup.exe>` for each earlier version that many still have: the last one
   or two. Take the files as they were published. A patch fits only the very program it was made from; whoever has
   another one gets the whole package by itself.
5. `release\release.ps1 sign -Key <key file>` makes both notes, and checks them as Oxide would.
6. Publish all of it, for the commit that was built:

```powershell
gh release create v<version> (Get-ChildItem dist\OxideSetup.exe, dist\OxideRelease.txt, dist\OxideUpdate.txt, dist\*.patch) --target (Get-Content dist\commit.txt) --title "Oxide <version>" --notes-file release\notes.md
```

It has to be a normal release: GitHub's "latest" skips drafts and pre-releases. The notes are what "What's new" in
Oxide opens.

The package isn't signed with a certificate, so Windows warns whoever starts it. With one, `oxide.exe` and
`oxide-setup.exe` are signed before they are packed, and the package before the notes are made.

### A version for those who want it early

They chose *Early ones, too* in the settings, and look at a release called `early` as well. The version needs a number
of its own, lower than the next one for everyone (0.4.0 early is 0.3.90, for example).

1. Build and patch as above, then `release\release.ps1 sign -Key <key file> -Early`.
2. Publish it as a **pre-release** with `--prerelease`, with the package, the patches and `OxideRelease.txt`.
3. Put the note where they look, too:

```powershell
gh release create early --prerelease --title "Early versions" --notes "Where Oxide looks for early versions." # only once
gh release upload early dist\OxideRelease.txt --clobber
```

Copies that didn't choose it refuse such a note, wherever it lies. When the version for everyone is newer, those with
the early one get that.

## Trying the whole way

```powershell
release\try.ps1 build
release\try.ps1 run -Root <a folder that isn't there yet>
```

It builds two versions that differ only in their number, signed with a key made for this, and serves them on this
computer. Then it installs the first, waits until it has updated itself, sees that the new one proves itself, removes
it; and once more, where the new one is ended by force in its first seconds and the old one has to come back. It stops
at the first thing that isn't as it should be. With `-Root` everything is in that folder and under other names in the
registry, and the windows stay off-screen: an Oxide that is installed isn't touched.

`-Before <OxideSetup.exe>` begins with a published version instead, and installs over it.

**On a clean Windows:** `release\try.ps1 sandbox` writes `target\try\Oxide.wsb`. Opening it starts Windows Sandbox and
does the same there, installed as for a user. Since 2026-12 the sandbox comes with Smart App Control on, which blocks
programs without a certificate. It has to be turned off in there first, which is the user's decision each time.
What a script can't see is tried there by hand: the setup window with mouse, keyboard and Narrator; the link in the
start menu; *Installed apps* in Windows' settings; the page for the default browser.

## winget

`release\release.ps1 winget` fills in the manifests in `release\winget` for the package in `dist`, and has `winget`
check them if it is there. They can be tried with `winget install --manifest dist\winget` (it has to be allowed first:
`winget settings --enable LocalManifestFiles`, as an administrator).

To have Oxide in `winget`, the three files go as a pull request to
[microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs), into
`manifests/i/itsSerotini/Oxide/<version>/`. That is a step in public under your name, so nothing here does it. Their
checks start the package on a clean Windows; whether they take one without a certificate isn't known. Oxide updates
itself, so a new manifest isn't needed for each version.

## If the profile's format changes

A version on trial keeps each database as it was before it changes its format (HANDOFF §6x). That goes by
`oxide_net::schema::migrate`. Whoever changes a format that isn't a step there, such as that of the locked passwords,
has to keep a copy, too.

Browsers before 0.3.0 start the new package from Oxide's own `Updates\` folder, and wait for it with `--update`. A trial of that way has to start it from there, too: 0.3.0 was tried from another folder, and the fault it had there showed only once it was published. `tests/whole_way.rs` does it right.

Scripts close a trial window by its title, `Oxide`, with `WM_CLOSE`. `taskkill` without `/F` can miss a minimized one, and the window library keeps a visible helper window without a title: closing that one does nothing.

The self-test decides whether a new version is kept, so it has to pass on a computer that has no time for it. In 0.3.0 and 0.3.1 it waited 50 ms after the page's last change, and under full load 123 of 124 failed. `crates/oxide/tests/self_test.rs` starts many at once. Before a release, run `oxide --self-test` of the package while something large is being built.
