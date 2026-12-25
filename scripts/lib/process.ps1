# 结束脚本自己启动的进程（参数是 Process 对象）。
function Stop-App($p) { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
