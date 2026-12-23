# 用于会粘贴或复制的桌面测试。剪贴板对象可能延迟提供数据，改写前逐个取出原始格式。
Add-Type -AssemblyName System.Windows.Forms

function Save-TestClipboard {
    if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') {
        throw '剪贴板测试需要使用 pwsh -STA 运行'
    }
    $source = [Windows.Forms.Clipboard]::GetDataObject()
    if ($null -eq $source) { return $null }
    $copy = [Windows.Forms.DataObject]::new()
    foreach ($format in $source.GetFormats($false)) {
        $value = $source.GetData($format, $false)
        # WinForms 可能只在对应的托管图像格式中提供实际像素。
        if ($null -eq $value -and $format -eq [Windows.Forms.DataFormats]::Bitmap) {
            $value = $source.GetData($format, $true)
        }
        if ($null -eq $value) { throw '无法完整备份剪贴板，已在改写前停止测试' }
        $copy.SetData($format, $false, $value)
    }
    return $copy
}

function Restore-TestClipboard($copy) {
    if ($null -eq $copy -or $copy.GetFormats($false).Length -eq 0) {
        [Windows.Forms.Clipboard]::Clear()
    } else {
        [Windows.Forms.Clipboard]::SetDataObject($copy, $true, 10, 100)
    }
}
