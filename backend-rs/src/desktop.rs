use crate::errors::{ProtocolError, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const FLATPAK_EXPORTS: [&str; 1] = ["/var/lib/flatpak/exports/share"];
const SNAP_DESKTOP: &str = "/var/lib/snapd/desktop";

/// Maps a previous desktop entry back to its source state before re-planning.
pub type EntryTransform<'a> =
    &'a mut dyn FnMut(&Path, &HashMap<String, String>) -> Option<HashMap<String, String>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopRef {
    pub desktop_id: String,
    pub desktop_path: String,
    pub name: String,
    pub visibility: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanCounters {
    pub effective_entries: usize,
    pub shadowed_entries: usize,
    pub not_application: usize,
    pub hidden: usize,
    pub no_display: usize,
    pub only_show_in_other_desktop: usize,
    pub not_show_in_current_desktop: usize,
    pub tryexec_missing: usize,
    pub invalid_exec: usize,
    pub exec_missing: usize,
    pub missing_icon_field: usize,
    pub visible: usize,
}

impl ScanCounters {
    pub fn as_map(&self) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for (k, v) in [
            ("effective_entries", self.effective_entries),
            ("shadowed_entries", self.shadowed_entries),
            ("not_application", self.not_application),
            ("hidden", self.hidden),
            ("no_display", self.no_display),
            ("only_show_in_other_desktop", self.only_show_in_other_desktop),
            (
                "not_show_in_current_desktop",
                self.not_show_in_current_desktop,
            ),
            ("tryexec_missing", self.tryexec_missing),
            ("invalid_exec", self.invalid_exec),
            ("exec_missing", self.exec_missing),
            ("missing_icon_field", self.missing_icon_field),
            ("visible", self.visible),
        ] {
            if v > 0 {
                out.insert(k.to_string(), v);
            }
        }
        out
    }

    fn increment(&mut self, status: &str) {
        match status {
            "hidden" => self.hidden += 1,
            "no_display" => self.no_display += 1,
            "only_show_in_other_desktop" => self.only_show_in_other_desktop += 1,
            "not_show_in_current_desktop" => self.not_show_in_current_desktop += 1,
            "tryexec_missing" => self.tryexec_missing += 1,
            "invalid_exec" => self.invalid_exec += 1,
            "exec_missing" => self.exec_missing += 1,
            "visible" => self.visible += 1,
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanError {
    pub desktop_path: String,
    pub error: String,
}

#[derive(Debug, Clone, Default)]
pub struct DesktopScanResult {
    pub grouped: BTreeMap<String, Vec<DesktopRef>>,
    pub counts: BTreeMap<String, usize>,
    pub errors: Vec<ScanError>,
}

/// XDG application directories in shadowing order (first hit wins).
pub fn application_roots(
    home: &Path,
    data_dirs: Option<&str>,
    extra_dirs: Option<&[PathBuf]>,
) -> Vec<PathBuf> {
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let mut dirs = vec![data_home];
    let dir_source = data_dirs.unwrap_or("/usr/local/share:/usr/share");
    for part in dir_source.split(':').filter(|p| !p.is_empty()) {
        dirs.push(PathBuf::from(part));
    }
    dirs.push(home.join(".local/share/flatpak/exports/share"));
    for p in FLATPAK_EXPORTS {
        dirs.push(PathBuf::from(p));
    }
    dirs.push(PathBuf::from(SNAP_DESKTOP));
    if let Some(extras) = extra_dirs {
        dirs.extend(extras.iter().cloned());
    }
    let mut unique: Vec<PathBuf> = Vec::with_capacity(dirs.len());
    for d in dirs {
        if !unique.contains(&d) {
            unique.push(d);
        }
    }
    unique.into_iter().map(|d| d.join("applications")).collect()
}

fn is_executable_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111) != 0,
        Err(_) => false,
    }
}

