# 构建应用内更新的端到端测试包（ADR 0011）：启用 update-test 特性的程序、旧版测试安装包、新版更新文件，以及模拟发布的各场景文件。
# 签名用只在本次运行中存在的临时密钥，公钥编译进测试程序；不使用、也不接触正式密钥。
# 测试包可复制到虚拟机，用其中的 run.ps1（scripts/test-update-install.ps1）执行，那边不需要 PowerShell 7 和 Inno Setup。
# 用法：pwsh scripts/build-update-test.ps1 [-Out target/update-test/bundle]
#Requires -Version 7
param([string]$Out = "$PSScriptRoot/../target/update-test/bundle")

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/..").Path
. "$PSScriptRoot/lib/update-sign.ps1"
$id = "update-$(Get-Random)"
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path

$key = [System.Security.Cryptography.ECDsa]::Create([System.Security.Cryptography.ECCurve+NamedCurves]::nistP256)
$public = Get-UpdatePublicKey $key
$old = (cargo metadata --locked --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" | ConvertFrom-Json).packages |
    Where-Object name -eq 'tml-app' | Select-Object -ExpandProperty version
if ($LASTEXITCODE -or -not $old) { throw '无法读取当前程序版本' }
$new = '99.0.0'
$exe = "$root/target/update-test/release/TaskManagerLite.exe"
# 新版在独立的源码副本中编译，程序本身与安装登记必须同步升级。
$copy = Join-Path $root "target/update-test/$id"
New-Item -ItemType Directory -Path $copy | Out-Null
# 只为缩短构建时间关掉 LTO；单独的目标目录避免与正式产物混淆。
$vars = @{ TML_UPDATE_TEST_KEY = $public; CARGO_TARGET_DIR = "$root/target/update-test"; CARGO_PROFILE_RELEASE_LTO = 'off'; CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16' }
$saved = @{}
foreach ($k in $vars.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $vars[$k]) }
try {
    Copy-Item -LiteralPath "$root/crates", "$root/assets" -Destination $copy -Recurse
    foreach ($file in 'Cargo.toml', 'Cargo.lock') {
        $data = Get-Content -LiteralPath "$root/$file" -Raw -Encoding utf8
        $pattern = if ($file -eq 'Cargo.toml') { '(?m)^version = "' } else { '(?<=name = "tml-(?:app|core)"\r?\n)version = "' }
        $data -replace ($pattern + [regex]::Escape($old) + '"'), "version = `"$new`"" |
            Set-Content -LiteralPath "$copy/$file" -NoNewline -Encoding utf8NoBOM
    }
    foreach ($v in $old, $new) {
        $src = if ($v -eq $old) { $root } else { $copy }
        cargo build --locked --release -p tml-app --features update-test --manifest-path "$src/Cargo.toml"
        if ($LASTEXITCODE) { throw "测试构建失败 $v" }
        if ((Get-Item -LiteralPath $exe).VersionInfo.ProductVersion -ne $v) { throw "程序版本与安装包不一致 $v" }
        if ($v -eq $old) { & "$PSScriptRoot/build-installer.ps1" -Exe $exe -Version $v -TestId $id | Out-Null }
        else { Copy-Item -LiteralPath $exe "$Out/new.bin" }
    }
} finally {
    foreach ($k in $saved.Keys) { if ($null -eq $saved[$k]) { Remove-Item "Env:$k" } else { Set-Item "Env:$k" $saved[$k] } }
    if ((Resolve-Path -LiteralPath $copy).Path -eq (Join-Path $root "target\update-test\$id")) {
        Remove-Item -LiteralPath $copy -Recurse -Force
    }
}
Copy-Item "$root/target/installer/TaskManagerLite-$old-setup-test.exe" "$Out/old-setup.exe"

$payload = "TaskManagerLite-$new-update.bin"
# 每个场景是一个目录：latest.json 模拟发布接口，v99.0.0 下是发布文件。
function New-Scene($name) {
    $dir = "$Out/www/$name/v$new"
    New-Item -ItemType Directory -Force $dir | Out-Null
    Copy-Item "$Out/new.bin" "$dir/$payload"
    New-UpdateManifest "$dir/$payload" $new $key @($public) $dir | Out-Null
    @{ tag_name = "v$new"; name = ''; body = '模拟发布说明'; html_url = '' } | ConvertTo-Json |
        Set-Content "$Out/www/$name/latest.json" -Encoding utf8NoBOM
    $dir
}
New-Scene 'ok' | Out-Null
$dir = New-Scene 'badsig'
Add-Content "$dir/update.json" ' '
$dir = New-Scene 'corrupt'
$bytes = [IO.File]::ReadAllBytes("$dir/$payload")
$middle = [int]($bytes.Length / 2)
$bytes[$middle] = $bytes[$middle] -bxor 1
[IO.File]::WriteAllBytes("$dir/$payload", $bytes)
$dir = New-Scene 'missing'
Remove-Item "$dir/update.json.sig"
$dir = New-Scene 'missing-manifest'
Remove-Item "$dir/update.json"
Remove-Item -LiteralPath "$Out/new.bin"

@{ id = $id; old = $old; new = $new } | ConvertTo-Json | Set-Content "$Out/bundle.json" -Encoding utf8NoBOM
Get-Content -LiteralPath "$PSScriptRoot/test-update-install.ps1" -Raw -Encoding utf8 |
    Set-Content -LiteralPath "$Out/run.ps1" -Encoding utf8BOM -NoNewline
"测试包：$Out"
