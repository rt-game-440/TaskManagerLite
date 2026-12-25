# 对应用主窗口发消息、最小化与还原用的 Win32 声明。
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class TmlWindow {
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
}
'@

# 向 $app.Handle 发 WM_CLOSE，等 $app.Process 退出。
function Close-App($app) {
    [void][TmlWindow]::PostMessage($app.Handle, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) # WM_CLOSE
    if (-not $app.Process.WaitForExit(10000)) { $app.Process.Kill(); throw '收到 WM_CLOSE 后 10 秒内未退出' }
}
