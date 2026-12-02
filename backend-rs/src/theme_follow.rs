use crate::errors::{ProtocolError, Result};
use crate::policy::Policy;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub const YARU_ACCENTS: [(&str, &str); 10] = [
    ("blue", "blue"),
    ("teal", "prussiangreen"),
    ("green", "olive"),
    ("yellow", "yellow"),
    ("orange", ""),
    ("red", "red"),
    ("pink", "magenta"),
    ("purple", "purple"),
    ("slate", "sage"),
    ("brown", "wartybrown"),
];

fn yaru_accent_color(accent: &str) -> Option<&'static str> {
    YARU_ACCENTS
        .iter()
        .find_map(|&(k, v)| if k == accent { Some(v) } else { None })
}

/// Return XDG icon search paths without constructing a `Gtk.IconTheme`.
pub fn default_icon_search_paths(home: &Path) -> Vec<String> {
    if let Ok(override_val) = env::var("ICON_NORMALIZER_ICON_SEARCH_PATH")
        && !override_val.is_empty()
    {
        return override_val
            .split(':')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
    }

    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let data_dirs = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());

    let mut candidates = Vec::new();
    candidates.push(home.join(".icons"));
    candidates.push(data_home.join("icons"));
    for p in data_dirs.split(':').filter(|p| !p.is_empty()) {
        candidates.push(PathBuf::from(p).join("icons"));
    }
    candidates.push(PathBuf::from("/usr/share/pixmaps"));

    let mut seen = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let text = candidate.to_string_lossy().into_owned();
        if !seen.contains(&text) {
            seen.push(text);
        }
    }
    seen
}

/// Parse a theme name into `(stem, separator, variant_type)` where `variant_type` is `"dark"`, `"light"`, or `None`.
pub fn parse_theme_variant(theme_name: &str) -> (String, Option<String>, Option<String>) {
    for (suffix, variant) in [
        ("dark", "dark"),
        ("black", "dark"),
        ("light", "light"),
        ("white", "light"),
    ] {
        let total = 1 + suffix.len();
        if theme_name.len() >= total && theme_name.is_char_boundary(theme_name.len() - total) {
            let split_idx = theme_name.len() - total;
            let tail = &theme_name[split_idx..];
            let sep = &tail[..1];
            let word = &tail[1..];
            if (sep == "-" || sep == "_") && word.eq_ignore_ascii_case(suffix) {
                return (
                    theme_name[..split_idx].to_string(),
                    Some(sep.to_string()),
                    Some(variant.to_string()),
                );
            }
        }
    }
    (theme_name.to_string(), None, None)
}

fn is_theme_installed(name: &str, search_paths: &[String]) -> bool {
    search_paths
        .iter()
        .any(|root| Path::new(root).join(name).join("index.theme").is_file())
}

/// Find the best matching sibling theme for the given color scheme preference.
pub fn resolve_variant(base_theme: &str, prefer_dark: bool, search_paths: &[String]) -> String {
    resolve_variant_with(base_theme, prefer_dark, |name| {
        is_theme_installed(name, search_paths)
    })
}

pub fn resolve_variant_with<F>(
    base_theme: &str,
    prefer_dark: bool,
    mut is_installed: F,
) -> String
where
    F: FnMut(&str) -> bool,
{
    if base_theme.is_empty() {
        return String::new();
    }
    let (stem, sep_opt, variant) = parse_theme_variant(base_theme);
    let sep = sep_opt.as_deref().unwrap_or("-");

    let candidates: Vec<String> = if prefer_dark {
        if variant.as_deref() == Some("dark") {
            return base_theme.to_string();
        }
        vec![
            format!("{stem}{sep}dark"),
            format!("{stem}{sep}Dark"),
            format!("{stem}{sep}DARK"),
            format!("{stem}_dark"),
            format!("{stem}_Dark"),
            format!("{stem}-dark"),
            format!("{stem}-Dark"),
        ]
    } else {
        if variant.as_deref() == Some("light") {
            return base_theme.to_string();
        }
        vec![
            stem.clone(),
            format!("{stem}{sep}light"),
            format!("{stem}{sep}Light"),
            format!("{stem}{sep}LIGHT"),
            format!("{stem}_light"),
            format!("{stem}_Light"),
            format!("{stem}-light"),
            format!("{stem}-Light"),
        ]
    };

    let mut seen = HashSet::new();
    for candidate in candidates {
        if candidate != base_theme && seen.insert(candidate.clone()) && is_installed(&candidate) {
            return candidate;
        }
    }
    base_theme.to_string()
}

