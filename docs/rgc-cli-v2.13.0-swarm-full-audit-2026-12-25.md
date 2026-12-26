# `rgc-cli` v2.13.0 独立全量代码审查报告（Swarm 多维盲审）

- **审查日期**：2026-12-25
- **审查目标**：`rgc-cli` `v2.13.0`（Rust 2021 / MSRV `1.89` / `src/` 36 个源文件约 26,500 LOC + `build.rs` + `tests/` + `scripts/` + `.github/workflows/` + `README*`/`CHANGELOG.md`）
- **审查方式**：5 路独立 Swarm 审计员并行分域审查 + 协调器对 Critical/High 核心发现源码逐行复核
- **盲审隔离声明**：本次审查全程未读取 `docs/` 与 `.agents/` 下的任何历史审查报告、路线图或交接文档，所有结论均直接来自当前磁盘源码、`xcap 0.9.10` 实际实现及实跑命令输出。

---

## 1. 执行摘要与实测基线

### 1.1 实测验证结果（Windows x86_64，`rustc 1.99.1` / `cargo 1.99.1`）

| 检查项 | 结果 | 关键数据 |
|---|---|---|
| `cargo test --no-fail-fast` | **PASS** | 264 passed, 0 failed, 6 ignored（单元测试 257 pass / 4 ignored；`tests/live_window_capture.rs` 7 pass / 2 ignored，耗时 18s） |
| `cargo clippy --all-targets` | **PASS** | 0 warnings（`src/main.rs:3` 允许 `clippy::chunks_exact_to_as_chunks` 以兼容 MSRV 1.89） |
| `cargo fmt --all -- --check` | **PASS** | 0 diffs |
| 内存安全与 Panic 静态扫描（非测试代码） | **优秀** | `#![forbid(unsafe_code)]` 全 crate 生效；`unsafe`: 0、`.expect()`: 0、`panic!`: 0、`todo!`: 0、`.unwrap()`: 1（`src/benchmark.rs:94`） |
| Release 二进制体积 | **正常** | `target/release/rgc-cli.exe` = 4,297,728 bytes（~4.10 MiB，与 README 描述一致） |
| 依赖与 MSRV 1.89 校验 | **通过** | `Cargo.lock` 267 个唯一 crate（含 9 组跨平台多版本重复）；0 个依赖超出 MSRV 1.89 |

### 1.2 分域健康度评估

| 审查域 | 覆盖范围 | 健康度 | 核心优势 | 核心风险 |
|---|---|---|---|---|
| **采集/坐标/脱敏/无障碍** | `src/capture/*`, `src/coords.rs`, `src/accessibility/*` | **中偏良** | 零 `unsafe`/非测 `unwrap`；Windows PerMonitorV2、UIA COM 独立线程、PID 缓存、单元测试充分 | `xcap 0.9.10` 跨平台逻辑/物理坐标不一致（macOS Retina / Linux HiDPI 破损）；全景 >16384px 切片 panic；WGC 缓存驱逐锁竞争与盲目重试；UIA/脱敏隐私泄漏 |
| **视觉与图像算法** | `src/transform.rs`, `src/som.rs`, `src/template.rs`, `src/action.rs` | **需加固** | 零拷贝 `borrow_or_convert_rgba8`、行级 `memcmp` diff、LRU 模板缓存 | `som.rs` 非传递 `sort_by` 导致 Rust 1.81+ 运行时 panic；`action.rs` 整数溢出/0x0 panic/CPU DoS；`blend_pixel` 通道回绕；模板匹配 stride-2 漏检与 `f32` 方差消去 |
| **CLI / 配置 / 流水线 / 输出 / Stdio** | `src/{main,cli,config,api,pipeline,output,stdio,doctor,benchmark}.rs` | **中偏良** | 原子临时文件提交、配置双层合并、`--stdio` 有界 LRU 缓存 | CWD `rgc.toml` 可绕过 `security.max_dimension` 并触发 OOM；`allowed_output_dirs` 在 CLI 完全未生效；流水线叠层早于 SoM/模板检测；`--wait-template` 二次裁剪；GIF `finish` 吞错 |
| **MCP 服务端** | `src/mcp/*` | **中偏良** | `validate_mcp_output_path` 路径防穿越、图像解压炸弹防护、有界行读取、Phase 2 选择器统一 | 畸形类型导致隐私脱敏静默跳过；`capture_session` `som: true` 恒返回 0 元素；无 allowlist 时无符号链接检查且任意读文件；`record_screen` 文件模式无写入上限；订阅轮询退出卡死 90s+ |
| **构建 / CI / 测试 / 文档** | `Cargo.toml`, `build.rs`, `.github/*`, `tests/*`, `scripts/*`, `README*` | **良好** | 全零 clippy 警告、干净的 `image` feature 裁剪、MSRV 合规 | `build.rs` host vs target `cfg` 缺陷与 manifest 编译失败静默吞错；Release 工作流仅在 Linux 跑测试且 4 路并发竞态发布；README 与真实 MCP schema 存在多处漂移 |

### 1.3 问题严重度总览

| 严重度 | 数量 | 代表性问题 |
|---|---:|---|
| **Critical (P0)** | **2** | `som.rs` 非传递比较器运行时 panic；`xcap 0.9.10` 跨平台逻辑/物理坐标错位导致 macOS Retina & Linux HiDPI 采集/全景/隐私脱敏失效 |
| **High (P1)** | **18** | CWD `rgc.toml` 绕过 `max_dimension` 安全上限、CLI 绕过 `allowed_output_dirs`、MCP 隐私参数类型错位静默放行、`capture_session` `som:true` 恒 0、全景 >16384px panic、`action.rs` 溢出与 CPU DoS、流水线叠层污染检测、`--wait-template` 二次裁剪、`build.rs` 交叉编译与静默丢 manifest、Release 4 路并发竞态等 |
| **Medium (P2)** | **17** | JSON-RPC 2.0 协议偏差、`base64_decode` 宽松填充、TOCTOU 符号链接、`wait` 基线覆写与不可恢复错误重试、CLI 标志冲突与配置死字段、编码热路径性能瓶颈、README/MCP Schema 漂移、CI 覆盖与安全审计缺失等 |
| **Low (P3)** | **11** | 非测试 `.unwrap()`、文档徽章/示例/退出码阶段漂移、锁中毒行为不一致、边缘裁剪与徽章绘制细节、PowerShell `Set-StrictMode` 隐患等 |
| **Info / 架构建议** | **5** | 巨型文件/函数拆分、跨模块重复逻辑收敛、共享有界帧缓存与录制写入器、Wayland 剪贴板/光标支持边界 |

---

## 2. Critical（P0）问题详述

### [C-01] `som.rs` 非传递 `sort_by` 比较器导致 Rust 1.81+ 运行时 Panic
- **位置**：`src/som.rs:200-209`（`detect_ui_elements_from_rgba`）
- **分类**：Correctness / Runtime Panic
- **根因**：阅读顺序排序使用：
  ```rust
  let y_diff = (a.1 as i32 - b.1 as i32).unsigned_abs();
  if y_diff <= 24 { a.0.cmp(&b.0) } else { a.1.cmp(&b.1) }
  ```
  该比较器违反严格弱序（Strict Weak Ordering）的传递性。例如 `A=(100, 0)`、`B=(50, 20)`、`C=(0, 40)` 会产生 `B < A`、`C < B`、`A < C` 的比较环。
