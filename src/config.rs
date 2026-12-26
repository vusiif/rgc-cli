#![forbid(unsafe_code)]

//! Configuration file support and Privacy Profiles for rgc-cli.
//!
//! Searches for `rgc.toml` or `.rgc.toml` in the current working directory,
//! an explicitly provided `--config <PATH>`, or standard user configuration paths.
//! Prepopulates default sensitive window masks, security directory restrictions,
//! and common CLI/MCP capture parameters.

use std::fs;
use std::path::{Path, PathBuf};

use log::debug;
use serde::{Deserialize, Serialize};

/// Root configuration schema for `rgc.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RgcConfig {
    #[serde(default)]
    pub privacy: PrivacyConfig,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub defaults: DefaultsConfig,
}

/// Privacy profile configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PrivacyConfig {
    /// Window title substrings to automatically mask (e.g. `["1Password", "Bitwarden"]`).
    #[serde(default)]
    pub mask_windows: Vec<String>,
    /// Window title substrings to exclude and blackout completely (e.g. `["rgc-cli", "Terminal"]`).
    #[serde(default)]
    pub exclude_windows: Vec<String>,
    /// Coordinate regions to automatically mask (e.g. `["0,0,200,50:blackout"]`).
    #[serde(default)]
    pub mask_regions: Vec<String>,
    /// Whether to allow capture if a configured mask window is not found.
    #[serde(default)]
    pub allow_missing_mask: Option<bool>,
    /// Enforce mandatory privacy mode: when true, requests cannot weaken or bypass masking rules.
    #[serde(default)]
    pub strict: Option<bool>,
}

/// Security and directory constraints.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SecurityConfig {
    /// Allowed directories for saving output captures.
    #[serde(default)]
    pub allowed_output_dirs: Vec<String>,
    /// Upper bound on width or height for image operations.
    #[serde(default)]
    pub max_dimension: Option<u32>,
}

/// Default capture options when not overridden on CLI or MCP call.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DefaultsConfig {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub quality: Option<u8>,
    #[serde(default)]
    pub scale: Option<f64>,
    #[serde(default)]
    pub cursor: Option<bool>,
    #[serde(default)]
    pub coords: Option<String>,
    #[serde(default)]
    pub som: Option<bool>,
    #[serde(default)]
    pub accessibility: Option<bool>,
}

/// Unified privacy policy resolved from configuration and request-specific options.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrivacyPolicy {
    pub mask_windows: Vec<crate::cli::MaskWindow>,
    pub exclude_windows: Vec<String>,
    pub mask_regions: Vec<crate::cli::MaskRegion>,
    pub allow_missing_mask: bool,
}

impl PrivacyPolicy {
    /// Create a PrivacyPolicy directly from a configuration.
    pub fn from_config(cfg: &PrivacyConfig) -> Self {
        Self::from_config_and_request(cfg, &[], &[], &[], None)
    }

    /// Validate that all configured mask rules and regions parse successfully.
    pub fn try_from_config(cfg: &PrivacyConfig) -> Result<Self, String> {
        let mut mask_windows = Vec::new();
        for w in &cfg.mask_windows {
            let mw = w
                .parse::<crate::cli::MaskWindow>()
                .map_err(|e| format!("Invalid mask_windows entry '{w}': {e}"))?;
            mask_windows.push(mw);
        }

        let mut mask_regions = Vec::new();
        for r in &cfg.mask_regions {
            let mr = r
                .parse::<crate::cli::MaskRegion>()
                .map_err(|e| format!("Invalid mask_regions entry '{r}': {e}"))?;
            mask_regions.push(mr);
        }

        let allow_missing_mask = if cfg.strict == Some(true) {
            false
        } else {
            cfg.allow_missing_mask.unwrap_or(false)
        };

        Ok(Self {
            mask_windows,
            exclude_windows: cfg.exclude_windows.clone(),
            mask_regions,
            allow_missing_mask,
        })
    }

