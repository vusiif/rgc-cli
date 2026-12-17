pub mod action;
pub mod base64;
pub mod prompts;
pub mod record;
pub mod resources;
pub mod session;
pub mod tools;
pub mod types;
pub mod validation;

pub use base64::*;
pub use prompts::*;
pub use resources::*;
pub use session::*;
pub use tools::*;
pub use types::*;
pub use validation::*;

use log::{debug, error, info};
use std::io::{BufRead, Write};

/// Handle a single incoming JSON-RPC line and return serialized response line if applicable.
pub fn handle_mcp_message(line: &str) -> Option<String> {
    let req: JsonRpcRequest = match serde_json::from_str(line) {
        Ok(req) => req,
        Err(e) => {
            debug!("Failed to parse JSON-RPC request: {e}");
            let err = JsonRpcErrorResponse {
                jsonrpc: "2.0",
                id: serde_json::Value::Null,
                error: JsonRpcError {
                    code: -32700,
                    message: format!("Parse error: {e}"),
                    data: None,
                },
            };
            return serde_json::to_string(&err).ok();
        }
    };

    let id = req.id?;

    if req.jsonrpc != "2.0" {
        let err = JsonRpcErrorResponse {
            jsonrpc: "2.0",
            id,
            error: JsonRpcError {
                code: -32600,
                message: format!(
                    "Invalid Request: jsonrpc must be '2.0', got '{}'",
                    req.jsonrpc
                ),
                data: None,
            },
        };
        return serde_json::to_string(&err).ok();
    }

    match req.method.as_str() {
        "initialize" => {
            let res = JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: InitializeResult {
                    protocol_version: "2024-11-05".to_string(),
                    capabilities: ServerCapabilities {
                        tools: serde_json::json!({}),
                        resources: Some(serde_json::json!({
                            "subscribe": true,
                            "listChanged": true,
                        })),
                        prompts: Some(serde_json::json!({
                            "listChanged": false,
                        })),
                    },
                    server_info: ServerInfo {
                        name: "rgc-cli".to_string(),
                        version: env!("CARGO_PKG_VERSION").to_string(),
                    },
                },
            };
            serde_json::to_string(&res).ok()
        }
        "ping" => {
            let res = JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: serde_json::json!({}),
            };
            serde_json::to_string(&res).ok()
        }
        "tools/list" => {
            let tools = get_tool_definitions();
            let res = JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: ToolListResult { tools },
            };
            serde_json::to_string(&res).ok()
        }
        "tools/call" => {
            let tool_name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let arguments = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or(serde_json::json!({}));
            let call_result = execute_tool_call(tool_name, &arguments);

            let res = JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: call_result,
            };
            serde_json::to_string(&res).ok()
        }
        "resources/list" => {
            let mut resources = vec![ResourceDefinition {
                uri: "screen://current".to_string(),
                name: "Current Primary Screen".to_string(),
                description: Some(
                    "Live snapshot of the current primary display in PNG format".to_string(),
                ),
                mime_type: Some("image/png".to_string()),
            }];

            if let Ok(monitors) = crate::capture::get_monitor_infos() {
                for m in monitors {
                    resources.push(ResourceDefinition {
                        uri: format!("screen://monitor/{}", m.index),
                        name: format!("Monitor #{} ({})", m.index, m.name),
                        description: Some(format!(
                            "Live snapshot of monitor #{} ({}x{} @ {:.2}x{})",
                            m.index,
                            m.width,
                            m.height,
                            m.scale_factor,
                            if m.is_primary { " [Primary]" } else { "" }
                        )),
                        mime_type: Some("image/png".to_string()),
                    });
                }
            }

            if let Ok(windows) = crate::capture::get_window_infos() {
                for w in windows.iter().take(10) {
                    if !w.is_minimized && !w.title.is_empty() {
                        resources.push(ResourceDefinition {
                            uri: format!("screen://window/{}", w.id),
                            name: format!("Window #{} ({})", w.id, w.title),
                            description: Some(format!(
                                "Live snapshot of application window '{}' ({}x{} @ {},{})",
                                w.app_name, w.width, w.height, w.x, w.y
                            )),
                            mime_type: Some("image/png".to_string()),
                        });
                    }
                }
            }

            resources.push(ResourceDefinition {
                uri: "screen://all".to_string(),
                name: "All Monitors Desktop Panorama".to_string(),
                description: Some(
                    "Capture a live stitched panorama of all connected displays into a single virtual desktop canvas".to_string(),
                ),
                mime_type: Some("image/png".to_string()),
            });

            resources.push(ResourceDefinition {
                uri: "screen://diagnostics".to_string(),
                name: "System Diagnostics Report".to_string(),
                description: Some(
                    "Live display and graphics capture subsystem diagnostic report in JSON format"
                        .to_string(),
                ),
                mime_type: Some("application/json".to_string()),
            });

            let res = JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: ResourceListResult { resources },
            };
            serde_json::to_string(&res).ok()
        }
        "resources/templates/list" => {
            let templates = vec![
                ResourceTemplateDefinition {
                    uri_template: "screen://monitor/{index}".to_string(),
                    name: "Monitor Display Snapshot".to_string(),
                    description: Some(
                        "Capture a live snapshot of a specific monitor by zero-based numeric index (e.g. screen://monitor/0)".to_string(),
                    ),
                    mime_type: Some("image/png".to_string()),
                },
                ResourceTemplateDefinition {
                    uri_template: "screen://window/{id}".to_string(),
                    name: "Application Window Snapshot".to_string(),
                    description: Some(
                        "Capture a live snapshot of an application window by unique numeric ID (e.g. screen://window/1234)".to_string(),
                    ),
                    mime_type: Some("image/png".to_string()),
                },
            ];

            let res = JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: ResourceTemplatesListResult {
                    resource_templates: templates,
                },
            };
            serde_json::to_string(&res).ok()
        }
        "resources/read" => {
            let uri = req.params.get("uri").and_then(|v| v.as_str());
            let uri = match uri {
                Some(u) => u,
                None => {
                    let err = JsonRpcErrorResponse {
                        jsonrpc: "2.0",
                        id,
                        error: JsonRpcError {
                            code: -32602,
                            message: "Missing 'uri' parameter in resources/read request"
                                .to_string(),
                            data: None,
                        },
                    };
                    return serde_json::to_string(&err).ok();
                }
            };

            match read_resource(uri) {
                Ok(read_result) => {
                    let res = JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: read_result,
                    };
                    serde_json::to_string(&res).ok()
                }
                Err(err) => {
                    let err_res = JsonRpcErrorResponse {
                        jsonrpc: "2.0",
                        id,
                        error: err,
                    };
                    serde_json::to_string(&err_res).ok()
                }
            }
        }
        "resources/subscribe" => {
            let uri = req.params.get("uri").and_then(|v| v.as_str());
            let uri = match uri {
                Some(u) => u,
                None => {
                    let err = JsonRpcErrorResponse {
                        jsonrpc: "2.0",
                        id,
                        error: JsonRpcError {
                            code: -32602,
                            message: "Missing 'uri' parameter in resources/subscribe request"
                                .to_string(),
                            data: None,
                        },
                    };
                    return serde_json::to_string(&err).ok();
                }
            };

            match try_subscribe_resource(uri) {
                Ok(_) => {
                    let res = JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: serde_json::json!({}),
                    };
                    serde_json::to_string(&res).ok()
                }
                Err(err) => {
                    let err_res = JsonRpcErrorResponse {
                        jsonrpc: "2.0",
                        id,
                        error: err,
                    };
                    serde_json::to_string(&err_res).ok()
                }
            }
        }
        "resources/unsubscribe" => {
            let uri = req.params.get("uri").and_then(|v| v.as_str());
            let uri = match uri {
                Some(u) => u,
                None => {
                    let err = JsonRpcErrorResponse {
                        jsonrpc: "2.0",
                        id,
                        error: JsonRpcError {
                            code: -32602,
                            message: "Missing 'uri' parameter in resources/unsubscribe request"
                                .to_string(),
                            data: None,
                        },
                    };
                    return serde_json::to_string(&err).ok();
                }
            };

            unsubscribe_resource(uri);
            let res = JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: serde_json::json!({}),
            };
            serde_json::to_string(&res).ok()
        }
        "prompts/list" => {
            let res = JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: handle_prompts_list(),
            };
            serde_json::to_string(&res).ok()
        }
        "prompts/get" => match handle_prompts_get(&req.params) {
            Ok(result) => {
                let res = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result,
                };
                serde_json::to_string(&res).ok()
            }
            Err(err) => {
                let err_res = JsonRpcErrorResponse {
                    jsonrpc: "2.0",
                    id,
                    error: err,
                };
                serde_json::to_string(&err_res).ok()
            }
        },
        _ => {
            let err = JsonRpcErrorResponse {
                jsonrpc: "2.0",
                id,
                error: JsonRpcError {
                    code: -32601,
                    message: format!("Method not found: {}", req.method),
                    data: None,
                },
            };
            serde_json::to_string(&err).ok()
        }
    }
}

