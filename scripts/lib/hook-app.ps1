# 重定向了标准错误的钩子实例，形如 @{Proc; Err}。与 process.ps1 的 Stop-App 参数类型不同，不要同时引入。
function Stderr-Text($app) {
    if (Test-Path $app.Err) {
        $t = Get-Content $app.Err -Raw -Encoding utf8
        if ($t) { return $t }
    }
    ''
}
function Stop-App($app) { if ($app -and $app.Proc -and -not $app.Proc.HasExited) { $app.Proc.Kill(); $app.Proc.WaitForExit() } }
