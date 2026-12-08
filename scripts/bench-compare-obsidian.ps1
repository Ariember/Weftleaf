<#
.SYNOPSIS
    Reproducible, strictly apples-to-apples performance comparison between local Obsidian
    and Weftleaf (Release) on identical test corpora (V0 demo-vault, V1 2,000 notes, V2 10,000 notes).

.DESCRIPTION
    Safety & isolation guarantees:
    - Never reads or modifies the user's %APPDATA%\obsidian config or personal vaults.
    - Launches Obsidian with an isolated --user-data-dir and read-only copy of the local obsidian-*.asar.
    - Launches Weftleaf Release with --no-tray and an isolated --profile-dir.
    - Terminates ONLY processes matching the isolated benchmark profile/user-data-dir.
    - Measures startup, full multi-process RAM, GPU memory, and idle CPU WITHOUT --remote-debugging-port.
    - Uses CDP ONLY in a dedicated pass to measure Obsidian's internal metadataCache ready time and
      native global-search execution latency via in-renderer performance.now() (zero polling/CDP RTT bias).
#>
[CmdletBinding()]
param(
    [string]$BinDir = (Join-Path (Get-Location) "target\release"),
    [string]$ObsidianExe = (Join-Path $env:LOCALAPPDATA "Programs\Obsidian\Obsidian.exe"),
    [int]$Seed = 20261203,
    [int]$V1Count = 2000,
    [int]$V2Count = 10000,
    [int]$WarmStartupRuns = 3,
    [int]$SteadyWaitSeconds = 6,
    [int]$IdleWindowSeconds = 10,
    [int]$WeftleafQueryIterations = 20,
    [int]$ObsidianV1QueryIterations = 10,
    [int]$ObsidianV2QueryIterations = 5,
    [string]$OutJson = "docs\verification\obsidian-comparison.json"
)

$ErrorActionPreference = "Stop"

# --- Validate binaries ---
$desktopExe = Join-Path $BinDir "weftleaf.exe"
$daemonExe  = Join-Path $BinDir "weftleafd.exe"
$cliExe     = Join-Path $BinDir "weftleaf-cli.exe"
foreach ($f in @($desktopExe, $daemonExe, $cliExe)) {
    if (-not (Test-Path $f)) {
        throw "Required Weftleaf Release binary missing: $f (run `cargo build --workspace --release --locked` first)"
    }
}
if (-not (Test-Path $ObsidianExe)) {
    throw "Local Obsidian.exe not found at: $ObsidianExe"
}

$obsInstallDir = Split-Path -Parent $ObsidianExe
$latestUserAsar = Get-ChildItem (Join-Path $env:APPDATA "obsidian\obsidian-*.asar") -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1

# --- Win32 & Named Pipe Helpers ---
Add-Type @"
using System;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;

public class CompareBenchWin32 {
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }

    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
    [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);

    public static string SendPipeFrame(NamedPipeClientStream pipe, string jsonPayload) {
        byte[] payload = Encoding.UTF8.GetBytes(jsonPayload);
        byte[] lenBuf = BitConverter.GetBytes((uint)payload.Length);
        pipe.Write(lenBuf, 0, 4);
        pipe.Write(payload, 0, payload.Length);
        pipe.Flush();

        byte[] rLenBuf = new byte[4];
        ReadExact(pipe, rLenBuf, 4);
        uint rLen = BitConverter.ToUInt32(rLenBuf, 0);
        byte[] respBuf = new byte[rLen];
        ReadExact(pipe, respBuf, (int)rLen);
        return Encoding.UTF8.GetString(respBuf);
    }

    private static void ReadExact(Stream s, byte[] buf, int count) {
        int off = 0;
        while (off < count) {
            int n = s.Read(buf, off, count - off);
            if (n <= 0) throw new EndOfStreamException("Named pipe closed unexpectedly");
            off += n;
        }
    }
}
"@

function Get-Percentile {
    param([double[]]$Values, [double]$P)
    if ($null -eq $Values -or $Values.Count -eq 0) { return 0.0 }
    $sorted = $Values | Sort-Object
    $idx = [int][Math]::Ceiling($P * $sorted.Count) - 1
    $idx = [Math]::Max(0, [Math]::Min($sorted.Count - 1, $idx))
    return [math]::Round([double]$sorted[$idx], 2)
}

function Get-Median {
    param([double[]]$Values)
    if ($null -eq $Values -or $Values.Count -eq 0) { return 0.0 }
    $sorted = @($Values | Sort-Object)
    $n = $sorted.Count
    if (($n % 2) -eq 1) {
        return [math]::Round([double]$sorted[[int](($n - 1) / 2)], 2)
    }
    return [math]::Round(([double]$sorted[$n / 2 - 1] + [double]$sorted[$n / 2]) / 2.0, 2)
}