/// Reads a line from `reader` up to `max_bytes`, returning the number of bytes read.
/// Returns an error if the line length exceeds `max_bytes` without a newline, preventing unbounded memory allocation.
/// Accumulates raw bytes up to `\n` before running UTF-8 validation once on the complete line so
/// multi-byte UTF-8 characters split across `fill_buf()` chunk boundaries decode cleanly.
pub fn read_bounded_line<R: std::io::BufRead>(
    reader: &mut R,
    buf: &mut String,
    max_bytes: usize,
) -> std::io::Result<usize> {
    buf.clear();
    let mut raw_bytes: Vec<u8> = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }

        let (newline_found, consumed) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (true, pos + 1),
            None => (false, available.len()),
        };

        if raw_bytes.len().saturating_add(consumed) > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("MCP request line exceeded maximum allowed length of {max_bytes} bytes"),
            ));
        }

        raw_bytes.extend_from_slice(&available[..consumed]);
        reader.consume(consumed);

        if newline_found {
            break;
        }
    }

    let total_read = raw_bytes.len();
    if total_read == 0 {
        return Ok(0);
    }

    let line_str = std::str::from_utf8(&raw_bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    buf.push_str(line_str);
    Ok(total_read)
}

/// Run Model Context Protocol (MCP) server loop over standard I/O streams.
pub fn run_mcp_loop(reader: impl BufRead, writer: impl Write + Send) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    info!("Starting MCP stdio server loop");
    let writer_mutex = Mutex::new(writer);
    let running = AtomicBool::new(true);

    std::thread::scope(|s| {
        // Background thread to poll subscribed resources and emit change notifications
        s.spawn(|| {
            let mut last_check = std::time::Instant::now();
            let mut fingerprints: std::collections::HashMap<String, u64> =
                std::collections::HashMap::new();

            while running.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if !running.load(Ordering::Relaxed) {
                    break;
                }
                if last_check.elapsed() >= std::time::Duration::from_secs(2) {
                    last_check = std::time::Instant::now();
                    let subs = get_subscriptions();
                    fingerprints.retain(|k, _| subs.iter().any(|u| u == k));
                    if !subs.is_empty() {
                        for uri in subs {
                            let current_fp = compute_resource_fingerprint(&uri);
                            let has_changed = match current_fp {
                                Some(fp) => match fingerprints.insert(uri.clone(), fp) {
                                    Some(prev) => prev != fp,
                                    None => false, // Seed initial fingerprint to prevent false positive notifications
                                },
                                None => false, // Do not spam notifications when fingerprint cannot be computed
                            };

                            if has_changed {
                                let notif = create_resource_updated_notification(&uri);
                                if let Ok(mut w) = writer_mutex.lock() {
                                    let _ = writeln!(w, "{notif}");
                                    let _ = w.flush();
                                }
                            }
                        }
                    }
                }
            }
        });

        let mut reader = reader;
        let mut line_buf = String::with_capacity(4096);
        const MAX_MCP_REQUEST_BYTES: usize = 16 * 1024 * 1024; // 16 MB max line length
        const LINE_BUF_SHRINK_THRESHOLD: usize = 64 * 1024;
        loop {
            match read_bounded_line(&mut reader, &mut line_buf, MAX_MCP_REQUEST_BYTES) {
                Ok(0) => break,
                Ok(_) => {
                    let response_json = {
                        let line = line_buf.trim();
                        if line.is_empty() {
                            None
                        } else {
                            handle_mcp_message(line)
                        }
                    };
                    if line_buf.capacity() > LINE_BUF_SHRINK_THRESHOLD {
                        line_buf.clear();
                        line_buf.shrink_to(4096);
                    }

                    if let Some(response_json) = response_json {
                        if let Ok(mut w) = writer_mutex.lock() {
                            if writeln!(w, "{response_json}").is_err() || w.flush().is_err() {
                                break;
                            }
                        }
                    }
                }
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::UnexpectedEof
                        || e.kind() == std::io::ErrorKind::BrokenPipe
                    {
                        break;
                    }
                    error!("Error reading line from MCP stdin: {e}");
                    break;
                }
            }
        }

        running.store(false, Ordering::Relaxed);
    });

    info!("Exiting MCP stdio server loop");
    Ok(())
}

