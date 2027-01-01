# 本地发布：测试 → release 构建 → 安装包、便携包、SHA256、应用内更新文件与已签名的更新清单 → 创建 v<版本> 标签和 GitHub Release。
# 发布前先更新 Cargo.toml 的工作区版本，提交并推送到 main。需要 PowerShell 7、gh（已登录）和 Inno Setup 6。
# 更新清单用日常私钥签名（ADR 0011，用 scripts/new-update-key.ps1 生成），开始时会询问私钥口令。
# 用法：pwsh scripts/release.ps1 -UpdateKey <私钥.pem> [-Tag v0.5.0-rc.1]
#       pwsh scripts/release.ps1 -DryRun [-UpdateKey <私钥.pem>]
#Requires -Version 7
param(
    # 只测试和打包，不打标签、不发布，也不检查分支状态。
    [switch]$DryRun,
    # 默认 v<Cargo 版本>；预发布版传带后缀的标签，版本号部分须与 Cargo 一致。
    [string]$Tag,
    # 更新签名私钥；默认取环境变量 TML_UPDATE_KEY。试跑时可以不给，此时不签名。
    [string]$UpdateKey = $env:TML_UPDATE_KEY
)

$ErrorActionPreference = 'Stop'
Set-Location (Resolve-Path "$PSScriptRoot/..")
. "$PSScriptRoot/lib/update-sign.ps1"

function Invoke-Checked([string]$What, [scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE) { throw "$What 失败（退出码 $LASTEXITCODE）" }
}

$cargoVersion = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages |
    Where-Object name -eq 'tml-app' | Select-Object -ExpandProperty version
if (-not $Tag) { $Tag = "v$cargoVersion" }
$version = $Tag.TrimStart('v')
if (-not $Tag.StartsWith('v') -or ($version -ne $cargoVersion -and -not $version.StartsWith("$cargoVersion-"))) {
    throw "标签 $Tag 与 Cargo 版本 $cargoVersion 不一致"
}

# 先把会导致发布失败或发错内容的情况查完，再开始耗时的构建。
if (-not $DryRun) {
    if ((git branch --show-current) -ne 'main') { throw '请在 main 分支发布' }
    if (git status --porcelain --untracked-files=no) { throw '有未提交的改动' }
    if (git status --porcelain -- crates installer assets) { throw '源码目录里有未提交的文件' }
    Invoke-Checked '拉取远程' { git fetch --quiet --tags origin }
    $head = git rev-parse HEAD
    if ($head -ne (git rev-parse origin/main)) { throw '本地 main 与 origin/main 不一致，请先推送或拉取' }
    if (git tag --list $Tag) { throw "标签 $Tag 已存在" }
    Invoke-Checked '检查 gh 登录' { gh auth status | Out-Null }
    $remote = gh workflow list --all --json 'path,state' | ConvertFrom-Json |
        Where-Object path -eq '.github/workflows/release.yml'
    if ($remote.state -eq 'active') { throw '远程 Release 工作流仍启用，会重复发布：gh workflow disable release.yml' }
}

$signer = $null
if ($UpdateKey) {
    $signer = Read-UpdateKey $UpdateKey (Read-Host '更新私钥口令' -AsSecureString)
    $trusted = @(Get-TrustedUpdateKeys $PWD)
    if ($trusted.Count -ne 2 -or $trusted[0] -eq $trusted[1]) { throw '源码里需要两把不同的更新公钥：先用 scripts/new-update-key.ps1 生成日常与备用密钥' }
    if ((Get-UpdatePublicKey $signer) -notin $trusted) { throw '源码里没有这把私钥对应的公钥' }
} elseif (-not $DryRun) {
    throw '缺少更新私钥：用 -UpdateKey 或环境变量 TML_UPDATE_KEY 指定'
}

Invoke-Checked '翻译检查' { python -X utf8 scripts/i18n.py check }
Invoke-Checked '测试' { cargo test --locked -p tml-core -p tml-app }
Invoke-Checked 'release 构建' { cargo build --locked -p tml-app --release }
# 测试构建信任测试公钥、允许改写下载地址，绝不能发布。
$bytes = [IO.File]::ReadAllBytes((Resolve-Path 'target/release/TaskManagerLite.exe'))
if ([Text.Encoding]::Latin1.GetString($bytes).Contains('TML_UPDATE_BASE')) { throw 'release 产物启用了 update-test 特性' }
& "$PSScriptRoot/build-installer.ps1" -Version $version
& "$PSScriptRoot/build-portable.ps1" -Version $version
$portable = "target/installer/TaskManagerLite-$version-portable.zip"

# 文件名与 scripts/winget-manifest.ps1 里的 InstallerUrl 一致。
$asset = "target/installer/TaskManagerLite-$version-setup.exe"
$hash = (Get-FileHash $asset -Algorithm SHA256).Hash.ToLower()
Set-Content "$asset.sha256" "$hash  $(Split-Path $asset -Leaf)" -Encoding utf8NoBOM

# 应用内更新只替换主程序（ADR 0011），清单签的是这一份。
$manifest = @()
if ($signer) {
    $payload = "target/installer/TaskManagerLite-$version-update.bin"
    Copy-Item target/release/TaskManagerLite.exe $payload -Force
    $manifest = @($payload) + @(New-UpdateManifest $payload $version $signer $trusted (Split-Path $asset))
}

if ($DryRun) {
    "试跑完成，未发布：$asset"
    "SHA256 $hash"
    "更新清单：$(if ($manifest) { '已签名并回验' } else { '未签名（没有指定私钥）' })"
    return
}

$flags = @('--generate-notes', '--target', $head)
if ($version.Contains('-')) { $flags += '--prerelease' }
# 标签由 gh 随 Release 一起在远程创建：这一步失败时不会留下孤立的标签，可直接重跑。
Invoke-Checked '发布' { gh release create $Tag $asset "$asset.sha256" $portable "$portable.sha256" @manifest --title "TaskManagerLite $Tag" @flags }
Invoke-Checked '同步标签' { git fetch --quiet --tags origin }
