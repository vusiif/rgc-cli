# rgc-cli v2.13.0+ 全面代码审查与工程加固报告

- **审查日期**：2026-12-17
- **目标仓库**：`rgc-cli`（commit `eea4f86`，`main` 分支）
- **版本基线**：[Cargo.toml](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/Cargo.toml) 声明 `2.13.0`（含 [CHANGELOG.md](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/CHANGELOG.md) `[Unreleased]` Phase 1–4 变更）
- **审查依据**：`agent-skills`（`code-review-and-quality`、`code-simplification`、`security-and-hardening`、`performance-optimization`、`api-and-interface-design`、`test-driven-development`、`ci-cd-and-automation`）
- **审查方式**：Swarm 四路只读专家审查（`arch-core`、`security-auditor`、`perf-engine`、`qa-mcp-verify`）+ 协调者源码复核 + 本地实测命令验证

---

## 1. 执行摘要与实测基线

### 1.1 本地实测结果

以下检查均在 `c:\Users\IceLolly\Music\Rust\rgc-cli`（commit `eea4f86`）实机执行（其中 `release` 基准由 `perf-engine` 在同提交 Windows 环境下实测）：

| 检查项 | 命令 | 结果 | 关键细节 |
| :--- | :--- | :---: | :--- |
| 代码格式 | `cargo fmt --all -- --check` | **FAILED** (`exit 1`) | **11 个文件**存在格式差异（详见第 6.2 节），直接导致 `.github/workflows/ci.yml:40` 失败 |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | **PASSED** (`exit 0`) | 0 warnings |
| 单元测试 + 集成测试 | `cargo test` | **PASSED** (`exit 0`) | Unit `221 passed, 0 failed, 4 ignored`；`live_window_capture` `7 passed, 0 failed, 2 ignored`（共 228 passed） |
| 依赖安全审计 | `cargo audit` | **FAILED** (`exit 1`) | `serde_json 1.0.154` 存在 **3 个高危/中危漏洞**；另有 **6 条警告**（`chrono` 未维护及 5 个 yanked crate） |
| 依赖策略检查 | `cargo deny` | **未安装** | 本地未安装 `cargo-deny` |
| Release 基准（2560×1440） | `rgc-cli.exe --benchmark 5 --json` | **已实测** | Capture `69.03 ms`；Pipeline `3.81 ms`；SoM `8.82 ms`；PNG(Fast) `16.78 ms`；WebP `15.28 ms`；JPEG `102.03 ms` |

### 1.2 核心结论

`rgc-cli` 在 Phase 1–4 完成了极具工程价值的演进：crate 级 `#![forbid(unsafe_code)]` 完好；[src/coords.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/coords.rs) 的 `ScreenCoordSpace` 端到端坐标系校准与 [src/accessibility/windows_uia.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/accessibility/windows_uia.rs) 的有界 Windows UIA 预取架构设计严谨；[src/capture/window.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs) 的 `WindowCandidate` trait + `MockWindow` 可测性极佳。

但项目目前累积了 **24,124 行** Rust 源码（35 个文件，其中 **10 个文件超过 1,000 行**），跨 CLI / `--stdio` / MCP（8 工具 + 资源 + 提示词）/ `--watch` / `--record` 多入口出现明显的**安全边界不一致、协议契约漂移、热路径锁竞争与测试/文档脱节**。当前共定位出 **5 类 Critical**、**11 类 Required** 与多项 **Optional/Nit** 问题。

---

## 2. v2.12.0 历史审查问题复核矩阵

对照 [rgc-cli-v2.12.0-code-review.md](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/docs/rgc-cli-v2.12.0-code-review.md) 中的 P0 / P1 项，逐项核验当前 `eea4f86` 源码：

