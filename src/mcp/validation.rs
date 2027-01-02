#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::str::FromStr;

use image::DynamicImage;

use crate::capture::{
    self, WindowSelector, DEFAULT_CAPTURE_TIMEOUT_MS, MAX_CAPTURE_TIMEOUT_MS,
    MIN_CAPTURE_TIMEOUT_MS,
};
use crate::cli::{MaskEffect, MaskRegion, MaskWindow, PngCompression, Region};
use crate::config::{get_active_config, PrivacyPolicy};
use crate::mcp::base64::base64_decode;

/// Reject Windows device namespaces (`\\.\`, `//./`), extended-length prefixes (`\\?\`, `//?/`),
/// UNC network paths (`\\server\...`, `//server/...`), Windows Alternate Data Streams (`foo.png:ads`),
/// and drive-relative paths (`C:foo.png` without root separator).
pub fn reject_unsafe_windows_path(trimmed: &str, label: &str) -> Result<(), String> {
    let bytes = trimmed.as_bytes();
    let is_sep = |b: u8| b == b'\\' || b == b'/';

    if bytes.len() >= 2 && is_sep(bytes[0]) && is_sep(bytes[1]) {
        if bytes.len() >= 4 && bytes[2] == b'.' && is_sep(bytes[3]) {
            return Err(format!(
                "Device paths are not permitted in '{label}': '{trimmed}'"
            ));
        }
        if bytes.len() >= 4 && bytes[2] == b'?' && is_sep(bytes[3]) {
            return Err(format!(
                "Extended device paths are not permitted in '{label}': '{trimmed}'"
            ));
        }
        return Err(format!(
            "UNC network paths are not permitted in '{label}': '{trimmed}'"
        ));
    }

    // Check colons: only allow a single drive prefix `X:\` or `X:/` at index 1.
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' {
            let is_valid_drive_prefix = idx == 1
                && bytes[0].is_ascii_alphabetic()
                && bytes.get(2).is_some_and(|&next| is_sep(next));
            if !is_valid_drive_prefix {
                return Err(format!(
                    "Drive-relative paths and alternate data streams (':') are not permitted in '{label}': '{trimmed}'"
                ));
            }
        }
    }

    Ok(())
}

/// Collect configured allowed directories.
///
/// When `RGC_ALLOWED_OUTPUT_DIRS` is set and non-empty in the environment, it takes precedence
/// so an untrusted CWD `rgc.toml` cannot widen environment-enforced directory restrictions.
fn get_configured_allowed_dirs() -> Vec<String> {
    if let Ok(allowed_dirs_var) = std::env::var("RGC_ALLOWED_OUTPUT_DIRS") {
        let env_dirs: Vec<String> = allowed_dirs_var
            .split([',', ';'])
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect();
        if !env_dirs.is_empty() {
            return env_dirs;
        }
    }
    let active_cfg = get_active_config();
    active_cfg.security.allowed_output_dirs.clone()
}

/// Enforce configured `security.allowed_output_dirs` / `RGC_ALLOWED_OUTPUT_DIRS` for any
/// filesystem output destination (shared by CLI, `--record`, `--watch`, `--stdio`, and MCP).
///
/// Returns `Ok(())` immediately if no allowed directories are configured.
pub fn enforce_allowed_output_path(path: &Path) -> Result<(), String> {
    let configured_allowed = get_configured_allowed_dirs();
    if configured_allowed.is_empty() {
        return Ok(());
    }
    let abs_path = to_absolute_path(path)?;
    let resolved_target = resolve_canonical_target_path(&abs_path)?;
    verify_within_allowed_dirs(
        &resolved_target,
        &configured_allowed,
        &format!("Target output path '{}'", path.display()),
        "file write",
    )
}

/// Build strict reader limits protecting against image decompression bombs (16384x16384, 256MB).
fn bounded_image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits
}

/// Safely open and decode an image file with decompression-bomb limits (16384x16384, 256MB).
pub fn load_bounded_image_file(path: &Path) -> Result<DynamicImage, String> {
    let mut reader = image::ImageReader::open(path)
        .map_err(|e| format!("Failed to open image from '{}': {e}", path.display()))?;
    reader.limits(bounded_image_limits());
    let img = reader
        .decode()
        .map_err(|e| format!("Failed to decode image from '{}': {e}", path.display()))?;

    if img.width() > 16384 || img.height() > 16384 {
        return Err(format!(
            "Image dimensions ({}x{}) exceed maximum allowed size (16384x16384)",
            img.width(),
            img.height()
        ));
    }

    Ok(img)
}

/// Resolve a potentially non-existent target path to a canonicalized path by canonicalizing
/// its nearest existing ancestor directory and re-attaching trailing components.
fn resolve_canonical_target_path(abs_path: &Path) -> Result<PathBuf, String> {
    let mut existing_ancestor = abs_path;
    let mut trailing: Vec<&std::ffi::OsStr> = Vec::new();

    while std::fs::symlink_metadata(existing_ancestor).is_err() {
        let name = existing_ancestor.file_name().ok_or_else(|| {
            format!(
                "Cannot resolve existing ancestor directory for path '{}'",
                abs_path.display()
            )
        })?;
        trailing.push(name);
        existing_ancestor = existing_ancestor.parent().ok_or_else(|| {
            format!(
                "Cannot resolve existing ancestor directory for path '{}'",
                abs_path.display()
            )
        })?;
    }

    let mut canonical = existing_ancestor.canonicalize().map_err(|e| {
        format!(
            "Failed to canonicalize ancestor directory '{}': {e}",
            existing_ancestor.display()
        )
    })?;

    for comp in trailing.into_iter().rev() {
        canonical.push(comp);
    }

    Ok(canonical)
}

fn check_basic_path_safety<'a>(trimmed: &'a str, param_name: &str) -> Result<&'a Path, String> {
    if trimmed.contains('\0') {
        return Err(format!(
            "Path in '{param_name}' contains illegal null bytes"
        ));
    }

    reject_unsafe_windows_path(trimmed, param_name)?;

    let p = Path::new(trimmed);
    for comp in p.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(format!(
                "Path traversal ('..') is not permitted in '{param_name}': '{trimmed}'"
            ));
        }
    }

    Ok(p)
}

