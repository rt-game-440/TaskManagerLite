# 公共库自测：不启动应用、不改注册表/服务/计划任务、不发按键，只在临时目录读写。
#   1. scripts/ 下的脚本语法解析；
#   2. 静态核对：引用公共库的脚本里调用的命令都有定义，没有与公共库重名的函数；
#      编译脚本与公共库的 Add-Type 源码后，引用的静态方法与类型都存在；
#   3. 公共库函数的行为。
# 用法：pwsh scripts/lib/selftest.ps1
param([string]$CompileCheck = '')

$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot

function Read-Ast($path) {
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$null, [ref]$errors)
    if ($errors) { throw "$path 语法错误：$($errors[0].Message)（第 $($errors[0].Extent.StartLineNumber) 行）" }
    $ast
}
function Find-Ast($ast, [type]$type) { $ast.FindAll({ param($n) $type.IsInstanceOfType($n) }.GetNewClosure(), $true) }
# 脚本点引入的文件（脚本自身排第一个）。
function Get-Sources($path) {
    $path
    foreach ($c in Find-Ast (Read-Ast $path) ([System.Management.Automation.Language.CommandAst])) {
        if ($c.InvocationOperator -eq 'Dot' -and $c.CommandElements[0].Value -match '^\$PSScriptRoot/(.+\.ps1)$') {
            Join-Path (Split-Path $path) $Matches[1]
        }
    }
}

if ($CompileCheck) {
    # 子进程模式：各脚本的同名类型（Win）定义不同，必须分进程编译。
    $asts = Get-Sources $CompileCheck | ForEach-Object { Read-Ast $_ }
    foreach ($ast in $asts) {
        foreach ($c in Find-Ast $ast ([System.Management.Automation.Language.CommandAst])) {
            if ($c.GetCommandName() -ne 'Add-Type') { continue }
            $code = $c.CommandElements | Where-Object { $_ -is [System.Management.Automation.Language.StringConstantExpressionAst] -and $_.Value -match 'class ' } | Select-Object -First 1
            if (-not $code) { continue }
            if ($c.Extent.Text -match '-ReferencedAssemblies') { Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition $code.Value }
            else { Add-Type -TypeDefinition $code.Value }
        }
    }
    foreach ($ast in $asts) {
        foreach ($m in Find-Ast $ast ([System.Management.Automation.Language.InvokeMemberExpressionAst])) {
            if (-not $m.Static -or $m.Expression.TypeName.FullName -notmatch '^(Win|W|Drag|HoverWin|ShotWin|Tml\w+)$') { continue }
            $type = $m.Expression.TypeName.FullName -as [type]
            if (-not $type -or -not $type.GetMethod([string]$m.Member.Value, [Reflection.BindingFlags]'Public,Static')) {
                "缺少 [$($m.Expression.TypeName.FullName)]::$($m.Member.Value)"
            }
        }
        foreach ($c in Find-Ast $ast ([System.Management.Automation.Language.CommandAst])) {
            if ($c.GetCommandName() -eq 'New-Object' -and $c.CommandElements[1].Value -match '\+' -and -not ($c.CommandElements[1].Value -as [type])) {
                "缺少类型 $($c.CommandElements[1].Value)"
            }
        }
    }
    return
}

. "$PSScriptRoot/check-list.ps1"
$pwsh = (Get-Process -Id $PID).Path

'== 语法与引用'
$all = @(Get-ChildItem $scripts -Filter *.ps1) + @(Get-ChildItem $PSScriptRoot -Filter *.ps1)
foreach ($f in $all) { $null = Read-Ast $f.FullName }
Check $true "$($all.Count) 个脚本语法解析通过"
$bad = @()
$checked = 0
foreach ($f in Get-ChildItem $scripts -Filter *.ps1) {
    $sources = @(Get-Sources $f.FullName)
    if (-not ($sources -match '[\\/]lib[\\/]')) { continue }
    $checked++
    $asts = $sources | ForEach-Object { Read-Ast $_ }
    $defined = @($asts | ForEach-Object { Find-Ast $_ ([System.Management.Automation.Language.FunctionDefinitionAst]) } | ForEach-Object Name)
    $bad += $defined | Group-Object | Where-Object Count -gt 1 | ForEach-Object { "$($f.Name)：函数 $($_.Name) 重复定义" }
    foreach ($ast in $asts) {
        foreach ($c in Find-Ast $ast ([System.Management.Automation.Language.CommandAst])) {
            $name = $c.GetCommandName()
            if ($name -and $c.InvocationOperator -ne 'Dot' -and $defined -notcontains $name -and -not (Get-Command $name -ErrorAction SilentlyContinue)) {
                $bad += "$($f.Name)：未定义的命令 $name"
            }
        }
    }
    $bad += & $pwsh -NoProfile -File $PSCommandPath -CompileCheck $f.FullName | ForEach-Object { "$($f.Name)：$_" }
    if ($LASTEXITCODE -ne 0) { $bad += "$($f.Name)：Add-Type 编译检查失败" }
}
$bad | Sort-Object -Unique
Check ($bad.Count -eq 0) "$checked 个引用公共库的脚本：命令、静态方法与类型都有定义"

