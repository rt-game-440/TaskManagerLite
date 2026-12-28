# 应用内更新端到端测试（ADR 0011）。先用 scripts/build-update-test.ps1 生成测试包；优先在虚拟机里运行。兼容 Windows PowerShell 5.1。
#   - 在 localhost 模拟发布接口与下载，不访问真实网络；
#   - 测试安装包的 AppId、互斥量与真实安装不同；接管登记改写到 HKCU\Software\TaskManagerLite-test\ 下。
# 覆盖：下载并校验、取消、签名无效、安装包损坏、缺少清单或签名、安装包提前退出、完整更新、旧实例不在时中止。
# 用法：powershell -File run.ps1 [-Scope User|Machine] [-Phase All|Install|Test|Update|Uninstall]
#   -Phase Interactive 在登录桌面安装测试旧版，从设置页手动检查、下载、取消、重试并确认安装；自动核对新版并卸载。
#   Machine 的安装与卸载需要管理员。以普通权限运行 -Phase Update 时会弹出 UAC，由人点“是”；加 -ExpectCancel 则点“否”。
param(
    [string]$Bundle = $PSScriptRoot,
    [ValidateSet('User', 'Machine')][string]$Scope = 'User',
    [ValidateSet('All', 'Install', 'Test', 'Update', 'Uninstall', 'Interactive')][string]$Phase = 'All',
    [switch]$ExpectCancel,
    # 只验证功能和重启版本，不运行安装包锁定专项检查。
    [switch]$FunctionalOnly,
    # 等待人工授权的秒数。
    [int]$Wait = 60
)

$ErrorActionPreference = 'Stop'
$info = Get-Content "$Bundle\bundle.json" -Raw | ConvertFrom-Json
if ($info.id -notmatch '^update-[0-9]+$') { throw '无效的测试包编号' }
$tmp = Join-Path ([IO.Path]::GetTempPath()) "tml-$($info.id)"
$downloads = Join-Path $tmp 'downloads'
$appDir = if ($Scope -eq 'Machine') { "$env:ProgramFiles\TaskManagerLite-$($info.id)" } else { "$tmp\app" }
$appExe = "$appDir\TaskManagerLite.exe"
$testKey = "Software\TaskManagerLite-test\$($info.id)"
$uninstall = "$(if ($Scope -eq 'Machine') { 'HKLM' } else { 'HKCU' }):\Software\Microsoft\Windows\CurrentVersion\Uninstall\{F7DFE2D2-EB9C-41F1-8A19-DEE27FD47DC5}-test_is1"
$scopeFlag = if ($Scope -eq 'Machine') { '/ALLUSERS' } else { '/CURRENTUSER' }
$elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$interactive = $Phase -eq 'Interactive'
if ($interactive) {
    if ($Scope -ne 'User' -or $ExpectCancel) { throw '交互验收仅用于按用户安装，不测试 UAC' }
    if ((Test-Path $tmp) -or (Test-Path $uninstall) -or (Test-Path "HKCU:\$testKey")) { throw '测试环境已存在，请先核对旧测试现场' }
    $FunctionalOnly = $true
}
New-Item -ItemType Directory -Force $downloads | Out-Null

$script:failed = 0
function Check($ok, $msg) { if ($ok) { "  通过：$msg" } else { "  失败：$msg"; $script:failed++ } }
function WaitUntil([scriptblock]$cond, $sec) {
    $end = (Get-Date).AddSeconds($sec)
    while ((Get-Date) -lt $end) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    [bool](& $cond)
}
function Installed { (Get-ItemProperty $uninstall -ErrorAction SilentlyContinue).DisplayVersion }
function Debugger { (Get-ItemProperty "HKCU:\$testKey\Taskmgr.exe" -Name Debugger -ErrorAction SilentlyContinue).Debugger }
function Leftovers { Get-ChildItem -LiteralPath $downloads -Directory -Filter 'TaskManagerLite-update-*' }
function AppProcesses { Get-Process TaskManagerLite -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $appExe } }
function Logs($dir) {
    (Get-ChildItem $dir -Filter *.log -ErrorAction SilentlyContinue | Sort-Object Name | ForEach-Object { Get-Content $_.FullName -Encoding UTF8 }) -join "`n"
}