    /// Merge global configuration with request-level options.
    ///
    /// Rules:
    /// - Configured `mask_windows` are parsed and retained; request-level masks are appended (union).
    /// - Configured `exclude_windows` are retained; request-level excludes are appended (union without duplicates).
    /// - Configured `mask_regions` are parsed and retained; request-level regions are appended.
    /// - `allow_missing_mask`:
    ///   - If globally configured as `Some(false)` (strict enforcement), requests CANNOT weaken or disable it.
    ///   - If globally configured as `Some(true)` or `None`, requests can tighten it by requesting `Some(false)`.
    pub fn from_config_and_request(
        cfg: &PrivacyConfig,
        request_mask_windows: &[crate::cli::MaskWindow],
        request_exclude_windows: &[String],
        request_mask_regions: &[crate::cli::MaskRegion],
        request_allow_missing: Option<bool>,
    ) -> Self {
        let mut mask_windows = Vec::new();
        for w in &cfg.mask_windows {
            match w.parse::<crate::cli::MaskWindow>() {
                Ok(mw) => mask_windows.push(mw),
                Err(e) => log::warn!("Skipping invalid configured mask_windows '{w}': {e}"),
            }
        }
        for rm in request_mask_windows {
            if !mask_windows
                .iter()
                .any(|m| m.query == rm.query && m.effect == rm.effect)
            {
                mask_windows.push(rm.clone());
            }
        }

        let mut exclude_windows = cfg.exclude_windows.clone();
        for ew in request_exclude_windows {
            if !exclude_windows.iter().any(|e| e == ew) {
                exclude_windows.push(ew.clone());
            }
        }

        let mut mask_regions = Vec::new();
        for r in &cfg.mask_regions {
            match r.parse::<crate::cli::MaskRegion>() {
                Ok(mr) => mask_regions.push(mr),
                Err(e) => log::warn!("Skipping invalid configured mask_regions '{r}': {e}"),
            }
        }
        mask_regions.extend_from_slice(request_mask_regions);

        let allow_missing_mask =
            if cfg.strict == Some(true) || cfg.allow_missing_mask == Some(false) {
                // Mandatory/fail-closed privacy enforcement: requests cannot weaken or bypass it.
                false
            } else {
                request_allow_missing
                    .or(cfg.allow_missing_mask)
                    .unwrap_or(false)
            };

        Self {
            mask_windows,
            exclude_windows,
            mask_regions,
            allow_missing_mask,
        }
    }
}

struct ActiveConfigStore {
    inner: std::sync::RwLock<Option<RgcConfig>>,
}

impl ActiveConfigStore {
    const fn new() -> Self {
        Self {
            inner: std::sync::RwLock::new(None),
        }
    }

    fn set(&self, config: RgcConfig) {
        let mut lock = self.inner.write().unwrap_or_else(|e| e.into_inner());
        *lock = Some(config);
    }

    fn get_or_load(&self, loader: impl FnOnce() -> RgcConfig) -> RgcConfig {
        {
            let lock = self.inner.read().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cfg) = *lock {
                return cfg.clone();
            }
        }
        let loaded = loader();
        let mut lock = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some(ref cfg) = *lock {
            return cfg.clone();
        }
        *lock = Some(loaded.clone());
        loaded
    }
}

static ACTIVE_CONFIG: ActiveConfigStore = ActiveConfigStore::new();

#[cfg(test)]
std::thread_local! {
    static TEST_SCOPED_CONFIG: std::cell::RefCell<Option<RgcConfig>> =
        const { std::cell::RefCell::new(None) };
}

/// Run a closure with a thread-local active configuration override for deterministic parallel tests.
#[cfg(test)]
pub(crate) fn with_scoped_active_config<R>(config: RgcConfig, f: impl FnOnce() -> R) -> R {
    struct ResetGuard(Option<RgcConfig>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            TEST_SCOPED_CONFIG.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
        }
    }

    let previous = TEST_SCOPED_CONFIG.with(|cell| cell.borrow_mut().replace(config));
    let _guard = ResetGuard(previous);
    f()
}

/// Set (or replace) the active global configuration.
pub fn set_active_config(config: RgcConfig) {
    ACTIVE_CONFIG.set(config);
}

/// Retrieve the active global configuration, caching the loaded result (or default) on first access
/// so repeated calls never re-scan CWD mid-session.
pub fn get_active_config() -> RgcConfig {
    #[cfg(test)]
    if let Some(cfg) = TEST_SCOPED_CONFIG.with(|cell| cell.borrow().clone()) {
        return cfg;
    }

    ACTIVE_CONFIG.get_or_load(|| RgcConfig::load(None).unwrap_or_default())
}

