<#
.SYNOPSIS
    Reproducible S2 dataset generator (fixed seed) and Release benchmark suite for Weftleaf:
    - Generates V1 (2,000 Markdown files, ~16 MiB) and V2 (10,000 Markdown files, ~80 MiB)
    - Measures cold index build time & index.sqlite disk footprint
    - Measures warm-IPC end-to-end FTS5 + CJK/symbol lexical search latency (P50 / P95 / Max)
      across a fixed 8-query suite x 20 iterations (160 queries per dataset)
    - Measures real Release GUI + Daemon + GPU memory & startup on indexed V1
#>
[CmdletBinding()]
param(
    [string]$BinDir = (Join-Path (Get-Location) "target\release"),
    [int]$Seed = 20261203,
    [int]$V1Count = 2000,
    [int]$V2Count = 10000,
    [int]$QueryIterations = 20,
    [string]$OutJson = "docs\verification\s2-benchmark.json"
)

$ErrorActionPreference = "Stop"

$desktopExe = Join-Path $BinDir "weftleaf.exe"
$daemonExe  = Join-Path $BinDir "weftleafd.exe"
$cliExe     = Join-Path $BinDir "weftleaf-cli.exe"
foreach ($f in @($desktopExe, $daemonExe, $cliExe)) {
    if (-not (Test-Path $f)) {
        throw "Required Release binary missing: $f (run `cargo build --workspace --release --locked` first)"
    }
}

Add-Type @"
using System;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;

public class WeftleafBenchHelper {
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
    [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);

