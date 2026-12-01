//! Configuration management for Piperack.
//!
//! This module defines the structure of the `piperack.toml` configuration file
//! and provides functionality to load and parse it.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

// Keep the names used for typo diagnostics next to the fields accepted by Serde.
macro_rules! settings {
    (
        $(#[$metadata:meta])* pub struct $name:ident {
            $($(#[$field_metadata:meta])* pub $field:ident: $type:ty $(=> $key:literal)?,)*
        }
    ) => {
        $(#[$metadata])*
        pub struct $name {
            $($(#[$field_metadata])* $(#[serde(rename = $key)])? pub $field: $type,)*
        }

        impl $name {
            const KEYS: &'static [&'static str] = &[$(settings!(@key $field $(, $key)?)),*];
        }
    };
    (@key $field:ident, $key:literal) => { $key };
    (@key $field:ident) => { stringify!($field) };
}

settings! {
/// Top-level configuration structure corresponding to `piperack.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// Maximum number of lines to keep in memory per process.
    pub max_lines: Option<usize>,
    /// Whether to use Unicode symbols in the TUI (default: true).
    pub symbols: Option<bool>,
    /// Whether to use raw output mode (no TUI) (default: false).
    pub raw: Option<bool>,
    /// Template for line prefixes (e.g., "[{name}]").
    pub prefix: Option<String>,
    /// Fixed length for prefixes (padding/truncation).
    pub prefix_length: Option<usize>,
    /// Whether to colorize prefixes in non-TUI output.
    pub prefix_colors: Option<bool>,
    /// Whether to prepend timestamps to log lines.
    pub timestamp: Option<bool>,
    /// Output mode for non-TUI usage ("combined", "grouped", "raw").
    pub output: Option<String>,
    /// Success policy ("first", "last", "all").
    pub success: Option<String>,
    /// Whether to kill all other processes if one exits.
    pub kill_others: Option<bool>,
    /// Whether to kill all other processes if one fails.
    pub kill_others_on_fail: Option<bool>,
    /// Maximum number of restart attempts.
    pub restart_tries: Option<u32>,
    /// Delay in milliseconds before restarting a process.
    pub restart_delay_ms: Option<u64>,
    /// Time to wait after sending SIGINT before escalating (ms).
    pub shutdown_sigint_ms: Option<u64>,
    /// Time to wait after sending SIGTERM before force-killing (ms).
    pub shutdown_sigterm_ms: Option<u64>,
    /// Whether to handle stdin input (default: true).
    pub handle_input: Option<bool>,
    /// Template for log file paths.
    pub log_file: Option<String>,
    /// Watch exclusions relative to the project configuration file.
    pub watch_ignore: Option<Vec<String>>,
    /// List of processes to run.
    pub processes: Vec<ProcessConfig> => "process",
}
}

settings! {
/// Configuration for a single process.
#[derive(Debug, Clone, Deserialize)]
pub struct ProcessConfig {
    /// Display name of the process.
    pub name: String,
    /// Command to execute.
    pub cmd: String,
    /// Working directory for the process.
    pub cwd: Option<String>,
    /// Color override for the process name in logs.
    pub color: Option<String>,
    /// Environment variables to set for the process.
    pub env: Option<HashMap<String, String>>,
    /// Whether to restart the process if it fails.
    pub restart_on_fail: Option<bool>,
    pub fail_on_zero: Option<bool>,
    pub restart_ignores_deps: Option<bool>,
    pub restart_with_deps: Option<bool>,
    /// Whether to automatically follow the logs of this process (default: true).
    pub follow: Option<bool>,
    /// Command to run before starting the main process.
    pub pre_cmd: Option<String>,
    /// List of file paths or patterns to watch for changes.
    pub watch: Option<Vec<String>>,
    /// List of patterns to ignore when watching.
    pub watch_ignore: Option<Vec<String>>,
    /// Whether to skip Git-ignored paths when watching (default: true).
    pub watch_ignore_gitignore: Option<bool>,
    /// Debounce interval in milliseconds for watch events.
    pub watch_debounce_ms: Option<u64>,
    /// List of process names this process depends on.
    pub depends_on: Option<Vec<String>>,
    /// Readiness check configuration.
    pub ready_check: Option<ReadinessCheck>,
    pub ready_timeout_ms: Option<u64>,
    pub health_check: Option<HealthCheck>,
    pub health_interval_ms: Option<u64>,
    pub health_timeout_ms: Option<u64>,
    pub health_retries: Option<u32>,
    /// Tags for grouping processes.
    pub tags: Option<Vec<String>>,
}
}

/// Configuration for process readiness checks.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessCheck {
    /// Wait for a TCP port to accept connections.
    Tcp(u16),
    /// Wait for a specific duration (milliseconds).
    Delay(u64),
    /// Wait for a log line matching a regex.
    Log(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthCheck {
    Tcp(u16),
    Http(String),
    /// A trusted local manifest command, using the same execution rules as `cmd`.
    Cmd(String),
}

#[derive(Debug, Clone)]
pub struct HealthSettings {
    pub check: HealthCheck,
    pub interval_ms: u64,
    pub timeout_ms: u64,
    pub retries: u32,
}

pub const DEFAULT_READY_TIMEOUT_MS: u64 = 60_000;

pub struct ConfigWarning {
    pub process: Option<String>,
    pub message: String,
}

/// Loads configuration and reports keys that Piperack did not recognize.
pub fn load_config(path: &Path) -> Result<(Config, Vec<ConfigWarning>)> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read config file {}", path.display()))?;
    let config: Config = toml::from_str(&raw)
        .with_context(|| format!("failed to parse config file {}", path.display()))?;
    let raw: toml::Table = toml::from_str(&raw)?;
    let mut warnings = Vec::new();
    for key in raw
        .keys()
        .filter(|key| !Config::KEYS.contains(&key.as_str()))
    {
        warnings.push(unknown_option(None, key, Config::KEYS));
    }
    if let Some(processes) = raw.get("process").and_then(toml::Value::as_array) {
        for (entry, process) in processes.iter().zip(&config.processes) {
            if let Some(table) = entry.as_table() {
                for key in table
                    .keys()
                    .filter(|key| !ProcessConfig::KEYS.contains(&key.as_str()))
                {
                    warnings.push(unknown_option(
                        Some(&process.name),
                        key,
                        ProcessConfig::KEYS,
                    ));
                }
            }
        }
    }
    Ok((config, warnings))
}

fn unknown_option(process: Option<&str>, key: &str, known: &[&str]) -> ConfigWarning {
    let location = process.map_or_else(
        || "configuration".to_string(),
        |name| format!("process {name:?}"),
    );
    let mut message = format!("warning: {location}: unknown option {key:?} is ignored");
    if process.is_some() && Config::KEYS.contains(&key) {
        message.push_str("; move this global option before the first [[process]]");
    } else if let Some((_, closest)) = known
        .iter()
        .map(|&candidate| (edit_distance(key, candidate), candidate))
        .filter(|&(distance, _)| distance <= 2)
        .min()
    {
        message.push_str(&format!("; did you mean {closest:?}?"));
    }
    ConfigWarning {
        process: process.map(str::to_owned),
        message,
    }
}

fn edit_distance(input: &str, candidate: &str) -> usize {
    let mut previous: Vec<_> = (0..=candidate.len()).collect();
    let mut row = vec![0; previous.len()];
    for (i, byte) in input.bytes().enumerate() {
        row[0] = i + 1;
        for (j, expected) in candidate.bytes().enumerate() {
            row[j + 1] = (previous[j] + usize::from(byte != expected))
                .min(previous[j + 1] + 1)
                .min(row[j] + 1);
        }
        std::mem::swap(&mut row, &mut previous);
    }
    previous[candidate.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_optional_fields() {
        let raw = r#"
max_lines = 200
symbols = false
raw = true
prefix = "[{name}]"
prefix_length = 12
prefix_colors = true
timestamp = true
output = "combined"
success = "all"
kill_others = true
kill_others_on_fail = false
restart_tries = 3
restart_delay_ms = 250
shutdown_sigint_ms = 800
shutdown_sigterm_ms = 800
handle_input = true
log_file = "logs/{name}.log"

[[process]]
name = "api"
cmd = "cargo run"
pre_cmd = "pnpm i"
restart_on_fail = true
follow = false
watch = ["src", "Cargo.toml"]
watch_ignore = ["target", "**/*.log"]
watch_ignore_gitignore = true
watch_debounce_ms = 150

[[process]]
name = "web"
cmd = "pnpm dev"
"#;
        let config: Config = toml::from_str(raw).unwrap();
        assert_eq!(config.max_lines, Some(200));
        assert_eq!(config.symbols, Some(false));
        assert_eq!(config.raw, Some(true));
        assert_eq!(config.prefix.as_deref(), Some("[{name}]"));
        assert_eq!(config.prefix_length, Some(12));
        assert_eq!(config.prefix_colors, Some(true));
        assert_eq!(config.timestamp, Some(true));
        assert_eq!(config.output.as_deref(), Some("combined"));
        assert_eq!(config.success.as_deref(), Some("all"));
        assert_eq!(config.kill_others, Some(true));
        assert_eq!(config.kill_others_on_fail, Some(false));
        assert_eq!(config.restart_tries, Some(3));
        assert_eq!(config.restart_delay_ms, Some(250));
        assert_eq!(config.shutdown_sigint_ms, Some(800));
        assert_eq!(config.shutdown_sigterm_ms, Some(800));
        assert_eq!(config.handle_input, Some(true));
        assert_eq!(config.log_file.as_deref(), Some("logs/{name}.log"));
        assert_eq!(config.processes.len(), 2);
        assert_eq!(config.processes[0].restart_on_fail, Some(true));
        assert_eq!(config.processes[0].follow, Some(false));
    }
}
