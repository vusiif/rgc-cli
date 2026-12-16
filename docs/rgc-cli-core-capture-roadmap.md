# rgc-cli 基础捕获能力优化计划（对标并超越 wgccli）

> **产品定位划分**
> - **`wgccli`（已冻结，基准标杆）**：Windows 专属、极致轻量（185.5 KB）的单窗口 WGC 截图工具。
> - **`rgc-cli`（主力演进）**：跨平台（Windows / macOS / Linux）、多功能、面向 AI Agent 与电脑控制（Computer Use）的视觉基础设施。
>
> **本计划目标**：先把 `rgc-cli` 最底层的**窗口发现、单窗口捕获速度、画面精准度、DPI 坐标一致性、Agent 调用确定性**打磨到追平并超越 `wgccli` 的水准，再向上释放 MCP 常驻、增量 diff、SoM 与无障碍树等电脑控制优势。

---

## 一、当前实测基线与差距分析

**实测环境**：Windows 10 Build 19045，主屏 2560×1440 @ 150% DPI，每项 1 次预热 + 5 次实测。
**对比目标**：Antigravity Electron 窗口（`Chrome_WidgetWin_1`，逻辑 `1499×951` / 物理 `2228×1417`）与 PotPlayer 窗口（物理 `2560×1440`）。

| 维度 | `wgccli` v1.7.5（标杆） | `rgc-cli` v2.13.0（现状） | 目标（追平 / 超越） |
| :--- | :--- | :--- | :--- |
| 二进制体积 | 185.5 KB | 5.08 MB (release LTO+strip) | 跨平台多功能可接受，保持 ≤ 6 MB |
| 列窗口耗时 (`--json`) | 中位数 30.5 ms | 中位数 29.2 ms | ≤ 30 ms，且补齐 `pid` / `state` 等字段 |
| **CLI 单窗口 PNG 耗时** | **中位数 375.6 ms** | **3348.2 ms（慢 8.9 倍）** | **≤ 350 ms（CLI 冷启动超越 wgccli）** |
| **MCP 常驻单窗口耗时** | 不支持图像直出，需落盘 | 同样受 3s 超时拖累 | **≤ 120 ms 且单轮直出 Image Base64** |
| **窗口像素精度** | `2228×1417`（100% 准确） | `2169×1370`（左侧被切、右侧漏桌面） | **100% 物理像素精准匹配，零裁偏** |
| **遮挡与浮层隔离** | 完全隔离桌面壁纸与置顶 OSD | 降级整屏裁剪，遮挡物与 OSD 全穿帮 | **原生窗口纹理抓取，无视遮挡与浮层** |
| 整屏捕获性能（优势保留） | 不支持 | CLI 322.5 ms / 常驻内存 ~100 ms | 保持并复用 WGC 会话进一步压低延迟 |

---

## 二、已查明的底层根因（源码级实证）

### 根因 1：`build.rs` 缺失 Per-Monitor V2 DPI Manifest，引发 `xcap` WGC 3 秒超时死循环
1. [build.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/build.rs) 仅写入了版本资源，**未嵌入 Windows Per-Monitor V2 DPI Awareness Manifest**，导致 `rgc-cli.exe` 运行时为 `DPI Unaware`。
2. `xcap 0.9.10` 在 `src/windows/utils.rs` 中通过 `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` 获取窗口边界，该 API 无论调用进程是否 DPI Aware 均返回**物理像素**（`2228×1417`）。
3. `xcap 0.9.10` 在 `src/windows/capture.rs`（L92–L104）检测到“目标窗口 DPI Aware、当前进程非 DPI Aware”时，将已是物理像素的宽高**再次乘以 `scale_factor` (1.5)**，得到 `3342×2126` 传入 `wgc::capture_window`。
4. `texture_to_frame` 检查 `x + width > src_desc.Width`（`3342 > 2228`）返回 `Err("ROI out of bounds")`。
5. `xcap` 的 `wgc.rs`（L144–L147）在 `FrameArrived` 回调里用 `?` **静默吞掉了该错误**，未向 channel 发送帧，主线程 `recv_timeout(3000ms)` 干等整整 3 秒后报 `timed out waiting on channel`。

### 根因 2：Fallback 路径存在二次 DPI 缩放，导致裁切错位与坐标契约失真
- 当 `target.capture_image()` 超时后，[src/capture/window.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L114-L212) 回落到 `capture_window_via_monitor_crop`。
- `compute_monitor_relative_window_crop` 将 `xcap` 在 Windows 上已返回的物理像素坐标/宽高（`[261, 47]`, `2228×1417`）**再次乘以 `scale_factor` (1.5)**，导致选区右移下移并撞屏边 clamp 为 `2169×1370`，画面左裁右漏，同时输出 JSON 中的 `coordinates` 映射基准也一并失真。

