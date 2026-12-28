# 发布前黑盒检查。只启动给定的发行版，不调用内部接口，不操作现有实例。
# 用法：pwsh -NoProfile -File scripts/test-release-negative.ps1 [-Exe ...]
# 建议在空闲的 Windows 虚拟机运行。测试会创建窗口，并强制退出自己的一个实例。
param([string]$Exe = "$PSScriptRoot/../target/release/TaskManagerLite.exe")

$ErrorActionPreference = 'Stop'
$binary = (Resolve-Path -LiteralPath $Exe).Path
$id = 'tml-bb-' + [guid]::NewGuid().ToString('N')
$temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$root = Join-Path $temp $id
New-Item -ItemType Directory -Path $root | Out-Null
$started = [Collections.Generic.List[Diagnostics.Process]]::new()
$failures = [Collections.Generic.List[string]]::new()
$baseline = '{"page":1,"interval_index":2,"view":"tree","theme":"dark","run_history":["bb-only"],"future":{"marker":123}}'

function Test-Scenario([string]$label, [scriptblock]$body) {
    $dir = Join-Path $root $label
    $config = Join-Path $dir 'settings.json'
    $env:TML_SETTINGS_DIR = $dir
    $env:TML_LOG_DIR = Join-Path $root "logs-$label"
    $env:TML_INSTANCE_ID = [guid]::NewGuid().ToString('N')
    New-Item -ItemType Directory -Path $dir | Out-Null
    try {
        & $body
        "通过 $label"
    } catch {
        $failures.Add($label)
        "失败 $label  $($_.Exception.Message)"
    } finally {
        foreach ($p in $started) {
            if (!$p.HasExited) { $p.Kill(); $p.WaitForExit() }
            $p.Dispose()
        }
        $started.Clear()
    }
}

function Start-Candidate {
    $p = Start-Process -FilePath $binary -PassThru
    $started.Add($p)
    $p
}

function Wait-Candidate($p) {
    $deadline = [DateTime]::UtcNow.AddSeconds(12)
    do {
        Start-Sleep -Milliseconds 100
        $p.Refresh()
        if ($p.HasExited) { throw "启动时提前退出，退出码 $($p.ExitCode)" }
        if ($p.MainWindowHandle -ne [IntPtr]::Zero -and $p.Responding) {
            Start-Sleep -Milliseconds 550
            $p.Refresh()
            if (!$p.HasExited -and $p.Responding -and $p.MainWindowHandle -ne [IntPtr]::Zero) { return }
        }
    } while ([DateTime]::UtcNow -lt $deadline)
    throw '未出现可响应的主窗口'
}

function Close-Candidate($p) {
    if (!$p.CloseMainWindow() -or !$p.WaitForExit(8000)) { throw '关闭主窗口后未正常退出' }
    if ($p.ExitCode -ne 0) { throw "退出码 $($p.ExitCode)" }
}

function Invoke-RoundTrip {
    $p = Start-Candidate
    Wait-Candidate $p
    Close-Candidate $p
}

function Read-Settings {
    $s = [IO.File]::ReadAllText($config) | ConvertFrom-Json
    if ($null -eq $s.page -or $null -eq $s.window.width -or $null -eq $s.interval_index) {
        throw '未写回完整设置'
    }
    $s
}

function Assert-Baseline {
    $s = Read-Settings
    if ($s.page -ne 1 -or $s.interval_index -ne 2 -or $s.view -ne 'tree' -or
        $s.theme -ne 'dark' -or $s.run_history.Count -ne 1 -or $s.run_history[0] -ne 'bb-only' -or
        $s.future.marker -ne 123) {
        throw "有效设置丢失，页面 $($s.page)，间隔 $($s.interval_index)，视图 $($s.view)，历史条数 $(@($s.run_history).Count)"
    }
}