/// Run standard Model Context Protocol (MCP) server over stdin and stdout.
pub fn run_mcp_server() -> std::io::Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    run_mcp_loop(stdin.lock(), stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_handle_mcp_initialize() {
        let req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""protocolVersion":"2024-11-05""#));
        assert!(resp.contains(r#""name":"rgc-cli""#));
    }

    #[test]
    fn test_handle_mcp_ping() {
        let req = r#"{"jsonrpc":"2.0","id":"ping-1","method":"ping"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""id":"ping-1""#));
        assert!(resp.contains(r#""result":{}"#));
    }

    #[test]
    fn test_handle_mcp_tools_list() {
        let req = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("list_monitors"));
        assert!(resp.contains("capture_screen"));
        assert!(resp.contains("doctor"));
    }

    #[test]
    fn test_handle_mcp_tool_call_invalid_region() {
        let req = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"capture_screen","arguments":{"region":"bad_region"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid region"));
    }

    #[test]
    fn test_handle_mcp_tool_call_no_output_or_base64() {
        let req = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"capture_screen","arguments":{"returnBase64":false}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid capture request"));
    }

    #[test]
    fn test_handle_mcp_tool_call_doctor() {
        let req = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"doctor"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("monitorsDetected"));
        assert!(resp.contains("supportedFormats"));
    }

    #[test]
    fn test_handle_mcp_tool_call_list_windows() {
        let req =
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"list_windows"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""id":6"#));
    }

    #[test]
    fn test_handle_mcp_tool_call_unknown() {
        let req = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"non_existent_tool"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Unknown tool name"));
    }

    #[test]
    fn test_handle_mcp_tool_call_invalid_monitor() {
        let req = r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"capture_screen","arguments":{"monitor":"not_a_number"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid monitor index"));
    }

    #[test]
    fn test_handle_mcp_tool_call_invalid_scale_quality() {
        let req1 = r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"capture_screen","arguments":{"scale":1.5}}}"#;
        let resp1 = handle_mcp_message(req1).expect("response expected");
        assert!(resp1.contains(r#""isError":true"#));
        assert!(resp1.contains("Invalid scale"));

        let req2 = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"capture_screen","arguments":{"quality":0}}}"#;
        let resp2 = handle_mcp_message(req2).expect("response expected");
        assert!(resp2.contains(r#""isError":true"#));
        assert!(resp2.contains("Invalid quality"));

        let req3 = r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"capture_screen","arguments":{"maxDimension":0}}}"#;
        let resp3 = handle_mcp_message(req3).expect("response expected");
        assert!(resp3.contains(r#""isError":true"#));
        assert!(resp3.contains("Invalid maxDimension"));
    }

    #[test]
    fn test_handle_mcp_tool_call_capture_window_nonexistent() {
        let req = r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"capture_screen","arguments":{"window":"nonexistent_title_xyz_12345"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Window capture failed") || resp.contains("No window found"));
    }

    #[test]
    fn test_handle_mcp_resources_list() {
        let req = r#"{"jsonrpc":"2.0","id":20,"method":"resources/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("screen://current"));
        assert!(resp.contains("screen://diagnostics"));
    }

    #[test]
    fn test_handle_mcp_resources_templates_list() {
        let req = r#"{"jsonrpc":"2.0","id":21,"method":"resources/templates/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("screen://monitor/{index}"));
    }

    #[test]
    fn test_handle_mcp_resources_read_not_found() {
        let req = r#"{"jsonrpc":"2.0","id":22,"method":"resources/read","params":{"uri":"screen://unknown"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""code":-32002"#));
    }

    #[test]
    fn test_handle_mcp_resources_read_missing_uri() {
        let req = r#"{"jsonrpc":"2.0","id":23,"method":"resources/read","params":{}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""code":-32602"#));
    }

    #[test]
    fn test_handle_mcp_resources_read_diagnostics() {
        let req = r#"{"jsonrpc":"2.0","id":24,"method":"resources/read","params":{"uri":"screen://diagnostics"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""mimeType":"application/json""#));
        assert!(resp.contains("monitorsDetected"));
    }

    #[test]
    fn test_handle_mcp_resources_read_invalid_monitor() {
        let req = r#"{"jsonrpc":"2.0","id":25,"method":"resources/read","params":{"uri":"screen://monitor/abc"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""code":-32602"#));
    }

    #[test]
    fn test_handle_mcp_resources_templates_list_has_window() {
        let req = r#"{"jsonrpc":"2.0","id":29,"method":"resources/templates/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("screen://window/{id}"));
    }

    #[test]
    fn test_handle_mcp_resources_read_window_nonexistent() {
        let req = r#"{"jsonrpc":"2.0","id":30,"method":"resources/read","params":{"uri":"screen://window/9999999"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""code":-32000"#));
        assert!(resp.contains("Failed to capture window"));
    }

    #[test]
    fn test_handle_mcp_tools_list_has_redactions_and_masks() {
        let req = r#"{"jsonrpc":"2.0","id":31,"method":"tools/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("redactions"));
        assert!(resp.contains("maskWindows"));
        assert!(resp.contains("allMonitors"));
        assert!(resp.contains("grid"));
        assert!(resp.contains("diffWith"));
        assert!(resp.contains("diffThreshold"));
        assert!(resp.contains("cropChanged"));
        assert!(resp.contains("findTemplate"));
        assert!(resp.contains("find_template"));
    }

    #[test]
    fn test_handle_mcp_resources_list_has_all_monitors() {
        let req = r#"{"jsonrpc":"2.0","id":35,"method":"resources/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("screen://all"));
    }

    #[test]
    fn test_handle_mcp_resources_read_all_monitors_safe() {
        let req = r#"{"jsonrpc":"2.0","id":36,"method":"resources/read","params":{"uri":"screen://all"}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""id":36"#));
    }

    #[test]
    fn test_handle_mcp_tool_call_invalid_redaction() {
        let req = r#"{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"capture_screen","arguments":{"redactions":["invalid_region_str"]}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid redaction"));

        let req_obj = r#"{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"capture_screen","arguments":{"redactions":[{"effect":"blur"}]}}}"#;
        let resp_obj = handle_mcp_message(req_obj).expect("response expected");
        assert!(resp_obj.contains(r#""isError":true"#));
        assert!(resp_obj.contains("missing 'region' field"));
    }

    #[test]
    fn test_handle_mcp_tool_call_invalid_mask_windows() {
        let req = r#"{"jsonrpc":"2.0","id":34,"method":"tools/call","params":{"name":"capture_screen","arguments":{"maskWindows":["   "]}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid maskWindows entry"));
    }

    #[test]
    fn test_handle_mcp_tool_call_invalid_diff_with() {
        let req = r#"{"jsonrpc":"2.0","id":37,"method":"tools/call","params":{"name":"capture_screen","arguments":{"diffWith":"non_existent_file_path_123456.png"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Failed to open diff reference image"));
    }

    #[test]
    fn test_handle_mcp_prompts_list() {
        let req = r#"{"jsonrpc":"2.0","id":40,"method":"prompts/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("inspect_screen"));
        assert!(resp.contains("verify_ui_action"));
        assert!(resp.contains("diagnose_system"));
    }

    #[test]
    fn test_handle_mcp_prompts_get() {
        let req = r#"{"jsonrpc":"2.0","id":41,"method":"prompts/get","params":{"name":"inspect_screen","arguments":{"focus":"Calculator"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains("Calculator"));

        let req_missing = r#"{"jsonrpc":"2.0","id":42,"method":"prompts/get","params":{}}"#;
        let resp_missing = handle_mcp_message(req_missing).expect("response expected");
        assert!(resp_missing.contains(r#""code":-32602"#));

        let req_unknown = r#"{"jsonrpc":"2.0","id":43,"method":"prompts/get","params":{"name":"unknown_prompt"}}"#;
        let resp_unknown = handle_mcp_message(req_unknown).expect("response expected");
        assert!(resp_unknown.contains("not found"));
    }

    #[test]
    fn test_handle_mcp_invalid_version() {
        let req = r#"{"jsonrpc":"1.0","id":99,"method":"ping"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""code":-32600"#));
        assert!(resp.contains("Invalid Request: jsonrpc must be '2.0'"));
    }

    #[test]
    fn test_handle_mcp_method_not_found() {
        let req = r#"{"jsonrpc":"2.0","id":100,"method":"unknown_method"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""code":-32601"#));
        assert!(resp.contains("Method not found"));
    }

    #[test]
    fn test_mcp_loop_execution() {
        let input = "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"ping\"}\n";
        let mut output = Vec::new();
        run_mcp_loop(input.as_bytes(), &mut output).unwrap();
        let output_str = String::from_utf8(output).unwrap();
        assert!(output_str.contains(r#""id":10"#));
    }

    #[test]
    fn test_handle_mcp_subscribe_and_unsubscribe() {
        let _guard = crate::mcp::resources::SUBSCRIPTION_TEST_LOCK
            .lock()
            .unwrap();
        clear_subscriptions();
        assert!(get_subscriptions().is_empty());

        let sub_req = r#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"screen://current"}}"#;
        let sub_res = handle_mcp_message(sub_req).unwrap();
        assert!(sub_res.contains(r#""result":{}"#));
        assert!(get_subscriptions().contains(&"screen://current".to_string()));

        // Invalid URI must return JSON-RPC error
        let bad_sub = r#"{"jsonrpc":"2.0","id":9,"method":"resources/subscribe","params":{"uri":"screen://nonexistent"}}"#;
        let bad_res = handle_mcp_message(bad_sub).unwrap();
        assert!(bad_res.contains(r#""code":-32002"#));

        let unsub_req = r#"{"jsonrpc":"2.0","id":2,"method":"resources/unsubscribe","params":{"uri":"screen://current"}}"#;
        let unsub_res = handle_mcp_message(unsub_req).unwrap();
        assert!(unsub_res.contains(r#""result":{}"#));
        assert!(!get_subscriptions().contains(&"screen://current".to_string()));
    }

    #[test]
    fn test_handle_mcp_subscribe_missing_uri() {
        let req = r#"{"jsonrpc":"2.0","id":3,"method":"resources/subscribe","params":{}}"#;
        let res = handle_mcp_message(req).unwrap();
        assert!(res.contains(r#""code":-32602"#));
    }

    #[test]
    fn test_handle_mcp_tools_list_has_record_screen() {
        let tools_req = r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#;
        let res = handle_mcp_message(tools_req).unwrap();
        assert!(res.contains("record_screen"));
        assert!(res.contains("capture_screen"));
        assert!(res.contains("verify_action"));
        assert!(res.contains("capture_session"));
        assert!(res.contains("cursor"));
        assert!(res.contains("highlightCursor"));
        assert!(res.contains("som"));
        assert!(res.contains("somThreshold"));
        assert!(res.contains("somMaxElements"));
        assert!(res.contains("clickAt"));
        assert!(res.contains("drag"));
        assert!(res.contains("clientOnly"));
    }

    #[test]
    fn test_handle_mcp_tool_call_verify_action_missing_coords() {
        let req = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"verify_action","arguments":{}}}"#;
        let res = handle_mcp_message(req).unwrap();
        assert!(res.contains(r#""isError":true"#));
        assert!(res.contains("Missing or invalid 'x' coordinate parameter"));
    }

    #[test]
    fn test_validate_mcp_output_path_security() {
        use crate::mcp::tools::validate_mcp_output_path;

        let _guard = crate::mcp::validation::ENV_TEST_LOCK.lock().unwrap();
        std::env::remove_var("RGC_ALLOWED_OUTPUT_DIRS");

        // Disallow empty and null bytes
        assert!(validate_mcp_output_path("", &["png"], false).is_err());
        assert!(validate_mcp_output_path("test\0bad.png", &["png"], false).is_err());

        // Disallow path traversal '..'
        assert!(validate_mcp_output_path("../escape.png", &["png"], false).is_err());
        assert!(validate_mcp_output_path("sub/../../escape.png", &["png"], false).is_err());

        // Disallow invalid extensions (e.g. .exe, .sh)
        assert!(validate_mcp_output_path("image.exe", &["png", "webp"], false).is_err());
        assert!(validate_mcp_output_path("image.sh", &["png", "webp"], false).is_err());

        // Allow valid extensions
        assert!(validate_mcp_output_path("valid_shot.png", &["png", "webp"], false).is_ok());
        assert!(validate_mcp_output_path("valid_shot.webp", &["png", "webp"], false).is_ok());

        // Overwrite protection test in system temp dir (never pollutes repo CWD)
        let temp_file = std::env::temp_dir().join(format!(
            "test_mcp_overwrite_protect_{}.png",
            std::process::id()
        ));
        let temp_file_str = temp_file.to_string_lossy().to_string();
        let _ = std::fs::write(&temp_file, b"existing content");

        // Denied when allow_overwrite is false
        let err_res = validate_mcp_output_path(&temp_file_str, &["png"], false);
        assert!(err_res.is_err());
        assert!(err_res.unwrap_err().contains("Target file already exists"));

        // Allowed when allow_overwrite is true
        let ok_res = validate_mcp_output_path(&temp_file_str, &["png"], true);
        assert!(ok_res.is_ok());

        let _ = std::fs::remove_file(&temp_file);

        // Allowed output directories enforcement
        let allowed_dir = std::env::temp_dir();
        std::env::set_var("RGC_ALLOWED_OUTPUT_DIRS", &allowed_dir);

        let allowed_target = allowed_dir.join("safe_capture.png");
        assert!(validate_mcp_output_path(allowed_target.to_str().unwrap(), &["png"], true).is_ok());

        // Target outside allowed dir should be blocked
        let outside_target = "outside_workspace/unsafe.png";
        let outside_err = validate_mcp_output_path(outside_target, &["png"], true);
        assert!(outside_err.is_err());
        assert!(outside_err
            .unwrap_err()
            .contains("outside allowed directories"));

        std::env::remove_var("RGC_ALLOWED_OUTPUT_DIRS");
    }

    #[test]
    fn test_handle_mcp_tool_call_excessive_max_dimension() {
        let req = r#"{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"capture_screen","arguments":{"maxDimension":20000}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid maxDimension"));
    }

    #[test]
    fn test_handle_mcp_tool_call_capture_session_invalid_params() {
        // Invalid scale
        let req1 = r#"{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"capture_session","arguments":{"scale":2.5}}}"#;
        let resp1 = handle_mcp_message(req1).expect("response expected");
        assert!(resp1.contains(r#""isError":true"#));
        assert!(resp1.contains("Invalid scale"));

        // Invalid max dimension
        let req2 = r#"{"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"capture_session","arguments":{"maxDimension":0}}}"#;
        let resp2 = handle_mcp_message(req2).expect("response expected");
        assert!(resp2.contains(r#""isError":true"#));
        assert!(resp2.contains("Invalid maxDimension"));

        // Nonexistent window
        let req3 = r#"{"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"capture_session","arguments":{"window":"nonexistent_session_win_9999"}}}"#;
        let resp3 = handle_mcp_message(req3).expect("response expected");
        assert!(resp3.contains(r#""isError":true"#));
        assert!(resp3.contains("Session capture failed") || resp3.contains("No window found"));
    }

    #[test]
    fn test_handle_mcp_tool_call_find_template_missing_template() {
        let req = r#"{"jsonrpc":"2.0","id":60,"method":"tools/call","params":{"name":"find_template","arguments":{}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Missing or empty required parameter 'template'"));
    }

    #[test]
    fn test_handle_mcp_tool_call_find_template_invalid_base64() {
        let req = r#"{"jsonrpc":"2.0","id":61,"method":"tools/call","params":{"name":"find_template","arguments":{"template":"data:image/png;base64,invalid!@#$"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid base64 in 'template'"));
    }

    #[test]
    fn test_handle_mcp_record_screen_invalid_output_path_ext() {
        let req = r#"{"jsonrpc":"2.0","id":70,"method":"tools/call","params":{"name":"record_screen","arguments":{"durationSecs":1.0,"outputPath":"output.mp4"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid outputPath"));
    }

    #[test]
    fn test_handle_mcp_capture_screen_client_only_nonexistent_window() {
        let req = r#"{"jsonrpc":"2.0","id":71,"method":"tools/call","params":{"name":"capture_screen","arguments":{"window":"nonexistent_client_only_win","clientOnly":true}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Window capture failed") || resp.contains("No window found"));
    }

    #[test]
    fn test_allowed_output_dirs_fail_closed_on_invalid_dirs() {
        let _guard = crate::mcp::validation::ENV_TEST_LOCK.lock().unwrap();
        // Configure an invalid non-existent directory
        std::env::set_var(
            "RGC_ALLOWED_OUTPUT_DIRS",
            "Z:\\nonexistent_whitelist_path_9999",
        );
        let res = validate_mcp_output_path("capture.png", &["png"], true);
        std::env::remove_var("RGC_ALLOWED_OUTPUT_DIRS");

        assert!(res.is_err());
        let err_msg = res.unwrap_err();
        assert!(err_msg.contains("refusing file write for security"));
    }

    #[test]
    fn test_record_screen_schema_and_duration_validation() {
        let def = crate::mcp::record::get_record_tool_definition();
        let props = def
            .input_schema
            .get("properties")
            .expect("Properties exist");
        assert!(props.get("allowOverwrite").is_some());
        assert!(props.get("excludeWindows").is_some());
        assert!(props.get("allowMissingMask").is_some());
        assert!(props.get("format").is_some());

        // Oversized duration (> 30.0s) should return explicit error
        let req = r#"{"jsonrpc":"2.0","id":72,"method":"tools/call","params":{"name":"record_screen","arguments":{"durationSecs":60.0}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("must be a finite number between 0.1 and 30.0 seconds"));
    }

    #[test]
    fn test_load_untrusted_image_input_rejects_path_traversal() {
        let res1 = load_untrusted_image_input("../secret.png", "diffWith");
        assert!(res1.is_err());
        assert!(res1
            .unwrap_err()
            .contains("Path traversal ('..') is not permitted"));

        let res2 = load_untrusted_image_input("folder/../../etc/passwd", "template");
        assert!(res2.is_err());
        assert!(res2
            .unwrap_err()
            .contains("Path traversal ('..') is not permitted"));

        // Also test JSON-RPC dispatch
        let req = r#"{"jsonrpc":"2.0","id":80,"method":"tools/call","params":{"name":"find_template","arguments":{"template":"../secret.png"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Path traversal ('..') is not permitted"));
    }

    #[test]
    fn test_load_untrusted_image_input_rejects_device_paths() {
        let res1 = load_untrusted_image_input(r"\\.\pipe\test", "template");
        assert!(res1.is_err());
        assert!(res1.unwrap_err().contains("Device paths are not permitted"));

        let res2 = load_untrusted_image_input("//./GLOBALROOT/test", "diffWith");
        assert!(res2.is_err());
        assert!(res2.unwrap_err().contains("Device paths are not permitted"));
    }

    #[test]
    fn test_load_untrusted_image_input_rejects_oversized_base64() {
        // Construct a string that exceeds 32MB cap
        let prefix = "data:image/png;base64,";
        let oversize_len = 32 * 1024 * 1024 + 10;
        let mut huge_str = String::with_capacity(prefix.len() + oversize_len);
        huge_str.push_str(prefix);
        huge_str.extend(std::iter::repeat_n('A', oversize_len));

        let res = load_untrusted_image_input(&huge_str, "template");
        assert!(res.is_err());
        assert!(res
            .unwrap_err()
            .contains("exceeds maximum allowed size (32MB)"));
    }

    #[test]
    fn test_load_untrusted_image_input_heuristic_and_base64() {
        // A long filename containing dots should NOT be treated as base64
        let long_file_path = "this_is_a_very_long_file_name_that_exceeds_one_hundred_characters_in_total_length_and_has_dots_in_it.png";
        let res_path = load_untrusted_image_input(long_file_path, "template");
        assert!(res_path.is_err());
        assert!(res_path.unwrap_err().contains("Failed to open image from"));

        // Valid base64 image decoding
        let img = image::RgbaImage::new(4, 4);
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        let b64 = format!("data:image/png;base64,{}", base64_encode(&buf.into_inner()));
        let loaded =
            load_untrusted_image_input(&b64, "template").expect("valid base64 should decode");
        assert_eq!(loaded.width(), 4);
        assert_eq!(loaded.height(), 4);
    }

    #[test]
    fn test_read_bounded_line_normal_and_exceed_limit() {
        let data = b"hello world\nsecond line\n";
        let mut cursor = std::io::Cursor::new(data);
        let mut buf = String::new();

        let n1 = read_bounded_line(&mut cursor, &mut buf, 64).unwrap();
        assert_eq!(n1, 12);
        assert_eq!(buf, "hello world\n");

        let n2 = read_bounded_line(&mut cursor, &mut buf, 64).unwrap();
        assert_eq!(n2, 12);
        assert_eq!(buf, "second line\n");

        // Exceed limit test
        let mut cursor_big =
            std::io::Cursor::new(b"this line is definitely longer than ten bytes\n");
        let mut buf_big = String::new();
        let err = read_bounded_line(&mut cursor_big, &mut buf_big, 10).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("exceeded maximum allowed length"));
    }

    #[test]
    fn test_read_bounded_line_multibyte_utf8_across_small_buf_boundary() {
        // Multi-byte Chinese UTF-8 characters (3 bytes each) split across a 4-byte BufReader boundary
        let line = "{\"title\":\"测试中文截屏标题\"}\n";
        let mut reader = std::io::BufReader::with_capacity(4, line.as_bytes());
        let mut buf = String::new();

        let n = read_bounded_line(&mut reader, &mut buf, 1024).unwrap();
        assert_eq!(n, line.len());
        assert_eq!(buf, line);
    }

    #[test]
    fn test_find_template_rejects_invalid_region_and_overflowing_bounds() {
        let img = image::RgbaImage::new(4, 4);
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        let b64 = format!("data:image/png;base64,{}", base64_encode(&buf.into_inner()));

        // Invalid region string must error instead of silently falling back to full screen
        let req_bad_roi = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 120,
            "method": "tools/call",
            "params": {
                "name": "find_template",
                "arguments": {
                    "template": b64,
                    "region": "not_a_region"
                }
            }
        });
        let resp_roi = handle_mcp_message(&req_bad_roi.to_string()).unwrap();
        assert!(resp_roi.contains(r#""isError":true"#));
        assert!(resp_roi.contains("Invalid region"));

        // maxMatches > 100 must be rejected
        let req_max = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 121,
            "method": "tools/call",
            "params": {
                "name": "find_template",
                "arguments": {
                    "template": "dummy.png",
                    "maxMatches": 500
                }
            }
        });
        let resp_max = handle_mcp_message(&req_max.to_string()).unwrap();
        assert!(resp_max.contains(r#""isError":true"#));
        assert!(resp_max.contains("Invalid maxMatches"));

        // waitTimeoutMs > 60000 must be rejected
        let req_to = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 122,
            "method": "tools/call",
            "params": {
                "name": "find_template",
                "arguments": {
                    "template": "dummy.png",
                    "waitTimeoutMs": 120000
                }
            }
        });
        let resp_to = handle_mcp_message(&req_to.to_string()).unwrap();
        assert!(resp_to.contains(r#""isError":true"#));
        assert!(resp_to.contains("Invalid waitTimeoutMs"));
    }

    #[test]
    fn test_capture_screen_checked_bounds_and_format_mismatch() {
        // Explicit format conflicting with outputPath extension must fail
        let req_fmt = r#"{"jsonrpc":"2.0","id":130,"method":"tools/call","params":{"name":"capture_screen","arguments":{"format":"png","outputPath":"mismatch.jpg"}}}"#;
        let resp_fmt = handle_mcp_message(req_fmt).unwrap();
        assert!(resp_fmt.contains(r#""isError":true"#));
        assert!(resp_fmt.contains("Invalid format/outputPath combination"));

        // Overflowing diffThreshold (257 must not truncate to 1)
        let req_diff = r#"{"jsonrpc":"2.0","id":131,"method":"tools/call","params":{"name":"capture_screen","arguments":{"diffThreshold":257}}}"#;
        let resp_diff = handle_mcp_message(req_diff).unwrap();
        assert!(resp_diff.contains(r#""isError":true"#));
        assert!(resp_diff.contains("Invalid diffThreshold"));

        // templateMaxMatches > 100
        let req_tpl = r#"{"jsonrpc":"2.0","id":132,"method":"tools/call","params":{"name":"capture_screen","arguments":{"templateMaxMatches":101}}}"#;
        let resp_tpl = handle_mcp_message(req_tpl).unwrap();
        assert!(resp_tpl.contains(r#""isError":true"#));
        assert!(resp_tpl.contains("Invalid templateMaxMatches"));

        // waitTimeoutMs > 60000
        let req_wt = r#"{"jsonrpc":"2.0","id":133,"method":"tools/call","params":{"name":"capture_screen","arguments":{"waitTimeoutMs":99999}}}"#;
        let resp_wt = handle_mcp_message(req_wt).unwrap();
        assert!(resp_wt.contains(r#""isError":true"#));
        assert!(resp_wt.contains("Invalid waitTimeoutMs"));
    }

    #[test]
    fn test_mcp_tools_list_schema_active_window_and_around_cursor() {
        let req = r#"{"jsonrpc":"2.0","id":90,"method":"tools/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");

        assert!(resp.contains("activeWindow"));
        assert!(resp.contains("aroundCursor"));
        assert!(resp.contains("noFallback"));
    }

    #[test]
    fn test_mcp_capture_screen_with_active_window_or_around_cursor() {
        // Invalid aroundCursor type must be rejected explicitly
        let req = r#"{"jsonrpc":"2.0","id":91,"method":"tools/call","params":{"name":"capture_screen","arguments":{"aroundCursor":"not_a_number"}}}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        assert!(resp.contains(r#""isError":true"#));
        assert!(resp.contains("Invalid aroundCursor"));

        // Out-of-range aroundCursor must be rejected explicitly
        let req_range = r#"{"jsonrpc":"2.0","id":92,"method":"tools/call","params":{"name":"capture_screen","arguments":{"aroundCursor":5}}}"#;
        let resp_range = handle_mcp_message(req_range).expect("response expected");
        assert!(resp_range.contains(r#""isError":true"#));
        assert!(resp_range.contains("Invalid aroundCursor"));
    }

    #[test]
    fn test_mcp_phase2_selector_schema_and_structured_error_payloads() {
        let req = r#"{"jsonrpc":"2.0","id":95,"method":"tools/list"}"#;
        let resp = handle_mcp_message(req).expect("response expected");
        for prop in [
            "hwnd",
            "pid",
            "process",
            "exact",
            "requireUnique",
            "includeNoise",
            "captureTimeoutMs",
            "pngCompression",
        ] {
            assert!(resp.contains(prop), "tools/list missing property '{prop}'");
        }

        // Orphaned requireUnique without selector returns error
        let req_bad = r#"{"jsonrpc":"2.0","id":96,"method":"tools/call","params":{"name":"capture_screen","arguments":{"requireUnique":true}}}"#;
        let resp_bad = handle_mcp_message(req_bad).expect("response expected");
        assert!(resp_bad.contains(r#""isError":true"#));

        // Structured error JSON emitted when ApiError.details is present (AmbiguousWindowMatch / WindowMinimized)
        let ambig_res = crate::mcp::tools::capture_error_to_tool_result(
            "Window capture failed",
            crate::capture::CaptureError::AmbiguousWindowMatch {
                query: "Code".to_string(),
                candidates: vec![crate::capture::WindowInfo {
                    id: 0x000B_0CAC,
                    hwnd: crate::capture::format_hwnd(0x000B_0CAC),
                    pid: 4242,
                    title: "Code - A".to_string(),
                    app_name: "Code".to_string(),
                    x: 0,
                    y: 0,
                    width: 1200,
                    height: 800,
                    is_minimized: false,
                    is_maximized: false,
                    is_focused: true,
                    state: crate::capture::WindowState::Normal,
                }],
            },
        );
        assert!(ambig_res.is_error);
        let ToolContent::Text { text } = &ambig_res.content[0] else {
            panic!("expected text tool content");
        };
        let parsed: serde_json::Value = serde_json::from_str(text).expect("must be JSON ApiError");
        assert_eq!(parsed["errorCode"], "AMBIGUOUS_WINDOW_MATCH");
        assert_eq!(parsed["exitCode"], 13);
        assert_eq!(parsed["details"]["candidates"][0]["pid"], 4242);

        let min_res = crate::mcp::tools::capture_error_to_tool_result(
            "Window capture failed",
            crate::capture::CaptureError::WindowMinimized(1234, "Hidden".to_string()),
        );
        assert!(min_res.is_error);
        let ToolContent::Text { text: min_text } = &min_res.content[0] else {
            panic!("expected text tool content");
        };
        let min_parsed: serde_json::Value =
            serde_json::from_str(min_text).expect("must be JSON ApiError");
        assert_eq!(min_parsed["errorCode"], "WINDOW_MINIMIZED");
        assert_eq!(min_parsed["exitCode"], 15);
        assert_eq!(min_parsed["details"]["state"], "minimized");
    }
}
