# Tries the whole way of a release before anybody gets it: install, update by itself, go back,
# remove. With two builds that differ in their number only, a key made for this, and a server
# on this computer. See README.md in this folder.
#
#   try.ps1 build                 the two versions, in target\try
#   try.ps1 run -Root <folder>    tries them in a folder of its own, under other names in the
#                                 registry: an Oxide that is installed isn't touched
#   try.ps1 sandbox               writes target\try\Oxide.wsb, which does it in Windows Sandbox,
#                                 installed as for a user. It doesn't open it.
#
# -Before <OxideSetup.exe>        begins with that package, one that was published before
param(
    [Parameter(Mandatory, Position = 0)][ValidateSet('build', 'run', 'sandbox', 'serve')][string]$Step,
    [string]$Root,
    [string]$Before,
    [string]$Files
)
$ErrorActionPreference = 'Stop'
$Port = 47630
$At = "http://127.0.0.1:$Port"
$Old, $New = '0.2.90', '0.2.91'
if (-not $Files) { $Files = if ($Step -eq 'run') { $PSScriptRoot } else { Join-Path (Split-Path $PSScriptRoot) 'target\try' } }
if (-not (Test-Path "$Files\$Old.exe") -and $Step -eq 'run') { $Files = Join-Path (Split-Path $PSScriptRoot) 'target\try' }

function Invoke-Checked([string]$What, [scriptblock]$Do) {
    & $Do
    if ($LASTEXITCODE -ne 0) { throw "$What failed" }
}

if ($Step -eq 'build') {
    Set-Location (Split-Path $PSScriptRoot)
    New-Item -ItemType Directory -Force $Files | Out-Null
    Remove-Item "$Files\*" -Recurse -Force
    Invoke-Checked 'Building the tool' { cargo build --release --locked -p oxide-setup --bin oxide-pack }
    $pack = "$Files\oxide-pack.exe"
    Copy-Item target\release\oxide-pack.exe $pack
    Invoke-Checked 'The key' { & $pack keygen "$Files\only-for-trying.key" "$Files\key.txt" }
    try {
        $env:OXIDE_UPDATE_KEY = (Get-Content "$Files\key.txt" -Raw).Trim()
        $env:OXIDE_UPDATE_URL = "$At/OxideRelease.txt"
        foreach ($v in $Old, $New) {
            $env:OXIDE_TRY_VERSION = $v
            Invoke-Checked "The build of $v" { cargo build --release --locked -p oxide -p oxide-setup }
            Copy-Item target\release\oxide-pack.exe $pack -Force
            Invoke-Checked 'Packing' { & $pack build target\release\oxide.exe target\release\oxide-setup.exe "$Files\$v.exe" }
        }
    } finally {
        Remove-Item Env:OXIDE_UPDATE_KEY, Env:OXIDE_UPDATE_URL, Env:OXIDE_TRY_VERSION -ErrorAction SilentlyContinue
    }
    Invoke-Checked 'The patch' { & $pack patch "$Files\$Old.exe" "$Files\$New.exe" "$Files\$New.patch" }
    Invoke-Checked 'Signing' {
        & $pack edition "$Files\only-for-trying.key" stable "$Files\$New.exe" "$At/$New.exe" "$Files\OxideRelease.txt" "$Files\$Old.exe" "$Files\$New.patch" "$At/$New.patch"
    }
    Copy-Item $PSCommandPath "$Files\try.ps1"
    Write-Output "Built in $Files."
    exit
}

if ($Step -eq 'sandbox') {
    $out = "$Files\out"
    New-Item -ItemType Directory -Force $out | Out-Null
    $more = ''
    if ($Before) { Copy-Item $Before "$Files\before.exe"; $more = ' -Before C:\Try\before.exe' }
    @"
<Configuration>
  <Networking>Disable</Networking>
  <MappedFolders>
    <MappedFolder><HostFolder>$Files</HostFolder><SandboxFolder>C:\Try</SandboxFolder><ReadOnly>true</ReadOnly></MappedFolder>
    <MappedFolder><HostFolder>$out</HostFolder><SandboxFolder>C:\Out</SandboxFolder><ReadOnly>false</ReadOnly></MappedFolder>
  </MappedFolders>
  <LogonCommand>
    <Command>cmd /c start powershell -NoExit -ExecutionPolicy Bypass -Command "C:\Try\try.ps1 run$more *&gt;&amp;1 | Tee-Object C:\Out\log.txt"</Command>
  </LogonCommand>
</Configuration>
"@ | Set-Content "$Files\Oxide.wsb" -Encoding utf8
    Write-Output "Open $Files\Oxide.wsb. What came of it is in $out\log.txt."
    exit
}