$saved = @{}
foreach ($name in 'TML_INSTANCE_ID','TML_SETTINGS_DIR','TML_LOG_DIR') {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}
try {
    Test-Scenario '正常往返对照' {
        [IO.File]::WriteAllText($config, $baseline)
        Invoke-RoundTrip
        Assert-Baseline
    }
    foreach ($case in '空文件','截断','错误编码','错误根类型') {
        Test-Scenario $case {
            switch ($case) {
                '空文件' { [IO.File]::WriteAllText($config, '') }
                '截断' { [IO.File]::WriteAllText($config, '{"page":1, "window":') }
                '错误编码' { [IO.File]::WriteAllBytes($config, [byte[]](255,254,123,0,125,0)) }
                '错误根类型' { [IO.File]::WriteAllText($config, '[1,2,3]') }
            }
            Invoke-RoundTrip
            $s = Read-Settings
            if ($s.page -ne 0 -or $s.interval_index -ne 1) { throw '未恢复默认值' }
        }
    }
    Test-Scenario '页面与窗口越界' {
        [IO.File]::WriteAllText($config, '{"page":99,"interval_index":99,"window":{"x":-30000,"y":-30000,"width":0,"height":-1}}')
        Invoke-RoundTrip
        $s = Read-Settings
        if ($s.page -ne 0 -or $s.interval_index -notin 0,1,2,3 -or $s.window.width -lt 760 -or
            $s.window.height -lt 480 -or $s.window.x -eq -30000 -or $s.window.y -eq -30000) {
            throw '写回的位置、大小或枚举仍越界'
        }
    }
    Test-Scenario '设置同名目录' {
        New-Item -ItemType Directory -Path $config | Out-Null
        $marker = Join-Path $config 'marker'
        [IO.File]::WriteAllText($marker, 'unchanged')
        Invoke-RoundTrip
        if ([IO.File]::ReadAllText($marker) -ne 'unchanged') { throw '已有目录内容被破坏' }
    }
    Test-Scenario '原设置只读' {
        [IO.File]::WriteAllText($config, $baseline)
        [IO.File]::SetAttributes($config, [IO.FileAttributes]::ReadOnly)
        try {
            Invoke-RoundTrip
            if ([IO.File]::ReadAllText($config) -cne $baseline) { throw '覆盖了只读设置' }
        } finally { [IO.File]::SetAttributes($config, [IO.FileAttributes]::Normal) }
        Invoke-RoundTrip
        Assert-Baseline
    }
    Test-Scenario '关闭时写入被阻止' {
        [IO.File]::WriteAllText($config, $baseline)
        $p = Start-Candidate
        Wait-Candidate $p
        $before = [IO.File]::ReadAllText($config)
        $lock = [IO.File]::Open($config, 'Open', 'Read', 'Read')
        try { Close-Candidate $p } finally { $lock.Dispose() }
        if ([IO.File]::ReadAllText($config) -cne $before) { throw '写入失败时原文件损坏' }
        Invoke-RoundTrip
        Assert-Baseline
    }
    Test-Scenario '启动时短暂独占' {
        [IO.File]::WriteAllText($config, $baseline)
        # 先让应用亲自写一份有效设置，排除手工构造的文件格式有误。
        Invoke-RoundTrip
        Assert-Baseline
        $lock = [IO.File]::Open($config, 'Open', 'ReadWrite', 'None')
        try {
            $p = Start-Candidate
            Wait-Candidate $p
        } finally { $lock.Dispose() }
        Close-Candidate $p
        Assert-Baseline
    }
    Test-Scenario '设置日志脱敏' {
        [IO.File]::WriteAllText($config, $baseline)
        Invoke-RoundTrip
        Assert-Baseline
        $logs = @(Get-ChildItem -LiteralPath $env:TML_LOG_DIR -Filter '*.log' -File)
        if ($logs.Count -ne 1) { throw "单次启动产生了 $($logs.Count) 份日志" }
        $content = [IO.File]::ReadAllText($logs[0].FullName)
        if ($content.Contains($dir)) { throw '日志含完整设置目录' }
        if ($content.Contains('bb-only')) { throw '日志含运行历史原文' }
    }
    Test-Scenario '运行期间设置文件被占用' {
        [IO.File]::WriteAllText($config, $baseline)
        $lock = [IO.File]::Open($config, 'Open', 'ReadWrite', 'None')
        try { Invoke-RoundTrip } finally { $lock.Dispose() }
        if ([IO.File]::ReadAllText($config) -cne $baseline) {
            throw '文件仍被占用时改变了原内容'
        }
        Invoke-RoundTrip
        Assert-Baseline
    }
    Test-Scenario '并发冷启动与强退重开' {
        [IO.File]::WriteAllText($config, $baseline)
        1..8 | ForEach-Object { [void](Start-Candidate) }
        $deadline = [DateTime]::UtcNow.AddSeconds(12)
        do {
            Start-Sleep -Milliseconds 200
            $live = @($started | Where-Object { !$_.HasExited })
        } while ($live.Count -gt 1 -and [DateTime]::UtcNow -lt $deadline)
        if ($live.Count -ne 1) { throw "并发启动后存活 $($live.Count) 个实例" }
        Wait-Candidate $live[0]
        if (@($started | Where-Object { $_.HasExited -and $_.ExitCode -ne 0 }).Count) {
            throw '重复实例异常退出'
        }
        $live[0].Kill()
        $live[0].WaitForExit()
        Invoke-RoundTrip
        Assert-Baseline
    }
} finally {
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process') }
    $resolved = (Resolve-Path -LiteralPath $root).Path
    if ($resolved -ne (Join-Path $temp $id)) { throw '临时目录校验失败' }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
if ($failures.Count) { "失败 $($failures.Count) 项"; exit 1 }
'全部通过'
