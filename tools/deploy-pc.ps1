<#
.SYNOPSIS
    Build, test, and deploy the autoortho app + X-Plane gate plugin on Windows.

.DESCRIPTION
    Encodes the ao-pc deploy contract (learned the hard way, 2026-12-24):

    1. Plugin MUST land in the container layout:
         <X-Plane>\Resources\plugins\ao_gate\win_x64\ao_gate.xpl
       X-Plane 12 does NOT load a flat copy at Resources\plugins\win_x64\
       (verified: zero Log.txt mentions, never attempted; all loaded plugins
       live in <name>\<arch>\ subfolders). See bead-alr.
    2. Legacy artifacts (ao_spike\ folder, flat win_x64\ao_gate.xpl) are
       MOVED to a backup dir, never deleted (reversible).
    3. X-Plane must be quit before plugin install: the file is locked while
       running, and plugins only load at sim startup.
    4. The GUI app must be closed before app install (exe lock).
    5. Verify installs by MD5. Do NOT string-scan the binary for the plugin
       name/signature: the compiler folds short string literals into immediate
       stores (mov [rcx], "AO G" + mov [rcx+3], "Gate"), so they never appear
       as contiguous literals in the file. Disassembly, not grep, is the proof.
    6. Do NOT pipe cargo output through 2>&1 in Windows PowerShell 5.1 —
       native stderr becomes NativeCommandError and aborts the script. Run
       cargo plainly and check $LASTEXITCODE.
    7. The plugin is a workspace member; its artifact is in the ROOT
       target\release\ (ao_gate.dll), not tools\xplane-plugin\target\.
       The build step uses `--workspace` — without it cargo builds only the
       root package and the plugin dll goes stale silently (found 2026-12-26).

.PARAMETER SourceDir  Repo checkout on this machine (synced from the dev Mac).
.PARAMETER DeployDir  Where the GUI app is run from.
.PARAMETER XPlaneDir  X-Plane 12 install root.
.PARAMETER SkipTests  Skip `cargo test --all-features` (fast redeploys).
.PARAMETER AppOnly    Deploy only the app; skip the plugin (X-Plane may stay
                      running). Use after GUI-only fixes.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\deploy-pc.ps1
    powershell -ExecutionPolicy Bypass -File tools\deploy-pc.ps1 -SkipTests
    powershell -ExecutionPolicy Bypass -File tools\deploy-pc.ps1 -AppOnly -SkipTests
#>
param(
    [string]$SourceDir = 'D:\src\autoortho-rs',
    [string]$DeployDir = 'D:\autoortho-rs',
    [string]$XPlaneDir = 'D:\Steam\steamapps\common\X-Plane 12',
    [switch]$SkipTests,
    [switch]$AppOnly
)

$ErrorActionPreference = 'Stop'

function Fail([string]$msg) {
    Write-Host "ERROR: $msg" -ForegroundColor Red
    exit 1
}

# --- prerequisites -------------------------------------------------------
if (-not (Test-Path (Join-Path $SourceDir 'Cargo.toml'))) {
    Fail "no Cargo.toml in $SourceDir - sync the repo first"
}
if (-not $AppOnly -and -not (Test-Path $XPlaneDir)) {
    Fail "X-Plane install not found at $XPlaneDir"
}
Set-Location $SourceDir

if (-not $AppOnly) {
    $xpRunning = Get-Process 'X-Plane' -ErrorAction SilentlyContinue
    if ($xpRunning) {
        Fail 'X-Plane is running - quit it first (plugin file is locked; plugins only load at sim startup), or use -AppOnly to deploy just the app'
    }
}
$appRunning = Get-Process 'autoortho' -ErrorAction SilentlyContinue
if ($appRunning) {
    Fail 'autoortho GUI is running - close it first (the exe is locked)'
}

