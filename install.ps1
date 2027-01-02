#Requires -Version 5.1
<#
.SYNOPSIS
WADlock installer / uninstaller for Windows.

.DESCRIPTION
Builds WADlock from a local source checkout with Cargo (or reuses a local
release build with -NoBuild), or installs the bundled prebuilt wadlock.exe from
a release zip. Installs per-user by default:
  - wadlock.exe and its icons / branding notice
  - a Start Menu shortcut under Programs\WADlock

Your WADlock library, profiles, saves, artwork and settings are never touched
by this script unless you uninstall with -DeleteData.
#>
[CmdletBinding()]
param(
    [switch]$NoBuild,
    [switch]$NoShortcut,
    [switch]$Uninstall,
    [switch]$DeleteData,
    [string]$Prefix = "",
    [Alias("h")]
    [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$BinName = "wadlock.exe"
$ManifestName = "wadlock-install.json"
$SourceUrl = "https://github.com/joschariedl/wadlock"

function Write-Info([string]$Message) {
    Write-Host "==> $Message"
}

function Fail([string]$Message) {
    [Console]::Error.WriteLine("error: $Message")
    exit 1
}

function Show-Usage {
@'
WADlock installer for Windows

Installs WADlock from a source checkout (built with Cargo) or from a release
folder that contains a prebuilt wadlock.exe next to install.ps1 and assets\.

Usage:
  .\install.ps1 [OPTIONS]
  .\install.ps1 -Uninstall [OPTIONS]

Build:
  -NoBuild              In a source checkout, reuse target\release\wadlock.exe
                        already built there (skips cargo build --release --locked).
                        Release folders with a bundled wadlock.exe always use it.

Where to install:
  -Prefix DIR           Install into DIR (contains wadlock.exe and assets\).
                        Default (per-user): %LOCALAPPDATA%\Programs\WADlock

Other:
  -NoShortcut           Skip the Start Menu shortcut
  -Uninstall            Remove the installed files and Start Menu shortcut
                        (your library, profiles, saves, artwork and the
                        %LOCALAPPDATA%\wadlock data folder are left untouched)
  -DeleteData           With -Uninstall, also permanently delete all WADlock
                        data on this PC: profiles, saves, settings, artwork,
                        downloads, caches and profile shortcuts. Mod, map and
                        game files you added from elsewhere are not deleted.
                        This cannot be undone.
  -Help                 Show this help

Requirements:
  Source checkout: Rust 1.95 or newer with the MSVC toolchain and Cargo.
  Release folder: no Rust toolchain is needed.

Examples:
  .\install.ps1
  .\install.ps1 -NoBuild
  .\install.ps1 -Prefix C:\Tools\WADlock
  .\install.ps1 -Uninstall
  .\install.ps1 -Uninstall -DeleteData
'@ | Write-Host
}

if ($Help) {
    Show-Usage
    exit 0
}

$ScriptDir = if ($PSScriptRoot) {
    (Resolve-Path -LiteralPath $PSScriptRoot).Path
} else {
    Split-Path -Parent $MyInvocation.MyCommand.Path
}

$UserHome = if ($env:USERPROFILE) {
    $env:USERPROFILE
} elseif ($env:HOME) {
    $env:HOME
} else {
    Fail "Couldn't determine the user profile folder."
}

$LocalAppData = if ($env:LOCALAPPDATA) {
    $env:LOCALAPPDATA
} else {
    Join-Path (Join-Path $UserHome "AppData") "Local"
}

$AppData = if ($env:APPDATA) {
    $env:APPDATA
} else {
    Join-Path (Join-Path $UserHome "AppData") "Roaming"
}

function Resolve-InstallDir {
    if ([string]::IsNullOrWhiteSpace($Prefix)) {
        return (Join-Path (Join-Path $LocalAppData "Programs") "WADlock")
    }
    if (-not [System.IO.Path]::IsPathRooted($Prefix)) {
        Fail "-Prefix must be an absolute directory path."
    }
    $full = [System.IO.Path]::GetFullPath($Prefix)
    if ($full -eq [System.IO.Path]::GetPathRoot($full)) {
        Fail "-Prefix can't be a drive or filesystem root."
    }
    return $full.TrimEnd([char[]]@('\', '/'))
}

$InstallDir = Resolve-InstallDir
$StartMenuDir = Join-Path (Join-Path (Join-Path $AppData "Microsoft") "Windows") (Join-Path (Join-Path "Start Menu" "Programs") "WADlock")
$ShortcutPath = Join-Path $StartMenuDir "WADlock.lnk"

# ── Uninstall ───────────────────────────────────────────────────────────────

if ($DeleteData -and -not $Uninstall) {
    Fail "-DeleteData can only be used together with -Uninstall."
}

if ($Uninstall) {
    if ($DeleteData) {
        $DeletedWithCli = $false
        $InstalledExe = Join-Path $InstallDir $BinName
        if (Test-Path -LiteralPath $InstalledExe -PathType Leaf) {
            try {
                $DeleteProcess = Start-Process -FilePath $InstalledExe -ArgumentList "--delete-all-data" -Wait -PassThru
                if ($DeleteProcess.ExitCode -eq 0) {
                    $DeletedWithCli = $true
                }
            } catch {
                $DeletedWithCli = $false
            }
        }
        if (-not $DeletedWithCli) {
            $DataRoots = @()
            if ($env:WADLOCK_HOME) {
                $DataRoots = @(
                    (Join-Path $env:WADLOCK_HOME "config"),
                    (Join-Path $env:WADLOCK_HOME "data"),
                    (Join-Path $env:WADLOCK_HOME "cache")
                )
            } else {
                $DataRoots = @(
                    (Join-Path $AppData "wadlock"),
                    (Join-Path $LocalAppData "wadlock")
                )
            }
            foreach ($root in $DataRoots) {
                if (Test-Path -LiteralPath $root) {
                    Remove-Item -LiteralPath $root -Recurse -Force
                    Write-Info "Deleted WADlock data $root"
                }
            }
            if (Test-Path -LiteralPath $StartMenuDir -PathType Container) {
                Get-ChildItem -LiteralPath $StartMenuDir -Filter *.lnk -File -ErrorAction SilentlyContinue |
                    ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }
            }
        }
        Write-Info "Deleted all WADlock data. Mod, map and game files you added from elsewhere were left untouched."
    }

    $targets = @(
        (Join-Path $InstallDir $BinName),
        (Join-Path $InstallDir $ManifestName),
        (Join-Path (Join-Path $InstallDir "assets") "wadlock.svg"),
        (Join-Path (Join-Path $InstallDir "assets") "wadlock.png"),
        (Join-Path (Join-Path $InstallDir "assets") "wadlock.ico"),
        (Join-Path (Join-Path $InstallDir "assets") "BRANDING-NOTICE.md"),
        (Join-Path $InstallDir "README.md"),
        (Join-Path $InstallDir "LICENSE"),
        $ShortcutPath
    )
    $removed = 0
    foreach ($target in $targets) {
        if (Test-Path -LiteralPath $target) {
            Remove-Item -LiteralPath $target -Force
            Write-Info "Removed $target"
            $removed++
        }
    }
    foreach ($dir in @((Join-Path $InstallDir "assets"), $InstallDir)) {
        if (Test-Path -LiteralPath $dir -PathType Container) {
            $remaining = @(Get-ChildItem -LiteralPath $dir -Force -ErrorAction SilentlyContinue)
            if ($remaining.Count -eq 0) {
                Remove-Item -LiteralPath $dir -Force -ErrorAction SilentlyContinue
            }
        }
    }
    if ($removed -eq 0) {
        Write-Info "No WADlock installation was found in $InstallDir or the Start Menu folder."
    } else {
        Write-Info "Uninstalled WADlock."
    }
    if (-not $DeleteData) {
        Write-Info "Your library and game data were left untouched."
        Write-Info "To also delete all WADlock data on this PC, run: .\install.ps1 -Uninstall -DeleteData"
    }
    exit 0
}

# ── Source checkout or prebuilt release folder ──────────────────────────────

function Test-SourceCheckout {
    return (Test-Path -LiteralPath (Join-Path $ScriptDir "Cargo.toml") -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $ScriptDir "crates\wadlock-app\Cargo.toml") -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $ScriptDir "assets\wadlock.svg") -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $ScriptDir "assets\wadlock.png") -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $ScriptDir "assets\BRANDING-NOTICE.md") -PathType Leaf)
}