fn to_absolute_path(p: &Path) -> Result<PathBuf, String> {
    if p.is_relative() {
        Ok(std::env::current_dir()
            .map_err(|e| format!("Failed to resolve current working directory: {e}"))?
            .join(p))
    } else {
        Ok(p.to_path_buf())
    }
}

fn verify_within_allowed_dirs(
    resolved_target: &Path,
    configured_allowed: &[String],
    subject: &str,
    action_desc: &str,
) -> Result<(), String> {
    let allowed_dirs: Vec<PathBuf> = configured_allowed
        .iter()
        .map(PathBuf::from)
        .filter_map(|pb| pb.canonicalize().ok())
        .collect();

    if allowed_dirs.is_empty() {
        return Err(format!(
            "Allowed directories configured ({configured_allowed:?}) but none are valid or accessible; refusing {action_desc} for security."
        ));
    }

    if !allowed_dirs
        .iter()
        .any(|allowed| resolved_target.starts_with(allowed))
    {
        return Err(format!(
            "{subject} is outside allowed directories: {configured_allowed:?}"
        ));
    }

    Ok(())
}

/// Validate an untrusted MCP output file path against extension, traversal, symlink,
/// allowed directory whitelist, and overwrite policies.
pub fn validate_mcp_output_path(
    path_str: &str,
    allowed_extensions: &[&str],
    allow_overwrite: bool,
) -> Result<PathBuf, String> {
    let trimmed = path_str.trim();
    if trimmed.is_empty() {
        return Err("Output path cannot be empty".to_string());
    }

    let p = check_basic_path_safety(trimmed, "outputPath")?;

    // Extension check
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if !allowed_extensions
        .iter()
        .any(|&allowed| allowed.eq_ignore_ascii_case(&ext))
    {
        return Err(format!(
            "Invalid file extension '.{ext}'. Allowed extensions: {}",
            allowed_extensions.join(", ")
        ));
    }

    let abs_path = to_absolute_path(p)?;

    let check_target_write_policy = |candidate: &Path| -> Result<(), String> {
        if let Ok(meta) = std::fs::symlink_metadata(candidate) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Refusing to write to symbolic link target '{trimmed}'"
                ));
            }
            if !allow_overwrite {
                return Err(format!(
                    "Target file already exists: '{}'. Set allowOverwrite=true to permit overwriting.",
                    p.display()
                ));
            }
        }
        Ok(())
    };

    // Refuse overwriting or traversing through a symlink at the target path itself
    check_target_write_policy(&abs_path)?;
    if !allow_overwrite && p.exists() {
        return Err(format!(
            "Target file already exists: '{}'. Set allowOverwrite=true to permit overwriting.",
            p.display()
        ));
    }

    // Always resolve/canonicalize the nearest existing ancestor to neutralize parent symlink escapes
    let resolved_target = resolve_canonical_target_path(&abs_path)?;

    // Re-check symlink and overwrite constraints on the canonicalized target path
    check_target_write_policy(&resolved_target)?;

    // Allowed directories check (from active config and RGC_ALLOWED_OUTPUT_DIRS environment variable)
    let configured_allowed = get_configured_allowed_dirs();
    if !configured_allowed.is_empty() {
        verify_within_allowed_dirs(
            &resolved_target,
            &configured_allowed,
            &format!("Target outputPath '{trimmed}'"),
            "file write",
        )?;
    }

    Ok(resolved_target)
}

/// Validate and safely load an untrusted image input from a base64 string or filesystem path.
///
/// Security constraints:
/// - Base64 strings are capped at 32MB to prevent memory exhaustion DoS.
/// - File paths are strictly forbidden from path traversal (`..`) and Windows device namespaces (`\\.\`, `//./`).
/// - Decoded images are strictly protected against decompression bombs using reader limits
///   (max width/height 16384, max allocation 256MB).
pub fn load_untrusted_image_input(
    input_str: &str,
    param_name: &str,
) -> Result<DynamicImage, String> {
    let trimmed = input_str.trim();
    if trimmed.is_empty() {
        return Err(format!("Parameter '{param_name}' cannot be empty"));
    }

    let limits = bounded_image_limits();

    let looks_like_raw_base64 = !trimmed.contains('\\')
        && !trimmed.contains('.')
        && !trimmed.contains(':')
        && trimmed.len() >= 32
        && !Path::new(trimmed).exists()
        && trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'\n' | b'\r' | b' ')
        });
    let is_base64 = trimmed.starts_with("data:image/") || looks_like_raw_base64;

    let img = if is_base64 {
        let raw_b64 = if let Some((_, rest)) = trimmed.split_once(";base64,") {
            rest.trim()
        } else {
            trimmed
        };

        if raw_b64.len() > 32 * 1024 * 1024 {
            return Err(format!(
                "Base64 image payload in '{param_name}' exceeds maximum allowed size (32MB)"
            ));
        }

        let bytes =
            base64_decode(raw_b64).map_err(|e| format!("Invalid base64 in '{param_name}': {e}"))?;

        let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes));
        reader.limits(limits);
        let reader = reader
            .with_guessed_format()
            .map_err(|e| format!("Failed to guess image format in '{param_name}': {e}"))?;
        reader
            .decode()
            .map_err(|e| format!("Failed to decode image from memory in '{param_name}': {e}"))?
    } else {
        let p = check_basic_path_safety(trimmed, param_name)?;
        let abs_path = to_absolute_path(p)?;

        let reject_read_symlink = |candidate: &Path| -> Result<(), String> {
            if let Ok(meta) = std::fs::symlink_metadata(candidate) {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "Refusing to read symbolic link target '{trimmed}' in '{param_name}'"
                    ));
                }
            }
            Ok(())
        };

        // Always reject symlinks on raw and canonicalized paths regardless of allowlist configuration.
        reject_read_symlink(&abs_path)?;

        let configured_allowed = get_configured_allowed_dirs();
        let read_path = if !configured_allowed.is_empty() {
            let resolved_target = resolve_canonical_target_path(&abs_path).map_err(|_| {
                format!(
                    "Target path '{trimmed}' in '{param_name}' cannot be resolved within allowed directories: {configured_allowed:?}"
                )
            })?;

            reject_read_symlink(&resolved_target)?;
            verify_within_allowed_dirs(
                &resolved_target,
                &configured_allowed,
                &format!("Target path '{trimmed}' in '{param_name}'"),
                &format!("file read in '{param_name}'"),
            )?;

            resolved_target
        } else {
            if let Ok(resolved_target) = resolve_canonical_target_path(&abs_path) {
                reject_read_symlink(&resolved_target)?;
                resolved_target
            } else {
                abs_path
            }
        };

        let mut reader = image::ImageReader::open(&read_path)
            .map_err(|e| format!("Failed to open image from '{trimmed}' in '{param_name}': {e}"))?;
        reader.limits(limits);
        reader.decode().map_err(|e| {
            format!("Failed to decode image from '{trimmed}' in '{param_name}': {e}")
        })?
    };

    if img.width() > 16384 || img.height() > 16384 {
        return Err(format!(
            "Image dimensions ({}x{}) in '{param_name}' exceed maximum allowed size (16384x16384)",
            img.width(),
            img.height()
        ));
    }

    Ok(img)
}

