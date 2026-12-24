# 轮询等待。

# 每 100 毫秒检查一次条件，最多 $sec 秒；返回 [bool]（超时后再检查最后一次）。
function WaitUntil([scriptblock]$cond, $sec) {
    $end = (Get-Date).AddSeconds($sec)
    while ((Get-Date) -lt $end) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    [bool](& $cond)
}

# 每 300 毫秒执行一次 $probe，返回它第一个非空结果；超过 $seconds 秒返回 $null。
function Wait-For([scriptblock]$probe, [int]$seconds = 20) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) {
        $v = & $probe
        if ($v) { return $v }
        Start-Sleep -Milliseconds 300
    }
    return $null
}
