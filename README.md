# Typora 批量导出（非官方 / Unofficial）

把一个目录里所有 `.md` 逐个用 **本机已安装的 Typora** 打开并导出为 PDF / HTML，附带整理、检查工具。

> ### 免责声明（请先读）
>
> - 本项目是**第三方个人工具**，与 Typora 官方（typora.io）**没有任何关系**，未获其授权或背书。
> - 仓库**不包含、不分发** Typora 本体、安装包、主题、字体或任何授权码（License Key）。
>   使用前请自行购买并安装正版 Typora：<https://typora.io>
> - 请勿用本项目规避试用期或授权限制。程序只做"代替你手点菜单"这件事，
>   你本机 Typora 能不能导出，取决于你自己的授权状态。
> - 实现方式是通过 Typora 自带的 Chromium 调试端口调用其内部导出命令
>   （见下文「原理与风险」），属于非公开接口，**Typora 升级后可能失效**。
> - 使用本项目的风险由使用者自行承担。

---

## 功能

| 页面 | 做什么 |
| --- | --- |
| 导出 | 批量把 `.md` 导成 PDF / HTML；可选"跳过已存在且最新"、"图片全部加载成功才导出" |
| 整理 | 生成 `<产品名>-纯PDF版本上传网盘`（按原目录结构收拢 PDF）、`<产品名>-纯HTML版本上传官网`（只留 HTML 与图片，剔除 md/pdf/视频） |
| 检查 | **日期检测**（产物早于文档 = 改过但没重导）、**图片路径检查**（把 `C:\...`、`file:///` 绝对引用改成同目录相对路径，图片不在旁边就拷过去） |
| 运行日志 | 实时日志 |

其他细节：

- 支持断点续跑：中途停止/断电，下次启动提示"还剩 N 个"，接着导。
- 增量整理：再点一次只补新增或改过的文件，未变化的跳过；同盘可用硬链接，不额外占空间。
- 稳定性：每 10 个文件体检一次调试端口，挂了自动重启 Typora；单个失败重试一次，连续 3 个失败重启。
- 命令行模式，便于脚本/自动化调用。

## 界面

左侧四个入口（导出 / 整理 / 检查 / 运行日志），右侧实时任务面板，无原生标题栏、圆角窗口、自绘勾选框。

## 原理与风险

1. 读 `%APPDATA%\Typora\conf\conf.user.json`，确保里面有
   `"flags": [["remote-debugging-port", "9222"]]`（没有就写入，并备份原文件对应的键）。
   这是 Electron/Chromium 自带的调试开关，不是破解，也不改动 Typora 的任何文件或二进制。
2. 用 `ClientCommand.openWithPath()` 切文档、`ClientCommand.export({type, path, overwrite})` 触发导出、
   `ClientCommand.close()` 收尾 —— 这些是 Typora 渲染进程里的**内部命令**，不是公开 API。
3. 导出前后读 `document` 的图片状态（`img.complete / naturalWidth`），确保"图片都加载出来了"才导出。

也就是说：**不反编译、不修改 Typora 二进制、不碰授权校验**，只是借用它自己的调试接口点菜单。
即便如此，调用未公开接口仍可能与你所在地区的法律或 Typora EULA 的理解有出入，
以及随时可能被 Typora 的下一个版本改掉。介意的话请只用 Typora 自带的导出。

## 构建（Windows / MSVC）

```bash
# 需要：Rust stable (msvc toolchain) + Visual Studio Build Tools + Windows SDK
cargo build --release
```

`build.sh` 是可选的小工具：自己找 MSVC 工具链和 Windows SDK 并拼好 `LIB` / `INCLUDE`，
适合 `vcvars64.bat` 跑不起来（比如安全策略拦了它内部的 `reg.exe`）的机器：

```bash
./build.sh build --release
```

它还会顺手把本机路径重映射掉（`--remap-path-prefix`）：依赖里的 panic 信息会把
`C://Users//<你>//.cargo//...` 这类绝对路径原样写进 exe，不处理的话发布二进制等于公开你的用户名。

图标资源：`app.ico` + `app.rc` + `app64.rgba`（窗口图标），由 `build.rs` 调 SDK 的 `rc.exe` 编译成 `.res` 再链接进 exe。

## 命令行

```bash
# 导出（默认 PDF + HTML）
typora_batch.exe --cli --folder "D:\docs" --pdf --html
#   --no-recursive  --no-skip  --no-strict  --dry-run  --typora "路径"

# 整理 / 检查
typora_batch.exe --cli --organize pdf    --folder "D:\docs"
typora_batch.exe --cli --organize html   --folder "D:\docs" [--drop-nonweb] [--link]
typora_batch.exe --cli --organize dates  --folder "D:\docs"
typora_batch.exe --cli --organize fiximg --folder "D:\docs" [--dry-run]   # 不加 --dry-run 才会改文件
```

## 许可

- 本仓库代码：**MIT**，见 [LICENSE](LICENSE)。
- 静态链接的第三方 crate（eframe/egui、serde、chrono、regex、rfd、windows-sys 等，均为 MIT / Apache-2.0 等宽松许可）
  以及 egui 内置的 OFL 字体，声明与许可证原文见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。

## 商标

"Typora" 是 Typora 开发方的商标。本项目仅在**说明用途**（"用于 Typora 的批量导出工具"）范围内提及该名称，
不使用其 Logo 作为项目标识，也不表示任何官方关联。