# --- build ---------------------------------------------------------------
Write-Host '== build =='
# PS 5.1 turns cargo's stderr (compile progress) into terminating
# NativeCommandErrors when the script's output is redirected. Merge stderr into
# stdout as plain text and check $LASTEXITCODE instead of relying on the error
# preference.
$ErrorActionPreference = 'Continue'
# --workspace: plain `cargo build --release` builds ONLY the root package;
# the plugin member's artifact (ao_gate.dll) would stay stale silently.
cargo build --release --workspace 2>&1 | ForEach-Object { $_.ToString() }
$code = $LASTEXITCODE
$ErrorActionPreference = 'Stop'
if ($code -ne 0) { Fail 'cargo build failed' }

# --- test ----------------------------------------------------------------
if (-not $SkipTests) {
    Write-Host '== test =='
    $ErrorActionPreference = 'Continue'
    cargo test --all-features 2>&1 | ForEach-Object { $_.ToString() }
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -ne 0) { Fail 'cargo test failed' }
}

# --- artifacts -----------------------------------------------------------
$appExe  = Join-Path $SourceDir 'target\release\autoortho.exe'
$plugDll = Join-Path $SourceDir 'target\release\ao_gate.dll'
if (-not (Test-Path $appExe))  { Fail "missing $appExe" }
if (-not (Test-Path $plugDll)) { Fail "missing $plugDll (workspace build - see header note 7)" }

# --- install app ---------------------------------------------------------
Write-Host '== install app =='
if (-not (Test-Path $DeployDir)) { New-Item -ItemType Directory -Path $DeployDir | Out-Null }
$appDst = Join-Path $DeployDir 'autoortho.exe'
Copy-Item $appExe $appDst -Force

# --- verify helper (MD5; never string-scan - see header note 5) -----------
function Check([string]$src, [string]$dst, [string]$label) {
    $h1 = (Get-FileHash $src -Algorithm MD5).Hash
    $h2 = (Get-FileHash $dst -Algorithm MD5).Hash
    if ($h1 -ne $h2) { Fail "$label MD5 mismatch: $h1 vs $h2" }
    $it = Get-Item $dst
    Write-Host ("{0}: {1} bytes  {2}  md5 {3}" -f $label, $it.Length, $it.LastWriteTime, $h2)
}

if ($AppOnly) {
    Write-Host '== verify =='
    Check $appExe $appDst 'app'
    Write-Host ''
    Write-Host 'DONE (-AppOnly). App deployed; plugin untouched. Restart the GUI.'
    exit 0
}

# --- install plugin (container layout) + legacy cleanup ------------------
Write-Host '== install plugin =='
$plugDstDir = Join-Path $XPlaneDir 'Resources\plugins\ao_gate\win_x64'
if (-not (Test-Path $plugDstDir)) {
    New-Item -ItemType Directory -Path $plugDstDir -Force | Out-Null
}
$plugDst = Join-Path $plugDstDir 'ao_gate.xpl'
Copy-Item $plugDll $plugDst -Force

$backup = Join-Path $DeployDir 'plugin_backup'
$legacyFlat  = Join-Path $XPlaneDir 'Resources\plugins\win_x64\ao_gate.xpl'
$legacySpike = Join-Path $XPlaneDir 'Resources\plugins\ao_spike'
foreach ($legacy in @($legacyFlat, $legacySpike)) {
    if (Test-Path $legacy) {
        if (-not (Test-Path $backup)) { New-Item -ItemType Directory -Path $backup | Out-Null }
        $name = Split-Path $legacy -Leaf
        Move-Item $legacy (Join-Path $backup $name) -Force
        Write-Host "moved legacy artifact to backup: $legacy"
    }
}

Write-Host '== verify =='
Check $appExe  $appDst 'app   '
Check $plugDll $plugDst 'plugin'

Write-Host ''
Write-Host 'DONE. Restart X-Plane to load the plugin; plugin admin should show "AO Gate".'
Write-Host 'If imagery still does not fill, check Log.txt for a "Loaded: ...ao_gate.xpl" line.'