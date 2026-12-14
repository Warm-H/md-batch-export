# Markdown 批量导出（Typora 版，非官方）

把一个目录里所有 `.md` 逐个用 **本机已安装的 Typora** 打开并导出为 PDF / HTML，附带整理、检查工具。

> ### 免责声明（请先读）
>
> - 本项目是**第三方个人工具**，与 Typora 官方（typora.io）**没有任何关系**，未获其授权或背书。
>   仓库名里的 `typora` 只表示"给 Typora 用的"，不代表官方出品。
> - 仓库**不包含、不分发** Typora 本体、安装包、主题、字体或任何授权码（License Key）。
>   使用前请自行购买并安装正版 Typora：<https://typora.io>
> - 请勿用本项目规避试用期或授权限制。程序只做"代替你手点菜单"这件事，
>   你本机 Typora 能不能导出，取决于你自己的授权状态。
> - 实现方式是通过 Typora 自带的 Chromium 调试端口调用其内部导出命令
>   （见下文「原理与风险」），属于非公开接口，**Typora 升级后可能失效**。
> - 使用本项目的风险由使用者自行承担。

---

---

## 下载（编译好的 exe）

不想装 Rust 工具链的话，直接拿现成的：

**<https://github.com/Warm-H/md-batch-export/releases/latest>**

压缩包里有 `Markdown批量导出Typora版.exe`、`使用说明.txt`、`THIRD_PARTY_LICENSES.md`、`LICENSE`。
Windows x64，单文件、免安装、无运行库依赖。**分发或转发时请把 `THIRD_PARTY_LICENSES.md` 一起带上**
（exe 里静态编入了 egui 默认字体，OFL/UFL 要求随附许可文本）。

## 先说风险（这条最要紧）

- **会关闭 / 重启 Typora。** 程序需要 Typora 带着调试端口运行，所以会请当前实例正常退出；
  只有它 8 秒内不响应时才强制结束——**那一下会丢掉 Typora 里未保存的改动**。开始前请先保存手头文档。
- **调试端口是临时的。** 注入前会记录原值并做一份带时间戳的备份，跑完（或下次启动）自动还原；
  中途崩溃留下的注入也由下次启动清理，不会让 Typora 永久挂着一个无认证的调试端口。
- **复用的实例不动。** 如果你本来就开着 Typora 且已经开了调试端口，程序只连上去用，结束时不会替你关窗口。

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

1. 读 `%APPDATA%\Typora\conf\conf.user.json`，确保 `flags` 里有
   `["remote-debugging-port", "9222"]`。没有就**临时写入**，同时记下原值（旁注文件
   `conf.user.json.typora-rust-orig`）并做唯一命名备份（`conf.user.json.bak-typora-rust-<时间戳>`），
   跑完调用 `restore_debug_flag()` 把这一项删掉或还原成你原来的值；写回是**文本级最小改动**，
   `flags` 那一行后面的注释不会被吃掉。
   （顺带说明：实测 Typora **不认**命令行里的 `--remote-debugging-port`，传了也不开端口，所以只能走配置。）
2. 用 `ClientCommand.openWithPath()` 切文档、`ClientCommand.export({type, path, overwrite})` 触发导出、
   `ClientCommand.close()` 收尾 —— 这些是 Typora 渲染进程里的**内部命令**，不是公开 API。
   `close()` 只发给本程序自己拉起来的实例。
3. 导出前后读 `document` 的图片状态（`img.complete / naturalWidth`），确保"图片都加载出来了"才导出。
4. 关 Typora 分两步：`taskkill`（不带 `/F`，等于发 WM_CLOSE 让它自己处理未保存内容）→ 等 8 秒 →
   仍在且确认要关，才 `/F` 强制结束，并在日志里写明"未保存的改动会丢失"。
5. 端口上到底是谁：先 `GetExtendedTcpTable` 查监听该端口的 PID，再用 `QueryFullProcessImageNameW`
   取映像名，**确认是 `Typora.exe` 才算数**；查不到 PID 才退回看 `/json/version` 的 User-Agent。
   这样不会把别的 Electron 应用（VS Code、微信开发者工具之类）误认成 Typora 然后关掉。

也就是说：**不反编译、不修改 Typora 二进制、不碰授权校验**，只是借用它自己的调试接口点菜单。
即便如此，调用未公开接口仍可能与你所在地区的法律或 Typora EULA 的理解有出入，
以及随时可能被 Typora 的下一个版本改掉。介意的话请只用 Typora 自带的导出。

## 数据与隐私

- 程序**不联网**，不上传任何文档；全部处理都在本机完成。
- 运行日志与报告写在 `%LOCALAPPDATA%\TyporaBatchExportRS\logs`。
- 改过 Typora 配置的话，备份就放在 `%APPDATA%\Typora\conf\` 下，文件名见上。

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
  见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。
- **字体**：egui 的默认字体包 `epaint_default_fonts` 会把 Ubuntu-Light、NotoEmoji、Hack、emoji-icon-font
  静态编进 exe。因此 `THIRD_PARTY_LICENSES.md` 文末附了 SIL OFL 1.1、Ubuntu Font Licence 1.0、
  Hack（MIT + Bitstream Vera）、emoji-icon-font（MIT）的许可证全文——**分发编译好的 exe 时请连同该文件一起提供**，
  这是 OFL/UFL 的保留声明要求。

## 商标

"Typora" 是 Typora 开发方的商标。本项目仅在**说明用途**（"用于 Typora 的批量导出工具"）范围内提及该名称，
不使用其 Logo 作为项目标识（图标是自己画的橙色圆角方块 + 白色字母 T），也不表示任何官方关联。
如商标持有人认为仓库名造成混淆，可随时改名。
