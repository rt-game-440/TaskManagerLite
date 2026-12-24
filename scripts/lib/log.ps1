# 读应用日志。

# 目录里第一个日志文件的全文；还没有日志时返回空串。
function Read-FirstLog($dir) {
    $f = Get-ChildItem $dir -Filter *.log -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($f) { Get-Content $f.FullName -Raw -Encoding utf8 } else { '' }
}

# 目录里全部日志文件的全文拼接（不递归）。
function Read-AllLogs($dir) {
    $t = ''
    Get-ChildItem $dir -Filter *.log -ErrorAction SilentlyContinue | ForEach-Object {
        $t += (Get-Content $_.FullName -Raw -Encoding utf8)
    }
    $t
}

# $app.LogDir 里最后写入的日志，按行返回。
function Log-Lines($app) {
    $log = Get-ChildItem $app.LogDir -Filter *.log | Sort-Object LastWriteTime | Select-Object -Last 1
    (Get-Content $log.FullName -Raw -Encoding utf8) -split "`r?`n"
}

# 取一行日志里“键=值”的值（到下一个空白为止）；没有该键返回空串。
function Word($line, $key) { if ($line -match "$key=(\S+)") { $Matches[1] } else { '' } }