### 根因 3：窗口选择器确定性不足，易导致 Agent 误抓
- [src/capture/types.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/types.rs) 与 [src/capture/window.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L17-L109) 的 `WindowInfo` 缺少 `pid`、`state`（normal/minimized/maximized）等关键字段，也不支持十六进制 HWND（如 `0x000B0CAC`）输入。
- `find_window` 仅支持模糊子串匹配并静默取第一个非最小化窗口，缺少 `wgccli` 已验证高价值的 `--exact`、`--require-unique`、`--pid`、`--process` 约束。

### 根因 4：面向电脑控制的真无障碍树尚未接通
- [src/accessibility/mod.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/accessibility/mod.rs#L306-L350) 的融合算法已完备，但 `query_system_accessibility_nodes` 目前仅通过 `xcap` 枚举顶层窗口作为 `"Window"` 节点，尚未接入真正的 OS 无障碍控件树（Windows UIA / macOS AX / Linux AT-SPI）。

---

## 三、分阶段实施计划

> **当前进度（2026-12-17 全阶段真机验收通过）**：**Phase 1、Phase 2、Phase 3、Phase 4 已全部实现并通过 Windows 150% DPI 真机验收**（`cargo test` 228 passed、`cargo clippy --all-targets -- -D warnings` 0 warnings、真机回归与 Windows UIA 测试全绿；Antigravity `2228×1417` CLI PNG `fast` 332.77 ms / `balanced` ~325–352 ms & 271.6–362.9 KB 双超 `wgccli` 367.06 ms & 381.6 KB；`--stdio` 常驻直出 Base64 35.5–41.1 ms；Windows UIA `--som --a11y` 在 Chrome / Antigravity 上 52–53 个 `hybrid` 控件与光标 `drift=(0,0)` 像素级对齐，release 体积 5.43 MB）。

### Phase 1（P0）：止血与地基修复 — Windows 单窗口极速精准捕获 ✅ 已完成
**目标**：彻底消灭 3 秒超时与 DPI 裁偏，Windows 单窗口 CLI 耗时降至 **≤ 350 ms**，像素 100% 精准且隔离遮挡。

1. **T1.1 嵌入 Windows Per-Monitor V2 DPI Manifest**
   - 在 [build.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/build.rs) 中通过 `winres::WindowsResource::set_manifest` 嵌入标准 `PerMonitorV2` 清单（零 `unsafe` 代码，保持 `#![forbid(unsafe_code)]`）。
   - 编译 release 后立即在 150% DPI 环境下实测 Electron、PotPlayer、资源管理器/终端等多类窗口，验证 `target.capture_image()` 是否 0 警告直出 WGC 帧及实际耗时。
2. **T1.2 兜底 `xcap` WGC 窗口边界与超时的潜在残留问题**
   - 核实加完 Manifest 后是否存在“DWM 扩展边框尺寸比 WGC `item_size` 大 1~2px”或“静态无重绘窗口等待首帧”导致的偶发超时。
   - 若 `xcap` 仍有边界问题：评估（a）向 `xcap` 提补丁/用安全封装 crate，或（b）在独立隔离的平台子模块实现直连 Windows WGC（参照 `wgccli` 的 `item.Size()` 真实纹理尺寸读取 + 显式超时控制，绝不吞错）。
3. **T1.3 修复 Fallback 坐标与全链路坐标系契约**
   - 梳理并显式区分各平台 `xcap::Window` / `Monitor` 返回的坐标单位（Windows 物理像素 vs macOS 逻辑坐标），修复 [src/capture/window.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L114-L194) 中的 `compute_monitor_relative_window_crop` 和 `find_best_monitor_scale_factor`，消除二次乘 DPI。
   - 核对整屏、单窗口、`--client-only`、`--region` 在 100% / 125% / 150% / 200% 及异构多屏下的 `coordinates` 输出，确保 `image_to_screen` 与真实鼠标点击坐标零误差。
4. **T1.4 显式暴露捕获路径，禁止静默降级误导 Agent**
   - 在 JSON 元数据（`CaptureMetadata` / MCP 响应）中新增 `captureMethod`（如 `"direct_window"` / `"monitor_crop_fallback"`）与 `warnings` 字段；支持严格模式（如 `--no-fallback` 或默认在明确要求单窗口时可感知降级）。

---

### Phase 2（P1）：对标 `wgccli` 的确定性窗口发现与选择器 ✅ 已完成
**目标**：窗口定位的准确性、防呆能力与错误自恢复能力达到并超过 `wgccli`。

1. **T2.1 丰富窗口元数据 (`--list-windows` / MCP `list_windows`)**
   - 在 `WindowInfo` 中补充 `pid`（`xcap::Window::pid()` 已提供）、`is_focused`、`is_maximized`、`state`（`normal` / `minimized` / `maximized`）以及 Windows 下的 `hwnd`（十六进制字符串便于与外部工具互通）。
2. **T2.2 补齐确定性窗口选择器（CLI 与 MCP 同步）**
   - `-w` / `window` 兼容十进制 ID、十六进制 HWND（`0x...`）、标题与进程名。
   - 新增 `--exact`（精确匹配标题/应用名）、`--require-unique`（多匹配时失败并返回候选窗口列表 JSON，方便 Agent 自主消歧）、`--pid <PID>`、`--process <NAME>`。
3. **T2.3 可控的超时与窗口状态策略**
   - 增加 `--capture-timeout-ms`（默认合理值而非硬编码盲等）；
   - 明确最小化窗口处理策略（保持默认不抢焦点不误修改用户窗口状态，返回带清晰 `suggestion` 的结构化 `WindowMinimized` 错误；按需评估是否提供显式 `--restore` 开关）。

---

### Phase 3（P2）：超越 `wgccli` 的性能压榨与真机回归门禁 ✅ 已完成
**目标**：在保持多功能优势的同时，做到单次 CLI 更快、MCP 常驻断层领先、且再不出现基本功退化。

1. **T3.1 冷启动与高频路径优化**
   - 当按精确 ID / HWND 抓窗时，避免在 `get_window_infos` / `find_window` 中对无关窗口触发昂贵的 `GetFileVersionInfoW`（`app_name()` 会读磁盘 exe 版本信息，实测是列窗口和查找时的主要开销来源）。
   - MCP 常驻模式下复用图形设备与窗口列表缓存（短 TTL 或按需刷新），将连续单窗口抓取 + WebP 编码 + Base64 返回压进 **100 ms 以内**。
   - 评估 PNG 压缩参数（`CompressionType::Fast` vs `Default`）提供 `--fast` 或默认平衡档，兼顾编码速度与文件体积（实测 `rgc-cli` 内置 PNG 编码 21.8 ms 已经很快，但输出体积比 `wgccli` 偏大，可测一下不同 filter/compression 组合的体积与耗时拐点）。
2. **T3.2 建立真机回归测试与对标 Benchmark**
   - 在 `tests/` 新增 `#[ignore]` 真机集成测试（`cargo test -- --ignored`）：
     - 验证抓当前/标准窗口走直接路径（非 fallback）；
     - 验证耗时阈值（如单窗口 < 500 ms）；
     - 验证输出图像宽高与窗口物理尺寸一致、非全黑、非全透明；
     - 验证窗口被遮挡时仍能准确抓到目标窗口内容。
   - 保留一份轻量对标脚本，便于在 Windows 本机随时横向复测 `rgc-cli` vs `wgccli`。

---

### Phase 4（P3）：夯实电脑控制（Computer Use）专属能力 ✅ 已完成
**目标**：完成前三个阶段后，真正拉开与纯截图工具的代差。

1. **T4.1 接入真实 OS 无障碍控件树**
   - 将 [src/accessibility/mod.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/accessibility/mod.rs) 的 `query_system_accessibility_nodes` 升级为真实平台控件树（Windows UIA 优先，其次 macOS AXUIElement / Linux AT-SPI），与现有的 SoM 融合算法（IoU + containment）打通，实现 `--som --a11y` 输出真实按钮/输入框语义与精确点击中心点。
2. **T4.2 坐标映射端到端闭环校准**
   - 覆盖单窗口 + `--client-only` + `--scale` / `--max-dimension` + `--crop-changed` 组合场景，保证 `coordinates` 反算回桌面点击坐标误差为 0 px。

---

## 四、验收标准（Definition of Done）

完成 Phase 1–3 后，须在 Windows 150% DPI 真机环境通过以下全部门槛：

1. **性能门槛**：同窗口（~2228×1417）CLI PNG 抓取中位数 **≤ 350 ms**（追平或超越 `wgccli` 的 375.6 ms）；MCP 常驻单窗口 WebP/PNG 回传 **≤ 120 ms**。
2. **精度门槛**：输出分辨率与目标窗口真实物理尺寸 100% 一致，无裁偏、无桌面壁纸/置顶 OSD 穿帮。
3. **确定性门槛**：支持 `--hwnd`（含 `0x` 十六进制）、`--pid`、`--process`、`--exact`、`--require-unique`，多匹配时返回完整候选清单。
4. **工程门槛**：`cargo test` 全绿、真机 `#[ignore]` 回归测试全绿、`cargo clippy --all-targets` 零告警、跨平台构建（Windows / macOS / Linux CI）通过。
