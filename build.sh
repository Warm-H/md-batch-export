#!/usr/bin/env bash
# Windows / MSVC 构建辅助脚本。
#
# 正常情况直接 `cargo build --release` 就行；本脚本是给"环境变量没配好、
# 或者安全策略拦住 vcvars64.bat（它内部会调 reg.exe）"的机器用的：
# 自己去找 Visual Studio 的 MSVC 工具链和 Windows SDK，手工拼出 LIB / INCLUDE。
set -e

win() { cygpath -w "$1" 2>/dev/null || echo "$1"; }

# ---- Visual Studio 的 MSVC 工具链（取版本号最大的那个）----
VC_DIR=$(ls -d "/c/Program Files (x86)/Microsoft Visual Studio"/*/*/VC/Tools/MSVC/*/ 2>/dev/null | sort -V | tail -1)
if [ -z "$VC_DIR" ]; then
    VC_DIR=$(ls -d "/c/Program Files/Microsoft Visual Studio"/*/*/VC/Tools/MSVC/*/ 2>/dev/null | sort -V | tail -1)
fi
if [ -z "$VC_DIR" ]; then
    echo "找不到 MSVC 工具链。请安装 Visual Studio（含 C++ 生成工具），或直接在已配置好环境的终端里跑 cargo。" >&2
    exit 1
fi
VC_DIR=${VC_DIR%/}

# ---- Windows SDK ----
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

# 发布二进制时，别把本机路径（里面带用户名）编进去：
# 依赖里的 panic / file!() 会把 C:\Users\<你>\.cargo\... 原样写进 .rodata。
# 这里统一改成 /build —— 路径是运行时取的，仓库里不会留下你的用户名。
if [[ "$HOME" != *" "* ]]; then
    # 注意顺序：rustc 后给的映射优先，所以项目路径（更具体）放最后
    export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$(win "$HOME")=/build --remap-path-prefix=$HOME=/build --remap-path-prefix=$(win "$PWD")=/src --remap-path-prefix=$PWD=/src"
fi

exec cargo "$@"
