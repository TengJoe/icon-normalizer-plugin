use std::env;
use std::path::PathBuf;

pub const THEME_NAME: &str = "DockNormalized";

const ENV_STATE: &str = "ICON_NORMALIZER_STATE";
const ENV_THEME: &str = "ICON_NORMALIZER_THEME";
const ENV_USER_APPS: &str = "ICON_NORMALIZER_USER_APPS";
const ENV_PREVIEW: &str = "ICON_NORMALIZER_PREVIEW";

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn xdg_data_home() -> PathBuf {
    env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"))
}

pub fn xdg_cache_home() -> PathBuf {
    env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"))
}

fn env_path(name: &str, default: PathBuf) -> PathBuf {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or(default)
}

#[derive(Debug, Clone)]
pub struct RuntimePaths {
    pub home: PathBuf,
    pub state_dir: PathBuf,
    pub theme_dir: PathBuf,
    pub theme_name: String,
    pub user_applications: PathBuf,
    pub preview_root: PathBuf,
    pub libexec: PathBuf,
}

impl RuntimePaths {
    pub fn from_environment(libexec: Option<PathBuf>) -> Self {
        let resolved_libexec = libexec.unwrap_or_else(|| {
            env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(PathBuf::from))
                .unwrap_or_else(|| home_dir().join(".local/libexec/icon-normalizer"))
        });
        let home = home_dir();
        Self {
            home: home.clone(),
            state_dir: env_path(ENV_STATE, home.join(".local/state/icon-normalizer")),
            theme_dir: env_path(ENV_THEME, xdg_data_home().join("icons").join(THEME_NAME)),
            theme_name: THEME_NAME.to_string(),
            user_applications: env_path(ENV_USER_APPS, xdg_data_home().join("applications")),
            preview_root: env_path(
                ENV_PREVIEW,
                xdg_cache_home().join("icon-normalizer/previews"),
            ),
            libexec: resolved_libexec,
        }
    }

    pub fn lock_path(&self) -> PathBuf {
        self.state_dir.join("sync.lock")
    }
    pub fn config_path(&self) -> PathBuf {
        self.state_dir.join("config.json")
    }
    pub fn user_rules_path(&self) -> PathBuf {
        self.state_dir.join("user-rules.json")
    }
    pub fn manifest_path(&self) -> PathBuf {
        self.state_dir.join("manifest.json")
    }
    pub fn pending_path(&self) -> PathBuf {
        self.state_dir.join("pending.json")
    }
    pub fn settings_pending_path(&self) -> PathBuf {
        self.state_dir.join("settings-pending.json")
    }
    pub fn revert_pending_path(&self) -> PathBuf {
        self.state_dir.join("revert-pending.json")
    }
    pub fn baseline_path(&self) -> PathBuf {
        self.state_dir.join("baseline.json")
    }
    pub fn last_run_path(&self) -> PathBuf {
        self.state_dir.join("last-run.json")
    }
    pub fn last_run_apps_path(&self) -> PathBuf {
        self.state_dir.join("last-run-apps.json")
    }
    pub fn last_scan_path(&self) -> PathBuf {
        self.state_dir.join("last-scan.json")
    }
    pub fn last_error_path(&self) -> PathBuf {
        self.state_dir.join("last-error.json")
    }
    pub fn user_overrides_path(&self) -> PathBuf {
        self.state_dir.join("overrides.json")
    }
    pub fn backups_dir(&self) -> PathBuf {
        self.state_dir.join("backups")
    }
}