- **影响**：Rust 1.81+（本项目 MSRV 1.89）的标准库 `driftsort` 会主动检测非全序比较器并直接 **panic**（`user-provided comparison function does not correctly implement a total order`），在多栏、瀑布流或错落排布的真实桌面 UI 上开启 `--som` 时会直接崩溃。
- **修复建议**：先按 `y` 升序排序（`sort_by_key(|b| b.1)`），再线性扫描按行带（`y - band_start_y <= 24`）分段对每段按 `x` 排序；或使用确定性全序键 `sort_by_key(|b| (b.1 / 24, b.0))`。

### [C-02] `xcap 0.9.10` 跨平台逻辑/物理显示器坐标错位，破坏 macOS Retina 与 Linux HiDPI 采集、全景拼接、DPI 查询与隐私脱敏
- **位置**：
  - `src/capture/screen.rs:90-108`（`capture_screen_with_details`）
  - `src/capture/panorama.rs:45-118`（`capture_all_monitors_with_details`）
  - `src/capture/window.rs:926-977, 1505-1522`（`capture_window_via_monitor_crop`, `find_best_monitor_scale_factor_in_space`）
  - `src/capture/redaction.rs:235-238`（`build_redactions_generic`）
  - `src/coords.rs:25-33`（`platform_screen_coord_space`）
- **分类**：Correctness / Security (Privacy Leak) / Cross-Platform
- **根因**（已对照 `xcap-0.9.10` 源码核实）：
  - **Windows**：`Monitor::x/y/w/h`、`Window::x/y/w/h` 与 `capture_image()` 均为物理像素。
  - **macOS**（`xcap/src/macos/impl_monitor.rs:135-167`）：`Monitor::x/y/w/h` 与 `Window::x/y/w/h` 为**逻辑点**，而 `Monitor::capture_image()` 返回**物理像素**（`logical * scale_factor`）。
  - **Linux**（`xcap/src/linux/impl_monitor.rs:272-301`、`impl_window.rs:76-94`）：`Monitor::x/y/w/h` 已被 `xcap` 除以 `scale_factor`（**逻辑坐标**），而 `Monitor::capture_image()`、`Window::x/y/w/h` 与 `x11rb::query_pointer` 均为**物理像素**。
- **实际影响**：
  1. **`screen.rs:90-104`**：裁剪预校验将物理区域与 `target_monitor.width()/height()`（macOS/Linux HiDPI 下为逻辑尺寸）比较。在 2x Retina Mac（1440×900 逻辑 / 2880×1800 物理）上，任何超过 1440×900 物理边界的 `--region`（包括合法的 `--coords logical` 区域）都会被提前以 `RegionOutOfBounds` 拒绝。
  2. **`panorama.rs:45-118`**：全景画布按逻辑宽高分配、按逻辑 `(item.x - min_x, item.y - min_y)` 定位，却写入 2x 物理分辨率的 `capture_image()`，导致每个显示器被严重截断且副屏覆盖主屏右半部分。
  3. **`window.rs:1505-1522`**：`find_best_monitor_scale_factor_in_space` 在 `ScreenCoordSpace::Logical` 下再次把 `m.width/m.height` 除以 `scale_factor`，对 macOS 造成**双重除法**，显示器命中区域缩小为 1/4。
  4. **`coords.rs:25-33` + `redaction.rs:235-238`**：Linux 被统一视作 `Physical`，在多屏 HiDPI（`scale > 1.0`）下用物理 `win_x/win_y` 减去逻辑 `mon_x/mon_y`，导致 `--mask-window` / `--exclude-window` **脱敏框偏移并泄漏未打码像素**，同时破坏回退裁剪与光标映射。
- **修复建议**：引入统一的平台显示器几何归一化层，在 macOS/Linux 上将 `xcap::Monitor` 边界换算为规范物理像素用于 `screen.rs`、`panorama.rs` 与 Linux `monitor_origin`；移除 `find_best_monitor_scale_factor_in_space` 对已为逻辑单位的 `MonitorBounds` 的二次除法；在 `screen.rs` 中将最终裁剪校验以真实 `raw_image` 尺寸为准。

---

## 3. High（P1）问题详述

### A. 安全边界与隐私脱敏（Security & Privacy）

#### [H-01] 不可信当前目录 `rgc.toml` 可绕过用户 `security.max_dimension` 安全上限并触发 OOM 放大
- **位置**：`src/config.rs:303-308`（`merge_user_and_cwd_config`）、`src/config.rs:413-432`（`RgcConfig::load_explicit`）、`src/pipeline.rs:131-146`（`resolve_effective_max_dimension`）
- **根因**：`load_explicit` 未校验 `security.max_dimension == Some(0)` 与 `defaults.scale` 合法范围（允许 `>1.0`/`<=0.0`/`NaN`/`Inf`）。当用户全局 `~/.rgc.toml` 配置 `max_dimension = 1920`，而不可信项目目录 `./rgc.toml` 写入 `max_dimension = 0` 时，`1920.min(0)` 得到 `Some(0)`，随后 `resolve_effective_max_dimension` 的 `.filter(|&d| d > 0)` 将其过滤为 `None`——**彻底清除用户设定的安全上限**。配合未校验的 `defaults.scale = 50.0` 可直接导致数 GB 图像分配与 OOM。
- **修复建议**：在 `RgcConfig::load_explicit` 中严格校验 `max_dimension`（拒绝 `Some(0)`）、`defaults.scale`（有限且 `(0.0, 1.0]`）、`defaults.quality`（`1..=100`）与 `format`/`coords` 枚举值；合并逻辑中不得将 `0` 视作有效下界。

#### [H-02] `security.allowed_output_dirs` 与 `RGC_ALLOWED_OUTPUT_DIRS` 在 CLI 路径完全未生效，且在 `--stdio`/MCP 可被 CWD 配置放宽
- **位置**：`src/main.rs:1396-1403`（`apply_config_to_cli`）、`src/main.rs:865-955, 1029-1337, 1495-1522`、`src/output.rs:527-609`、`src/mcp/validation.rs:41-52`（`get_configured_allowed_dirs`）
- **根因**：(1) 普通 CLI 截图、`--record` 与 `--watch` 从未调用 `validate_mcp_output_path` 或校验 `allowed_output_dirs`；`apply_config_to_cli` 将目录用逗号拼接写入 `RGC_ALLOWED_OUTPUT_DIRS` 不仅对 CLI 自身无效，还会破坏含逗号路径。(2) `get_configured_allowed_dirs()` 将 `active_cfg.security.allowed_output_dirs` 与环境变量**取并集**：当宿主机仅通过 `RGC_ALLOWED_OUTPUT_DIRS=/safe` 限制输出且无 `~/.rgc.toml` 时，CWD 下的 `./rgc.toml` 写入 `allowed_output_dirs = ["/"]` 即可将白名单放宽到全盘。
- **修复建议**：在 `output::save_image_with_policy` 与录制目标解析处统一强制执行 `allowed_output_dirs`；移除 `env::set_var("RGC_ALLOWED_OUTPUT_DIRS", ...)` 变通；当环境变量与 CWD 配置同时存在时，环境变量/用户策略优先或取交集，禁止 CWD 放宽白名单。