    public static string SendFrame(NamedPipeClientStream pipe, string jsonPayload) {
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

    $totalBytes = [int64]0
    $maxBytes = [int64]0
    $manifestBuilder = New-Object System.Text.StringBuilder

    for ($i = 0; $i -lt $FileCount; $i++) {
        $folder = $folders[$i % $folders.Count]
        # Intentionally include duplicate filenames across folders for ambiguity testing.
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

        # Target ~8 KiB average per note (~16 MiB for V1=2000, ~80 MiB for V2=10000); ~64 KiB for active doc.
        $repeats = if ($i -eq 0 -and $Include64KActive) { 192 } else { 24 }
        $baseTpl = ($i * 3) % $proseTemplates.Count
        for ($r = 0; $r -lt $repeats; $r++) {
            # Rotate through 4 templates per note so vocabulary distributes realistically across the vault.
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

        $content = $sb.ToString()
        $fullPath = Join-Path $RootDir ($rel -replace '/', '\')
        [System.IO.File]::WriteAllText($fullPath, $content, $utf8NoBom)
        $len = (Get-Item $fullPath).Length
        $totalBytes += $len
        if ($len -gt $maxBytes) { $maxBytes = $len }
        [void]$manifestBuilder.AppendLine("${rel}:${len}")
    }

    $sha = [System.Security.Cryptography.SHA256]::Create()
    $hashBytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($manifestBuilder.ToString()))
    $manifestSha = ([System.BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant()

    return [ordered]@{
        file_count = $FileCount
        total_bytes = $totalBytes
        total_mib = [math]::Round($totalBytes / 1MB, 2)
        max_file_bytes = $maxBytes
        manifest_sha256 = $manifestSha
        seed = $RngSeed
    }
}

function Get-Percentile {
    param([double[]]$Sorted, [double]$P)
    if ($Sorted.Count -eq 0) { return 0.0 }
    $idx = [int][Math]::Ceiling($P * $Sorted.Count) - 1
    $idx = [Math]::Max(0, [Math]::Min($Sorted.Count - 1, $idx))
    return [math]::Round($Sorted[$idx], 2)
}

function Measure-DatasetBench {
    param([string]$Label, [string]$VaultDir, [string]$ProfileDir, [int]$Iterations)

    New-Item -ItemType Directory -Force -Path $ProfileDir | Out-Null
    $daemon = Start-Process -FilePath $daemonExe -ArgumentList @("--profile-dir", $ProfileDir, "--idle-timeout-secs", "120") -PassThru -WindowStyle Hidden
    $liveDaemonPid = $daemon.Id
    Start-Sleep -Milliseconds 300
    try {
        # Wait for daemon to accept CLI diagnostics/status
        $diag = $null
        for ($k = 0; $k -lt 60; $k++) {
            try {
                $raw = & $cliExe --profile-dir $ProfileDir diagnostics --json 2>$null
                if ($LASTEXITCODE -eq 0 -and $raw) {
                    $diag = $raw | ConvertFrom-Json
                    if ($diag.daemon_connected) {
                        if ($diag.daemon_status -and $diag.daemon_status.pid) {
                            $liveDaemonPid = [int]$diag.daemon_status.pid
                        }
                        break
                    }
                }
            } catch {}
            Start-Sleep -Milliseconds 100
        }
        if ($null -eq $diag -or -not $diag.daemon_connected) {
            throw "Failed to connect to Release weftleafd for $Label"
        }

        # Cold full rebuild via CLI
        $rebuildRaw = & $cliExe --profile-dir $ProfileDir index rebuild --vault $VaultDir --json
        if ($LASTEXITCODE -ne 0) { throw "CLI index rebuild failed for $Label" }
        $rebuild = $rebuildRaw | ConvertFrom-Json
        $vaultId = $rebuild.vault_id

        $indexDbPath = Join-Path $ProfileDir "index.sqlite"
        $walPath     = Join-Path $ProfileDir "index.sqlite-wal"
        $indexSizeBytes = (Get-Item $indexDbPath).Length
        if (Test-Path $walPath) { $indexSizeBytes += (Get-Item $walPath).Length }

        # Connect one persistent Named Pipe client for realistic warm-IPC search benchmark
        $pipeShort = $diag.pipe_name -replace '^\\\\\.\\pipe\\', ''
        $pipe = New-Object System.IO.Pipes.NamedPipeClientStream(".", $pipeShort, [System.IO.Pipes.PipeDirection]::InOut)
        $pipe.Connect(5000)

        try {
            $hsReq = @{
                protocol_version = 1
                request_id = [guid]::NewGuid().ToString()
                payload = @{
                    kind = "handshake_request"
                    body = @{ client_kind = "cli"; client_version = "0.1.0-bench" }
                }
            } | ConvertTo-Json -Depth 6 -Compress
            [void][WeftleafBenchHelper]::SendFrame($pipe, $hsReq)

            $queries = @(
                @{ name = "cjk_1char"; query = "笺"; tag = $null },
                @{ name = "cjk_2char"; query = "索引"; tag = $null },
                @{ name = "cjk_phrase"; query = "本地笔记架构"; tag = $null },
                @{ name = "english"; query = "Weftleaf"; tag = $null },
                @{ name = "snake_case"; query = "get_project_context"; tag = $null },
                @{ name = "pascal_case"; query = "SourceRevision"; tag = $null },
                @{ name = "symbol_cpp"; query = "C++"; tag = $null },
                @{ name = "tag_filtered"; query = "反链"; tag = "架构" }
            )

            # Warmup 1 pass
            foreach ($q in $queries) {
                $body = @{ vault_id = $vaultId; query = $q.query; limit = 20 }
                if ($q.tag) { $body["tag_filter"] = $q.tag }
                $reqJson = @{
                    protocol_version = 1
                    request_id = [guid]::NewGuid().ToString()
                    payload = @{ kind = "request"; body = @{ op = "search_notes"; data = $body } }
                } | ConvertTo-Json -Depth 6 -Compress
                [void][WeftleafBenchHelper]::SendFrame($pipe, $reqJson)
            }

            $allLatencies = New-Object System.Collections.Generic.List[double]
            $perQuery = [ordered]@{}

            foreach ($q in $queries) {
                $qTimes = New-Object System.Collections.Generic.List[double]
                $lastHits = 0
                for ($iter = 0; $iter -lt $Iterations; $iter++) {
                    $body = @{ vault_id = $vaultId; query = $q.query; limit = 20 }
                    if ($q.tag) { $body["tag_filter"] = $q.tag }
                    $reqJson = @{
                        protocol_version = 1
                        request_id = [guid]::NewGuid().ToString()
                        payload = @{ kind = "request"; body = @{ op = "search_notes"; data = $body } }
                    } | ConvertTo-Json -Depth 6 -Compress

                    $sw = [System.Diagnostics.Stopwatch]::StartNew()
                    $respRaw = [WeftleafBenchHelper]::SendFrame($pipe, $reqJson)
                    $sw.Stop()

                    $ms = $sw.Elapsed.TotalMilliseconds
                    $qTimes.Add($ms)
                    $allLatencies.Add($ms)
                    if ($iter -eq 0) {
                        $respObj = $respRaw | ConvertFrom-Json
                        $lastHits = $respObj.payload.body.data.total_hits
                    }
                }
                $sortedQ = $qTimes.ToArray() | Sort-Object
                $perQuery[$q.name] = [ordered]@{
                    query = $q.query
                    tag_filter = $q.tag
                    total_hits = $lastHits
                    p50_ms = Get-Percentile $sortedQ 0.50
                    p95_ms = Get-Percentile $sortedQ 0.95
                    max_ms = [math]::Round($sortedQ[$sortedQ.Count - 1], 2)
                }
            }

            $sortedAll = $allLatencies.ToArray() | Sort-Object
            $daemonProc = Get-Process -Id $liveDaemonPid
            return [ordered]@{
                dataset = $Label
                vault_id = $vaultId
                rebuild_elapsed_ms = $rebuild.elapsed_ms
                indexed_files = $rebuild.indexed_files
                total_chunks = $rebuild.total_chunks
                total_links = $rebuild.total_links
                total_tags = $rebuild.total_tags
                index_sqlite_mib = [math]::Round($indexSizeBytes / 1MB, 2)
                daemon_private_bytes_mib = [math]::Round($daemonProc.PrivateMemorySize64 / 1MB, 2)
                daemon_working_set_mib = [math]::Round($daemonProc.WorkingSet64 / 1MB, 2)
                search_samples = $allLatencies.Count
                search_overall_p50_ms = Get-Percentile $sortedAll 0.50
                search_overall_p95_ms = Get-Percentile $sortedAll 0.95
                search_overall_max_ms = [math]::Round($sortedAll[$sortedAll.Count - 1], 2)
                per_query = $perQuery
            }
        } finally {
            $pipe.Dispose()
        }
    } finally {
        foreach ($pidToStop in @($liveDaemonPid, $daemon.Id) | Select-Object -Unique) {
            Stop-Process -Id $pidToStop -Force -ErrorAction SilentlyContinue
        }
        Start-Sleep -Milliseconds 250
    }
}

$benchRoot = Join-Path $env:TEMP ("weftleaf-s2-bench-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Force -Path $benchRoot | Out-Null

try {
    $v1Vault   = Join-Path $benchRoot "v1-vault"
    $v1Profile = Join-Path $benchRoot "v1-profile"
    $v2Vault   = Join-Path $benchRoot "v2-vault"
    $v2Profile = Join-Path $benchRoot "v2-profile"

    Write-Host "Generating V1 ($V1Count notes, seed=$Seed)..."
    $v1Meta = New-SyntheticVault -RootDir $v1Vault -FileCount $V1Count -RngSeed $Seed -Include64KActive $true
    Write-Host "Running V1 index & search benchmark..."
    $v1Bench = Measure-DatasetBench -Label "V1" -VaultDir $v1Vault -ProfileDir $v1Profile -Iterations $QueryIterations

    Write-Host "Generating V2 ($V2Count notes, seed=$Seed)..."
    $v2Meta = New-SyntheticVault -RootDir $v2Vault -FileCount $V2Count -RngSeed ($Seed + 1) -Include64KActive $false
    Write-Host "Running V2 index & search benchmark..."
    $v2Bench = Measure-DatasetBench -Label "V2" -VaultDir $v2Vault -ProfileDir $v2Profile -Iterations $QueryIterations

    # Measure Release GUI + Daemon + GPU footprint on already-indexed V1 (hot file cache / warm index)
    Write-Host "Measuring Release GUI + Daemon + GPU steady-state on indexed V1..."
    $swGui = [System.Diagnostics.Stopwatch]::StartNew()
    $gui = Start-Process -FilePath $desktopExe -ArgumentList @("--profile-dir", $v1Profile, "--vault", $v1Vault) -PassThru
    $mainHwnd = [IntPtr]::Zero
    $guiFirstWindowMs = $null
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($gui.HasExited) { throw "weftleaf.exe exited early with code $($gui.ExitCode)" }
        $targetPid = [uint32]$gui.Id
        [WeftleafBenchHelper]::EnumWindows({
            param($hWnd, $lParam)
            $wpid = [uint32]0
            [WeftleafBenchHelper]::GetWindowThreadProcessId($hWnd, [ref]$wpid) | Out-Null
            if ($wpid -eq $targetPid -and [WeftleafBenchHelper]::IsWindowVisible($hWnd)) {
                $tb = New-Object System.Text.StringBuilder 256
                [WeftleafBenchHelper]::GetWindowText($hWnd, $tb, 256) | Out-Null
                if ($tb.ToString() -like "*Weftleaf*") {
                    $script:mainHwnd = $hWnd
                    return $false
                }
            }
            return $true
        }, [IntPtr]::Zero) | Out-Null
        if ($mainHwnd -ne [IntPtr]::Zero) {
            $guiFirstWindowMs = $swGui.ElapsedMilliseconds
            break
        }
        Start-Sleep -Milliseconds 15
    }
    if ($null -eq $guiFirstWindowMs) {
        Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue
        throw "Timed out waiting for visible Weftleaf window on V1"
    }

    Start-Sleep -Seconds 4
    $statusV1 = & $cliExe --profile-dir $v1Profile status --json | ConvertFrom-Json
    $daemonProcV1 = Get-Process -Id $statusV1.pid
    $guiProcV1 = Get-Process -Id $gui.Id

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
        $gpuCounters = [ordered]@{ unavailable_reason = $_.Exception.Message }
    }

    $cpuGui0 = $guiProcV1.TotalProcessorTime.TotalMilliseconds
    $cpuDaemon0 = $daemonProcV1.TotalProcessorTime.TotalMilliseconds
    Start-Sleep -Seconds 5
    $guiProcV1.Refresh()
    $daemonProcV1.Refresh()
    $idleGui5s = [math]::Round(($guiProcV1.TotalProcessorTime.TotalMilliseconds - $cpuGui0), 1)
    $idleDaemon5s = [math]::Round(($daemonProcV1.TotalProcessorTime.TotalMilliseconds - $cpuDaemon0), 1)

    $v1Runtime = [ordered]@{
        first_visible_window_ms = $guiFirstWindowMs
        desktop = [ordered]@{
            private_bytes_mib = [math]::Round($guiProcV1.PrivateMemorySize64 / 1MB, 2)
            working_set_mib   = [math]::Round($guiProcV1.WorkingSet64 / 1MB, 2)
            idle_cpu_5s_ms    = $idleGui5s
        }
        daemon = [ordered]@{
            private_bytes_mib = [math]::Round($daemonProcV1.PrivateMemorySize64 / 1MB, 2)
            working_set_mib   = [math]::Round($daemonProcV1.WorkingSet64 / 1MB, 2)
            idle_cpu_5s_ms    = $idleDaemon5s
        }
        combined_private_bytes_mib = [math]::Round(($guiProcV1.PrivateMemorySize64 + $daemonProcV1.PrivateMemorySize64) / 1MB, 2)
        gpu_memory = $gpuCounters
        daemon_status = $statusV1
    }

    [WeftleafBenchHelper]::PostMessage($mainHwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
    $v1Runtime["gui_clean_exit"] = $gui.WaitForExit(5000)
    if (-not $v1Runtime["gui_clean_exit"]) {
        Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Milliseconds 300
    $daemonProcV1.Refresh()
    $v1Runtime["daemon_only_after_gui_close"] = [ordered]@{
        private_bytes_mib = [math]::Round($daemonProcV1.PrivateMemorySize64 / 1MB, 2)
        working_set_mib   = [math]::Round($daemonProcV1.WorkingSet64 / 1MB, 2)
    }
    Stop-Process -Id $daemonProcV1.Id -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 250

    $gitCommit = (git rev-parse --short HEAD 2>$null)
    $report = [ordered]@{
        script_version = "s2-bench-v1"
        measured_at_utc = [DateTime]::UtcNow.ToString("o")
        git_commit = $gitCommit
        binary_sizes_mib = [ordered]@{
            weftleaf_exe     = [math]::Round(((Get-Item $desktopExe).Length / 1MB), 2)
            weftleafd_exe    = [math]::Round(((Get-Item $daemonExe).Length / 1MB), 2)
            weftleaf_cli_exe = [math]::Round(((Get-Item $cliExe).Length / 1MB), 2)
        }
        datasets = [ordered]@{
            V1 = $v1Meta
            V2 = $v2Meta
        }
        benchmarks = [ordered]@{
            V1 = $v1Bench
            V2 = $v2Bench
        }
        v1_gui_plus_daemon = $v1Runtime
    }

    $json = $report | ConvertTo-Json -Depth 8
    if ($OutJson) {
        $dir = Split-Path -Parent $OutJson
        if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
        Set-Content -Path $OutJson -Value $json -Encoding UTF8
    }
    Write-Output $json
} finally {
    Remove-Item -Recurse -Force $benchRoot -ErrorAction SilentlyContinue
}