/// Strictly parse an optional `u32` parameter within `[min, max]`, rejecting non-integers,
/// negative numbers, and out-of-range values without lossy `as` truncation.
pub fn parse_optional_u32_range(
    arguments: &serde_json::Value,
    key: &str,
    min: u32,
    max: u32,
) -> Result<Option<u32>, String> {
    let Some(val) = arguments.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let raw = val.as_u64().ok_or_else(|| {
        format!("Invalid {key}: must be an integer between {min} and {max} (got {val})")
    })?;
    let parsed = u32::try_from(raw)
        .ok()
        .filter(|&v| v >= min && v <= max)
        .ok_or_else(|| format!("Invalid {key}: must be between {min} and {max} (got {raw})"))?;
    Ok(Some(parsed))
}

/// Strictly parse an optional `u8` parameter within `[min, max]`, rejecting non-integers,
/// negative numbers, and out-of-range values without lossy `as` truncation.
pub fn parse_optional_u8_range(
    arguments: &serde_json::Value,
    key: &str,
    min: u8,
    max: u8,
) -> Result<Option<u8>, String> {
    let Some(val) = arguments.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let raw = val.as_u64().ok_or_else(|| {
        format!("Invalid {key}: must be an integer between {min} and {max} (got {val})")
    })?;
    let parsed = u8::try_from(raw)
        .ok()
        .filter(|&v| v >= min && v <= max)
        .ok_or_else(|| format!("Invalid {key}: must be between {min} and {max} (got {raw})"))?;
    Ok(Some(parsed))
}

/// Parse an optional `hwnd` parameter from MCP JSON arguments (accepts 64-bit unsigned/signed
/// integer, decimal string, or `0x`-prefixed hexadecimal HWND string).
pub fn parse_mcp_hwnd(arguments: &serde_json::Value) -> Result<Option<u64>, String> {
    let Some(val) = arguments.get("hwnd") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    if let Some(n) = val.as_u64() {
        return Ok(Some(n));
    }
    if let Some(n) = val.as_i64() {
        return Ok(Some(n as u64));
    }
    if let Some(s) = val.as_str() {
        return capture::parse_hwnd_arg(s).map(Some);
    }
    Err(format!(
        "Invalid 'hwnd' parameter '{val}': expected integer or hex/decimal string (e.g. '0x000B0CAC')"
    ))
}

/// Parse optional `captureTimeoutMs` from MCP JSON arguments (range `100..=60000`, default `3000`).
pub fn parse_mcp_capture_timeout_ms(arguments: &serde_json::Value) -> Result<u64, String> {
    let Some(val) = arguments.get("captureTimeoutMs") else {
        return Ok(DEFAULT_CAPTURE_TIMEOUT_MS);
    };
    if val.is_null() {
        return Ok(DEFAULT_CAPTURE_TIMEOUT_MS);
    }
    let raw = val.as_u64().ok_or_else(|| {
        format!(
            "Invalid captureTimeoutMs: must be an integer between {MIN_CAPTURE_TIMEOUT_MS} and {MAX_CAPTURE_TIMEOUT_MS} (got {val})"
        )
    })?;
    if !(MIN_CAPTURE_TIMEOUT_MS..=MAX_CAPTURE_TIMEOUT_MS).contains(&raw) {
        return Err(format!(
            "Invalid captureTimeoutMs: must be between {MIN_CAPTURE_TIMEOUT_MS} and {MAX_CAPTURE_TIMEOUT_MS} (got {raw})"
        ));
    }
    Ok(raw)
}

/// Parse optional `pngCompression` from MCP JSON arguments (`fast` | `balanced` | `best`, default `fast`).
pub fn parse_mcp_png_compression(arguments: &serde_json::Value) -> Result<PngCompression, String> {
    let Some(val) = arguments.get("pngCompression") else {
        return Ok(PngCompression::Fast);
    };
    if val.is_null() {
        return Ok(PngCompression::Fast);
    }
    let s = val.as_str().ok_or_else(|| {
        format!("Invalid pngCompression '{val}': expected 'fast', 'balanced', or 'best'")
    })?;
    PngCompression::from_str(s)
}