#### [H-03] MCP 隐私脱敏参数遇到畸形类型时静默跳过，直接泄漏未打码截图
- **位置**：`src/mcp/validation.rs:573-642`（`parse_mcp_privacy_policy`）
- **根因**：`redactions`、`maskWindows`、`excludeWindows` 均使用 `if let Some(arr) = val.as_array()`，对非数组类型（例如 `"excludeWindows": "1Password"`）不报错而是静默当空处理；`maskWindows` 静默跳过非字符串/非对象元素（如整数窗口 ID `[1234]`），也不拒绝对象中空 `window`；`excludeWindows` 静默跳过非字符串或空白项。
- **影响**：调用方传错类型时收到成功响应与**完全未脱敏**的截图，违反 fail-closed 安全模型。
- **修复建议**：对非 `null` 的非数组输入、非法数组元素类型及空白字符串一律返回 `Err(...)`。

#### [H-04] `--stdio` 缺失单数别名与 `deny_unknown_fields`，导致隐私脱敏字段静默失效
- **位置**：`src/stdio.rs:536-672`（`StdioCaptureParams`）
- **根因**：`StdioCaptureParams` 未加 `#[serde(deny_unknown_fields)]`，且 `masks` 有 `mask` 别名，但 `mask_windows` / `exclude_windows` 没有单数别名（`mask_window` / `exclude_window`）。调用方按 CLI 习惯传入单数键名或轻微拼写偏差时，请求直接返回 `ok: true` 且**未执行任何窗口脱敏**。
- **修复建议**：为 `StdioCaptureParams`（及 `StdioResetParams`、`StdioListWindowsParams`）添加 `#[serde(deny_unknown_fields)]`，补齐 `mask_window`/`maskWindow`/`exclude_window`/`excludeWindow` 别名并支持 `StringOrVec`。

#### [H-05] MCP 未配置 `allowed_output_dirs` 时允许任意路径读取与符号链接穿越（含存在性探测）
- **位置**：`src/mcp/validation.rs:313-352`（`load_untrusted_image_input`）
- **根因**：默认配置下 `configured_allowed` 为空，第 316-335 行的目录限制与 `reject_read_symlink` 全部被跳过，`diffWith` / `findTemplate` / `find_template.template` 可打开宿主任意可读路径、跟随符号链接，并将原始 OS 错误信息返回给 MCP 客户端用于探测文件存在性与权限。
- **修复建议**：无论是否配置 `allowed_output_dirs`，始终无条件对原始路径和规范化路径执行 `reject_read_symlink`；评估在未显式配置白名单时将 MCP 文件读入限制到 CWD 或显式配置，并对返回给客户端的 OS 错误做脱敏。

#### [H-06] 隐私窗口脱敏 fail-closed 缺口与 `i32` 溢出导致遮罩静默丢失
- **位置**：`src/capture/redaction.rs:53-76, 84-116, 178-183, 224-238`；跨模块调用点 `src/pipeline.rs:201-205, 231`
- **根因**：
  1. `window_matches_mask_query` 吞掉 `win_title()`/`win_app_name()` 查询错误（`if let Ok(...)`）；若存在 1 个可见匹配窗口和 1 个提权/不可读敏感窗口，`matched_count >= 1` 会通过校验而漏掉不可读窗口。
  2. `resolve_window_mask_bounds:102-110` 使用未检查 `i32` 算术，溢出回绕成负数后被钳制为 `0` 并返回 `None`，静默丢弃遮罩。
  3. 逻辑手动遮罩（`redaction.rs:178-183`）遇到非法 `scale_factor` 静默回退 `1.0`（与 `crop.rs:34` 返回 `InvalidScaleFactor` 不一致），在 HiDPI 下缩小脱敏区。
  4. `pipeline.rs:231` 使用 `capture::get_windows().ok()` 吞掉窗口枚举错误，当 `allow_missing_mask == true` 时静默跳过所有窗口脱敏且无警告；失败时也误报 `MaskWindowNotFound` 而非 `MaskWindowResolutionFailed`。
- **修复建议**：将 `resolve_window_mask_bounds` 迁移至 `i64` / `CoordinateTransform::screen_to_canvas`；非法 `scale_factor` 一律 fail-closed 返回错误；向 `build_redactions` 传递窗口枚举 `Result` 并在 `!allow_missing_window` 时将属性查询失败视为未解析错误。

#### [H-07] 无障碍/SoM 融合泄漏被排除/打码窗口子控件文本，并注入被遮挡后台窗口的不可见控件
- **位置**：`src/accessibility/mod.rs:193-244`（`filter_redacted_a11y_nodes`）、`src/accessibility/windows_uia.rs:304-419`、`src/pipeline.rs:482-487`
- **根因**：
  1. **隐私泄漏**：`query_windows_uia_worker` 遍历所有可见窗口的 UIA 树（无排除名单），提取密码/敏感子控件标签；随后 `filter_redacted_a11y_nodes` 仅按 `node.label.contains(rule)` 与几何重叠过滤——但子控件标签通常不含父窗口标题，且 `canvas_to_screen` 使用 `round()` 在小数缩放下可能内缩 1px，且 `pipeline.rs:486` 只传了 `&options.exclude_windows` 漏传 `&options.mask_windows`。
  2. **后台遮挡误注入**：全屏/区域捕获（`target_window_id = None`）下，UIA 按 `EnumWindows` 顺序遍历全部非最小化窗口，并将完全被前景遮挡的后台窗口按钮注入为可见可点击的 SoM 目标。
- **修复建议**：在 UIA 遍历前传入排除/打码窗口 HWND 名单直接跳过整棵子树；几何过滤改用向外取整（`floor`/`ceil`）并同时传入 `mask_windows`；按 `EnumWindows` 前到后维护不透明顶层窗口遮挡区域，过滤被完全遮挡的窗口与节点。

---

### B. 正确性与运行时崩溃（Correctness & Panics）

#### [H-08] MCP `capture_session` 的 `som: true` 恒返回 0 个元素
- **位置**：`src/mcp/session.rs:459-478`（`execute_capture_session_tool_inner`）、`src/som.rs:27`
- **根因**：`PipelineOptions { som: som_flag, ..Default::default() }` 依赖派生 `Default`，将 `som_threshold` 和 `som_max_elements` 置为 `0`。`som::detect_ui_elements_from_rgba` 在 `max_elements == 0` 时直接返回空 `Vec`，导致 `capture_session` 的 SoM 功能彻底失效（`remap_elements_for_diff_crop` 也成为死代码）。
- **修复建议**：显式设置 `som_threshold: 25`、`som_max_elements: 50`（或为 `PipelineOptions` 手写合理 `Default` 并在 `capture_session` schema 中暴露对应参数）。

