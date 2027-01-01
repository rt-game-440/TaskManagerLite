# 用法：pwsh scripts/build-portable.ps1 -Build
#Requires -Version 7
param([string]$Version, [switch]$Build)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/..").Path
if ($Build) {
    cargo build --locked --manifest-path "$root/Cargo.toml" -p tml-app --release
    if ($LASTEXITCODE) { throw 'release 构建失败' }
}
if (!$Version) {
    $Version = (cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" | ConvertFrom-Json).packages |
        Where-Object name -eq 'tml-app' | Select-Object -ExpandProperty version
    if (!$Version) { throw '未能读取 tml-app 版本' }
}

$exe = "$root/target/release/TaskManagerLite.exe"
if ([Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($exe)).Contains('TML_UPDATE_BASE')) {
    throw '不能打包启用了 update-test 的程序'
}
$out = [IO.Directory]::CreateDirectory("$root/target/installer").FullName
$zip = "$out/TaskManagerLite-$Version-portable.zip"
# 只收入分发文件，避免夹带构建目录里的日志和本地设置。
Compress-Archive -LiteralPath $exe, "$root/installer/TaskManagerLite.portable.txt", "$root/LICENSE" -DestinationPath $zip -Force
$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLower()
Set-Content -LiteralPath "$zip.sha256" -Value "$hash  $(Split-Path $zip -Leaf)" -Encoding utf8NoBOM
"便携版 $zip"
"SHA256 $hash"
