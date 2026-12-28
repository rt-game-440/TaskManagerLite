# 私钥以文本形式存在密码管理器里时的发布入口：从剪贴板读私钥，临时落盘后调用 release.ps1，结束即删除。
# 用法：pwsh scripts/release-from-clipboard.ps1 [-DryRun]
#Requires -Version 7
param([switch]$DryRun)

$ErrorActionPreference = 'Stop'
$label = 'ENCRYPTED PRIVATE KEY'
Write-Host '现在去密码管理器复制整段私钥（含 BEGIN 和 END 两行）。只复制，不要粘贴到这里，复制后脚本自动继续。'
$deadline = (Get-Date).AddMinutes(5)
while ("$(Get-Clipboard -Raw)" -notmatch "(?s)-----BEGIN $label-----(.*?)-----END $label-----") {
    if ((Get-Date) -gt $deadline) { throw "5 分钟内剪贴板里没有出现完整的带口令私钥，已退出" }
    Start-Sleep -Milliseconds 500
}
Write-Host '已读到私钥，剪贴板会清空。'
# 密码管理器的单行字段会丢掉换行，按 PEM 格式重新排版。
$body = $Matches[1] -replace '\s|\\n|\\r'
$pem = @("-----BEGIN $label-----") + ($body -split '(.{64})' -ne '') + "-----END $label-----"
$key = Join-Path ([IO.Path]::GetTempPath()) "tml-update-key-$PID.pem"
try {
    Set-Content $key $pem -Encoding utf8NoBOM
    Set-Clipboard ' '
    & "$PSScriptRoot/release.ps1" -UpdateKey $key -DryRun:$DryRun
} finally {
    Remove-Item $key -ErrorAction SilentlyContinue
}
