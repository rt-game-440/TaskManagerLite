# 在已登录的 Windows 测试虚拟机中运行。测试时桌面需保持可见，使用浅色主题。
# pwsh -File scripts/test-taskmgr-prompt.ps1 -Zip <便携包> [-Evidence <截图目录>]
#Requires -Version 7
param([Parameter(Mandatory)][string]$Zip, [string]$Evidence)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/lib/app.ps1"
. "$PSScriptRoot/lib/window.ps1"
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class PromptWindow {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    public static IntPtr MainWindow(uint id) {
        IntPtr h = IntPtr.Zero;
        while ((h = FindWindowEx(IntPtr.Zero, h, "Window Class", null)) != IntPtr.Zero) {
            GetWindowThreadProcessId(h, out uint pid);
            if (pid == id && IsWindowVisible(h)) return h;
        }
        return IntPtr.Zero;
    }
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int X, Y, W, H; }
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref Rect r);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int height, uint flags);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
}
'@
function Assert-PromptTest($ok, $label) {
    if (!$ok) { throw $label }
    "通过 $label"
}

function Open-Candidate($dir, [string[]]$options = @()) {
    $start = @{ FilePath = "$dir\TaskManagerLite.exe"; WorkingDirectory = $root; PassThru = $true }
    if ($options) { $start.ArgumentList = $options }
    $script:process = Start-Process @start
    $script:hwnd = Wait-MainWindow $script:process 120
    Start-Sleep -Milliseconds 1050
    $script:process.Refresh()
    # 最小化启动时 MainWindowHandle 可能是辅助窗口，按 test-autostart.ps1 的窗口类定位。
    $script:hwnd = [PromptWindow]::MainWindow($script:process.Id)
    $script:scale = [PromptWindow]::GetDpiForWindow($hwnd) / 96.0
    if ($hwnd -eq [IntPtr]::Zero -or $scale -le 0) { throw "未找到可见主窗口 $hwnd DPI=$scale" }
    if ([TmlWindow]::IsIconic($hwnd)) {
        [void][TmlWindow]::PostMessage($hwnd, 0x0112, [IntPtr]0xF120, [IntPtr]::Zero)
        Start-Sleep -Milliseconds 1500
        if ([TmlWindow]::IsIconic($hwnd)) { throw '自启动窗口未还原' }
    }
}

function Close-Candidate {
    Close-App @{ Handle = $hwnd; Process = $script:process }
    if ($script:process.ExitCode) { throw "异常退出 $($script:process.ExitCode)" }
}

# 只采集客户区中央，依据弹窗两侧和下沿定位按钮，避免依赖主窗口位置。
function Check-Prompt($label, $expected, $snapshot = '') {
    $r = [PromptWindow+Rect]::new()
    [void][PromptWindow]::GetClientRect($hwnd, [ref]$r)
    [void][PromptWindow]::ClientToScreen($hwnd, [ref]$r)
    if ($r.W -lt 500*$scale -or $r.H -lt 340*$scale) { throw "$label 客户区过小，无法识别弹窗" }
    $script:cx = [int]($r.W / 2)
    $script:cy = [int]($r.H / 2)
    $bmp = [Drawing.Bitmap]::new(500, 340)
    $g = [Drawing.Graphics]::FromImage($bmp)
    $source = [Drawing.Bitmap]::new([int](500*$scale), [int](340*$scale))
    $surface = [Drawing.Graphics]::FromImage($source)
    try {
        $surface.CopyFromScreen([int]($r.X + $cx - 250*$scale), [int]($r.Y + $cy - 170*$scale), 0, 0, $source.Size)
        $g.DrawImage($source, 0, 0, 500, 340)
        if ($Evidence -and $snapshot) { $bmp.Save("$Evidence\$snapshot.png", [Drawing.Imaging.ImageFormat]::Png) }
        $visible = $bmp.GetPixel(28,170).R -gt 200 -and $bmp.GetPixel(472,170).R -gt 200 -and
                   $bmp.GetPixel(12,170).R -lt 180 -and $bmp.GetPixel(488,170).R -lt 180
        if ($visible) {
            $y = 339
            while ($y -gt 170 -and $bmp.GetPixel(36,$y).R -lt 200) { $y-- }
            $script:buttons = $cy + [int](($y - 170 - 39) * $scale)
        }
        if ($visible -ne $expected -and $Evidence) { $bmp.Save("$Evidence/unexpected.png", [Drawing.Imaging.ImageFormat]::Png) }
        Assert-PromptTest ($visible -eq $expected) "$label（弹窗=$visible，缩放=$scale）"
    } finally { $surface.Dispose(); $source.Dispose(); $g.Dispose(); $bmp.Dispose() }
}