/// Follow GNOME accents only within the installed, standard Yaru family.
pub fn resolve_system_variant(
    base_theme: &str,
    prefer_dark: bool,
    accent: &str,
    search_paths: &[String],
) -> String {
    let (stem, _, _) = parse_theme_variant(base_theme);
    let is_yaru = stem == "Yaru"
        || YARU_ACCENTS
            .iter()
            .any(|&(_, val)| !val.is_empty() && stem == format!("Yaru-{val}"));
    if is_yaru && let Some(color) = yaru_accent_color(accent) {
        let color_part = if color.is_empty() {
            String::new()
        } else {
            format!("-{color}")
        };
        let dark_part = if prefer_dark { "-dark" } else { "" };
        let target = format!("Yaru{color_part}{dark_part}");
        if is_theme_installed(&target, search_paths) {
            return target;
        }
    }
    resolve_variant(base_theme, prefer_dark, search_paths)
}

fn persisted_config_details() -> Map<String, Value> {
    let mut details = Map::new();
    details.insert(
        "reason".to_string(),
        Value::String("PERSISTED_CONFIG_INVALID".to_string()),
    );
    details.insert(
        "file".to_string(),
        Value::String("theme-follow.json".to_string()),
    );
    details
}

fn safe_path(path: &Path) -> std::result::Result<PathBuf, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let mut cur = Some(abs.as_path());
    while let Some(candidate) = cur {
        match fs::symlink_metadata(candidate) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "Refusing to write through symlink: {}",
                    candidate.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        cur = candidate.parent();
    }
    Ok(abs)
}

fn atomic_write(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let abs = safe_path(path).map_err(|e| ProtocolError::new("IO_ERROR", e))?;
    let parent = abs.parent().ok_or_else(|| {
        ProtocolError::new("IO_ERROR", "Target path has no parent directory")
    })?;
    fs::create_dir_all(parent)
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("Failed to create dir: {e}")))?;

    let name = abs
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tmp");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}-{}-{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        file.write_all(data)?;
        file.flush()?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &abs)?;
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(ProtocolError::new(
            "IO_ERROR",
            format!("Atomic write failed for {}: {err}", abs.display()),
        ));
    }
    Ok(())
}

pub fn enabled(state_dir: &Path) -> Result<bool> {
    let path = safe_path(&state_dir.join("theme-follow.json")).map_err(|e| {
        ProtocolError::new("INVALID_CONFIG", format!("theme-follow.json unreadable: {e}"))
            .with_details(persisted_config_details())
    })?;
    if !path.exists() {
        return Ok(true);
    }
    let raw = fs::read_to_string(&path).map_err(|e| {
        ProtocolError::new("INVALID_CONFIG", format!("theme-follow.json unreadable: {e}"))
            .with_details(persisted_config_details())
    })?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| {
        ProtocolError::new("INVALID_CONFIG", format!("theme-follow.json unreadable: {e}"))
            .with_details(persisted_config_details())
    })?;
    let Some(obj) = data.as_object() else {
        return Err(
            ProtocolError::new("INVALID_CONFIG", "theme-follow.json invalid")
                .with_details(persisted_config_details()),
        );
    };
    let valid_version = obj
        .get("schema_version")
        .is_some_and(|v| !v.is_boolean() && v.as_u64() == Some(1));
    let enabled_val = obj.get("enabled").and_then(Value::as_bool);
    match (valid_version, enabled_val) {
        (true, Some(val)) => Ok(val),
        _ => Err(
            ProtocolError::new("INVALID_CONFIG", "theme-follow.json invalid")
                .with_details(persisted_config_details()),
        ),
    }
}