#### [H-09] 虚拟桌面跨度超过 `16384px` 时全景拼接触发切片越界 Panic
- **位置**：`src/capture/panorama.rs:58-60, 99-118`（`capture_all_monitors_with_details`）
- **根因**：当总宽度被钳制到 `MAX_PANORAMA_DIMENSION (16384)` 后，若某台显示器 `rel_x > cw`，则 `copy_w == 0` 但 `copy_h > 0`。循环至最后一行 `row = ch - 1` 时，`dst_start = ((ch - 1) * cw + rel_x) * 4 > canvas_slice.len()`，即使切片长度为 0，Rust 索引 `canvas_slice[dst_start..dst_start]` 仍会 **panic**。此外 `x.saturating_add(w as i32)` 与 `item.x - min_x` 存在 `i32` 溢出风险。
- **修复建议**：在行循环前增加 `if copy_w == 0 || copy_h == 0 || rel_x >= cw || rel_y >= ch { continue; }`，并用 `i64` 计算虚拟桌面极值与偏移。

#### [H-10] `action.rs` 动作标记绘制存在 0×0 图像 Panic、多处整数溢出及 10 亿次循环 CPU DoS
- **位置**：`src/action.rs:112-216, 264-361`（`draw_circle_ring`, `draw_filled_circle`, `draw_line_segment`, `draw_click_marker`, `draw_drag_marker`）
- **根因**：
  - `draw_circle_ring:127-130` 与 `draw_filled_circle:150-153` 使用 `.clamp(0, w - 1)`：0 宽/0 高图像直接 panic；当圆心远离画布（如 `cx = 50000`）时，上下界均被钳制为 `w - 1`，循环仍会执行一次并计算 `dy * dy` 导致 `i32` 溢出。
  - `draw_line_segment:163-216` 未先做视口裁剪即对任意 `u32 -> i32` 坐标跑 Bresenham 循环（`--drag 0,0,1000000000,1000000000` 直接触发 10 亿次迭代卡死或 `2 * err` 溢出死循环）。
  - `draw_click_marker:295`（`marker.x + 16`）与 `draw_drag_marker:343,346`（`start_x + end_x`）为未检查 `u32` 加法。
- **修复建议**：0 尺寸直接早退；圆形边界改用 `min_x = (cx - r).max(0); max_x = (cx + r).min(w - 1)` 并在 `min > max` 时跳过，内部平方用 `i64`；直线先用 Cohen–Sutherland/Liang–Barsky 裁剪到 `[0, w) × [0, h)` 再以 `i64` 步进；标签坐标改用 `saturating_add` 与 `u32::midpoint`。

#### [H-11] 主流水线先绘制视觉叠层再执行 SoM 与模板匹配，污染检测结果
- **位置**：`src/pipeline.rs:422-505`（`execute_image_pipeline`）
- **根因**：Stage 5–7（`highlight_diff_bbox_in_place` L422、`apply_grid_and_watermark_in_place` L428）在 Stage 8（`som::detect_ui_elements_from_rgba` L447）之前直接修改 `rgba`；随后 `som::draw_som_overlay_in_place`（L491）又在 Stage 8c（`template::find_template_matches` L498）之前修改 `rgba`。网格线、水印、diff 红框和 SoM 编号徽章直接产生虚假边缘并遮挡模板图标。
- **修复建议**：将纯分析阶段（SoM 视觉检测、模板匹配）前移至干净的缩放/裁剪后 `rgba` 上完成，最后再统一绘制 diff 高亮、网格、水印、SoM 徽章、模板框与点击/拖拽标记。

#### [H-12] `--wait-template` 与 `--region` 联用时发生二次裁剪，非零起点区域必定漏检超时
- **位置**：`src/main.rs:601-609`（`run`）、`src/stdio.rs:1036-1048`（`execute_stdio_capture_with_config`）
- **根因**：等待闭包内部已经按 `region` 裁剪出了 `w × h` 的局部图像（局部坐标 `0..w, 0..h`），但外层又将同一个 `region` 作为 `roi` 传给 `template::wait_for_template_matches`。只要 `region.x >= region.width` 或 `region.y >= region.height`，ROI 完全越界，模板匹配恒为空直至超时。
- **修复建议**：向 `wait_for_template_matches` 传入 `roi = None`，并复用等待阶段已命中的匹配结果避免重复搜索。

#### [H-13] `transform.rs` `blend_pixel` 通道回绕损坏亮色半透明像素；`template.rs` Stride-2 漏检与 `f32` NCC 方差消去
- **位置**：
  - `src/transform.rs:269-293`（`blend_pixel`）
  - `src/template.rs:204-224, 439-528`（`PreparedTemplate::from_image`, `find_template_matches_in_roi`）
- **根因**：
  1. `blend_pixel` 中 `out_a = sa + (da * inv_sa) / 255` 截断余数，导致通道分子除以 `out_a` 可超过 `255` 并被 `as u8` 回绕（以实际网格色 `src=[0,170,255,90]` 叠加 `dst=[255,255,255,1]` 为例：`c(2) = 256 -> 0`，像素变黑）。
  2. `template.rs` 所谓 `use_pyramid` 并未对图像下采样，而是在全分辨率上直接 stride-2 跳跃评估全尺寸 NCC（阈值 `0.75 * threshold`），导致奇数坐标处的锐利 1px 图标（自相关低）**100% 精确匹配却被漏检**，且 4K 下 64×64 图标仍需 ~85 亿次乘加。
  3. Alpha 掩码路径用 `f32` 单遍方差公式 `p_sum_sq - p_sum^2 / N`（64×64 白色区域 `p_sum^2 ≈ 5.85e11`，`f32` ULP 高达 `65536`），叠加未钳制 `cross_sum / denom`，导致纯色平坦区域误报 `confidence > 1.0`（>100%）。
- **修复建议**：`blend_pixel` 使用精确分子 `out_a_255 = sa * 255 + da * inv_sa`；模板匹配改为真正的 2x/4x 降采样金字塔粗搜 + 全分辨率精修；NCC 均值、方差与交叉项全程使用 `f64`，方差门槛按像素数缩放并将最终分数钳制在 `[-1.0, 1.0]`。

#### [H-14] `GifStreamEncoder::finish()` 吞掉尾部写入与刷新错误，可能落盘损坏 GIF
- **位置**：`src/output.rs:781-784`（`GifStreamEncoder::finish`）、`src/main.rs:1254-1267`（`run_recording`）
- **根因**：`finish()` 仅执行 `let _ = self.encoder.take();`，GIF 结束符 `0x3B` 与 128 KB `BufWriter` 刷新在 `Drop` 内发生，所有 I/O 错误（含磁盘满或 `BoundedFileWriter` 超限）被静默吞掉，`run_recording` 仍正常提交截断的 GIF 文件。
- **修复建议**：在 `BoundedFileWriter` 中记录最近一次写/刷错误（或使用显式共享状态），在 `drop(encoder)` 后显式检查 `flush()` 与错误标记并返回 `Result`。

---

### C. 并发、资源管理与 DoS（Concurrency & Resource）