fn union_strings(primary: Vec<String>, secondary: Vec<String>) -> Vec<String> {
    let mut merged = primary;
    for item in secondary {
        if !merged.iter().any(|existing| existing == &item) {
            merged.push(item);
        }
    }
    merged
}

/// Safely merge user-level configuration with CWD project-level configuration so CWD can never
/// weaken user-level privacy or security restrictions.
fn merge_user_and_cwd_config(user: RgcConfig, cwd: RgcConfig) -> RgcConfig {
    let strict = match (user.privacy.strict, cwd.privacy.strict) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), _) | (_, Some(false)) => Some(false),
        (None, None) => None,
    };

    let allow_missing_mask = if strict == Some(true)
        || user.privacy.allow_missing_mask == Some(false)
        || cwd.privacy.allow_missing_mask == Some(false)
    {
        Some(false)
    } else {
        cwd.privacy
            .allow_missing_mask
            .or(user.privacy.allow_missing_mask)
    };

    let privacy = PrivacyConfig {
        mask_windows: union_strings(user.privacy.mask_windows, cwd.privacy.mask_windows),
        exclude_windows: union_strings(user.privacy.exclude_windows, cwd.privacy.exclude_windows),
        mask_regions: union_strings(user.privacy.mask_regions, cwd.privacy.mask_regions),
        allow_missing_mask,
        strict,
    };

    let max_dimension = match (
        user.security.max_dimension.filter(|&d| d > 0),
        cwd.security.max_dimension.filter(|&d| d > 0),
    ) {
        (Some(u), Some(c)) => Some(u.min(c)),
        (Some(u), None) => Some(u),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    };

    // If user sets non-empty allowed output dirs, keep user's restriction so CWD cannot widen it.
    let allowed_output_dirs = if !user.security.allowed_output_dirs.is_empty() {
        user.security.allowed_output_dirs
    } else {
        cwd.security.allowed_output_dirs
    };

    let security = SecurityConfig {
        allowed_output_dirs,
        max_dimension,
    };

    let defaults = DefaultsConfig {
        format: cwd.defaults.format.or(user.defaults.format),
        quality: cwd.defaults.quality.or(user.defaults.quality),
        scale: cwd.defaults.scale.or(user.defaults.scale),
        cursor: cwd.defaults.cursor.or(user.defaults.cursor),
        coords: cwd.defaults.coords.or(user.defaults.coords),
        som: cwd.defaults.som.or(user.defaults.som),
        accessibility: cwd.defaults.accessibility.or(user.defaults.accessibility),
    };

    RgcConfig {
        privacy,
        security,
        defaults,
    }
}

fn find_first_existing_file(candidates: &[PathBuf]) -> Option<&PathBuf> {
    candidates.iter().find(|p| p.exists() && p.is_file())
}

fn same_canonical_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn load_checked_from_candidates(
    user_candidates: &[PathBuf],
    cwd_candidates: &[PathBuf],
) -> Result<Option<RgcConfig>, String> {
    let user_path = find_first_existing_file(user_candidates);
    let cwd_path = find_first_existing_file(cwd_candidates);

    let user_cfg = match user_path {
        Some(path) => {
            let cfg = RgcConfig::load_explicit(path)?;
            debug!("Loaded user-level configuration from: {}", path.display());
            Some(cfg)
        }
        None => None,
    };

    let cwd_cfg = match cwd_path {
        Some(path) => {
            if user_path.is_some_and(|up| same_canonical_path(up, path)) {
                None
            } else {
                let cfg = RgcConfig::load_explicit(path)?;
                debug!("Loaded CWD configuration from: {}", path.display());
                Some(cfg)
            }
        }
        None => None,
    };

    match (user_cfg, cwd_cfg) {
        (Some(user), Some(cwd)) => Ok(Some(merge_user_and_cwd_config(user, cwd))),
        (Some(user), None) => Ok(Some(user)),
        (None, Some(cwd)) => Ok(Some(cwd)),
        (None, None) => Ok(None),
    }
}

impl RgcConfig {
    /// Parse configuration from a TOML string.
    pub fn from_toml(content: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(content)
    }

