[CmdletBinding()]
param(
    [string]$Version = "",
    [string]$SourceDir = "",
    [string]$OutputDir = "",
    [string]$OutputBaseFilename = "Weftleaf-windows-x64-setup"
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$IssPath = Join-Path $RepoRoot "packaging\windows\weftleaf.iss"

if (-not (Test-Path -LiteralPath $IssPath)) {
    throw "Inno Setup script not found: $IssPath"
}

if ([string]::IsNullOrWhiteSpace($SourceDir)) {
    $SourceDir = Join-Path $RepoRoot "target\release"
}
if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = $SourceDir
}

$SourceDir = (Resolve-Path -LiteralPath $SourceDir).Path
if (-not (Test-Path -LiteralPath $OutputDir)) {
    New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
}
$OutputDir = (Resolve-Path -LiteralPath $OutputDir).Path

# Verify required binaries exist in SourceDir before invoking ISCC.
$RequiredBins = @("weftleaf.exe", "weftleafd.exe", "weftleaf-cli.exe")
foreach ($bin in $RequiredBins) {
    $binPath = Join-Path $SourceDir $bin
    if (-not (Test-Path -LiteralPath $binPath)) {
        throw "Required binary not found: $binPath. Build first with: cargo build --workspace --bins --release --locked"
    }
}

# Resolve application version from parameter or workspace Cargo.toml.
if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoToml = Get-Content -LiteralPath (Join-Path $RepoRoot "Cargo.toml") -Raw
    if ($cargoToml -match '(?ms)\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Failed to determine workspace version from Cargo.toml; pass -Version explicitly."
    }
}

$CleanVersion = $Version.Trim() -replace '^[vV]', ''
if ([string]::IsNullOrWhiteSpace($CleanVersion)) {
    throw "Resolved version is empty from input '$Version'."
}

if ($CleanVersion -match '^(\d+)\.(\d+)\.(\d+)') {
    $NumericVersion = "$($Matches[1]).$($Matches[2]).$($Matches[3]).0"
} elseif ($CleanVersion -match '^(\d+)\.(\d+)') {
    $NumericVersion = "$($Matches[1]).$($Matches[2]).0.0"
} else {
    $NumericVersion = "0.1.0.0"
}

# Locate Inno Setup 6 compiler (ISCC.exe).
$IsccPath = $null
$isccCmd = Get-Command iscc -ErrorAction SilentlyContinue
if ($isccCmd) {
    $IsccPath = $isccCmd.Source
} else {
    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
        (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe"),
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
    )
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate)) {
            $IsccPath = $candidate
            break
        }
    }
}

if (-not $IsccPath) {
    throw "Inno Setup 6 compiler (ISCC.exe) not found. Install Inno Setup 6 (e.g. 'winget install JRSoftware.InnoSetup') and retry."
}

Write-Host "Building Weftleaf Windows x64 installer..."
Write-Host "  ISCC      : $IsccPath"
Write-Host "  Version   : $CleanVersion (numeric $NumericVersion)"
Write-Host "  SourceDir : $SourceDir"
Write-Host "  OutputDir : $OutputDir"

$isccArgs = @(
    "/DAppVersion=$CleanVersion",
    "/DAppNumericVersion=$NumericVersion",
    "/DSourceDir=$SourceDir",
    "/DOutputDir=$OutputDir",
    "/DOutputBaseFilename=$OutputBaseFilename",
    $IssPath
)

& $IsccPath @isccArgs
if ($LASTEXITCODE -ne 0) {
    throw "ISCC.exe failed with exit code $LASTEXITCODE."
}

$InstallerPath = Join-Path $OutputDir "$OutputBaseFilename.exe"
if (-not (Test-Path -LiteralPath $InstallerPath)) {
    throw "Expected installer output not found: $InstallerPath"
}

$item = Get-Item -LiteralPath $InstallerPath
$hash = (Get-FileHash -LiteralPath $InstallerPath -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Host "Installer created:"
Write-Host "  Path   : $($item.FullName)"
Write-Host "  Size   : $([math]::Round($item.Length / 1MB, 2)) MiB ($($item.Length) bytes)"
Write-Host "  SHA256 : $hash"