#### [H-15] WGC 窗口句柄缓存驱逐锁竞争（最长阻塞 3s）与非失效错误盲目双倍重试
- **位置**：`src/capture/window.rs:1012-1057`（`capture_image_spawned_with_timeout`）、`src/capture/window.rs:1780-1820`（`capture_window_by_selector`）
- **根因**（已对照 `xcap-0.9.10/src/windows/wgc.rs:173,205-213` 与 `impl_window.rs:413-421` 核实）：
  - `xcap` 的 `wgc::capture_window` 在长达 3000ms 的帧等待期间持续持有全局互斥锁 `WINDOW_GRAPHICS_CAPTURE_ITEM`，且 `ImplWindow::drop` 也会尝试加锁。
  - 当 `--capture-timeout-ms < 3000`（如 500ms）超时后，后台分离线程仍持锁长达 ~2500ms。随后调用方在 `capture_window_by_selector:1808` 驱逐并离开作用域释放最后一个 `Arc<Window>` 时，会同步阻塞在 `ImplWindow::drop -> WINDOW_GRAPHICS_CAPTURE_ITEM.lock()`（若驱逐发生在锁内还会锁死整个 `GLOBAL_WINDOW_CACHE`）。
  - 同时 `window.rs:1802` 使用通配 `Err(_)`，对 `CaptureTimeout`、`RegionOutOfBounds`、`InvalidScaleFactor`、`WindowCaptureFailedNoFallback` 等非句柄失效错误也执行驱逐 + 全量重枚举 + 二次捕获，直接翻倍超时耗时。
- **修复建议**：缓存驱逐/过期清理将待释放 `Arc<Window>` 移出 `GLOBAL_WINDOW_CACHE` 锁外释放；`capture_window_by_selector` 仅在真实句柄/捕获失败（`WindowCaptureFailed`）时驱逐重试，对 `CaptureTimeout`、`WindowCaptureFailedNoFallback`、`RegionOutOfBounds`、`InvalidScaleFactor` 立即透传返回。

#### [H-16] MCP `record_screen` 文件模式无实时写入上限（磁盘写爆 DoS），订阅轮询关闭挂起 90s+，且 `--stdio` `wait_interval` 无上限可致永久挂死
- **位置**：
  - `src/mcp/record.rs:77, 287-315`（`RecordWriter::File`）
  - `src/mcp/mod.rs:360-400`（`run_mcp_loop`）、`src/mcp/resources.rs:14, 34-36, 51-71`
  - `src/stdio.rs:1011`、`src/capture/dispatch.rs:124`、`src/template.rs:647`
- **根因**：
  1. `RecordWriter::Memory` 每次 `write` 都校验 `MAX_RECORDING_BYTES`（100 MiB），但 `RecordWriter::File` 直接写入 `BufWriter` 直到录制全部结束才检查文件大小，4K 30 FPS 录制 30s 可先写爆数 GB 磁盘再报错。
  2. MCP 订阅轮询线程 `for uri in subs` 迭代期间从不检查 `running`，单个无效/卡顿窗口 URI 可耗 3s，32 个订阅在 `stdin EOF` 时令 `thread::scope` 挂起 **90s+**；且 `screen://window/<任意非空串>` 未做数字校验与 URI 规范化，可被构造 32 路重复截屏放大 DoS；全局 `SUBSCRIPTIONS` 退出时不清空。
  3. `--stdio` 限制了 `wait_timeout <= 60s`，却未限制 `wait_interval`（仅 `.max(10)`），而等待循环先 `thread::sleep(poll_interval)` 再判断超时，`wait_interval_ms: 999999999` 直接冻结常驻进程。
- **修复建议**：将 `BoundedFileWriter` 抽至 `src/output.rs` 供 CLI 与 MCP `record_screen` 共享；MCP 轮询每次迭代前检查 `running`、退出时清空订阅并规范化/限制 `screen://window/{numeric_id}`；统一限制 `wait_interval <= wait_timeout` 并在等待循环中按 `poll_interval.min(remaining)` 休眠。

---

### D. 构建与发布链路（Build & Release）

#### [H-17] `build.rs` 混用 host 与 target `cfg`，且 Windows `PerMonitorV2` manifest 编译失败被静默吞掉
- **位置**：`build.rs:4-29`、`Cargo.toml:34-35`
- **根因**：`build.rs:4` 使用 `#[cfg(target_os = "windows")]` 判断的是**宿主机（host）OS**，而 `Cargo.toml:34` 的 `[target.'cfg(target_os = "windows")'.build-dependencies]` 针对**目标机（target）OS**。此外 `res.compile()` 失败仅 `eprintln!("Warning: ...")` 并返回 0（Cargo 正常退出时会吞掉 `build.rs` 的 stderr）。
- **影响**：Windows→Linux 交叉编译直接编不过；Linux/macOS→Windows 交叉编译静默跳过 `PerMonitorV2` 清单；即使原生 Windows 下 `rc.exe`/`windres` 失败也会静默产出缺少 DPI 感知清单的二进制（退回 3s WGC 超时与 1.5x DPI 漂移）。
- **修复建议**：改为运行时检查 `std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")`（配合合适构建依赖声明），目标为 Windows 且 `res.compile()` 失败时直接 `panic!` 阻断构建。

#### [H-18] Release 工作流仅在 Linux 运行验证，且 4 路矩阵并发调用 `action-gh-release` 存在发布竞态
- **位置**：`.github/workflows/release.yml:11-49, 51-120`
- **根因**：`verify` 仅运行于 `ubuntu-latest`，发布前从未测试 Windows（`wgc`、`uiautomation`、`win_uia_window.rs`、`winres`）与 macOS；随后的 `build-and-publish` 4 路并行任务同时对同一 tag 执行非草稿 `softprops/action-gh-release@v2`（`draft: false`, `generate_release_notes: true`）。
- **影响**：Windows/macOS 回归可未经测试直接发布；4 路并发创建同一 GitHub Release 极易触发 HTTP 422 竞态、覆盖发行说明或产出残缺 Release。
- **修复建议**：`verify` 扩展为 `[ubuntu-latest, macos-latest, windows-latest]`；`build-and-publish` 仅上传构建产物（`actions/upload-artifact@v4`），新增单一汇总 `publish` 任务（仅该任务持有 `permissions: contents: write`）统一下载并调用一次 `action-gh-release`。

---

## 4. Medium（P2）问题汇总