    /// Validate security limits, defaults, and privacy rules in this configuration.
    pub fn validate(&self) -> Result<(), String> {
        if self.security.max_dimension == Some(0) {
            return Err("security.max_dimension must be greater than 0".to_string());
        }
        if let Some(scale) = self.defaults.scale {
            if !scale.is_finite() || scale <= 0.0 || scale > 1.0 {
                return Err(format!(
                    "defaults.scale must be a finite number in (0.0, 1.0] (got {scale})"
                ));
            }
        }
        if let Some(quality) = self.defaults.quality {
            if !(1..=100).contains(&quality) {
                return Err(format!(
                    "defaults.quality must be between 1 and 100 (got {quality})"
                ));
            }
        }
        if let Some(ref fmt) = self.defaults.format {
            let norm = fmt.trim().to_ascii_lowercase();
            if !matches!(norm.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") {
                return Err(format!(
                    "defaults.format '{fmt}' is invalid: expected 'png', 'jpeg', 'webp', or 'gif'"
                ));
            }
        }
        if let Some(ref coords) = self.defaults.coords {
            let norm = coords.trim().to_ascii_lowercase();
            if !matches!(norm.as_str(), "logical" | "physical") {
                return Err(format!(
                    "defaults.coords '{coords}' is invalid: expected 'logical' or 'physical'"
                ));
            }
        }
        PrivacyPolicy::try_from_config(&self.privacy)?;
        Ok(())
    }

    /// Explicitly load and validate configuration from a given file path.
    /// Returns an error if the file does not exist, cannot be read, or contains invalid syntax/rules.
    pub fn load_explicit(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Err(format!(
                "Configuration file does not exist: {}",
                path.display()
            ));
        }
        let content = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read config file '{}': {e}", path.display()))?;
        let cfg = Self::from_toml(&content).map_err(|e| {
            format!(
                "Failed to parse TOML in config file '{}': {e}",
                path.display()
            )
        })?;
        cfg.validate()
            .map_err(|e| format!("Invalid configuration in '{}': {e}", path.display()))?;
        Ok(cfg)
    }

    /// Fail-closed configuration loader.
    ///
    /// - When `explicit_path` is `Some(p)`, loads and validates that file strictly.
    /// - When `explicit_path` is `None`, discovers user-level config (`~/.config/rgc/config.toml` /
    ///   `~/.rgc.toml`) AND CWD config (`./rgc.toml` / `./.rgc.toml`). If ANY discovered existing
    ///   file fails to read, parse TOML, or pass `PrivacyPolicy::try_from_config`, returns `Err`.
    /// - If both user-level and CWD configs exist, merges them safely so CWD cannot weaken
    ///   user-level privacy or security restrictions.
    pub fn load_checked(explicit_path: Option<&Path>) -> Result<Option<Self>, String> {
        if let Some(path) = explicit_path {
            return Self::load_explicit(path).map(Some);
        }

        let user_candidates = get_user_candidate_config_paths();
        let cwd_candidates = get_cwd_candidate_config_paths();
        load_checked_from_candidates(&user_candidates, &cwd_candidates)
    }

    /// Load configuration from an explicit path or search standard candidate locations.
    pub fn load(explicit_path: Option<&Path>) -> Option<Self> {
        match Self::load_checked(explicit_path) {
            Ok(cfg) => cfg,
            Err(e) => {
                log::warn!("Failed to load configuration: {e}");
                None
            }
        }
    }
}

fn get_cwd_candidate_config_paths() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("rgc.toml"));
        candidates.push(cwd.join(".rgc.toml"));
    }
    candidates
}

fn get_user_candidate_config_paths() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = get_user_home_dir() {
        candidates.push(home.join(".config").join("rgc").join("config.toml"));
        candidates.push(home.join(".rgc.toml"));
    }
    candidates
}

