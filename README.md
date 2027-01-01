<div align="center">

# rgc-cli

**Fast, Lightweight, Pure-Rust Screen Capture CLI, Persistent Stdio Pipe & MCP Server for Humans and AI Agents**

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

<img src="https://raw.githubusercontent.com/vusiif/rgc-cli/main/assets/demo.gif" alt="rgc-cli demo: client-only window capture, fail-closed privacy redaction, Set-of-Mark + Windows UIA fusion, and visual diff highlight" width="820" />

</div>

---

`rgc-cli` (**Rust Graphics Capture**) is a single ~4.1 MB, zero-C++, 100% safe-Rust (`#![forbid(unsafe_code)]`) screen capture tool built for both everyday automation and **multimodal AI GUI agents**.

It combines native OS capture (Windows WGC with embedded `PerMonitorV2` DPI awareness, macOS CoreGraphics/ScreenCaptureKit, Linux X11/Wayland) with built-in **privacy redaction**, **Set-of-Mark (SoM) + UI Automation accessibility fusion**, **template matching**, **screen diffing**, **WebP/GIF recording**, a **sub-50ms persistent `--stdio` JSONL pipe**, and a **Model Context Protocol (`--mcp`) server** — all in one standalone binary.

---

## ⚡ Quick Start (30 Seconds)

```bash
# 1. Capture primary screen straight to clipboard (no files written)
rgc-cli -c

# 2. Capture a specific window cleanly (trims OS shadow & titlebar) as WebP
rgc-cli -w "Visual Studio Code" --client-only -o vscode.webp --json

# 3. AI Agent vision workflow: redact password manager + overlay SoM + UIA labels
rgc-cli --mask-window "1Password:blackout" --som --a11y --max-dimension 1600 -o agent_view.png --json

# 4. Record a 5-second truecolor animated WebP at 10 FPS
rgc-cli --record 5 --fps 10 -o demo.webp

# 5. Start the built-in MCP server (Claude Desktop, Cursor, Cline, Roo Code, Windsurf)
rgc-cli --mcp
```

---

## 📦 Installation

### Option 1: Package Managers (Recommended)

```bash
# Cargo (crates.io — builds from source, Rust 1.89+)
cargo install rgc-cli --locked

# Cargo Binstall (downloads prebuilt binary directly from GitHub Releases)
cargo binstall rgc-cli
```

```powershell
# WinGet (Windows — built-in package manager)
winget install vusiif.rgc-cli

# Scoop (Windows)
scoop bucket add vusiif https://github.com/vusiif/scoop-bucket
scoop install vusiif/rgc-cli
```

### Option 2: Download Prebuilt Binary