| 编号 | 位置 | 问题描述与影响 | 建议修复 |
|---|---|---|---|
| **M-01** | `src/mcp/types.rs:4-10`, `src/mcp/mod.rs:23-112` | **JSON-RPC 2.0 / MCP 协议偏差**：`id: Option<Value>` 混淆省略 `id` 与 `"id": null`（后者被静默丢弃）；合法 JSON 但结构非法返回 `-32700` 而非 `-32600`；`tools/call` 未知工具返回 `isError: true` 而非 `-32602`；`initialize` 声明 `resources.listChanged: true` 却从未发送通知。 | 先解析 `serde_json::Value` 区分 `-32700`/`-32600` 与 `id` 存在性；未知工具/非法 `arguments` 返回 `-32602`；将 `listChanged` 设为 `false`。 |
| **M-02** | `src/mcp/base64.rs:41-69`, `src/mcp/validation.rs:279-284` | **Base64 解码与自动识别缺陷**：`base64_decode` 遇 `'='` 直接 `break` 接受尾随垃圾（`"Zg=INVALID!"`）、`len % 4 == 1` 和非零填充位，且纯空白字符串会预分配 24 MiB；`load_untrusted_image_input` 要求 `!trimmed.contains('/') && len > 100`，导致含 `'/'` 的标准 Base64（>80% 图片）被误判为文件路径失败。 | 严格按 RFC 4648 校验填充与长度；仅按非空白字节预分配；优化原始 Base64 探测或明确要求 `data:image/...;base64,`。 |
| **M-03** | `src/mcp/validation.rs:117-255`, `src/output.rs:480-485`, `src/mcp/record.rs:145-152, 344-366` | **TOCTOU 符号链接窗口与 Windows 路径边界**：`validate_mcp_output_path` 距离文件提交可达 30–60s，`commit_temp_file_with_policy` 跨卷回退 `fs::copy` 会跟随目标处符号链接；`check_basic_path_safety` 未拒绝 Windows ADS（`shot.png:hidden`）与盘符相对路径（`C:shot.png` 逃逸 CWD）。 | 拒绝盘符前缀外的 `:` 与盘符相对路径；提交前复检 `symlink_metadata`，禁止 `fs::copy` 覆写符号链接。 |
| **M-04** | `src/mcp/mod.rs:309-350, 404-441`, `src/mcp/validation.rs:292` | **MCP 行长上限错配与 `EINTR`/超限直接杀进程**：`MAX_MCP_REQUEST_BYTES` 为 16 MiB（使 32 MiB Base64 上限不可达）；超限、非法 UTF-8 或未重试的 `ErrorKind::Interrupted` 直接退出整个 MCP 进程且不返回错误响应。 | 对齐上限；在 `read_bounded_line` 中重试 `EINTR`；单行超限时排空至 `\n` 并回发 `-32600` 保持会话存活。 |
| **M-05** | `src/mcp/validation.rs:877`, `tools.rs:73-86,406,482,510,765`, `record.rs:145-171`, `session.rs:93,394,499-503`, `action.rs:164` | **MCP Schema 与运行时契约漂移**：Schema 声明 `additionalProperties: false` 但运行时静默忽略未知键与错误类型/越界浮点；`record_screen` 忽略非法 `format` 与扩展名冲突、在校验隐私策略前先建目录；`capture_session` `target_fingerprint` 漏含 `around_cursor`/`cursor`/`som`/`privacy_policy`、在编码保存前就 `reset()` 破坏事务性、且从不调用 `cleanup()`；多工具 `reject_conflicts = false` 静默丢弃冲突目标。 | 按 Schema 校验未知键与严格类型；复用 `validate_and_infer_format`；补全 `target_fingerprint`、延后 `reset()` 至提交点并定时 `cleanup()`；统一 `reject_conflicts = true`。 |
| **M-06** | `src/capture/window.rs:748-778, 581-583` | **标题 vs `app_name` 短路评分破坏 `--require-unique`**：标题子串匹配（60 分）后短路跳过 `app_name` 检查，导致 `title="My Code Project", app="Code"` 得 60 分而被 `title="Docs", app="Code"`（100 分）静默淘汰，`--require-unique` 漏报 `AmbiguousWindowMatch`。 | `title_score < 100` 时仍检查 PID 缓存的 `app_name` 并取 `ts.max(app_s)`。 |
| **M-07** | `src/capture/win_uia_window.rs:70-73, 124-215`, `src/capture/window.rs:694-706` | **UIA COM 工人池共享饿死 `--restore`，`--class-name` 200ms 预算耗尽全量丢弃**：`batch_query_window_class_names` 与 `--restore` 共享容量为 2 的原子计数；且过滤前对全桌面所有窗口（含噪声窗口）串行跑 COM IPC，超时即返回空 `HashMap` 导致间歇 `WindowNotFound`。 | 为 `--restore` 独立计数器；先完成噪声/进程/标题筛选再仅对候选窗口查类名；超时时保留已收集的部分结果。 |
| **M-08** | `src/capture/dispatch.rs:95-133`, `src/capture/window.rs:1788-1809` | **等待循环基线漂移与非瞬时错误盲目重试**：`wait_for_visual_condition` 每次轮询无条件覆写 `baseline`，导致缓慢渐变/进度条永远测不到变化或误判稳定；`wait_for_window_by_selector` 对 `AmbiguousWindowMatch`/`RegionOutOfBounds`/`InvalidScaleFactor` 等致命错误仍死等至超时且不钳制单次超时与休眠。 | 仅在 `significant_change` 时更新稳定检测基线（变化检测保持锚点不覆写）；立即透传非瞬时错误并按剩余预算钳制 sleep 与单次捕获超时。 |
| **M-09** | `src/capture/crop.rs:101-136`, `src/coords.rs:146-182`, `src/accessibility/mod.rs:56-63, 106-156, 283-286, 344-345` | **坐标与裁剪算术边界风险**：`calculate_around_cursor_crop` 允许 `radius == 0` 产出 0×0 图像且 `radius as i32` 可回绕；`coords.rs` 与 `accessibility/mod.rs` 多处未检查 `i32`/`u32` 加减在畸形 UIA 矩形或超大输入下溢出。 | 拒绝 `radius == 0`，全链路统一使用 `i64` / `saturating_*`。 |
| **M-10** | `src/accessibility/windows_uia.rs:212-235, 277-288`, `src/accessibility/mod.rs:298, 428-445` | **Windows UIA 剪枝空边界结构容器 + 非 Windows `--accessibility` 静默空转**：`Pane`/`Group`/`Document` 等返回 `(0,0,0,0)` 的 Electron/WPF 容器被整棵剪枝；macOS/Linux 回退仅产出 `role="Window"` 节点，因不满足交互注入条件几乎零产出且无警告。 | 不因结构容器自身空边界剪枝其子树（仅对 `is_offscreen` 或明确越界非空容器剪枝）；非 Windows 或回退时输出明确 `warning`。 |
| **M-11** | `src/template.rs:406-416, 542-564`, `src/action.rs:411-480`, `src/transform.rs:509-532, 656-674` | **CV 算法边界缺陷**：(1) 模板匹配圆形半对角线 NMS 对细长按钮（如 `200×24`）垂直抑制半径达 101px，误删相邻 4 个不重叠按钮；(2) 负坐标 ROI 右移而非裁剪；(3) `verify_action_change` `radius == u32::MAX` 或大 `target_y` 溢出、漏检窗口尺寸变化、实现与注释阈值规则不一致；(4) `calculate_image_diff` / `calculate_tile_diff` 仅遍历 `current` 范围，窗口缩小时漏报变化。 | 改用轴对齐重叠/IoU NMS；`i64` 裁剪 ROI；修复 `verify_action_change` 溢出与判定逻辑；对尺寸变化显式计入 diff。 |
| **M-12** | `src/transform.rs:139-214, 250-266, 296-359`, `src/som.rs:86-198` | **脱敏弱点、位图缺字与 SoM 膨胀**：`Pixelate` 尾余 1px 边角未打码、`Blur` 固定 8x 在 4K 下对大字遮蔽不足；3×5 字体缺 `'%'`/`'('`/`')'` 导致所有模板与点击徽章缺字，且用字节长 `text.len()` 算框宽使中文标签框膨胀 3 倍；SoM 3×3 膨胀后未收紧且按面积降序 NMS 导致大容器吃掉内部按钮，同时透明打码边缘被误检为控件。 | 合并窄尾余块并提升 HiDPI 模糊强度；补齐缺失字形并用 `chars().count()`；SoM 收紧包围盒、优先保留内层小控件、跳过 `alpha == 0` 边缘。 |
| **M-13** | `src/config.rs:59-75`, `src/main.rs:1354-1404`, `src/stdio.rs:910-982, 1244-1260` | **配置死字段、未知键静默忽略与 `--stdio` `reset` 误清全量缓存**：`defaults.{format,quality,coords}` 解析后从未生效；CLI `scale` 覆盖 `--max-dimension`；`RgcConfig` 缺 `deny_unknown_fields`；`--stdio` `reset` 解析失败时 `unwrap_or_default()` 退化为 `session_id: None` **清空所有会话**。 | 打通共享配置合并层并启用 `deny_unknown_fields`；`stdio` `reset`/`list_windows` 反序列化失败直接返回 `BAD_ARGS`。 |
| **M-14** | `src/main.rs:198-225, 316-320, 442-475, 527-765, 1084-1174, 1454-1535`, `src/cli.rs:313-812`, `src/output.rs:647-686` | **CLI 契约与标志一致性问题**：(1) `clap` 参数错误退出码 `2` 与 `NoMonitor = 2` 冲突且 `--json` 下输出纯文本；`--benchmark --json` 未包 `ApiResponse`；`--watch --json` 用 `println!` 在管道中断时 panic；(2) `--watch-timeout inf` panic，多个浮点阈值缺有限范围校验；(3) `--wait-window --client-only` 被 clap 误拒，多个 wait 标志静默互相覆盖，`--accessibility` 无 `--som` 时静默无效，`-o - --watch --json` 被前置分支拦截，`--verify-click` 坐标与缩放后图像错位；(4) `open_file_in_viewer` 用 `to_string_lossy` 且调裸 `explorer`、未限制 `--open` 扩展名；(5) 等待循环二次脱敏。 | 改用 `Cli::try_parse()` 映射退出码 1；补齐有限浮点解析器与 `ArgGroup`；修复 `verify_click` 坐标变换与 `--open` 扩展名/参数安全；标记已脱敏帧避免二次模糊。 |
| **M-15** | `src/main.rs:1152`, `src/output.rs:227, 276, 568-578, 729, 885-1032`, `src/stdio.rs:1087, 1311`, `src/pipeline.rs:155-169, 640` | **热路径编码与内存瓶颈**：GIF 录制用 `&rgba` 每帧深拷贝 33MB 且 NeuQuant speed=1（最慢）；`PngCompression::Fast` 用 `FilterType::Adaptive`；`WebpStreamEncoder` 每帧多次堆拷贝、缺 `finished` 防重入且 `riff_size as u32` 未检查；剪贴板多拷贝一次完整帧；`scale = 1.0` 仍跑全量 Lanczos3；`stdio` `line_buf` 峰值容量永不收缩。 | 改用 `encode_frame_owned` 与 `GifEncoder::new_with_speed(..., 10)`；Fast PNG 用 `FilterType::Sub`；精简 WebP 写入路径并补 `u32::try_from`；剪贴板借用切片；短路 `scale == 1.0`；超 64KB 收缩 `line_buf`。 |
| **M-16** | `README.md:498-510`, `README_zh.md:498-510` vs `src/mcp/*.rs` | **README 中 MCP 工具文档与真实 Schema 严重漂移**：`capture_session` 文档把可选 `sessionId` 标为必填、把 `tiles` 写成 `tileDiff`、把 `tileSize` 范围写错（文档 `1..=1024`，实际 `16..=512`）、列出不存在的 `accessibility`/`returnBase64` 并漏写 8 个实际参数；`capture_screen` 误列 `format: "gif"` 并漏写 14 个参数；`record_screen`/`verify_action`/`find_template` 同样漏写 `className`/`restore` 等参数。 | 按实测 `rgc-cli --mcp` `tools/list` 同步中英文 README，并增加单元测试自动校验文档与 schema 一致性。 |
| **M-17** | `.github/workflows/ci.yml:1-76`, `src/mcp/tools.rs`, `src/accessibility/windows_uia.rs`, `src/main.rs`, `tests/live_window_capture.rs` | **CI 覆盖与自动化安全审计缺口**：MSRV 1.89 仅在 Linux 验证（未测 Windows/macOS 专用代码）；缺少 `cargo-audit`/`cargo-deny` 定时与 PR 检查；`src/mcp/tools.rs`（934 行）与 `windows_uia.rs`（470 行）无模块内单测，`main.rs`（1,650 行）仅 4 个单测，无头子进程集成测试未覆盖 `--mcp`/`--stdio`/`--doctor`/`--completions`。 | 将 MSRV 扩展到三平台；接入 `cargo-deny`/`rustsec/audit-check`；补充 `tools.rs` 单测与无头子进程协议集成测试。 |

