# rgc-cli v2.12.0 代码审查与优化建议

- 审查日期：2026-11-24
- 项目：[vusiif/rgc-cli](https://github.com/vusiif/rgc-cli)
- 审查版本：v2.12.0（main 分支）
- 审查方式：第三轮静态源码审查，对照 v2.6.0、v2.11.0 的历史审查结果
- 文档用途：缺陷修复、架构优化、功能规划与回归测试

> **审查限制：** 本报告整理自上一轮对公开源码的静态审查，未重新获取仓库、锁定单一 Commit SHA、实际编译、运行跨平台截图测试或执行性能基准。源码行号可能随 main 分支更新而变化。性能数字为理论估算，修复状态仍需回归测试验证；建议版本号和 API 示例均为提案，而非现有功能或正式发布计划。P0 表示应优先处理的隐私安全风险，不代表已经证实发生真实数据泄露。

## 1. 总体评价

v2.12.0 的 Cargo.toml 和 CHANGELOG.md 均已更新，声明的 Rust 最低支持版本（MSRV）为 1.88。项目已从跨平台截图 CLI 逐渐发展为面向 AI Agent 的桌面视觉基础设施。

| 版本 | 主要定位 | 能力演进 |
| --- | --- | --- |
| v2.6.0 | 基础截图工具 | 截图、录屏、隐私遮罩、MCP、SoM |
| v2.11.0 | AI Agent 视觉工具 | 统一 Pipeline、增量会话、模板匹配、动画 WebP、坐标变换 |
| v2.12.0 | 稳定性与性能强化 | 高 DPI 遮罩、解压炸弹防护、LRU 修复、统一捕获调度、减少录屏内存复制 |

当前功能覆盖较丰富，下一阶段的重点应放在安全边界、组合功能的正确性、资源管理以及长期运行可靠性，而非单纯增加参数和输出格式。

参考：[Cargo.toml](https://github.com/vusiif/rgc-cli/blob/main/Cargo.toml)、[CHANGELOG.md](https://github.com/vusiif/rgc-cli/blob/main/CHANGELOG.md)。

## 2. 上轮审查问题复核

| 上次发现的问题 | v2.12.0 状态 |
| --- | --- |
| CLI 与 MCP 隐私规则不统一 | 已引入统一 PrivacyPolicy，但仍有边界问题 |
| 严格遮罩模式静默失败 | 已改进状态模型和错误处理 |
| 客户区坐标重复偏移 | 已修正相关实现 |
| Session 裁剪坐标错误 | 已改进，仍有特殊边界遗漏 |
| Session 输出格式错误 | 已增加格式推断 |
| 输出目录白名单失效 | 已增加 Fail-Closed 检查 |
| Rust MSRV 不准确 | 已修正为 1.88 |
| MCP 录屏 Schema 不一致 | 更新日志显示已修复 |
| 高 DPI 隐私遮罩偏差 | 已增加 DPI 映射 |
| Session LRU 淘汰错误 | 已修复相关逻辑 |
| 录屏重复复制图像 | 已改进 |

以上依据更新日志及部分对应源码核对，不代表全部修复均已通过运行验证。

## 3. P0：隐私与安全问题

### P0-01：Watch 模式和部分 MCP 接口未统一执行隐私遮罩

虽然已有 `CaptureTarget`、`capture_unified()` 和 `PrivacyPolicy`，但统一捕获入口不等于统一安全处理入口。

| 功能入口 | 隐私遮罩情况 |
| --- | --- |
| CLI 普通截图 | 已接入 |
| CLI 录屏 | 已接入 |
| MCP `capture_screen` | 已接入 |
| MCP `capture_session` | 已接入 |
| MCP `record_screen` | 已接入 |
| CLI `--watch` | 未完整接入 |
| MCP `resources/read` | 未接入 |
| MCP `verify_action` | 未接入 |
| MCP `find_template` | 在未遮罩图像上匹配 |

**源码位置：**

- [src/main.rs:866–962](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs#L866-L962)：Watch 直接调用 `save_image(&current.image, ...)`。
- [src/mcp/resources.rs:73–111](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/resources.rs#L73-L111)：直接对原始截图进行 Base64 编码。
- [src/mcp/action.rs:184–285](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/action.rs#L184-L285)：Verify Action 直接标注和输出原始图像。
- [src/mcp/tools.rs:1155–1196](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/tools.rs#L1155-L1196)：模板匹配直接处理未遮罩图像。

**影响：** 在启用全局隐私策略时，部分截图、变化检测、匹配结果仍可能包含或间接暴露敏感信息。模板匹配并不直接返回完整屏幕，但可能透露特定内容是否存在。

**建议：** 建立强制隐私处理层，避免每次新增功能时手动补遮罩。

```mermaid
flowchart TD
    A[RawCapture] --> B[Privacy Enforcement]
    B --> C[SanitizedCapture]
    C --> D[普通截图与录屏]
    C --> E[Watch 与 Session]
    C --> F[MCP Resources 与 Verify Action]
    C --> G[模板匹配与其他视觉分析]
```

利用 Rust 类型系统限制原始图像的外部输出。以下为设计示意：

```rust
pub struct RawCapture {
    // 原始图像及捕获元数据；字段保持私有
}

pub struct SanitizedCapture {
    // 完成安全策略处理后的图像及元数据
}

impl RawCapture {
    pub fn sanitize(
        self,
        policy: &PrivacyPolicy,
    ) -> Result<SanitizedCapture, CaptureError> {
        // 应用强制隐私规则
        todo!()
    }
}
```

对外编码、写文件、剪贴板、匹配、OCR 和其他分析接口只接受已脱敏的数据。注意：不能仅通过公开构造函数或公开原始字段轻易绕过类型约束。

**验收建议：** 使用同一张含有敏感标记的测试图，分别执行 CLI 普通截图、录屏、Watch 和全部 MCP 视觉接口，确认规则一致且敏感信息不会出现在图像、分析结果或变化通知中。

### P0-02：显式 MCP 配置文件没有被完整继承

**位置：** [src/main.rs:89–107](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs#L89-L107)、[src/config.rs:132–177](https://github.com/vusiif/rgc-cli/blob/main/src/config.rs#L132-L177)。

启动时读取 `--config` 指定文件，但启动 MCP Server 时未传入完整配置对象；MCP 内部又通过 `RgcConfig::load(None)` 搜索默认配置。即使部分安全配置通过环境变量传递，显式配置的隐私规则仍可能未生效。

建议将配置在启动时解析、校验并固定为共享上下文：

```rust
pub struct AppContext {
    pub config: RgcConfig,
    pub privacy: PrivacyPolicy,
    pub limits: ResourceLimits,
    pub sessions: SessionManager,
}
```

CLI、MCP 工具、资源订阅及录屏共享同一个上下文，不重复搜索配置。若未来支持热重载，应原子替换已验证的策略，并处理既有 Session 的基线失效问题。

**验收建议：** 在默认配置与显式配置含有不同遮罩规则的情况下，使用 `--config` 启动 MCP，验证所有工具均使用显式配置。

### P0-03：隐私配置解析失败后仍可能继续截图

**位置：** [src/config.rs:84–129](https://github.com/vusiif/rgc-cli/blob/main/src/config.rs#L84-L129)，以及 [src/mcp/session.rs](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/session.rs)。

部分遮罩规则使用 `if let Ok(...)` 解析，非法规则被直接忽略。Session 请求级规则有类似处理。`allowMissingMask` 请求参数还可能覆盖全局严格策略。

建议：

- 隐私规则解析返回 `Result<PrivacyPolicy, ConfigError>`，携带规则位置和错误原因。
- 显式配置文件不存在、无法读取或包含非法隐私规则时停止启动。
- 区分普通默认设置与强制安全策略；请求只能增加保护，不得降级强制保护。
- 在 JSON 或诊断日志中明确区分规则已应用、目标不可见、未找到目标和执行失败；诊断信息本身也应避免泄露敏感数据。

**验收建议：** 对非法矩形、未知遮罩模式、缺失配置文件和试图关闭强制策略的 MCP 请求执行负向测试，确认失败时不会输出原始截图。

## 4. P1：功能正确性与资源安全

| ID | 问题 | 潜在影响 | 修复建议 |
| --- | --- | --- | --- |
| P1-01 | Session 提前更新基线 | 输出失败后客户端可能错过变化 | 成功生成输出及响应后提交基线 |
| P1-02 | 原点裁剪时未更新坐标尺寸 | 图片尺寸与坐标元数据不一致 | 根据是否裁剪更新，而不是判断偏移是否非零 |
| P1-03 | SoM 元素未跟随二次裁剪 | Agent 点击错误位置 | 重新映射并过滤元素 |
| P1-04 | Session 未绑定捕获目标与配置 | 切换窗口、显示器或缩放后增量语义错误 | 保存目标与配置指纹，不一致时重置基线 |
| P1-05 | 数值转换前未验证范围 | 整数截断或非法值被接受 | 使用 TryFrom 和强类型参数校验 |
| P1-06 | MCP 请求长度没有上限 | 超大 JSON 请求可能消耗过量内存 | 在读取阶段实施字节上限 |
| P1-07 | MCP 文件路径校验与写入分离 | 特定并发及符号链接条件下可能绕过覆盖限制 | 安全打开文件，统一写入策略 |

参考：[src/mcp/session.rs](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/session.rs)、[src/mcp/tools.rs](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/tools.rs)、[src/mcp/mod.rs](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/mod.rs)。

### P1-01：Session 状态更新应具有事务性

目前 Session 在实际保存与编码前更新基线。如果图片输出失败，调用方没有得到新帧，但下一次调用可能显示无变化。

| 当前流程 | 建议流程 |
| --- | --- |
| 捕获新帧 | 捕获新帧 |
| 计算差异 | 计算差异 |
| 更新基线 | 编码 / 保存 |
| 编码 / 保存 | 构造成功响应 |
| 返回响应 | 提交新基线并返回响应 |

更可靠的方案是增加 `frameId`、`baseFrameId`、确认机制与全量重同步能力。仅在服务端生成响应成功后更新基线，不能保证客户端已经实际收到响应；显式 ACK 可处理传输中断或客户端丢失帧的情况。

### P1-02 / P1-03：Session 二次裁剪未完整更新元数据

当前存在类似条件：

```rust
if diff_crop_offset != (0, 0) {
    // 更新 CoordinateTransform
}
```

从 `(0, 0)` 开始的裁剪也可能缩小图像，不能仅依赖偏移值判断是否发生裁剪。SoM 元素坐标也需要同步更新。

建议封装 `crop_with_metadata()`，统一维护：

- 原始图像尺寸、输出尺寸、裁剪偏移与缩放比例。
- 屏幕坐标、窗口坐标与输出图像坐标的映射。
- 光标位置、SoM 元素边界、模板匹配坐标。
- 超出裁剪范围的元素过滤，以及部分相交元素的裁剪策略。

增加原点裁剪、非零偏移裁剪、负坐标显示器、混合 DPI、缩放后裁剪的回归测试。

### P1-04：Session 基线应绑定捕获上下文

保存捕获目标 ID、显示器布局、坐标映射、缩放参数、隐私策略及其他影响差异语义的配置指纹。若上下文变化，则明确重置基线并返回全量图像，而不是继续比较不兼容的帧。

### P1-05 / P1-06：统一参数与请求限制

- 使用强类型 Serde 请求结构和 `TryFrom` 等显式转换，校验负数、溢出、非有限数、零值以及超大参数。
- 对 MCP stdio 请求在反序列化前实施字节限制；仅在解析完成后限制大小并不能解决读取阶段的内存风险。
- 将图片像素数、解码大小、编码结果、会话缓存、录屏时间和请求执行时间纳入统一资源预算。

### P1-07：文件输出安全

对不允许覆盖的输出使用独占创建，而不是先检查 `exists()` 再写入。针对白名单目录、符号链接、并发创建和错误清理建立统一的安全写入逻辑。跨平台安全路径打开方案需要根据平台能力设计并实际验证。

## 5. 性能优化

### 5.1 Session 缓存的总内存预算

[SessionManager](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/session.rs) 当前最多保留 16 个会话，每个会话保存 `DynamicImage`，读取记录时还可能深度复制图像。

理论占用（原始 RGBA，每像素 4 字节）：

| 分辨率 | 单张图像 | 16 个 Session |
| --- | ---: | ---: |
| 1920 × 1080 | 7.91 MiB | 126.6 MiB |
| 2560 × 1440 | 14.06 MiB | 225.0 MiB |
| 3840 × 2160 | 31.64 MiB | 506.3 MiB |
| 7680 × 4320 | 126.56 MiB | 2025 MiB（约 1.98 GiB） |

不包含编码器、临时缓冲区及额外克隆。

建议采用 `Arc<DynamicImage>` 共享不可变图像，增加 `max_cache_bytes`（例如 256 MiB，可配置），综合会话数、内存、TTL 和 LRU 进行淘汰；增加缓存统计及主动清理机制。注意共享引用仍可能延长图像生命周期，需要对实际驻留内存进行测量。

### 5.2 模板匹配内存优化

位置：[src/template.rs:35–89](https://github.com/vusiif/rgc-cli/blob/main/src/template.rs#L35-L89)。

当前灰度画布使用三个 `Vec<f64>` 存储灰度像素、积分图和平方积分图。

| 分辨率 | 三个数组的理论占用（近似） |
| --- | ---: |
| 1920 × 1080 | 47.5 MiB |
| 2560 × 1440 | 84.4 MiB |
| 3840 × 2160 | 190 MiB |
| 7680 × 4320 | 760 MiB |

建议：

- 使用 `u8` 或 `f32` 保存灰度像素，评估积分图数据类型与数值精度、溢出边界。
- 增加 ROI 局部搜索与预处理模板缓存。
- 评估可选 Rayon 并行计算，测量线程开销和内存带宽影响。
- 建立多分辨率、多模板尺寸、低对比度与重复元素的基准测试。
- 图片解码限制不等同于算法工作内存限制；应在分配积分图前验证资源预算。

### 5.3 资源变化检测与分块哈希

位置：[src/mcp/resources.rs:169–190](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/resources.rs#L169-L190)。

当前资源指纹约间隔采样 512 个字节，可能遗漏局部变化；非 RGBA8 图像可能只计算缓冲区长度的哈希，不能可靠识别相同尺寸的内容变化。

建议将脱敏后的屏幕划分为 64×64 或 128×128 Tile，对每块计算哈希，只对变化块进行精确 Diff。

```mermaid
flowchart LR
    A[脱敏后图像] --> B[分块哈希]
    B --> C[与历史哈希比较]
    C --> D[变化块精确 Diff]
    D --> E[Session / Watch / MCP Resources]
```

可在单一算法基础上同时支持变化检测、多块增量返回和资源订阅去重。需明确哈希碰撞、阈值、尺寸变化以及隐私策略变化时的处理规则。

### 5.4 其他工程改进

| 方向 | 建议 |
| --- | --- |
| MCP 参数解析 | 强类型 Serde 请求结构，减少手动 JSON 解析 |
| MCP 协议 | 评估版本协商、取消请求、结构化工具结果 |
| 依赖管理 | 增加 cargo audit、cargo deny |
| 错误处理 | 统一错误码、错误类型和重试建议 |
| 混合 DPI | 独立维护显示器坐标变换 |
| 性能基准 | P50/P95/P99 延迟、吞吐、峰值内存、编码后大小 |
| 发布流程 | MSRV 构建检查、跨平台集成测试 |

CI 的完整现有覆盖情况未能确认；以上属于建议检查与补强的方向，不应直接认定为当前 CI 完全缺失。

## 6. 推荐新增功能

### 6.1 原生 OCR 文字识别

- 推荐度：5/5；开发难度：中高。
- 提供文字、边界框、置信度与语言信息，减少 Agent 对整张截图的视觉推理依赖。
- Windows、macOS 优先评估系统 OCR API；Linux 提供可选后端；使用 feature flags 控制依赖和二进制体积。

建议命令：

```bash
rgc-cli --ocr --json
rgc-cli --find-text "Settings"
rgc-cli --find-text "Save" --highlight
```

OCR 必须遵守统一隐私策略；除专门用于脱敏的受控内部流程外，仅识别已脱敏图像。

### 6.2 完整系统无障碍控件树

- 推荐度：5/5；开发难度：高。
- 在已有 Accessibility 框架上完善 Windows UI Automation、macOS Accessibility、Linux AT-SPI 后端。
- 支持真实按钮、文本框、菜单、焦点状态及可操作状态，视觉检测作为回退。
- 建议增加 MCP `get_ui_tree`、`find_element`、`inspect_element`。
- 明确平台权限、后端可用性、坐标语义和隐私过滤规则。

### 6.3 智能条件等待

- 推荐度：5/5；开发难度：中。
- 在现有等待屏幕变化的基础上，支持等待文字出现、模板出现或消失、目标窗口出现、屏幕稳定等条件。
- 支持超时、采样间隔、取消和清晰的失败原因。

```bash
rgc-cli --wait-stable 500
rgc-cli --wait-text "Completed"
rgc-cli --wait-template button.png
rgc-cli --wait-window "Settings"
```

### 6.4 Tile-Based Delta Capture（分块增量截图）

- 推荐度：5/5；开发难度：中高。
- 单个 bbox 在屏幕相距较远的两个区域同时变化时，可能覆盖几乎整个屏幕；改为返回多个变化块可减少传输量。
- 复用分块哈希和变化检测引擎，支持块合并、全量帧回退及客户端基线同步。
- 返回每块的原图位置、尺寸、编码格式和帧 ID。
- 实际带宽、编码成本和视觉模型输入开销需实测，不能假定一定减少 token。

建议响应结构（示意）：

```json
{
  "frameId": "frame-42",
  "baseFrameId": "frame-41",
  "width": 1920,
  "height": 1080,
  "changed": true,
  "tiles": [
    {"x": 64, "y": 128, "width": 64, "height": 64},
    {"x": 1600, "y": 896, "width": 128, "height": 64}
  ]
}
```

### 6.5 智能隐私脱敏

- 推荐度：4/5；开发难度：中高。
- 使用可选 OCR 与规则识别邮箱、手机号、API Key、银行卡号等敏感文本，并在图像外部输出前遮罩。
- 支持自定义规则及误报处理；避免在日志中保存识别到的原始敏感字符串。
- 自动识别不能保证检测所有敏感信息，应作为强制窗口遮罩、区域遮罩等确定性隐私策略的补充。

### 6.6 Rust Library SDK

- 推荐度：5/5；开发难度：中。
- 将核心功能抽取为独立 Rust 库，让 CLI 与 MCP 成为调用同一个公共 API 的入口。
- 统一错误类型、坐标模型、隐私策略、资源预算与捕获服务。
- 后续评估 Python、Node.js 绑定及 API 稳定性策略。

建议 API（非现有接口）：

```rust
let frame = rgc::capture()
    .primary_monitor()
    .scale(0.5)
    .redact_sensitive()
    .execute()?;
```

### 6.7 原生连续捕获与低延迟帧流

- 推荐度：4/5；开发难度：高。
- 研究长生命周期的 Windows Graphics Capture、ScreenCaptureKit、PipeWire 等平台后端，减少重复初始化开销。
- 提供有界帧队列、背压、丢帧策略和取消能力。
- 后续评估可选 MP4、WebM 编码，不强制核心 CLI 引入大型依赖。
- 注意平台权限、设备变化、会话断开和隐私策略在连续帧间的一致性。

## 7. 其他实用功能候选

| 功能 | 用途 | 开发难度 |
| --- | --- | --- |
| `--list-apps` | 按应用程序分组窗口 | 低 |
| `--active-window` | 捕获当前活动窗口 | 低 |
| `--around-cursor` | 捕获鼠标附近区域 | 低 |
| `--max-bytes` | 限制最终图片文件大小 | 中 |
| `--token-budget` | 按指定模型估算视觉输入成本 | 中 |
| `--diff-ignore` | 忽略时钟、动画等指定区域的变化 | 中 |
| `--assert-similar` | GUI 自动化视觉回归测试 | 中 |
| `--contact-sheet` | 将录屏关键帧组成一张图 | 低 |
| `--config-check` | 检查配置文件有效性 | 低 |
| `--capabilities --json` | 返回平台实际支持的功能 | 低 |
| `--privacy-report` | 报告实际应用的遮罩规则 | 低 |
| Session Replay | 保存并回放视觉会话 | 中 |
| Template Cache | 缓存预处理模板 | 中 |
| Stable Element ID | 跨帧跟踪 UI 元素 | 高 |
| Dry Run | 验证参数与安全配置，不实际截图 | 低 |

这些均为候选提案，实施前应确认是否与已有命令或正在开发的功能重复。

## 8. 推荐版本路线图

| 建议版本 | 主题 | 主要任务 |
| --- | --- | --- |
| v2.12.1 | 安全与正确性 | 统一强制隐私处理层、配置上下文；修复 Session 状态和坐标、文件及请求边界 |
| v2.13.0 | 性能与资源管理 | Session 内存预算、共享图像缓存、分块 Diff、模板缓存、统一参数校验 |
| v2.14.0 | 智能视觉 | OCR、文字定位、条件等待、自动脱敏 |
| v2.15.0 | AI Agent 深度集成 | 完整无障碍树、稳定元素 ID、Session Replay、视觉输入预算 |
| v3.0.0 | 核心架构 | Rust SDK、可插拔平台后端、原生连续捕获、CLI/MCP/SDK 统一服务层 |

建议先完成 P0/P1 修复并建立回归测试，再推进功能扩展。版本编号仅为规划建议。

## 9. 回归测试与验收清单

### 9.1 隐私与配置

- [ ] 所有 CLI/MCP 视觉入口复用同一份强制隐私策略。
- [ ] Watch、MCP Resources、Verify Action 输出已脱敏图像。
- [ ] 模板匹配与资源变化通知不能泄露被强制遮罩的内容。
- [ ] `--config` 指定的配置始终优先并正确传递至 MCP。
- [ ] 非法隐私规则、无法读取的显式配置触发明确错误。
- [ ] 普通请求不能降低全局强制策略。
- [ ] 高 DPI、负坐标显示器、多显示器、窗口移动时遮罩正确。

### 9.2 Session 与坐标

- [ ] 模拟编码失败、文件保存失败，验证基线不会提前更新。
- [ ] 验证原点裁剪时输出宽高和坐标变换正确。
- [ ] 验证非零裁剪偏移、缩放、混合 DPI 的坐标往返。
- [ ] SoM、光标、模板匹配结果跟随图像裁剪正确变换。
- [ ] 捕获目标、配置或隐私策略变化时重置基线。
- [ ] 验证 LRU、TTL、会话数量和总缓存预算。
- [ ] 如实现帧确认协议，覆盖重复确认、丢帧和全量重同步。

### 9.3 MCP 与文件系统

- [ ] 数值参数边界测试：负数、零、超大值、类型错误与转换溢出。
- [ ] 在 JSON 解析前拒绝超过请求上限的数据。
- [ ] 校验 MCP Schema 与真实参数解析一致。
- [ ] 非法目录白名单、符号链接、并发写入与覆盖保护测试。
- [ ] 输出失败后清理不完整文件，保留可诊断错误。

### 9.4 性能及跨平台验证

- [ ] 1080p、1440p、4K、8K 下测量 Session 缓存峰值与复制开销。
- [ ] 测量多尺寸模板、ROI 搜索和模板缓存收益。
- [ ] 验证同尺寸局部图像变化可被资源指纹正确识别。
- [ ] 比较单 bbox、分块增量和全量图像的输出体积与延迟。
- [ ] Windows、macOS、Linux 实际截图及权限场景测试。
- [ ] 测量截图、图像处理、编码、MCP 请求的 P50/P95/P99 延迟。

建议基础 CI 命令（需结合项目实际 features 和平台依赖调整）：

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo +1.88 check --locked --all-targets
```

## 10. 综合评价

以下为静态审查形成的主观评分，不是实际基准、安全认证或跨平台测试成绩。

| 维度 | 评分（满分 10） |
| --- | ---: |
| 功能丰富度 | 9 |
| 代码架构 | 8 |
| 跨平台设计 | 8 |
| 性能设计 | 8 |
| AI Agent 适配 | 9 |
| 安全与隐私 | 6.5 |
| 稳定性 | 7 |
| 扩展潜力 | 9.5 |
| 综合评价（主观） | 8.1 |

## 11. 最终建议

长期定位建议：**面向 AI Agent 的高性能跨平台桌面视觉引擎（Cross-Platform Visual Engine for AI Agents）**。

优先投入以下五项工作：

1. 统一强制隐私处理层，确保所有视觉入口无法遗漏安全策略。
2. 完善 Session 状态管理、坐标语义与资源预算，保证长期运行可靠性。
3. 实现分块增量截图，降低不必要的图像传输。
4. 增加 OCR 和真实系统控件树，提升 Agent 对桌面的理解能力。
5. 抽离 Rust Library SDK，为第三方集成和可插拔平台后端建立基础。

当前版本已经具备丰富功能；下一阶段最有价值的工作是确保这些功能安全、可靠、可组合、可验证。在此基础上再推进 v3.0。