function Test-ReleaseFolder {
    return (Test-Path -LiteralPath (Join-Path $ScriptDir $BinName) -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $ScriptDir "assets\wadlock.svg") -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $ScriptDir "assets\wadlock.png") -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $ScriptDir "assets\wadlock.ico") -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $ScriptDir "assets\BRANDING-NOTICE.md") -PathType Leaf)
}

$AssetsSrc = Join-Path $ScriptDir "assets"
$BinarySrc = ""
$InstallKind = ""

if (Test-SourceCheckout) {
    $InstallKind = "windows_source"
    $BinarySrc = Join-Path (Join-Path $ScriptDir "target\release") $BinName
    if ($NoBuild) {
        if (-not (Test-Path -LiteralPath $BinarySrc -PathType Leaf)) {
            Fail "-NoBuild was given but $BinarySrc doesn't exist. Run .\install.ps1 without -NoBuild first."
        }
    } else {
        if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
            Fail "cargo wasn't found. Install Rust 1.95 or newer from https://rustup.rs, then run .\install.ps1 again."
        }
        Write-Info "Building WADlock in release mode from $ScriptDir ..."
        Push-Location -LiteralPath $ScriptDir
        try {
            & cargo build --release --locked
            if ($LASTEXITCODE -ne 0) {
                Fail "cargo build --release --locked failed (exit code $LASTEXITCODE)."
            }
        } finally {
            Pop-Location
        }
        if (-not (Test-Path -LiteralPath $BinarySrc -PathType Leaf)) {
            Fail "The build finished but $BinarySrc wasn't produced."
        }
    }
} elseif (Test-ReleaseFolder) {
    $InstallKind = "windows_zip"
    $BinarySrc = Join-Path $ScriptDir $BinName
} else {
    Fail "Run this script from a WADlock source checkout or an extracted WADlock release folder. Clone or download it from:
    ${SourceUrl}"
}