/// Parse deterministic window selector fields (`window`, `hwnd`, `pid`, `process`, `className`,
/// `exact`, `requireUnique`, `includeNoise`) from MCP JSON arguments.
///
/// Returns `Ok(Some(WindowSelector))` when at least one targeting criterion was specified,
/// `Ok(None)` when none were specified, or `Err(...)` on invalid types or orphaned modifier flags.
pub fn parse_mcp_window_selector(
    arguments: &serde_json::Value,
) -> Result<Option<WindowSelector>, String> {
    let query = match arguments.get("window") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some(s) => Some(s.to_string()),
            None => {
                return Err(
                    "Invalid 'window' parameter: expected a string window ID, hex HWND, or title"
                        .to_string(),
                );
            }
        },
    };

    let hwnd = parse_mcp_hwnd(arguments)?;
    let pid = parse_optional_u32_range(arguments, "pid", 1, u32::MAX)?;

    let process = match arguments.get("process") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(_) => {
                return Err("Invalid 'process' parameter: must be a non-empty string".to_string());
            }
            None => {
                return Err(
                    "Invalid 'process' parameter: expected a process name string".to_string(),
                );
            }
        },
    };

    let class_name = match arguments.get("className") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_str() {
            Some(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(_) => {
                return Err("Invalid 'className' parameter: must be a non-empty string".to_string());
            }
            None => {
                return Err(
                    "Invalid 'className' parameter: expected a window class name string"
                        .to_string(),
                );
            }
        },
    };

    let exact = arguments
        .get("exact")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let require_unique = arguments
        .get("requireUnique")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let include_noise = arguments
        .get("includeNoise")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let has_selector = query.is_some()
        || hwnd.is_some()
        || pid.is_some()
        || process.is_some()
        || class_name.is_some();
    if !has_selector {
        if exact || require_unique {
            return Err(
                "'exact' and 'requireUnique' require at least one window selector ('window', 'hwnd', 'pid', 'process', or 'className')"
                    .to_string(),
            );
        }
        return Ok(None);
    }

    Ok(Some(WindowSelector {
        query,
        hwnd,
        pid,
        process,
        class_name,
        exact,
        require_unique,
        include_noise,
    }))
}

/// Parse privacy redaction parameters (`redactions`, `maskWindows`, `excludeWindows`,
/// `allowMissingMask`) from MCP tool arguments and merge with active configuration policy.
pub fn parse_mcp_privacy_policy(arguments: &serde_json::Value) -> Result<PrivacyPolicy, String> {
    let mut manual_masks = Vec::new();
    if let Some(redacts_val) = arguments.get("redactions") {
        if !redacts_val.is_null() {
            let arr = redacts_val.as_array().ok_or_else(|| {
                "Invalid 'redactions' parameter: expected an array of mask strings or objects"
                    .to_string()
            })?;
            for item in arr {
                if let Some(s) = item.as_str() {
                    let mr = s
                        .parse::<MaskRegion>()
                        .map_err(|e| format!("Invalid redaction '{s}': {e}"))?;
                    manual_masks.push(mr);
                } else if let Some(obj) = item.as_object() {
                    let reg_str = obj.get("region").and_then(|v| v.as_str()).ok_or_else(|| {
                        "Invalid redaction object: missing 'region' field".to_string()
                    })?;
                    let effect = if let Some(eff_val) = obj.get("effect") {
                        if eff_val.is_null() {
                            MaskEffect::Transparent
                        } else {
                            let eff_str = eff_val.as_str().ok_or_else(|| {
                                format!("Invalid redaction effect '{eff_val}': expected string")
                            })?;
                            eff_str
                                .parse::<MaskEffect>()
                                .map_err(|e| format!("Invalid redaction effect '{eff_str}': {e}"))?
                        }
                    } else {
                        MaskEffect::Transparent
                    };
                    let region = Region::from_str(reg_str)
                        .map_err(|e| format!("Invalid redaction region '{reg_str}': {e}"))?;
                    manual_masks.push(MaskRegion { region, effect });
                } else {
                    return Err(format!(
                        "Invalid redaction entry '{item}': expected string or object"
                    ));
                }
            }
        }
    }

    let mut window_masks = Vec::new();
    if let Some(win_masks_val) = arguments.get("maskWindows") {
        if !win_masks_val.is_null() {
            let arr = win_masks_val.as_array().ok_or_else(|| {
                "Invalid 'maskWindows' parameter: expected an array of window selectors or objects"
                    .to_string()
            })?;
            for item in arr {
                if let Some(s) = item.as_str() {
                    let mw = s
                        .parse::<MaskWindow>()
                        .map_err(|e| format!("Invalid maskWindows entry '{s}': {e}"))?;
                    window_masks.push(mw);
                } else if let Some(obj) = item.as_object() {
                    let win_str = obj
                        .get("window")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            "Invalid maskWindows object: missing or empty 'window' field"
                                .to_string()
                        })?;
                    let effect = if let Some(eff_val) = obj.get("effect") {
                        if eff_val.is_null() {
                            MaskEffect::Transparent
                        } else {
                            let eff_str = eff_val.as_str().ok_or_else(|| {
                                format!("Invalid maskWindows effect '{eff_val}': expected string")
                            })?;
                            eff_str.parse::<MaskEffect>().map_err(|e| {
                                format!("Invalid maskWindows effect '{eff_str}': {e}")
                            })?
                        }
                    } else {
                        MaskEffect::Transparent
                    };
                    window_masks.push(MaskWindow {
                        query: win_str.to_string(),
                        effect,
                    });
                } else {
                    return Err(format!(
                        "Invalid maskWindows entry '{item}': expected string or object"
                    ));
                }
            }
        }
    }

    let mut exclude_windows = Vec::new();
    if let Some(excl_val) = arguments.get("excludeWindows") {
        if !excl_val.is_null() {
            let arr = excl_val.as_array().ok_or_else(|| {
                "Invalid 'excludeWindows' parameter: expected an array of non-empty strings"
                    .to_string()
            })?;
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!("Invalid excludeWindows entry '{item}': expected non-empty string")
                    })?;
                exclude_windows.push(s.to_string());
            }
        }
    }

    let request_allow_missing = arguments.get("allowMissingMask").and_then(|v| v.as_bool());
    let cfg = get_active_config();
    Ok(PrivacyPolicy::from_config_and_request(
        &cfg.privacy,
        &window_masks,
        &exclude_windows,
        &manual_masks,
        request_allow_missing,
    ))
}

