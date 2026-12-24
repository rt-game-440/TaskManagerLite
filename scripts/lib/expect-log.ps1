# 按日志匹配次数断言。调用脚本要提供 Log-Text 与 Check，并设 $expectLogSec（默认等待秒数）和 $expectNoLogMs（静默观察毫秒数）。
function Log-Count($pattern) { ([regex]::Matches((Log-Text), $pattern)).Count }
# 执行 $action，等日志里 $pattern 的匹配数增加。
function Expect-Log([scriptblock]$action, $pattern, $msg, $sec = $expectLogSec) {
    $before = Log-Count $pattern
    & $action
    Check (WaitUntil { (Log-Count $pattern) -gt $before } $sec) $msg
}
# 执行 $action，等一会儿，日志里 $pattern 的匹配数不应增加。
function Expect-No-Log([scriptblock]$action, $pattern, $msg) {
    $before = Log-Count $pattern
    & $action
    Start-Sleep -Milliseconds $expectNoLogMs
    Check ((Log-Count $pattern) -eq $before) $msg
}