pub fn set_enabled(state_dir: &Path, value: bool) -> Result<()> {
    let document = json!({
        "schema_version": 1,
        "enabled": value,
    });
    let encoded = serde_json::to_string_pretty(&document)
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("JSON serialize failed: {e}")))?;
    atomic_write(&state_dir.join("theme-follow.json"), encoded.as_bytes(), 0o600)
}

fn is_safe_theme_name(theme: &str) -> bool {
    !theme.is_empty()
        && theme.chars().count() <= 128
        && theme != "."
        && theme != ".."
        && theme
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | ' ' | '.' | '+' | '-'))
}

pub fn transition_policy(policy: &Policy, theme: &str, search_paths: &[String]) -> Result<Policy> {
    if !is_safe_theme_name(theme) {
        return Err(ProtocolError::new(
            "INVALID_CONFIG",
            "selected icon theme has an unsafe name",
        ));
    }
    if !is_theme_installed(theme, search_paths) {
        return Err(ProtocolError::new(
            "SOURCE_UNAVAILABLE",
            "selected icon theme is not installed",
        ));
    }
    let mut updated = policy.clone();
    updated.base_theme = theme.to_string();
    Ok(updated)
}

pub fn baseline_document(path: &Path, policy: &Policy, theme: &str) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({
            "icon_theme": theme,
            "config": {
                "policy": policy.to_value(),
            }
        }));
    }
    let raw = fs::read_to_string(path).map_err(|_| {
        ProtocolError::new(
            "RECOVERY_REQUIRED",
            "restore baseline unreadable; theme migration refused",
        )
    })?;
    let mut baseline: Value = serde_json::from_str(&raw).map_err(|_| {
        ProtocolError::new(
            "RECOVERY_REQUIRED",
            "restore baseline unreadable; theme migration refused",
        )
    })?;
    let Some(obj) = baseline.as_object_mut() else {
        return Err(ProtocolError::new(
            "RECOVERY_REQUIRED",
            "restore baseline invalid; theme migration refused",
        ));
    };
    if !obj.get("config").is_some_and(Value::is_object) {
        return Err(ProtocolError::new(
            "RECOVERY_REQUIRED",
            "restore baseline invalid; theme migration refused",
        ));
    }
    obj.insert("icon_theme".to_string(), Value::String(theme.to_string()));
    if let Some(cfg) = obj.get_mut("config").and_then(Value::as_object_mut) {
        cfg.insert("policy".to_string(), policy.to_value());
    }
    Ok(baseline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_resolve_variants() {
        assert_eq!(
            parse_theme_variant("Yaru-blue-dark"),
            ("Yaru-blue".into(), Some("-".into()), Some("dark".into()))
        );
        assert_eq!(
            parse_theme_variant("Custom_Theme_dark"),
            ("Custom_Theme".into(), Some("_".into()), Some("dark".into()))
        );
        assert_eq!(
            parse_theme_variant("Papirus-Light"),
            ("Papirus".into(), Some("-".into()), Some("light".into()))
        );
        assert_eq!(
            parse_theme_variant("Adwaita"),
            ("Adwaita".into(), None, None)
        );

        let installed = ["Papirus", "Papirus-Dark", "Papirus-Light", "Adwaita"];
        assert_eq!(
            resolve_variant_with("Papirus-Light", true, |n| installed.contains(&n)),
            "Papirus-Dark"
        );
        assert_eq!(
            resolve_variant_with("Papirus-Dark", false, |n| installed.contains(&n)),
            "Papirus"
        );
        assert_eq!(
            resolve_variant_with("Adwaita", true, |n| installed.contains(&n)),
            "Adwaita"
        );
    }
}
