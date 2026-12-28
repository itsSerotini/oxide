# Making a release

A release is two files on GitHub: `OxideSetup.exe`, and `OxideUpdate.txt`, the signed note that tells
installed copies about it. They look for the note at
`https://github.com/itsSerotini/oxide/releases/latest/download/OxideUpdate.txt`.

## Once: the key

```powershell
oxide-pack keygen <key file> release\update-key.txt
```

- The **key file** proves that an update is from Oxide's makers. It never goes into the repository, a chat or a
  synchronised folder. Keep a copy on something that isn't this computer. If it is lost, installed copies can't be
  updated any more; if someone else has it, they can make updates that Oxide accepts.
- `release\update-key.txt` is its public half. It is committed, and never changes.

## Each time

1. Raise `version` in `Cargo.toml` (not for the first one), write `release\notes.md`, commit, and wait until GitHub's check of it is green.
2. `release\release.ps1 build` makes `dist\OxideSetup.exe`.
3. Try it on a clean Windows (Windows Sandbox): install it, open a page, update from the version before, remove it.
   Since 2026-12 the sandbox comes with Smart App Control on, which blocks programs without a certificate. It has to be
   turned off in there first, which is the user's decision each time.
4. `release\release.ps1 sign -Key <key file>` makes `dist\OxideUpdate.txt`, and checks it as Oxide would.
5. Publish both, for the commit that was built:

```powershell
gh release create v<version> dist\OxideSetup.exe dist\OxideUpdate.txt --target (Get-Content dist\commit.txt) --title "Oxide <version>" --notes-file release\notes.md
```

It has to be a normal release: GitHub's "latest" skips drafts and pre-releases. **Every** release needs both files,
or installed copies find no note.

The package isn't signed with a certificate, so Windows warns whoever starts it. With one, `oxide.exe` and
`oxide-setup.exe` are signed before they are packed, and the package before the note is made.