/// Extract an optional boolean parameter from MCP tool arguments with a default value.
#[inline]
pub fn parse_bool_arg(arguments: &serde_json::Value, key: &str, default: bool) -> bool {
    arguments
        .get(key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

/// Parse an optional `scale` downscale factor in `[0.01, 1.0]`.
pub fn parse_mcp_scale(arguments: &serde_json::Value) -> Result<Option<f64>, String> {
    match arguments.get("scale") {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => match v.as_f64() {
            Some(s) if s.is_finite() && (0.01..=1.0).contains(&s) => Ok(Some(s)),
            _ => Err(format!(
                "Invalid scale '{v}': expected a positive number between 0.01 and 1.0"
            )),
        },
    }
}

/// Parse an optional static image format (`png`, `jpeg`/`jpg`, `webp`).
pub fn parse_mcp_image_format(
    arguments: &serde_json::Value,
) -> Result<Option<crate::cli::ImageFormat>, String> {
    match arguments.get("format") {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => match v.as_str() {
            Some("png") => Ok(Some(crate::cli::ImageFormat::Png)),
            Some("jpeg") | Some("jpg") => Ok(Some(crate::cli::ImageFormat::Jpeg)),
            Some("webp") => Ok(Some(crate::cli::ImageFormat::Webp)),
            _ => Err(format!(
                "Invalid format '{v}': expected 'png', 'jpeg', or 'webp'"
            )),
        },
    }
}

/// Parse and validate an optional `outputPath` argument against allowed extensions and overwrite policy.
pub fn parse_mcp_output_path(
    arguments: &serde_json::Value,
    allowed_extensions: &[&str],
    allow_overwrite: bool,
) -> Result<Option<PathBuf>, String> {
    match arguments.get("outputPath") {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => match v.as_str() {
            Some(s) => validate_mcp_output_path(s, allowed_extensions, allow_overwrite)
                .map(Some)
                .map_err(|e| format!("Invalid outputPath: {e}")),
            None => Err(format!(
                "Invalid outputPath '{v}': expected a string file path"
            )),
        },
    }
}

/// Parse an optional `monitor` index argument (accepts non-negative integer or numeric string).
pub fn parse_mcp_monitor(arguments: &serde_json::Value) -> Result<Option<usize>, String> {
    match arguments.get("monitor") {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => {
            if let Some(raw) = v.as_u64() {
                usize::try_from(raw)
                    .map(Some)
                    .map_err(|_| format!("Invalid monitor index '{raw}': exceeds range"))
            } else if let Some(s) = v.as_str() {
                s.trim().parse::<usize>().map(Some).map_err(|_| {
                    format!("Invalid monitor index '{s}': expected a non-negative integer")
                })
            } else {
                Err(format!(
                    "Invalid monitor argument '{v}': expected integer index"
                ))
            }
        }
    }
}

/// Resolve an MCP [`capture::CaptureTarget`] from common target arguments.
pub fn parse_mcp_capture_target(
    arguments: &serde_json::Value,
    coords: crate::cli::CoordMode,
    allow_all_monitors: bool,
    allow_active_window: bool,
    allow_client_only: bool,
    reject_conflicts: bool,
) -> Result<crate::capture::CaptureTarget, String> {
    let monitor = parse_mcp_monitor(arguments)?;
    let window_selector = parse_mcp_window_selector(arguments)?;
    let all_monitors = allow_all_monitors && parse_bool_arg(arguments, "allMonitors", false);
    let active_window = allow_active_window && parse_bool_arg(arguments, "activeWindow", false);
    let client_only = allow_client_only && parse_bool_arg(arguments, "clientOnly", false);
    let no_fallback = parse_bool_arg(arguments, "noFallback", false);
    let restore = parse_bool_arg(arguments, "restore", false);
    let capture_timeout_ms = parse_mcp_capture_timeout_ms(arguments)?;

    if reject_conflicts {
        let target_count = usize::from(all_monitors)
            + usize::from(active_window)
            + usize::from(monitor.is_some())
            + usize::from(window_selector.is_some());
        if target_count > 1 {
            return Err(
                "Conflicting recording targets: specify at most one of 'allMonitors', 'monitor', or a window selector ('window'/'hwnd'/'pid'/'process'/'className')."
                    .to_string(),
            );
        }
    }

    let win_opts = crate::capture::WindowCaptureOptions {
        client_only,
        coords,
        no_fallback,
        capture_timeout_ms,
        use_window_cache: true,
        restore,
    };

    Ok(if active_window {
        crate::capture::CaptureTarget::ActiveWindow { options: win_opts }
    } else if all_monitors {
        crate::capture::CaptureTarget::AllMonitors
    } else if let Some(selector) = window_selector {
        crate::capture::CaptureTarget::Window {
            selector,
            options: win_opts,
        }
    } else {
        crate::capture::CaptureTarget::Monitor { index: monitor }
    })
}

pub type SchemaProps = serde_json::Map<String, serde_json::Value>;

pub fn schema_prop(ty: &str, description: &str) -> serde_json::Value {
    let mut obj = serde_json::Map::with_capacity(2);
    obj.insert(
        "type".to_string(),
        serde_json::Value::String(ty.to_string()),
    );
    obj.insert(
        "description".to_string(),
        serde_json::Value::String(description.to_string()),
    );
    serde_json::Value::Object(obj)
}

pub fn schema_int_range(
    description: &str,
    min: Option<i64>,
    max: Option<i64>,
    default: Option<i64>,
) -> serde_json::Value {
    let mut obj = serde_json::Map::with_capacity(5);
    obj.insert(
        "type".to_string(),
        serde_json::Value::String("integer".to_string()),
    );
    obj.insert(
        "description".to_string(),
        serde_json::Value::String(description.to_string()),
    );
    if let Some(v) = min {
        obj.insert("minimum".to_string(), serde_json::json!(v));
    }
    if let Some(v) = max {
        obj.insert("maximum".to_string(), serde_json::json!(v));
    }
    if let Some(v) = default {
        obj.insert("default".to_string(), serde_json::json!(v));
    }
    serde_json::Value::Object(obj)
}

pub fn schema_num_range(
    description: &str,
    min: Option<f64>,
    max: Option<f64>,
    default: Option<f64>,
) -> serde_json::Value {
    let mut obj = serde_json::Map::with_capacity(5);
    obj.insert(
        "type".to_string(),
        serde_json::Value::String("number".to_string()),
    );
    obj.insert(
        "description".to_string(),
        serde_json::Value::String(description.to_string()),
    );
    if let Some(v) = min {
        obj.insert("minimum".to_string(), serde_json::json!(v));
    }
    if let Some(v) = max {
        obj.insert("maximum".to_string(), serde_json::json!(v));
    }
    if let Some(v) = default {
        obj.insert("default".to_string(), serde_json::json!(v));
    }
    serde_json::Value::Object(obj)
}

pub fn schema_string_or_string_array(description: &str) -> serde_json::Value {
    serde_json::json!({
        "description": description,
        "oneOf": [
            { "type": "string" },
            { "type": "array", "items": { "type": "string" } }
        ]
    })
}

pub fn schema_enum(values: &[&str], description: &str) -> serde_json::Value {
    let mut obj = serde_json::Map::with_capacity(3);
    obj.insert(
        "type".to_string(),
        serde_json::Value::String("string".to_string()),
    );
    obj.insert(
        "enum".to_string(),
        serde_json::Value::Array(
            values
                .iter()
                .map(|v| serde_json::Value::String((*v).to_string()))
                .collect(),
        ),
    );
    obj.insert(
        "description".to_string(),
        serde_json::Value::String(description.to_string()),
    );
    serde_json::Value::Object(obj)
}

pub fn schema_string_array(description: &str) -> serde_json::Value {
    let mut items = serde_json::Map::with_capacity(1);
    items.insert(
        "type".to_string(),
        serde_json::Value::String("string".to_string()),
    );
    let mut obj = serde_json::Map::with_capacity(3);
    obj.insert(
        "type".to_string(),
        serde_json::Value::String("array".to_string()),
    );
    obj.insert("items".to_string(), serde_json::Value::Object(items));
    obj.insert(
        "description".to_string(),
        serde_json::Value::String(description.to_string()),
    );
    serde_json::Value::Object(obj)
}

pub fn build_object_schema(props: SchemaProps, required: &[&str]) -> serde_json::Value {
    let mut root = serde_json::Map::with_capacity(4);
    root.insert(
        "type".to_string(),
        serde_json::Value::String("object".to_string()),
    );
    root.insert("properties".to_string(), serde_json::Value::Object(props));
    if !required.is_empty() {
        root.insert(
            "required".to_string(),
            serde_json::Value::Array(
                required
                    .iter()
                    .map(|r| serde_json::Value::String((*r).to_string()))
                    .collect(),
            ),
        );
    }
    root.insert(
        "additionalProperties".to_string(),
        serde_json::Value::Bool(false),
    );
    serde_json::Value::Object(root)
}

pub fn insert_window_selector_props(props: &mut SchemaProps) {
    props.insert(
        "monitor".to_string(),
        schema_int_range(
            "0-indexed display index from list_monitors. Defaults to the primary display.",
            Some(0),
            None,
            None,
        ),
    );
    props.insert(
        "window".to_string(),
        schema_prop(
            "string",
            "Window title/app substring, numeric window ID (e.g. '1234'), or 0x-prefixed hex HWND (e.g. '0x000B0CAC').",
        ),
    );
    props.insert(
        "hwnd".to_string(),
        serde_json::json!({
            "description": "Explicit native window handle / ID as a positive integer or decimal/0x-prefixed hex string (e.g. '0x000B0CAC').",
            "oneOf": [
                { "type": "integer", "minimum": 1 },
                { "type": "string" }
            ]
        }),
    );
    props.insert(
        "pid".to_string(),
        schema_int_range(
            "Owning process ID (PID) filter for window targeting.",
            Some(1),
            None,
            None,
        ),
    );
    props.insert(
        "process".to_string(),
        schema_prop(
            "string",
            "Process or application name filter (case-insensitive; '.exe' suffix optional).",
        ),
    );
    props.insert(
        "className".to_string(),
        schema_prop(
            "string",
            "Windows Win32 class name filter (case-insensitive, e.g. 'Notepad').",
        ),
    );
    props.insert(
        "exact".to_string(),
        schema_prop(
            "boolean",
            "Require exact case-insensitive matching on window title, process, and className (default: false).",
        ),
    );
    props.insert(
        "requireUnique".to_string(),
        schema_prop(
            "boolean",
            "Fail with structured AMBIGUOUS_WINDOW_MATCH JSON listing candidates when multiple windows match (default: false).",
        ),
    );
    props.insert(
        "includeNoise".to_string(),
        schema_prop(
            "boolean",
            "Include OS/shell utility windows (IME, Program Manager, <=1x1) during title/process matching (default: false).",
        ),
    );
    props.insert(
        "noFallback".to_string(),
        schema_prop(
            "boolean",
            "Fail fast instead of falling back to monitor-region cropping if direct window capture fails (default: false).",
        ),
    );
    props.insert(
        "restore".to_string(),
        schema_prop(
            "boolean",
            "Windows only: restore a minimized target window before capture; mutates window state when true (default: false).",
        ),
    );
    props.insert(
        "captureTimeoutMs".to_string(),
        schema_int_range(
            "Per-window capture timeout in milliseconds before returning CAPTURE_TIMEOUT.",
            Some(100),
            Some(60000),
            Some(3000),
        ),
    );
}

pub fn insert_target_flag_props(
    props: &mut SchemaProps,
    all_monitors: bool,
    active_window: bool,
    client_only: bool,
) {
    if active_window {
        props.insert(
            "activeWindow".to_string(),
            schema_prop(
                "boolean",
                "Optional flag to automatically capture the currently active/focused desktop window.",
            ),
        );
    }
    if client_only {
        props.insert(
            "clientOnly".to_string(),
            schema_prop(
                "boolean",
                "Optional flag when capturing a window or activeWindow to trim outer drop shadows and titlebars.",
            ),
        );
    }
    if all_monitors {
        props.insert(
            "allMonitors".to_string(),
            schema_prop(
                "boolean",
                "Optional flag to capture all connected displays stitched into a unified virtual desktop panorama.",
            ),
        );
    }
}

pub fn insert_png_compression_prop(props: &mut SchemaProps) {
    props.insert(
        "pngCompression".to_string(),
        schema_enum(
            &["fast", "balanced", "best"],
            "Optional PNG compression preset ('fast' default, 'balanced', or 'best').",
        ),
    );
}

pub fn insert_resize_props(props: &mut SchemaProps) {
    props.insert(
        "scale".to_string(),
        schema_num_range(
            "Uniform downscale multiplier (e.g. 0.5 for half resolution).",
            Some(0.01),
            Some(1.0),
            None,
        ),
    );
    props.insert(
        "maxDimension".to_string(),
        schema_int_range(
            "Maximum output width or height in pixels, preserving aspect ratio (clamped by server security.max_dimension).",
            Some(1),
            Some(16384),
            None,
        ),
    );
}

pub fn insert_cursor_props(props: &mut SchemaProps) {
    props.insert(
        "cursor".to_string(),
        schema_prop(
            "boolean",
            "Optional flag to capture and render mouse cursor.",
        ),
    );
    props.insert(
        "highlightCursor".to_string(),
        schema_prop(
            "boolean",
            "Optional flag to highlight mouse cursor with a vivid amber focus ring.",
        ),
    );
}

pub fn insert_output_props(props: &mut SchemaProps, include_return_base64: bool) {
    props.insert(
        "outputPath".to_string(),
        schema_prop("string", "Optional file path to write output to disk."),
    );
    props.insert(
        "allowOverwrite".to_string(),
        schema_prop(
            "boolean",
            "Whether to allow overwriting an existing file at outputPath. Defaults to false.",
        ),
    );
    if include_return_base64 {
        props.insert(
            "returnBase64".to_string(),
            schema_prop(
                "boolean",
                "Whether to return base64 data in the response. Defaults to true if outputPath is omitted.",
            ),
        );
    }
}

pub fn insert_privacy_props(props: &mut SchemaProps, allow_object_redactions: bool) {
    let redactions_schema = if allow_object_redactions {
        serde_json::json!({
            "type": "array",
            "description": "Optional list of regions to redact for privacy ('x,y,w,h[:effect]' or {region, effect}).",
            "items": {
                "oneOf": [
                    { "type": "string" },
                    {
                        "type": "object",
                        "properties": {
                            "region": { "type": "string" },
                            "effect": { "type": "string", "enum": ["transparent", "blackout", "pixelate", "blur"] }
                        },
                        "required": ["region"]
                    }
                ]
            }
        })
    } else {
        schema_string_array(
            "Optional privacy redaction regions: 'x,y,w,h[:effect]' (transparent, blackout, pixelate, blur).",
        )
    };
    props.insert("redactions".to_string(), redactions_schema);
    props.insert(
        "maskWindows".to_string(),
        schema_string_array(
            "Optional list of window titles or IDs to redact: 'ID|TITLE[:effect]'.",
        ),
    );
    props.insert(
        "excludeWindows".to_string(),
        schema_string_array(
            "Optional list of window titles or patterns to exclude and blackout completely.",
        ),
    );
    props.insert(
        "allowMissingMask".to_string(),
        schema_prop(
            "boolean",
            "Optional flag to permit capture if a configured or requested mask window is not found.",
        ),
    );
}

#[cfg(test)]
pub(crate) static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_optional_u32_range_rejects_truncation_and_invalid_types() {
        // 2^32 + 100 must NOT truncate to 100
        let huge = serde_json::json!({ "aroundCursor": (1u64 << 32) + 100 });
        assert!(parse_optional_u32_range(&huge, "aroundCursor", 10, 4096).is_err());

        let bad_type = serde_json::json!({ "aroundCursor": "200" });
        assert!(parse_optional_u32_range(&bad_type, "aroundCursor", 10, 4096).is_err());

        let negative = serde_json::json!({ "aroundCursor": -5 });
        assert!(parse_optional_u32_range(&negative, "aroundCursor", 10, 4096).is_err());

        let below_min = serde_json::json!({ "aroundCursor": 5 });
        assert!(parse_optional_u32_range(&below_min, "aroundCursor", 10, 4096).is_err());

        let valid = serde_json::json!({ "aroundCursor": 250 });
        assert_eq!(
            parse_optional_u32_range(&valid, "aroundCursor", 10, 4096).unwrap(),
            Some(250)
        );

        let missing = serde_json::json!({});
        assert_eq!(
            parse_optional_u32_range(&missing, "aroundCursor", 10, 4096).unwrap(),
            None
        );
    }

    #[test]
    fn test_parse_optional_u8_range_rejects_truncation() {
        // 257 must NOT truncate to 1
        let overflow = serde_json::json!({ "quality": 257 });
        assert!(parse_optional_u8_range(&overflow, "quality", 1, 100).is_err());

        let valid = serde_json::json!({ "quality": 85 });
        assert_eq!(
            parse_optional_u8_range(&valid, "quality", 1, 100).unwrap(),
            Some(85)
        );
    }

    #[test]
    fn test_validate_mcp_output_path_nonexistent_nested_subdir_inside_allowed() {
        let _guard = ENV_TEST_LOCK.lock().unwrap();
        let base = std::env::temp_dir().join(format!("rgc_val_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&base);
        std::env::set_var("RGC_ALLOWED_OUTPUT_DIRS", base.to_string_lossy().as_ref());

        // Non-existent nested subdir inside allowed dir should resolve via canonicalized ancestor and pass
        let nested_target = base.join("new_sub").join("deep").join("shot.png");
        let res =
            validate_mcp_output_path(nested_target.to_string_lossy().as_ref(), &["png"], true);
        assert!(
            res.is_ok(),
            "Expected nested target inside allowed dir to pass: {res:?}"
        );

        // Target outside allowed dir (even in non-existent subdir) must fail
        let outside = std::env::temp_dir()
            .join("outside_rgc_test_dir")
            .join("shot.png");
        let res_out = validate_mcp_output_path(outside.to_string_lossy().as_ref(), &["png"], true);
        assert!(res_out.is_err());

        // Device path must fail
        let res_dev = validate_mcp_output_path(r"\\.\pipe\evil.png", &["png"], true);
        assert!(res_dev.is_err());

        // Extended prefix and UNC paths must fail
        assert!(validate_mcp_output_path(r"\\?\C:\temp\shot.png", &["png"], true).is_err());
        assert!(validate_mcp_output_path("//?/C:/temp/shot.png", &["png"], true).is_err());
        assert!(validate_mcp_output_path(r"\\server\share\shot.png", &["png"], true).is_err());
        assert!(validate_mcp_output_path("//server/share/shot.png", &["png"], true).is_err());

        std::env::remove_var("RGC_ALLOWED_OUTPUT_DIRS");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_reject_unsafe_windows_path_and_unc_blocking() {
        for bad in [
            r"\\.\pipe\foo",
            "//./pipe/foo",
            r"\\?\C:\Windows\System32\a.png",
            "//?/C:/Windows/a.png",
            r"\\192.168.1.1\share\a.png",
            "//fileserver/share/a.png",
            r"\/server\share\a.png",
            r"/\server/share/a.png",
        ] {
            assert!(
                reject_unsafe_windows_path(bad, "test").is_err(),
                "Expected unsafe Windows/UNC path '{bad}' to be rejected"
            );
            assert!(
                load_untrusted_image_input(bad, "template").is_err(),
                "Expected load_untrusted_image_input to reject '{bad}'"
            );
        }
        assert!(reject_unsafe_windows_path("relative/shot.png", "test").is_ok());
        assert!(reject_unsafe_windows_path(r"C:\temp\shot.png", "test").is_ok());
    }

    #[test]
    fn test_validate_mcp_output_path_always_returns_canonicalized_path() {
        let _guard = ENV_TEST_LOCK.lock().unwrap();
        std::env::remove_var("RGC_ALLOWED_OUTPUT_DIRS");
        let base = std::env::temp_dir().join(format!("rgc_canon_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&base);
        let canonical_base = base.canonicalize().unwrap();

        let target = base.join("sub").join("shot.png");
        let resolved =
            validate_mcp_output_path(target.to_string_lossy().as_ref(), &["png"], true).unwrap();
        assert_eq!(resolved, canonical_base.join("sub").join("shot.png"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_load_untrusted_image_input_respects_allowed_dirs_and_bounded_helper() {
        let _guard = ENV_TEST_LOCK.lock().unwrap();
        let base = std::env::temp_dir().join(format!("rgc_read_allow_{}", std::process::id()));
        let outside_dir =
            std::env::temp_dir().join(format!("rgc_read_outside_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&base);
        let _ = std::fs::create_dir_all(&outside_dir);

        let img = image::RgbaImage::new(4, 4);
        let inside_file = base.join("ok.png");
        let outside_file = outside_dir.join("nope.png");
        img.save(&inside_file).unwrap();
        img.save(&outside_file).unwrap();

        // Direct bounded helper loads valid image cleanly
        let direct = load_bounded_image_file(&inside_file).unwrap();
        assert_eq!((direct.width(), direct.height()), (4, 4));

        std::env::set_var("RGC_ALLOWED_OUTPUT_DIRS", base.to_string_lossy().as_ref());

        // Inside allowed dir succeeds
        let loaded =
            load_untrusted_image_input(inside_file.to_string_lossy().as_ref(), "template").unwrap();
        assert_eq!((loaded.width(), loaded.height()), (4, 4));

        // Outside allowed dir fails
        let err = load_untrusted_image_input(outside_file.to_string_lossy().as_ref(), "template")
            .unwrap_err();
        assert!(err.contains("outside allowed directories"));

        std::env::remove_var("RGC_ALLOWED_OUTPUT_DIRS");
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&outside_dir);
    }

    #[test]
    fn test_parse_mcp_privacy_policy_rejects_invalid_entries() {
        let bad = serde_json::json!({ "redactions": ["not_a_region"] });
        assert!(parse_mcp_privacy_policy(&bad).is_err());

        // Malformed non-array / wrong-type privacy entries must fail closed instead of being skipped.
        assert!(parse_mcp_privacy_policy(&serde_json::json!({
            "excludeWindows": "1Password"
        }))
        .is_err());
        assert!(parse_mcp_privacy_policy(&serde_json::json!({
            "maskWindows": [1234]
        }))
        .is_err());
        assert!(parse_mcp_privacy_policy(&serde_json::json!({
            "maskWindows": [{ "window": "   " }]
        }))
        .is_err());
        assert!(parse_mcp_privacy_policy(&serde_json::json!({
            "redactions": "0,0,10,10"
        }))
        .is_err());

        // Drive-relative and ADS Windows paths must be rejected.
        assert!(reject_unsafe_windows_path("C:shot.png", "outputPath").is_err());
        assert!(reject_unsafe_windows_path("shot.png:hidden", "outputPath").is_err());
        assert!(reject_unsafe_windows_path(r"C:\safe\shot.png", "outputPath").is_ok());

        let valid = serde_json::json!({
            "redactions": ["10,20,30,40:blur"],
            "maskWindows": ["1Password:blackout"],
            "excludeWindows": ["SecretApp"]
        });
        let policy = parse_mcp_privacy_policy(&valid).unwrap();
        assert!(!policy.mask_regions.is_empty());
        assert!(!policy.mask_windows.is_empty());
        assert!(!policy.exclude_windows.is_empty());
    }

    #[test]
    fn test_parse_mcp_hwnd_supports_64bit_and_signed_handles() {
        assert_eq!(
            parse_mcp_hwnd(&serde_json::json!({ "hwnd": 0x000B_0CACu64 })).unwrap(),
            Some(0x000B_0CAC)
        );
        assert_eq!(
            parse_mcp_hwnd(&serde_json::json!({ "hwnd": -2147418080i64 })).unwrap(),
            Some(0xFFFF_FFFF_8001_0020)
        );
        assert_eq!(
            parse_mcp_hwnd(&serde_json::json!({ "hwnd": "0xFFFFFFFF80010020" })).unwrap(),
            Some(0xFFFF_FFFF_8001_0020)
        );
        assert_eq!(
            parse_mcp_hwnd(&serde_json::json!({ "hwnd": 0x0000_0001_000B_0CACu64 })).unwrap(),
            Some(0x0000_0001_000B_0CAC)
        );
        assert!(parse_mcp_hwnd(&serde_json::json!({ "hwnd": "not_hex" })).is_err());
    }
}
