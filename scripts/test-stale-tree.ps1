# 黑盒复验 BB-01 的菜单状态，不点击任何结束命令。实际结束结果另见黑盒报告。
# 在空闲的 Windows 交互桌面运行，期间不要操作键鼠。只清理自己启动的程序和临时父子进程。
# pwsh -NoProfile -File scripts/test-stale-tree.ps1 [-Exe ...]
param([string]$Exe = "$PSScriptRoot/../target/release/TaskManagerLite.exe")

$ErrorActionPreference = 'Stop'
$binary = (Resolve-Path -LiteralPath $Exe).Path
Add-Type -AssemblyName System.Windows.Forms
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class TreeMenu {
    delegate bool EnumProc(IntPtr hwnd, IntPtr arg);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc cb, IntPtr arg);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder text, int n);
    [DllImport("user32.dll")] static extern IntPtr SendMessageTimeout(IntPtr h, int msg, IntPtr w, IntPtr l, uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll")] static extern int GetMenuItemCount(IntPtr menu);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetMenuString(IntPtr menu, uint i, StringBuilder text, int n, uint flags);
    [DllImport("user32.dll")] static extern uint GetMenuState(IntPtr menu, uint i, uint flags);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out RECT rect);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr h, ref POINT point);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(POINT point);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern void mouse_event(uint flags, uint x, uint y, uint d, UIntPtr extra);
    struct POINT {public int X,Y;}
    struct RECT {public int L,T,R,B;}
    // 相对客户区的逻辑坐标，负数相对右侧或底部。前台和落点都必须属于测试窗口。
    public static void Click(IntPtr h, int x, int y, bool right) {
        RECT r;
        if(!GetClientRect(h, out r)) throw new Exception("主窗口不可用");
        var scale=GetDpiForWindow(h)/96.0;
        var pt=new POINT { X=(x<0?r.R:0)+(int)Math.Round(x*scale), Y=(y<0?r.B:0)+(int)Math.Round(y*scale) };
        if(!ClientToScreen(h, ref pt) || GetForegroundWindow()!=h || WindowFromPoint(pt)!=h)
            throw new Exception("测试窗口被遮挡");
        SetCursorPos(pt.X,pt.Y);
        System.Threading.Thread.Sleep(100);
        if (GetForegroundWindow()!=h || WindowFromPoint(pt)!=h) throw new Exception("测试窗口失焦");
        mouse_event(right?8u:2u,0,0,0,UIntPtr.Zero);
        mouse_event(right?16u:4u,0,0,0,UIntPtr.Zero);
    }
    // 只读取本次启动的进程创建的原生弹出菜单。-1 表示未能识别目标项。
    public static int TreeState(uint pid, bool afterExit) {
        int result=-1;
        EnumWindows((h,unused)=>{
            uint owner;
            GetWindowThreadProcessId(h,out owner);
            if (pid!=owner || !IsWindowVisible(h)) return true;
            var text=new StringBuilder(128);
            GetClassName(h,text,text.Capacity);
            if (text.ToString()!="#32768") return true;
            IntPtr menu;
            if (SendMessageTimeout(h,0x01E1,IntPtr.Zero,IntPtr.Zero,2,500,out menu)==IntPtr.Zero)
                return true; // MN_GETHMENU，菜单线程卡住时限时返回
            int count=GetMenuItemCount(menu);
            bool gone=false;
            int tree=-1;
            for (uint i=0;i<count;i++) {
                text.Clear();
                GetMenuString(menu,i,text,text.Capacity,0x400); // 按位置读取
                if (text.ToString().Contains("进程已退出")) gone=true;
                if (!text.ToString().StartsWith("结束进程树")) continue;
                var state=GetMenuState(menu,i,0x400);
                if (state!=0xffffffff) tree=(state&3)==0?1:0;
            }
            // 防止焦点或行位置发生变化时把其他运行中的进程当成测试对象。
            if (afterExit==gone) result=tree;
            return result<0;
        },IntPtr.Zero);
        return result;
    }
}
'@
[void][TreeMenu]::SetProcessDPIAware()

