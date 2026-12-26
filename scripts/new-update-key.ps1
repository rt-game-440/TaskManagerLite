# 生成一把更新签名密钥（ADR 0011）：带口令的私钥写到仓库以外的目录，公钥写进源码。
# 日常密钥（primary）放在发布用的电脑上并另存离线备份；备用密钥（backup）只离线保存，不与日常密钥放在一起。
# 用法：pwsh scripts/new-update-key.ps1 -Name primary|backup -OutDir <仓库以外的目录> [-Force]
#Requires -Version 7
param(
    [Parameter(Mandatory)][ValidateSet('primary', 'backup')][string]$Name,
    [Parameter(Mandatory)][string]$OutDir,
    # 源码里已有这把公钥时仍然替换：只在更换密钥时使用，替换后的版本不再信任旧私钥。
    [switch]$Force,
    # 供自动测试传入；平时不给，由脚本询问两次。
    [securestring]$Passphrase
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/..").Path
. "$PSScriptRoot/lib/update-sign.ps1"

$dir = (Resolve-Path $OutDir).Path
if (git -C $dir rev-parse --show-toplevel 2>$null) { throw '私钥不能放在 Git 仓库里，请换一个目录' }
$private = Join-Path $dir "taskmanagerlite-update-$Name.pem"
if (Test-Path $private) { throw "已存在：$private" }
$public = "$root/crates/core/update-keys/$Name.pub"
if (-not $Force -and (Select-String -Quiet '^[0-9a-fA-F]{128}$' $public)) { throw "源码里已有 $Name 公钥；确实要更换时加 -Force" }

$pass = $Passphrase ? $Passphrase : (Read-Host '设置私钥口令（至少 12 个字符）' -AsSecureString)
if ($pass.Length -lt 12) { throw '口令太短' }
$again = $Passphrase ? $Passphrase : (Read-Host '再输入一次' -AsSecureString)
if ((ConvertFrom-SecureString $pass -AsPlainText) -cne (ConvertFrom-SecureString $again -AsPlainText)) { throw '两次输入的口令不一致' }

$key = [System.Security.Cryptography.ECDsa]::Create([System.Security.Cryptography.ECCurve+NamedCurves]::nistP256)
$pbe = [System.Security.Cryptography.PbeParameters]::new('Aes256Cbc', 'SHA256', 600000)
[IO.File]::WriteAllText($private, $key.ExportEncryptedPkcs8PrivateKeyPem((ConvertFrom-SecureString $pass -AsPlainText), $pbe) + "`n")
# 写入公钥之前先确认私钥文件能用刚才的口令读回来。
$saved = Read-UpdateKey $private $pass
if ((Get-UpdatePublicKey $saved) -ne (Get-UpdatePublicKey $key)) { throw '私钥回读不一致' }
[IO.File]::WriteAllText($public, "# $Name 公钥（P-256，X‖Y），由 scripts/new-update-key.ps1 写入。`n$(Get-UpdatePublicKey $key)`n")

"私钥：$private"
"公钥已写入 crates/core/update-keys/$Name.pub，请提交这个文件。"
'请立即把私钥另存一份离线备份，并妥善保管口令：两者缺一都无法再签发更新。'