function Install-Old {
    # 勾选“替换系统任务管理器”再撤销登记：更新时 Inno 默认沿用上次的任务，不能把它重新打开。
    New-Item -Force "HKCU:\$testKey\Taskmgr.exe" | Out-Null
    $p = Start-Process "$Bundle\old-setup.exe" -ArgumentList $scopeFlag, '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/DIR=`"$appDir`"", '/TASKS=replacetaskmgr' -PassThru -Wait
    Check ($p.ExitCode -eq 0 -and (Installed) -eq $info.old) "已安装旧版（范围 $Scope）"
    Check ((Get-Item -LiteralPath $appExe).VersionInfo.ProductVersion -eq $info.old) '旧程序文件版本正确'
    Check ([bool](Debugger)) '旧版安装时登记了接管'
    Remove-ItemProperty "HKCU:\$testKey\Taskmgr.exe" -Name Debugger -ErrorAction SilentlyContinue
}

# 启动已安装的旧版并走到指定步骤；返回进程与日志目录。
function Start-Update($scene, $mode) {
    $logs = "$tmp\logs-$scene-$mode"
    if (Test-Path $logs) { Remove-Item $logs -Recurse -Force }
    $env:TML_LOG_DIR = $logs
    $env:TML_UPDATE_URL = "$base/$scene/latest.json"
    $env:TML_UPDATE_BASE = "$base/$scene"
    # 仅让测试进程及其后代使用专属临时目录，绝不扫描用户的其他更新目录。
    $beforeTmp, $beforeTemp = $env:TMP, $env:TEMP
    try {
        $env:TMP = $env:TEMP = $downloads
        $options = @{ FilePath = $appExe; PassThru = $true }
        if ($mode -ne 'interactive') { $options.ArgumentList = @('--update-test', $mode) }
        @{ Process = (Start-Process @options); Logs = $logs }
    } finally {
        $env:TMP = $beforeTmp
        $env:TEMP = $beforeTemp
    }
}

function Test-Download($label, $scene, $mode, $expected) {
    $run = Start-Update $scene $mode
    $exited = $run.Process.WaitForExit(20000)
    if (-not $exited) { $run.Process.Kill() }
    $line = ((Logs $run.Logs) -split "`n" | Where-Object { $_ -match '更新 下载结果=' }) -join ' '
    Check ($exited -and $line -match $expected) "$label（$($line -replace '^\S+ \S+ ', '')）"
    Check (@(Leftovers).Count -eq 0) "$label：不留临时文件"
}

function Test-Failures {
    '== 下载与校验'
    Test-Download '下载并校验' 'ok' 'download' '下载结果=成功'
    Test-Download '取消' 'ok' 'cancel' '原因=已取消'
    Test-Download '签名无效' 'badsig' 'install' '原因=签名无效'
    Test-Download '安装包损坏' 'corrupt' 'install' '原因=安装包损坏'
    Test-Download '缺少签名' 'missing' 'install' '原因=缺少更新文件'
    Test-Download '缺少清单' 'missing-manifest' 'install' '原因=缺少更新文件'
    '== 安装包提前退出'
    $run = Start-Update 'early' 'install'
    Check (WaitUntil { (Logs $run.Logs) -match '未开始安装 原因=安装包提前结束 错误码=Some\(7\)' } 20) '程序得知安装包提前退出'
    Start-Sleep 1
    $run.Process.Refresh()
    Check (-not $run.Process.HasExited) '程序继续运行'
    Stop-Process -Id $run.Process.Id -Force
    $run.Process.WaitForExit()
    # 被强制结束的实例来不及清理。
    Leftovers | Remove-Item -Recurse -Force
    '== 旧实例不在时'
    # 事件名没有对应的实例：安装包应中止，不安装。
    $setup = "$Bundle\www\ok\v$($info.new)\TaskManagerLite-$($info.new)-setup.exe"
    $p = Start-Process $setup -ArgumentList $scopeFlag, '/SILENT', '/NORESTART', '/TMLREADY=Local\TaskManagerLite.UpdateReady.none' -PassThru
    $null = $p.Handle
    Check ($p.WaitForExit(20000) -and $p.ExitCode -ne 0) "安装包中止（退出码 $($p.ExitCode)）"
    Check ((Installed) -eq $info.old) '没有安装新版'
}