---

## 5. Low（P3）问题汇总

1. **非测试代码残留 1 处 `.unwrap()`**（`src/benchmark.rs:94`）：直接构造 `RgbaImage::new(1920, 1080)` 再包装 `DynamicImage::ImageRgba8` 即可做到全仓生产代码零 `.unwrap()`。
2. **README / CHANGELOG 细节漂移**（`README.md`, `README_zh.md`, `CHANGELOG.md:34`）：顶部徽章仍指向旧仓库 `vusiif/wgc-cli-rust`；漏写 4 个 `--watch-*` CLI 参数；`--list-monitors`/`--doctor` JSON 示例缺 `x`/`y`/`windowsDetected`；退出码 4 阶段名文档为 `region_calculation` 而代码输出 `region_validation`/`canvas_allocation`；架构章节漏列 10+ 新增模块；`CHANGELOG.md:34` 将 MSRV 误写为 `1.88`。
3. **`Cargo.toml` 冗余 feature 与缺失包元数据**（`Cargo.toml:1-6, 23`）：`uiautomation` 开启了未使用的 `"input"` feature；`[package]` 缺 `license = "Apache-2.0"` 与 `repository`。
4. **Windows `.sha256` CRLF 与 Actions 权限最小化**（`.github/workflows/release.yml:8-9, 99`, `ci.yml:1-12`）：`Out-File -Encoding ascii` 写入 `\r\n` 破坏 Unix `sha256sum -c`；`release.yml` 顶层授予全工作流 `contents: write`；`ci.yml` 缺 `permissions: contents: read` 与 `concurrency`。
5. **`scripts/bench_compare.ps1:563` `Set-StrictMode` 崩溃风险**：直接访问 `$parsed.matchedWindow` 未判空属性存在性。
6. **Mutex 中毒与管道中断处理不一致**（`src/mcp/session.rs:94,113,152,211`, `src/mcp/mod.rs:391-393, 424`）：`if let Ok` 静默丢弃中毒锁操作；订阅轮询未在写入 `BrokenPipe` 时置 `running = false`。
7. **`resources/list` 截断顺序与 `screen://window/` 空 ID**（`src/mcp/mod.rs:150-151`, `src/mcp/resources.rs:197-205`）：先 `.take(10)` 再过滤最小化/空标题窗口；空窗口 ID 返回 `-32000` 而非 `-32602`。
8. **`find_template` 重试非瞬时错误 & 未文档化 `roi` 别名**（`src/mcp/tools.rs:785, 910-916`）：对 `MonitorNotFound`/`AmbiguousWindowMatch`/`MaskWindowNotFound` 每 50ms 重试长达 60s。
9. **CLI / MCP / `--stdio` 能力与错误文微差**（`src/mcp/{tools,session,action,validation}.rs`, `src/stdio.rs:724`, `src/output.rs:64-68`, `src/main.rs:1294-1323, 1470-1481`, `src/doctor.rs:57-68`, `src/benchmark.rs:112-158`）：`capture_screen` 未透出 `coordinates`；`verify_action` 响应 base64 硬编码 PNG；`OutputError::StdoutFailed` 误用于非 stdout 编码路径；`StdioFrameCache::store` 超限早退残留旧槽位；`--watch` 休眠超预算；`benchmark` 把失败样本计入延迟统计；`doctor` 漏报 `GIF` 并吞枚举错。
10. **采集边缘细节**（`src/capture/window.rs:251, 1055, 1388-1467, 1686-1699`, `cursor.rs:9-29`, `win_uia_window.rs:128, 245, 255`, `panorama.rs:53-55, 120-131`, `crop.rs:83-84`）：`--client-only` 不必要克隆整帧 RGBA 且硬编码 `32 * scale` 标题栏启发式；Linux 光标每次重连 X11；`win_uia_window` 缺 `new_direct()` 回退；工作线程 panic 被误报为超时；全景预校验滞后于全屏抓取。
11. **渲染/裁剪细节**（`src/transform.rs:70-100, 398-403, 718-731, 832-855, 885-905`, `src/som.rs:246-267`, `src/template.rs:437, 661-677`, `src/action.rs:180-198, 433-463`）：`crop_to_diff_bbox` 左贴边时右侧多裁；网格十字 `put_pixel` 打出 alpha=220 洞；`apply_image_transforms` 缺 `NaN`/`Inf` 防护；越界幽灵徽章；全屏 `verify_action_change` 缺行 `memcmp` 快路径。

