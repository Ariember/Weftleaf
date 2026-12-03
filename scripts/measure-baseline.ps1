<#
.SYNOPSIS
    Measures real S0+S1 Release startup time, process Private Bytes / Working Set, and GPU memory
    for Weftleaf (weftleaf.exe + weftleafd.exe) on Windows against fixtures/demo-vault.
#>
[CmdletBinding()]
param(
    [string]$BinDir = (Join-Path (Get-Location) "target\release"),
    [string]$VaultDir = (Join-Path (Get-Location) "fixtures\demo-vault"),
    [int]$SteadyWaitSeconds = 4,
    [string]$OutJson = ""
)

$ErrorActionPreference = "Stop"

Add-Type @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public class WeftleafWinMeasure {
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
    [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);
}
"@

$desktopExe = Join-Path $BinDir "weftleaf.exe"
$daemonExe  = Join-Path $BinDir "weftleafd.exe"
$cliExe     = Join-Path $BinDir "weftleaf-cli.exe"
foreach ($f in @($desktopExe, $daemonExe, $cliExe)) {
    if (-not (Test-Path $f)) {
        throw "Required binary missing: $f (run `cargo build --workspace --release --locked` first)"
    }
}

$profileDir = Join-Path $env:TEMP ("weftleaf-bench-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$gui = Start-Process -FilePath $desktopExe -ArgumentList @("--profile-dir", $profileDir, "--vault", $VaultDir) -PassThru

$mainHwnd = [IntPtr]::Zero
$firstWindowMs = $null
$deadline = [DateTime]::UtcNow.AddSeconds(15)

while ([DateTime]::UtcNow -lt $deadline) {
    if ($gui.HasExited) {
        throw "weftleaf.exe exited early with code $($gui.ExitCode)"
    }
    $targetPid = [uint32]$gui.Id
    [WeftleafWinMeasure]::EnumWindows({
        param($hWnd, $lParam)
        $wpid = [uint32]0
        [WeftleafWinMeasure]::GetWindowThreadProcessId($hWnd, [ref]$wpid) | Out-Null
        if ($wpid -eq $targetPid -and [WeftleafWinMeasure]::IsWindowVisible($hWnd)) {
            $tb = New-Object System.Text.StringBuilder 256
            [WeftleafWinMeasure]::GetWindowText($hWnd, $tb, 256) | Out-Null
            if ($tb.ToString() -like "*Weftleaf*") {
                $script:mainHwnd = $hWnd
                return $false
            }
        }
        return $true
    }, [IntPtr]::Zero) | Out-Null

    if ($mainHwnd -ne [IntPtr]::Zero) {
        $firstWindowMs = $sw.ElapsedMilliseconds
        break
    }
    Start-Sleep -Milliseconds 15
}

if ($null -eq $firstWindowMs) {
    Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue
    throw "Timed out waiting for visible Weftleaf window"
}

Start-Sleep -Seconds $SteadyWaitSeconds

$status = & $cliExe --profile-dir $profileDir status --json | ConvertFrom-Json
$daemonProc = Get-Process -Id $status.pid
$guiProc = Get-Process -Id $gui.Id

# Query Windows GPU Engine / Process Memory counters if exposed by OS driver.
$gpuCounters = $null
try {
    $samples = Get-Counter "\GPU Process Memory(*)\Dedicated Usage", "\GPU Process Memory(*)\Shared Usage" -ErrorAction Stop
    $ded = ($samples.CounterSamples | Where-Object { $_.InstanceName -like "pid_$($gui.Id)_*" -and $_.Path -like "*Dedicated Usage" } | Measure-Object -Property CookedValue -Sum).Sum
    $shr = ($samples.CounterSamples | Where-Object { $_.InstanceName -like "pid_$($gui.Id)_*" -and $_.Path -like "*Shared Usage" } | Measure-Object -Property CookedValue -Sum).Sum
    $gpuCounters = [ordered]@{
        gui_dedicated_mib = [math]::Round(($ded / 1MB), 2)
        gui_shared_mib    = [math]::Round(($shr / 1MB), 2)
    }
} catch {
    $gpuCounters = [ordered]@{
        unavailable_reason = $_.Exception.Message
    }
}

$cpuGuiStart = $guiProc.TotalProcessorTime.TotalMilliseconds
$cpuDaemonStart = $daemonProc.TotalProcessorTime.TotalMilliseconds
Start-Sleep -Seconds 5
$guiProc.Refresh()
$daemonProc.Refresh()
$idleCpuGui5sMs = [math]::Round(($guiProc.TotalProcessorTime.TotalMilliseconds - $cpuGuiStart), 1)
$idleCpuDaemon5sMs = [math]::Round(($daemonProc.TotalProcessorTime.TotalMilliseconds - $cpuDaemonStart), 1)

$result = [ordered]@{
    measured_at_utc = [DateTime]::UtcNow.ToString("o")
    bin_dir = $BinDir
    vault_dir = $VaultDir
    binary_sizes_mib = [ordered]@{
        weftleaf_exe     = [math]::Round(((Get-Item $desktopExe).Length / 1MB), 2)
        weftleafd_exe    = [math]::Round(((Get-Item $daemonExe).Length / 1MB), 2)
        weftleaf_cli_exe = [math]::Round(((Get-Item $cliExe).Length / 1MB), 2)
    }
    first_visible_window_ms = $firstWindowMs
    processes = [ordered]@{
        desktop = [ordered]@{
            pid = $guiProc.Id
            private_bytes_mib = [math]::Round(($guiProc.PrivateMemorySize64 / 1MB), 2)
            working_set_mib   = [math]::Round(($guiProc.WorkingSet64 / 1MB), 2)
            idle_cpu_5s_ms    = $idleCpuGui5sMs
        }
        daemon = [ordered]@{
            pid = $daemonProc.Id
            private_bytes_mib = [math]::Round(($daemonProc.PrivateMemorySize64 / 1MB), 2)
            working_set_mib   = [math]::Round(($daemonProc.WorkingSet64 / 1MB), 2)
            idle_cpu_5s_ms    = $idleCpuDaemon5sMs
        }
        combined_private_bytes_mib = [math]::Round((($guiProc.PrivateMemorySize64 + $daemonProc.PrivateMemorySize64) / 1MB), 2)
    }
    gpu_memory = $gpuCounters
    daemon_status = $status
}

# Cleanly close GUI via WM_CLOSE and stop daemon.
[WeftleafWinMeasure]::PostMessage($mainHwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
$guiCleanExit = $gui.WaitForExit(5000)
$result["gui_clean_exit"] = $guiCleanExit
if (-not $guiCleanExit) {
    Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue
}

# Measure daemon-only steady footprint after GUI closes.
Start-Sleep -Milliseconds 400
$daemonProc.Refresh()
$result["daemon_only_after_gui_close"] = [ordered]@{
    private_bytes_mib = [math]::Round(($daemonProc.PrivateMemorySize64 / 1MB), 2)
    working_set_mib   = [math]::Round(($daemonProc.WorkingSet64 / 1MB), 2)
}

Stop-Process -Id $daemonProc.Id -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 200
Remove-Item -Recurse -Force $profileDir -ErrorAction SilentlyContinue

$json = $result | ConvertTo-Json -Depth 6
if ($OutJson) {
    $dir = Split-Path -Parent $OutJson
    if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    Set-Content -Path $OutJson -Value $json -Encoding UTF8
}
Write-Output $json