# 从启动安装包起持续尝试改写、改名安装包及其目录；登记变成新版之前得手就算失守。
$attack = {
    param($temp, $uninstall, $new, $stop)
    $tries = 0; $broken = @()
    while (-not (Test-Path $stop)) {
        foreach ($dir in [IO.Directory]::GetDirectories($temp, 'TaskManagerLite-update-*')) {
            $file = "$dir\TaskManagerLite-$new-setup.exe"
            $moves = @(
                { $s = [IO.File]::Open($file, 'Open', 'Write', 'ReadWrite, Delete'); $s.Close(); '改写' },
                { [IO.File]::Move($file, "$file.x"); [IO.File]::Move("$file.x", $file); '重命名文件' },
                { [IO.Directory]::Move($dir, "$dir.x"); [IO.Directory]::Move("$dir.x", $dir); '重命名目录' })
            foreach ($m in $moves) {
                $tries++
                $hit = try { & $m } catch { $null }
                if ($hit -and (Get-ItemProperty $uninstall -ErrorAction SilentlyContinue).DisplayVersion -ne $new) { $broken += $hit }
            }
        }
        Start-Sleep -Milliseconds 10
    }
    [pscustomobject]@{ Tries = $tries; Broken = ($broken -join '、') }
}

# 同进程的运行空间，避免另起 PowerShell 进程的启动时间错过安装过程。
function New-Attack($temp, $stop) {
    [PowerShell]::Create().AddScript($attack).AddArgument($temp).AddArgument($uninstall).AddArgument($info.new).AddArgument($stop)
}

function Test-Control($stop) {
    if (Test-Path $stop) { Remove-Item $stop }
    # 对照：同样的手法对没有保护的文件应当全部得手，否则“被拒绝”说明不了问题。
    $dir = "$tmp\control\TaskManagerLite-update-x"
    New-Item -ItemType Directory -Force $dir | Out-Null
    Set-Content "$dir\TaskManagerLite-$($info.new)-setup.exe" ''
    $ps = New-Attack "$tmp\control" $stop
    $running = $ps.BeginInvoke()
    Start-Sleep -Milliseconds 500
    Set-Content $stop ''
    $result = @($ps.EndInvoke($running))[0]
    $ps.Dispose()
    Remove-Item $stop
    Check ($result.Broken -match '改写' -and $result.Broken -match '重命名文件' -and $result.Broken -match '重命名目录') '对照：没有保护的文件能被改写和重命名'
}

