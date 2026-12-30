# Markdown 批量导出（Typora 版 · 非官方 v3.2 重构优化版）

基于 [Warm-H/md-batch-export](https://github.com/Warm-H/md-batch-export) 全面重构与深度优化的 Rust 原生桌面 & 命令行工具：借助本机已授权安装的 **Typora** 批量导出 Markdown 为 PDF / HTML / 无样式 HTML / PNG / Word(DOCX)，并提供增量整理、日期一致性检测与 HTML 图片路径修复功能。

> ### 免责声明
> - 本项目为第三方开源工具，与 Typora 官方（typora.io）无任何关联，不包含也不分发 Typora 本体或授权码，请自行安装正版 Typora。
> - 工具仅通过 Typora 本地 Chromium 调试端口代为触发其内置导出命令，不反编译、不修改 Typora 二进制，也不绕过任何授权校验。

---

## v3.0 核心重构与优化亮点

### 1. 关键缺陷修复
- **修复 `conf.user.json` 双引号损坏 Bug**：原版替换已有 `remote-debugging-port` 值时会错误拼出 `""9300""` 破坏配置文件；现已彻底修复并通过单元测试覆盖。
- **修复 JSONC 注释误匹配 Bug**：原版查找 `"flags"` 时未跳过 `//` 和 `/* */` 注释，易误改注释中的示例配置；现采用注释感知词法扫描。
- **修复 CDP WebSocket 连接泄漏**：原版每次等待文档就绪都会向 `sessions` 重复追加同一页面的 WebSocket 连接（批量导 N 篇时呈 $O(N^2)$ 膨胀）；现改用 `HashMap<target_id, Cdp>` 按页面 ID 去重管理并及时清理失效连接。
- **修复日志超长截断导致 UTF-8 切片 Panic**：原版按字节偏移截断中文日志字符串存在运行时崩溃风险；现改为定长 `VecDeque<LogEntry>` 队列存储。
- **修复 Windows GUI 子系统下 CLI 无输出问题**：启动 `--cli` / `--help` 时自动附着父控制台（`AttachConsole`），并加入 `SetConsoleCtrlHandler` 支持 `Ctrl+C` 优雅中止与规范退出码。
- **修复图片路径检查器的三处隐患**：
  - `<a href="file:///...pdf">` 等非图片 `href` 不再被误拷贝到 HTML 目录；
  - 同名文件冲突检测改为真实字节内容比对（`files_equal`），不再仅凭文件大小误判；
  - 写回 HTML 时对空格/`#`/`%`/`?` 做安全百分号编码，且严格过滤重叠替换区间。

### 2. 性能与稳定性优化
- **预扫描与整理多线程加速**：`check_pdf` / `check_html` 改为仅读取文件头部与尾部（校验 `%PDF` 与 `%%EOF`），不再把数十 MB 的 PDF 整本读入内存；大文档库预扫描与整理复制自动启用多线程并行处理。
- **Mermaid 图表与 MathJax 公式就绪探测**：导出前除校验图片加载外，还会检测 `.md-diagram-panel-preview` 与 `.md-mathjax-preview` 异步渲染完成状态（最长额外等待 5 秒），减少空白流程图/公式。
- **智能目录过滤**：内置跳过 `.git` / `node_modules` / `.obsidian` / `.trash` / `整理报告` 及整理产物目录，并支持界面和 `--exclude` 自定义目录排除规则。
- **文档精确匹配**：优先通过 Typora `File.filePath` 规范化绝对路径匹配当前标签页，解决不同子目录下同名 `README.md` 串页问题。
- **取消秒级响应**：CDP 读循环采用 300ms 短超时 + 取消标志轮询，点击“停止”或按 `Ctrl+C` 即可立即中断并经由 `DebugPortGuard` RAII 守卫自动还原 `conf.user.json`。
- **更可靠的端口与路径探测**：支持 IPv4 + IPv6 (`MIB_TCP6TABLE_OWNER_PID`) 监听进程核验；`ws://localhost:...` 地址兼容；Typora 自动发现新增 Windows 注册表（App Paths & Uninstall）与 `PATH` 探测。
- **持久化缓冲日志器**：使用 `BufWriter<File>` 替代每条日志反复打开/关闭文件句柄；整理模块使用 `HashSet` $O(1)$ 扩展名过滤。

### 3. 功能与交互体验升级
- **模块化架构**：将原 2,200+ 行单文件 `main.rs` 拆分为清晰的 `typora/`、`ui/`、`export`、`organize`、`checks`、`cdp`、`cli`、`config`、`util` 模块。
- **新增多格式 & 自定义输出目录**：除 PDF / HTML 外，支持展开选用 **HTML(无样式)**、**PNG 长图**、**Word(DOCX)**；支持留空同目录输出或指定独立输出根目录（保留相对目录结构）。
- **Markdown 断图离线预检**：在「检查」页或 `--organize mdimg` 下无需启动 Typora 即可秒级扫描所有 `.md` 的本地图片引用（自动跳过围栏代码块与行内代码），提前定位缺失图片。
- **GUI 预扫描预览与实时文件显示**：一键「预扫描预览」即时展示缺失/残缺/过期统计；导出中状态栏与右侧面板实时展示当前处理的文档路径与预计剩余时间。
- **GitHub Releases 加速源在线检查更新与一键就地更新**：基于 Windows 原生 WinHTTP（自动兼容系统代理、零额外 TLS 依赖），内置国内多加速源自动轮询与故障转移（`ghfast.top` / `gh-proxy.com` / `ghproxy.net` / `gh.llkk.cc`，支持自定义加速源或直连）；优先通过加速源拉取 Release 内置 `latest.json`（免 GitHub API 限流）并内置纯 Rust SHA-256 校验，保障下载安全可靠；配套 `.github/workflows/release.yml` 推送 `v*` 标签自动构建发布。
- **结构化 JSON 报告与一键分发打包**：CLI 支持 `--json-report` 输出 JSON 报告；提供 `.\package.ps1` 一键生成免安装分发目录与 ZIP 压缩包。
- **官网纯 HTML 版图片自动转 WebP 压缩**：整理纯 HTML 版时可选将 PNG / JPG / BMP / TIFF 自动多线程压缩为 WebP（默认质量 82，智能体积保护，自动跳过 GIF/SVG/ICO），并同步改写输出目录内所有 HTML 的图片引用（不改动源目录），大幅缩减官网上传体积。
- **一键闭环重试与重导**：导出结果页支持「仅重试失败项」；日期检测结果页支持「一键重导过期文档」；整理模式新增「清理目标目录陈旧文件（镜像同步）」与「删除不含 HTML 的文件夹」。
- **深浅双主题 & 增强日志页**：侧边栏一键切换暖白浅色 / 石墨深色主题；日志页支持分级着色、实时关键词过滤、仅看警告/错误开关及一键复制全部。

---

## 目录结构

```text
src/
├── main.rs              # 程序入口、Panic 兜底配置还原、单实例保护、CLI 控制台附着
├── cli.rs               # 命令行解析、--help、Ctrl+C 优雅中断与退出码
├── config.rs            # 强类型 serde 配置（向下兼容 v2 cfg.json）与导出格式定义
├── util.rs              # 路径规范化（去 \\?\）、原子写、内容比对、缓冲日志、安全截断
├── cdp.rs               # 零依赖 CDP/WebSocket 客户端、IPv4+IPv6 端口 PID 归属核验
├── export.rs            # 批量导出编排、极速预扫描、精确断点续跑、汇总报告
├── organize.rs          # 纯 PDF / 纯 HTML 增量整理、硬链接与陈旧文件清理
├── checks.rs            # 日期一致性检测与 HTML 图片路径检查修复
├── updater.rs           # WinHTTP 原生 GitHub Releases 检查更新与就地自更新
├── typora/
│   ├── conf.rs          # JSONC 注释感知的调试端口注入/还原与 RAII 守卫
│   ├── process.rs       # 注册表/多路径 Typora 自动探测、环境状态检查、优雅退出
│   └── engine.rs        # 去重会话池、路径精确匹配、头尾快速产物校验与多格式导出
└── ui/
    ├── app.rs           # 主窗口控制与异步后台任务轮询
    ├── theme.rs         # 浅色/深色双主题与中文字体配置
    ├── widgets.rs       # 卡片、按钮、徽章、自绘复选框与无边框窗口控件
    ├── win32.rs         # Win11 DWM 圆角 / Win10 区域圆角、互斥体与打开目录
    ├── modals.rs        # 断点续跑、导出结果与整理检查结果弹窗
    └── pages/           # export / organize / check / log 四个独立页面
```

---

## 构建（Windows / MSVC）

PowerShell 原生一键脚本（自动探测最新 MSVC 工具链与 Windows SDK，无需手动跑 `vcvars64.bat`）：

```powershell
# 运行全部单元测试
.\build.ps1 test

# 构建发布版单文件 exe（产物位于 target\release\typora_batch.exe）
.\build.ps1 build --release

# 一键打包免安装分发目录与 ZIP（产物位于 dist\）
.\package.ps1
```

亦保留 Git Bash 脚本：`./build.sh build --release`。

---

## 命令行用法

```powershell
# 查看完整帮助
typora_batch.exe --cli --help

# 检查 GitHub 最新 Release 更新（默认 auto 自动优选国内加速源，可指定 direct 或自定义镜像前缀）
typora_batch.exe --cli --check-update [--repo Warm-H/md-batch-export] [--mirror auto|direct|https://ghfast.top/]

# 导出（默认 PDF + HTML；可附加 --out-dir / --exclude / --html-plain / --image / --docx / --dry-run / --json-report / --kill-typora）
typora_batch.exe --cli --folder "D:\docs" --pdf --html --exclude "drafts,tmp*" --json-report

# 整理与检查
typora_batch.exe --cli --organize mdimg  --folder "D:\docs"
typora_batch.exe --cli --organize pdf    --folder "D:\docs" [--link] [--clean-stale]
typora_batch.exe --cli --organize html   --folder "D:\docs" [--drop-nonweb] [--prune-no-html] [--webp] [--webp-quality 82] [--link] [--clean-stale]
typora_batch.exe --cli --organize dates  --folder "D:\docs"
typora_batch.exe --cli --organize fiximg --folder "D:\docs" [--dry-run]
```

## 许可

代码遵循 **MIT** 协议（见 [LICENSE](LICENSE)）；分发编译产物时请随附 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。
