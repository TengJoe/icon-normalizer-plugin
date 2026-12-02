use crate::errors::{ProtocolError, Result};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const MARKER: &str = "icon-normalizer-owned-v1\n";
pub const MARKER_FILE: &str = ".icon-normalizer-owned";
pub const MANIFEST_VERSION: u32 = 1;

/// `index.theme` content: fixed-size `Directories` inheriting the source theme.
pub fn theme_index(theme_name: &str, base_theme: &str, sizes: &[u32]) -> Vec<u8> {
    let dirs: Vec<String> = sizes.iter().map(|n| format!("{n}x{n}/apps")).collect();
    let mut text = format!(
        "[Icon Theme]\n\
         Name={theme_name}\n\
         Comment=Normalized application artwork; original theme fallback\n\
         Inherits={base_theme},hicolor\n\
         Directories={}\n",
        dirs.join(",")
    );
    for (n, d) in sizes.iter().zip(dirs.iter()) {
        let _ = write!(
            &mut text,
            "\n[{d}]\nSize={n}\nType=Fixed\nContext=Applications\n"
        );
    }
    text.into_bytes()
}

pub fn write_marker(_theme_dir: &Path) -> Vec<u8> {
    MARKER.as_bytes().to_vec()
}

fn is_executable_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111) != 0,
        Err(_) => false,
    }
}

/// Locate `gtk-update-icon-cache` via `PATH`, falling back to `/usr/bin/gtk-update-icon-cache`.
pub fn cache_binary() -> Option<String> {
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = if dir.as_os_str().is_empty() {
                PathBuf::from(".").join("gtk-update-icon-cache")
            } else {
                dir.join("gtk-update-icon-cache")
            };
            if is_executable_file(&candidate) {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    let fallback = Path::new("/usr/bin/gtk-update-icon-cache");
    if fallback.exists() {
        Some("/usr/bin/gtk-update-icon-cache".to_string())
    } else {
        None
    }
}

/// Filesystem view of the generated overlay theme.
#[derive(Debug, Clone)]
pub struct ThemeDirectory {
    pub dir: PathBuf,
    pub name: String,
}

impl ThemeDirectory {
    pub fn new(theme_dir: impl Into<PathBuf>, theme_name: impl Into<String>) -> Self {
        Self {
            dir: theme_dir.into(),
            name: theme_name.into(),
        }
    }

    /// `Ok(false)` when absent; `Err` when present without a valid ownership marker.
    pub fn owned(&self) -> Result<bool> {
        if !self.dir.exists() {
            return Ok(false);
        }
        let marker = self.dir.join(MARKER_FILE);
        let matches = marker.is_file()
            && fs::read_to_string(&marker).is_ok_and(|content| content == MARKER);
        if !matches {
            return Err(ProtocolError::new(
                "OWNERSHIP_CONFLICT",
                "Generated theme exists but is not owned by this tool",
            ));
        }
        Ok(true)
    }

    /// True if any `*x*/apps/*.png` exists under `self.dir`.
    pub fn has_pngs(&self) -> bool {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.contains('x') {
                continue;
            }
            let apps_dir = entry.path().join("apps");
            let Ok(app_entries) = fs::read_dir(apps_dir) else {
                continue;
            };
            for file in app_entries.flatten() {
                let p = file.path();
                if p.extension().and_then(|e| e.to_str()) == Some("png") && p.is_file() {
                    return true;
                }
            }
        }
        false
    }

    pub fn cache_valid(&self) -> bool {
        if !self.dir.join("index.theme").is_file() {
            return false;
        }
        if !self.has_pngs() {
            return !self.dir.join("icon-theme.cache").exists();
        }
        let Some(binary) = cache_binary() else {
            return false;
        };
        Command::new(&binary)
            .arg("--validate")
            .arg(&self.dir)
            .output()
            .is_ok_and(|out| out.status.success())
    }

    pub fn rebuild(&self) -> Result<()> {
        if !self.has_pngs() {
            let cache = self.dir.join("icon-theme.cache");
            if cache.exists() {
                fs::remove_file(&cache).map_err(|e| {
                    ProtocolError::new("IO_ERROR", format!("Failed to remove stale icon cache: {e}"))
                })?;
            }
            return Ok(());
        }
        let binary = cache_binary().ok_or_else(|| {
            ProtocolError::new("DEPENDENCY_MISSING", "gtk-update-icon-cache not found on PATH")
        })?;
        let output = Command::new(&binary)
            .args(["--force", "--quiet"])
            .arg(&self.dir)
            .output()
            .map_err(|e| {
                ProtocolError::new("IO_ERROR", format!("Failed to run gtk-update-icon-cache: {e}"))
            })?;
        if !output.status.success() || !self.cache_valid() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ProtocolError::new(
                "IO_ERROR",
                format!("Icon cache rebuild failed: {}", stderr.trim()),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_index_matches_format() {
        let bytes = theme_index("DockNormalized", "Yaru", &[16, 256]);
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("Name=DockNormalized\n"));
        assert!(text.contains("Inherits=Yaru,hicolor\n"));
        assert!(text.contains("Directories=16x16/apps,256x256/apps\n"));
        assert!(text.contains("[16x16/apps]\nSize=16\nType=Fixed\nContext=Applications\n"));
    }
}