'== 函数行为'
. "$PSScriptRoot/wait.ps1"
. "$PSScriptRoot/log.ps1"
. "$PSScriptRoot/app.ps1"
. "$PSScriptRoot/process.ps1"
$root = Join-Path ([System.IO.Path]::GetTempPath()) "tml-lib-selftest-$(Get-Random)"
New-Item -ItemType Directory -Force $root | Out-Null
$oldSettings = $env:TML_SETTINGS_DIR; $oldLog = $env:TML_LOG_DIR
try {
    # 两种 Check 在被脚本调用（新脚本作用域）时，记录要落在那个脚本自己的变量里。
    Set-Content (Join-Path $root 'list.ps1') -Encoding utf8 -Value @"
. '$PSScriptRoot/check-list.ps1'
function Inner { Check `$false 'b' }
Check `$true 'a'
Inner
"count=`$(`$failures.Count) `$(`$failures[0])"
"@
    Set-Content (Join-Path $root 'results.ps1') -Encoding utf8 -Value @"
. '$PSScriptRoot/check-results.ps1'
Check 'x' `$true
function Inner { Check 'y' `$false 'd' }
Inner
"count=`$(`$results.Count) failed=`$(@(`$results | Where-Object { -not `$_.Ok }).Count)"
"@
    foreach ($how in 'file', 'call') {
        $list = if ($how -eq 'file') { & $pwsh -NoProfile -File (Join-Path $root 'list.ps1') } else { & (Join-Path $root 'list.ps1') }
        Check (($list -join '|') -eq '  通过：a|  失败：b|count=1 b') "清单式 Check（$how）：$($list -join '|')"
        $res = if ($how -eq 'file') { & $pwsh -NoProfile -File (Join-Path $root 'results.ps1') } else { & (Join-Path $root 'results.ps1') }
        Check (($res -join '|') -eq '通过 x |失败 y d|count=2 failed=1') "记录式 Check（$how）：$($res -join '|')"
    }

    $script:n = 0
    Check ((WaitUntil { (++$script:n) -ge 3 } 2) -eq $true -and $script:n -eq 3) 'WaitUntil 条件成立即返回'
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Check ((WaitUntil { $false } 1) -eq $false -and $sw.ElapsedMilliseconds -ge 1000) 'WaitUntil 超时返回 $false'
    Check ((Wait-For { 'v' } 1) -eq 'v') 'Wait-For 返回探测结果'
    Check ($null -eq (Wait-For { $null } 1)) 'Wait-For 超时返回 $null'

    Check ((Read-FirstLog $root) -eq '' -and (Read-AllLogs $root) -eq '') '没有日志时返回空串'
    $e = New-AppEnv $root 'a' '{"k":1}'
    Check ($env:TML_SETTINGS_DIR -eq $e.SettingsDir -and $env:TML_LOG_DIR -eq $e.LogDir -and (Test-Path $e.LogDir)) 'New-AppEnv 建目录并设环境变量'
    Check ((Get-Content (Join-Path $e.SettingsDir 'settings.json') -Raw).Trim() -eq '{"k":1}') 'New-AppEnv 写入设置'
    Check (-not (Test-Path (Join-Path (New-AppEnv $root 'b' $null).SettingsDir 'settings.json'))) '$json 为 $null 时不写设置文件'
    Set-Content (Join-Path $e.LogDir '1.log') '键=值 甲' -Encoding utf8
    Set-Content (Join-Path $e.LogDir '2.log') '乙' -Encoding utf8
    Check ((Read-FirstLog $e.LogDir) -match '甲' -and (Read-AllLogs $e.LogDir) -match '甲[\s\S]*乙') '读第一个与全部日志'
    (Get-Item (Join-Path $e.LogDir '1.log')).LastWriteTime = (Get-Date).AddMinutes(1)
    Check ((Log-Lines @{ LogDir = $e.LogDir })[0] -eq '键=值 甲' -and (Word '键=值 甲' '键') -eq '值' -and (Word 'x' '键') -eq '') 'Log-Lines 取最后写入的日志，Word 取值'

    $fake = [pscustomobject]@{ HasExited = $false; MainWindowHandle = [IntPtr]7; ExitCode = 3 }
    $fake | Add-Member -MemberType ScriptMethod -Name Refresh -Value { }
    Check ((Wait-MainWindow $fake 3) -eq [IntPtr]7) 'Wait-MainWindow 返回句柄'
    Check ((Wait-MainWindow $fake 2 '实例' { param($h) $false }) -eq [IntPtr]::Zero) 'Wait-MainWindow 超时返回 0'
    $fake.HasExited = $true
    $message = try { Wait-MainWindow $fake 2 '主实例'; '' } catch { "$_" }
    Check ($message -eq '主实例提前退出，退出码 3') "提前退出时抛出：$message"
    Stop-App $null
    Stop-App $fake
    Check $true 'Stop-App 忽略空值与已退出的进程'
}
finally {
    $env:TML_SETTINGS_DIR = $oldSettings; $env:TML_LOG_DIR = $oldLog
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

if ($failures.Count -gt 0) { "失败 $($failures.Count) 项"; exit 1 }
'全部通过'
