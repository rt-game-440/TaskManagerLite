# 启动应用实例的公共步骤：隔离目录与等待主窗口。

# 在 $root 下建 settings-<名> / logs-<名>，$json 非 $null 时写入 settings.json，
# 并让 TML_SETTINGS_DIR / TML_LOG_DIR 指向它们。返回 @{SettingsDir; LogDir}。
function New-AppEnv($root, $name, $json) {
    $settingsDir = Join-Path $root "settings-$name"
    $logDir = Join-Path $root "logs-$name"
    New-Item -ItemType Directory -Force $settingsDir, $logDir | Out-Null
    if ($null -ne $json) { Set-Content -Path (Join-Path $settingsDir 'settings.json') -Value $json -Encoding utf8 }
    $env:TML_SETTINGS_DIR = $settingsDir
    $env:TML_LOG_DIR = $logDir
    @{ SettingsDir = $settingsDir; LogDir = $logDir }
}

# 轮询主窗口（每 100 毫秒一次，最多 $tries 次）。进程提前退出时抛出；超时返回 [IntPtr]::Zero，由调用方决定如何处理。
# $accept 可进一步筛选窗口句柄（例如要求可见）。
function Wait-MainWindow($p, [int]$tries, [string]$who = '进程', [scriptblock]$accept) {
    for ($i = 0; $i -lt $tries; $i++) {
        Start-Sleep -Milliseconds 100
        $p.Refresh()
        if ($p.HasExited) { throw "${who}提前退出，退出码 $($p.ExitCode)" }
        $h = $p.MainWindowHandle
        if ($h -ne [IntPtr]::Zero -and (-not $accept -or (& $accept $h))) { return $h }
    }
    [IntPtr]::Zero
}