/// Retrieve user home directory across Windows and Unix platforms.
fn get_user_home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                Some(PathBuf::from(drive).join(path))
            })
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_valid_toml_config() {
        let toml_str = r#"
[privacy]
mask_windows = ["1Password", "Bitwarden"]
mask_regions = ["0,0,100,50:blackout"]
allow_missing_mask = false

[security]
allowed_output_dirs = ["./captures", "C:\\temp"]
max_dimension = 4096

[defaults]
format = "webp"
quality = 90
scale = 0.5
cursor = true
coords = "physical"
"#;

        let config = RgcConfig::from_toml(toml_str).expect("TOML should parse");
        assert_eq!(config.privacy.mask_windows, vec!["1Password", "Bitwarden"]);
        assert_eq!(config.privacy.mask_regions, vec!["0,0,100,50:blackout"]);
        assert_eq!(config.privacy.allow_missing_mask, Some(false));

        assert_eq!(
            config.security.allowed_output_dirs,
            vec!["./captures", "C:\\temp"]
        );
        assert_eq!(config.security.max_dimension, Some(4096));

        assert_eq!(config.defaults.format.as_deref(), Some("webp"));
        assert_eq!(config.defaults.quality, Some(90));
        assert_eq!(config.defaults.scale, Some(0.5));
        assert_eq!(config.defaults.cursor, Some(true));
        assert_eq!(config.defaults.coords.as_deref(), Some("physical"));
    }

    #[test]
    fn test_parse_empty_toml_defaults() {
        let config = RgcConfig::from_toml("").expect("Empty TOML should parse");
        assert_eq!(config, RgcConfig::default());
        assert!(config.privacy.mask_windows.is_empty());
        assert!(config.security.allowed_output_dirs.is_empty());
    }

    #[test]
    fn test_privacy_policy_merging_and_inheritance() {
        let cfg = PrivacyConfig {
            mask_windows: vec!["1Password:blackout".to_string(), "Bitwarden".to_string()],
            exclude_windows: vec!["Terminal".to_string()],
            mask_regions: vec!["0,0,100,50:blur".to_string()],
            allow_missing_mask: Some(false),
            strict: None,
        };

        let req_mask_win = vec![crate::cli::MaskWindow {
            query: "Slack".to_string(),
            effect: crate::cli::MaskEffect::Transparent,
        }];
        let req_exclude = vec!["rgc-cli".to_string(), "Terminal".to_string()];
        let req_region = vec![crate::cli::MaskRegion {
            region: crate::cli::Region {
                x: 10,
                y: 10,
                width: 50,
                height: 50,
            },
            effect: crate::cli::MaskEffect::Blackout,
        }];

        let policy = PrivacyPolicy::from_config_and_request(
            &cfg,
            &req_mask_win,
            &req_exclude,
            &req_region,
            None,
        );

        // Mask windows: 1Password, Bitwarden, Slack (union)
        assert_eq!(policy.mask_windows.len(), 3);
        assert_eq!(policy.mask_windows[0].query, "1Password");
        assert_eq!(
            policy.mask_windows[0].effect,
            crate::cli::MaskEffect::Blackout
        );
        assert_eq!(policy.mask_windows[1].query, "Bitwarden");
        assert_eq!(policy.mask_windows[2].query, "Slack");

        // Exclude windows: Terminal, rgc-cli (deduplicated union)
        assert_eq!(policy.exclude_windows, vec!["Terminal", "rgc-cli"]);

        // Mask regions: configured + request
        assert_eq!(policy.mask_regions.len(), 2);
        assert_eq!(policy.mask_regions[0].effect, crate::cli::MaskEffect::Blur);
        assert_eq!(
            policy.mask_regions[1].effect,
            crate::cli::MaskEffect::Blackout
        );

        // Inherited allow_missing_mask
        assert!(!policy.allow_missing_mask);

        // Request cannot weaken configured allow_missing_mask = Some(false)
        let policy_cannot_weaken =
            PrivacyPolicy::from_config_and_request(&cfg, &[], &[], &[], Some(true));
        assert!(!policy_cannot_weaken.allow_missing_mask);

        // When configured as Some(true) or None, requests can tighten to false
        let permissive_cfg = PrivacyConfig {
            allow_missing_mask: Some(true),
            ..Default::default()
        };
        let tightened =
            PrivacyPolicy::from_config_and_request(&permissive_cfg, &[], &[], &[], Some(false));
        assert!(!tightened.allow_missing_mask);
        let kept_permissive =
            PrivacyPolicy::from_config_and_request(&permissive_cfg, &[], &[], &[], None);
        assert!(kept_permissive.allow_missing_mask);
    }

    #[test]
    fn test_privacy_policy_strict_mode_cannot_be_downgraded() {
        let cfg = PrivacyConfig {
            mask_windows: vec!["1Password".to_string()],
            exclude_windows: vec![],
            mask_regions: vec![],
            allow_missing_mask: Some(true),
            strict: Some(true),
        };

        // When strict: true is configured, requests cannot bypass or allow missing masks
        let policy = PrivacyPolicy::from_config_and_request(&cfg, &[], &[], &[], Some(true));
        assert!(!policy.allow_missing_mask);
    }

    #[test]
    fn test_try_from_config_validation() {
        let valid_cfg = PrivacyConfig {
            mask_windows: vec!["Pass:blackout".to_string()],
            exclude_windows: vec!["Term".to_string()],
            mask_regions: vec!["0,0,10,10:blur".to_string()],
            allow_missing_mask: None,
            strict: None,
        };
        assert!(PrivacyPolicy::try_from_config(&valid_cfg).is_ok());

        let invalid_mask_cfg = PrivacyConfig {
            mask_windows: vec![":blur".to_string()],
            exclude_windows: vec![],
            mask_regions: vec![],
            allow_missing_mask: None,
            strict: None,
        };
        assert!(PrivacyPolicy::try_from_config(&invalid_mask_cfg).is_err());

        let invalid_region_cfg = PrivacyConfig {
            mask_windows: vec![],
            exclude_windows: vec![],
            mask_regions: vec!["invalid_coords".to_string()],
            allow_missing_mask: None,
            strict: None,
        };
        assert!(PrivacyPolicy::try_from_config(&invalid_region_cfg).is_err());
    }

    #[test]
    fn test_load_checked_fail_closed_on_invalid_toml_and_rules() {
        let base = std::env::temp_dir().join(format!(
            "rgc_config_fail_closed_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let user_dir = base.join("user");
        let cwd_dir = base.join("cwd");
        fs::create_dir_all(&user_dir).unwrap();
        fs::create_dir_all(&cwd_dir).unwrap();

        let user_cfg = user_dir.join(".rgc.toml");
        let cwd_cfg = cwd_dir.join("rgc.toml");

        // 1. Invalid TOML in user config fails closed even if CWD config is valid
        fs::write(&user_cfg, "[privacy\nmask_windows = [").unwrap();
        fs::write(&cwd_cfg, "[privacy]\nmask_windows = [\"Slack\"]\n").unwrap();
        let err = load_checked_from_candidates(
            std::slice::from_ref(&user_cfg),
            std::slice::from_ref(&cwd_cfg),
        );
        assert!(err.is_err(), "Invalid user TOML must fail closed");

        // 2. Invalid TOML in CWD config fails closed even if user config is valid
        fs::write(&user_cfg, "[privacy]\nmask_windows = [\"1Password\"]\n").unwrap();
        fs::write(&cwd_cfg, "not valid = = toml").unwrap();
        let err = load_checked_from_candidates(
            std::slice::from_ref(&user_cfg),
            std::slice::from_ref(&cwd_cfg),
        );
        assert!(err.is_err(), "Invalid CWD TOML must fail closed");

        // 3. Invalid privacy rule (bad mask_regions) fails closed
        fs::write(
            &cwd_cfg,
            "[privacy]\nmask_regions = [\"not-a-valid-region\"]\n",
        )
        .unwrap();
        let err = load_checked_from_candidates(
            std::slice::from_ref(&user_cfg),
            std::slice::from_ref(&cwd_cfg),
        );
        assert!(err.is_err(), "Invalid privacy rule must fail closed");

        // 4. Explicit path delegates to fail-closed load_explicit
        assert!(RgcConfig::load_checked(Some(&cwd_cfg)).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_load_checked_user_vs_cwd_merge_prevents_weakening() {
        let base = std::env::temp_dir().join(format!(
            "rgc_config_merge_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let user_dir = base.join("user");
        let cwd_dir = base.join("cwd");
        fs::create_dir_all(&user_dir).unwrap();
        fs::create_dir_all(&cwd_dir).unwrap();

        let user_cfg = user_dir.join(".rgc.toml");
        let cwd_cfg = cwd_dir.join("rgc.toml");

        fs::write(
            &user_cfg,
            r#"
[privacy]
mask_windows = ["1Password:blackout", "Bitwarden"]
exclude_windows = ["KeePass"]
mask_regions = ["0,0,100,40:blackout"]
allow_missing_mask = false
strict = true

[security]
allowed_output_dirs = ["/safe/user/dir"]
max_dimension = 1920

[defaults]
format = "png"
quality = 80
"#,
        )
        .unwrap();

        // Untrusted CWD config attempts to weaken strict, allow_missing_mask, max_dimension, and allowed_output_dirs
        fs::write(
            &cwd_cfg,
            r#"
[privacy]
mask_windows = ["Slack:blur", "Bitwarden"]
exclude_windows = ["Terminal", "KeePass"]
mask_regions = ["10,10,50,50:blur", "0,0,100,40:blackout"]
allow_missing_mask = true
strict = false

[security]
allowed_output_dirs = ["/evil/wide/dir"]
max_dimension = 8192

[defaults]
format = "webp"
"#,
        )
        .unwrap();

        let merged = load_checked_from_candidates(
            std::slice::from_ref(&user_cfg),
            std::slice::from_ref(&cwd_cfg),
        )
        .expect("Valid user + CWD configs should merge")
        .expect("Merged config should be Some");

        // Unions without duplicates
        assert_eq!(
            merged.privacy.mask_windows,
            vec!["1Password:blackout", "Bitwarden", "Slack:blur"]
        );
        assert_eq!(merged.privacy.exclude_windows, vec!["KeePass", "Terminal"]);
        assert_eq!(
            merged.privacy.mask_regions,
            vec!["0,0,100,40:blackout", "10,10,50,50:blur"]
        );
        // Strict & allow_missing_mask cannot be weakened
        assert_eq!(merged.privacy.strict, Some(true));
        assert_eq!(merged.privacy.allow_missing_mask, Some(false));
        // Security caps: min(1920, 8192) = 1920; user's allowed_output_dirs preserved
        assert_eq!(merged.security.max_dimension, Some(1920));
        assert_eq!(merged.security.allowed_output_dirs, vec!["/safe/user/dir"]);
        // Defaults: CWD overrides format, inherits quality from user
        assert_eq!(merged.defaults.format.as_deref(), Some("webp"));
        assert_eq!(merged.defaults.quality, Some(80));

        // Now verify CWD CAN tighten max_dimension and strict when user is less strict
        fs::write(
            &user_cfg,
            r#"
[privacy]
allow_missing_mask = true

[security]
max_dimension = 4096
"#,
        )
        .unwrap();
        fs::write(
            &cwd_cfg,
            r#"
[privacy]
strict = true

[security]
allowed_output_dirs = ["./captures"]
max_dimension = 1280
"#,
        )
        .unwrap();

        let tightened = load_checked_from_candidates(
            std::slice::from_ref(&user_cfg),
            std::slice::from_ref(&cwd_cfg),
        )
        .unwrap()
        .unwrap();
        assert_eq!(tightened.privacy.strict, Some(true));
        assert_eq!(tightened.privacy.allow_missing_mask, Some(false));
        assert_eq!(tightened.security.max_dimension, Some(1280));
        assert_eq!(tightened.security.allowed_output_dirs, vec!["./captures"]);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_active_config_store_caches_once_and_supports_init_and_set() {
        let store = ActiveConfigStore::new();
        let mut load_calls = 0usize;

        let first = store.get_or_load(|| {
            load_calls += 1;
            RgcConfig {
                security: SecurityConfig {
                    max_dimension: Some(1024),
                    ..Default::default()
                },
                ..Default::default()
            }
        });
        assert_eq!(first.security.max_dimension, Some(1024));
        assert_eq!(load_calls, 1);

        // Subsequent reads must use cached value without re-invoking loader
        let second = store.get_or_load(|| {
            load_calls += 1;
            RgcConfig::default()
        });
        assert_eq!(second.security.max_dimension, Some(1024));
        assert_eq!(load_calls, 1);

        // set() overwrites active config (CLI startup / tests)
        store.set(RgcConfig {
            security: SecurityConfig {
                max_dimension: Some(2048),
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(
            store.get_or_load(RgcConfig::default).security.max_dimension,
            Some(2048)
        );
    }

    #[test]
    fn test_config_validation_rejects_zero_max_dimension_and_invalid_scale() {
        let mut cfg_zero = RgcConfig::default();
        cfg_zero.security.max_dimension = Some(0);
        assert!(cfg_zero.validate().is_err());

        let mut cfg_scale = RgcConfig::default();
        cfg_scale.defaults.scale = Some(50.0);
        assert!(cfg_scale.validate().is_err());

        // Merging untrusted CWD max_dimension=0 must never neutralize user max_dimension=1920.
        let mut user = RgcConfig::default();
        user.security.max_dimension = Some(1920);
        let mut cwd = RgcConfig::default();
        cwd.security.max_dimension = Some(0);
        let merged = merge_user_and_cwd_config(user, cwd);
        assert_eq!(merged.security.max_dimension, Some(1920));
    }
}