if (-not (Test-Path -LiteralPath (Join-Path $AssetsSrc "wadlock.ico") -PathType Leaf)) {
    Fail "The WADlock icon set is incomplete: missing assets\wadlock.ico."
}

$VersionOutput = ""
$VersionError = ""
$VersionBase = Join-Path ([System.IO.Path]::GetTempPath()) ("wadlock-version-" + [guid]::NewGuid().ToString("N"))
$VersionOutFile = "$VersionBase.out"
$VersionErrFile = "$VersionBase.err"
$VersionExitCode = 1
try {
    # Release binaries use the Windows GUI subsystem (no console window), so
    # run --version with redirected pipes and wait explicitly instead of
    # relying on the shell's console handling.
    $VersionProcess = Start-Process -FilePath $BinarySrc -ArgumentList "--version" -Wait -PassThru -RedirectStandardOutput $VersionOutFile -RedirectStandardError $VersionErrFile
    $VersionExitCode = $VersionProcess.ExitCode
    $VersionOutput = Get-Content -LiteralPath $VersionOutFile -Raw -ErrorAction SilentlyContinue
    if ($null -eq $VersionOutput) { $VersionOutput = "" } else { $VersionOutput = $VersionOutput.Trim() }
    $VersionError = Get-Content -LiteralPath $VersionErrFile -Raw -ErrorAction SilentlyContinue
    if ($null -eq $VersionError) { $VersionError = "" } else { $VersionError = $VersionError.Trim() }
} catch {
    Fail "Couldn't run $BinarySrc --version: $($_.Exception.Message)"
} finally {
    Remove-Item -LiteralPath $VersionOutFile, $VersionErrFile -Force -ErrorAction SilentlyContinue
}
if ($VersionExitCode -ne 0 -or $VersionOutput -notmatch '^wadlock .+') {
    $Detail = if ($VersionError) { " ($VersionError)" } else { "" }
    Fail "The selected file doesn't look like a WADlock binary (--version returned: $VersionOutput$Detail)."
}
$DetectedVersion = $VersionOutput -replace '^wadlock\s+', ''

# ── Install ─────────────────────────────────────────────────────────────────