$id = 'tml-tree-' + [guid]::NewGuid().ToString('N')
$temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$root = Join-Path $temp $id
$original = [Windows.Forms.Cursor]::Position
$envBefore = @{}
foreach ($key in 'TML_SETTINGS_DIR','TML_LOG_DIR','TML_INSTANCE_ID','TML_LANG') {
    $envBefore[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
}
$parent = $null
$child = $null
$app = $null

function Send-TestKeys([string]$keys) {
    if ([TreeMenu]::GetForegroundWindow() -ne $h) { throw '测试窗口不在前台' }
    [Windows.Forms.SendKeys]::SendWait($keys)
    Start-Sleep -Milliseconds 250
}

function Read-TreeState([bool]$afterExit) {
    [TreeMenu]::Click($h, 245, 123, $true)
    try {
        $end = [DateTime]::UtcNow.AddSeconds(3)
        do {
            Start-Sleep -Milliseconds 150
            $state = [TreeMenu]::TreeState($app.Id, $afterExit)
        } while ($state -eq -1 -and [DateTime]::UtcNow -lt $end)
        if ($state -lt 0) { throw '未能核实目标状态和结束进程树菜单项，场景未完成' }
        $state
    } finally {
        if ([TreeMenu]::GetForegroundWindow() -eq $h) { Send-TestKeys '{ESC}' }
    }
}

New-Item -ItemType Directory -Path $root | Out-Null
try {
    $env:TML_INSTANCE_ID = $id
    $env:TML_LANG = 'zh'
    $env:TML_SETTINGS_DIR = $root
    $env:TML_LOG_DIR = Join-Path $root 'logs'
    [IO.File]::WriteAllText((Join-Path $root 'settings.json'), '{"language":"zh","view":"flat","interval_index":0,"sort":{"key":"pid","descending":false},"columns":{"pid_shown":true},"window":{"x":40,"y":40,"width":1000,"height":610}}')
    # 父进程收到文件信号后退出。子进程独立计时，脚本被中断时也会自行退出。
    $fixture = Join-Path $root 'parent.ps1'
    [IO.File]::WriteAllText($fixture, @'
$child = Start-Process -FilePath "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe" -ArgumentList '-NoProfile','-NonInteractive','-Command','"Start-Sleep -Seconds 80"' -WindowStyle Hidden -PassThru
[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'child.pid'), [string]$child.Id)
$end = [DateTime]::UtcNow.AddSeconds(60)
while (!(Test-Path -LiteralPath (Join-Path $PSScriptRoot 'done')) -and [DateTime]::UtcNow -lt $end) { Start-Sleep -Milliseconds 90 }
'@)
    $shell = "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe"
    $parent = Start-Process -FilePath $shell -ArgumentList '-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',('"{0}"' -f $fixture) -WindowStyle Hidden -PassThru
    $pidFile = Join-Path $root 'child.pid'
    $end = [DateTime]::UtcNow.AddSeconds(10)
    while (!(Test-Path -LiteralPath $pidFile) -and [DateTime]::UtcNow -lt $end) { Start-Sleep -Milliseconds 100 }
    $childId = [int][IO.File]::ReadAllText($pidFile)
    $childInfo = Get-CimInstance Win32_Process -Filter "ProcessId=$childId"
    if (!$childInfo -or $childInfo.ParentProcessId -ne $parent.Id -or $childInfo.ExecutablePath -ne $shell) {
        throw '未能确认测试父子关系'
    }
    $child = Get-Process -Id $childId
    [void]$child.Handle
    $app = Start-Process -FilePath $binary -PassThru
    $end = [DateTime]::UtcNow.AddSeconds(12)
    do {
        Start-Sleep -Milliseconds 200
        $app.Refresh()
        $h = $app.MainWindowHandle
    } while (!$app.HasExited -and !$h -and [DateTime]::UtcNow -lt $end)
    if (!$h -or $app.HasExited) { throw '未出现测试主窗口' }
    [void][TreeMenu]::SetForegroundWindow($h)
    Start-Sleep -Milliseconds 1200
    Send-TestKeys '^f'
    Send-TestKeys ([string]$parent.Id)
    Start-Sleep -Milliseconds 500
    [TreeMenu]::Click($h, 245, 123, $false)
    [TreeMenu]::Click($h, -43, -14, $false)
    Start-Sleep -Milliseconds 400
    if ($parent.HasExited -or $child.HasExited -or (Read-TreeState $false) -ne 1) { throw '存活时的菜单对照失败' }
    [IO.File]::WriteAllText((Join-Path $root 'done'), '')
    if (!$parent.WaitForExit(5000) -or $parent.ExitCode -ne 0 -or $child.HasExited) { throw '未形成父进程退出、子进程存活的场景' }
    Start-Sleep -Milliseconds 1000
    $state = Read-TreeState $true
    if ($child.HasExited -or $app.HasExited) { throw '测试窗口或对照子进程提前退出' }
    if ($state -eq 1) { throw '父进程已退出，暂停的列表仍允许结束进程树' }
    '通过 父进程退出后结束进程树不可用，子进程仍存活'
} finally {
    foreach ($proc in $app,$parent,$child) {
        if ($proc) {
            if (!$proc.HasExited) { $proc.Kill(); $proc.WaitForExit() }
            $proc.Dispose()
        }
    }
    [Windows.Forms.Cursor]::Position = $original
    foreach ($key in $envBefore.Keys) { [Environment]::SetEnvironmentVariable($key, $envBefore[$key], 'Process') }
    $path = (Resolve-Path -LiteralPath $root).Path
    if ($path -ne (Join-Path $temp $id)) { throw '临时目录校验失败' }
    Remove-Item -LiteralPath $path -Recurse -Force
}
