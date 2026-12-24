# 拖动表头换列的端到端验收：用真实鼠标拖动，核对保存的列顺序、Esc 取消、边缘自动横向滚动与重启后保留，
# 并测量拖动时的画面更新率、最长停顿与 CPU 占用。会短暂占用鼠标，建议在虚拟机的已登录桌面里运行。
# 只操作自己启动的进程，设置写在临时目录。用法：powershell scripts/test-column-drag.ps1 [-Exe <exe>] [-Out <结果目录>]
param(
    [string]$Exe = "$PSScriptRoot/../target/release/TaskManagerLite.exe",
    [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) "tml-column-drag")
)
$ErrorActionPreference = 'Stop'
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System; using System.Collections.Generic; using System.Diagnostics; using System.Drawing; using System.Drawing.Imaging;
using System.Runtime.InteropServices; using System.Threading;
public static class Drag {
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int i);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] static extern void mouse_event(uint f, int x, int y, uint d, IntPtr e);
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint f, IntPtr e);
    [DllImport("winmm.dll")] public static extern uint timeBeginPeriod(uint ms);
    // 注入真实的鼠标移动（主显示器绝对坐标）；SetCursorPos 不经过输入队列，窗口不一定及时收到移动消息。
    public static void To(int x, int y) {
        mouse_event(0x8001, (int)((x * 65536L + 32768) / GetSystemMetrics(0)), (int)((y * 65536L + 32768) / GetSystemMetrics(1)), 0, IntPtr.Zero);
    }
    public static void Down() { mouse_event(2, 0, 0, 0, IntPtr.Zero); }
    public static void Up() { mouse_event(4, 0, 0, 0, IntPtr.Zero); }
    // 匀速移动，每 8 毫秒一次。
    public static void Move(int x0, int x1, int y, int ms) {
        Stopwatch w = Stopwatch.StartNew();
        while (w.ElapsedMilliseconds < ms) {
            To(x0 + (int)((x1 - x0) * w.ElapsedMilliseconds / ms), y);
            Thread.Sleep(8);
        }
        To(x1, y);
    }
    static volatile bool stop; static Thread thread;
    public static List<double> Changes = new List<double>(); public static int Grabs; static List<Bitmap> kept = new List<Bitmap>();
    // 后台连续截取一条区域，记录画面发生变化的时刻。
    public static void Record(int x, int y, int w, int h) {
        stop = false; Changes = new List<double>(); Grabs = 0; kept = new List<Bitmap>();
        thread = new Thread(delegate() {
            Stopwatch t = Stopwatch.StartNew(); byte[] last = null;
            while (!stop) {
                Bitmap b = new Bitmap(w, h, PixelFormat.Format32bppRgb);
                using (Graphics g = Graphics.FromImage(b)) g.CopyFromScreen(x, y, 0, 0, b.Size);
                double at = t.Elapsed.TotalMilliseconds; Grabs++;
                BitmapData d = b.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadOnly, b.PixelFormat);
                byte[] p = new byte[w * 4 * 8]; // 隔若干行取样，足以判断是否变化
                for (int i = 0; i < 8; i++) Marshal.Copy(new IntPtr(d.Scan0.ToInt64() + (long)d.Stride * (h * i / 8 + 3)), p, w * 4 * i, w * 4);
                b.UnlockBits(d);
                bool same = last != null;
                for (int i = 0; same && i < p.Length; i++) same = p[i] == last[i];
                last = p;
                if (same) b.Dispose(); else { Changes.Add(at); if (kept.Count < 400) kept.Add(b); else b.Dispose(); }
                Thread.Sleep(1);
            }
        });
        thread.Start();
    }
    public static void Finish(string prefix) {
        stop = true; thread.Join();
        for (int i = 0; i < kept.Count; i++) { if (prefix != "") kept[i].Save(prefix + "-" + i.ToString("000") + "-" + ((int)Changes[i]).ToString("0000") + "ms.png", ImageFormat.Png); kept[i].Dispose(); }
    }
}
'@
[void][Drag]::SetProcessDPIAware(); [void][Drag]::timeBeginPeriod(1)
# 只清掉本脚本以前生成的逐帧图，输出目录里的其他图片不动。
if (Test-Path $Out) { Get-ChildItem $Out -Filter '*.png' | Where-Object Name -match '^(drag|land|scroll)-\d{3}-\d{4}ms\.png$' | Remove-Item }
New-Item -ItemType Directory -Force $Out | Out-Null
$root = Join-Path ([IO.Path]::GetTempPath()) "tml-column-drag-$(Get-Random)"
New-Item -ItemType Directory -Force $root | Out-Null
$env:TML_SETTINGS_DIR = $root; $env:TML_LOG_DIR = Join-Path $root 'logs'
$script:failed = 0
function Check($ok, $msg) { if ($ok) { "  通过：$msg" } else { "  失败：$msg"; $script:failed++ } }
function Start-App {
    $p = Start-Process (Resolve-Path $Exe).Path '--allow-multiple' -PassThru
    for ($i = 0; $i -lt 100 -and $p.MainWindowHandle -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
    Start-Sleep 2; $p.Refresh()
    # 置顶，避免被桌面上的其他窗口挡住。
    [void][Drag]::SetWindowPos($p.MainWindowHandle, [IntPtr](-1), 0, 0, 0, 0, 3)
    [void][Drag]::SetForegroundWindow($p.MainWindowHandle)
    $script:app = $p; $script:s = [Drag]::GetDpiForWindow($p.MainWindowHandle) / 96.0
    $o = New-Object Drag+POINT; [void][Drag]::ClientToScreen($p.MainWindowHandle, [ref]$o)
    $script:ox = $o.X; $script:y = $o.Y + [int](82 * $s); $script:top = $o.Y
}
function Stop-App {
    [void][Drag]::PostMessage($app.MainWindowHandle, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)
    if (-not $app.WaitForExit(8000)) { $app.Kill(); throw '未能正常退出' }
    Get-Content (Join-Path $root 'settings.json') -Raw -Encoding UTF8 | ConvertFrom-Json
}
# 表格内容的逻辑横坐标 → 屏幕横坐标（展开的侧边栏宽 160）。
function X($x) { $ox + [int]((160 + $x) * $s) }
function Order($j) { ($j.columns.order -join ',') }
function Report($name, $before, $ms) {
    $app.Refresh(); $cpu = ($app.TotalProcessorTime.TotalMilliseconds - $before) / $ms * 100
    $c = [Drag]::Changes
    if ($c.Count -lt 3) { "  ${name}：画面几乎没有更新（$($c.Count) 次）"; $script:p95 = 9999; return }
    $gaps = @(for ($i = 1; $i -lt $c.Count; $i++) { $c[$i] - $c[$i - 1] }) | Sort-Object
    $script:p95 = $gaps[[int]($gaps.Count * 0.95) - 1]
    '  {0}：画面更新 {1:N0} 次/秒，间隔中位数 {2:N1} ms，95% {3:N1} ms，最长 {4:N1} ms；CPU 占单核 {5:N0}%（截取 {6} 次）' -f $name, ($c.Count / $ms * 1000), $gaps[[int]($gaps.Count / 2)], $p95, $gaps[-1], $cpu, [Drag]::Grabs
}
# 名称 300，其余各列 110：内存列左缘 410、磁盘列 520，总宽放得下。
$widths = '"columns": {"name": 300, "cpu": 110, "memory": 110, "disk": 110}'
$window = '"window": {"x": 60, "y": 40, "width": 1180, "height": 700, "maximized": false}, "view": "flat", "sort": {"key": "pid"}'
$d4 = (('gpu', 'threads', 'handles', 'commit' | ForEach-Object { "{`"id`": `"$_`", `"width`": 110}" }) -join ',')
$cursor = New-Object Drag+POINT; [void][Drag]::GetCursorPos([ref]$cursor)
try {
    [IO.File]::WriteAllText((Join-Path $root 'settings.json'), "{$window, $widths, `"detail_columns`": [$d4]}")
    '== 1. 来回拖动与落定 =='
    Start-App
    $strip = (X 290), ($top + [int](56 * $s)), [int](790 * $s), [int](200 * $s)
    [Drag]::To((X 450), $y); Start-Sleep -Milliseconds 300
    $app.Refresh(); $before = $app.TotalProcessorTime.TotalMilliseconds
    [Drag]::Record($strip[0], $strip[1], $strip[2], $strip[3])
    [Drag]::Down()
    foreach ($leg in (450, 950, 700), (950, 380, 800), (380, 1000, 600), (1000, 700, 400)) { [Drag]::Move((X $leg[0]), (X $leg[1]), $y, $leg[2]) }
    [Drag]::Up()
    [Drag]::Finish((Join-Path $Out 'drag'))
    Report '快速来回拖动' $before 2500
    Check ($p95 -lt 50) '95% 的画面间隔小于 50 ms'
    [Drag]::Record($strip[0], $strip[1], $strip[2], $strip[3]); Start-Sleep -Milliseconds 700; [Drag]::Finish((Join-Path $Out 'land'))
    Start-Sleep 1; $app.Refresh(); $before = $app.TotalProcessorTime.TotalMilliseconds
    Start-Sleep 5; $app.Refresh()
    '  落定后 5 秒：CPU 占单核 {0:N1}%' -f (($app.TotalProcessorTime.TotalMilliseconds - $before) / 50)
    '== 2. Esc 取消 =='
    [Drag]::To((X 350), $y); [Drag]::Down(); Start-Sleep -Milliseconds 50
    [Drag]::To((X 340), $y); [Drag]::Move((X 340), (X 900), $y, 300)
    [Drag]::keybd_event(0x1B, 0, 0, [IntPtr]::Zero); [Drag]::keybd_event(0x1B, 0, 2, [IntPtr]::Zero); Start-Sleep -Milliseconds 100
    [Drag]::Move((X 900), (X 600), $y, 100); [Drag]::Up(); Start-Sleep -Milliseconds 500
    $j = Stop-App
    # 内存列左缘停在 700-40=660：越过磁盘（300 起算第 2 列）、GPU，落在线程列之前。
    Check ((Order $j) -eq 'name,pid,cpu,disk,gpu,memory,threads,handles,commit') "保存的顺序：$(Order $j)"
    Check ($j.sort.key -eq 'pid') '拖动没有触发排序'
    '== 3. 重启后保留；拖到右边缘自动横向滚动 =='
    $j.window.width = 920; [IO.File]::WriteAllText((Join-Path $root 'settings.json'), ($j | ConvertTo-Json -Depth 8))
    Start-App
    # 920 宽时表格可见 760，内容宽 1080：CPU 列拖到右边缘停住，应一路滚到末尾。
    [Drag]::To((X 350), $y); Start-Sleep -Milliseconds 300
    [Drag]::Record((X 0), ($top + [int](56 * $s)), [int](750 * $s), [int](200 * $s))
    [Drag]::Down(); [Drag]::Move((X 350), (X 745), $y, 400); Start-Sleep -Milliseconds 1200; [Drag]::Up(); Start-Sleep -Milliseconds 400
    [Drag]::Finish((Join-Path $Out 'scroll'))
    $j = Stop-App
    Check ((Order $j) -eq 'name,pid,disk,gpu,memory,threads,handles,commit,cpu') "滚动后的顺序：$(Order $j)"
} finally {
    [Drag]::Up(); [Drag]::To($cursor.X, $cursor.Y)
    if ($app -and -not $app.HasExited) { $app.Kill() }
    Remove-Item Env:TML_SETTINGS_DIR, Env:TML_LOG_DIR
    Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failed) { "失败 $failed 项"; exit 1 } else { '全部通过' }