function Test-Update {
    '== 完整更新'
    $stop = "$tmp\stop-attack"
    if (-not $FunctionalOnly) { Test-Control $stop }
    if ($interactive) {
        New-Item -ItemType Directory -Force $env:TML_SETTINGS_DIR | Out-Null
        $config = Join-Path $env:TML_SETTINGS_DIR 'settings.json'
        $initial = @{ theme = 'dark'; language = 'zh'; page = 1; resource = 'memory'; interval_index = 2; history_window = '5m'
            window = @{ x = 100; y = 60; width = 1080; height = 800; maximized = $true } }
        [IO.File]::WriteAllText($config, ($initial | ConvertTo-Json))
        '请在设置页检查更新，下载中取消一次，重试后取消安装确认，再点退出并安装。'
        $run = Start-Update 'ok' 'interactive'
    } else {
        $run = Start-Update 'ok' 'install'
    }
    $old = $run.Process.Id
    $startWait = if ($interactive) { 600 } else { 30 }
    $started = WaitUntil { (Logs $run.Logs) -match '更新 启动安装包' } $startWait
    Check $started '下载并校验完成，已启动安装包'
    if ($interactive -and -not $started) { throw '交互验收超时' }
    if (-not $FunctionalOnly) {
        $ps = New-Attack $downloads $stop
        $running = $ps.BeginInvoke()
    }
    if ($ExpectCancel) {
        Check (WaitUntil { (Logs $run.Logs) -match '未开始安装 原因=已取消' } $Wait) '拒绝授权后程序得知已取消'
        Start-Sleep 1
        $run.Process.Refresh()
        Check (-not $run.Process.HasExited -and (Installed) -eq $info.old) '程序继续运行，没有安装'
    } else {
        Check (WaitUntil { (Installed) -eq $info.new } $Wait) '新版已安装'
        Check (WaitUntil { @(AppProcesses | Where-Object { $_.Id -ne $old }).Count -eq 1 } 20) '程序已自动重新打开'
        Check $run.Process.HasExited '旧实例已退出'
        [void](WaitUntil { [regex]::Matches((Logs $run.Logs), '更新测试 程序版本=').Count -eq 2 } 10)
        $log = Logs $run.Logs
        $versions = [regex]::Matches($log, '更新测试 程序版本=(\S+)')
        $reopened = @(AppProcesses | Where-Object { $_.Id -ne $old })
        Check ($versions.Count -eq 2 -and $versions[0].Groups[1].Value -eq $info.old -and
            $versions[1].Groups[1].Value -eq $info.new -and $info.old -ne $info.new -and
            $reopened.Count -eq 1 -and $reopened[0].MainModule.FileVersionInfo.ProductVersion -eq $info.new) "重启进程的程序版本与文件版本均已升级（$($info.old) → $($info.new)）"
        Check ($log -match '安装包就绪，退出' -and $log -match '设置已保存') '旧实例保存设置后退出'
        $starts = [regex]::Matches($log, '启动 渲染器=\S+ 提权=(\w+)')
        Check ($starts.Count -eq 2 -and $starts[1].Groups[1].Value -eq "$elevated") "重新打开后的权限与更新前一致（提权=$elevated）"
        Check (-not (Debugger)) '没有重新打开用户已关闭的接管'
        if ($interactive) {
            Check ($log -match '(?s)更新 下载结果=[^\r\n]*原因=已取消.*更新 下载结果=成功.*更新 启动安装包') '取消下载后重试成功'
            Check ([regex]::Matches($log, '更新 启动安装包').Count -eq 1) '只启动一次安装包'
            Check ([regex]::Matches($log, '设置 Some\(Loaded\)').Count -eq 2) '新旧版本都成功读取测试设置'
            $savedSettings = Get-Content -LiteralPath $config -Encoding UTF8 -Raw | ConvertFrom-Json
            foreach ($field in 'theme','language','page','resource','interval_index','history_window') {
                Check ($savedSettings.$field -eq $initial[$field]) "保留设置 $field"
            }
        }
    }
    if (-not $FunctionalOnly) {
        Set-Content $stop ''
        $result = @($ps.EndInvoke($running))[0]
        $ps.Dispose()
        Check ($result.Tries -gt 0 -and -not $result.Broken) "安装期间替换安装包全部被拒绝（尝试 $($result.Tries) 次 $($result.Broken)）"
    }
    if ($ExpectCancel) {
        Stop-Process -Id $old -Force
        $run.Process.WaitForExit()
        Leftovers | Remove-Item -Recurse -Force
    } else {
        # 重新打开的程序约 5 秒后开始清理。
        Check (WaitUntil { @(Leftovers).Count -eq 0 } 30) '下载的安装包已清理'
        AppProcesses | Stop-Process -Force
    }
}

