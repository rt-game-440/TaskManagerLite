# 断言（结果记录式）：dot-source 后在调用脚本里得到 $results（元素含 Name / Ok / Detail），汇总与退出码由脚本自己决定。
$results = @()
function Check($label, [bool]$ok, $detail = '') {
    $script:results += [pscustomobject]@{ Name = $label; Ok = $ok; Detail = $detail }
    "{0} {1} {2}" -f ($(if ($ok) { '通过' } else { '失败' })), $label, $detail
}
