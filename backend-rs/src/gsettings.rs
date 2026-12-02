use crate::errors::{ProtocolError, Result};
use crate::policy::sha_hex;
use serde_json::Value;
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const SCHEMA: &str = "org.gnome.desktop.interface";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

pub trait ThemeSettings {
    fn get_string(&self, key: &str) -> Result<String>;
    fn set_string(&self, key: &str, value: &str) -> Result<bool>;
    fn describe(&self) -> &'static str {
        "ThemeSettings"
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CliThemeSettings;

fn strip_gsettings_quotes(raw: &str) -> String {
    let value = raw.trim();
    if value.len() >= 2
        && ((value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"')))
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn run_gsettings(args: &[&str], timeout: Duration) -> Option<Output> {
    let mut child = Command::new("gsettings")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn gsettings_get_cli(key: &str, timeout: Duration) -> Option<String> {
    if key == "icon-theme"
        && let Ok(test_val) = env::var("ICON_NORMALIZER_TEST_ICON_THEME")
    {
        let trimmed = test_val.trim();
        if !trimmed.is_empty() {
            return Some(strip_gsettings_quotes(trimmed));
        }
    }
    let out = run_gsettings(&["get", SCHEMA, key], timeout)?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Some(strip_gsettings_quotes(&stdout))
}

impl ThemeSettings for CliThemeSettings {
    fn get_string(&self, key: &str) -> Result<String> {
        gsettings_get_cli(key, DEFAULT_TIMEOUT).ok_or_else(|| {
            ProtocolError::new("IO_ERROR", format!("gsettings get {SCHEMA} {key} failed"))
        })
    }

    fn set_string(&self, key: &str, value: &str) -> Result<bool> {
        let Some(out) = run_gsettings(&["set", SCHEMA, key, value], DEFAULT_TIMEOUT) else {
            return Err(ProtocolError::new(
                "IO_ERROR",
                format!("gsettings set {SCHEMA} {key} unavailable or timed out"),
            ));
        };
        Ok(out.status.success())
    }

    fn describe(&self) -> &'static str {
        "CliThemeSettings"
    }
}

/// Return a `CliThemeSettings` handle when `gsettings` (or test env override) is usable.
pub fn load_interface_settings() -> Option<CliThemeSettings> {
    if env::var("ICON_NORMALIZER_TEST_ICON_THEME")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return Some(CliThemeSettings);
    }
    if run_gsettings(&["--version"], Duration::from_secs(2)).is_some() {
        return Some(CliThemeSettings);
    }
    None
}

/// Read the current icon theme via the `gsettings` CLI; `None` when unavailable.
pub fn read_icon_theme_cli() -> Option<String> {
    gsettings_get_cli("icon-theme", DEFAULT_TIMEOUT)
}

/// Activate an icon theme via `gsettings` CLI with synchronous read-back confirmation.
pub fn set_icon_theme(theme: &str) -> Result<String> {
    set_icon_theme_on(&CliThemeSettings, theme)
}

/// Activate an icon theme on any `ThemeSettings` implementation with read-back confirmation.
pub fn set_icon_theme_on(settings: &dyn ThemeSettings, theme: &str) -> Result<String> {
    if !settings.set_string("icon-theme", theme)? {
        return Err(ProtocolError::new(
            "IO_ERROR",
            "GSettings refused theme activation",
        ));
    }
    let readback = settings.get_string("icon-theme")?;
    if readback != theme {
        return Err(ProtocolError::new(
            "IO_ERROR",
            "Theme activation was not confirmed",
        ));
    }
    Ok(readback)
}

pub fn current_icon_theme(settings: Option<&dyn ThemeSettings>) -> Option<String> {
    if let Some(s) = settings {
        return s.get_string("icon-theme").ok();
    }
    read_icon_theme_cli()
}

/// Read current color scheme via `gsettings` CLI (`"default"`, `"prefer-dark"`, `"prefer-light"`).
pub fn read_color_scheme_cli() -> String {
    match gsettings_get_cli("color-scheme", DEFAULT_TIMEOUT) {
        Some(v) if !v.is_empty() => v,
        _ => "default".to_string(),
    }
}

pub fn current_color_scheme(settings: Option<&dyn ThemeSettings>) -> String {
    if let Some(s) = settings {
        return s
            .get_string("color-scheme")
            .unwrap_or_else(|_| "default".to_string());
    }
    read_color_scheme_cli()
}

/// Unknown/missing accent support preserves an empty string.
pub fn current_accent_color(settings: Option<&dyn ThemeSettings>) -> String {
    if let Some(s) = settings {
        return s.get_string("accent-color").unwrap_or_default();
    }
    gsettings_get_cli("accent-color", DEFAULT_TIMEOUT).unwrap_or_default()
}

/// Theme to inherit by default: the current one (excluding `DockNormalized`), then `"hicolor"`.
pub fn default_base_theme(settings: Option<&dyn ThemeSettings>) -> String {
    if let Some(theme) = current_icon_theme(settings) {
        let trimmed = theme.trim();
        if !trimmed.is_empty() && trimmed != "DockNormalized" {
            return theme;
        }
    }
    "hicolor".to_string()
}

pub fn describe_settings(settings: Option<&dyn ThemeSettings>) -> &'static str {
    settings.map_or("None", |s| s.describe())
}

fn safe_path(path: &Path) -> Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|e| ProtocolError::new("IO_ERROR", format!("cwd failed: {e}")))?
            .join(path)
    };
    let mut cur = Some(abs.as_path());
    while let Some(candidate) = cur {
        match fs::symlink_metadata(candidate) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(ProtocolError::new(
                    "IO_ERROR",
                    format!("Refusing to write through symlink: {}", candidate.display()),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(ProtocolError::new(
                    "IO_ERROR",
                    format!("Failed to inspect {}: {e}", candidate.display()),
                ));
            }
        }
        cur = candidate.parent();
    }
    Ok(abs)
}

