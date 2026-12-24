# Makes a release of Oxide. See README.md in this folder.
#
#   release.ps1 build               the package, dist\OxideSetup.exe
#   release.ps1 sign -Key <file>    the note that announces it, dist\OxideUpdate.txt
#
# Nothing here publishes anything.
param(
    [Parameter(Mandatory, Position = 0)][ValidateSet('build', 'sign')][string]$Step,
    [string]$Key
)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)

$Repo = 'https://github.com/itsSerotini/oxide'
# Installed copies look here for ever: these two names must not change.
$NoteUrl = "$Repo/releases/latest/download/OxideUpdate.txt"
$Package = 'dist\OxideSetup.exe'
$Note = 'dist\OxideUpdate.txt'
$PublicFile = 'release\update-key.txt'

function Invoke-Checked([string]$What, [scriptblock]$Do) {
    & $Do
    if ($LASTEXITCODE -ne 0) { throw "$What failed" }
}

if (-not (Test-Path $PublicFile)) { throw "There is no $PublicFile yet: make the key first (release\README.md)." }
$Public = (Get-Content $PublicFile -Raw).Trim()
if ($Public -notmatch '^[0-9a-f]{64}$') { throw "$PublicFile isn't the public half of a key." }
$Version = (Select-String -Path Cargo.toml -Pattern '^version = "(\d+\.\d+\.\d+)"').Matches[0].Groups[1].Value
$Commit = git rev-parse HEAD

if ($Step -eq 'build') {
    if (git status --porcelain) { throw 'There are changes that are not committed: a release is made of what is.' }
    if (git tag --list "v$Version") { throw "Version $Version is tagged already: raise it in Cargo.toml." }
    New-Item -ItemType Directory -Force dist | Out-Null
    Remove-Item $Package, $Note, 'dist\commit.txt' -ErrorAction SilentlyContinue
    $env:OXIDE_UPDATE_KEY = $Public
    $env:OXIDE_UPDATE_URL = $NoteUrl
    try {
        Invoke-Checked 'The build' { cargo build --release --locked -p oxide -p oxide-setup }
    } finally {
        Remove-Item Env:OXIDE_UPDATE_KEY, Env:OXIDE_UPDATE_URL
    }
    Copy-Item target\release\oxide-pack.exe dist\oxide-pack.exe -Force
    Invoke-Checked 'Packing' { dist\oxide-pack.exe build target\release\oxide.exe target\release\oxide-setup.exe $Package }
    Set-Content dist\commit.txt $Commit
    Write-Output "Built $Package, Oxide $Version of $Commit. Next: sign it."
} else {
    if (-not $Key) { throw 'Say where your key is: release.ps1 sign -Key <file>' }
    if (-not (Test-Path $Package)) { throw "There is no $Package yet: build it first." }
    Invoke-Checked 'Signing' { dist\oxide-pack.exe sign $Key $Package "$Repo/releases/download/v$Version/OxideSetup.exe" $Note }
    # As an installed Oxide will look at it: with the key it was built with.
    dist\oxide-pack.exe check $Public $Package $Note
    if ($LASTEXITCODE -ne 0) {
        Remove-Item $Note
        throw "That isn't the key of $PublicFile. Nothing was signed."
    }
    Write-Output "Signed. Ready to publish: $Package and $Note, as v$Version of $(Get-Content dist\commit.txt)."
}