| 历史 ID | 问题描述 | 当前状态 | 核验证据与遗留缺口 |
| :--- | :--- | :---: | :--- |
| **P0-01** | 全入口隐私遮罩统一 | **部分修复（仍有绕过）** | `--watch`、`resources/read`、`verify_action`、`find_template` 已接入 `execute_image_pipeline`；但 `--wait-*`/`--verify-click` 轮询、`--som --a11y` UIA 树未脱敏、`build_redactions` 单窗口匹配上限、缺 `RawCapture -> SanitizedCapture` 类型边界 |
| **P0-02** | `--config` 显式配置继承至 MCP | **大部分修复（有缺口）** | `src/main.rs` 已写入 `ACTIVE_CONFIG`；但 `ACTIVE_CONFIG` 为 `None` 时每次 MCP 调用仍重扫 CWD、`DefaultsConfig` 未传递、`security.max_dimension` 被 MCP 忽略 |
| **P0-03** | 隐私配置 Fail-Closed 与严格模式 | **部分修复（有缺口）** | `load_explicit` 调 `try_from_config` 且 `strict = true` 锁死 `allow_missing_mask`；但 `RgcConfig::load(None)` 跳过规则校验、`from_config_and_request` 静默丢弃非法规则、`allow_missing_mask = false`（非 strict）可被请求覆盖 |
| **P1-01** | Session 基线事务性提交 | **已修复** | [src/mcp/session.rs:858-864](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L858-L864) 与 [src/stdio.rs:1096-1097](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/stdio.rs#L1096-L1097) 在编码/写盘成功后提交基线 |
| **P1-02** | 原点 `(0,0)` 裁剪元数据更新 | **已修复** | [src/pipeline.rs:337-346](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/pipeline.rs#L337-L346)、[src/mcp/session.rs:673](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L673) 已按尺寸变化更新 |
| **P1-03** | SoM 跟随二次裁剪重映射 | **部分修复** | `pipeline.rs` 与 `session.rs` 已重映射，但 [src/mcp/session.rs:786-791](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L786-L791) 对部分裁剪元素未重算 `screen_x/y/center_x/center_y` |
| **P1-04** | Session 绑定捕获目标与上下文 | **部分修复** | `session.rs:606` 指纹遗漏隐私策略、`cursor`/`som`/`aroundCursor`、已解析 `activeWindow` ID 与 DPI；`StdioFrameCache` 完全无指纹 |
| **P1-05** | 数值参数范围校验 | **部分修复** | `validation.rs` 新增了 `TryFrom` 辅助函数，但 `tools.rs`、`action.rs`、`record.rs`、`session.rs` 仍存在有损 `as u8/u32` 截断 |
| **P1-06** | MCP Stdio 请求长度上限 | **大部分修复** | `read_bounded_line` 已限制单行 16 MiB；但存在跨 `fill_buf()` 多字节 UTF-8 拆分 Bug、`serde_json` 栈溢出漏洞与 `resources/subscribe` 无界问题 |
| **P1-07** | MCP 文件路径校验与安全写入 | **部分修复（仍有 TOCTOU）** | 已禁止 `..` 与 `\\.\`；但空目录白名单时不规范化父目录、返回值未规范化、temp/rename 无 `create_new` 防覆盖、未拦 UNC 路径 |

---

## 3. Critical 级问题（阻断发布 / 必须优先修复）

### [C-01] 隐私边界多点绕过与侧信道泄漏

1. **同名多窗口仅遮罩第一个且手工遮罩在窗口捕获下偏移**
   - **位置**：[src/capture/redaction.rs:150-151](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/redaction.rs#L150-L151)、[src/capture/redaction.rs:199-201](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/redaction.rs#L199-L201)
   - **根因**：`build_redactions` 对每条 `mask_windows` / `exclude_windows` 规则调用 `find_window(win_list, &wm.query)`，只返回打分最高的 **1 个**窗口；桌面同时存在多个 `"1Password"` 或 `"Terminal"` 窗口时，其余窗口完全裸露。此外 `manual_masks` 只减去 `crop_offset` 而忽略 `monitor_origin`/`window_origin`，在 `--window` 或 `screen://window/{id}` 捕获下遮罩坐标错位。
2. **条件等待与点击验证在脱敏前读取原始帧**
   - **位置**：[src/main.rs:374-385](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/main.rs#L374-L385)、[src/main.rs:449-533](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/main.rs#L449-L533)、[src/stdio.rs:950-984](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/stdio.rs#L950-L984)、[src/mcp/tools.rs:806-839](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/tools.rs#L806-L839)、[src/mcp/session.rs:538-556](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L538-L556)
   - **根因**：`--wait-change`、`--wait-stable`、`--wait-template`、`--verify-click` 均直接对 `capture_target()` 返回的原始图像执行像素比较或模板匹配。Agent 可借此探测被遮罩/排除窗口内的画面变化或特定图标是否存在（侧信道）。
3. **Windows UIA / xcap 无障碍树绕过遮罩泄漏文本**
   - **位置**：[src/pipeline.rs:367-389](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/pipeline.rs#L367-L389)、[src/accessibility/mod.rs:253-362](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/accessibility/mod.rs#L253-L362)、[src/accessibility/windows_uia.rs:291-325](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/accessibility/windows_uia.rs#L291-L325)
   - **根因**：在全屏/区域 `--som --a11y` 下，Stage 8b 查询系统 UIA 控件树并把控件 `role`、`label` 注入输出 JSON 与视觉标注中，未按 Stage 2 的 `redactions` 区域或 `exclude_windows` 进行剔除，导致被遮罩密码管理器/聊天窗口的控件文本直接出现在结构化 JSON 中。
- **修复建议**：
  - 建立类型安全边界 `RawCapture::sanitize(policy) -> Result<SanitizedCapture, CaptureError>`，使等待循环、Diff、模板匹配与编码接口只接收 `SanitizedCapture`。
  - 新增 `find_all_matching_windows` 为每条 `MaskWindow` / `ExcludeWindow` 规则遮罩全部可见命中窗口，并为 `manual_masks` 显式区分屏幕坐标与画布坐标。
  - 对 `a11y_nodes` 执行与 `redactions` / `exclude_windows` 交集过滤后再融合/注入。

### [C-02] 隐私配置 Fail-Closed 旁路与 CWD 配置劫持

- **位置**：[src/config.rs:136-182](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/config.rs#L136-L182)、[src/config.rs:196-203](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/config.rs#L196-L203)、[src/config.rs:234-284](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/config.rs#L234-L284)
- **问题详情**：
  1. `RgcConfig::load(None)` 未调用 `PrivacyPolicy::try_from_config`，且对无法读取或 TOML 语法错误的候选文件静默跳过；`from_config_and_request` 仅 `log::warn!` 跳过非法 `mask_windows`/`mask_regions` 并继续输出截图。
  2. `get_candidate_config_paths()` 将 `./rgc.toml`、`.rgc.toml` 排在 `~/.config/rgc/config.toml` 之前且不合并策略，不可信工作目录中的 `rgc.toml` 可直接覆盖用户级 `strict = true` 与隐私规则。
  3. 当启动期未找到配置文件时，`ACTIVE_CONFIG` 保持 `None`，`get_active_config()` 在每次 MCP/验证调用时都会重新扫描 CWD（会话中途注入配置风险）。
  4. 仅设置 `allow_missing_mask = false` 而未设 `strict = true` 时，请求侧传入 `allowMissingMask: true` 即可降级为放行缺失遮罩。
- **修复建议**：进程启动时将解析结果（含 `RgcConfig::default()`）一次性写入 `ACTIVE_CONFIG`；自动发现命中文件但解析/校验失败时必须 Fail-Closed 报错；用户全局 `strict` 与强制遮罩策略不得被工作目录配置或请求参数降级；`cfg.privacy.allow_missing_mask == Some(false)` 应同样禁止请求侧覆盖为 `true`。

### [C-03] MCP 文件路径 TOCTOU、符号链接穿越、任意本地读与 SMB/NTLM 泄漏

- **位置**：[src/mcp/validation.rs:54-262](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/validation.rs#L54-L262)、[src/output.rs:441-590](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/output.rs#L441-L590)、[src/mcp/record.rs:310-345,539-621](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/record.rs#L310-L345)、[src/main.rs:424,585,602](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/main.rs#L424)
- **问题详情**：
  1. **输出路径校验与写入分离（TOCTOU）**：`validate_mcp_output_path` 在 `allowed_output_dirs` 为空时仅检查目标叶节点的 `symlink_metadata`，放行父目录中的符号链接，且最终返回未规范化的原始 `p.to_path_buf()`（L175）。随后 `save_image_with_options`（L521-587）与 `record.rs` 使用可预测临时文件名 `.tmp_<pid>_<seq>.tmp` + `File::create`（跟随符号链接），再用 `fs::rename`/`fs::copy` 覆盖目标文件——即使 `allowOverwrite=false`，窗口期内的文件或符号链接仍会被覆盖。此外 `resolve_unique_auto_path`（L470）在 100 次碰撞后回退到非独占路径。
  2. **任意本地图片探测与 UNC 外连**：`load_untrusted_image_input`（用于 `diffWith`/`findTemplate`/`waitTemplate`）无任何读目录白名单或符号链接限制，可探测或通过像素差异/模板匹配反推主机任意路径图像；且 `validate_mcp_output_path` 与 `load_untrusted_image_input` 均只拦截 `\\.\` 设备路径，未拦截 UNC 网络路径（`\\server\share\...`、`//server/...`、`\\?\UNC\...`），在 Windows 上可触发外发 SMB 请求泄漏 NTLMv2 凭据。
  3. **CLI 解压炸弹缺口**：`src/main.rs:424,585,602` 直接调用 `image::open` 加载 `--wait-template`、`--diff-with`、`--find-template`，未套用 `image::Limits`。
- **修复建议**：拒绝 UNC / `\\?\` 路径；为空白名单场景同样规范化祖先目录并返回规范化路径；临时文件使用随机后缀 + `OpenOptions::create_new(true)`，`!allow_overwrite` 场景采用独占创建/不覆盖提交；为 `load_untrusted_image_input` 增加读目录白名单策略并统一 CLI 图片加载至有界 `ImageReader`。

### [C-04] `WindowHandleCache` 全局互斥锁跨阻塞 OS 捕获与筛选条件绕过

- **位置**：[src/capture/window.rs:160-175](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L160-L175)、[src/capture/window.rs:1115-1128](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L1115-L1128)、[src/capture/window.rs:1563-1622](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L1563-L1622)
- **根因**：
  1. `capture_window_by_selector` 在持有 `GLOBAL_WINDOW_CACHE.lock()` 期间同步执行 `capture_window_instance_with_options(cached_win, ...)`（超时上限 60s），阻塞同一进程内所有并发捕获与 MCP 资源订阅轮询；若底层出现 panic 还会永久毒化全局锁。
  2. `WindowSelector::direct_target_id()` 在 `self.hwnd.is_some()` 时无视同时存在的 `pid`、`process` 或 `query`，而 `resolve_cached_id` 直接按 `id` 命中 `self.windows`，导致组合筛选条件（如 `--hwnd X --pid Y`）在缓存命中时被静默绕过。
  3. 命中缓存的窗口若处于 `WindowMinimized` 状态（L1585-1587），不会触发驱逐，导致同名另一未最小化窗口无法被选中；`selector_to_id` 在 TTL 内也无容量上限。
- **修复建议**：缓存中保存 `Arc<Window>`（`Arc::clone` 零底层句柄克隆/释放），取到句柄后立即释放 `Mutex` 再执行捕获；仅当无额外约束字段时走 `direct_target_id` 快捷路径（或对命中窗口复核 `pid`/`process`/`query`）；为 `selector_to_id` 增加条目上限并在 `WindowMinimized` 时按需失效或仅在纯净 ID 选择时复用。

### [C-05] MCP `verify_action` 协议破坏、OOM Panic、依赖高危漏洞与 CI 格式红灯

1. **`verify_action` Schema 与编码双 Bug**（[src/mcp/action.rs:24-118, 297-319, 411, 433](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/action.rs#L297-L319)）：
   - 处理函数读取 `allowOverwrite`，但 `get_verify_action_tool_definition` 设置了 `additionalProperties: false` 且未声明 `allowOverwrite`，严格校验 Schema 的 MCP 客户端无法传参。
   - `validate_mcp_output_path` 放行 `["png", "jpg", "jpeg", "webp"]`，但 L411 存盘与 L433 Base64 编码均硬编码 `ImageFormat::Png`，会把 PNG 字节写入 `.jpg`/`.webp` 文件。
2. **DoS / OOM 向量**：
   - [src/template.rs:458](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/template.rs#L458) 执行 `Vec::with_capacity(max_matches)`，而 MCP `tools.rs:700-702, 1072-1075` 与 `stdio.rs:547-548` 未设上限，传入极大 `templateMaxMatches` 可直接触发进程 OOM Panic。
   - [src/mcp/record.rs:229-233](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/record.rs#L229-L233) 对 `scale` 和 `maxDimension` 无范围校验（可传入 `scale: 100.0` 放大 OOM 或 `maxDimension: 2^32` 截断为 `0`）。
3. **已知依赖安全漏洞与 CI 门禁失效**：
   - `Cargo.lock` 中 `serde_json 1.0.154` 存在 **3 个 RustSec 漏洞**：`RUSTSEC-2026-0649`、`RUSTSEC-2026-0650`（解析不可信 `serde_json::Value` 可栈溢出，直接暴露在 MCP/stdio 入口）、`RUSTSEC-2026-0659`，均已在 `>= 1.0.157` 修复。
   - `cargo fmt --all -- --check` 当前失败（11 个文件），`ci.yml` 在主干即处于红灯状态。

---

## 4. Required 级问题（建议下个版本周期内全部修复）

### 4.1 安全边界与资源管理

| 编号 | 问题 | 源码位置 | 影响与修复建议 |
| :--- | :--- | :--- | :--- |
| **R-01** | `security.max_dimension` 被 MCP 忽略且在 CLI/stdio 可绕过 | [src/mcp/tools.rs:539](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/tools.rs#L539)、[src/main.rs:1137-1139](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/main.rs#L1137-L1139)、[src/stdio.rs:883-888](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/stdio.rs#L883-L888) | MCP 工具完全不读该上限；CLI/stdio 在请求自带 `scale` 或更大 `max_dimension` 时直接覆盖配置。应将其作为全入口不可突破的硬上限（同时约束 `scale` 后的分辨率）。 |
| **R-02** | Windows UIA 无界线程泄漏 & `waitTimeoutMs` 无上限挂死 | [src/accessibility/windows_uia.rs:400-438](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/accessibility/windows_uia.rs#L400-L438)、[src/mcp/session.rs:529-536](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L529-L536)、[src/mcp/tools.rs:1102-1105](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/tools.rs#L1102-L1105) | UIA 每次超时（250 ms）都会泄漏独立 COM 线程与套间；与 `window.rs` 不同，无 `AtomicUsize` 并发上限。`capture_session`/`find_template`/`--stdio` 的 `waitTimeoutMs` 允许 `u64::MAX` 锁死单线程循环。应增加在途线程上限（或复用单工作线程）并限制等待上限 `<= 60_000 ms`。 |
| **R-03** | `resources/subscribe` 无界订阅与通知风暴 | [src/mcp/resources.rs:11-39, 185-234](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/resources.rs#L11-L39)、[src/mcp/mod.rs:403-438](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/mod.rs#L403-L438) | 未校验 URI 合法性与订阅数量上限；`compute_resource_fingerprint` 返回 `None`（未知 URI 或已关闭窗口）时，`run_mcp_loop` 将 `has_changed` 判为 `true`，每 2 秒无限推送 `notifications/resources/updated`。需校验 `screen://` 白名单、限制最大订阅数并修正 `None` 指纹语义。 |
| **R-04** | `TEMPLATE_CACHE` 哈希碰撞 / 无字节上限 & `SessionManager` 淘汰会计缺陷 | [src/template.rs:246-292](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/template.rs#L246-L292)、[src/mcp/session.rs:109-144](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L109-L144) | `compute_template_fingerprint` 仅采样约 256 字节且忽略 `color()`，同尺寸模板极易碰撞返回错误结果；64 条 1080p `PreparedTemplate` 可达 ~3.7 GB。`SessionManager::update_with_target` 未先扣除旧帧体积导致提前驱逐无关会话，且缺单帧超限拒绝。需全字节哈希 + 字节上限（如 64 MiB）+ 对齐 `StdioFrameCache::store` 的扣重逻辑。 |
| **R-05** | MCP 数值有损 `as` 截断与非法参数静默降级 | [src/mcp/tools.rs:615-670, 1118-1122](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/tools.rs#L615-L670)、[src/mcp/action.rs:201-245](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/action.rs#L201-L245)、[src/mcp/session.rs:373-376](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L373-L376) | `radius: 2^32` 在 `verify_action` 中截断为 `0`（退化为全屏校验）；`diffThreshold: 300` 截断为 `44`；`find_template` 的 `region` 用 `.parse().ok()` 解析失败时静默退回全屏匹配。统一接入 `parse_optional_u32_range` / `u8_range` 并对非法参数显式报错。 |
| **R-06** | `read_bounded_line` 跨缓冲区拆分多字节 UTF-8 | [src/mcp/mod.rs:355-390](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/mod.rs#L355-L390) | 逐块校验 `fill_buf()` 的 UTF-8，若中文标题或 JSON 字符串跨 `BufReader` 边界截断会误报 `Invalid UTF-8`。应先按 `\n` 收集有界 `Vec<u8>`，再对完整行执行一次 `std::str::from_utf8`。 |

### 4.2 架构、跨平台与接口契约

| 编号 | 问题 | 源码位置 | 影响与修复建议 |
| :--- | :--- | :--- | :--- |
| **R-07** | 跨平台坐标系统一性缺陷（`capture_window_via_monitor_crop` & `panorama.rs`） | [src/capture/window.rs:799-812](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L799-L812)、[src/capture/panorama.rs:43-94](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/panorama.rs#L43-L94) | `capture_window_via_monitor_crop` 硬编码 `WindowCoordSpace::Physical`，与同函数 L828 及 `find_best_monitor_scale_factor_in_space` 的 macOS 逻辑坐标假设自相矛盾。`panorama.rs` 先将 `i64` 转为 `u32` 再 `.min(16384)`（超 `u32::MAX` 会回绕截断，应先 `clamp(1, 16384)`），且未按平台校验显示器坐标/尺寸单位及混合 DPI 拼接。 |
| **R-08** | `fuse_accessibility_and_vision` 非交互容器节点误覆盖视觉元素 | [src/accessibility/mod.rs:210-244](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/accessibility/mod.rs#L210-L244) | 只要中心落入且覆盖率 `> 0.6`，`score` 就达 `0.40 >= 0.20`，无尺寸比惩罚；macOS/Linux 回退节点与 Windows 未命名控件会被外层大 `Window`/`Pane` 节点覆盖成 `role: "Window"`。对 `!node.is_interactive()` 容器应要求较高 IoU（如 `>= 0.4`）或直接排除容器匹配。 |
| **R-09** | 超大文件膨胀与跨入口重复编排（含 `session.rs` 坐标缺失） | [src/capture/window.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs)（2434 行）、[src/cli.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/cli.rs)（1665 行）、[src/pipeline.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/pipeline.rs)（1132 行）、[src/mcp/session.rs:665-798](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L665-L798) | 10 个文件超 1000 行；`CaptureTarget` 与 `PipelineOptions` 在 CLI/MCP/stdio 重复组装 5–8 次；`process_recording_frame` 重复 `execute_image_pipeline` 多个阶段；`session.rs` 自行实现二次裁剪导致被裁剪 SoM 元素未重算 `screen_*` 坐标。建议拆分 `window/` 子模块，抽取共享 `CaptureRequest`/`PipelineOptions` 构建器，让 `session.rs` 复用 `pipeline.rs` 的 `diff_ref_arc` + `retain_pre_diff_image` 链路。 |
| **R-10** | MCP / `--stdio` / Config / CLI 参数契约漂移 | [src/mcp/tools.rs:170, 519-1052, 1118](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/tools.rs#L170)、[src/stdio.rs:420-565](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/stdio.rs#L420-L565)、[src/mcp/prompts.rs:80-83](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/prompts.rs#L80-L83)、[src/cli.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/cli.rs) | 1) `capture_screen` 丢弃 `coordinates`/`clicks`/`drags`，`format` 缺 `"jpg"`/`"gif"` 且未按 `outputPath` 扩展名推断格式，错误输出将所有管道错误硬编码为 `"Privacy redaction failed"`；<br>2) `record_screen` 缺 `activeWindow` 且空目标提前录完全程才失败；<br>3) `find_template` 硬编码 `CoordMode::Physical`（与 `capture_screen` 默认 `Logical` 不一致）；<br>4) `--stdio` 缺 `verify_action` 且未启用 `#[serde(deny_unknown_fields)]`；<br>5) `DefaultsConfig.{format,quality,coords}` 未接通，`main.rs:1147` 仍以逗号拼接写环境变量 `RGC_ALLOWED_OUTPUT_DIRS`（目录含 `,`/`;` 即破坏）；<br>6) `prompts/get` 对必填 `action` 缺省放行而非 `-32602`；<br>7) `cli.rs` 缺失 `--tile-size 0` 等边界校验，且 `--list-monitors`/`--list-windows` 可同时传入 `--som`/`--cursor` 并静默忽略。 |
| **R-11** | 死代码与掩盖不变量的静默回退 | [src/capture/window.rs:1404-1443](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L1404-L1443)、[src/capture/redaction.rs:10-66](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/redaction.rs#L10-L66)、[src/capture/dispatch.rs:97-135](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/dispatch.rs#L97-L135) | `window.rs` 在 `target.x()/y()` 失败时静默回退 `(0,0)`、`scale_factor` 失败时静默回退 `1.0`；`src/capture/` 存在约 18 个仅测试或未使用的公开包装函数（如 `MaskResolutionStatus`、`resolve_mask_region`、`capture_window_with_opts` 等）及未构造的 `ErrorCode::PermissionDenied` / `CursorPositionUnavailable`。应清理死封装，或显式标注测试辅助并透传几何查询异常。 |

### 4.3 性能与并发

| 编号 | 问题 | 源码位置 | 影响与修复建议 |
| :--- | :--- | :--- | :--- |
| **R-12** | 录屏与流式编码资源缺陷 | [src/output.rs:691, 1010, 1112-1117](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/output.rs#L691)、[src/main.rs:932-1052](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/main.rs#L932-L1052)、[src/mcp/record.rs:418-485, 563](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/record.rs#L418-L485) | 1) `GifStreamEncoder::encode_frame` 每帧 `rgba.clone()`（15–33 MB）；`finish()` 对 GIF 为空实现，导致 `main.rs:1052` 在流刷盘及写入 GIF 结束符前读取 `fs::metadata(&path)` 偏小；<br>2) `main.rs` 录屏直接 `File::create` 目标路径（失败即破坏已有文件）且缺少 900 帧/100 MB 上限；<br>3) `mcp/record.rs` 在错误分支调用 `cleanup_temp_file` 时尚未 `drop(stream)`/`drop(record_writer)`，在 Windows 上因文件句柄占用导致清理失败，且 `RecordWriter::Memory` 直到结束才检查大小上限。 |
| **R-13** | 窗口超时重试 CPU 自旋与全局 2-slot 饥饿 | [src/capture/window.rs:25, 892-1007](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/window.rs#L892-L1007) | `timeout_ms > 3000` 若 `xcap` 立即返回超时错，会在无 `sleep` 退避下全核自旋；全局 `MAX_TIMED_OUT_CAPTURE_WORKERS = 2` 会被 2 个挂起窗口占满，饿死其余无关窗口捕获。应增加 50 ms 退避，并按窗口/隔离池管控超时线程。 |
| **R-14** | 热路径全帧克隆与双遍 Diff（含 Stage 语义错位） | [src/main.rs:623-697](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/main.rs#L623-L697)、[src/mcp/session.rs:643-679](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs#L643-L679)、[src/stdio.rs:1003, 1043-1059](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/stdio.rs#L1003)、[src/template.rs:544-547](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/template.rs#L544-L547) | `--tile-diff` 在 CLI / session / stdio 中均与 `calculate_image_diff` 串行扫描两遍全帧；**更严重的是 `main.rs:691` 将 `calculate_tile_diff` 作用在 Stage 8 缩放/标注/裁剪后的 `dynamic_image` 上，导致像素坐标与原参考图错位**。`session.rs` 多次执行全帧 `current_img.clone()`。应合并 bbox + tile 单遍扫描，改为对 Stage 3（脱敏后、变换前）图像算 `tile_diff`，并用 `Arc<DynamicImage>` 共享引用。 |
| **R-15** | O(E×N) 融合循环高频堆分配 & 循环内重复枚举窗口/显示器 | [src/accessibility/mod.rs:78](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/accessibility/mod.rs#L78)、[src/pipeline.rs:508-513](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/pipeline.rs#L508-L513)、[src/capture/screen.rs:81](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/capture/screen.rs#L81) | `AccessibilityNode::is_interactive()` 在双层循环内调用 `self.role.to_lowercase()`，单次可触发高达 25,000 次堆分配，改为 `eq_ignore_ascii_case` 即可零分配。`process_recording_frame` 在遮罩模式下每帧（最高 30 FPS）重调 `get_windows()`；`windows_uia.rs` 失败回退时重复调用 `get_windows()`。 |

---

## 5. Optional / Nit 级优化建议

- **模板匹配 NCC 性能优化**（[src/template.rs:47-156, 353-448](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/template.rs#L353-L448)）：对内积循环做 4/8 路累加展开以激活 LLVM SIMD；对较小模板补齐 2x 粗金字塔；`active_offsets` 压缩为 `(u16, u16, f32)`；`from_image` 复用 `borrow_or_convert_rgba8`。
- **图像处理与编码微优化**：
  - [src/transform.rs:201](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/transform.rs#L201) `MaskEffect::Blur` 改用 `into_rgba8()` 避免整图克隆；[src/som.rs:266-277](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/som.rs#L266-L277) 与 `template.rs:581-592` 矩形边框绘制从遍历 `w*h` 内部改为仅画 4 条边 `O(w+h)`；`detect_ui_elements_from_rgba` 复用单个 `VecDeque`。
  - [src/output.rs:253, 283, 344](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/output.rs#L253) 评估对 JPEG 预先打包 `Rgb8`（当前 2560×1440 JPEG 编码耗时 `102.03 ms`，约为 PNG/WebP 的 6 倍）；WebP 录制评估脏矩形子帧 `ANMF`。
- **基准测试精度**（[src/benchmark.rs:135](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/benchmark.rs#L135)）：`sample_img.clone()` 放在 `Instant::now()` 计时器内部，放大了 `pipeline_ms` 测量值；建议将克隆移出计时块并增加 warmup。
- **内存与外部程序防护**：`read_bounded_line` 在处理完单次超大行后收缩 `line_buf` 容量；[src/output.rs:603-642](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/output.rs#L603-L642) `open_file_in_viewer` 在 Unix 传入 `--` 分隔符并在 Windows 校验规范化文件存在性；[src/cli.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/cli.rs) 用 `ArgGroup` 替代重复 40 项 `conflicts_with_all`。

---

## 6. 测试覆盖、CI/CD 与文档同步审计

### 6.1 测试覆盖缺口与卫生问题

- **几乎零测试的整块核心路径**：
  - [src/main.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/main.rs)（1311 行，0 内联测试）：`--watch`、`--open`、`--verify-click`、`--record`、`--wait-*`、`apply_config_to_cli`、`--completions`、`--benchmark` 全未在进程级集成测试覆盖；[tests/live_window_capture.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/tests/live_window_capture.rs) 未覆盖 `--stdio` 或 `--mcp` 二进制端到端交互。
  - [src/mcp/action.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/action.rs)（481 行，0 内联测试）、[src/mcp/resources.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/resources.rs)（276 行，0 内联测试，含订阅推送线程）、[src/mcp/session.rs](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/src/mcp/session.rs) 的 256 MB/TTL 边界与 `diffOnly` 端到端、`windows_uia.rs` 的 COM 超时保护均缺单元测试。
- **测试卫生**：`stdio.rs:1610` 与 `session.rs:905-932` 使用 `sleep(1-2ms)` 制造 LRU `Instant` 顺序存在 CI 抖动风险；`mcp/mod.rs:825` 在仓库工作目录直接创建测试文件 `test_mcp_overwrite_protect.png` 而非 `temp_dir()`。

### 6.2 CI/CD 审计（`.github/workflows/`）

- [.github/workflows/ci.yml](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/.github/workflows/ci.yml)：
  - L40 `cargo fmt --all -- --check` 当前因 11 个未格式化文件（`api.rs`、`window.rs`、`cli.rs`、`coords.rs`、`mcp/session.rs`、`mcp/tools.rs`、`mcp/validation.rs`、`output.rs`、`pipeline.rs`、`stdio.rs`、`tests/live_window_capture.rs`）而失败。
  - 缺少 `--locked`、MSRV（`1.88`）验证、`cargo audit` / `cargo deny` 安全门禁以及 `--release` 构建测试。
- [.github/workflows/release.yml](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/.github/workflows/release.yml)：推送 `v*.*.*` Tag 后直接构建发布，未运行 `fmt`/`clippy`/`cargo test --release`，也未校验 Git Tag 与 `Cargo.toml` 版本一致。

### 6.3 文档与版本同步缺口

- **版本号与变更日志错位**：[Cargo.toml:3](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/Cargo.toml#L3) 为 `2.13.0`，[CHANGELOG.md:8-48](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/CHANGELOG.md#L8-L48) 将 Phase 1–4 记在 `[Unreleased]`，但 [README.md](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/README.md) 与 [README_zh.md](file:///c:/Users/IceLolly/Music/Rust/rgc-cli/README_zh.md) 已将其作为现行功能展示。
- **MCP 与 `--stdio` 文档缺失**：两份 README 的 MCP 工具列表（L487-513）仅列 6 个工具，完全遗漏 **`find_template`** 与 **`capture_session`**，也未记录 MCP Prompts（`inspect_screen`、`verify_ui_action`、`diagnose_system`）及 `--stdio` JSONL 协议；已有工具参数（如 `capture_screen` 的 `activeWindow`/`clientOnly`/`aroundCursor`/`waitStableMs`/`accessibility`/`allowOverwrite` 等）与响应结构描述过期。
- **CLI 与架构说明过时**：Usage Guide 遗漏 `--watch-threshold`、`--watch-min-percent`、`--watch-count`、`--watch-timeout` 4 个参数；`--list-monitors --json` 与 `--doctor --json` 示例缺少 `x`/`y`/`windowsDetected`/`coordinates`/`captureMethod` 字段；Architecture 章节未列出 `pipeline.rs`、`coords.rs`、`stdio.rs`、`config.rs`、`som.rs`、`action.rs`、`template.rs`、`benchmark.rs`、`accessibility/` 等新增核心模块。

---

## 7. 综合评估与修复路线图

### 7.1 多维工程评分（基于实测与静态审计）

| 评估维度 | 评分（满分 10） | 核心依据 |
| :--- | :---: | :--- |
| 功能与 AI Agent 适配度 | **9.0** | PerMonitorV2、UIA 混合 SoM、增量 Session、`--stdio` 管道与 8 个 MCP 工具覆盖完整 |
| 正确性与契约一致性 | **6.5** | `verify_action` 协议错误、`tile_diff` 阶段错位、多入口参数/坐标契约漂移 |
| 架构与可维护性 | **6.5** | `#![forbid(unsafe_code)]` 与坐标/UIA 边界优秀，但 10 个 >1000 行大文件及重复编排严重 |
| 安全与隐私保障 | **5.5** | 存在条件等待/UIA 隐私绕过、多同名窗口漏遮罩、UNC/TOCTOU 与 `serde_json` 高危 CVE |
| 性能与并发 | **7.5** | 稳态直捕与编码速度优秀，但 `WindowHandleCache` 全局锁持 I/O、`TEMPLATE_CACHE` 缺上限/哈希碰撞、UIA 线程无上限 |
| 测试、CI 与文档 | **6.0** | 核心算法单元测试扎实（228 passed），但 `fmt` 红灯、MCP/CLI 集成测试与 README 同步缺口大 |

### 7.2 建议修复优先级

1. **立即止血（Hotfix / 发版阻断项）**：
   - 运行 `cargo fmt --all` 恢复 CI 绿灯；升级 `serde_json >= 1.0.157` 消除 3 个已知 CVE。
   - 修复 `verify_action` Schema `allowOverwrite` 与格式硬编码 Bug（`C-05`）。
   - 修复 `WindowHandleCache` 全局持锁捕获与 `direct_target_id` 筛选绕过（`C-04`）。
   - 修复 `build_redactions` 多窗口匹配、阻断 UNC 路径、封堵 `templateMaxMatches`/`record_screen.scale` OOM（`C-01`、`C-03`、`C-05`）。
2. **安全与正确性加固（v2.13.1 / v2.14.0-rc）**：
   - 落地 `RawCapture -> SanitizedCapture` 强制隐私边界，并过滤 `--som --a11y` UIA 树中的被遮罩/排除窗口节点（`C-01`）。
   - 收紧 `config.rs` Fail-Closed、CWD 优先级、`ACTIVE_CONFIG` 启动锁定与 `security.max_dimension` 全入口强约束（`C-02`、`R-01`）。
   - 加固 `validate_mcp_output_path` / `save_image_with_options` / `record.rs` 独占文件创建与读白名单（`C-03`、`R-12`），修复 `windows_uia.rs` 线程上限、`resources/subscribe`、`TEMPLATE_CACHE` 指纹与内存预算（`R-02`–`R-06`）。
   - 修复 `main.rs` `--tile-diff` Stage 3 错位、`capture_window_via_monitor_crop` / `panorama.rs` 跨平台坐标 Bug 及 `fuse_accessibility_and_vision` 容器覆盖问题（`R-07`、`R-08`、`R-14`）。
3. **工程清理与发布准备（v2.14.0）**：
   - 拆分 `window.rs` 等超大文件并抽取共享捕获/管道构建器（`R-09`–`R-11`）。
   - 补齐 `verify_action`/`resources`/`--stdio`/`--watch` 集成测试，在 `ci.yml` 增加 `cargo audit --locked` 与 MSRV 1.88 检查。
   - 同步 `Cargo.toml`、`CHANGELOG.md`、`README.md`、`README_zh.md` 切版发布 `v2.14.0`。
