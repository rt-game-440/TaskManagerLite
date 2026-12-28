# 本地行覆盖率。跳过会改写系统剪贴板的测试与默认忽略的交互桌面测试。
# 依赖：rustup component add llvm-tools-preview；cargo install cargo-llvm-cov --locked
# 用法：pwsh scripts/coverage.ps1 [-Skip <测试名>,…]
# 失败的测试程序以 ExitProcess 退出，不写计数数据，这时覆盖率会严重偏低；用 -Skip 排除后重跑。
param([string[]]$Skip = @())
Set-Location "$PSScriptRoot/.."
$lcov = 'target/coverage.lcov'
cargo llvm-cov clean --workspace
$skips = @('clipboard::tests::text_round_trips_through_the_clipboard') + $Skip | ForEach-Object { '--skip', $_ }
cargo llvm-cov --no-report --no-fail-fast --locked -p tml-core -p tml-app -- @skips
$tests = $LASTEXITCODE
cargo llvm-cov report -p tml-core -p tml-app --lcov --output-path $lcov
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
python -X utf8 scripts/coverage.py $lcov
if ($tests -ne 0) { Write-Host "注意：有测试失败（退出码 $tests），上面的覆盖率不完整"; exit $tests }