function Copy-FileAtomic {
    param(
        [Parameter(Mandatory = $true)][string]$Source,
        [Parameter(Mandatory = $true)][string]$Destination
    )
    $parent = Split-Path -Parent $Destination
    if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
    }
    $leaf = Split-Path -Leaf $Destination
    $tmp = Join-Path $parent (".{0}.tmp.{1}" -f $leaf, $PID)
    try {
        Copy-Item -LiteralPath $Source -Destination $tmp -Force
        if (Test-Path -LiteralPath $Destination) {
            Remove-Item -LiteralPath $Destination -Force
        }
        Move-Item -LiteralPath $tmp -Destination $Destination -Force
    } finally {
        if (Test-Path -LiteralPath $tmp) {
            Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
        }
    }
}

$TargetBin = Join-Path $InstallDir $BinName
$TargetAssets = Join-Path $InstallDir "assets"
$TargetIco = Join-Path $TargetAssets "wadlock.ico"

New-Item -ItemType Directory -Force -Path $TargetAssets | Out-Null

$sourceFull = [System.IO.Path]::GetFullPath($BinarySrc)
$targetFull = [System.IO.Path]::GetFullPath($TargetBin)
if ($sourceFull -ne $targetFull) {
    Copy-FileAtomic -Source $BinarySrc -Destination $TargetBin
} else {
    Write-Info "Binary is already in place at $TargetBin"
}

foreach ($asset in @("wadlock.svg", "wadlock.png", "wadlock.ico", "BRANDING-NOTICE.md")) {
    Copy-FileAtomic -Source (Join-Path $AssetsSrc $asset) -Destination (Join-Path $TargetAssets $asset)
}
foreach ($doc in @("README.md", "LICENSE")) {
    $docSource = Join-Path $ScriptDir $doc
    if (Test-Path -LiteralPath $docSource -PathType Leaf) {
        Copy-FileAtomic -Source $docSource -Destination (Join-Path $InstallDir $doc)
    }
}

if (-not $NoShortcut) {
    try {
        if (-not (Test-Path -LiteralPath $StartMenuDir -PathType Container)) {
            New-Item -ItemType Directory -Force -Path $StartMenuDir | Out-Null
        }
        $shell = $null
        $shortcut = $null
        try {
            $shell = New-Object -ComObject WScript.Shell
            $shortcut = $shell.CreateShortcut($ShortcutPath)
            $shortcut.TargetPath = $TargetBin
            $shortcut.WorkingDirectory = $InstallDir
            $shortcut.IconLocation = "$TargetIco,0"
            $shortcut.Description = "WADlock - a native game library and launcher for UZDoom"
            $shortcut.Save()
        } finally {
            if ($null -ne $shortcut) {
                [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shortcut)
            }
            if ($null -ne $shell) {
                [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shell)
            }
        }
    } catch {
        Fail "Couldn't create the Start Menu shortcut ${ShortcutPath}: $($_.Exception.Message)"
    }
}

$ManifestPath = Join-Path $InstallDir $ManifestName
$ManifestTmp = Join-Path $InstallDir (".{0}.tmp.{1}" -f $ManifestName, $PID)
$ManifestVersion = $DetectedVersion.Replace("\", "\\").Replace('"', '\"')
$ManifestJson = "{`n  `"schema`": 1,`n  `"kind`": `"$InstallKind`",`n  `"version`": `"$ManifestVersion`"`n}`n"
try {
    [System.IO.File]::WriteAllText($ManifestTmp, $ManifestJson, (New-Object System.Text.UTF8Encoding($false)))
    Move-Item -LiteralPath $ManifestTmp -Destination $ManifestPath -Force
} catch {
    if (Test-Path -LiteralPath $ManifestTmp) {
        Remove-Item -LiteralPath $ManifestTmp -Force -ErrorAction SilentlyContinue
    }
    Fail "Couldn't write the install manifest $ManifestPath`: $($_.Exception.Message)"
}

Write-Info "Installed WADlock $DetectedVersion to $InstallDir"
Write-Info "Binary: $TargetBin"
if (-not $NoShortcut) {
    Write-Info "Shortcut: $ShortcutPath"
}
Write-Info "Launch WADlock from your Start Menu, or run: $TargetBin"
Write-Info "WADlock library data lives in %LOCALAPPDATA%\wadlock and is never touched by this installer."
if ($Prefix) {
    Write-Info "Uninstall later with: .\install.ps1 -Uninstall -Prefix `"$Prefix`""
} else {
    Write-Info "Uninstall later with: .\install.ps1 -Uninstall"
}
