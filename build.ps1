# Windows PowerShell 原生构建脚本（无需 Git Bash / vcvars64.bat）
# 用法：
#   .\build.ps1 build --release
#   .\build.ps1 test
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CargoArgs
)

$ErrorActionPreference = "Stop"

if (-not $CargoArgs -or $CargoArgs.Count -eq 0) {
    $CargoArgs = @("build", "--release")
}

# 1. 查找 MSVC 工具链（取最新版本）
$vcRoots = @(
    "C:\Program Files (x86)\Microsoft Visual Studio",
    "C:\Program Files\Microsoft Visual Studio"
)
$vcDir = $null
foreach ($root in $vcRoots) {
    if (Test-Path $root) {
        $found = Get-ChildItem $root -Recurse -Filter "link.exe" -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match "VC\\Tools\\MSVC\\[^\\]+\\bin\\Hostx64\\x64\\link\.exe$" } |
            Sort-Object FullName |
            Select-Object -Last 1
        if ($found) {
            $vcDir = (Get-Item $found.DirectoryName).Parent.Parent.Parent.FullName
            break
        }
    }
}
if (-not $vcDir) {
    throw "找不到 MSVC 工具链，请安装 Visual Studio Build Tools（含 C++ 生成工具）。"
}

# 2. 查找 Windows 10/11 SDK
$sdkBase = "C:\Program Files (x86)\Windows Kits\10"
$sdkVer = Get-ChildItem (Join-Path $sdkBase "Lib") -Directory -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -like "10.*" } |
    Sort-Object Name |
    Select-Object -Last 1 -ExpandProperty Name
if (-not $sdkVer) {
    throw "找不到 Windows SDK (10.0.x)。"
}

$cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
$vcBin = Join-Path $vcDir "bin\Hostx64\x64"
$sdkBin = Join-Path $sdkBase "bin\$sdkVer\x64"

$env:PATH = "$cargoBin;$vcBin;$sdkBin;$env:PATH"
$env:LIB = "$(Join-Path $vcDir 'lib\x64');$(Join-Path $sdkBase "Lib\$sdkVer\um\x64");$(Join-Path $sdkBase "Lib\$sdkVer\ucrt\x64")"
$env:INCLUDE = "$(Join-Path $vcDir 'include');$(Join-Path $sdkBase "Include\$sdkVer\ucrt");$(Join-Path $sdkBase "Include\$sdkVer\um");$(Join-Path $sdkBase "Include\$sdkVer\shared")"
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = Join-Path $vcBin "link.exe"

# 发布构建时重映射本机路径，避免暴露用户名
if ($CargoArgs -contains "--release") {
    $homeEsc = $env:USERPROFILE
    $pwdEsc = (Get-Location).Path
    if ($homeEsc -notmatch "\s" -and $pwdEsc -notmatch "\s") {
        $env:RUSTFLAGS = "$($env:RUSTFLAGS) --remap-path-prefix=$homeEsc=/build --remap-path-prefix=$pwdEsc=/src"
    }
}

Write-Host "[build.ps1] MSVC: $vcDir" -ForegroundColor DarkGray
Write-Host "[build.ps1] SDK : $sdkVer" -ForegroundColor DarkGray
Write-Host "[build.ps1] Run : cargo $($CargoArgs -join ' ')" -ForegroundColor Cyan

& (Join-Path $cargoBin "cargo.exe") @CargoArgs
exit $LASTEXITCODE
