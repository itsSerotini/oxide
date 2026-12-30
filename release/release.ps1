# Makes a release of Oxide. See README.md in this folder.
#
#   release.ps1 build                      the package, dist\OxideSetup.exe
#   release.ps1 patch -From <old.exe>      what is different from an earlier package (again for each)
#   release.ps1 sign -Key <file> [-Early] [-Reserve]
#                                          the notes that announce it: dist\OxideRelease.txt, and
#                                          dist\OxideUpdate.txt for browsers before 0.3.0
#   release.ps1 winget                     the manifests for winget, dist\winget
#
# Nothing here publishes anything.
param(
    [Parameter(Mandatory, Position = 0)][ValidateSet('build', 'patch', 'sign', 'winget')][string]$Step,
    [string]$Key,
    [string]$From,
    [switch]$Early,
    [switch]$Reserve
)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)

$Repo = 'https://github.com/itsSerotini/oxide'
$Package = 'dist\OxideSetup.exe'
# Installed copies look for these names for ever: they must not change. The first is for 0.1.0
# and 0.2.0, the second for all since.
$OldNote = 'dist\OxideUpdate.txt'
$Note = 'dist\OxideRelease.txt'
$NoteUrl = "$Repo/releases/latest/download/OxideRelease.txt"
$EarlyUrl = "$Repo/releases/download/early/OxideRelease.txt"
$Patches = 'dist\patches.txt'

function Invoke-Checked([string]$What, [scriptblock]$Do) {
    & $Do
    if ($LASTEXITCODE -ne 0) { throw "$What failed" }
}

function Read-Key([string]$File) {
    if (-not (Test-Path $File)) { return $null }
    $k = (Get-Content $File -Raw).Trim()
    if ($k -notmatch '^[0-9a-f]{64}$') { throw "$File isn't the public half of a key." }
    $k
}

$Public = Read-Key 'release\update-key.txt'
if (-not $Public) { throw 'There is no release\update-key.txt yet: make the key first (release\README.md).' }
$ReservePublic = Read-Key 'release\reserve-key.txt'
$Version = (Select-String -Path Cargo.toml -Pattern '^version = "(\d+\.\d+\.\d+)"').Matches[0].Groups[1].Value
$Files = "$Repo/releases/download/v$Version"

if ($Step -eq 'build') {
    if (git status --porcelain) { throw 'There are changes that are not committed: a release is made of what is.' }
    if (git tag --list "v$Version") { throw "Version $Version is tagged already: raise it in Cargo.toml." }
    New-Item -ItemType Directory -Force dist | Out-Null
    Remove-Item $Package, $OldNote, $Note, $Patches, 'dist\commit.txt', 'dist\*.patch' -ErrorAction SilentlyContinue
    $env:OXIDE_UPDATE_KEY = $Public
    $env:OXIDE_RESERVE_KEY = $ReservePublic
    $env:OXIDE_UPDATE_URL = $NoteUrl
    $env:OXIDE_EARLY_URL = $EarlyUrl
    # (Only for trying updates out: try.ps1.)
    $env:OXIDE_TRY_VERSION = $null
    try {
        Invoke-Checked 'The build' { cargo build --release --locked -p oxide -p oxide-setup }
    } finally {
        Remove-Item Env:OXIDE_UPDATE_KEY, Env:OXIDE_RESERVE_KEY, Env:OXIDE_UPDATE_URL, Env:OXIDE_EARLY_URL -ErrorAction SilentlyContinue
    }
    Copy-Item target\release\oxide-pack.exe dist\oxide-pack.exe -Force
    Invoke-Checked 'Packing' { dist\oxide-pack.exe build target\release\oxide.exe target\release\oxide-setup.exe $Package }
    Set-Content dist\commit.txt (git rev-parse HEAD)
    if (-not $ReservePublic) { Write-Warning 'There is no release\reserve-key.txt: this version knows one key only (release\README.md).' }
    Write-Output "Built $Package, Oxide $Version of $(Get-Content dist\commit.txt). Next: patch, then sign."
    exit
}

if (-not (Test-Path $Package)) { throw "There is no $Package yet: build it first." }

if ($Step -eq 'patch') {
    if (-not $From) { throw 'Say from which package: release.ps1 patch -From <old OxideSetup.exe>' }
    $old = (Resolve-Path $From).Path
    $sha = (Get-FileHash $old).Hash.Substring(0, 8).ToLower()
    $patch = "Oxide-$Version-from-$sha.patch"
    Invoke-Checked 'The patch' { dist\oxide-pack.exe patch $old $Package "dist\$patch" }
    $lines = @(Get-Content $Patches -ErrorAction SilentlyContinue | Where-Object { $_ -notlike "*|$patch" }) + "$old|$patch"
    Set-Content $Patches $lines -Encoding utf8
    Write-Output "Next: another one, or sign."
} elseif ($Step -eq 'sign') {
    if (-not $Key) { throw 'Say where your key is: release.ps1 sign -Key <file>' }
    if ($Reserve -and -not $ReservePublic) { throw 'There is no release\reserve-key.txt, so no browser knows a reserve key.' }
    Remove-Item $OldNote, $Note -ErrorAction SilentlyContinue
    $known = if ($Reserve) { $ReservePublic } else { $Public }
    $channel = if ($Early) { 'early' } else { 'stable' }
    $more = @(Get-Content $Patches -ErrorAction SilentlyContinue | ForEach-Object { $o, $p = $_ -split '\|'; $o; "dist\$p"; "$Files/$p" })
    Invoke-Checked 'Signing' { dist\oxide-pack.exe edition $Key $channel $Package "$Files/OxideSetup.exe" $Note @more }
    # As an installed Oxide will look at it: with the key it was built with.
    dist\oxide-pack.exe check $known $Package $Note
    if ($LASTEXITCODE -ne 0) { Remove-Item $Note; throw "That isn't the key browsers know. Nothing was signed." }
    if (-not $Early -and -not $Reserve) {
        Invoke-Checked 'Signing' { dist\oxide-pack.exe sign $Key $Package "$Files/OxideSetup.exe" $OldNote }
        dist\oxide-pack.exe check $Public $Package $OldNote
        if ($LASTEXITCODE -ne 0) { Remove-Item $OldNote; throw 'The note for browsers before 0.3.0 is no good.' }
    }
    if ($Reserve) { Write-Warning 'Browsers before 0.3.0 know the first key only. Publish the last OxideUpdate.txt that was signed with it.' }
    $all = @($Package, $Note) + @(Get-ChildItem dist\*.patch | ForEach-Object { "dist\$($_.Name)" })
    if (Test-Path $OldNote) { $all += $OldNote }
    Write-Output "Signed. Ready to publish as v$Version of $(Get-Content dist\commit.txt): $($all -join ', ')"
} else {
    $sha = (Get-FileHash $Package).Hash
    $to = 'dist\winget'
    New-Item -ItemType Directory -Force $to | Out-Null
    foreach ($f in Get-ChildItem release\winget\*.yaml) {
        $text = (Get-Content $f.FullName -Raw).Replace('{VERSION}', $Version).Replace('{URL}', "$Files/OxideSetup.exe").Replace('{SHA256}', $sha)
        [IO.File]::WriteAllText((Join-Path (Resolve-Path $to) $f.Name), $text)
    }
    if (Get-Command winget -ErrorAction SilentlyContinue) { Invoke-Checked 'winget' { winget validate --manifest $to --disable-interactivity } }
    Write-Output "The manifests are in $to. Nothing was submitted (release\README.md)."
}
