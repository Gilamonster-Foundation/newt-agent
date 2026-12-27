// Copyright (c) 2025-2026 newt contributors. Licensed under Apache-2.0.

//! # newt-tuner
//!
//! Model tuning configuration and management for Newt-Agent.
//! Provides per-model TOML configurations that ship defaults
//! but never overwrite user-customized settings.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Error type for tuning operations.
#[derive(Debug)]
pub enum TunerError {
    /// Failed to read the configuration directory.
    ReadConfigDir(String),
    /// Failed to parse a TOML file.
    ParseTOML(PathBuf, String),
    /// User config already exists — refusing to overwrite.
    UserConfigExists(PathBuf),
    /// Model not found in available configurations.
    ModelNotFound(String),
}

impl std::fmt::Display for TunerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadConfigDir(path) => write!(f, "Cannot read config dir: {}", path),
            Self::ParseTOML(path, msg) => write!(f, "Failed to parse {}: {}", path.display(), msg),
            Self::UserConfigExists(path) => {
                write!(
                    f,
                    "User config exists at {}, refusing to overwrite",
                    path.display()
                )
            }
            Self::ModelNotFound(model) => write!(f, "Model not found: {}", model),
        }
    }
}

impl std::error::Error for TunerError {}

/// What to do when reasoning exhausts the output budget before any answer
/// (`finish_reason=length`, no content, no tool call). Per-model, under
/// `[[model_tuning]] overflow_retry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OverflowRetry {
    /// Re-dispatch once with thinking off at the same output budget.
    #[default]
    ThinkingOff,
    /// No retry: the pre-existing continuation path, then the reason line.
    Off,
}

/// Inference-parameter overrides for a specific model name.
///
/// Matched against the active model by exact string equality.  Add entries
/// under `[[model_tuning]]` in `~/.newt/config.toml` to pin parameters
/// for models whose defaults cause problems (e.g. context overflow).
///
/// Human-authored entries are never touched by the auto-tuner.  Auto-tuned
/// entries are appended (not modified) when the harness gains high confidence
/// in its empirical measurements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTuning {
    /// Model name as it appears in Ollama (e.g. `"nemotron3:33b"`).
    pub model: String,

    /// Ollama `options.num_ctx` — hard cap on KV-cache allocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u32>,

    /// Per-model context window (total tokens the backend accepts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,

    /// Per-model override of `[tui].real_context_discovery`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_context_discovery: Option<bool>,

    /// Per-model `mid_loop_trim_threshold` override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid_loop_trim_threshold: Option<usize>,

    /// Per-model `mid_loop_trim_tokens` override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid_loop_trim_tokens: Option<usize>,

    /// Per-model `max_tool_rounds` override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tool_rounds: Option<usize>,

    /// Per-model `[tui].workflow_grace_rounds` override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_grace_rounds: Option<usize>,

    /// Per-model `[tui].narration_nudge_cap` override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration_nudge_cap: Option<usize>,

    /// Per-model output-token allowance. Overrides the cognition preset's
    /// output budget while cognition, thinking and sampling stay unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_allowance: Option<u32>,

    /// Per-model reasoning-overflow retry. Unset means `thinking-off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow_retry: Option<OverflowRetry>,

    /// Per-model run-level call-count allowance (#2313): the number of
    /// primary inference dispatches this model may make before further
    /// dispatch is refused. `None` keeps the unlimited default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_allowance: Option<u32>,
}

/// Load tuning configuration for a specific model.
///
/// Returns the user's config if it exists, otherwise returns the bundled default.
pub fn load_model_config(model_name: &str) -> Result<toml::Value, TunerError> {
    let config_dir = model_tuning_dir()?;

    // Check for user config first
    let user_config_path = config_dir.join(format!("{}.toml", model_name));
    if user_config_path.exists() {
        return load_toml(&user_config_path)
            .map_err(|e| TunerError::ParseTOML(user_config_path, e.to_string()));
    }

    // Fall back to bundled default
    let default_path = config_dir.join(format!("{}.default.toml", model_name));
    if default_path.exists() {
        return load_toml(&default_path)
            .map_err(|e| TunerError::ParseTOML(default_path, e.to_string()));
    }

    Err(TunerError::ModelNotFound(model_name.to_string()))
}

/// Initialize the model tuning directory with bundled defaults.
pub fn init_model_tuning() -> Result<(), TunerError> {
    let config_dir = model_tuning_dir()?;

    if config_dir.exists() {
        return Ok(());
    }

    std::fs::create_dir_all(&config_dir).map_err(|e| {
        TunerError::ReadConfigDir(format!("Cannot create {}: {}", config_dir.display(), e))
    })?;

    // Copy bundled defaults (this would be implemented with embedded resources)
    Ok(())
}

/// Get the path to the model tuning configuration directory.
pub fn model_tuning_dir() -> Result<PathBuf, TunerError> {
    // On Linux and macOS both resolvers use HOME, then the login record.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let home = std::env::home_dir();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let home = dirs::home_dir();
    tuning_dir_from_home(home)
}

fn tuning_dir_from_home(home: Option<PathBuf>) -> Result<PathBuf, TunerError> {
    let home = home
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| TunerError::ReadConfigDir("Cannot determine home directory".to_string()))?;
    Ok(home.join(".newt").join("model_tuning"))
}

fn load_toml(path: &Path) -> Result<toml::Value, String> {
    let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    toml::from_str(&content).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_retry_round_trips_in_kebab_case_and_defaults_to_thinking_off() {
        let parse = |body: &str| -> ModelTuning {
            toml::from_str(&format!("model = \"m\"\n{body}")).expect("parses")
        };
        assert_eq!(parse("").overflow_retry, None);
        assert_eq!(OverflowRetry::default(), OverflowRetry::ThinkingOff);
        let off = parse("overflow_retry = \"off\"");
        assert_eq!(off.overflow_retry, Some(OverflowRetry::Off));
        let on = parse("overflow_retry = \"thinking-off\"");
        assert_eq!(on.overflow_retry, Some(OverflowRetry::ThinkingOff));
        let text = toml::to_string(&off).expect("serializes");
        assert!(text.contains("overflow_retry = \"off\""), "{text}");
        assert_eq!(parse(&text.replace("model = \"m\"\n", "")), off);
    }

    /// An empty login-record path must never place tuning files in the working directory.
    #[test]
    fn missing_or_empty_home_keeps_the_directory_error() {
        for home in [None, Some(PathBuf::new())] {
            assert!(matches!(
                tuning_dir_from_home(home),
                Err(TunerError::ReadConfigDir(_))
            ));
        }
    }

    /// Unix home directories need not be representable as Unicode.
    #[cfg(unix)]
    #[test]
    fn native_home_path_is_preserved() {
        use std::os::unix::ffi::OsStrExt;

        let home = Path::new(std::ffi::OsStr::from_bytes(b"/profile-\xff"));
        assert_eq!(
            tuning_dir_from_home(Some(home.to_path_buf())).unwrap(),
            home.join(".newt/model_tuning")
        );
    }

    #[test]
    fn test_model_tuning_dir() {
        let dir = model_tuning_dir().expect("Should return config dir");
        assert!(dir.ends_with(".newt/model_tuning"));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:40 EST | Date: 2026-12-27
