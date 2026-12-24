# 本地发布：测试 → release 构建 → 安装包与 SHA256 → 创建 v<版本> 标签和 GitHub Release。
# 发布前先更新 Cargo.toml 的工作区版本，提交并推送到 main。需要 PowerShell 7、gh（已登录）和 Inno Setup 6。
# 用法：pwsh scripts/release.ps1 [-DryRun] [-Tag v0.5.0-rc.1]
#Requires -Version 7
param(
    # 只测试和打包，不打标签、不发布，也不检查分支状态。
    [switch]$DryRun,
    # 默认 v<Cargo 版本>；预发布版传带后缀的标签，版本号部分须与 Cargo 一致。
    [string]$Tag
)

$ErrorActionPreference = 'Stop'
Set-Location (Resolve-Path "$PSScriptRoot/..")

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

Invoke-Checked '翻译检查' { python -X utf8 scripts/i18n.py check }
Invoke-Checked '测试' { cargo test --locked -p tml-core -p tml-app }
Invoke-Checked 'release 构建' { cargo build --locked -p tml-app --release }
& "$PSScriptRoot/build-installer.ps1" -Version $version

# 文件名与 scripts/winget-manifest.ps1 里的 InstallerUrl 一致。
$asset = "target/installer/TaskManagerLite-$version-setup.exe"
$hash = (Get-FileHash $asset -Algorithm SHA256).Hash.ToLower()
Set-Content "$asset.sha256" "$hash  $(Split-Path $asset -Leaf)" -Encoding utf8NoBOM

if ($DryRun) {
    "试跑完成，未发布：$asset"
    "SHA256 $hash"
    return
}

$flags = @('--generate-notes', '--target', $head)
if ($version.Contains('-')) { $flags += '--prerelease' }
# 标签由 gh 随 Release 一起在远程创建：这一步失败时不会留下孤立的标签，可直接重跑。
Invoke-Checked '发布' { gh release create $Tag $asset "$asset.sha256" --title "TaskManagerLite $Tag" @flags }
Invoke-Checked '同步标签' { git fetch --quiet --tags origin }
