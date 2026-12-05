[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$testId = [guid]::NewGuid().ToString('N')
$testRoot = Join-Path ([IO.Path]::GetTempPath()) "weftleaf-handoff-$testId"
$powershell = Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe'
New-Item -ItemType Directory -Path $testRoot | Out-Null

try {
    $source = Get-Content -LiteralPath (Join-Path $PSScriptRoot '../crates/weftleaf-desktop/src/updater.rs') -Raw
    $script = [regex]::Match($source, '(?s)fn build_windows_apply_script\(\).*?r#"(.*?)"#').Groups[1].Value
    if (-not $script) { throw 'Updater handoff script was not found' }
    $scriptPath = Join-Path $testRoot 'apply-update.ps1'
    Set-Content -LiteralPath $scriptPath -Value $script -Encoding utf8BOM

    # A real native argument recorder exercises Start-Process quoting without installing anything.
    $compileScript = @'
param([string]$OutputExe)
$ErrorActionPreference = 'Stop'
Add-Type -OutputAssembly $OutputExe -OutputType WindowsApplication -TypeDefinition @"
using System.IO;
using System.Reflection;
public static class Recorder {
    public static void Main(string[] args) {
        File.WriteAllLines(Assembly.GetEntryAssembly().Location + ".args", args);
    }
}
"@
'@
    $compilePath = Join-Path $testRoot 'compile.ps1'
    $fixtureExe = Join-Path $testRoot 'recorder.exe'
    Set-Content -LiteralPath $compilePath -Value $compileScript -Encoding utf8BOM
    & $powershell -NoProfile -NonInteractive -File $compilePath -OutputExe $fixtureExe
    if ($LASTEXITCODE -ne 0) { throw 'Argument recorder compilation failed' }

    $installDir = Join-Path $testRoot "install 空格 '& `$()"
    New-Item -ItemType Directory -Path $installDir | Out-Null
    $newExe = Join-Path $installDir 'weftleaf.exe'
    Copy-Item -LiteralPath $fixtureExe -Destination $newExe
    $installerPath = Join-Path $testRoot 'setup.exe'
    $metaPath = Join-Path $testRoot 'staged.json'
    $logPath = Join-Path $testRoot 'apply.log'
    $sha = (Get-FileHash -LiteralPath $fixtureExe -Algorithm SHA256).Hash
    $profilePaths = @((Join-Path $testRoot "profile 空格 '& `$()\"), [IO.Path]::GetPathRoot($testRoot))

    $cases = @(
        @{ Profile = $profilePaths[0]; Relaunch = '1' },
        @{ Profile = $profilePaths[1]; Relaunch = '1' },
        @{ Profile = $profilePaths[0]; Relaunch = '0' }
    )
    foreach ($case in $cases) {
        $profile = $case.Profile
        Copy-Item -LiteralPath $fixtureExe -Destination $installerPath
        Set-Content -LiteralPath $metaPath -Value '{}'
        & $powershell -NoProfile -NonInteractive -File $scriptPath -ParentPid 2147483647 -InstallDir $installDir -ProfileDir $profile -InstallerPath $installerPath -ExpectedSha256 $sha -StagedMetaPath $metaPath -LogPath $logPath -InnoLogPath (Join-Path $testRoot 'inno.log') -Relaunch $case.Relaunch -ForceAllUsers 0
        if ($LASTEXITCODE -ne 0) { throw (Get-Content -LiteralPath $logPath -Raw) }
        if ($case.Relaunch -eq '1') {
            $deadline = [datetime]::UtcNow.AddSeconds(5)
            while (-not (Test-Path -LiteralPath "$newExe.args") -and [datetime]::UtcNow -lt $deadline) {
                Start-Sleep -Milliseconds 50
            }
            $arguments = @(Get-Content -LiteralPath "$newExe.args")
            if ($arguments.Count -ne 2 -or $arguments[0] -cne '--profile-dir' -or $arguments[1] -cne $profile) {
                throw "Relaunch lost the profile argument [$profile]"
            }
            Remove-Item -LiteralPath "$newExe.args"
        } elseif (Test-Path -LiteralPath "$newExe.args") {
            throw 'Passive exit unexpectedly relaunched the desktop'
        }
        $installerArguments = @(Get-Content -LiteralPath "$installerPath.args")
        if ($installerArguments -cnotcontains "/DIR=$installDir") { throw 'Installer target directory changed' }
        if ((Test-Path -LiteralPath $installerPath) -or (Test-Path -LiteralPath $metaPath)) {
            throw 'Successful install left staged files behind'
        }
        Remove-Item -LiteralPath "$installerPath.args"
    }

    Copy-Item -LiteralPath $fixtureExe -Destination $installerPath
    Set-Content -LiteralPath $metaPath -Value '{}'
    $corrupt = [IO.File]::ReadAllBytes($installerPath)
    $corrupt[$corrupt.Length - 1] = $corrupt[$corrupt.Length - 1] -bxor 1
    [IO.File]::WriteAllBytes($installerPath, $corrupt)
    & $powershell -NoProfile -NonInteractive -File $scriptPath -ParentPid 2147483647 -InstallDir $installDir -ProfileDir $profilePaths[0] -InstallerPath $installerPath -ExpectedSha256 $sha -StagedMetaPath $metaPath -LogPath $logPath -InnoLogPath (Join-Path $testRoot 'inno.log') -Relaunch 1 -ForceAllUsers 0
    if ($LASTEXITCODE -ne 1) { throw 'Corrupt installer was accepted' }
    if ((Test-Path -LiteralPath "$installerPath.args") -or (Test-Path -LiteralPath "$newExe.args")) {
        throw 'Corrupt installer or desktop was launched'
    }
    if ((Test-Path -LiteralPath $installerPath) -or (Test-Path -LiteralPath $metaPath)) {
        throw 'Corrupt staged update was not invalidated'
    }

    Copy-Item -LiteralPath $fixtureExe -Destination $installerPath
    Set-Content -LiteralPath $metaPath -Value '{}'
    & $powershell -NoProfile -NonInteractive -File $scriptPath -ParentPid $PID -InstallDir $installDir -ProfileDir $profilePaths[0] -InstallerPath $installerPath -ExpectedSha256 $sha -StagedMetaPath $metaPath -LogPath $logPath -InnoLogPath (Join-Path $testRoot 'inno.log') -Relaunch 1 -ForceAllUsers 0
    if ($LASTEXITCODE -ne 1 -or (Test-Path -LiteralPath "$installerPath.args")) {
        throw 'Installer launched while the desktop parent was still running'
    }
    if (-not (Test-Path -LiteralPath $installerPath) -or -not (Test-Path -LiteralPath $metaPath)) {
        throw 'Exit timeout discarded the staged update'
    }
    Write-Host 'Updater handoff regression checks passed'
} finally {
    $resolvedRoot = [IO.Path]::GetFullPath($testRoot)
    if ($resolvedRoot -ne (Join-Path ([IO.Path]::GetTempPath()) "weftleaf-handoff-$testId")) {
        throw 'Unexpected test cleanup path'
    }
    Remove-Item -LiteralPath $resolvedRoot -Recurse -Force
}
