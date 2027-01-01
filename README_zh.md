<div align="center">

# rgc-cli

**极速、轻量、100% 纯安全 Rust 跨平台截屏 CLI、持久化 Stdio 管道与 AI Agent MCP 服务端**

[![CI](https://github.com/vusiif/rgc-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/vusiif/rgc-cli/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/rgc-cli?color=orange)](https://crates.io/crates/rgc-cli)
[![Release](https://img.shields.io/github/v/release/vusiif/rgc-cli?color=blue)](https://github.com/vusiif/rgc-cli/releases)
[![Downloads](https://img.shields.io/github/downloads/vusiif/rgc-cli/total?color=brightgreen)](https://github.com/vusiif/rgc-cli/releases)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPLv3%2B-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.89%2B%20%7C%20forbid(unsafe)-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey.svg)](https://github.com/vusiif/rgc-cli/releases)
[![MCP Compatible](https://img.shields.io/badge/MCP-2024--11--05-brightgreen.svg)](https://modelcontextprotocol.io)
[![Glama MCP Server](https://glama.ai/mcp/servers/vusiif/rgc-cli/badges/score.svg)](https://glama.ai/mcp/servers/vusiif/rgc-cli)

**[English](README.md)** | **[简体中文](README_zh.md)**

<br/>

<img src="https://raw.githubusercontent.com/vusiif/rgc-cli/main/assets/demo.gif" alt="rgc-cli 演示：窗口客户端区域直抓、Fail-Closed 隐私脱敏、SoM + UIA 无障碍树融合与增量差异高亮" width="820" />

</div>

---

`rgc-cli`（**Rust Graphics Capture**）是一款单文件 ~4.1 MB、零 C++ 依赖、100% 安全 Rust（`#![forbid(unsafe_code)]`）编写的跨平台屏幕捕获工具，专为日常自动化与 **多模态 AI GUI Agent** 打造。

它将各平台原生捕获能力（内置 `PerMonitorV2` 高分屏清单的 Windows WGC、macOS CoreGraphics/ScreenCaptureKit、Linux X11/Wayland）与 **隐私脱敏**、**Set-of-Mark (SoM) + UIA 无障碍树融合**、**多尺度模板匹配**、**增量差异裁剪**、**动态 WebP/GIF 录屏**、**亚 50ms 常驻 `--stdio` JSONL 管道** 以及 **Model Context Protocol (`--mcp`) 服务端** 集于单一可执行文件之中。

---

## ⚡ 30 秒快速上手

```bash
# 1. 截取主屏并直接写入系统剪贴板（零磁盘落盘）
rgc-cli -c

# 2. 精准直抓指定应用窗口并自动裁去阴影与标题栏，保存为 WebP
rgc-cli -w "Visual Studio Code" --client-only -o vscode.webp --json

# 3. AI Agent 视觉工作流：屏蔽密码管理器 + 叠加 SoM 与无障碍树语义坐标
rgc-cli --mask-window "1Password:blackout" --som --a11y --max-dimension 1600 -o agent_view.png --json

# 4. 录制 5 秒 10 FPS 真彩色动态 WebP
rgc-cli --record 5 --fps 10 -o demo.webp

# 5. 启动内置 MCP 服务端（对接 Claude Desktop、Cursor、Cline、Roo Code、Windsurf）
rgc-cli --mcp
```

---

## 📦 安装指南

### 方式一：包管理器一键安装（推荐）

```bash
# Cargo（crates.io 源码编译安装，需 Rust 1.89+）
cargo install rgc-cli --locked

# Cargo Binstall（直接拉取 GitHub Releases 预编译二进制，免编译）
cargo binstall rgc-cli
```

```powershell
# WinGet（Windows 系统自带包管理器）
winget install vusiif.rgc-cli

# Scoop（Windows）
scoop bucket add vusiif https://github.com/vusiif/scoop-bucket
scoop install vusiif/rgc-cli
```

### 方式二：直接下载预编译二进制

前往 [**GitHub Releases**](https://github.com/vusiif/rgc-cli/releases) 获取对应平台的独立可执行文件（支持 Windows `x86_64`、macOS `aarch64`/`x86_64`、Linux `x86_64`），开箱即用，无需安装任何运行时或 C++ 依赖。

<details>
<summary><b>Windows (PowerShell)</b></summary>

```powershell
# 下载最新 Release 压缩包并解压至 PATH 目录
$url = "https://github.com/vusiif/rgc-cli/releases/latest/download/rgc-cli-windows-x86_64.zip"
Invoke-WebRequest -Uri $url -OutFile rgc-cli-windows-x86_64.zip
Expand-Archive -Path rgc-cli-windows-x86_64.zip -DestinationPath "$HOME\bin\rgc-cli" -Force
& "$HOME\bin\rgc-cli\rgc-cli.exe" --doctor
```

</details>

<details>
<summary><b>macOS / Linux (Shell)</b></summary>

```bash
# macOS Apple Silicon（Intel 请改用 rgc-cli-macos-x86_64.tar.gz，Linux 改用 rgc-cli-linux-x86_64.tar.gz）
curl -fLO https://github.com/vusiif/rgc-cli/releases/latest/download/rgc-cli-macos-aarch64.tar.gz
tar -xzf rgc-cli-macos-aarch64.tar.gz
chmod +x rgc-cli && ./rgc-cli --doctor
```

</details>

### 方式三：源码编译（Rust 1.89+）

```bash
git clone https://github.com/vusiif/rgc-cli.git
cd rgc-cli
cargo build --release --locked
# 产物位于 target/release/rgc-cli（Windows 为 rgc-cli.exe），LTO + strip 后约 ~4.1 MB
```

> [!NOTE]
> 在 Linux 上从源码编译需安装 X11/Wayland/PipeWire 开发包（`libwayland-dev`、`libpipewire-0.3-dev`、`libspa-0.2-dev`、`libxcb1-dev`、`libx11-dev`、`pkg-config`），完整列表可参考 [`.github/workflows/ci.yml`](.github/workflows/ci.yml)。

---

## 🌟 核心能力亮点

| 维度 | 核心特性 |
|---|---|
| **确定性窗口直抓** | 内置 Windows `PerMonitorV2` DPI 清单，根治高分屏 3s WGC 超时与 1.5x 坐标漂移；支持 `-w`、`--hwnd`、`--pid`、`--process`、`--class-name`、`--exact`、`--require-unique` 组合选择器、默认系统噪声过滤（`--include-noise`）、`--no-fallback` 严格直抓、显式 `--restore` 最小化恢复与 `--client-only` 工作区裁剪。 |
| **AI Agent 视觉定位** | `--som` 边缘聚类控件标注 + `--a11y` Windows UI Automation 无障碍树融合（`screenCoordSpace` 端到端零漂移桌面点击坐标）、`--grid` 3×5 点阵坐标网格、`--find-template` 2× 金字塔高精度模板匹配、`--verify-click` 局部点击变动验证，以及 `--diff-with` / `--crop-changed` / `--tile-diff` 节省 80%+ 视觉 Token。 |
| **Fail-Closed 隐私安全** | `--mask`、`--mask-window`、`--exclude-window`（支持 `transparent`/`blackout`/`pixelate`/`blur`）在下采样、等待轮询与 UIA 遍历之前执行，杜绝插值或元数据泄密；支持 `rgc.toml` 用户/项目分层安全策略（`strict`、`allowed_output_dirs`、`max_dimension`）、防解压炸弹与符号链接/路径穿越防护。 |
| **三合一自动化接口** | 一体化提供单次 **CLI**（`--json` / `-o -` stdout / `-c` 剪贴板）、亚 50ms 常驻 **`--stdio`** JSONL 管道（内存 diff 与 WGC 句柄热缓存）、以及内置 **`--mcp`** JSON-RPC 2.0 服务端（8 工具、3 提示词、5 实时资源与变更订阅）。 |
| **现代编码与纯安全 Rust** | 无损不透明 RGBA8→RGB8 PNG 快速剥离（`--png-compression fast\|balanced\|best`）、JPEG、原生静态与真彩色**动态 WebP** 录屏（`--record`）、流式 GIF 录屏、多显示器全景拼接（`-a`）——全仓 `#![forbid(unsafe_code)]`。 |

### 三种运行模式对比

| 运行模式 | 启动方式 | 适用场景 |
|---|---|---|
| **单次 CLI** | `rgc-cli [OPTIONS]` | Shell 脚本、CI 截图、剪贴板直写、管道流式传输（`wl-copy`/`ffmpeg`）、日常排查 |
| **持久化 Stdio 管道** | `rgc-cli --stdio` | 高频 GUI Agent 循环（复用热 WGC 句柄与 256 MiB LRU 上一帧缓存，单次 <50ms） |
| **MCP 服务端** | `rgc-cli --mcp` | 开箱对接 Claude Desktop、Cursor、Cline、Roo Code、Windsurf 等标准 MCP 客户端 |

---

## 🤖 Model Context Protocol (MCP) 集成

已收录至 [官方 MCP Registry](https://registry.modelcontextprotocol.io/v0/servers?search=vusiif)（`io.github.vusiif/rgc-cli`）与 [Glama MCP 目录](https://glama.ai/mcp/servers/vusiif/rgc-cli)（可在线查看工具列表、评分或通过 [MCP Inspector](https://glama.ai/mcp/inspector) 调试）：

[![rgc-cli MCP server](https://glama.ai/mcp/servers/vusiif/rgc-cli/badges/card.svg)](https://glama.ai/mcp/servers/vusiif/rgc-cli)

在 MCP 客户端配置文件（如 `claude_desktop_config.json`、Cursor、Cline、Roo Code）中加入：

```json
{
  "mcpServers": {
    "rgc-cli": {
      "command": "rgc-cli",
      "args": ["--mcp"]
    }
  }
}
```

### 暴露的 MCP 工具（8 个）

1. **`list_monitors`**：列出所有显示器及 `index`、`name`、`x`、`y`、`width`、`height`、`scale_factor`、`is_primary`。
2. **`list_windows`**：列出活动应用窗口（含 `id`、`hwnd`、`pid`、`className`、`title`、`appName`、几何坐标、`state`、`isFocused`、`isMaximized`）。
   - 参数：`includeNoise`（布尔，默认 `false`）。
3. **`capture_screen`**：捕获显示器、指定窗口、当前聚焦窗口、多屏全景、光标周边或矩形区域，支持直出 Base64 或落盘，返回 `captureMethod` 与可选 `warnings`。
   - 目标与选择：`monitor`、`window`、`hwnd`、`pid`、`process`、`className`、`exact`、`requireUnique`、`includeNoise`、`noFallback`、`restore`、`captureTimeoutMs`（`100..=60000`）、`allMonitors`、`activeWindow`、`clientOnly`、`region`（`"x,y,w,h"`）、`aroundCursor`（`10..=4096`）、`coords`（`"logical"` \| `"physical"`）。
   - 编码与输出：`format`（`"png"` \| `"jpeg"` \| `"webp"`）、`pngCompression`（`"fast"` \| `"balanced"` \| `"best"`）、`scale`（`0.01..=1.0`）、`maxDimension`（`1..=16384`）、`quality`（`1..=100`）、`outputPath`、`allowOverwrite`、`returnBase64`。
   - 隐私脱敏：`redactions`、`maskWindows`、`excludeWindows`、`allowMissingMask`。
   - 视觉、差异与等待：`grid`、`diffWith`、`diffThreshold`、`cropChanged`、`highlightDiff`、`timestamp`、`tag`、`waitChange`、`waitStableMs`、`waitTimeoutMs`、`waitIntervalMs`、`cursor`、`highlightCursor`、`som`、`somThreshold`、`somMaxElements`、`accessibility`、`findTemplate`、`templateThreshold`、`templateMaxMatches`、`highlightTemplate`、`clickAt`、`drag`。
4. **`capture_session`**：带状态增量会话截屏（内置 256 MiB LRU 内存基线缓存），仅返回变化裁剪图或空间差异瓦片，大幅节省多模态 Token。
   - 参数：`sessionId`（可选字符串，默认 `"default"`）、`reset`、`diffOnly`（默认 `true`）、`threshold`（`0..=255`，默认 `16`）、`tiles`（布尔）、`tileSize`（`16..=512`，默认 `64`）、`monitor`、`window`、`hwnd`、`pid`、`process`、`className`、`exact`、`requireUnique`、`includeNoise`、`noFallback`、`restore`、`captureTimeoutMs`、`activeWindow`、`clientOnly`、`aroundCursor`、`scale`、`maxDimension`、`cursor`、`highlightCursor`、`som`、`format`（`"png"` \| `"webp"` \| `"jpeg"`）、`pngCompression`、`outputPath`、`allowOverwrite`、`redactions`、`maskWindows`、`excludeWindows`、`allowMissingMask`、`waitStableMs`、`waitTimeoutMs`。
5. **`record_screen`**：按 `durationSecs`（`0.1..=30.0`，必填）与 `fps`（`1..=30`，默认 `5`）连续录制为 GIF 或真彩色动态 WebP（上限 100 MiB）。
   - 参数：`durationSecs`（必填）、`fps`、`format`（`"gif"` \| `"webp"`）、`monitor`、`window`、`hwnd`、`pid`、`process`、`className`、`exact`、`requireUnique`、`includeNoise`、`noFallback`、`restore`、`captureTimeoutMs`、`allMonitors`、`clientOnly`、`cursor`、`highlightCursor`、`scale`、`maxDimension`、`outputPath`、`allowOverwrite`、`returnBase64`、`redactions`、`maskWindows`、`excludeWindows`、`allowMissingMask`。
6. **`verify_action`**：交互前后双采样验证 `(x, y)` 半径内是否出现真实 UI 变化，并返回带点击波纹标记的截图与统计结果。
   - 参数：`x`（必填）、`y`（必填）、`radius`（默认 `100`，`0` 表示全屏）、`timeoutMs`（默认 `500`）、`threshold`（默认 `10`）、`monitor`、`window`、`hwnd`、`pid`、`process`、`className`、`exact`、`requireUnique`、`includeNoise`、`noFallback`、`restore`、`captureTimeoutMs`、`allMonitors`、`activeWindow`、`clientOnly`、`pngCompression`、`cropToRoi`、`outputPath`、`allowOverwrite`、`returnBase64`。
7. **`find_template`**：在屏幕或窗口中查找模板/图标（路径或 Base64），返回图像与桌面精确坐标及置信度。
   - 参数：`template`（必填）、`threshold`（`0.0..=1.0`，默认 `0.85`）、`maxMatches`（`1..=100`，默认 `1`）、`region`（`"x,y,w,h"`）、`monitor`、`window`、`hwnd`、`pid`、`process`、`className`、`exact`、`requireUnique`、`includeNoise`、`noFallback`、`restore`、`captureTimeoutMs`、`waitTimeoutMs`（`0..=60000`）。
8. **`doctor`**：检测系统显示子系统、捕获后端、显示器/窗口数量与剪贴板状态。

### MCP 提示词与实时资源

- **Prompts**：`inspect_screen`、`verify_ui_action`（需参数 `action`）、`diagnose_system`。
- **Resources**（支持 `resources/subscribe` 与 `notifications/resources/updated` 推送）：
  - `screen://current` — 主显示器实时快照（`image/png`）
  - `screen://all` — 多屏拼接全景快照（`image/png`）
  - `screen://monitor/{index}` — 指定索引显示器快照（`image/png`）
  - `screen://window/{id}` — 指定十进制/十六进制 ID 窗口快照（`image/png`）
  - `screen://diagnostics` — 系统诊断 JSON 报告（`application/json`）

---

## ⚙️ 持久化 `--stdio` JSONL 管道模式

通过单条常驻 `rgc-cli --stdio` 进程收发 JSONL 指令，复用内存上一帧缓存与热窗口句柄：

```json
{"id": 1, "op": "ping"}
{"id": 2, "op": "list_windows", "include_noise": false}
{"id": 3, "op": "capture", "process": "Code", "client_only": true, "diff_with_prev": true, "crop_changed": true, "format": "webp"}
{"id": 4, "op": "reset", "session_id": "default"}
{"id": 5, "op": "quit"}
```

---

## 🛡️ 配置文件（`rgc.toml`）

`rgc-cli` 会自动加载用户级配置（`~/.config/rgc/config.toml` 或 `~/.rgc.toml`）与当前目录配置（`./rgc.toml` 或 `./.rgc.toml`），也支持 `--config <PATH>` 显式指定。分层合并遵循 fail-closed 原则，不可信项目目录无法削弱用户级隐私或安全限制。

```toml
[privacy]
mask_windows = ["1Password:blackout", "Bitwarden:blur"]
exclude_windows = ["KeepassXC"]
mask_regions = ["0,0,220,40:blackout"]
allow_missing_mask = true
strict = true

[security]
allowed_output_dirs = ["./screenshots"]
max_dimension = 2048

[defaults]
format = "webp"
quality = 85
scale = 1.0
coords = "logical"
cursor = false
som = false
accessibility = false
```

---

## 🚀 CLI 完整参数与常用示例

<details>
<summary><b>点击展开全部 CLI 参数说明（<code>rgc-cli --help</code>）</b></summary>

```text
用法: rgc-cli [选项]

运行模式与诊断:
      --doctor                  运行系统诊断环境检查，查看屏幕捕获与剪贴板就绪状态
      --mcp                     启动 Model Context Protocol (MCP) stdio 服务端
      --stdio                   启动持久化 JSONL stdio 管道模式
  -l, --list-monitors           列出所有可用显示器并退出
      --list-windows            列出所有活动应用程序窗口并退出
      --watch [INTERVAL_MS]     持续监听模式：周期轮询并在界面变化时输出事件或截图
      --watch-threshold <N>     --watch 模式色差阈值 (0-255，默认 16)
      --watch-min-percent <P>   触发 --watch 事件的最小变动像素占比 (0.0-100.0，默认 0.05)
      --watch-count <COUNT>     触发指定次数变化事件后退出 --watch 模式
      --watch-timeout <SECS>    --watch 模式最大运行时长秒数 (0.1-86400.0)
      --record <SECS>           连续录制指定秒数屏幕 (动态 WebP、GIF 或序列帧)
      --fps <1-30>              录屏采样帧率 FPS (默认 5)
      --benchmark [RUNS]        运行捕获、管线与编码器延迟基准测试
      --completions <SHELL>     生成终端补全脚本 [bash, elvish, fish, powershell, zsh]

目标选择:
  -m, --monitor <INDEX>         显示器索引 (从 0 开始，默认主显示器)
  -a, --all-monitors            拼接所有已连接显示器为虚拟桌面全景大图
  -w, --window <ID|HWND|TITLE>  通过十进制 ID、0x 十六进制 HWND 或标题/应用名捕获窗口
      --hwnd <HEX|DEC>          显式指定窗口句柄/ID
      --pid <PID>               按进程 ID (PID) 过滤目标窗口
      --process <NAME>          按进程/应用名过滤目标窗口 (忽略大小写)
      --class-name <CLASS>      按原生 Win32 窗口类名过滤 (仅 Windows)
      --exact                   要求标题 / 进程名 / 类名精确匹配 (忽略大小写)
      --require-unique          命中多个窗口时返回 AMBIGUOUS_WINDOW_MATCH (退出码 13)
      --include-noise           包含系统/壳层噪声窗口 (IME、<=1x1 工具窗等)
      --active-window           捕获当前聚焦的活动窗口 (别名: --active)
      --client-only             裁去系统阴影与标题栏，仅保留应用工作区
      --no-fallback             窗口直抓失败时直接报错，禁止降级整屏裁剪
      --restore                 目标窗口最小化时显式恢复 (仅 Windows，默认关闭)
      --capture-timeout-ms <MS> 单窗口捕获超时毫秒数 (100-60000，默认 3000)

区域、坐标系与隐私脱敏:
  -r, --region <x,y,w,h>        截取矩形区域 'x,y,w,h'
      --around-cursor [RAD]     围绕鼠标光标裁切正方形区域 (默认半径 200px，范围 10..=4096)
      --coords <MODE>           'logical' (默认，DPI 缩放) 或 'physical' (原始物理像素)
      --mask <x,y,w,h[:eff]>    矩形脱敏遮罩 (transparent | blackout | pixelate | blur)
      --mask-window <T[:eff]>   自动定位窗口并脱敏 (默认 transparent)
      --exclude-window <T>      从画面与无障碍树融合中彻底黑块剔除指定窗口
      --allow-missing-mask      未找到 --mask-window 目标时允许继续导出 (默认 fail-closed)

视觉分析、差异比对与等待:
      --grid [STEP]             叠加视觉定位网格线与坐标锚点 (默认步长 100px)
      --diff-with <IMAGE>       与参考截图比对并计算变动包围盒
      --diff-threshold <0-255>  像素差异容差阈值 (默认 16)
      --crop-changed            仅裁剪变动区域包围盒 (需配合 --diff-with)
      --highlight-diff          在变动区域绘制高对比度红框 (需配合 --diff-with)
      --tile-diff               计算离散空间差异瓦片 (需配合 --diff-with)
      --tile-size <PIXELS>      差异瓦片尺寸 (1-1024，默认 32)
      --timestamp               右下角印制时间戳水印
      --tag <TEXT>              右下角印制自定义标签文本
      --cursor                  在截图中渲染鼠标光标
      --highlight-cursor        在鼠标光标周围渲染琥珀色聚焦光环
      --som                     检测可交互 UI 元素并叠加 Set-of-Mark 编号徽标
      --som-threshold <1-100>   SoM 边缘检测灵敏度阈值 (默认 25)
      --som-max-elements <N>    SoM 最大标注控件数量 (默认 50)
      --accessibility           融合系统无障碍树语义与 SoM 检测 (别名: --a11y)
      --find-template <PATH>    查找模板/图标并返回精确坐标
      --template-threshold <F>  最小置信度阈值 (0.0-1.0，默认 0.85)
      --template-max-matches <N> 最大返回匹配数 (1-100，默认 1)
      --highlight-template      在匹配位置叠加边框与置信度徽标
      --click-at <X,Y[,L]>      叠加点击波纹指示器
      --drag <X1,Y1,X2,Y2[,L]>  叠加拖拽轨迹虚线箭头
      --verify-click <X,Y>      验证坐标周边是否发生真实界面视觉变化
      --verify-radius <PX>      验证检测半径 (默认 100，0 为全屏)
      --verify-timeout <MS>     二次采样等待毫秒数 (默认 500)
      --verify-threshold <N>    色差阈值 (1-255，默认 10)
      --wait-change             等待界面发生视觉变动后再捕获
      --wait-stable <MS>        等待界面连续 MS 毫秒无变化后再捕获
      --wait-window <TARGET>    等待匹配窗口出现后再捕获
      --wait-template <PATH>    等待模板图像出现后再捕获
      --wait-timeout <MS>       等待最大超时毫秒数 (默认 5000)
      --wait-interval <MS>      等待轮询间隔毫秒数 (默认 100)

输出与格式:
  -o, --output <PATH>           输出文件路径、目录或 '-' (流式输出至 stdout)
      --output-file <FILE>      显式输出文件路径 (自动创建父目录)
      --output-dir <DIR>        显式输出目录 (自动生成防碰撞时间戳文件名)
  -c, --clipboard               复制截图至系统剪贴板
  -d, --delay <MS>              捕获前延时等待毫秒数
  -f, --format <FORMAT>         输出格式 [png, jpeg, webp, gif]
      --scale <FACTOR>          按比例缩放 (0.01-1.0)
      --max-dimension <PX>      限制最大边长并保持宽高比
      --quality <1-100>         JPEG 压缩质量 (默认 85)
      --png-compression <MODE>  PNG 压缩档位：fast (默认)、balanced、best
      --base64                  在 --json 输出中内联 Base64 (`imageBase64` 与 `mimeType`)
      --config <PATH>           指定配置文件路径
      --open                    保存后用系统默认查看器打开
      --json                    输出结构化 JSON 信封
  -v, --verbose                 输出详细调试日志
  -q, --quiet                   静默模式，仅输出错误
```

</details>

### 常用示例

#### 确定性窗口直抓与 JSON 元数据
```bash
# 列出活动窗口（默认过滤 OS/IME 噪声）
rgc-cli --list-windows --json

# 组合选择器精准匹配，歧义或无法直抓时快速报错
rgc-cli --pid 824 --process "Code" --exact --require-unique --no-fallback --json -o code.png

# Windows 下显式恢复最小化窗口后抓图
rgc-cli --class-name "Notepad" --exact --restore --json -o notepad.png
```

#### 隐私脱敏、多屏全景与增量省 Token 截图
```bash
# 多屏全景拼接 + 敏感窗口先脱敏再缩图
rgc-cli -a --mask-window "1Password:transparent" --mask-window "WeChat:blur" --max-dimension 2048 -o safe_pano.webp

# 与上一帧比对并仅裁剪变化区域（节省 80%+ 视觉 Token）
rgc-cli --diff-with prev.png --crop-changed --highlight-diff -o delta.png --json

# 流式输出 PNG 字节至其他工具
rgc-cli -o - | wl-copy
```

#### AI 视觉定位、等待与点击验证
```bash
# 等待窗口界面稳定后执行 SoM + Windows UIA 融合并输出 JSON 坐标
rgc-cli -w "Chrome" --wait-stable 300 --som --a11y --json -o grounded.png

# 验证点击 (500, 300) 后 100px 半径内是否产生 UI 变化
rgc-cli --verify-click 500,300 --verify-timeout 500 --json -o verified.png
```

#### JSON 输出示例（`--list-monitors --json` 与 `--doctor --json`）
```json
{
  "ok": true,
  "data": [
    {
      "index": 0,
      "name": "\\\\.\\DISPLAY1",
      "is_primary": true,
      "x": 0,
      "y": 0,
      "width": 2560,
      "height": 1440,
      "scale_factor": 1.5
    }
  ]
}
```
```json
{
  "ok": true,
  "data": {
    "os": "windows",
    "arch": "x86_64",
    "backend": "Windows Graphics Capture (WGC) / DXGI / GDI",
    "monitorsDetected": 1,
    "primaryMonitor": "[0] \\\\.\\DISPLAY1 - 2560x1440 @ 1.50x",
    "windowsDetected": 14,
    "clipboardAvailable": true,
    "supportedFormats": [
      "PNG (Lossless)",
      "JPEG (Standard)",
      "WebP (High-efficiency native & animated)",
      "GIF (Animated streaming)"
    ],
    "status": "Operational"
  }
}
```

---

## 🚦 退出码与错误规范

| 退出码 | 错误码标识 | 阶段 | 说明 |
|:---:|:---|:---|:---|
| **0** | `SUCCESS` | `complete` | 执行成功 |
| **1** | `BAD_ARGS` | `cli_parsing` / `argument_validation` | 参数无效、标志冲突或严格配置/隐私校验失败 |
| **2** | `NO_MONITOR` | `monitor_selection` | 未检测到任何显示器 |
| **3** | `MONITOR_NOT_FOUND` | `monitor_selection` | 指定显示器索引越界 |
| **4** | `REGION_OUT_OF_BOUNDS` | `region_validation` / `canvas_allocation` | 裁剪区域越界或全景画布超出安全上限 |
| **5** | `PERMISSION_DENIED` | `capture` | 操作系统拒绝屏幕/窗口捕获权限 |
| **6** | `CAPTURE_FAILED` | `capture` / `window_capture` | 底层捕获失败（或开启 `--no-fallback` 时直抓失败） |
| **7** | `CLIPBOARD_FAILED` | `clipboard_export` | 系统剪贴板不可用或写入失败 |
| **8** | `ENCODE_FAILED` | `output_save` | 图像或动画编码失败 |
| **9** | `SAVE_FAILED` | `output_save` | 写入文件失败 |
| **10** | `FORMAT_MISMATCH` | `format_inference` | 显式 `--format` 与文件扩展名冲突 |
| **11** | `IO_ERROR` | `output_save` | 文件系统或标准流 I/O 错误 |
| **12** | `WINDOW_NOT_FOUND` | `window_selection` | 未找到匹配选择器的窗口 |
| **13** | `AMBIGUOUS_WINDOW_MATCH` | `window_selection` | `--require-unique` 模式下命中多个窗口（附带 `details.candidates`） |
| **14** | `CAPTURE_TIMEOUT` | `window_capture` | 窗口捕获超出 `--capture-timeout-ms` |
| **15** | `WINDOW_MINIMIZED` | `window_capture` | 目标窗口已最小化（附带 `details`：`id`/`hwnd`/`title`/`state`） |
| **127** | `UNKNOWN` | `execution` | 未归类的内部错误 |

---

## 📐 平台差异与坐标系语义

- **原点 `(0, 0)`**：选定显示器、窗口或全景画布的左上角。
- **`--coords logical`（默认）与 `--coords physical`**：逻辑坐标按显示器 `scale_factor` 进行防溢出缩放；物理坐标 1:1 对应原始像素。
- **`screenCoordSpace` 端到端标定**：导出的 `coordinates` 元数据明确包含 `screenScaleFactor` 与 `screenCoordSpace`（Windows `PerMonitorV2` / Linux 为 `"physical"`，macOS 为 `"logical"`），保证鼠标坐标、模板匹配和 `--som --a11y` 锚点可零漂移反算回桌面点击坐标。
- **平台说明**：
  - **Windows**：通过 [`build.rs`](build.rs) 嵌入 `PerMonitorV2` 清单；原生支持 `--class-name`、`--restore` 与完整 Windows UI Automation（`--som --a11y`）。
  - **macOS**：需在系统设置中授予“屏幕录制”权限；自动归一化 Retina 逻辑与物理分辨率差异。
  - **Linux**：通过 `xcap` 支持 X11 与 Wayland 抓屏；光标查询基于纯安全 `x11rb`（X11/XWayland），纯 Wayland 环境下剪贴板推荐使用管道 `rgc-cli -o - | wl-copy`。

---

## 🏛 项目架构

- [`src/main.rs`](src/main.rs) — CLI 入口、监听/录屏编排与统一错误处理。
- [`src/cli.rs`](src/cli.rs) — 基于 `clap` 的类型安全参数解析、冲突组与范围校验器。
- [`src/config.rs`](src/config.rs) — Fail-closed `rgc.toml` 加载、严格字段校验与用户/CWD 分层合并。
- [`src/api.rs`](src/api.rs) — 统一 JSON 响应信封、退出码映射与数据结构契约。
- [`src/coords.rs`](src/coords.rs) — `Screen ↔ Canvas ↔ Image` 双向坐标变换器（`ScreenCoordSpace`）。
- [`src/pipeline.rs`](src/pipeline.rs) — 统一多阶段图像处理流水线（光标 → 隐私脱敏 → 缩放 → 差异 → 视觉分析 → 叠层渲染）。
- [`src/capture/`](src/capture/) — 模块化抓屏核心（`screen.rs`、`window.rs`、`win_uia_window.rs`、`panorama.rs`、`crop.rs`、`cursor.rs`、`redaction.rs`、`dispatch.rs`、`types.rs`）。
- [`src/accessibility/`](src/accessibility/) — Windows UI Automation 控件树遍历（`windows_uia.rs`）、遮挡与脱敏过滤、SoM 空间融合（`mod.rs`）。
- [`src/transform.rs`](src/transform.rs) — 纯安全 Rust 脱敏特效、精确 Alpha 混合、3×5 位图字体、定位网格、像素/瓦片差异与水印。
- [`src/som.rs`](src/som.rs) — 滑动缓存边缘梯度 Set-of-Mark 检测与编号徽标渲染。
- [`src/template.rs`](src/template.rs) — 多尺度 2× 金字塔 `f64` NCC 模板匹配、LRU 缓存与 IoU NMS。
- [`src/action.rs`](src/action.rs) — 点击波纹/拖拽箭头叠层与局部 ROI 变动验证。
- [`src/output.rs`](src/output.rs) — 剪贴板、stdout 流式输出、原子防覆写提交、有界写入器与 PNG/JPEG/动态 WebP/GIF 编码器。
- [`src/stdio.rs`](src/stdio.rs) — 常驻 JSONL stdio 管道与 256 MiB LRU 上一帧缓存。
- [`src/mcp/`](src/mcp/) — MCP JSON-RPC 2.0 服务端（`mod.rs`、`types.rs`、`tools.rs`、`validation.rs`、`session.rs`、`record.rs`、`action.rs`、`resources.rs`、`prompts.rs`、`base64.rs`）。
- [`src/doctor.rs`](src/doctor.rs) 与 [`src/benchmark.rs`](src/benchmark.rs) — 系统环境自检与性能基准测试。

---

## 🧪 测试与基准

```bash
# 无头单元测试与 CLI 契约测试（无需物理显示器）
cargo test --locked

# 实机窗口直抓回归测试（需要活动桌面会话）
cargo test --release --test live_window_capture -- --ignored --nocapture

# 内置捕获/管线/编码延迟基准测试
rgc-cli --benchmark 10 --json
```

---

## 🤝 兄弟项目

如果你只需要 **Windows 平台极简超小体积（~185 KB）原生 C++/WinRT 窗口抓图工具**，或需要通过 **命名管道 Server/Client IPC** 解决 SSH / Windows 服务跨会话截图隔离，欢迎了解兄弟项目 [**`wgc-cli`**](https://github.com/vusiif/wgc-cli)。

---

## 📄 开源协议

基于 [GNU General Public License v3.0 or later](LICENSE)（`GPL-3.0-or-later`）开源。