function Uninstall-All {
    '== 卸载'
    AppProcesses | Stop-Process -Force
    if (Test-Path "$appDir\unins000.exe") {
        Start-Process "$appDir\unins000.exe" -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -Wait
        Check (WaitUntil { -not (Test-Path "$appDir\unins000.exe") -and -not (Installed) } 30) '已卸载'
    }
    foreach ($path in "HKCU:\$testKey", "HKCU:\$testKey-autostart", $tmp) {
        if (Test-Path $path) { Remove-Item $path -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

if ($Phase -ne 'Uninstall' -and @(Leftovers).Count) { throw '测试目录里已有上次运行的残留，请先执行卸载阶段' }
$saved = @{}
foreach ($name in 'TML_INSTANCE_ID','TML_IFEO_TEST_KEY','TML_AUTOSTART_TEST_KEY','TML_SETTINGS_DIR','TML_LOG_DIR','TML_UPDATE_URL','TML_UPDATE_BASE') {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name)
}
$server = $null
try {
    $env:TML_INSTANCE_ID = $info.id
    $env:TML_IFEO_TEST_KEY = "$testKey\Taskmgr.exe"
    $env:TML_AUTOSTART_TEST_KEY = "$testKey-autostart"
    $env:TML_SETTINGS_DIR = "$tmp\settings"
    if ($Phase -in 'All', 'Test', 'Update', 'Interactive') {
        $l = New-Object System.Net.Sockets.TcpListener ([Net.IPAddress]::Loopback), 0
        $l.Start(); $port = $l.LocalEndpoint.Port; $l.Stop()
        $base = "http://localhost:$port"
        $server = Start-Job -ArgumentList $port, "$Bundle\www", $interactive -ScriptBlock {
            param($port, $www, $slow)
            $h = New-Object System.Net.HttpListener
            $h.Prefixes.Add("http://localhost:$port/"); $h.Start()
            while ($true) {
                # 分段等待：一直阻塞在 GetContext 里的作业停不下来。
                $next = $h.GetContextAsync()
                while (-not $next.Wait(200)) { }
                $c = $next.Result
                $f = Join-Path $www ($c.Request.Url.AbsolutePath.TrimStart('/') -replace '/', '\')
                try {
                    if (Test-Path $f -PathType Leaf) {
                        $b = [IO.File]::ReadAllBytes($f); $c.Response.ContentLength64 = $b.Length
                        if ($slow -and $f.EndsWith('.exe')) {
                            # 本机回环下载瞬间完成，交互验收分段发送以便观察进度和取消。
                            for ($i = 0; $i -lt $b.Length; $i += 65536) {
                                $c.Response.OutputStream.Write($b, $i, [Math]::Min(65536, $b.Length - $i))
                                Start-Sleep -Milliseconds 250
                            }
                        } else { $c.Response.OutputStream.Write($b, 0, $b.Length) }
                    } else { $c.Response.StatusCode = 404 }
                    $c.Response.Close()
                } catch { }
            }
        }
        if (-not (WaitUntil { try { (Invoke-WebRequest "$base/ok/latest.json" -UseBasicParsing).StatusCode -eq 200 } catch { $false } } 15)) { throw '模拟服务没有启动' }
    }
    if ($Phase -in 'All', 'Install', 'Interactive') { '== 安装旧版'; Install-Old }
    if ($Phase -in 'All', 'Test') { Test-Failures }
    if ($Phase -in 'All', 'Update', 'Interactive') { Test-Update }
} finally {
    try {
        if ($server) { Stop-Job $server; Remove-Job $server -Force }
        if ($Phase -in 'All', 'Uninstall', 'Interactive') { Uninstall-All }
    } finally {
        foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    }
}
if ($script:failed) { "失败 $($script:failed) 项"; exit 1 }
'全部通过'
