# 断言（失败清单式）：dot-source 后在调用脚本里得到 $failures，结束时由脚本自己按 $failures.Count 汇总与退出。
$failures = New-Object System.Collections.Generic.List[string]
function Check($ok, $msg) {
    if ($ok) { "  通过：$msg" } else { "  失败：$msg"; $script:failures.Add($msg) }
}