if ($Step -eq 'serve') {
    # One answer after another, with ranges, for as long as whoever started it is there.
    $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $Port)
    $l.Start()
    while ($true) {
        $c = $l.AcceptTcpClient()
        try {
            $s = $c.GetStream()
            $s.ReadTimeout = 5000
            $r = [IO.StreamReader]::new($s)
            $path = ($r.ReadLine() -split ' ')[1]
            $from = 0
            while ($h = $r.ReadLine()) { if ($h -match '^range: *bytes=(\d+)-') { $from = [long]$Matches[1] } }
            $f = Join-Path $Files (Split-Path $path -Leaf)
            if ($path -match '^/(OxideRelease\.txt|[\d.]+\.(exe|patch))$' -and (Test-Path $f)) {
                $b = [IO.File]::ReadAllBytes($f)
                $head = "HTTP/1.1 200 OK"
                if ($from) { $head = "HTTP/1.1 206 Partial Content`r`nContent-Range: bytes $from-$($b.Length - 1)/$($b.Length)" }
                $head = [Text.Encoding]::ASCII.GetBytes("$head`r`nContent-Length: $($b.Length - $from)`r`nConnection: close`r`n`r`n")
                $s.Write($head, 0, $head.Length)
                $s.Write($b, $from, $b.Length - $from)
                Write-Output "$path from $from"
            } else {
                $head = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 404 Not Found`r`nContent-Length: 0`r`nConnection: close`r`n`r`n")
                $s.Write($head, 0, $head.Length)
                Write-Output "$path isn't there"
            }
        } catch { Write-Output "$_" } finally { $c.Close() }
    }
}

# --- run ---
$sandbox = $env:USERNAME -eq 'WDAGUtilityAccount'
if (-not $Root -and -not $sandbox) { throw 'Outside Windows Sandbox it needs -Root <folder>, so that your own Oxide is left alone.' }
if ($Root) {
    if (Test-Path $Root) { throw "$Root is there already: name a folder that isn't." }
    $Root = (New-Item -ItemType Directory $Root).FullName
    $rootArgs = @('--root', $Root)
    $dir = "$Root\Oxide"
    $work = $Root
} else {
    $rootArgs = @()
    $dir = "$env:LOCALAPPDATA\Programs\Oxide"
    $work = 'C:\Out'
}
if ($Root) {
    $prof = "$work\Tried profile"
    $env:OXIDE_PROFILE = $prof
    $env:OXIDE_CAPTURE = "$work\window.png"
} else {
    $prof = "$env:LOCALAPPDATA\Oxide\Profile"
}
$exe, $setup = "$dir\oxide.exe", "$dir\setup.exe"
$started = Get-Date

function Say([string]$What) { Write-Output ('{0,5:n0} s  {1}' -f ((Get-Date) - $started).TotalSeconds, $What) }

function Wait-Until([string]$What, [int]$Most, [scriptblock]$Is) {
    $until = (Get-Date).AddSeconds($Most)
    while (-not (& $Is)) {
        if ((Get-Date) -gt $until) { throw "It didn't come in $Most seconds: $What" }
        Start-Sleep -Milliseconds 200
    }
    Say $What
}