function Get-DirectorySizeBytes {
    param([string]$Path)
    if (-not (Test-Path $Path)) { return [int64]0 }
    $sum = (Get-ChildItem -Path $Path -Recurse -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum
    if ($null -eq $sum) { return [int64]0 }
    return [int64]$sum
}

function Get-VaultManifest {
    param([string]$RootDir)
    $rootFull = (Resolve-Path $RootDir).Path.TrimEnd('\')
    $files = Get-ChildItem -Path $rootFull -Recurse -File -Filter "*.md" | Sort-Object FullName
    $sb = New-Object System.Text.StringBuilder
    $totalBytes = [int64]0
    $maxBytes = [int64]0
    foreach ($f in $files) {
        $rel = $f.FullName.Substring($rootFull.Length + 1).Replace('\', '/')
        $len = [int64]$f.Length
        $totalBytes += $len
        if ($len -gt $maxBytes) { $maxBytes = $len }
        [void]$sb.AppendLine("${rel}:${len}")
    }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $hashBytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($sb.ToString()))
    $manifestSha = ([System.BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant()
    $allFiles = Get-ChildItem -Path $rootFull -Recurse -File | Where-Object { $_.FullName -notlike "*\.obsidian\*" }
    $allBytes = ($allFiles | Measure-Object -Property Length -Sum).Sum
    if ($null -eq $allBytes) { $allBytes = 0 }
    return [ordered]@{
        md_file_count = $files.Count
        all_file_count = $allFiles.Count
        md_total_bytes = $totalBytes
        md_total_mib = [math]::Round($totalBytes / 1MB, 2)
        all_total_mib = [math]::Round($allBytes / 1MB, 2)
        max_md_bytes = $maxBytes
        manifest_sha256 = $manifestSha
    }
}

function New-SyntheticVault {
    param([string]$RootDir, [int]$FileCount, [int]$RngSeed, [bool]$Include64KActive)

    New-Item -ItemType Directory -Force -Path $RootDir | Out-Null
    $rng = New-Object System.Random($RngSeed)
    $folders = @("architecture", "notes", "guides", "journal", "modules", "specs", "archive", "中文目录")
    foreach ($d in $folders) {
        New-Item -ItemType Directory -Force -Path (Join-Path $RootDir $d) | Out-Null
    }

    $zhTopics = @(
        "本地笔记架构", "派生索引与一致性", "中文单双字检索", "安全写入流程", "窗口渲染与主题",
        "并发冲突恢复", "反向链接解析", "项目规则作用域", "版本化文档快照", "低资源常驻控制"
    )
    $codeSymbols = @(
        "SourceRevision", "get_project_context", "LocalVaultIndex", "replace_existing_file_with_backup",
        "BufferRevision", "VaultStoragePort", "tokenize_for_index", "IndexGeneration", "HTTPServer2", "C++"
    )
    $tagsPool = @("架构", "索引", "rust", "windows", "gpui", "sqlite", "markdown", "s2", "性能", "安全")
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)

    $proseTemplates = @(
        "在本地文件优先模式下，编辑器直接读写磁盘上的原始 Markdown 文本，并保留 UTF-8 BOM、换行符与扩展元数据。任何派生视图与语法树都不允许反向改写原文，确保外部编辑器与版本控制工具看到的字节序列完全一致。",
        "桌面端渲染与后台数据库访问严格分离，长耗时任务在有界工作线程中按批提交，不阻塞前台输入响应。每次保存都会核验当前文件修订号，一旦发现磁盘上存在较新写入便转为冲突保护分支。",
        "使用命名管道与当前用户安全描述符保障同机隔离，空闲超时后自动回收常驻内存与文件句柄。客户端断线或异常退出不会破坏已有事务日志，重新连接即可同步最新工作区状态。",
        "通过标题层级、任务清单与表格组织知识结构，并在只读预览中保留源码行号映射以便快速回跳。当文档出现超长单行或超大代码块时，界面会自动切换至降级渲染路径以维持帧率稳定。",
        "外部编辑器修改或删除当前文档时，未保存缓冲区与防抖恢复草稿均受保护，避免静默覆盖。用户可以在恢复提示条中对比外部修订并显式选择保留草稿或重新加载磁盘版本。",
        "跨目录同名文件通过显式候选弹窗消除歧义，同时允许用户为缺失的双向链接一键创建目标笔记。所有相对路径和附件引用都经过服务端越界校验，拒绝符号链接逃逸。",
        "索引任务携带单路径世代号与取消令牌，避免后台全库扫描覆盖刚刚提交的最新保存结果。增量监听器仅将文件系统事件视为重核提示，遇到缓冲区溢出时自动触发目录级重扫描。",
        "Weftleaf（笺织）在 Windows 11 上利用 SQLite FTS5 与无词典预处理支持中文单字「笺」与双字「反链」检索。查询阶段先按 BM25 召回候选分块，再回到原文上校验精确 UTF-8 字节高亮位置。",
        "知识库的目录结构允许自由嵌套与中文命名，系统对大小写不敏感路径执行统一规范化处理。删除或重命名目录后，旧路径对应的派生索引、标题锚点与反向链接记录会在后台快速收敛。",
        "在工程笔记与技术设计评审中，将原始需求、架构决策记录与验证脚本保存在同一仓库内，能够避免文档与实现长期脱节。每份决策记录都保留明确边界、回退方案与实测数据口径。",
        "本地搜索分页游标绑定知识库标识、查询条件与索引世代号，跨库复用或索引更新后都会被服务端拒绝。这样既防止越权串库，也避免用户翻页时看到重复或错位的旧结果。",
        "轻量桌面客户端在多高分屏与不同缩放比例下依赖原生文本排版与缓存策略，远程图片默认不自动联网加载，原始 HTML 块也按纯文本展示而非脚本执行，从根源降低内存占用与安全面。"
    )

    for ($i = 0; $i -lt $FileCount; $i++) {
        $folder = $folders[$i % $folders.Count]
        if ($i -eq 10) { $rel = "architecture/架构.md" }
        elseif ($i -eq 11) { $rel = "archive/架构.md" }
        elseif ($i -eq 0 -and $Include64KActive) { $rel = "active-64k.md" }
        else { $rel = "$folder/note_$($i.ToString('D5')).md" }

        $topic = $zhTopics[$rng.Next($zhTopics.Count)]
        $symA  = $codeSymbols[$rng.Next($codeSymbols.Count)]
        $symB  = $codeSymbols[$rng.Next($codeSymbols.Count)]
        $tagA  = $tagsPool[$rng.Next($tagsPool.Count)]
        $tagB  = $tagsPool[$rng.Next($tagsPool.Count)]
        $linkTarget = "note_$(($rng.Next([Math]::Max(1, [Math]::Min($i + 1, $FileCount)))).ToString('D5'))"

        $sb = New-Object System.Text.StringBuilder 8192
        [void]$sb.AppendLine("---")
        [void]$sb.AppendLine("title: ${topic} #$i")
        [void]$sb.AppendLine("tags: [$tagA, $tagB]")
        [void]$sb.AppendLine("---")
        [void]$sb.AppendLine("")
        [void]$sb.AppendLine("# ${topic} #$i")
        [void]$sb.AppendLine("")
        [void]$sb.AppendLine("本篇记录关于「${topic}」的工程实践与本地知识管理要点。")
        [void]$sb.AppendLine("相关笔记：[[$linkTarget]] · 架构参考：[[architecture/架构]] · 标签 #$tagA")
        [void]$sb.AppendLine("")
        [void]$sb.AppendLine("## 核心实现细节")
        [void]$sb.AppendLine("")

        $repeats = if ($i -eq 0 -and $Include64KActive) { 192 } else { 24 }
        $baseTpl = ($i * 3) % $proseTemplates.Count
        for ($r = 0; $r -lt $repeats; $r++) {
            $tpl = $proseTemplates[($baseTpl + ($r % 4)) % $proseTemplates.Count]
            if (($i % 8) -eq 0 -and $r -eq 0) {
                [void]$sb.AppendLine("第 $r 段：围绕「$topic」说明 BLAKE3 ``$symA`` 校验与 ``$symB`` 符号切分策略。$tpl")
            } else {
                [void]$sb.AppendLine("第 $r 段（文档 $i）：$tpl 标识示例 ``sym_${i}_${r}``。")
            }
            if (($r % 6) -eq 0) {
                [void]$sb.AppendLine("")
                [void]$sb.AppendLine('```rust')
                [void]$sb.AppendLine("pub fn check_${i}_${r}(rev: &str) -> bool {")
                [void]$sb.AppendLine("    // topic=$topic module=$folder step=$r")
                [void]$sb.AppendLine("    rev.starts_with(`"b3:`")")
                [void]$sb.AppendLine("}")
                [void]$sb.AppendLine('```')
                [void]$sb.AppendLine("")
            }
        }

        $fullPath = Join-Path $RootDir ($rel -replace '/', '\')
        [System.IO.File]::WriteAllText($fullPath, $sb.ToString(), $utf8NoBom)
    }

    $meta = Get-VaultManifest -RootDir $RootDir
    $meta["seed"] = $RngSeed
    return $meta
}

function Copy-VaultPair {
    param([string]$SourceDir, [string]$WeftleafDir, [string]$ObsidianDir)
    New-Item -ItemType Directory -Force -Path $WeftleafDir, $ObsidianDir | Out-Null
    # Fast robocopy mirror
    $null = robocopy $SourceDir $WeftleafDir /E /NFL /NDL /NJH /NJS /NC /NS /NP
    $null = robocopy $SourceDir $ObsidianDir /E /NFL /NDL /NJH /NJS /NC /NS /NP
    $mSrc = Get-VaultManifest -RootDir $SourceDir
    $mWl  = Get-VaultManifest -RootDir $WeftleafDir
    $mObs = Get-VaultManifest -RootDir $ObsidianDir
    if ($mSrc.manifest_sha256 -ne $mWl.manifest_sha256 -or $mSrc.manifest_sha256 -ne $mObs.manifest_sha256) {
        throw "Vault mirror manifest mismatch! src=$($mSrc.manifest_sha256) wl=$($mWl.manifest_sha256) obs=$($mObs.manifest_sha256)"
    }
    return $mSrc
}

function Get-VisibleWindowForPids {
    param([int[]]$CandidatePids, [string]$TitlePattern)
    $script:foundHwnd = [IntPtr]::Zero
    $script:foundTitle = ""
    $pidSet = New-Object 'System.Collections.Generic.HashSet[uint32]'
    foreach ($p in $CandidatePids) { [void]$pidSet.Add([uint32]$p) }

    [CompareBenchWin32]::EnumWindows({
        param($hWnd, $lParam)
        $wpid = [uint32]0
        [CompareBenchWin32]::GetWindowThreadProcessId($hWnd, [ref]$wpid) | Out-Null
        if ($pidSet.Contains($wpid) -and [CompareBenchWin32]::IsWindowVisible($hWnd)) {
            $rect = New-Object CompareBenchWin32+RECT
            [void][CompareBenchWin32]::GetWindowRect($hWnd, [ref]$rect)
            $w = $rect.Right - $rect.Left
            $h = $rect.Bottom - $rect.Top
            if ($w -ge 200 -and $h -ge 150) {
                $tb = New-Object System.Text.StringBuilder 256
                [void][CompareBenchWin32]::GetWindowText($hWnd, $tb, 256)
                $title = $tb.ToString()
                if (-not $TitlePattern -or $title -like $TitlePattern) {
                    $script:foundHwnd = $hWnd
                    $script:foundTitle = $title
                    return $false
                }
            }
        }
        return $true
    }, [IntPtr]::Zero) | Out-Null

    return @{ hwnd = $script:foundHwnd; title = $script:foundTitle }
}

function Get-ObsidianIsolatedProcs {
    param([int]$RootPid, [string]$UserDataDir)
    $allObs = @(Get-CimInstance Win32_Process -Filter "Name='Obsidian.exe'" -ErrorAction SilentlyContinue)
    $matched = New-Object 'System.Collections.Generic.HashSet[int]'
    $udLower = $UserDataDir.ToLowerInvariant()
    foreach ($p in $allObs) {
        $cmd = if ($p.CommandLine) { $p.CommandLine.ToLowerInvariant() } else { "" }
        if ([int]$p.ProcessId -eq $RootPid -or $cmd.Contains($udLower)) {
            [void]$matched.Add([int]$p.ProcessId)
        }
    }
    # Expand parent->child links within Obsidian.exe
    $changed = $true
    while ($changed) {
        $changed = $false
        foreach ($p in $allObs) {
            if ($matched.Contains([int]$p.ParentProcessId) -and -not $matched.Contains([int]$p.ProcessId)) {
                [void]$matched.Add([int]$p.ProcessId)
                $changed = $true
            }
        }
    }
    $result = @()
    foreach ($p in $allObs) {
        if ($matched.Contains([int]$p.ProcessId)) {
            $cmd = if ($p.CommandLine) { $p.CommandLine } else { "" }
            $role = "browser/main"
            if ($cmd -match "--type=([^\s]+)") {
                $role = $Matches[1]
                if ($role -eq "utility" -and $cmd -match "--utility-sub-type=([^\s]+)") {
                    $role = "utility:" + ($Matches[1] -split '\.')[-1]
                }
            }
            $result += [pscustomobject]@{
                ProcessId = [int]$p.ProcessId
                ParentProcessId = [int]$p.ParentProcessId
                Role = $role
                CommandLine = $cmd
            }
        }
    }
    return $result
}

function Stop-ObsidianIsolated {
    param([int]$RootPid, [string]$UserDataDir, [IntPtr]$MainHwnd)
    $cleanExit = $false
    if ($MainHwnd -ne [IntPtr]::Zero) {
        [void][CompareBenchWin32]::PostMessage($MainHwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
        $deadline = [DateTime]::UtcNow.AddSeconds(5)
        while ([DateTime]::UtcNow -lt $deadline) {
            $rem = @(Get-ObsidianIsolatedProcs -RootPid $RootPid -UserDataDir $UserDataDir)
            if ($rem.Count -eq 0) {
                $cleanExit = $true
                break
            }
            Start-Sleep -Milliseconds 100
        }
    }
    $rem = @(Get-ObsidianIsolatedProcs -RootPid $RootPid -UserDataDir $UserDataDir)
    # Kill browser/main first, then children
    foreach ($p in ($rem | Sort-Object { if ($_.Role -eq "browser/main") { 0 } else { 1 } })) {
        Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
    }
    $killDeadline = [DateTime]::UtcNow.AddSeconds(5)
    while ([DateTime]::UtcNow -lt $killDeadline) {
        $left = @(Get-ObsidianIsolatedProcs -RootPid $RootPid -UserDataDir $UserDataDir)
        if ($left.Count -eq 0) { break }
        foreach ($p in $left) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
        Start-Sleep -Milliseconds 150
    }
    return $cleanExit
}

function Measure-ProcessTreeMetrics {
    param([array]$ProcDescriptors, [int]$IdleSecs)
    # ProcDescriptors: array of @{ pid = int; role = string }
    $pids = @($ProcDescriptors | ForEach-Object { [int]$_.pid } | Select-Object -Unique)

    $procList = @()
    $sumPriv = [int64]0
    $sumWs = [int64]0
    $sumThreads = 0
    $sumHandles = 0
    $cpuStart = @{}

    foreach ($desc in $ProcDescriptors) {
        $gp = Get-Process -Id $desc.pid -ErrorAction SilentlyContinue
        if ($null -eq $gp) { continue }
        $sumPriv += $gp.PrivateMemorySize64
        $sumWs += $gp.WorkingSet64
        $sumThreads += $gp.Threads.Count
        $sumHandles += $gp.HandleCount
        $cpuStart[$gp.Id] = $gp.TotalProcessorTime.TotalMilliseconds
        $procList += [ordered]@{
            pid = $gp.Id
            role = $desc.role
            private_bytes_mib = [math]::Round($gp.PrivateMemorySize64 / 1MB, 2)
            working_set_mib = [math]::Round($gp.WorkingSet64 / 1MB, 2)
            threads = $gp.Threads.Count
            handles = $gp.HandleCount
        }
    }

    # GPU Process Memory across ALL PIDs in the tree
    $gpuInfo = $null
    try {
        $samples = Get-Counter "\GPU Process Memory(*)\Dedicated Usage", "\GPU Process Memory(*)\Shared Usage" -ErrorAction Stop
        $totalDed = 0.0
        $totalShr = 0.0
        $gpuPerPid = @()
        foreach ($desc in $ProcDescriptors) {
            $id = $desc.pid
            $ded = ($samples.CounterSamples | Where-Object { $_.InstanceName -like "pid_${id}_*" -and $_.Path -like "*Dedicated Usage" } | Measure-Object -Property CookedValue -Sum).Sum
            $shr = ($samples.CounterSamples | Where-Object { $_.InstanceName -like "pid_${id}_*" -and $_.Path -like "*Shared Usage" } | Measure-Object -Property CookedValue -Sum).Sum
            if ($null -eq $ded) { $ded = 0.0 }
            if ($null -eq $shr) { $shr = 0.0 }
            $totalDed += $ded
            $totalShr += $shr
            if ($ded -gt 0 -or $shr -gt 0) {
                $gpuPerPid += [ordered]@{
                    pid = $id
                    role = $desc.role
                    dedicated_mib = [math]::Round($ded / 1MB, 2)
                    shared_mib = [math]::Round($shr / 1MB, 2)
                }
            }
        }
        $gpuInfo = [ordered]@{
            total_dedicated_mib = [math]::Round($totalDed / 1MB, 2)
            total_shared_mib = [math]::Round($totalShr / 1MB, 2)
            per_process = $gpuPerPid
        }
    } catch {
        $gpuInfo = [ordered]@{ unavailable_reason = $_.Exception.Message }
    }

    # Idle CPU window
    Start-Sleep -Seconds $IdleSecs
    $totalIdleCpuMs = 0.0
    $idlePerPid = @()
    foreach ($desc in $ProcDescriptors) {
        $gp = Get-Process -Id $desc.pid -ErrorAction SilentlyContinue
        if ($null -eq $gp) { continue }
        $c0 = if ($cpuStart.ContainsKey($gp.Id)) { $cpuStart[$gp.Id] } else { 0.0 }
        $delta = [math]::Max(0.0, $gp.TotalProcessorTime.TotalMilliseconds - $c0)
        $totalIdleCpuMs += $delta
        $idlePerPid += [ordered]@{
            pid = $gp.Id
            role = $desc.role
            idle_cpu_ms = [math]::Round($delta, 1)
        }
    }

    return [ordered]@{
        process_count = $procList.Count
        combined_private_bytes_mib = [math]::Round($sumPriv / 1MB, 2)
        combined_working_set_mib = [math]::Round($sumWs / 1MB, 2)
        total_threads = $sumThreads
        total_handles = $sumHandles
        processes = $procList
        gpu_memory = $gpuInfo
        idle_window_seconds = $IdleSecs
        combined_idle_cpu_ms = [math]::Round($totalIdleCpuMs, 1)
        combined_idle_cpu_pct_1core = [math]::Round(($totalIdleCpuMs / ($IdleSecs * 1000.0)) * 100.0, 2)
        idle_cpu_per_process = $idlePerPid
    }
}

function Initialize-ObsidianUserData {
    param([string]$UserDataDir, [string]$VaultDir)
    New-Item -ItemType Directory -Force -Path $UserDataDir | Out-Null
    if ($null -ne $latestUserAsar) {
        Copy-Item -Path $latestUserAsar.FullName -Destination (Join-Path $UserDataDir $latestUserAsar.Name) -Force
    }
    $vaultJson = @{
        vaults = @{
            "benchvault000001" = @{
                path = $VaultDir
                ts = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
                open = $true
            }
        }
    } | ConvertTo-Json -Depth 5
    Set-Content -Path (Join-Path $UserDataDir "obsidian.json") -Value $vaultJson -Encoding UTF8
}

function Write-ObsidianWorkspaceOpenFile {
    param([string]$VaultDir, [string]$ActiveFile)
    $obsCfgDir = Join-Path $VaultDir ".obsidian"
    New-Item -ItemType Directory -Force -Path $obsCfgDir | Out-Null
    $title = [System.IO.Path]::GetFileNameWithoutExtension($ActiveFile)
    $ws = @{
        main = @{
            id = "main0001"
            type = "split"
            direction = "vertical"
            children = @(
                @{
                    id = "tabs0001"
                    type = "tabs"
                    children = @(
                        @{
                            id = "leaf0001"
                            type = "leaf"
                            state = @{
                                type = "markdown"
                                state = @{
                                    file = $ActiveFile
                                    mode = "source"
                                    source = $false
                                }
                                icon = "lucide-file"
                                title = $title
                            }
                        }
                    )
                }
            )
        }
        left = @{
            id = "left0001"
            type = "split"
            direction = "horizontal"
            width = 300
            children = @(
                @{
                    id = "ltabs001"
                    type = "tabs"
                    children = @(
                        @{
                            id = "lleaf001"
                            type = "leaf"
                            state = @{ type = "file-explorer"; state = @{ sortOrder = "alphabetical" }; icon = "lucide-folder-closed"; title = "文件列表" }
                        }
                    )
                }
            )
        }
        right = @{
            id = "right001"
            type = "split"
            direction = "horizontal"
            width = 300
            collapsed = $true
            children = @()
        }
        active = "leaf0001"
        lastOpenFiles = @($ActiveFile)
    } | ConvertTo-Json -Depth 12
    Set-Content -Path (Join-Path $obsCfgDir "workspace.json") -Value $ws -Encoding UTF8
}

function Measure-WeftleafIndexAndSearch {
    param([string]$Label, [string]$VaultDir, [string]$ProfileDir, [int]$Iterations)

    New-Item -ItemType Directory -Force -Path $ProfileDir | Out-Null
    $daemon = Start-Process -FilePath $daemonExe -ArgumentList @("--profile-dir", $ProfileDir, "--idle-timeout-secs", "180") -PassThru -WindowStyle Hidden
    $liveDaemonPid = $daemon.Id
    Start-Sleep -Milliseconds 300

    try {
        $diag = $null
        for ($k = 0; $k -lt 60; $k++) {
            try {
                $raw = & $cliExe --profile-dir $ProfileDir diagnostics --json 2>$null
                if ($LASTEXITCODE -eq 0 -and $raw) {
                    $diag = $raw | ConvertFrom-Json
                    if ($diag.daemon_connected) {
                        if ($diag.daemon_status -and $diag.daemon_status.pid) { $liveDaemonPid = [int]$diag.daemon_status.pid }
                        break
                    }
                }
            } catch {}
            Start-Sleep -Milliseconds 100
        }
        if ($null -eq $diag -or -not $diag.daemon_connected) {
            throw "Failed to connect to Weftleaf Release daemon for $Label"
        }

        $rebuildRaw = & $cliExe --profile-dir $ProfileDir index rebuild --vault $VaultDir --json
        if ($LASTEXITCODE -ne 0) { throw "Weftleaf CLI index rebuild failed for $Label" }
        $rebuild = $rebuildRaw | ConvertFrom-Json
        $vaultId = $rebuild.vault_id

        $indexSizeBytes = 0
        foreach ($n in @("index.sqlite", "index.sqlite-wal", "index.sqlite-shm")) {
            $p = Join-Path $ProfileDir $n
            if (Test-Path $p) { $indexSizeBytes += (Get-Item $p).Length }
        }
        $stateSizeBytes = 0
        foreach ($n in @("state.sqlite", "state.sqlite-wal", "state.sqlite-shm")) {
            $p = Join-Path $ProfileDir $n
            if (Test-Path $p) { $stateSizeBytes += (Get-Item $p).Length }
        }
        $profileTotalBytes = Get-DirectorySizeBytes -Path $ProfileDir

        $searchResult = $null
        if ($Iterations -gt 0) {
            $pipeShort = $diag.pipe_name -replace '^\\\\\.\\pipe\\', ''
            $pipe = New-Object System.IO.Pipes.NamedPipeClientStream(".", $pipeShort, [System.IO.Pipes.PipeDirection]::InOut)
            $pipe.Connect(5000)
            try {
                $hsReq = @{
                    protocol_version = 1
                    request_id = [guid]::NewGuid().ToString()
                    payload = @{ kind = "handshake_request"; body = @{ client_kind = "cli"; client_version = "0.2.0-compare" } }
                } | ConvertTo-Json -Depth 6 -Compress
                [void][CompareBenchWin32]::SendPipeFrame($pipe, $hsReq)

                $queries = @(
                    @{ name = "cjk_1char";    query = "笺";                 tag = $null },
                    @{ name = "cjk_2char";    query = "索引";               tag = $null },
                    @{ name = "cjk_phrase";   query = "本地笔记架构";       tag = $null },
                    @{ name = "english";      query = "Weftleaf";           tag = $null },
                    @{ name = "snake_case";   query = "get_project_context"; tag = $null },
                    @{ name = "pascal_case";  query = "SourceRevision";     tag = $null },
                    @{ name = "symbol_cpp";   query = "C++";                tag = $null },
                    @{ name = "tag_filtered"; query = "反链";               tag = "架构" }
                )

                # Cold pass (1st execution per query)
                $coldPerQuery = [ordered]@{}
                foreach ($q in $queries) {
                    $body = @{ vault_id = $vaultId; query = $q.query; limit = 20 }
                    if ($q.tag) { $body["tag_filter"] = $q.tag }
                    $reqJson = @{
                        protocol_version = 1
                        request_id = [guid]::NewGuid().ToString()
                        payload = @{ kind = "request"; body = @{ op = "search_notes"; data = $body } }
                    } | ConvertTo-Json -Depth 6 -Compress
                    $sw = [System.Diagnostics.Stopwatch]::StartNew()
                    $respRaw = [CompareBenchWin32]::SendPipeFrame($pipe, $reqJson)
                    $sw.Stop()
                    $respObj = $respRaw | ConvertFrom-Json
                    $coldPerQuery[$q.name] = [ordered]@{
                        cold_ms = [math]::Round($sw.Elapsed.TotalMilliseconds, 2)
                        total_hits = $respObj.payload.body.data.total_hits
                    }
                }

                # Warm round-robin passes
                $allLat = New-Object System.Collections.Generic.List[double]
                $perQueryLists = @{}
                foreach ($q in $queries) { $perQueryLists[$q.name] = New-Object System.Collections.Generic.List[double] }

                for ($iter = 0; $iter -lt $Iterations; $iter++) {
                    foreach ($q in $queries) {
                        $body = @{ vault_id = $vaultId; query = $q.query; limit = 20 }
                        if ($q.tag) { $body["tag_filter"] = $q.tag }
                        $reqJson = @{
                            protocol_version = 1
                            request_id = [guid]::NewGuid().ToString()
                            payload = @{ kind = "request"; body = @{ op = "search_notes"; data = $body } }
                        } | ConvertTo-Json -Depth 6 -Compress
                        $sw = [System.Diagnostics.Stopwatch]::StartNew()
                        $null = [CompareBenchWin32]::SendPipeFrame($pipe, $reqJson)
                        $sw.Stop()
                        $ms = $sw.Elapsed.TotalMilliseconds
                        $perQueryLists[$q.name].Add($ms)
                        $allLat.Add($ms)
                    }
                }

                $perQuery = [ordered]@{}
                foreach ($q in $queries) {
                    $arr = $perQueryLists[$q.name].ToArray()
                    $perQuery[$q.name] = [ordered]@{
                        query = $q.query
                        tag_filter = $q.tag
                        total_hits = $coldPerQuery[$q.name].total_hits
                        cold_ms = $coldPerQuery[$q.name].cold_ms
                        p50_ms = Get-Percentile $arr 0.50
                        p95_ms = Get-Percentile $arr 0.95
                        max_ms = Get-Percentile $arr 1.00
                    }
                }
                $allArr = $allLat.ToArray()
                $searchResult = [ordered]@{
                    iterations_per_query = $Iterations
                    total_samples = $allArr.Count
                    overall_p50_ms = Get-Percentile $allArr 0.50
                    overall_p95_ms = Get-Percentile $allArr 0.95
                    overall_max_ms = Get-Percentile $allArr 1.00
                    per_query = $perQuery
                }
            } finally {
                $pipe.Dispose()
            }
        }

        $dp = Get-Process -Id $liveDaemonPid
        return [ordered]@{
            vault_id = $vaultId
            rebuild_elapsed_ms = $rebuild.elapsed_ms
            indexed_files = $rebuild.indexed_files
            total_chunks = $rebuild.total_chunks
            total_links = $rebuild.total_links
            total_tags = $rebuild.total_tags
            disk_footprint = [ordered]@{
                index_sqlite_mib = [math]::Round($indexSizeBytes / 1MB, 2)
                state_sqlite_mib = [math]::Round($stateSizeBytes / 1MB, 2)
                profile_total_mib = [math]::Round($profileTotalBytes / 1MB, 2)
            }
            daemon_post_index_private_mib = [math]::Round($dp.PrivateMemorySize64 / 1MB, 2)
            daemon_post_index_ws_mib = [math]::Round($dp.WorkingSet64 / 1MB, 2)
            search = $searchResult
        }
    } finally {
        foreach ($pidToStop in @($liveDaemonPid, $daemon.Id) | Select-Object -Unique) {
            Stop-Process -Id $pidToStop -Force -ErrorAction SilentlyContinue
        }
        Start-Sleep -Milliseconds 300
    }
}

function Measure-WeftleafRuntime {
    param(
        [string]$Label,
        [string]$VaultDir,
        [string]$ProfileDir,
        [string]$ActiveFile,
        [string]$ViewMode = "source",
        [int]$WarmRuns = 3,
        [bool]$MeasureCold = $false,
        [int]$WaitSteadySecs = $SteadyWaitSeconds
    )

    $coldFirstWindowMs = $null
    if ($MeasureCold) {
        $coldProf = "${ProfileDir}-cold"
        New-Item -ItemType Directory -Force -Path $coldProf | Out-Null
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $gui = Start-Process -FilePath $desktopExe -ArgumentList @("--no-tray", "--profile-dir", $coldProf, "--vault", $VaultDir, "--file", $ActiveFile, "--mode", $ViewMode) -PassThru
        $hwnd = [IntPtr]::Zero
        $dl = [DateTime]::UtcNow.AddSeconds(20)
        while ([DateTime]::UtcNow -lt $dl) {
            if ($gui.HasExited) { throw "weftleaf.exe exited early during cold test ($Label)" }
            $w = Get-VisibleWindowForPids -CandidatePids @($gui.Id) -TitlePattern "*Weftleaf*"
            if ($w.hwnd -ne [IntPtr]::Zero) {
                $coldFirstWindowMs = $sw.ElapsedMilliseconds
                $hwnd = $w.hwnd
                break
            }
            Start-Sleep -Milliseconds 10
        }
        Start-Sleep -Seconds 2
        if ($hwnd -ne [IntPtr]::Zero) { [void][CompareBenchWin32]::PostMessage($hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) }
        if (-not $gui.WaitForExit(5000)) { Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue }
        try {
            $stCold = & $cliExe --profile-dir $coldProf status --json 2>$null | ConvertFrom-Json
            if ($stCold -and $stCold.pid) { Stop-Process -Id ([int]$stCold.pid) -Force -ErrorAction SilentlyContinue }
        } catch {}
        Start-Sleep -Milliseconds 400
        Remove-Item -Recurse -Force $coldProf -ErrorAction SilentlyContinue
    }

    $warmTimes = @()
    $steadyMetrics = $null
    $daemonAfterClose = $null
    $cleanExit = $false

    for ($run = 1; $run -le $WarmRuns; $run++) {
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $gui = Start-Process -FilePath $desktopExe -ArgumentList @("--no-tray", "--profile-dir", $ProfileDir, "--vault", $VaultDir, "--file", $ActiveFile, "--mode", $ViewMode) -PassThru
        $hwnd = [IntPtr]::Zero
        $firstMs = $null
        $dl = [DateTime]::UtcNow.AddSeconds(20)
        while ([DateTime]::UtcNow -lt $dl) {
            if ($gui.HasExited) { throw "weftleaf.exe exited early on warm run $run ($Label)" }
            $w = Get-VisibleWindowForPids -CandidatePids @($gui.Id) -TitlePattern "*Weftleaf*"
            if ($w.hwnd -ne [IntPtr]::Zero) {
                $firstMs = $sw.ElapsedMilliseconds
                $hwnd = $w.hwnd
                break
            }
            Start-Sleep -Milliseconds 10
        }
        if ($null -eq $firstMs) {
            Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue
            throw "Timed out waiting for Weftleaf window ($Label run $run)"
        }
        $warmTimes += [double]$firstMs

        # Find matching daemon PID
        $daemonPid = $null
        for ($k = 0; $k -lt 40; $k++) {
            try {
                $stRaw = & $cliExe --profile-dir $ProfileDir status --json 2>$null
                if ($LASTEXITCODE -eq 0 -and $stRaw) {
                    $st = $stRaw | ConvertFrom-Json
                    if ($st.pid) { $daemonPid = [int]$st.pid; break }
                }
            } catch {}
            Start-Sleep -Milliseconds 100
        }

        if ($run -eq $WarmRuns) {
            Start-Sleep -Seconds $WaitSteadySecs
            $descs = @(@{ pid = $gui.Id; role = "desktop" })
            if ($null -ne $daemonPid) { $descs += @{ pid = $daemonPid; role = "daemon" } }
            $steadyMetrics = Measure-ProcessTreeMetrics -ProcDescriptors $descs -IdleSecs $IdleWindowSeconds

            [void][CompareBenchWin32]::PostMessage($hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
            $cleanExit = $gui.WaitForExit(5000)
            if (-not $cleanExit) { Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue }

            Start-Sleep -Milliseconds 500
            if ($null -ne $daemonPid) {
                $dp = Get-Process -Id $daemonPid -ErrorAction SilentlyContinue
                if ($null -ne $dp) {
                    $daemonAfterClose = [ordered]@{
                        pid = $dp.Id
                        private_bytes_mib = [math]::Round($dp.PrivateMemorySize64 / 1MB, 2)
                        working_set_mib = [math]::Round($dp.WorkingSet64 / 1MB, 2)
                    }
                    Stop-Process -Id $daemonPid -Force -ErrorAction SilentlyContinue
                }
            }
        } else {
            Start-Sleep -Seconds 2
            [void][CompareBenchWin32]::PostMessage($hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
            if (-not $gui.WaitForExit(5000)) { Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue }
            if ($null -ne $daemonPid) { Stop-Process -Id $daemonPid -Force -ErrorAction SilentlyContinue }
        }
        Start-Sleep -Milliseconds 500
    }

    return [ordered]@{
        view_mode = $ViewMode
        active_file = $ActiveFile
        cold_first_visible_window_ms = $coldFirstWindowMs
        warm_first_visible_window_runs_ms = $warmTimes
        warm_first_visible_window_median_ms = Get-Median $warmTimes
        steady_state = $steadyMetrics
        gui_clean_exit = $cleanExit
        daemon_only_after_gui_close = $daemonAfterClose
    }
}

function Measure-ObsidianRuntimeClean {
    param(
        [string]$Label,
        [string]$VaultDir,
        [string]$UserDataDir,
        [string]$ActiveFile,
        [int]$WarmRuns = 3,
        [int]$ColdSettleSeconds = 10,
        [int]$WaitSteadySecs = $SteadyWaitSeconds
    )

    Initialize-ObsidianUserData -UserDataDir $UserDataDir -VaultDir $VaultDir
    Write-ObsidianWorkspaceOpenFile -VaultDir $VaultDir -ActiveFile $ActiveFile

    # 1. Cold launch (first open on fresh isolated user-data-dir, NO --remote-debugging-port)
    $swCold = [System.Diagnostics.Stopwatch]::StartNew()
    $pCold = Start-Process -FilePath $ObsidianExe -ArgumentList @("--user-data-dir=$UserDataDir") -PassThru
    $coldFirstWindowMs = $null
    $coldHwnd = [IntPtr]::Zero
    $dl = [DateTime]::UtcNow.AddSeconds(30)
    while ([DateTime]::UtcNow -lt $dl) {
        $iso = @(Get-ObsidianIsolatedProcs -RootPid $pCold.Id -UserDataDir $UserDataDir)
        $pids = @($iso | ForEach-Object { $_.ProcessId })
        if ($pids.Count -gt 0) {
            $w = Get-VisibleWindowForPids -CandidatePids $pids -TitlePattern "*Obsidian*"
            if ($w.hwnd -ne [IntPtr]::Zero) {
                $coldFirstWindowMs = $swCold.ElapsedMilliseconds
                $coldHwnd = $w.hwnd
                break
            }
        }
        Start-Sleep -Milliseconds 15
    }
    if ($null -eq $coldFirstWindowMs) {
        [void](Stop-ObsidianIsolated -RootPid $pCold.Id -UserDataDir $UserDataDir -MainHwnd ([IntPtr]::Zero))
        throw "Timed out waiting for Obsidian cold window ($Label)"
    }
    Start-Sleep -Seconds $ColdSettleSeconds
    [void](Stop-ObsidianIsolated -RootPid $pCold.Id -UserDataDir $UserDataDir -MainHwnd $coldHwnd)
    Start-Sleep -Milliseconds 800

    # Ensure workspace.json still opens exact active file for warm runs
    Write-ObsidianWorkspaceOpenFile -VaultDir $VaultDir -ActiveFile $ActiveFile

    # 2. Warm runs (NO --remote-debugging-port)
    $warmTimes = @()
    $steadyMetrics = $null
    $cleanExit = $false
    $windowTitleSample = ""

    for ($run = 1; $run -le $WarmRuns; $run++) {
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $p = Start-Process -FilePath $ObsidianExe -ArgumentList @("--user-data-dir=$UserDataDir") -PassThru
        $firstMs = $null
        $hwnd = [IntPtr]::Zero
        $dl = [DateTime]::UtcNow.AddSeconds(30)
        while ([DateTime]::UtcNow -lt $dl) {
            $iso = @(Get-ObsidianIsolatedProcs -RootPid $p.Id -UserDataDir $UserDataDir)
            $pids = @($iso | ForEach-Object { $_.ProcessId })
            if ($pids.Count -gt 0) {
                $w = Get-VisibleWindowForPids -CandidatePids $pids -TitlePattern "*Obsidian*"
                if ($w.hwnd -ne [IntPtr]::Zero) {
                    $firstMs = $sw.ElapsedMilliseconds
                    $hwnd = $w.hwnd
                    $windowTitleSample = $w.title
                    break
                }
            }
            Start-Sleep -Milliseconds 15
        }
        if ($null -eq $firstMs) {
            [void](Stop-ObsidianIsolated -RootPid $p.Id -UserDataDir $UserDataDir -MainHwnd ([IntPtr]::Zero))
            throw "Timed out waiting for Obsidian warm window ($Label run $run)"
        }
        $warmTimes += [double]$firstMs

        if ($run -eq $WarmRuns) {
            Start-Sleep -Seconds $WaitSteadySecs
            $iso = @(Get-ObsidianIsolatedProcs -RootPid $p.Id -UserDataDir $UserDataDir)
            $descs = @($iso | ForEach-Object { @{ pid = $_.ProcessId; role = $_.Role } })
            $steadyMetrics = Measure-ProcessTreeMetrics -ProcDescriptors $descs -IdleSecs $IdleWindowSeconds
            $cleanExit = Stop-ObsidianIsolated -RootPid $p.Id -UserDataDir $UserDataDir -MainHwnd $hwnd
        } else {
            Start-Sleep -Seconds 3
            [void](Stop-ObsidianIsolated -RootPid $p.Id -UserDataDir $UserDataDir -MainHwnd $hwnd)
        }
        Start-Sleep -Milliseconds 800
    }

    # Disk footprint (exclude the copied obsidian-*.asar app payload itself)
    $totalUdBytes = Get-DirectorySizeBytes -Path $UserDataDir
    $asarBytes = if ($null -ne $latestUserAsar) { [int64]$latestUserAsar.Length } else { [int64]0 }
    $cacheBytes = [Math]::Max([int64]0, $totalUdBytes - $asarBytes)
    $dotObsBytes = Get-DirectorySizeBytes -Path (Join-Path $VaultDir ".obsidian")
    $idbBytes = Get-DirectorySizeBytes -Path (Join-Path $UserDataDir "IndexedDB")

    return [ordered]@{
        active_file = $ActiveFile
        window_title_sample = $windowTitleSample
        cold_first_visible_window_ms = $coldFirstWindowMs
        warm_first_visible_window_runs_ms = $warmTimes
        warm_first_visible_window_median_ms = Get-Median $warmTimes
        steady_state = $steadyMetrics
        gui_clean_exit = $cleanExit
        disk_footprint = [ordered]@{
            userdata_cache_excl_asar_mib = [math]::Round($cacheBytes / 1MB, 2)
            indexeddb_mib = [math]::Round($idbBytes / 1MB, 2)
            dot_obsidian_mib = [math]::Round($dotObsBytes / 1MB, 2)
            total_derived_mib = [math]::Round(($cacheBytes + $dotObsBytes) / 1MB, 2)
        }
    }
}

function Invoke-CdpEval {
    param([System.Net.WebSockets.ClientWebSocket]$Ws, [int]$Id, [string]$Expression)
    $ct = [System.Threading.CancellationToken]::None
    $req = @{
        id = $Id
        method = "Runtime.evaluate"
        params = @{ expression = $Expression; awaitPromise = $true; returnByValue = $true }
    } | ConvertTo-Json -Depth 6 -Compress
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($req)
    [void]$Ws.SendAsync((New-Object System.ArraySegment[byte]($bytes, 0, $bytes.Length)), [System.Net.WebSockets.WebSocketMessageType]::Text, $true, $ct).GetAwaiter().GetResult()

    $ms = New-Object System.IO.MemoryStream
    $buf = New-Object byte[] 131072
    do {
        $res = $Ws.ReceiveAsync((New-Object System.ArraySegment[byte]($buf, 0, $buf.Length)), $ct).GetAwaiter().GetResult()
        $ms.Write($buf, 0, $res.Count)
    } while (-not $res.EndOfMessage)
    $raw = [System.Text.Encoding]::UTF8.GetString($ms.ToArray())
    $obj = $raw | ConvertFrom-Json
    if ($obj.result.exceptionDetails) {
        throw "CDP JS exception: $($obj.result.exceptionDetails.exception.description)"
    }
    return $obj.result.result.value
}

function Measure-ObsidianColdIndexAndSearch {
    param(
        [string]$Label,
        [string]$VaultDir,
        [string]$UserDataDir,
        [int]$CdpPort,
        [int]$ExpectedMdFiles,
        [int]$WarmIterations
    )

    Initialize-ObsidianUserData -UserDataDir $UserDataDir -VaultDir $VaultDir

    $swLaunch = [System.Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $ObsidianExe -ArgumentList @("--user-data-dir=$UserDataDir", "--remote-debugging-port=$CdpPort") -PassThru
    $ws = $null
    try {
        $wsUrl = $null
        for ($i = 0; $i -lt 150; $i++) {
            try {
                $targets = Invoke-RestMethod -Uri "http://127.0.0.1:$CdpPort/json" -TimeoutSec 1
                $page = $targets | Where-Object { $_.type -eq "page" -and $_.url -like "app://obsidian.md*" } | Select-Object -First 1
                if ($page -and $page.webSocketDebuggerUrl) { $wsUrl = $page.webSocketDebuggerUrl; break }
            } catch {}
            Start-Sleep -Milliseconds 100
        }
        if (-not $wsUrl) { throw "Failed to connect CDP to isolated Obsidian ($Label)" }

        $ws = New-Object System.Net.WebSockets.ClientWebSocket
        [void]$ws.ConnectAsync([Uri]$wsUrl, [System.Threading.CancellationToken]::None).GetAwaiter().GetResult()

        # 1. Wait for workspace layoutReady & metadataCache resolved (measure from process launch)
        $jsReady = @"
(async () => {
  while (!window.app || !app.workspace || !app.metadataCache || !app.internalPlugins) {
    await new Promise(r => setTimeout(r, 20));
  }
  await new Promise(resolve => app.workspace.onLayoutReady(resolve));
  const tLayout = performance.now();
  if (!app.metadataCache.initialized) {
    await new Promise(resolve => {
      const ref = app.metadataCache.on('resolved', () => { app.metadataCache.offref(ref); resolve(); });
      setTimeout(resolve, 180000);
    });
  }
  // Wait briefly until resolvedLinks covers vault files or stabilizes
  let stable = 0, lastCount = -1;
  for (let i = 0; i < 600; i++) {
    const mdCount = app.vault.getMarkdownFiles().length;
    const rlCount = Object.keys(app.metadataCache.resolvedLinks || {}).length;
    if (app.metadataCache.initialized && mdCount >= $ExpectedMdFiles && rlCount >= $ExpectedMdFiles) break;
    if (app.metadataCache.initialized && rlCount === lastCount && rlCount > 0) {
      stable++;
      if (stable >= 10) break;
    } else {
      stable = 0;
      lastCount = rlCount;
    }
    await new Promise(r => setTimeout(r, 50));
  }
  const tMeta = performance.now();
  return JSON.stringify({
    title: document.title,
    md_files: app.vault.getMarkdownFiles().length,
    resolved_links_files: Object.keys(app.metadataCache.resolvedLinks || {}).length,
    metadata_initialized: Boolean(app.metadataCache.initialized),
    renderer_layout_ready_ms: Math.round(tLayout),
    renderer_metadata_ready_ms: Math.round(tMeta)
  });
})()
"@
        $readyJson = Invoke-CdpEval -Ws $ws -Id 1 -Expression $jsReady
        $wallMetaReadyMs = $swLaunch.ElapsedMilliseconds
        $readyObj = $readyJson | ConvertFrom-Json

        $searchRes = $null
        if ($WarmIterations -gt 0) {
            Start-Sleep -Seconds 2
            $jsSearch = @"
(async () => {
  const gs = app.internalPlugins.getPluginById('global-search');
  gs.instance.openGlobalSearch('');
  await new Promise(r => setTimeout(r, 600));
  const leaves = app.workspace.getLeavesOfType('search');
  const view = leaves[0]?.view;
  const dom = view?.dom;
  if (!view || !dom) throw new Error('Search view unavailable');

  const queries = [
    { name: 'cjk_1char',    query: '笺' },
    { name: 'cjk_2char',    query: '索引' },
    { name: 'cjk_phrase',   query: '本地笔记架构' },
    { name: 'english',      query: 'Weftleaf' },
    { name: 'snake_case',   query: 'get_project_context' },
    { name: 'pascal_case',  query: 'SourceRevision' },
    { name: 'symbol_cpp',   query: 'C++' },
    { name: 'tag_filtered', query: '反链 tag:#架构' }
  ];

  async function runOne(q) {
    view.stopSearch();
    view.searchQuery = null;
    return await new Promise((resolve) => {
      const origStop = dom.stopLoader;
      let done = false;
      const t0 = performance.now();
      const finish = () => {
        if (done) return;
        done = true;
        const dt = performance.now() - t0;
        dom.stopLoader = origStop;
        resolve({
          ms: Math.round(dt * 100) / 100,
          files: dom.resultDomLookup ? dom.resultDomLookup.size : 0,
          matches: typeof dom.getMatchCount === 'function' ? dom.getMatchCount() : 0
        });
      };
      dom.stopLoader = function(...args) {
        const r = origStop.apply(this, args);
        finish();
        return r;
      };
      view.setQuery(q);
      // Guard against synchronous completion or runaway
      setTimeout(() => { if (!done && !dom.working) finish(); }, 30000);
    });
  }

  // Cold pass (first execution of each query, warms Obsidian's search worker cache)
  const cold = {};
  for (const q of queries) {
    cold[q.name] = await runOne(q.query);
    await new Promise(r => setTimeout(r, 40));
  }

  // Warm round-robin passes
  const samples = {};
  for (const q of queries) samples[q.name] = [];
  const all = [];
  const iters = $WarmIterations;
  for (let it = 0; it < iters; it++) {
    for (const q of queries) {
      const r = await runOne(q.query);
      samples[q.name].push(r.ms);
      all.push(r.ms);
      await new Promise(r => setTimeout(r, 25));
    }
  }
  return JSON.stringify({ cold, samples, all });
})()
"@
            $rawSearch = Invoke-CdpEval -Ws $ws -Id 2 -Expression $jsSearch
            $sObj = $rawSearch | ConvertFrom-Json

            $perQuery = [ordered]@{}
            $qMeta = @(
                @{ name = "cjk_1char";    query = "笺" },
                @{ name = "cjk_2char";    query = "索引" },
                @{ name = "cjk_phrase";   query = "本地笔记架构" },
                @{ name = "english";      query = "Weftleaf" },
                @{ name = "snake_case";   query = "get_project_context" },
                @{ name = "pascal_case";  query = "SourceRevision" },
                @{ name = "symbol_cpp";   query = "C++" },
                @{ name = "tag_filtered"; query = "反链 tag:#架构" }
            )
            foreach ($qm in $qMeta) {
                $n = $qm.name
                $arr = @($sObj.samples.$n | ForEach-Object { [double]$_ })
                $c = $sObj.cold.$n
                $perQuery[$n] = [ordered]@{
                    query = $qm.query
                    matched_files = $c.files
                    matched_occurrences = $c.matches
                    cold_ms = [math]::Round([double]$c.ms, 2)
                    p50_ms = Get-Percentile $arr 0.50
                    p95_ms = Get-Percentile $arr 0.95
                    max_ms = Get-Percentile $arr 1.00
                }
            }
            $allArr = @($sObj.all | ForEach-Object { [double]$_ })
            $searchRes = [ordered]@{
                iterations_per_query = $WarmIterations
                total_samples = $allArr.Count
                overall_p50_ms = Get-Percentile $allArr 0.50
                overall_p95_ms = Get-Percentile $allArr 0.95
                overall_max_ms = Get-Percentile $allArr 1.00
                per_query = $perQuery
            }
        }

        return [ordered]@{
            wall_launch_to_metadata_ready_ms = $wallMetaReadyMs
            renderer_layout_ready_ms = $readyObj.renderer_layout_ready_ms
            renderer_metadata_ready_ms = $readyObj.renderer_metadata_ready_ms
            indexed_md_files = $readyObj.md_files
            resolved_links_files = $readyObj.resolved_links_files
            window_title = $readyObj.title
            search = $searchRes
        }
    } finally {
        if ($null -ne $ws) { $ws.Dispose() }
        [void](Stop-ObsidianIsolated -RootPid $p.Id -UserDataDir $UserDataDir -MainHwnd ([IntPtr]::Zero))
        Start-Sleep -Milliseconds 600
    }
}

# ==============================================================================
# MAIN BENCHMARK EXECUTION
# ==============================================================================
$benchRoot = Join-Path $env:TEMP ("weftleaf-vs-obsidian-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Force -Path $benchRoot | Out-Null

# Record existing user processes so we can assert zero interference at the end
$userObsPidsBefore = @(Get-Process -Name "Obsidian" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id | Sort-Object)

try {
    Write-Host "=== [0/5] Collecting system & binary metadata ==="
    $os = Get-CimInstance Win32_OperatingSystem
    $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
    $gpus = @(Get-CimInstance Win32_VideoController | Select-Object Name, DriverVersion)

    $wlDesktopSize = (Get-Item $desktopExe).Length
    $wlDaemonSize  = (Get-Item $daemonExe).Length
    $wlCliSize     = (Get-Item $cliExe).Length
    $obsDirBytes   = Get-DirectorySizeBytes -Path $obsInstallDir
    $obsExeBytes   = (Get-Item $ObsidianExe).Length
    $obsAsarBytes  = if ($null -ne $latestUserAsar) { $latestUserAsar.Length } else { 0 }

    $staticFootprint = [ordered]@{
        weftleaf = [ordered]@{
            weftleaf_exe_mib = [math]::Round($wlDesktopSize / 1MB, 2)
            weftleafd_exe_mib = [math]::Round($wlDaemonSize / 1MB, 2)
            weftleaf_cli_exe_mib = [math]::Round($wlCliSize / 1MB, 2)
            total_binaries_mib = [math]::Round(($wlDesktopSize + $wlDaemonSize + $wlCliSize) / 1MB, 2)
        }
        obsidian = [ordered]@{
            installer_version = (Get-Item $ObsidianExe).VersionInfo.ProductVersion
            app_asar_name = if ($null -ne $latestUserAsar) { $latestUserAsar.Name } else { "bundled" }
            app_asar_mib = [math]::Round($obsAsarBytes / 1MB, 2)
            obsidian_exe_mib = [math]::Round($obsExeBytes / 1MB, 2)
            install_dir_total_mib = [math]::Round($obsDirBytes / 1MB, 2)
            total_with_user_asar_mib = [math]::Round(($obsDirBytes + $obsAsarBytes) / 1MB, 2)
        }
    }

    Write-Host "=== [1/5] Generating identical test corpora (V0 / V1 / V2) ==="
    $v0Src = Join-Path (Get-Location) "fixtures\demo-vault"
    $v0Wl  = Join-Path $benchRoot "v0-wl-vault"
    $v0Obs = Join-Path $benchRoot "v0-obs-vault"
    $v0Meta = Copy-VaultPair -SourceDir $v0Src -WeftleafDir $v0Wl -ObsidianDir $v0Obs
    Write-Host ("  V0 ready: {0} md ({1} MiB) sha256={2}" -f $v0Meta.md_file_count, $v0Meta.md_total_mib, $v0Meta.manifest_sha256.Substring(0,12))

    $v1Src = Join-Path $benchRoot "v1-src"
    $v1Wl  = Join-Path $benchRoot "v1-wl-vault"
    $v1Obs = Join-Path $benchRoot "v1-obs-vault"
    $null = New-SyntheticVault -RootDir $v1Src -FileCount $V1Count -RngSeed $Seed -Include64KActive $true
    $v1Meta = Copy-VaultPair -SourceDir $v1Src -WeftleafDir $v1Wl -ObsidianDir $v1Obs
    Write-Host ("  V1 ready: {0} md ({1} MiB) sha256={2}" -f $v1Meta.md_file_count, $v1Meta.md_total_mib, $v1Meta.manifest_sha256.Substring(0,12))

    $v2Src = Join-Path $benchRoot "v2-src"
    $v2Wl  = Join-Path $benchRoot "v2-wl-vault"
    $v2Obs = Join-Path $benchRoot "v2-obs-vault"
    $null = New-SyntheticVault -RootDir $v2Src -FileCount $V2Count -RngSeed ($Seed + 1) -Include64KActive $false
    $v2Meta = Copy-VaultPair -SourceDir $v2Src -WeftleafDir $v2Wl -ObsidianDir $v2Obs
    Write-Host ("  V2 ready: {0} md ({1} MiB) sha256={2}" -f $v2Meta.md_file_count, $v2Meta.md_total_mib, $v2Meta.manifest_sha256.Substring(0,12))

    # --- V0 Benchmarks ---
    Write-Host "=== [2/5] Benchmarking V0 (demo-vault, small baseline) ==="
    $v0WlProf = Join-Path $benchRoot "v0-wl-prof"
    $v0ObsUd  = Join-Path $benchRoot "v0-obs-ud"
    $v0ObsCdp = Join-Path $benchRoot "v0-obs-cdp"
    $v0WlIndex = Measure-WeftleafIndexAndSearch -Label "V0" -VaultDir $v0Wl -ProfileDir $v0WlProf -Iterations 0
    $v0WlRun   = Measure-WeftleafRuntime -Label "V0" -VaultDir $v0Wl -ProfileDir $v0WlProf -ActiveFile "欢迎使用笺织.md" -ViewMode "source" -WarmRuns $WarmStartupRuns -MeasureCold $true
    $v0ObsRun  = Measure-ObsidianRuntimeClean -Label "V0" -VaultDir $v0Obs -UserDataDir $v0ObsUd -ActiveFile "欢迎使用笺织.md" -WarmRuns $WarmStartupRuns -ColdSettleSeconds 6
    $v0ObsMeta = Measure-ObsidianColdIndexAndSearch -Label "V0" -VaultDir $v0Obs -UserDataDir $v0ObsCdp -CdpPort 19310 -ExpectedMdFiles $v0Meta.md_file_count -WarmIterations 0
    Write-Host ("  V0 done: WL warm={0}ms RAM={1}MiB | OBS warm={2}ms RAM={3}MiB" -f `
        $v0WlRun.warm_first_visible_window_median_ms, $v0WlRun.steady_state.combined_private_bytes_mib, `
        $v0ObsRun.warm_first_visible_window_median_ms, $v0ObsRun.steady_state.combined_private_bytes_mib)

    # --- V1 Benchmarks ---
    Write-Host "=== [3/5] Benchmarking V1 ($V1Count notes, ~15.75 MiB + 64 KiB active doc) ==="
    $v1WlProf = Join-Path $benchRoot "v1-wl-prof"
    $v1ObsUd  = Join-Path $benchRoot "v1-obs-ud"
    $v1ObsCdp = Join-Path $benchRoot "v1-obs-cdp"
    $v1WlIndex  = Measure-WeftleafIndexAndSearch -Label "V1" -VaultDir $v1Wl -ProfileDir $v1WlProf -Iterations $WeftleafQueryIterations
    $v1WlRun    = Measure-WeftleafRuntime -Label "V1-source" -VaultDir $v1Wl -ProfileDir $v1WlProf -ActiveFile "active-64k.md" -ViewMode "source" -WarmRuns $WarmStartupRuns -MeasureCold $true
    $v1WlPreview = Measure-WeftleafRuntime -Label "V1-preview" -VaultDir $v1Wl -ProfileDir $v1WlProf -ActiveFile "active-64k.md" -ViewMode "preview" -WarmRuns 2 -MeasureCold $false
    $v1ObsRun   = Measure-ObsidianRuntimeClean -Label "V1" -VaultDir $v1Obs -UserDataDir $v1ObsUd -ActiveFile "active-64k.md" -WarmRuns $WarmStartupRuns -ColdSettleSeconds 10
    $v1ObsIndex = Measure-ObsidianColdIndexAndSearch -Label "V1" -VaultDir $v1Obs -UserDataDir $v1ObsCdp -CdpPort 19311 -ExpectedMdFiles $v1Meta.md_file_count -WarmIterations $ObsidianV1QueryIterations
    Write-Host ("  V1 done: WL warm={0}ms RAM={1}MiB SearchP50={2}ms | OBS warm={3}ms RAM={4}MiB SearchP50={5}ms" -f `
        $v1WlRun.warm_first_visible_window_median_ms, $v1WlRun.steady_state.combined_private_bytes_mib, $v1WlIndex.search.overall_p50_ms, `
        $v1ObsRun.warm_first_visible_window_median_ms, $v1ObsRun.steady_state.combined_private_bytes_mib, $v1ObsIndex.search.overall_p50_ms)

    # --- V2 Benchmarks ---
    Write-Host "=== [4/5] Benchmarking V2 ($V2Count notes, ~78.69 MiB) ==="
    $v2WlProf = Join-Path $benchRoot "v2-wl-prof"
    $v2ObsUd  = Join-Path $benchRoot "v2-obs-ud"
    $v2ObsCdp = Join-Path $benchRoot "v2-obs-cdp"
    $v2WlIndex  = Measure-WeftleafIndexAndSearch -Label "V2" -VaultDir $v2Wl -ProfileDir $v2WlProf -Iterations $WeftleafQueryIterations
    $v2WlRun    = Measure-WeftleafRuntime -Label "V2" -VaultDir $v2Wl -ProfileDir $v2WlProf -ActiveFile "notes/note_00001.md" -ViewMode "source" -WarmRuns $WarmStartupRuns -MeasureCold $false -WaitSteadySecs 10
    $v2ObsRun   = Measure-ObsidianRuntimeClean -Label "V2" -VaultDir $v2Obs -UserDataDir $v2ObsUd -ActiveFile "notes/note_00001.md" -WarmRuns $WarmStartupRuns -ColdSettleSeconds 25 -WaitSteadySecs 10
    $v2ObsIndex = Measure-ObsidianColdIndexAndSearch -Label "V2" -VaultDir $v2Obs -UserDataDir $v2ObsCdp -CdpPort 19312 -ExpectedMdFiles $v2Meta.md_file_count -WarmIterations $ObsidianV2QueryIterations
    Write-Host ("  V2 done: WL warm={0}ms RAM={1}MiB SearchP50={2}ms | OBS warm={3}ms RAM={4}MiB SearchP50={5}ms" -f `
        $v2WlRun.warm_first_visible_window_median_ms, $v2WlRun.steady_state.combined_private_bytes_mib, $v2WlIndex.search.overall_p50_ms, `
        $v2ObsRun.warm_first_visible_window_median_ms, $v2ObsRun.steady_state.combined_private_bytes_mib, $v2ObsIndex.search.overall_p50_ms)

    Write-Host "=== [5/5] Writing structured report JSON ==="
    $userObsPidsAfter = @(Get-Process -Name "Obsidian" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id | Sort-Object)
    $gitCommit = (git rev-parse --short HEAD 2>$null)

    $report = [ordered]@{
        script_version = "compare-obsidian-v1"
        measured_at_utc = [DateTime]::UtcNow.ToString("o")
        git_commit = $gitCommit
        environment = [ordered]@{
            os = "$($os.Caption) $($os.Version) Build $($os.BuildNumber)"
            cpu = "$($cpu.Name) ($($cpu.NumberOfCores)C/$($cpu.NumberOfLogicalProcessors)T)"
            ram_gib = [math]::Round($os.TotalVisibleMemorySize / 1MB, 2)
            gpus = $gpus
            rustc = (& rustc --version)
        }
        isolation_check = [ordered]@{
            user_obsidian_pids_before = $userObsPidsBefore
            user_obsidian_pids_after = $userObsPidsAfter
            user_obsidian_untouched = (($userObsPidsBefore -join ",") -eq ($userObsPidsAfter -join ","))
        }
        static_footprint = $staticFootprint
        datasets = [ordered]@{
            V0 = $v0Meta
            V1 = $v1Meta
            V2 = $v2Meta
        }
        results = [ordered]@{
            V0 = [ordered]@{
                weftleaf = [ordered]@{ index = $v0WlIndex; runtime = $v0WlRun }
                obsidian = [ordered]@{ cold_meta = $v0ObsMeta; runtime = $v0ObsRun }
            }
            V1 = [ordered]@{
                weftleaf = [ordered]@{ index = $v1WlIndex; runtime_source = $v1WlRun; runtime_preview = $v1WlPreview }
                obsidian = [ordered]@{ index_and_search = $v1ObsIndex; runtime = $v1ObsRun }
            }
            V2 = [ordered]@{
                weftleaf = [ordered]@{ index = $v2WlIndex; runtime = $v2WlRun }
                obsidian = [ordered]@{ index_and_search = $v2ObsIndex; runtime = $v2ObsRun }
            }
        }
    }

    $json = $report | ConvertTo-Json -Depth 12
    if ($OutJson) {
        $dir = Split-Path -Parent $OutJson
        if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
        Set-Content -Path $OutJson -Value $json -Encoding UTF8
    }
    Write-Output "BENCHMARK_COMPLETE OutJson=$OutJson"
} finally {
    # Final safety sweep: terminate any leftover Obsidian process bound to $benchRoot
    Get-CimInstance Win32_Process -Filter "Name='Obsidian.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine.ToLowerInvariant().Contains($benchRoot.ToLowerInvariant()) } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Start-Sleep -Milliseconds 400
    Remove-Item -Recurse -Force $benchRoot -ErrorAction SilentlyContinue
}
