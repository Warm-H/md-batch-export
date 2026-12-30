# 一键打包发布脚本：构建 Release 并生成免安装分发目录 + ZIP 压缩包
# 用法：.\package.ps1
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location -LiteralPath $root

# 1. 从 Cargo.toml 读取版本号
$ver = (Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $ver) { $ver = "3.1.0" }

# 2. 若尚无 release exe 或要求重编，可先跑 build.ps1
$exe = Join-Path $root "target\release\typora_batch.exe"
if (-not (Test-Path -LiteralPath $exe)) {
    Write-Host "[package.ps1] 未找到 release 产物，开始构建..." -ForegroundColor Cyan
    & (Join-Path $root "build.ps1") build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$distRoot = Join-Path $root "dist"
$pkgName = "Markdown批量导出Typora版_v$ver"
$pkgDir = Join-Path $distRoot $pkgName
$zipPath = Join-Path $distRoot "$pkgName.zip"

if (Test-Path -LiteralPath $pkgDir) { Remove-Item -LiteralPath $pkgDir -Recurse -Force }
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
New-Item -ItemType Directory -Force -Path $pkgDir | Out-Null

Copy-Item -LiteralPath $exe -Destination (Join-Path $pkgDir "Markdown批量导出Typora版.exe") -Force
foreach ($doc in @("使用说明.txt", "README.md", "LICENSE", "THIRD_PARTY_LICENSES.md")) {
    $srcDoc = Join-Path $root $doc
    if (Test-Path -LiteralPath $srcDoc) {
        Copy-Item -LiteralPath $srcDoc -Destination (Join-Path $pkgDir $doc) -Force
    }
}

Compress-Archive -Path (Join-Path $pkgDir "*") -DestinationPath $zipPath -Force
$fi = Get-Item -LiteralPath $zipPath
Write-Host ("[package.ps1] 打包完成：{0} ({1:N2} MB)" -f $zipPath, ($fi.Length / 1MB)) -ForegroundColor Green
