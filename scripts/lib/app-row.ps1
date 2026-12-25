# 分组视图“应用行”夹具：启动一个有可见窗口的 PowerShell（WinForms 窗体），它带一个运行 $target（ping 副本）的孙进程；
# 窗体关闭时结束孙进程。返回父进程对象，孙进程由调用脚本查找。
function Start-AppRowParent($target, $marker) {
    $code = @"
Add-Type -AssemblyName System.Windows.Forms
`$p = Start-Process '$target' -ArgumentList '-t','-w','7777','127.0.0.1' -WindowStyle Hidden -PassThru
`$f = New-Object System.Windows.Forms.Form
`$f.Text = '$marker'
`$f.Add_FormClosed({ try { `$p.Kill() } catch {} })
[System.Windows.Forms.Application]::Run(`$f)
"@
    Start-Process pwsh -ArgumentList '-NoProfile', '-Command', $code -PassThru
}