fn durable_unlink(path: &Path) -> Result<()> {
    let abs = safe_path(path)?;
    match fs::remove_file(&abs) {
        Ok(()) => {
            if let Some(parent) = abs.parent()
                && let Ok(dir) = fs::File::open(parent)
            {
                let _ = dir.sync_all();
            }
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ProtocolError::new(
            "IO_ERROR",
            format!("Failed to unlink {}: {e}", abs.display()),
        )),
    }
}

/// Finish activation or compensate an interrupted revert after file recovery.
pub fn finish_pending_theme(
    settings: Option<&dyn ThemeSettings>,
    pending_path: &Path,
    manifest_path: &Path,
) -> Result<()> {
    let raw = fs::read_to_string(pending_path).map_err(|e| {
        ProtocolError::new(
            "RECOVERY_REQUIRED",
            format!("Failed to read theme recovery journal: {e}"),
        )
    })?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| {
        ProtocolError::new(
            "RECOVERY_REQUIRED",
            format!("Invalid theme recovery journal JSON: {e}"),
        )
    })?;

    let stage = data.get("stage").and_then(Value::as_str);
    let target = match stage {
        Some("files_committed") => data
            .get("activate_theme")
            .and_then(Value::as_str)
            .map(str::to_string),
        Some("revert_prepared") => {
            let digest = if manifest_path.exists() {
                let bytes = fs::read(manifest_path).map_err(|e| {
                    ProtocolError::new(
                        "RECOVERY_REQUIRED",
                        format!("Failed to read manifest during theme recovery: {e}"),
                    )
                })?;
                Some(sha_hex(&bytes))
            } else {
                None
            };
            let after_sha = data.get("manifest_after_sha").and_then(Value::as_str);
            let before_sha = data.get("manifest_before_sha").and_then(Value::as_str);
            if digest.as_deref() == after_sha {
                data.get("restore_theme")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            } else if digest.as_deref() == before_sha {
                data.get("previous_theme")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            } else {
                return Err(ProtocolError::new(
                    "RECOVERY_REQUIRED",
                    "Manifest changed externally during theme recovery",
                ));
            }
        }
        _ => {
            return Err(ProtocolError::new(
                "RECOVERY_REQUIRED",
                "Unknown theme recovery journal stage",
            ));
        }
    };

    let target = target.filter(|t| !t.is_empty()).ok_or_else(|| {
        ProtocolError::new("RECOVERY_REQUIRED", "Invalid theme recovery target")
    })?;

    let settings = settings.ok_or_else(|| {
        ProtocolError::new(
            "IO_ERROR",
            "GSettings unavailable; theme recovery journal retained",
        )
    })?;

    if let Some(guard_val) = data.get("only_if_current_theme")
        && !guard_val.is_null()
    {
        let guard = guard_val
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ProtocolError::new("RECOVERY_REQUIRED", "Invalid theme activation guard")
            })?;
        let current = current_icon_theme(Some(settings));
        if current.as_deref() != Some(guard) && current.as_deref() != Some(target.as_str()) {
            durable_unlink(pending_path)?;
            return Ok(());
        }
    }

    set_icon_theme_on(settings, &target)?;
    durable_unlink(pending_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockSettings {
        theme: RefCell<String>,
        scheme: String,
        accent: String,
    }

    impl ThemeSettings for MockSettings {
        fn get_string(&self, key: &str) -> Result<String> {
            match key {
                "icon-theme" => Ok(self.theme.borrow().clone()),
                "color-scheme" => Ok(self.scheme.clone()),
                "accent-color" => Ok(self.accent.clone()),
                _ => Ok(String::new()),
            }
        }

        fn set_string(&self, key: &str, value: &str) -> Result<bool> {
            if key == "icon-theme" {
                *self.theme.borrow_mut() = value.to_string();
            }
            Ok(true)
        }
    }

    #[test]
    fn strip_quotes_and_default_base() {
        assert_eq!(strip_gsettings_quotes("'Yaru-blue'\n"), "Yaru-blue");
        let mock = MockSettings {
            theme: RefCell::new("DockNormalized".to_string()),
            scheme: "prefer-dark".to_string(),
            accent: "teal".to_string(),
        };
        assert_eq!(default_base_theme(Some(&mock)), "hicolor");
        assert_eq!(current_color_scheme(Some(&mock)), "prefer-dark");
        assert_eq!(current_accent_color(Some(&mock)), "teal");
    }
}
