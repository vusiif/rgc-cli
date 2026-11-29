# rgc-cli 项目代码审查与优化建议

> 仓库：[vusiif/rgc-cli](https://github.com/vusiif/rgc-cli)  
> 审查对象：公开仓库 `main` 分支（原审查时 `Cargo.toml` 标注版本为 v2.6.0）  
> 审查方式：静态源码分析；**未执行完整构建或 Windows / macOS / Linux 实机测试**。  
> 说明：文中代码位置是原审查时的参考位置，仓库更新后行号可能变化。标为“需验证”的问题应以运行测试为准。

## 一、总体结论

项目已经具备跨平台截图、窗口捕获、WebP、图像差异检测、SoM 元素标记、录屏及 MCP 集成等能力，基础模块划分也比较清晰。

下一阶段建议把重心放在：

1. **隐私安全**：让遮罩在所有入口和模式下都有明确、可验证的语义。
2. **功能组合正确性**：统一缩放、裁剪、差异检测、标注和坐标映射。
3. **性能与资源控制**：尤其是录屏内存占用和 MCP 请求限制。
4. **Agent 友好性**：以增量视觉会话、结构化坐标输出和可访问性数据为主要增量。

## 二、问题总览

| 优先级 | 问题 | 影响 | 建议 |
| --- | --- | --- | --- |
| **P0** | 录屏流程没有执行 `--mask` / `--mask-window` 隐私遮罩 | 用户误以为录制内容已脱敏，实际可能泄露敏感信息 | 复用截图的遮罩流水线；至少对不支持的组合报错 |
| **P0** | `--mask-window` 在找不到目标窗口等情况下可能继续输出图片 | 静默跳过隐私规则 | 显式遮罩默认采用 fail-closed 策略 |
| **P1** | 录屏把全部帧缓存到内存后才编码 | 长录制或高分辨率时内存峰值过高 | 边采集边编码，限制帧数与内存预算 |
| **P1** | Diff 裁剪后仍使用原图坐标绘制高亮 | 高亮边框错位或消失 | 引入显式坐标变换 |
| **P1** | 缩放／裁剪后 JSON 坐标可能与图片坐标不一致 | AI Agent 点击位置不准确 | 明确屏幕坐标、原图坐标、输出图坐标 |
| **P1** | MCP 的输出路径缺少足够的目录限制 | 可能按进程权限覆盖意外文件 | 输出目录白名单、覆盖策略与路径检查 |
| **P1** | README 中 Rust 1.75+ 与部分 API 的 MSRV 不一致 | 用户使用文档所称工具链可能无法编译 | 提升文档与 CI 的 MSRV，或替换 API |
| **P1** | 录屏参数组合和录制时长校验不完整 | 参数被忽略或行为难以预期 | 模式能力矩阵 + 统一参数校验 |
| **P2** | 自动生成文件名只依赖 `exists()` 检查 | 并发进程可能抢占同一路径 | 原子独占创建、临时文件后原子提交 |
| **P2** | MCP 资源更新通知未基于真实变化判断 | 产生无意义通知 | 比较状态或内容哈希后再通知 |

## 三、需要优先修复的问题

### P0-1：录屏模式未执行隐私遮罩

**源码位置：** [`src/main.rs` — `run_recording()`](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs#L611-L696)（原审查时约 611–696 行）

普通截图流程会处理 `--mask` 和 `--mask-window`；录屏流程未复用这部分处理逻辑，同时 CLI 未明确拒绝相应参数组合。

**风险示例：**

```bash
rgc-cli --record 5 \
  --mask 100,100,300,200:blackout \
  -o demo.gif
```

调用方可能认为录屏已遮盖敏感区域，但输出帧仍可能包含原始画面。

**建议：**

- 将遮罩作为共享图像处理流水线的一部分，供截图和录屏共同调用。
- 对尚未实现的参数组合直接返回非零退出码，不要静默忽略。
- 增加回归测试：解码输出 GIF 的每一帧，确认遮罩区域没有原始像素。

### P0-2：`--mask-window` 失败时可能静默跳过

**源码位置：** [`src/main.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs#L395-L415)、[`src/capture/redaction.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/capture/redaction.rs#L129-L179)

窗口枚举失败转为 `None`、目标窗口找不到、最小化或无法映射至截图范围时，当前路径可能只输出调试日志并继续成功返回图片。

**风险示例：**

```bash
rgc-cli --mask-window "1Password:blackout" -o safe.png
```

如果遮罩目标不存在或窗口枚举失败，输出文件可能并未完成预期的隐私处理。

**建议：**

- 对显式指定的隐私规则默认采用 **fail-closed**：无法应用遮罩时终止导出。
- 如果需要宽松模式，以明确参数启用，例如 `--allow-missing-mask`。
- JSON 输出增加 `requestedMasks`、`appliedMasks` 和 `failedMasks`，使调用方能验证处理结果。
- 注意窗口标题可能重复；默认匹配策略应避免不确定地选择任意窗口。

### P1-1：录屏内存峰值可能过高

**源码位置：** [`src/main.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs#L611-L696)

当前路径先收集帧，再统一编码。以 3840×2160 的 RGBA 图像为例，每帧约为 31.6 MiB；10 FPS 录制 10 秒，仅 100 帧未压缩像素缓冲便约 3.1 GiB，尚未计入临时副本和编码器开销。

**建议：**

- 尽可能采用逐帧编码和增量输出，避免完整保留全部帧。
- 增加 `--record-max-seconds`、`--max-frames` 等资源保护。
- 对时长、FPS 校验为有限正数，拒绝 `inf`、`NaN`、零或负值。
- MCP 录屏路径也应执行同一套资源上限。

**目标流程：**

```rust
// 示意代码，需根据仓库中的编码器 API 调整。
for frame in capture_frames() {
    let processed = process_frame(frame)?;
    encoder.encode_frame(processed)?;
}
```

### P1-2：差异裁剪后的高亮坐标可能错误

**源码位置：** [`src/main.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs)、差异处理相关模块。

当前处理顺序中，差异边界框基于原始画面坐标计算；图像裁剪后如果仍直接使用原始 bbox 绘制高亮，就会产生错位。

**修复思路：**

```rust
// 示意：在裁剪图坐标系中重新表示差异框。
let crop_x = bbox.x.saturating_sub(padding);
let crop_y = bbox.y.saturating_sub(padding);

let local_x = bbox.x - crop_x;
let local_y = bbox.y - crop_y;
```

如果存在缩放，还需要把缩放因子纳入映射。最好抽象统一的 `CoordinateTransform`，负责在屏幕坐标、原图坐标和输出图片坐标之间转换。

建议 JSON 明确携带坐标系信息，例如：

```json
{
  "coordinateSpace": "image",
  "imageOrigin": { "x": 492, "y": 292 },
  "imageScale": 0.5,
  "changedBBoxScreen": {
    "x": 500,
    "y": 300,
    "width": 100,
    "height": 50
  }
}
```

> 示例字段属于建议的未来 API，并非当前仓库实际输出。

### P1-3：坐标元数据与最终图像未必一致

当 `cursor_info`、SoM、Diff 等元数据在缩放或裁剪前生成时，后续输出图片的像素坐标和 JSON 中的坐标可能不再一致，影响 Agent 的点击定位。

**建议：**

- 每个坐标字段明确单位、原点和所属坐标系。
- 对裁剪与缩放执行统一坐标变换。
- 保留屏幕坐标和输出图像坐标，避免调用方猜测。
- 增加混合 DPI、多显示器、缩放与裁剪组合测试。

### P1-4：MCP 文件写入路径与资源限制

**源码位置：** [`src/mcp`](https://github.com/vusiif/rgc-cli/tree/main/src/mcp)

MCP 的 `outputPath` 若直接使用调用方传入的路径，可能在当前进程拥有的权限范围内写入或覆盖意外文件。连接到 Agent 后，还需考虑误调用、提示注入引发的参数滥用。

**建议：**

- 支持 `allowed_output_dirs`，默认限制写入指定目录。
- 提供禁止覆盖现有文件的模式。
- 限制截图分辨率、请求体大小、Base64 返回体积与执行时间。
- 让客户端／服务端协商兼容的 MCP 协议版本，而非永久固定某一版本。
- 明确权限边界：本地 stdio 服务不等同于公开网络服务，但仍可能被上层 Agent 错误调用。

### P1-5：Rust 最低支持版本（MSRV）与文档不一致

README 建议 Rust 1.75+，但原审查中源码使用了 `as_chunks_mut()`，这一 API 在 Rust 1.88 才稳定。

**建议：**

- 决定项目真正支持的最低 Rust 版本。
- 在 `Cargo.toml` 增加并维护 `rust-version`。
- CI 用最低支持版本构建，并单独使用 stable 检查。
- 如果确实要兼容更旧版本，替换高版本 API。

### P1-6：录屏参数与输出格式校验

建议统一验证：

- `--record` 与普通截图独有参数是否兼容。
- 录屏输出是否为支持的格式（例如 GIF）。
- `--record` 与 FPS 等参数是否合法且在资源范围内。
- 无效组合是否明确报错，而不是忽略。

### P2-1：自动文件名创建存在竞争窗口

**源码位置：** 自动输出路径解析相关代码。

仅依靠 `exists()` 判断文件是否存在，无法避免两个并发进程先后通过检查、随后写入同一路径。

**建议：** 使用原子独占创建；必要时先写入同目录临时文件，再通过可靠的提交策略完成保存，并在失败时清理残留。

### P2-2：MCP 资源更新通知缺少变化检测

如果订阅通知仅按固定周期发送，而不检查资源是否真正改变，客户端可能持续处理无效更新。

**建议：** 维护资源状态或内容哈希，仅在变化时发送通知；对高频变化增加节流或合并机制。

## 四、架构与性能优化

### 统一 Capture Pipeline

现有 `capture`、`output`、`transform`、`som`、`action`、`mcp` 等模块划分基本合理。建议进一步建立供 CLI、MCP、未来 SDK 共用的内部处理服务。

```text
CLI ──────────┐
MCP Server ───┼──> CaptureService
未来 SDK ─────┘        │
                        v
                统一参数与权限校验
                        │
                        v
             Capture / Frame Stream
                        │
                        v
        隐私遮罩 → 缩放 → Diff → 标注
                        │
                        v
                统一坐标变换
                        │
                        v
           PNG / WebP / GIF / JSON
                        │
                        v
             文件 / stdout / MCP
```

**收益：**

- 避免截图和录屏的行为分叉。
- 减少 CLI 与 MCP 重复代码。
- 保证元数据和输出图片的坐标一致。
- 有利于单元测试、性能测试和未来功能扩展。

### 其他性能改进

1. **减少完整图片内存副本**：评估编码器能否直接向 `Write` 输出，而非先产生完整 `Vec<u8>`。
2. **原生区域截图**：评估各平台是否能在捕获阶段裁剪，避免全屏捕获后再裁剪的开销。
3. **明确窗口匹配规则**：支持精确匹配、模糊匹配与多候选报错，避免错误捕获。
4. **量化而不是猜测**：分别测量捕获延迟、编码延迟、内存峰值、文件大小及跨平台差异。

## 五、建议新增功能

### 1. Stateful Screen Session（增量视觉会话）— 高优先级

在现有 `--diff-with` 基础上，让 MCP 自动维护上一帧，无需调用方自行管理历史图片。

建议接口：

```json
{
  "tool": "capture_session",
  "arguments": {
    "sessionId": "agent-01",
    "diffOnly": true,
    "threshold": 0.02
  }
}
```

期望返回：`changed`、变化区域、相对于原始屏幕的位置、原图与裁剪图的坐标映射，以及必要的图像数据。应限制会话 TTL、内存和并发数。

### 2. OCR + Accessibility 元素融合 — 高优先级

当前 SoM 主要依赖视觉启发式。建议结合可选 OCR 和系统无障碍信息：

- Windows：UI Automation。
- macOS：Accessibility API。
- Linux：AT-SPI（视运行环境支持情况）。

输出元素类型、文本、边界框、是否可点击、是否可见等结构化数据。无障碍 API 不可用时回退到视觉检测。

### 3. Privacy Profiles（隐私规则配置）— 高优先级

提供默认脱敏配置，防止 Agent 每次调用时遗漏隐私参数。

```yaml
# 示意配置，非当前项目已支持格式。
privacy:
  strict: true
  mask_windows:
    - "1Password"
    - "Authenticator"
  deny_capture_windows:
    - "Private Meeting"
  allowed_output_dirs:
    - "./captures"
```

建议区分遮罩规则、禁止捕获规则与文件写入权限，并支持规则校验和诊断信息。

### 4. Watch Mode（变化触发的持续监控）— 中优先级

新增 `--watch`，按间隔采样，只在变化超过阈值时写出图像或 JSON 事件。

可用于 UI 自动化、持续测试及 Agent 等待页面更新等场景。

### 5. 其他可选功能

- `--benchmark`：截图与编码性能诊断。
- `--config`：项目级或用户级配置。
- `--exclude-window`：排除指定窗口。
- 双输出：缩略图 + 原图。
- 可复现诊断包：去敏后的运行环境、版本和错误信息。

## 六、推荐开发路线

| 建议版本 | 主要任务 | 阶段目标 |
| --- | --- | --- |
| **v2.6.1** | 修复录屏遮罩、遮罩失败策略、Diff 坐标、录屏参数校验 | 隐私与正确性 |
| **v2.6.2** | 原子保存、流式录屏编码、MSRV 修正、跨平台回归测试 | 工程质量与性能 |
| **v2.7.0** | 统一 CaptureService / Image Pipeline、MCP 权限与资源控制 | 架构升级 |
| **v2.8.0** | Stateful Session、Watch Mode、统一坐标映射 | Agent 体验 |
| **v3.0.0** | OCR / Accessibility 融合、跨平台能力抽象 | 更强的 GUI 理解能力 |

> 以上版本号为审查建议，不代表仓库已有正式发布计划。

## 七、建议补充的回归测试

```bash
# 1. 录屏遮罩不应被忽略
rgc-cli --record 3 --fps 5 \
  --mask 20,20,100,100:blackout \
  -o test.gif

# 2. 未找到敏感窗口时应按严格策略失败
rgc-cli --mask-window "NonexistentSensitiveWindow" \
  -o safe.png

# 3. 差异裁剪后的高亮位置必须正确
rgc-cli --diff-with baseline.png \
  --crop-changed --highlight-diff \
  -o delta.png

# 4. 缩放后的 JSON 坐标应与最终图像一致
rgc-cli --scale 0.5 --cursor --json \
  -o scaled.png

# 5. 无穷大录制时长应被参数校验拒绝
rgc-cli --record inf -o test.gif
```

还应包含：

- 并发创建输出文件的冲突测试。
- 截图遮罩与录屏遮罩的一致性测试。
- 缩放 × 裁剪 × Diff × SoM 参数组合测试。
- MCP 巨大请求、错误路径、权限不足、超时测试。
- 无头环境的单元测试和错误提示测试。
- Windows、macOS、Linux 上的多显示器与混合 DPI 测试。

## 八、最终优先级建议

如果近期只能投入三项开发工作，建议按以下顺序：

1. **先修隐私遮罩与录屏行为**：消除敏感信息意外输出的可能性。
2. **建立统一 Image Pipeline 和坐标系统**：解决功能组合造成的正确性问题。
3. **实现有状态的 MCP 增量截图会话**：增强项目作为 AI GUI Agent 视觉服务的差异化价值。

项目最值得提升的不是 CLI 参数数量，而是 **“功能可靠、结果可验证、Agent 易集成”**。

---

## 参考源码入口

- 仓库首页：[https://github.com/vusiif/rgc-cli](https://github.com/vusiif/rgc-cli)
- 主程序：[src/main.rs](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs)
- 遮罩模块：[src/capture/redaction.rs](https://github.com/vusiif/rgc-cli/blob/main/src/capture/redaction.rs)
- MCP 模块：[src/mcp](https://github.com/vusiif/rgc-cli/tree/main/src/mcp)
- Rust 配置：[Cargo.toml](https://github.com/vusiif/rgc-cli/blob/main/Cargo.toml)
- 使用说明：[README.md](https://github.com/vusiif/rgc-cli/blob/main/README.md)