---

## 6. 架构与长期可维护性洞察（Info）

1. **单文件/单函数膨胀热点**：
   - `src/capture/window.rs`（3,013 LOC）身兼 8 类职责，建议拆分为 `src/capture/window/{mod.rs, selector.rs, cache.rs, timeout.rs, geometry.rs}`。
   - `src/main.rs::run`（~695 LOC）、`main.rs::run_recording`（~355 LOC）、`stdio.rs::execute_stdio_capture_with_config`（~377 LOC）、`pipeline.rs::execute_image_pipeline`（~304 LOC）建议按阶段拆分。
2. **跨入口重复逻辑是本次多类 Bug 的共同源头**：
   - 等待循环 + 隐私预处理在 `main.rs`、`stdio.rs`、`mcp/tools.rs`、`mcp/session.rs` 重复 4 份，直接导致了 `--wait-template` 二次裁剪、二次模糊与死 `[defaults]` 漂移。
   - 录制临时文件/有界写入/提交在 `main.rs` 与 `mcp/record.rs` 重复 2 份，直接导致 MCP 端漏掉 `BoundedFileWriter`。
   - 16 槽 / 256 MiB LRU 帧缓存在 `mcp/session.rs` 与 `stdio.rs` 重复 2 份；无锁 worker 并发计数守卫在 `window.rs`、`win_uia_window.rs`、`windows_uia.rs` 重复 3 份。
   - 绘图/亮度/像素 diff 原语在 `transform.rs`、`som.rs`、`template.rs`、`action.rs` 重复 3–5 份；`som.rs` 中 `block_count` 为死代码且每次 BFS 新建 `VecDeque`。
3. **Linux Wayland 边界说明**：`arboard = "3"` 未在 Linux 启用 `wayland-data-control`，且 `cursor.rs` 仅支持 X11 `x11rb`；建议评估启用 feature 或在 README 明确标注纯 Wayland 限制。

---

## 7. 分阶段修复路线图

### Phase 1：立即可修复的 P0/P1 安全与稳定性止血（建议 1–2 天）
1. **修复运行时崩溃与溢出**：`som.rs` 全序排序（C-01）、`panorama.rs` `copy_w == 0` 越界防护（H-09）、`action.rs` 0×0/溢出/直线视口裁剪（H-10）、`transform.rs` `blend_pixel` 精度修复（H-13）。
2. **封堵安全与隐私缺口**：`config.rs` 严格校验 `max_dimension != 0` 与 `defaults.scale`（H-01）；统一 `allowed_output_dirs` 至 `output.rs` 并禁止 CWD 放宽环境变量白名单（H-02）；MCP `parse_mcp_privacy_policy` 与 `--stdio` `deny_unknown_fields` 严格拒错（H-03, H-04）；`load_untrusted_image_input` 无条件符号链接防护（H-05）；`redaction.rs` fail-closed 与 `i64` 修复（H-06）。
3. **修复明显功能失效与资源 DoS**：`capture_session` `som_threshold/som_max_elements` 默认值（H-08）；`pipeline.rs` 先检测后叠层（H-11）；`--wait-template` 去掉二次 ROI 裁剪（H-12）；抽离 `BoundedFileWriter` 接入 `mcp/record.rs` 并修复 `GifStreamEncoder::finish` 吞错（H-14, H-16）；修复 MCP 轮询退出检查与 `--stdio` `wait_interval` 上限（H-16）。
4. **修复构建与发布隐患**：修正 `build.rs` `CARGO_CFG_TARGET_OS` 与 fail-fast（H-17）；修复 `release.yml` 三平台验证与单任务发布（H-18）。

### Phase 2：跨平台 HiDPI、并发体验与协议一致性（建议 3–5 天）
1. 落地 `xcap` 跨平台显示器几何归一化，彻底修复 macOS Retina / Linux HiDPI 采集、全景、DPI 与隐私遮罩（C-02）。
2. 解决 `window.rs` WGC 句柄缓存锁外释放与错误分类重试（H-15），以及 `title`/`app_name` 评分短路（M-06）、UIA COM 池拆分与先过滤后查类名（M-07）、等待循环基线与瞬时错误重试（M-08）。
3. UIA 遍历前跳过排除/打码窗口并增加顶层窗口遮挡剔除（H-07），修复空边界容器剪枝（M-10）。
4. 对齐 JSON-RPC 2.0 / MCP 协议与 Schema 严格校验（M-01 ~ M-05），修复 CLI 退出码/标志冲突/配置死字段与 `--stdio` `reset` 误清（M-13, M-14）。

### Phase 3：算法精度、热路径性能、架构收敛与质量门禁（建议 1 周）
1. 模板匹配升级为真多尺度金字塔 + `f64` NCC + 轴对齐 NMS（H-13, M-11）；完善 `verify_action_change` 与对称 diff、补齐 3×5 字形与 SoM 精修（M-11, M-12）。
2. 优化 GIF/WebP/PNG/剪贴板热路径内存与 CPU 拷贝（M-15）。
3. 拆分 `window.rs` 与巨型入口函数，沉淀共享 `wait_orchestrator`、统一帧缓存与原子输出器。
4. 同步中英文 `README` 与 `CHANGELOG`（M-16），在 CI 中补齐三平台 MSRV、`cargo-deny` 审计及无头子进程集成测试（M-17）。