/// Locate an executable on PATH (or directly when `cmd` contains `/`).
pub fn which(cmd: &str) -> Option<String> {
    if cmd.is_empty() {
        return None;
    }
    if cmd.contains('/') {
        let p = Path::new(cmd);
        return if is_executable_file(p) {
            Some(cmd.to_string())
        } else {
            None
        };
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = if dir.as_os_str().is_empty() {
            PathBuf::from(".").join(cmd)
        } else {
            dir.join(cmd)
        };
        if is_executable_file(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn which_cached(cmd: &str, cache: Option<&mut HashMap<String, Option<String>>>) -> Option<String> {
    match cache {
        None => which(cmd),
        Some(map) => {
            if let Some(cached) = map.get(cmd) {
                return cached.clone();
            }
            let found = which(cmd);
            map.insert(cmd.to_string(), found.clone());
            found
        }
    }
}

/// Split a command string using POSIX `shlex.split(..., posix=True, comments=False)` rules.
pub fn shlex_split(input: &str) -> std::result::Result<Vec<String>, &'static str> {
    #[derive(Copy, Clone, Eq, PartialEq)]
    enum State {
        Unquoted,
        SingleQuoted,
        DoubleQuoted,
    }

    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut state = State::Unquoted;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match state {
            State::Unquoted => match ch {
                ' ' | '\t' | '\n' | '\r' => {
                    if has_token {
                        args.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                '\\' => {
                    let next = chars.next().ok_or("No escaped character")?;
                    current.push(next);
                    has_token = true;
                }
                '\'' => {
                    state = State::SingleQuoted;
                    has_token = true;
                }
                '"' => {
                    state = State::DoubleQuoted;
                    has_token = true;
                }
                _ => {
                    current.push(ch);
                    has_token = true;
                }
            },
            State::SingleQuoted => {
                if ch == '\'' {
                    state = State::Unquoted;
                } else {
                    current.push(ch);
                }
            }
            State::DoubleQuoted => match ch {
                '"' => {
                    state = State::Unquoted;
                }
                '\\' => match chars.peek().copied() {
                    Some('"') | Some('\\') => {
                        current.push(chars.next().expect("peeked char"));
                    }
                    Some(_) => {
                        current.push('\\');
                    }
                    None => return Err("No closing quotation"),
                },
                _ => current.push(ch),
            },
        }
    }

    if state != State::Unquoted {
        return Err("No closing quotation");
    }
    if has_token {
        args.push(current);
    }
    Ok(args)
}

/// Classify a desktop entry for the current desktop; `"visible"` means visible.
pub fn entry_visibility(
    entry: &HashMap<String, String>,
    desktop: &str,
    mut which_cache: Option<&mut HashMap<String, Option<String>>>,
) -> &'static str {
    if entry
        .get("Hidden")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return "hidden";
    }
    if entry
        .get("NoDisplay")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return "no_display";
    }
    let active: HashSet<&str> = desktop.split(':').collect();
    let only: Vec<&str> = entry
        .get("OnlyShowIn")
        .map(|s| s.split(';').filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let deny: Vec<&str> = entry
        .get("NotShowIn")
        .map(|s| s.split(';').filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    if !only.is_empty() && !only.iter().any(|item| active.contains(item)) {
        return "only_show_in_other_desktop";
    }
    if deny.iter().any(|item| active.contains(item)) {
        return "not_show_in_current_desktop";
    }

    if let Some(try_exec) = entry.get("TryExec").filter(|s| !s.is_empty())
        && which_cached(try_exec, which_cache.as_deref_mut()).is_none()
    {
        return "tryexec_missing";
    }

    let exec_val = entry.get("Exec").map(String::as_str).unwrap_or("");
    let argv = match shlex_split(exec_val) {
        Ok(parts) => parts,
        Err(_) => return "invalid_exec",
    };
    if let Some(bin) = argv.first()
        && which_cached(bin, which_cache).is_none()
    {
        return "exec_missing";
    }
    if argv.is_empty()
        && !entry
            .get("DBusActivatable")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return "exec_missing";
    }
    "visible"
}

/// Parse the main `[Desktop Entry]` section of a `.desktop` byte blob.
///
/// Mirrors Python `configparser.ConfigParser(interpolation=None, strict=False)`
/// with case-sensitive keys (`optionxform = str`), supporting localized keys,
/// continuation lines, and duplicate `[Desktop Entry]` sections.
pub fn read_desktop_section(data: &[u8]) -> Result<HashMap<String, String>> {
    let text = std::str::from_utf8(data)
        .map_err(|e| ProtocolError::new("INVALID_CONFIG", format!("Invalid UTF-8 in desktop file: {e}")))?;

    let mut entry: HashMap<String, String> = HashMap::new();
    let mut in_main = false;
    let mut seen_main = false;
    let mut last_key: Option<String> = None;

    for raw_line in text.lines() {
        let stripped = raw_line.trim();
        if stripped.is_empty() || stripped.starts_with('#') || stripped.starts_with(';') {
            continue;
        }
        if stripped.starts_with('[') && stripped.ends_with(']') {
            let section = &stripped[1..stripped.len() - 1];
            if section == "Desktop Entry" {
                in_main = true;
                seen_main = true;
            } else {
                in_main = false;
            }
            last_key = None;
            continue;
        }
        if raw_line.starts_with(' ') || raw_line.starts_with('\t') {
            if in_main {
                if let Some(ref key) = last_key
                    && let Some(existing) = entry.get_mut(key)
                {
                    existing.push('\n');
                    existing.push_str(stripped);
                    continue;
                }
                return Err(ProtocolError::new(
                    "INVALID_CONFIG",
                    format!("Orphan continuation line in [Desktop Entry]: {raw_line}"),
                ));
            }
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = raw_line.split_once('=').or_else(|| raw_line.split_once(':')) else {
            return Err(ProtocolError::new(
                "INVALID_CONFIG",
                format!("Malformed line in [Desktop Entry]: {raw_line}"),
            ));
        };
        let key = k.trim().to_string();
        let val = v.trim().to_string();
        entry.insert(key.clone(), val);
        last_key = Some(key);
    }

    if !seen_main {
        return Err(ProtocolError::new(
            "INVALID_CONFIG",
            "Missing [Desktop Entry] section",
        ));
    }
    Ok(entry)
}

fn is_main_icon_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("Icon") else {
        return false;
    };
    let trimmed = rest.trim_start();
    trimmed.starts_with('=')
}

/// Replace the main `Icon=` only; retain actions, locales, `Exec`, and formatting.
pub fn rewrite_icon_line(data: &[u8], icon: &str) -> Result<Vec<u8>> {
    if icon.contains('\n') || icon.contains('\r') {
        return Err(ProtocolError::new("INVALID_CONFIG", "Invalid icon field"));
    }
    let text = std::str::from_utf8(data)
        .map_err(|e| ProtocolError::new("INVALID_CONFIG", format!("Invalid UTF-8 in desktop file: {e}")))?;

    let mut out = String::with_capacity(text.len() + icon.len());
    let mut main = false;
    let mut found = false;

    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            main = trimmed == "[Desktop Entry]";
            out.push_str(line);
        } else if main && is_main_icon_line(line) {
            let end = if line.ends_with("\r\n") {
                "\r\n"
            } else if line.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            out.push_str("Icon=");
            out.push_str(icon);
            out.push_str(end);
            found = true;
        } else {
            out.push_str(line);
        }
    }

    if !found {
        return Err(ProtocolError::new(
            "INVALID_CONFIG",
            "Main desktop section has no Icon=",
        ));
    }
    Ok(out.into_bytes())
}