function Click-Prompt([int]$offset) {
    $point = [IntPtr](($buttons -shl 16) -bor ($cx + [int]($offset * $scale)))
    foreach ($msg in 0x200,0x201,0x202) {
        [void][TmlWindow]::PostMessage($hwnd, $msg, [IntPtr][int]($msg -eq 0x201), $point)
    }
    Start-Sleep -Milliseconds 400
}

$Zip = (Resolve-Path -LiteralPath $Zip).Path
$hash = (Get-FileHash -LiteralPath $Zip).Hash
Assert-PromptTest ($hash -eq ((Get-Content -LiteralPath "$Zip.sha256" -Raw) -split '\s+')[0]) 'ZIP 校验'
$token = [Guid]::NewGuid().ToString('N')
$root = Join-Path ([IO.Path]::GetTempPath()) "tml-prompt-$token"
$portable = "$root\便携 版"
$normal = "$root\无标记程序"
$key = "Software\TaskManagerLite-test\prompt-$token"
$testKey = "HKCU:\$key"
$script:process = $null
$original = @{}
foreach ($name in 'APPDATA','TMP','TEMP','TML_INSTANCE_ID','TML_IFEO_TEST_KEY','TML_AUTOSTART_TEST_KEY','TML_LANG','TML_SETTINGS_DIR','TML_LOG_DIR') {
    $original[$name] = [Environment]::GetEnvironmentVariable($name)
}
$dpiContext = [PromptWindow]::SetThreadDpiAwarenessContext([IntPtr](-4))
try {
    New-Item -ItemType Directory -Path $root, $normal | Out-Null
    Expand-Archive -LiteralPath $Zip -DestinationPath $portable
    Copy-Item -LiteralPath "$portable\TaskManagerLite.exe" -Destination $normal
    $env:TMP = $env:TEMP = $root
    $env:APPDATA = "$root\模拟系统盘"
    $env:TML_LANG = 'zh'
    Remove-Item -LiteralPath Env:TML_SETTINGS_DIR, Env:TML_LOG_DIR -ErrorAction SilentlyContinue
    $env:TML_INSTANCE_ID = $token
    $env:TML_IFEO_TEST_KEY = $env:TML_AUTOSTART_TEST_KEY = $key
    $installed = "$env:APPDATA\TaskManagerLite\settings.json"
    New-Item -ItemType Directory -Path (Split-Path $installed) | Out-Null
    $baseline = '{"theme":"light","run_history":["installed"],"future":113}'
    [IO.File]::WriteAllText($installed, $baseline)
    $settings = "$portable\data\settings.json"

    Open-Candidate $portable
    Check-Prompt '便携版首次启动' $true 'first'
    Click-Prompt 75
    Check-Prompt '暂不替换' $false
    [void][PromptWindow]::SetWindowPos($hwnd, [IntPtr]::Zero, 60, 60, [int](950*$scale), [int](650*$scale), 0x14)
    Start-Sleep -Milliseconds 400
    Close-Candidate
    $s = Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json
    Assert-PromptTest (!$s.skip_taskmgr_prompt -and !$s.run_history -and $s.window.x -eq 60) '新目录独立保存窗口和偏好'
    Open-Candidate $portable
    Check-Prompt '暂不后再次手动启动' $true
    Close-Candidate
    Open-Candidate $portable
    Check-Prompt '关闭窗口后再次手动启动' $true
    Click-Prompt -195
    Click-Prompt 75
    Check-Prompt '仅勾选不再提醒' $false
    Close-Candidate
    $s = Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json
    Assert-PromptTest ($s.skip_taskmgr_prompt -and !$s.replace_taskmgr -and !(Test-Path $testKey)) '只保存免提醒'
    Assert-PromptTest ([IO.File]::ReadAllText($installed) -eq $baseline) '便携版未改安装版数据'
    $s.run_history = @('portable')
    $s.interval_index = 2
    $s | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $settings
    Remove-Item -LiteralPath $installed
    Rename-Item -LiteralPath $portable -NewName '移动后'
    $portable = "$root\移动后"
    Open-Candidate $portable
    Check-Prompt '清除模拟 AppData 并移动目录' $false
    Close-Candidate
    $after = Get-Content -LiteralPath "$portable\data\settings.json" -Raw | ConvertFrom-Json
    Assert-PromptTest ($after.run_history[0] -eq 'portable' -and $after.interval_index -eq 2 -and
        $after.window.width -eq $s.window.width -and $after.skip_taskmgr_prompt -and !(Test-Path $installed)) '搬迁后窗口、历史、间隔和免提醒保留'

    # 独立模拟用户在便携版确认替换，随后本机登记丢失，目录内偏好仍在。
    $settings = "$portable\data\settings.json"
    $after.skip_taskmgr_prompt = $false
    $after | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $settings
    Open-Candidate $portable
    Check-Prompt '便携版重新允许提醒' $true
    Click-Prompt 161
    Start-Sleep -Milliseconds 500
    Check-Prompt '便携版确认成功' $false
    Close-Candidate
    $saved = Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json
    Assert-PromptTest ($saved.skip_taskmgr_prompt -and $saved.replace_taskmgr -and
        (Get-ItemPropertyValue -LiteralPath $testKey -Name Debugger) -eq ('"' + "$portable\TaskManagerLite.exe" + '"')) '便携版登记当前位置并记住确认'
    Remove-Item -LiteralPath $testKey
    Open-Candidate $portable
    Check-Prompt '便携版本机登记被还原后仍免提醒' $false
    Close-Candidate
    Assert-PromptTest (!(Test-Path $testKey) -and !(Test-Path $installed)) '便携版未自动重新登记或写入 AppData'

    [IO.File]::WriteAllText($installed, $baseline)
    foreach ($opt in '--post-install','--wait-for','--autostart') {
        $arguments = if ($opt -eq '--wait-for') { @($opt, '0') } else { @($opt) }
        Open-Candidate $normal $arguments
        Check-Prompt $opt $false $opt
        Close-Candidate
    }
    Open-Candidate $normal
    Check-Prompt '无标记程序手动启动' $true 'installed'
    # 弹窗打开后模拟已有其他程序接管，验证确认失败不覆盖登记且以后免提醒。
    New-Item -Path $testKey -ErrorAction Stop | Out-Null
    $other = '"' + "$portable\TaskManagerLite.exe" + '"'
    Set-ItemProperty -LiteralPath $testKey -Name Debugger -Value $other
    Click-Prompt 161
    Start-Sleep -Milliseconds 500
    Check-Prompt '确认时登记被占用' $true 'failed'
    Click-Prompt 161
    Check-Prompt '关闭失败说明' $false
    Close-Candidate
    $s = Get-Content -LiteralPath $installed -Raw | ConvertFrom-Json
    Assert-PromptTest ($s.skip_taskmgr_prompt -and !$s.replace_taskmgr -and $s.run_history[0] -eq 'installed' -and
        $s.future -eq 113 -and (Get-ItemPropertyValue -LiteralPath $testKey -Name Debugger) -eq $other) '失败后保留原有数据和登记'
    Remove-Item -LiteralPath $testKey
    Open-Candidate $normal
    Check-Prompt '失败后不再提示' $false
    Close-Candidate

    # 与现有 test-taskmgr-ifeo.ps1 相同，登记和撤销只使用本次新建的 HKCU 随机测试键。
    [IO.File]::WriteAllText($installed, $baseline)
    $env:TML_LANG = 'en'
    Open-Candidate $normal
    Check-Prompt '英文启动提示' $true 'english'
    Click-Prompt 161
    Start-Sleep -Milliseconds 500
    Check-Prompt '确认成功自动关闭' $false
    Close-Candidate
    $s = Get-Content -LiteralPath $installed -Raw | ConvertFrom-Json
    $exe = "$normal\TaskManagerLite.exe"
    Assert-PromptTest ($s.skip_taskmgr_prompt -and $s.replace_taskmgr -and
        (Get-ItemPropertyValue -LiteralPath $testKey -Name Debugger) -eq ('"' + $exe + '"')) '确认后写入隔离登记并免提醒'
    [IO.File]::WriteAllText($installed, $baseline)
    Open-Candidate $normal
    Check-Prompt '登记指向当前程序时跳过' $false
    Close-Candidate
    $s | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $installed
    $undo = Start-Process -FilePath $exe -ArgumentList '--unregister-taskmgr' -PassThru -Wait -WindowStyle Hidden
    Assert-PromptTest ($undo.ExitCode -eq 0 -and !(Test-Path $testKey)) '撤销隔离登记'
    Open-Candidate $normal
    Check-Prompt '模拟登记还原后不再提示' $false
    Close-Candidate
    Assert-PromptTest (!(Test-Path $testKey) -and !(Test-Path "$normal\data\settings.json")) '未自动恢复登记且继续使用 AppData'
} finally {
    [void][PromptWindow]::SetThreadDpiAwarenessContext($dpiContext)
    if ($script:process -and !$script:process.HasExited) { $script:process.Kill(); $script:process.WaitForExit() }
    foreach ($name in $original.Keys) { [Environment]::SetEnvironmentVariable($name, $original[$name]) }
    if (Test-Path -LiteralPath $testKey) { Remove-Item -LiteralPath $testKey }
    $expected = Join-Path ([IO.Path]::GetTempPath()) "tml-prompt-$token"
    if ((Resolve-Path -LiteralPath $root).Path -eq $expected) { Remove-Item -LiteralPath $root -Recurse -Force }
}