function Start-Setup([string]$Program, [string[]]$With, [int]$Code = 0) {
    $quoted = ($With + $rootArgs) | ForEach-Object { if ($_ -match ' ') { "`"$_`"" } else { $_ } }
    $p = Start-Process $Program $quoted -PassThru -Wait
    if ($p.ExitCode -ne $Code) { throw "$Program $With ended with $($p.ExitCode), not $Code" }
}

function Get-Installed {
    $key = if ($Root) { 'Oxide (trial)' } else { 'Oxide' }
    (Get-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$key" -ErrorAction SilentlyContinue).DisplayVersion
}

# (The windows of this Oxide, and of no other.)
function Get-Window {
    Get-CimInstance Win32_Process -Filter "Name='oxide.exe'" | Where-Object { $_.ExecutablePath -eq $exe -and $_.CommandLine -notmatch '--(renderer|self-test)' }
}

function Open-Browser([string]$Page) {
    # (Without one it opens the tabs there were.)
    $script:window = if ($Page) { Start-Process $exe $Page -PassThru } else { Start-Process $exe -PassThru }
    $null = $script:window.Handle
}

function Close-Browser {
    # (Asked again: one that has just started may not have its window yet.)
    Wait-Until 'its windows are closed' 60 {
        $there = @(Get-Window)
        foreach ($w in $there) { cmd /c "taskkill /PID $($w.ProcessId) >nul 2>&1"; Start-Sleep 2 }
        -not $there
    }
}

function Save-Picture([string]$Name) {
    if (-not $env:OXIDE_CAPTURE) { return }
    Remove-Item $env:OXIDE_CAPTURE -ErrorAction SilentlyContinue
    Set-Content "$env:OXIDE_CAPTURE.want" ''
    Wait-Until "a picture of it, $Name.png" 30 { (Test-Path $env:OXIDE_CAPTURE) -and -not (Test-Path "$env:OXIDE_CAPTURE.want") }
    Copy-Item $env:OXIDE_CAPTURE "$work\$Name.png"
}

function Install-Old {
    if ($Before) {
        Start-Setup $Before @('--quiet')
        Say "installed $(Get-Installed), published before"
    }
    Start-Setup "$Files\$Old.exe" @('--quiet')
    if ((Get-Installed) -ne $Old) { throw "$Old isn't installed" }
    Say "installed $Old"
}

function Update-Browser {
    Open-Browser 'data:text/html,<title>Tried</title><h1>Tried</h1>'
    Wait-Until "$New was got in the background and is ready" 180 { Test-Path "$dir\Next\OxideRelease.txt" }
    if (-not (Get-Window)) { throw 'The window has closed.' }
    if ((Get-Installed) -ne $Old) { throw 'It was changed while in use.' }
    Close-Browser
    Wait-Until "$New is in place, on trial" 60 { (Get-Installed) -eq $New -and (Test-Path "$dir\trial.txt") -and -not (Test-Path "$dir\Next\OxideRelease.txt") }
}

$server = Start-Process powershell @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"", 'serve', '-Files', "`"$Files`"") -PassThru -WindowStyle Hidden -RedirectStandardOutput "$work\server.txt"
$good = $false
try {
    Install-Old
    Update-Browser
    if ((Get-Content "$work\server.txt") -notcontains "/$New.patch from 0") { throw 'It got more than what had changed.' }
    Say 'only what had changed was downloaded'
    Open-Browser
    Wait-Until "$New proved itself, and the version before is gone" 90 { -not (Test-Path "$dir\trial.txt") -and -not (Test-Path "$dir\Previous") }
    if (Get-ChildItem $prof -Recurse -Filter '*.before*') { throw 'Copies of the profile are left.' }
    Save-Picture 'updated'
    Close-Browser
    Start-Setup $setup @('--remove', '--quiet')
    Wait-Until 'removed' 30 { -not (Test-Path $dir) }

    Install-Old
    Update-Browser
    Open-Browser
    Wait-Until 'it is watched' 30 { (Get-Content "$dir\trial.txt" -Raw -ErrorAction SilentlyContinue) -match 'starts 1' }
    Start-Sleep 5
    $window.Kill()
    Wait-Until "$New ended badly: $Old is back" 60 { (Get-Installed) -eq $Old -and -not (Test-Path "$dir\trial.txt") }
    Wait-Until 'and has opened' 30 { Get-Window }
    Start-Sleep 5
    Save-Picture 'back'
    Close-Browser
    if (Test-Path "$dir\Next\OxideRelease.txt") { throw "$New was taken again." }
    Start-Setup $setup @('--remove', '--quiet')
    Wait-Until 'removed' 30 { -not (Test-Path $dir) }
    if (Get-Installed) { throw 'It is still in the list of installed programs.' }
    $good = $true
    Say 'All of it works.'
} finally {
    if (-not $good) { Say 'IT FAILED. What there is, is left as it is.'; Get-Content "$dir\trial.txt" -ErrorAction SilentlyContinue }
    if (-not $server.HasExited) { $server.Kill() }
    if (-not $good -and (Test-Path $exe)) { foreach ($w in Get-Window) { Stop-Process -Id $w.ProcessId -Force } }
    Remove-Item Env:OXIDE_PROFILE, Env:OXIDE_CAPTURE -ErrorAction SilentlyContinue
}