fn collect_desktop_files_sorted(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ftype) = entry.file_type() else {
                continue;
            };
            if ftype.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("desktop") && path.is_file()
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Group visible desktop entries by their `Icon` value.
pub fn collect_desktop_entries(
    desktop: &str,
    home: &Path,
    mut entry_transform: Option<EntryTransform<'_>>,
    application_dirs: Option<&[PathBuf]>,
    data_dirs: Option<&str>,
) -> DesktopScanResult {
    let roots: Vec<PathBuf> = match application_dirs {
        Some(dirs) => dirs.to_vec(),
        None => application_roots(home, data_dirs, None),
    };

    let mut seen: HashSet<String> = HashSet::new();
    let mut grouped: BTreeMap<String, Vec<DesktopRef>> = BTreeMap::new();
    let mut counts = ScanCounters::default();
    let mut errors: Vec<ScanError> = Vec::new();
    let mut which_cache: HashMap<String, Option<String>> = HashMap::new();

    for root in roots {
        if !root.exists() {
            continue;
        }
        for path in collect_desktop_files_sorted(&root) {
            let Ok(rel) = path.strip_prefix(&root) else {
                continue;
            };
            let app_id = rel.to_string_lossy().replace('/', "-");
            if seen.contains(&app_id) {
                counts.shadowed_entries += 1;
                continue;
            }
            seen.insert(app_id.clone());
            counts.effective_entries += 1;

            let mut entry = match fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| {
                read_desktop_section(&bytes).map_err(|e| e.message)
            }) {
                Ok(parsed) => parsed,
                Err(err_msg) => {
                    errors.push(ScanError {
                        desktop_path: path.to_string_lossy().into_owned(),
                        error: err_msg,
                    });
                    continue;
                }
            };

            if let Some(transform) = entry_transform.as_mut() {
                match transform(&path, &entry) {
                    Some(transformed) => entry = transformed,
                    None => continue,
                }
            }

            if entry.get("Type").map(String::as_str) != Some("Application") {
                counts.not_application += 1;
                continue;
            }

            let status = entry_visibility(&entry, desktop, Some(&mut which_cache));
            counts.increment(status);
            if status == "hidden" || status == "no_display" {
                continue;
            }

            let icon = entry.get("Icon").map(|s| s.trim()).unwrap_or("");
            if icon.is_empty() {
                counts.missing_icon_field += 1;
                continue;
            }

            let desktop_ref = DesktopRef {
                desktop_id: app_id.clone(),
                desktop_path: path.to_string_lossy().into_owned(),
                name: entry.get("Name").cloned().unwrap_or(app_id),
                visibility: status.to_string(),
            };
            grouped
                .entry(icon.to_string())
                .or_default()
                .push(desktop_ref);
        }
    }

    DesktopScanResult {
        grouped,
        counts: counts.as_map(),
        errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shlex_handles_quotes_and_escapes() {
        assert_eq!(
            shlex_split(r#"/usr/bin/env FOO="bar baz" 'my cmd' a\ b"#).unwrap(),
            vec!["/usr/bin/env", "FOO=bar baz", "my cmd", "a b"]
        );
        assert!(shlex_split(r#""unterminated"#).is_err());
    }

    #[test]
    fn rewrite_icon_line_preserves_actions_and_crlf() {
        let original = b"[Desktop Entry]\r\nType=Application\r\nIcon=old-icon\r\n\n[Desktop Action Extra]\nIcon=action-untouched\n";
        let rewritten = rewrite_icon_line(original, "new-icon").unwrap();
        let text = std::str::from_utf8(&rewritten).unwrap();
        assert!(text.contains("Icon=new-icon\r\n"));
        assert!(text.contains("Icon=action-untouched\n"));
    }

    #[test]
    fn read_desktop_section_handles_continuation_and_duplicate_section() {
        let dup = b"[Desktop Entry]\nType=Application\nExec=/usr/bin/true\n  --flag\nIcon=first\n[Desktop Entry]\nIcon=second\n";
        let parsed = read_desktop_section(dup).unwrap();
        assert_eq!(parsed.get("Icon").map(String::as_str), Some("second"));
        assert_eq!(
            shlex_split(parsed.get("Exec").unwrap()).unwrap(),
            vec!["/usr/bin/true", "--flag"]
        );
    }
}