Grab the latest standalone binary for your OS from [**GitHub Releases**](https://github.com/vusiif/rgc-cli/releases) (Windows `x86_64`, macOS `aarch64` & `x86_64`, Linux `x86_64`) — no runtime or C++ dependencies required.

<details>
<summary><b>Windows (PowerShell)</b></summary>

```powershell
# Download latest release archive and extract to a folder on PATH
$url = "https://github.com/vusiif/rgc-cli/releases/latest/download/rgc-cli-windows-x86_64.zip"
Invoke-WebRequest -Uri $url -OutFile rgc-cli-windows-x86_64.zip
Expand-Archive -Path rgc-cli-windows-x86_64.zip -DestinationPath "$HOME\bin\rgc-cli" -Force
& "$HOME\bin\rgc-cli\rgc-cli.exe" --doctor
```

</details>

<details>
<summary><b>macOS / Linux (Shell)</b></summary>

```bash
# macOS Apple Silicon (use rgc-cli-macos-x86_64.tar.gz for Intel, rgc-cli-linux-x86_64.tar.gz for Linux)
curl -fLO https://github.com/vusiif/rgc-cli/releases/latest/download/rgc-cli-macos-aarch64.tar.gz
tar -xzf rgc-cli-macos-aarch64.tar.gz
chmod +x rgc-cli && ./rgc-cli --doctor
```

</details>

### Option 3: Build from Source (Rust 1.89+)

```bash
git clone https://github.com/vusiif/rgc-cli.git
cd rgc-cli
cargo build --release --locked
# Output: target/release/rgc-cli (or rgc-cli.exe on Windows, ~4.1 MB stripped with LTO)
```

> [!NOTE]
> On Linux, building from source requires X11/Wayland/PipeWire development headers (`libwayland-dev`, `libpipewire-0.3-dev`, `libspa-0.2-dev`, `libxcb1-dev`, `libx11-dev`, `pkg-config`). See [`.github/workflows/ci.yml`](.github/workflows/ci.yml) for the exact `apt` list.

---

## 🌟 Why `rgc-cli`?

| Capability | Highlights |
|---|---|
| **Deterministic Window Capture** | Embedded Windows `PerMonitorV2` manifest eliminates 3s WGC HiDPI timeouts and 1.5x coordinate drift. Composable selectors (`-w`, `--hwnd`, `--pid`, `--process`, `--class-name`, `--exact`, `--require-unique`), default OS noise filtering (`--include-noise`), explicit `--no-fallback`, opt-in `--restore`, and `--client-only` workspace trimming. |
| **Built for AI Vision Agents** | `--som` edge-clustering badges + `--a11y` Windows UI Automation tree fusion with 0 px DPI-calibrated desktop click coordinates (`screenCoordSpace`), `--grid` 3×5 bitmap coordinate anchors, `--find-template` pyramid NCC icon matching, `--verify-click` localized change verification, and `--diff-with` / `--crop-changed` / `--tile-diff` to cut multimodal token usage by 80%+. |
| **Fail-Closed Privacy & Security** | `--mask` and `--mask-window` / `--exclude-window` (`transparent`, `blackout`, `pixelate`, `blur`) execute *before* downsampling, wait-loop diffing, and UIA fusion to prevent interpolation or metadata leakage. Supports `rgc.toml` user/project policies (`strict`, `allowed_output_dirs`, `max_dimension`), decompression-bomb limits, and symlink/traversal guards. |
| **Three Automation Interfaces** | Use one-shot **CLI** (`--json` / `-o -` stdout / `-c` clipboard), persistent **`--stdio`** JSONL pipe (sub-50ms warm window handle & in-memory diff cache), or built-in **`--mcp`** JSON-RPC 2.0 server (8 tools, 3 prompts, 5 live resources + subscriptions). |
| **Modern Media & Pure Safe Rust** | Lossless opaque RGBA8→RGB8 PNG fast-stripping (`--png-compression fast\|balanced\|best`), JPEG, native static & truecolor **Animated WebP** (`--record`), streaming GIF, and multi-monitor panorama stitching (`-a`) — all under `#![forbid(unsafe_code)]`. |

### Choosing an Interface

| Mode | Command | Best For |
|---|---|---|
| **One-Shot CLI** | `rgc-cli [OPTIONS]` | Shell scripts, CI screenshots, clipboard export, stdout piping (`wl-copy`/`ffmpeg`), ad-hoc debugging |
| **Persistent Stdio Pipe** | `rgc-cli --stdio` | High-frequency agent loops (<50 ms/capture via warm WGC handle & 256 MiB LRU previous-frame diff cache) |
| **MCP Server** | `rgc-cli --mcp` | Plug-and-play integration with Claude Desktop, Cursor, Cline, Roo Code, Windsurf, and MCP clients |

---

## 🤖 Model Context Protocol (MCP) Integration

Listed on the [Official MCP Registry](https://registry.modelcontextprotocol.io/v0/servers?search=vusiif) (`io.github.vusiif/rgc-cli`) and [Glama MCP Server Directory](https://glama.ai/mcp/servers/vusiif/rgc-cli) (browse tools, check quality score, or test with [MCP Inspector](https://glama.ai/mcp/inspector)):

[![rgc-cli MCP server](https://glama.ai/mcp/servers/vusiif/rgc-cli/badges/card.svg)](https://glama.ai/mcp/servers/vusiif/rgc-cli)

Add `rgc-cli` to your MCP client configuration (`claude_desktop_config.json`, Cursor, Cline, Roo Code, etc.):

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

### Exposed MCP Tools (8)

1. **`list_monitors`**: List all displays with `index`, `name`, `x`, `y`, `width`, `height`, `scale_factor`, and `is_primary`.
2. **`list_windows`**: List active application windows (`id`, `hwnd`, `pid`, `className`, `title`, `appName`, geometry, `state`, `isFocused`, `isMaximized`).
   - Parameters: `includeNoise` (bool, default `false`).
3. **`capture_screen`**: Capture a monitor, window, active window, multi-monitor panorama, cursor crop, or region, returning inline base64 and/or writing to disk, with `captureMethod` and optional `warnings`.
   - Selectors & capture: `monitor`, `window`, `hwnd`, `pid`, `process`, `className`, `exact`, `requireUnique`, `includeNoise`, `noFallback`, `restore`, `captureTimeoutMs` (`100..=60000`), `allMonitors`, `activeWindow`, `clientOnly`, `region` (`"x,y,w,h"`), `aroundCursor` (`10..=4096`), `coords` (`"logical"` \| `"physical"`).
   - Encoding & output: `format` (`"png"` \| `"jpeg"` \| `"webp"`), `pngCompression` (`"fast"` \| `"balanced"` \| `"best"`), `scale` (`0.01..=1.0`), `maxDimension` (`1..=16384`), `quality` (`1..=100`), `outputPath`, `allowOverwrite`, `returnBase64`.
   - Privacy: `redactions`, `maskWindows`, `excludeWindows`, `allowMissingMask`.
   - Vision, diff & wait: `grid`, `diffWith`, `diffThreshold`, `cropChanged`, `highlightDiff`, `timestamp`, `tag`, `waitChange`, `waitStableMs`, `waitTimeoutMs`, `waitIntervalMs`, `cursor`, `highlightCursor`, `som`, `somThreshold`, `somMaxElements`, `accessibility`, `findTemplate`, `templateThreshold`, `templateMaxMatches`, `highlightTemplate`, `clickAt`, `drag`.
4. **`capture_session`**: Stateful incremental capture session with a 256 MiB LRU in-memory baseline cache, returning cropped diffs or tile deltas to save vision tokens.
   - Parameters: `sessionId` (string, optional, defaults to `"default"`), `reset` (bool), `diffOnly` (bool, default `true`), `threshold` (`0..=255`, default `16`), `tiles` (bool), `tileSize` (`16..=512`, default `64`), `monitor`, `window`, `hwnd`, `pid`, `process`, `className`, `exact`, `requireUnique`, `includeNoise`, `noFallback`, `restore`, `captureTimeoutMs`, `activeWindow`, `clientOnly`, `aroundCursor`, `scale`, `maxDimension`, `cursor`, `highlightCursor`, `som`, `format` (`"png"` \| `"webp"` \| `"jpeg"`), `pngCompression`, `outputPath`, `allowOverwrite`, `redactions`, `maskWindows`, `excludeWindows`, `allowMissingMask`, `waitStableMs`, `waitTimeoutMs`.
5. **`record_screen`**: Record a monitor, window, or panorama over `durationSecs` (`0.1..=30.0`, required) at `fps` (`1..=30`, default `5`) into animated GIF or truecolor Animated WebP (capped at 100 MiB).
   - Parameters: `durationSecs` (required), `fps`, `format` (`"gif"` \| `"webp"`), `monitor`, `window`, `hwnd`, `pid`, `process`, `className`, `exact`, `requireUnique`, `includeNoise`, `noFallback`, `restore`, `captureTimeoutMs`, `allMonitors`, `clientOnly`, `cursor`, `highlightCursor`, `scale`, `maxDimension`, `outputPath`, `allowOverwrite`, `returnBase64`, `redactions`, `maskWindows`, `excludeWindows`, `allowMissingMask`.
6. **`verify_action`**: Sample before and after an interaction to verify localized visual changes around `(x, y)` and return an annotated click-ripple screenshot.
   - Parameters: `x` (required), `y` (required), `radius` (default `100`, `0` = full screen), `timeoutMs` (default `500`), `threshold` (default `10`), `monitor`, `window`, `hwnd`, `pid`, `process`, `className`, `exact`, `requireUnique`, `includeNoise`, `noFallback`, `restore`, `captureTimeoutMs`, `allMonitors`, `activeWindow`, `clientOnly`, `pngCompression`, `cropToRoi`, `outputPath`, `allowOverwrite`, `returnBase64`.
7. **`find_template`**: Locate a template/icon image (file path or Base64) on the screen or window with optional ROI and wait timeout.
   - Parameters: `template` (required), `threshold` (`0.0..=1.0`, default `0.85`), `maxMatches` (`1..=100`, default `1`), `region` (`"x,y,w,h"`), `monitor`, `window`, `hwnd`, `pid`, `process`, `className`, `exact`, `requireUnique`, `includeNoise`, `noFallback`, `restore`, `captureTimeoutMs`, `waitTimeoutMs` (`0..=60000`).
8. **`doctor`**: Inspect OS display subsystem, active capture backend, monitor/window counts, and clipboard availability.

### MCP Prompts & Live Resources

- **Prompts**: `inspect_screen`, `verify_ui_action` (requires `action`), `diagnose_system`.
- **Resources** (supports `resources/subscribe` & `notifications/resources/updated`):
  - `screen://current` — Primary display snapshot (`image/png`)
  - `screen://all` — Stitched multi-monitor panorama (`image/png`)
  - `screen://monitor/{index}` — Specific monitor by 0-based index (`image/png`)
  - `screen://window/{id}` — Specific window by numeric/hex ID (`image/png`)
  - `screen://diagnostics` — Live system diagnostic report (`application/json`)

---

## ⚙️ Persistent `--stdio` JSONL Pipe Mode

Keep a single warm `rgc-cli --stdio` process running over stdin/stdout JSONL for sub-50ms repeated captures with in-memory previous-frame diffing and window handle reuse:

```json
{"id": 1, "op": "ping"}
{"id": 2, "op": "list_windows", "include_noise": false}
{"id": 3, "op": "capture", "process": "Code", "client_only": true, "diff_with_prev": true, "crop_changed": true, "format": "webp"}
{"id": 4, "op": "reset", "session_id": "default"}
{"id": 5, "op": "quit"}
```

---

## 🛡️ Configuration File (`rgc.toml`)

`rgc-cli` automatically discovers user config (`~/.config/rgc/config.toml` or `~/.rgc.toml`) and project config (`./rgc.toml` or `./.rgc.toml`), or loads an explicit `--config <PATH>`. User-level privacy and security restrictions are merged fail-closed so an untrusted project directory cannot weaken user rules.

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

## 🚀 CLI Reference & Examples

<details>
<summary><b>Click to expand full CLI options (<code>rgc-cli --help</code>)</b></summary>

```text
Usage: rgc-cli [OPTIONS]

Modes & Diagnostics:
      --doctor                  Run diagnostic environment check and inspect capture capabilities
      --mcp                     Start Model Context Protocol (MCP) stdio server
      --stdio                   Start persistent JSONL stdio pipe mode
  -l, --list-monitors           List all available monitors and exit
      --list-windows            List all active application windows and exit
      --watch [INTERVAL_MS]     Poll screen periodically and emit events/files on visual change
      --watch-threshold <N>     Pixel diff threshold (0-255) for --watch mode (default: 16)
      --watch-min-percent <P>   Min changed pixel percent (0.0-100.0) to trigger --watch (default: 0.05)
      --watch-count <COUNT>     Max change events before exiting --watch mode
      --watch-timeout <SECS>    Max duration in seconds (0.1-86400.0) before exiting --watch mode
      --record <SECS>           Continuously record screen over SECS (animated WebP, GIF, or frames)
      --fps <1-30>              Sampling framerate for --record (default: 5)
      --benchmark [RUNS]        Run capture, pipeline, and encoder latency benchmarks
      --completions <SHELL>     Generate shell completion script [bash, elvish, fish, powershell, zsh]

Target Selection:
  -m, --monitor <INDEX>         Monitor index to capture (0-indexed; defaults to primary)
  -a, --all-monitors            Stitch all connected monitors into a virtual desktop panorama
  -w, --window <ID|HWND|TITLE>  Capture window by decimal ID, 0x hex HWND, or title/app query
      --hwnd <HEX|DEC>          Explicit window handle / ID
      --pid <PID>               Filter target window by process ID
      --process <NAME>          Filter target window by process/app name (case-insensitive)
      --class-name <CLASS>      Filter target window by Win32 class name (Windows only)
      --exact                   Require exact case-insensitive match on title / process / class
      --require-unique          Fail with AMBIGUOUS_WINDOW_MATCH (exit 13) when >1 window matches
      --include-noise           Include OS/shell noise windows in listing and selection
      --active-window           Capture currently focused window (alias: --active)
      --client-only             Trim OS drop shadows and titlebars to application workspace
      --no-fallback             Fail fast if direct window capture fails (disable monitor-crop fallback)
      --restore                 Explicitly restore a minimized target window (Windows only, opt-in)
      --capture-timeout-ms <MS> Per-window capture timeout in ms (100-60000, default: 3000)

Region, Coordinates & Privacy:
  -r, --region <x,y,w,h>        Crop rectangle 'x,y,w,h'
      --around-cursor [RAD]     Crop square around cursor (default radius: 200px, range: 10..=4096)
      --coords <MODE>           'logical' (default, DPI-scaled) or 'physical' (raw pixels)
      --mask <x,y,w,h[:eff]>    Redact rectangle (transparent | blackout | pixelate | blur)
      --mask-window <T[:eff]>   Auto-locate window and redact (default: transparent)
      --exclude-window <T>      Blackout and exclude window from capture & a11y fusion
      --allow-missing-mask      Proceed if --mask-window target is not found (default: fail-closed)

Vision, Diff, Overlays & Waiting:
      --grid [STEP]             Overlay visual grounding grid & coordinate anchors (default: 100px)
      --diff-with <IMAGE>       Compare against reference image and compute diff bounding box
      --diff-threshold <0-255>  Pixel difference tolerance (default: 16)
      --crop-changed            Crop output to changed bounding box (requires --diff-with)
      --highlight-diff          Draw red bounding box over differences (requires --diff-with)
      --tile-diff               Compute discrete spatial diff tiles (requires --diff-with)
      --tile-size <PIXELS>      Tile size for --tile-diff (1-1024, default: 32)
      --timestamp               Burn timestamp watermark badge onto output
      --tag <TEXT>              Burn custom text tag onto output
      --cursor                  Render mouse cursor on screenshot
      --highlight-cursor        Render amber focus halo ring around mouse cursor
      --som                     Detect UI elements and overlay Set-of-Mark numbered badges
      --som-threshold <1-100>   Edge sensitivity threshold for SoM (default: 25)
      --som-max-elements <N>    Max UI elements to mark (default: 50)
      --accessibility           Fuse OS accessibility tree semantics with SoM (alias: --a11y)
      --find-template <PATH>    Locate template/icon image and return coordinates
      --template-threshold <F>  Min confidence score (0.0-1.0, default: 0.85)
      --template-max-matches <N> Max matches to locate (1-100, default: 1)
      --highlight-template      Draw bounding boxes & confidence badges on template matches
      --click-at <X,Y[,L]>      Overlay click ripple indicator
      --drag <X1,Y1,X2,Y2[,L]>  Overlay drag trajectory arrow
      --verify-click <X,Y>      Verify localized visual change around X,Y
      --verify-radius <PX>      Verification search radius (default: 100, 0 = full screen)
      --verify-timeout <MS>     Wait duration before follow-up sample (default: 500)
      --verify-threshold <N>    Color diff threshold (1-255, default: 10)
      --wait-change             Wait for visual change before capturing
      --wait-stable <MS>        Wait for visual stability for MS ms before capturing
      --wait-window <TARGET>    Wait for matching window to appear before capturing
      --wait-template <PATH>    Wait for template image to appear before capturing
      --wait-timeout <MS>       Max wait timeout in ms (default: 5000)
      --wait-interval <MS>      Wait polling interval in ms (default: 100)

Output & Formatting:
  -o, --output <PATH>           Output file path, directory, or '-' for stdout stream
      --output-file <FILE>      Explicit output file path (creates parent directories)
      --output-dir <DIR>        Explicit output directory (timestamped collision-free file)
  -c, --clipboard               Copy screenshot to system clipboard
  -d, --delay <MS>              Delay before capture in milliseconds
  -f, --format <FORMAT>         Output format [png, jpeg, webp, gif]
      --scale <FACTOR>          Downscale factor (0.01-1.0)
      --max-dimension <PX>      Constrain max edge preserving aspect ratio
      --quality <1-100>         JPEG quality (default: 85)
      --png-compression <MODE>  PNG preset: fast (default), balanced, best
      --base64                  Include inline base64 (`imageBase64`, `mimeType`) in --json output
      --config <PATH>           Explicit config file path
      --open                    Open saved image in system default viewer
      --json                    Structured JSON output envelope
  -v, --verbose                 Enable verbose debug logs
  -q, --quiet                   Suppress non-error output
```

</details>

### Common Recipes

#### Deterministic Window Capture & JSON Metadata
```bash
# List active windows (filters OS/IME noise by default)
rgc-cli --list-windows --json

# Capture by HWND or composite selector, failing fast on ambiguity or fallback
rgc-cli --pid 824 --process "Code" --exact --require-unique --no-fallback --json -o code.png

# Explicitly restore a minimized window on Windows before capturing
rgc-cli --class-name "Notepad" --exact --restore --json -o notepad.png
```

#### Privacy Redaction, Multi-Monitor Panorama & Token-Saving Diffs
```bash
# Multi-monitor panorama with sensitive windows redacted before downscaling
rgc-cli -a --mask-window "1Password:transparent" --mask-window "WeChat:blur" --max-dimension 2048 -o safe_pano.webp

# Compare against previous frame and crop only changed pixels (saves 80%+ vision tokens)
rgc-cli --diff-with prev.png --crop-changed --highlight-diff -o delta.png --json

# Pipe PNG bytes straight to another tool
rgc-cli -o - | wl-copy
```

#### AI Grounding, Wait Loops & Action Verification
```bash
# Wait for UI to stabilize, run SoM + Windows UIA fusion, and emit JSON click coordinates
rgc-cli -w "Chrome" --wait-stable 300 --som --a11y --json -o grounded.png

# Verify whether clicking (500, 300) caused a UI change within 100px radius
rgc-cli --verify-click 500,300 --verify-timeout 500 --json -o verified.png
```

#### Example JSON Output (`--list-monitors --json` & `--doctor --json`)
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

## 🚦 Exit Codes & Error Specification

| Exit Code | Error Code | Stage | Description |
|:---:|:---|:---|:---|
| **0** | `SUCCESS` | `complete` | Operation succeeded |
| **1** | `BAD_ARGS` | `cli_parsing` / `argument_validation` | Invalid arguments, conflicting flags, or strict config/privacy error |
| **2** | `NO_MONITOR` | `monitor_selection` | No display found on system |
| **3** | `MONITOR_NOT_FOUND` | `monitor_selection` | Specified monitor index is out of bounds |
| **4** | `REGION_OUT_OF_BOUNDS` | `region_validation` / `canvas_allocation` | Crop region out of bounds or panorama canvas exceeds safety limit |
| **5** | `PERMISSION_DENIED` | `capture` | OS screen/window capture permission denied |
| **6** | `CAPTURE_FAILED` | `capture` / `window_capture` | OS capture API failed (or direct capture failed with `--no-fallback`) |
| **7** | `CLIPBOARD_FAILED` | `clipboard_export` | System clipboard unavailable or write failed |
| **8** | `ENCODE_FAILED` | `output_save` | Image/animation encoding failed |
| **9** | `SAVE_FAILED` | `output_save` | Failed to write output file to disk |
| **10** | `FORMAT_MISMATCH` | `format_inference` | Explicit `--format` contradicts output file extension |
| **11** | `IO_ERROR` | `output_save` | Filesystem or stdio I/O error |
| **12** | `WINDOW_NOT_FOUND` | `window_selection` | No window matched the provided selector |
| **13** | `AMBIGUOUS_WINDOW_MATCH` | `window_selection` | Multiple windows matched under `--require-unique` (returns `details.candidates`) |
| **14** | `CAPTURE_TIMEOUT` | `window_capture` | Window capture exceeded `--capture-timeout-ms` |
| **15** | `WINDOW_MINIMIZED` | `window_capture` | Target window is minimized (returns `details` with `id`, `hwnd`, `title`, `state`) |
| **127** | `UNKNOWN` | `execution` | Uncategorized internal error |

---

## 📐 Platform & Coordinate Semantics

- **Origin `(0, 0)`**: Top-left corner of the selected monitor, window, or panorama canvas.
- **`--coords logical` (default)** vs **`--coords physical`**: Logical regions scale by display `scale_factor` using overflow-safe arithmetic; physical regions map 1:1 to raw framebuffer pixels.
- **`screenCoordSpace` Calibration**: Exported `coordinates` metadata explicitly reports `screenScaleFactor` and `screenCoordSpace` (`"physical"` on Windows `PerMonitorV2` / Linux, `"logical"` on macOS) so cursor positions, template matches, and `--som --a11y` anchors map back to OS desktop click coordinates with 0 px DPI drift.
- **Platform Notes**:
  - **Windows**: Ships with an embedded `PerMonitorV2` manifest via [`build.rs`](build.rs); supports native `--class-name`, `--restore`, and full UI Automation (`--som --a11y`).
  - **macOS**: Requires *Screen Recording* permission in System Settings; automatically normalizes Retina logical vs. physical display dimensions.
  - **Linux**: Supports X11 and Wayland capture via `xcap`. Cursor tracking uses safe `x11rb` (X11/XWayland); on pure Wayland without XWayland, pipe `-o - | wl-copy` for clipboard export.

---

## 🏛 Architecture

- [`src/main.rs`](src/main.rs) — CLI entry point, watch/recording orchestration, and centralized error formatting.
- [`src/cli.rs`](src/cli.rs) — Type-safe `clap` parser, flag conflict groups, and custom range/region parsers.
- [`src/config.rs`](src/config.rs) — Fail-closed `rgc.toml` discovery, strict validation, and user/CWD policy merging.
- [`src/api.rs`](src/api.rs) — Unified JSON response envelope, error codes, and serializable metadata contracts.
- [`src/coords.rs`](src/coords.rs) — Bidirectional `Screen ↔ Canvas ↔ Image` coordinate transforms (`ScreenCoordSpace`).
- [`src/pipeline.rs`](src/pipeline.rs) — Unified multi-stage capture pipeline (cursor → privacy redaction → scaling → diff → analysis → overlays).
- [`src/capture/`](src/capture/) — Modular capture engine (`screen.rs`, `window.rs`, `win_uia_window.rs`, `panorama.rs`, `crop.rs`, `cursor.rs`, `redaction.rs`, `dispatch.rs`, `types.rs`).
- [`src/accessibility/`](src/accessibility/) — Windows UI Automation tree walker (`windows_uia.rs`), occlusion/redaction filtering, and SoM spatial fusion (`mod.rs`).
- [`src/transform.rs`](src/transform.rs) — Pure safe-Rust redaction effects, exact alpha blending, 3×5 bitmap font, grounding grid, pixel/tile diffs, and watermarks.
- [`src/som.rs`](src/som.rs) — Sliding-cache edge gradient Set-of-Mark detector and numbered badge renderer.
- [`src/template.rs`](src/template.rs) — Multi-scale 2× pyramid `f64` NCC template matcher with LRU cache and IoU NMS.
- [`src/action.rs`](src/action.rs) — Click ripple / drag arrow overlays and localized ROI change verification.
- [`src/output.rs`](src/output.rs) — Clipboard export, stdout streaming, atomic no-clobber commits, bounded writers, PNG/JPEG/Animated WebP/GIF encoders.
- [`src/stdio.rs`](src/stdio.rs) — Persistent JSONL stdio pipe loop with 256 MiB LRU previous-frame diff cache.
- [`src/mcp/`](src/mcp/) — MCP JSON-RPC 2.0 server (`mod.rs`, `types.rs`, `tools.rs`, `validation.rs`, `session.rs`, `record.rs`, `action.rs`, `resources.rs`, `prompts.rs`, `base64.rs`).
- [`src/doctor.rs`](src/doctor.rs) & [`src/benchmark.rs`](src/benchmark.rs) — Environment diagnostics and latency benchmarks.

---

## 🧪 Testing & Benchmarks

```bash
# Headless unit & CLI contract tests (no physical display required)
cargo test --locked

# Live window capture regression tests (requires active desktop session)
cargo test --release --test live_window_capture -- --ignored --nocapture

# Built-in capture/pipeline/encoder latency benchmark
rgc-cli --benchmark 10 --json
```

---

## 🤝 Related Project

Looking for an **ultra-tiny (~185 KB) Windows-only native C++/WinRT binary** with **cross-session named-pipe IPC** (`--server` / `--client` for SSH or Windows Service agents)? Check out our sibling project [**`wgc-cli`**](https://github.com/vusiif/wgc-cli).

---

## 📄 License

Licensed under the [GNU General Public License v3.0 or later](LICENSE) (`GPL-3.0-or-later`).

- Official MCP Registry: `mcp-name: io.github.vusiif/rgc-cli`
