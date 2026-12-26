# 更新密钥与签名脚本的自动测试（ADR 0011）。在临时目录的副本里运行，只生成一次性密钥，不改动源码里的公钥。
# 用法：pwsh scripts/test-update-sign.ps1
#Requires -Version 7
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/..").Path
. "$PSScriptRoot/lib/update-sign.ps1"
$tmp = Join-Path ([IO.Path]::GetTempPath()) "tml-update-sign-$PID"
$failed = 0
function Check($ok, $msg) { if ($ok) { "  通过：$msg" } else { "  失败：$msg"; $script:failed++ } }
function Test-Throws([scriptblock]$action, $pattern) { try { & $action | Out-Null; $false } catch { "$_" -match $pattern } }
try {
    New-Item -ItemType Directory "$tmp/repo/crates/core/update-keys", "$tmp/repo/scripts/lib", "$tmp/keys" | Out-Null
    Copy-Item "$PSScriptRoot/new-update-key.ps1" "$tmp/repo/scripts"
    Copy-Item "$PSScriptRoot/lib/update-sign.ps1" "$tmp/repo/scripts/lib"
    foreach ($n in 'primary', 'backup') { Set-Content "$tmp/repo/crates/core/update-keys/$n.pub" '# 尚未生成' }
    $pass = ConvertTo-SecureString "test-$(New-Guid)" -AsPlainText -Force
    $wrong = ConvertTo-SecureString "test-$(New-Guid)" -AsPlainText -Force
    $new = "$tmp/repo/scripts/new-update-key.ps1"

    Check (@(Get-TrustedUpdateKeys "$tmp/repo").Count -eq 0) '尚未生成时没有可信公钥'
    foreach ($n in 'primary', 'backup') { & $new -Name $n -OutDir "$tmp/keys" -Passphrase $pass | Out-Null }
    $trusted = @(Get-TrustedUpdateKeys "$tmp/repo")
    Check ($trusted.Count -eq 2 -and $trusted[0] -ne $trusted[1]) '生成两把不同的密钥并写入公钥'
    Check (Test-Throws { & $new -Name primary -OutDir "$tmp/keys" -Passphrase $pass } '已存在') '不覆盖已有私钥'
    Check (Test-Throws { & $new -Name primary -OutDir $tmp -Passphrase $pass } '已有 primary 公钥') '不替换已有公钥'
    Check (Test-Throws { & $new -Name primary -OutDir "$root/scripts" -Passphrase $pass -Force } 'Git 仓库') '私钥不能写进仓库'
    Check (Test-Throws { & $new -Name primary -OutDir $tmp -Passphrase (ConvertTo-SecureString 'short' -AsPlainText -Force) -Force } '太短') '拒绝过短的口令'

    $pem = "$tmp/keys/taskmanagerlite-update-primary.pem"
    Check ((Get-Content $pem -TotalCount 1) -match 'ENCRYPTED PRIVATE KEY') '私钥文件已加密'
    Check (Test-Throws { Read-UpdateKey $pem $wrong } '口令错误') '口令错误时拒绝'
    $key = Read-UpdateKey $pem $pass
    Set-Content "$tmp/setup.exe" 'x'
    $files = @(New-UpdateManifest "$tmp/setup.exe" '1.2.3' $key $trusted $tmp)
    Check ($files.Count -eq 2 -and (Get-Content $files[0] -Raw | ConvertFrom-Json).installer -eq 'TaskManagerLite-1.2.3-setup.exe') '生成清单与签名并回验'
    Check (Test-Throws { New-UpdateManifest "$tmp/setup.exe" '1.2.3' $key @($trusted[1]) $tmp } '回验失败') '公钥不匹配时中止'
    $key.Dispose()
} finally {
    if (Test-Path $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force }
}
if ($failed) { "失败 $failed 项"; exit 1 }
'全部通过'
