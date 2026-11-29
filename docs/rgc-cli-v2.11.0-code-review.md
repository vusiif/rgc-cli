# rgc-cli v2.11.0 代码复审报告

> **审查日期**：2026-11-23  
> **项目仓库**：[vusiif/rgc-cli](https://github.com/vusiif/rgc-cli)  
> **审查对象**：GitHub `main` 分支，核对时的项目版本为 **v2.11.0**  
> **审查方法**：基于公开源码与 CHANGELOG 的静态代码审查；**尚未完成本地编译、跨平台运行或自动化测试**。  
> **重要说明**：GitHub 页面缓存曾显示过旧版 `Cargo.toml`（`2.6.0`）；重新读取后确认该文件为 `2.11.0`，因此**不存在此前初步提出的 Cargo.toml 与 CHANGELOG 版本号不一致问题**。

## 1. 执行摘要

与上次审查的 v2.6.0 相比，v2.11.0 新增或改善了：

- 统一图像处理 Pipeline；
- 录屏帧级隐私遮罩与流式 GIF / WebP 编码；
- 差异裁剪坐标计算与 `CoordinateTransform`；
- 有状态截图会话（`capture_session`）；
- 窗口客户区裁剪、模板匹配、无障碍信息融合；
- 输出文件自动命名与 MCP 资源更新机制。

**整体评价**：功能演进明显，下一步应优先修复不同调用入口（CLI / MCP / Session / Recording）之间的安全策略与坐标语义不一致，而不是继续扩充命令行参数。

**当前最值得优先核实并修复的问题**：

1. MCP 工具未完整继承 CLI 隐私配置，存在预期之外的未遮罩输出风险。
2. 严格窗口遮罩模式在某些窗口状态下仍会跳过目标，而不明确报错。
3. `--client-only` 裁剪偏移可能被重复计算。
4. `capture_session` 差异裁剪后的坐标元数据可能仍引用裁剪前的坐标系。
5. `capture_session` 的输出扩展名与实际图片编码格式可能不匹配。
6. MCP 输出路径白名单在配置无效时可能意外失效。
7. Rust 最低版本声明、MCP Schema 与执行逻辑有待统一。

> 严重度为修复优先级判断，未经过运行复现的问题均应先编写最小复现测试；静态审查不等于已经证实存在可利用的安全漏洞。

---

## 2. 上一轮问题的修复核对

| v2.6.0 审查发现 | v2.11.0 静态核对结果 | 判断 |
| --- | --- | --- |
| 录屏没有应用隐私遮罩 | 现在存在录屏逐帧遮罩处理 | 基本修复，建议加回归测试 |
| 录屏原始帧全部常驻内存 | 采用流式 GIF / WebP 编码 | CLI 基本修复；MCP 响应仍可能驻留压缩数据 |
| Diff 裁剪后高亮坐标错位 | 引入裁剪偏移处理 | 原问题基本修复 |
| 截图 JSON 坐标与处理后的图片不一致 | 新增 `CoordinateTransform` | 有改善，但 Session 路径仍需修复 |
| MCP 路径缺乏限制 | 新增路径检查与可选白名单 | 部分修复，仍有 Fail-Open 边界 |
| 自动文件名存在并发竞争 | 新增 `create_new(true)` | 基本修复 |
| MCP 资源更新通知不判断内容变化 | 引入内容指纹过滤 | 已改善，需要行为测试 |
| 窗口遮罩失败的安全策略不严格 | 加强严格错误处理 | 部分修复，仍有跳过路径 |

**参考实现文件**：[`src/main.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs)、[`src/pipeline.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/pipeline.rs)、[`src/output.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/output.rs)、[`src/capture/redaction.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/capture/redaction.rs)。

---

## 3. 当前问题及建议

### P0-1：CLI 与 MCP 隐私配置未统一

**涉及文件**：
- [`src/main.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/main.rs)
- [`src/mcp/tools.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/tools.rs)
- [`src/mcp/session.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/session.rs)

**静态审查发现**：普通 CLI 截图的 `rgc.toml` 隐私规则会合并到参数；但 MCP 截图与 `capture_session` 分别构造处理选项，未见完整继承该全局隐私规则的链路。

**风险示例**：

```toml
[privacy]
mask_windows = ["1Password:blackout"]
```

同一用户可能合理预期 CLI 与 MCP 所有截图都使用上述配置；如果 MCP 忽略配置，返回内容可能未经遮罩。

**建议**：

1. 引入统一的、已解析的 `PrivacyPolicy`，作为所有截图入口的必需依赖。
2. `capture_screen`、`capture_session`、`record_screen` 与 CLI 共用相同的隐私策略合并函数。
3. 明确优先级：默认隐私规则应被继承；工具级请求可以**增加**遮罩，不能在未明确授权时移除强制遮罩。
4. 在每次返回结果中输出适用的遮罩摘要（不要暴露敏感配置详情）。
5. 增加同一配置跨不同入口的一致性测试。

**优先级：P0（安全预期一致性）**。

### P0-2：严格隐私遮罩仍可能静默跳过目标窗口

**涉及文件**：[`src/capture/redaction.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/capture/redaction.rs)

目前代码对最小化窗口存在跳过分支：

```rust
if target_win.is_minimized().unwrap_or(false) {
    debug!("Mask window target is minimized, skipping");
    continue;
}
```

窗口完全不在截图范围时也可能被跳过。这**不必然导致内容泄露**（例如最小化窗口通常不会直接显示在屏幕上），但与“严格模式下遮罩失败应被明确处理”的预期不完全一致。

**建议**：

- 将每个目标窗口的结果建模为 `Applied` / `NotVisible` / `NotFound` / `Error`。
- 明确区分“确认不可见”与“无法确认/调用失败”。
- 严格模式对无法确认的结果返回明确错误，默认不导出图片。
- 在普通模式中返回告警，避免只有 debug 日志。

**优先级：P0（安全语义），但风险是否可触发需要运行验证**。

### P1-1：`--client-only` 可能重复补偿裁剪偏移

**涉及文件**：
- [`src/capture/window.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/capture/window.rs)
- [`src/coords.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/coords.rs)

静态核对显示：客户区裁剪时既更新了 `win_x` / `win_y`，又设置了 `base_crop_offset`；后续坐标变换若继续扣除偏移，会形成重复补偿。

```rust
win_x += cx as i32;
win_y += cy as i32;
base_crop_offset = (cx, cy);
```

**示例**：窗口原点 `(100, 100)`，左边裁去 `10` 像素；客户区内容左上角在最终图片中应是 `(0, 0)`。若先调整窗口原点又再次扣掉裁剪偏移，可能变为 `(-10, -10)`。

**建议**：统一坐标约定：

- `screen_origin`：窗口在屏幕坐标系中的原始位置；
- `crop_offset`：相对原始窗口图像的裁剪起点；
- `scale`：输出图像的缩放因子；
- 映射只在一个位置完成一次补偿。

增加非零窗口原点、混合 DPI、负坐标显示器以及前向/逆向坐标转换测试。

**优先级：P1**。

### P1-2：`capture_session` Diff 裁剪后的坐标元数据可能不一致

**涉及文件**：[`src/mcp/session.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/session.rs)

`diffOnly=true` 时图像被裁剪为变化区域，但会话返回的 `coordinates` 可能沿用裁剪前 `pipeline_res.coordinates`，使返回图片像素位置无法正确映射回原屏幕。

**建议返回模型**（仅作 API 设计示例，非当前真实响应）：

```json
{
  "coordinateSpace": "image",
  "cropOffset": { "x": 490, "y": 290 },
  "sourceSize": { "width": 1920, "height": 1080 },
  "imageSize": { "width": 120, "height": 80 },
  "sourceBBox": { "x": 500, "y": 300, "width": 100, "height": 50 }
}
```

**修复方向**：裁剪后重新生成 `CoordinateTransform`；明确 `bbox` 属于源坐标系还是裁剪后图像坐标系，并写入协议文档。

**优先级：P1**。

### P1-3：`capture_session` 可能输出“扩展名与文件内容不一致”的图片

**涉及文件**：[`src/mcp/session.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/session.rs)

静态检查发现其 `outputPath` 可接受 `.png` / `.webp` / `.jpg` / `.jpeg` 等扩展名，但保存时固定使用：

```rust
output::save_image(&output_img, &path, ImageFormat::Png, None)?;
```

例如路径为 `snapshot.webp` 时，实际可能写入 PNG 字节，导致下游按扩展名推断格式的组件失败。

**建议**：按扩展名选择真实编码格式，或在未实现其他编码前只允许 `.png`；测试中验证实际 Magic Bytes 和解码格式。

**优先级：P1**。

### P1-4：MCP 输出目录白名单可能 Fail-Open

**涉及文件**：[`src/mcp/tools.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/tools.rs)

当前实现尝试 `canonicalize()` 白名单目录，并用 `filter_map()` 丢弃失败项；如果最后列表为空，而限制条件又仅在非空时启用，那么用户**明确设置了白名单但白名单全部无效**时，限制可能被意外关闭。

**建议策略**：

| 配置状态 | 预期行为 |
| --- | --- |
| 没有设置 `RGC_ALLOWED_OUTPUT_DIRS` | 应用文档中明确声明的默认策略 |
| 设置了有效目录列表 | 只允许写入这些目录 |
| 设置了但全部目录无效 | 拒绝文件写入，返回明确配置错误 |

同时测试符号链接、相对路径、路径穿越、并发目标覆盖、目录在校验后被替换等场景；不能只依赖 `exists()` 检查。

**优先级：P1（安全）**。

### P1-5：最低 Rust 版本与锁定依赖要求不一致

**涉及文件**：[`Cargo.toml`](https://github.com/vusiif/rgc-cli/blob/main/Cargo.toml)、[`Cargo.lock`](https://github.com/vusiif/rgc-cli/blob/main/Cargo.lock)

项目声明：

```toml
rust-version = "1.75"
```

但审查时的锁定依赖 `image 0.25.10` 要求更高的 Rust 版本（1.88）。因此项目的 MSRV 声明与 `--locked` 构建条件不一致。

**建议**：如果选择支持 Rust 1.88 及更高版本，请将 MSRV 更新为经过 CI 验证的最小值：

```bash
cargo +1.88 check --locked --all-targets
```

如必须支持 Rust 1.75，则需要重新约束依赖版本并实测构建。

**优先级：P1**。

### P1-6：MCP 录屏 Schema 与实现逻辑不一致

**涉及文件**：[`src/mcp/record.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/record.rs)

静态核对显示：实际读取的 `allowOverwrite`、`excludeWindows` 等参数未在工具的 JSON Schema 中得到完整声明；同时录制时长的校验与执行阶段的最大时长不完全一致，可能出现请求较长时长但实际被静默限制到约 30 秒的行为。

**建议**：

- 将工具参数集中声明，复用为 Schema、解析和校验来源。
- 不支持的时长应明确报错或返回实际执行时长，不应静默改变请求。
- 对每个可选字段做 Schema 与解析一致性的单元测试。

**优先级：P1**。

---

## 4. 可以继续优化的功能

### P2-1：`--client-only` 采用启发式而非真正的客户区 API

**涉及文件**：[`src/capture/window.rs`](https://github.com/vusiif/rgc-cli/blob/main/src/capture/window.rs)

当前裁剪实现包含图像内容判断与固定标题栏高度（约 `32 × DPI scale`）的启发式。遇到无边框窗口、自定义标题栏、Electron 应用或特殊主题时可能误裁剪。

**建议**：优先使用系统原生客户区矩形 API；失败时回退启发式，并在输出元数据中报告裁剪方法。

### P2-2：Accessibility 信息融合尚非完整控件树

**涉及文件**：与 SoM / Accessibility 相关模块。

当前系统节点获取更接近顶层窗口信息，不等同于完整的按钮、输入框、菜单、控件状态枚举。

**建议**：长期逐步接入 Windows UI Automation、macOS Accessibility、Linux AT-SPI；视觉元素检测作为回退机制，并标注来源和置信度。

### P2-3：模板匹配有必要建立性能和准确性基准

**建议测试矩阵**：

| 维度 | 测试用例 |
| --- | --- |
| 分辨率 | 1080p、1440p、4K |
| 模板大小 | 16×16、64×64、256×256 |
| 内容类型 | 低对比度、透明元素、重复 UI 元素 |
| 位置 | 奇数坐标、屏幕边缘、多显示器 |
| 指标 | 延迟、CPU、峰值内存、误报率、漏报率 |

应关注粗步长搜索可能带来的漏检，而不只是平均运行速度。

---

## 5. 推荐回归测试

### 5.1 隐私跨入口一致性

给定同一份 `rgc.toml`，分别通过 CLI、`capture_screen`、`capture_session`、`record_screen` 生成图像，验证敏感区域均被保护。覆盖目标窗口存在、最小化、未找到、枚举失败和完全不可见等状态。

### 5.2 坐标往返

对每个像素坐标变换组合检查：

```text
screen_point -> image_point -> screen_point
```

要求误差限制在合理的整数舍入范围内；特别覆盖非零原点、负坐标、DPI 1.0/1.25/1.5/2.0、客户区裁剪、缩放、Diff 裁剪。

### 5.3 图片格式一致性

保存 PNG/WebP/JPEG 文件后，用独立解码器读取，核对文件头、尺寸、像素格式与扩展名是否一致。测试不支持的扩展名能否清晰报错。

### 5.4 MCP 文件安全

覆盖：空白名单、配置了但全部无效的白名单、符号链接、`..`、绝对路径、并发写入、目标已存在、目标在校验与写入之间被替换。

### 5.5 录屏与资源限制

覆盖：零值/负值/NaN/无穷大/超长时长、最大 FPS、超大输出、帧处理失败、磁盘写满、编码取消与清理行为。

### 5.6 MSRV 与协议一致性

```bash
# 根据实际支持范围验证最低 Rust 版本
cargo +1.88 check --locked --all-targets

# 同时检查格式、静态分析与测试
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

> 这些命令是建议执行的检查项，**本次并未实际运行**；部分项目配置可能需要调整 flags 或平台矩阵。

---

## 6. 建议开发路线

| 版本建议 | 主要工作 | 验收条件 |
| --- | --- | --- |
| **v2.11.1** | 隐私策略统一、严格模式分支、Session 坐标、真实输出格式、MCP 文件白名单、MSRV 与 Schema 修正 | 关键回归测试全通过；无静默降级 |
| **v2.11.2** | 坐标往返测试、跨平台截图矩阵、录屏资源限制与错误恢复 | Windows/macOS/Linux CI 或实际设备验证 |
| **v2.12.0** | 统一 `PrivacyPolicy` 与坐标模型的 API 清理、客户端可验证元数据 | CLI / MCP / Session 行为一致 |
| **后续** | 原生客户区裁剪、完整 Accessibility 控件树、模板匹配基准优化 | 精度与性能有可量化提升 |

这只是审查建议，不代表仓库当前的正式 Roadmap。

---

## 7. 最终建议

目前 rgc-cli 的主要瓶颈已从“功能是否足够”转向“不同功能组合是否安全、可靠且可验证”。

**只优先做三件事的话：**

1. **统一 CLI/MCP/Session/Recording 隐私策略**，消除全局遮罩设置在部分入口失效的风险。
2. **统一坐标转换语义**，确保客户区裁剪、缩放、Diff、SoM 与 Agent 点击位置可以精确映射。
3. **补齐 MCP 合约与安全边界测试**，包括 Schema、白名单、输出格式和时长边界。

完成上述工作后，再继续投入新的 OCR、Accessibility 和模板匹配功能，成本会更可控。

### 参考链接

- [项目首页](https://github.com/vusiif/rgc-cli)
- [更新日志](https://github.com/vusiif/rgc-cli/blob/main/CHANGELOG.md)
- [Cargo.toml](https://github.com/vusiif/rgc-cli/blob/main/Cargo.toml)
- [Cargo.lock](https://github.com/vusiif/rgc-cli/blob/main/Cargo.lock)
- [统一图像处理 Pipeline](https://github.com/vusiif/rgc-cli/blob/main/src/pipeline.rs)
- [窗口与客户区裁剪](https://github.com/vusiif/rgc-cli/blob/main/src/capture/window.rs)
- [窗口隐私遮罩](https://github.com/vusiif/rgc-cli/blob/main/src/capture/redaction.rs)
- [坐标映射](https://github.com/vusiif/rgc-cli/blob/main/src/coords.rs)
- [MCP 截图工具](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/tools.rs)
- [MCP Session](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/session.rs)
- [MCP 录屏](https://github.com/vusiif/rgc-cli/blob/main/src/mcp/record.rs)

> **可重复性提示**：以上链接指向 `main`，后续提交可能改变文件内容与行号。若用于正式 Issue 或安全跟踪，建议将报告链接替换为审查时的具体 commit SHA 固定链接，并逐项附上测试结果。
