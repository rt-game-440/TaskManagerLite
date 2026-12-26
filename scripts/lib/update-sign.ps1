# 更新清单的签名（ADR 0011）：ECDSA P-256 + SHA-256。dot-source 使用，需要 PowerShell 7。
# 公钥是 X‖Y、签名是 r‖s，均为十六进制文本，与 crates/core/src/update/manifest.rs 一致。

function Get-UpdatePublicKey([System.Security.Cryptography.ECDsa]$key) {
    $q = $key.ExportParameters($false).Q
    [Convert]::ToHexString([byte[]]($q.X + $q.Y)).ToLower()
}

# 读取带口令的私钥 PEM；口令错误时抛出。
function Read-UpdateKey([string]$path, [securestring]$passphrase) {
    $key = [System.Security.Cryptography.ECDsa]::Create()
    try {
        $key.ImportFromEncryptedPem((Get-Content $path -Raw), (ConvertFrom-SecureString $passphrase -AsPlainText))
    } catch {
        $key.Dispose()
        throw '无法读取更新私钥：口令错误，或文件不是带口令的私钥'
    }
    if ($key.ExportParameters($false).Curve.Oid.FriendlyName -notin 'nistP256', 'ECDSA_P256') { throw '更新私钥不是 P-256' }
    $key
}

# 源码里内置的公钥（日常、备用）；尚未生成的跳过。
function Get-TrustedUpdateKeys([string]$root) {
    foreach ($name in 'primary', 'backup') {
        Get-Content "$root/crates/core/update-keys/$name.pub" | Where-Object { $_ -match '^[0-9a-fA-F]{128}$' } |
            Select-Object -First 1 | ForEach-Object ToLower
    }
}

# 在 $outDir 写出 update.json 与 update.json.sig，并用 $trusted 里的公钥回验；返回两个文件的路径。
function New-UpdateManifest([string]$installer, [string]$version, [System.Security.Cryptography.ECDsa]$key, [string[]]$trusted, [string]$outDir) {
    $manifest = [ordered]@{
        format = 1; product = 'TaskManagerLite'; version = $version; installer = "TaskManagerLite-$version-setup.exe"
        size = (Get-Item $installer).Length; sha256 = (Get-FileHash $installer -Algorithm SHA256).Hash.ToLower()
    }
    $json = Join-Path (Resolve-Path $outDir).Path 'update.json'
    [IO.File]::WriteAllText($json, ($manifest | ConvertTo-Json) + "`n")
    $sha = [System.Security.Cryptography.HashAlgorithmName]::SHA256
    $sig = $key.SignData([IO.File]::ReadAllBytes($json), $sha)
    [IO.File]::WriteAllText("$json.sig", [Convert]::ToHexString($sig).ToLower() + "`n")

    # 从磁盘重新读取再验，确认上传的正是能被程序接受的内容。
    $data = [IO.File]::ReadAllBytes($json)
    $sig = [Convert]::FromHexString((Get-Content "$json.sig" -Raw).Trim())
    $ok = $false
    foreach ($hex in $trusted) {
        $q = [Convert]::FromHexString($hex)
        $point = [System.Security.Cryptography.ECPoint]::new()
        $point.X = [byte[]]$q[0..31]
        $point.Y = [byte[]]$q[32..63]
        $p = [System.Security.Cryptography.ECParameters]::new()
        $p.Curve = [System.Security.Cryptography.ECCurve+NamedCurves]::nistP256
        $p.Q = $point
        $public = [System.Security.Cryptography.ECDsa]::Create($p)
        if ($public.VerifyData($data, $sig, $sha)) { $ok = $true }
        $public.Dispose()
    }
    if (-not $ok) { throw '更新清单回验失败：签名与源码里的公钥不匹配' }
    $json, "$json.sig"
}
