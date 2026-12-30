#!/usr/bin/env bash
# Windows / MSVC 构建辅助脚本（Git Bash / MSYS2）。
# PowerShell 用户可直接使用 .\build.ps1。
set -e

win() { cygpath -w "$1" 2>/dev/null || echo "$1"; }

VC_DIR=$(ls -d "/c/Program Files (x86)/Microsoft Visual Studio"/*/*/VC/Tools/MSVC/*/ 2>/dev/null | sort -V | tail -1)
if [ -z "$VC_DIR" ]; then
    VC_DIR=$(ls -d "/c/Program Files/Microsoft Visual Studio"/*/*/VC/Tools/MSVC/*/ 2>/dev/null | sort -V | tail -1)
fi
if [ -z "$VC_DIR" ]; then
    echo "找不到 MSVC 工具链。请安装 Visual Studio（含 C++ 生成工具）。" >&2
    exit 1
fi
VC_DIR=${VC_DIR%/}

SDK_BASE="/c/Program Files (x86)/Windows Kits/10"
SDK_LIB=$(ls -d "$SDK_BASE/Lib/"10.*/ 2>/dev/null | sort -V | tail -1)
if [ -z "$SDK_LIB" ]; then
    echo "找不到 Windows SDK（10.0.x）。" >&2
    exit 1
fi
SDK_VER=${SDK_LIB%/}
SDK_VER=${SDK_VER##*/}

export PATH="$HOME/.cargo/bin:$VC_DIR/bin/HostX64/x64:$SDK_BASE/bin/$SDK_VER/x64:$PATH"
export LIB="$(win "$VC_DIR/lib/x64");$(win "$SDK_BASE/Lib/$SDK_VER/um/x64");$(win "$SDK_BASE/Lib/$SDK_VER/ucrt/x64")"
export INCLUDE="$(win "$VC_DIR/include");$(win "$SDK_BASE/Include/$SDK_VER/ucrt");$(win "$SDK_BASE/Include/$SDK_VER/um");$(win "$SDK_BASE/Include/$SDK_VER/shared")"
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER="$VC_DIR/bin/HostX64/x64/link.exe"

if [[ "$HOME" != *" "* && "$PWD" != *" "* ]]; then
    export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$(win "$HOME")=/build --remap-path-prefix=$HOME=/build --remap-path-prefix=$(win "$PWD")=/src --remap-path-prefix=$PWD=/src"
fi

exec cargo "$@"
