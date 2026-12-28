# 发布前 BB-03。只在 VMware 的 Windows 客户机以管理员运行。
# pwsh -NoProfile -File scripts/test-export-full-disk.ps1 [-Exe ...]
# 新建固定 64 MiB 的 VHD，挂为临时文件夹，不分配盘符，不接收外部磁盘号或挂载点。
# 脚本使用应用已有的 --export-csv 入口，按文件内容和日志判断结果。
param([string]$Exe = "$PSScriptRoot/../target/release/TaskManagerLite.exe")

$ErrorActionPreference = 'Stop'
$binary = (Resolve-Path -LiteralPath $Exe).Path
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
if (!([Security.Principal.WindowsPrincipal]::new($identity)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
    (Get-CimInstance Win32_ComputerSystem).Model -notlike 'VMware*') {
    throw '请在空闲的 VMware Windows 客户机中以管理员运行。'
}
$system = $env:SystemDrive
if ($system -notmatch '^[A-Z]:$' -or (Get-PSDrive $system[0]).Free -lt 1GB) { throw '需要至少 1 GiB 可用空间' }
$id = 'tml-csv-' + [guid]::NewGuid().ToString('N')
$root = Join-Path ($system + '\') $id
$mount = Join-Path $root 'card'
$img = Join-Path $root 'empty.vhd'
$label = 'TML' + $id.Substring(8, 8)
$before = @(Get-Disk | ForEach-Object { $_.Number })
$saved = @{}
foreach ($key in 'TML_INSTANCE_ID','TML_LOG_DIR','TML_SETTINGS_DIR','TML_LANG') {
    $saved[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
}
$failed = 0
$created = $false
$mounted = $false

# 磁盘对象始终由新建文件反查，核对系统盘、启动盘、大小和原有设备编号。
function Get-TestDisk {
    $mapping = Get-DiskImage -ImagePath $img
    $found = @($mapping | Get-Disk)
    if ($found.Count -ne 1 -or !$mapping.Attached -or $mapping.ImagePath -ne $img -or
        $mapping.Size -ne 64MB -or $found[0].Size -ne 64MB -or $found[0].Number -in $before -or
        $found[0].IsBoot -or $found[0].IsSystem -or $found[0].IsOffline -or $found[0].IsReadOnly -or
        $mapping.DevicePath -ne ('\\.\PhysicalDrive' + $found[0].Number) -or $found[0].Number -lt 1) {
        throw '无法确认本次新建的测试磁盘'
    }
    $found[0]
}

function Get-Remaining {
    $current = Get-Volume -FilePath ($mount + '\')
    if (!$volume.UniqueId -or $current.UniqueId -ne $volume.UniqueId -or $current.FileSystemLabel -ne $label -or
        $current.Size -gt 64MB -or $null -eq $current.SizeRemaining -or $current.SizeRemaining -gt 64MB) {
        throw '挂载点未指向本次创建的小盘'
    }
    [long]$current.SizeRemaining
}

function Test-Export([string]$case, [string]$mode, [string]$file, [bool]$full) {
    $env:TML_LOG_DIR = Join-Path $root $case
    $free = Get-Remaining
    if ($full -ne ($free -eq 0)) { throw '磁盘空余空间与用例条件不符' }
    $target = Join-Path $mount $file
    $existed = Test-Path -LiteralPath $target -PathType Leaf
    $hash = if ($existed) { (Get-FileHash -LiteralPath $target).Hash }
    $size = if ($existed) { (Get-Item -LiteralPath $target).Length } else { '无' }
    $proc = Start-Process -FilePath $binary -ArgumentList '--export-csv', ('"{0}={1}"' -f $mode,$target) -PassThru
    try {
        if (!$proc.WaitForExit(25000)) { throw '导出超时' }
        $log = (Get-ChildItem -LiteralPath $env:TML_LOG_DIR -Filter '*.log' -File | Get-Content -Encoding UTF8 -Raw) -join ' '
        $exists = Test-Path -LiteralPath $target -PathType Leaf
        $newSize = if ($exists) { (Get-Item -LiteralPath $target).Length } else { '无' }
        $result = [regex]::Match($log, '导出 (进程列表|性能快照) (失败 错误码=\d+|成功 行=\d+ 列=\d+)').Value
        if ($full) {
            $ok = $result -match '失败 错误码=112$' -and $exists -eq $existed
            if ($exists) { $ok = $ok -and $hash -eq (Get-FileHash -LiteralPath $target).Hash }
        } else {
            $ok = $proc.ExitCode -eq 0 -and $result -match '成功 行=' -and $exists -and $newSize -gt 0 -and
                @(Import-Csv -LiteralPath $target -Encoding UTF8).Count -gt 0 -and $hash -ne (Get-FileHash -LiteralPath $target).Hash
        }
        $status = if ($ok) { '通过' } else { $script:failed++; '失败' }
        "$status $case，剩余 $free 字节，文件 $size → $newSize，$result"
    } finally {
        if (!$proc.HasExited) { $proc.Kill(); $proc.WaitForExit() }
        $proc.Dispose()
    }
}

New-Item -ItemType Directory -Path $root | Out-Null
try {
    $env:TML_INSTANCE_ID = $id
    $env:TML_LANG = 'zh'
    $env:TML_SETTINGS_DIR = Join-Path $root 'settings'
    New-Item -ItemType Directory -Path $env:TML_SETTINGS_DIR | Out-Null
    New-Item -ItemType Directory -Path $mount | Out-Null
    $spec = Join-Path $root 'create.txt'
    # DiskPart 仅创建新的固定大小文件，不选择或操作任何物理磁盘。
    [IO.File]::WriteAllText($spec, ('create vdisk file="' + $img + '" maximum=64 type=fixed' + "`r`nexit`r`n"), [Text.Encoding]::ASCII)
    $null = & "$env:SystemRoot\system32\diskpart.exe" /s $spec
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $img -PathType Leaf) -or
        (Get-Item -LiteralPath $img).Length -ne (64MB + 512)) { throw '创建映像失败' }
    $created = $true
    Mount-DiskImage -ImagePath $img -NoDriveLetter | Out-Null
    $disk = Get-TestDisk
    if ($disk.PartitionStyle -ne 'RAW' -or $disk.NumberOfPartitions -ne 0) { throw '映像不是空白盘' }
    Initialize-Disk -InputObject $disk -PartitionStyle MBR -Confirm:$false
    $part = New-Partition -InputObject (Get-TestDisk) -UseMaximumSize
    if ($part.DiskNumber -ne (Get-TestDisk).Number -or $part.PartitionNumber -ne 1 -or $part.IsBoot -or
        $part.IsSystem -or $part.Size -lt 60MB -or $part.Size -gt 64MB) { throw '映像分区不匹配' }
    $volume = Format-Volume -Partition $part -FileSystem NTFS -NewFileSystemLabel $label -Confirm:$false
    $part = Get-TestDisk | Get-Partition
    if (@($part).Count -ne 1 -or $volume.FileSystemLabel -ne $label) { throw '卷标或分区不匹配' }
    Add-PartitionAccessPath -InputObject $part -AccessPath ($mount + '\')
    $mounted = $true
    if ((Get-Remaining) -lt 1MB) { throw '空白盘可用空间异常' }
    foreach ($file in 'baseline.csv','process.csv','performance.csv') {
        [IO.File]::WriteAllText((Join-Path $mount $file), "编号,内容`r`n1,原报表`r`n", [Text.UTF8Encoding]::new($true))
    }
    Test-Export '正常覆盖对照' 'process' 'baseline.csv' $false
    $filler = Join-Path $mount 'filler.dat'
    $stream = [IO.File]::Open($filler,'CreateNew','ReadWrite','None')
    try {
        for ($i = 0; $i -lt 4; $i++) {
            $free = Get-Remaining
            if ($free -eq 0) { break }
            if ($free -lt 4096 -or $stream.Length + $free -gt 64MB) { throw '填充文件超出测试盘限制' }
            $stream.SetLength($stream.Length + $free)
            $stream.Flush($true)
        }
        Test-Export '满盘覆盖进程列表' 'process' 'process.csv' $true
        Test-Export '满盘覆盖性能快照' 'performance' 'performance.csv' $true
        Test-Export '满盘新建文件' 'process' 'new.csv' $true
    } finally { $stream.Dispose() }
    [void](Get-Remaining)
    Remove-Item -LiteralPath $filler
    Test-Export '释放空间后重试' 'process' 'process.csv' $false
} finally {
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process') }
    if ($created -and (Get-DiskImage -ImagePath $img).Attached) {
        try {
            if ($mounted) {
                $own = Get-TestDisk | Get-Partition
                if (@($own).Count -eq 1 -and $own.AccessPaths -contains ($mount + '\')) {
                    Remove-PartitionAccessPath -InputObject $own -AccessPath ($mount + '\') -Confirm:$false
                }
            }
        } finally { Dismount-DiskImage -ImagePath $img | Out-Null }
    }
    $resolved = (Resolve-Path -LiteralPath $root).Path
    if ($resolved -ne (Join-Path ($system + '\') $id) -or ($created -and (Get-DiskImage -ImagePath $img).Attached) -or
        ((Get-Item -LiteralPath $resolved -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        @(Get-ChildItem -LiteralPath $resolved -Recurse -Force -Attributes ReparsePoint).Count) {
        throw '临时目录或挂载状态异常，停止清理'
    }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
if ($failed) { "失败 $failed 项"; exit 1 }
'全部通过'
