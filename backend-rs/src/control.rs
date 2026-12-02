//! Unified control entry: `--json` (one request on stdin) and `--scheduled` (worker).
//!
//! Lock ordering rule: acquire `sync.lock` FIRST, then read config/rules, then
//! build the `Engine`. Every operation is covered by the protocol error envelope.

use crate::config_store::{load_overrides, read_json_file, write_json_file, ConfigStore};
use crate::core::classification;
use crate::core::engine::{default_max_workers, Engine, EngineConfig};
use crate::core::transaction::{atomic_write, durable_unlink};
use crate::desktop;
use crate::errors::{
    ProtocolError, Result, EXIT_BUSY, EXIT_INPUT, EXIT_OK, EXIT_OTHER,
};
use crate::fingerprints::{hash_icon_name, policy_fingerprint};
use crate::gsettings::{self, ThemeSettings};
use crate::health;
use crate::policy::{sha_hex, Policy, PolicyDefaults};
use crate::preview;
use crate::profiles::ProfilesStore;
use crate::protocol::{
    self, ApplyArgs, AutomationArgs, ConfigureArgs, ParsedArguments, ParsedRule, PreviewArgs,
    ProfileDeleteArgs, ProfileSaveArgs, RulesArgs, ThemeSyncArgs,
};
use crate::renderer_owner;
use crate::service_control;
use crate::theme::{self, ThemeDirectory, MARKER_FILE};
use crate::theme_follow;
use crate::version::{BACKEND_VERSION, CORE_VERSION, IMPLEMENTATION};
use crate::xdg::RuntimePaths;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const LOCK_TIMEOUT_UI: f64 = 0.0;
pub const LOCK_TIMEOUT_READ: f64 = 0.1;
pub const LOCK_TIMEOUT_WORKER: f64 = 0.75;

const FAST_STAMP_NAME: &str = "fast-stamp.json";
const HEARTBEAT_NAME: &str = "maintenance-heartbeat.json";
const FAST_FULL_VERIFY_INTERVAL_S: f64 = 86400.0;
const WRITE_OPS: [&str; 6] = [
    "configure",
    "rules.set",
    "apply",
    "automation.set",
    "revert",
    "theme.sync",
];

struct OperationContext {
    paths: RuntimePaths,
    store: ConfigStore,
    policy: Policy,
    revision: String,
    scheduled: bool,
}

// ------------------------------------------------------------------ locking

struct LockGuard {
    file: File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn open_lock_file(lock_path: &Path) -> io::Result<File> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(lock_path)
}

fn flock_nb(file: &File) -> io::Result<bool> {
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        let raw = err.raw_os_error();
        if raw == Some(libc::EINTR) {
            continue;
        }
        if raw == Some(libc::EWOULDBLOCK) || raw == Some(libc::EAGAIN) {
            return Ok(false);
        }
        return Err(err);
    }
}

fn busy_probe(paths: &RuntimePaths) -> bool {
    let Ok(file) = open_lock_file(&paths.lock_path()) else {
        return true;
    };
    match flock_nb(&file) {
        Ok(true) => {
            unsafe {
                libc::flock(file.as_raw_fd(), libc::LOCK_UN);
            }
            false
        }
        Ok(false) | Err(_) => true,
    }
}

fn acquire(paths: &RuntimePaths, timeout_secs: f64) -> Result<Option<LockGuard>> {
    if let Ok(inherited) = env::var("ICON_NORMALIZER_LOCK_FD") {
        let fd: RawFd = inherited.trim().parse().map_err(|e| {
            ProtocolError::new("INTERNAL_ERROR", format!("Invalid ICON_NORMALIZER_LOCK_FD: {e}"))
        })?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            let err = io::Error::last_os_error();
            return Err(ProtocolError::new(
                "INTERNAL_ERROR",
                format!("fstat on inherited lock fd failed: {err}"),
            ));
        }
        let expected = fs::metadata(paths.lock_path()).map_err(|e| {
            ProtocolError::new("INTERNAL_ERROR", format!("stat sync.lock failed: {e}"))
        })?;
        if (st.st_dev as u64, st.st_ino as u64) != (expected.dev(), expected.ino()) {
            return Err(ProtocolError::new(
                "INTERNAL_ERROR",
                "Inherited lock does not match sync.lock",
            ));
        }
        let dup_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            let err = io::Error::last_os_error();
            return Err(ProtocolError::new(
                "IO_ERROR",
                format!("dup inherited lock fd failed: {err}"),
            ));
        }
        let file = unsafe { File::from_raw_fd(dup_fd) };
        let acquired = flock_nb(&file).map_err(|e| {
            ProtocolError::new("IO_ERROR", format!("flock inherited lock failed: {e}"))
        })?;
        if !acquired {
            return Err(ProtocolError::new(
                "INTERNAL_ERROR",
                "Inherited lock fd is contended",
            ));
        }
        return Ok(Some(LockGuard { file }));
    }

    let file = open_lock_file(&paths.lock_path())
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("open sync.lock failed: {e}")))?;
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.0));
    loop {
        match flock_nb(&file) {
            Ok(true) => return Ok(Some(LockGuard { file })),
            Ok(false) => {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(ProtocolError::new(
                    "IO_ERROR",
                    format!("flock sync.lock failed: {e}"),
                ))
            }
        }
    }
}

// ------------------------------------------------------------------ engine

fn defaults() -> PolicyDefaults {
    PolicyDefaults {
        base_theme: gsettings::default_base_theme(None),
        ..PolicyDefaults::default()
    }
}

fn store_for(paths: &RuntimePaths) -> ConfigStore {
    ConfigStore::new(&paths.state_dir, Some(defaults()))
}

fn env_path_list(name: &str) -> Option<Vec<String>> {
    let val = env::var(name).ok()?;
    if val.is_empty() {
        return None;
    }
    Some(
        val.split(':')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

fn current_desktop() -> String {
    env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "GNOME".to_string())
}

fn build_engine(
    store: &ConfigStore,
    policy: &Policy,
    paths: &RuntimePaths,
    previous_source_theme: Option<String>,
    scheduled: bool,
) -> Result<Engine> {
    let application_dirs = env_path_list("ICON_NORMALIZER_APPLICATION_DIRS");
    let icon_search_path = env_path_list("ICON_NORMALIZER_ICON_SEARCH_PATH");
    let settings = gsettings::load_interface_settings()
        .map(|s| Arc::new(s) as Arc<dyn ThemeSettings + Send + Sync>);
    let overrides = load_overrides(&paths.libexec, &paths.state_dir);
    let user_rules = store
        .load_rules()?
        .get("icons")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    Engine::new(EngineConfig {
        home: paths.home.clone(),
        theme_dir: paths.theme_dir.clone(),
        theme_name: paths.theme_name.clone(),
        state_dir: paths.state_dir.clone(),
        user_applications: paths.user_applications.clone(),
        desktop: current_desktop(),
        policy: policy.clone(),
        overrides,
        user_rules,
        application_dirs,
        icon_search_path,
        settings,
        max_workers: default_max_workers(scheduled),
        previous_source_theme,
    })
}

// ------------------------------------------------------------------ helpers

#[inline]
fn is_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn format_utc_iso_f64(unix_secs: f64) -> String {
    let floored = unix_secs.floor();
    let mut secs = floored as i64;
    let mut micros = ((unix_secs - floored) * 1_000_000.0).round() as i64;
    if micros >= 1_000_000 {
        secs += 1;
        micros -= 1_000_000;
    } else if micros < 0 {
        micros = 0;
    }
    let base = health::format_utc_rfc3339(secs);
    if micros == 0 {
        base
    } else {
        let trimmed = base.strip_suffix('Z').unwrap_or(&base);
        format!("{trimmed}.{micros:06}Z")
    }
}

fn iso_from_key(payload: Option<&Value>, unix_key: &str) -> Option<String> {
    let val = payload?.as_object()?.get(unix_key)?;
    if val.is_boolean() {
        return None;
    }
    let ts = val.as_f64().filter(|f| f.is_finite() && *f != 0.0)?;
    Some(format_utc_iso_f64(ts))
}

fn last_update(last_run: Option<&Value>) -> Option<String> {
    let obj = last_run?.as_object()?;
    if obj.contains_key("last_updated_at_unix") {
        return iso_from_key(last_run, "last_updated_at_unix");
    }
    None
}

fn non_empty_str(val: Option<&Value>, key: &str) -> Option<String> {
    val?.as_object()?
        .get(key)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn check_expected_revision(expected: &str, current: &str) -> Result<()> {
    if expected != current {
        let mut details = Map::new();
        details.insert(
            "current_revision".to_string(),
            Value::String(current.to_string()),
        );
        return Err(ProtocolError::new(
            "REVISION_CONFLICT",
            "策略已被其他上下文修改；请刷新后重试",
        )
        .with_details(details));
    }
    Ok(())
}

// ------------------------------------------------------------------ operations

fn op_status(paths: &RuntimePaths) -> Result<Value> {
    let units = service_control::units_status();
    let config_exists = paths.config_path().exists();
    let manifest = read_json_file(&paths.manifest_path());
    let baseline = read_json_file(&paths.baseline_path());
    let last_run = read_json_file(&paths.last_run_path());
    let last_scan = read_json_file(&paths.last_scan_path());
    let recovery_pending = paths.pending_path().exists()
        || paths.settings_pending_path().exists()
        || paths.revert_pending_path().exists();
    let installed = is_truthy(manifest.as_ref()) || is_truthy(baseline.as_ref());
    let active_theme = gsettings::read_icon_theme_cli();
    let source_theme = non_empty_str(manifest.as_ref(), "base_theme")
        .or_else(|| non_empty_str(baseline.as_ref(), "icon_theme"));
    let units_subset = json!({
        "timer": units["timer"],
        "path": units["path"],
    });
    let overlay_in_use = active_theme.as_deref().map(|t| t == paths.theme_name);

    let mut policy: Option<Policy> = None;
    let mut rules: Map<String, Value> = Map::new();
    let revision: Option<String>;

    if config_exists {
        let store = store_for(paths);
        match store
            .load_policy()
            .and_then(|p| store.load_rules().map(|r| (p, r)))
            .and_then(|(p, r)| store.revision(Some(&p), Some(&r)).map(|rev| (p, r, rev)))
        {
            Ok((p, r, rev)) => {
                policy = Some(p);
                rules = r;
                revision = Some(rev);
            }
            Err(exc) => {
                let msg = exc.message;
                return Ok(json!({
                    "installed": installed,
                    "backend_version": BACKEND_VERSION,
                    "revision": Value::Null,
                    "automatic": units["automatic"],
                    "units": units_subset,
                    "busy": busy_probe(paths),
                    "recovery_pending": recovery_pending,
                    "active_theme": active_theme,
                    "source_theme": source_theme,
                    "overlay_in_use": overlay_in_use,
                    "last_apply_at": last_update(last_run.as_ref()),
                    "last_check_at": iso_from_key(last_run.as_ref(), "checked_at_unix"),
                    "last_scan_at": iso_from_key(last_scan.as_ref(), "checked_at_unix"),
                    "summary": Value::Null,
                    "stale": true,
                    "last_error": {
                        "code": "INVALID_CONFIG",
                        "message": truncate_chars(&msg, 200),
                    },
                    "diagnostics": [format!("config.json unreadable: {}", truncate_chars(&msg, 160))],
                }));
            }
        }
    } else {
        revision = Some(store_for(paths).revision(None, None)?);
    }

    let busy = busy_probe(paths);
    let mut follows_theme: Option<bool> = None;
    let mut follow_error: Option<Value> = None;
    match theme_follow::enabled(&paths.state_dir) {
        Ok(val) => follows_theme = Some(val),
        Err(exc) => {
            follow_error = Some(json!({
                "code": exc.code,
                "message": exc.message,
                "details": exc.details,
                "operation": "theme.sync",
            }));
        }
    }

    let rule_warnings: Vec<Value> = last_run
        .as_ref()
        .and_then(|lr| lr.get("rule_warnings"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let apps_rows = read_json_file(&paths.last_run_apps_path());
    let rules_health = if let Some(Value::Array(rows)) = apps_rows {
        let mut states = Map::new();
        for key in ["active", "stale_source", "unbound", "invalid", "none"] {
            states.insert(key.to_string(), Value::from(0_u64));
        }
        for row in rows {
            if let Some(state) = row.get("rule_state").and_then(Value::as_str)
                && let Some(slot) = states.get_mut(state)
            {
                let cur = slot.as_u64().unwrap_or(0);
                *slot = Value::from(cur + 1);
            }
        }
        json!({
            "states": states,
            "warnings": rule_warnings.len(),
        })
    } else {
        Value::Null
    };

    let mut summary = Value::Null;
    let mut stale = true;
    if let (Some(lr), Some(mf)) = (last_run.as_ref(), manifest.as_ref())
        && is_truthy(lr.get("summary"))
        && is_truthy(Some(mf))
    {
        summary = lr["summary"].clone();
        let summary_policy = non_empty_str(Some(lr), "policy_sha256")
            .or_else(|| non_empty_str(Some(mf), "policy_sha256"));
        stale = summary_policy.is_none()
            || policy
                .as_ref()
                .is_some_and(|p| summary_policy.as_deref() != Some(policy_fingerprint(p).as_str()));
        if let Some(applied_rev) = lr.get("revision").and_then(Value::as_str) {
            stale = stale || Some(applied_rev) != revision.as_deref();
        } else if is_truthy(rules.get("icons")) {
            stale = true;
        }
    }
    if manifest
        .as_ref()
        .and_then(|m| m.get("restored"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        summary = Value::Null;
    }

    let mut error = health::status_error(&paths.state_dir);
    if let Some(fe) = follow_error {
        let matches_persisted = error.as_ref().is_some_and(|err| {
            ["code", "message", "details"]
                .iter()
                .all(|k| err.get(*k) == fe.get(*k))
        });
        if !matches_persisted {
            error = Some(fe);
        }
    }

    let heartbeat = read_json_file(&paths.state_dir.join(HEARTBEAT_NAME));
    let mut last_check_unix = last_run
        .as_ref()
        .and_then(|lr| lr.get("checked_at_unix"))
        .filter(|v| !v.is_boolean())
        .and_then(Value::as_f64);
    if let Some(hb) = heartbeat.as_ref().and_then(Value::as_object) {
        let hb_unix = hb
            .get("checked_at_unix")
            .or_else(|| hb.get("at_unix"))
            .filter(|v| !v.is_boolean())
            .and_then(Value::as_f64);
        if let Some(hb_ts) = hb_unix
            && last_check_unix.is_none_or(|prev| hb_ts > prev)
        {
            last_check_unix = Some(hb_ts);
        }
    }
    let last_check_at = last_check_unix
        .filter(|f| f.is_finite())
        .map(format_utc_iso_f64);

    Ok(json!({
        "installed": installed,
        "backend_version": BACKEND_VERSION,
        "revision": revision,
        "automatic": units["automatic"],
        "units": units_subset,
        "busy": busy,
        "recovery_pending": recovery_pending,
        "active_theme": active_theme,
        "source_theme": source_theme,
        "overlay_in_use": overlay_in_use,
        "last_apply_at": last_update(last_run.as_ref()),
        "last_check_at": last_check_at,
        "last_scan_at": iso_from_key(last_scan.as_ref(), "checked_at_unix"),
        "summary": summary,
        "rules_health": rules_health,
        "rule_warnings": rule_warnings,
        "stale": stale,
        "last_error": error,
        "theme_follow": follows_theme,
        "restored": manifest
            .as_ref()
            .and_then(|m| m.get("restored"))
            .and_then(Value::as_bool)
            == Some(true),
        "guarded_theme_sync": true,
    }))
}

fn op_doctor(paths: &RuntimePaths) -> Value {
    let mut checks = Map::new();
    checks.insert("pillow".to_string(), json!({"ok": true, "native": true}));
    checks.insert("numpy".to_string(), json!({"ok": true, "native": true}));
    checks.insert("gtk3".to_string(), json!({"ok": true, "native": true}));
    checks.insert(
        "gtk_update_icon_cache".to_string(),
        json!({"ok": theme::cache_binary().is_some()}),
    );
    let units = service_control::units_status();
    checks.insert(
        "systemd_user".to_string(),
        json!({
            "ok": units["available"],
            "automatic": units["automatic"],
        }),
    );
    checks.insert(
        "gnome_shell_extension_dir".to_string(),
        json!({"ok": paths.home.join(".local/share/gnome-shell/extensions").is_dir()}),
    );

    let user_rules = store_for(paths)
        .load_rules()
        .ok()
        .and_then(|r| r.get("icons").and_then(Value::as_object).map(Map::len))
        .unwrap_or(0);
    let reviewed = load_overrides(&paths.libexec, &paths.state_dir).len();
    let last_run = read_json_file(&paths.last_run_path());
    let warnings = last_run
        .as_ref()
        .and_then(|lr| lr.get("rule_warnings"))
        .and_then(Value::as_array);
    let errors: Vec<Value> = warnings
        .map(|arr| {
            arr.iter()
                .take(10)
                .map(|w| w.get("error").cloned().unwrap_or(Value::Null))
                .collect()
        })
        .unwrap_or_default();
    checks.insert(
        "rules".to_string(),
        json!({
            "ok": true,
            "user_rules": user_rules,
            "reviewed_overrides": reviewed,
            "warnings": warnings.map_or(0, Vec::len),
            "errors": errors,
        }),
    );

    let missing: Vec<String> = checks
        .iter()
        .filter_map(|(k, v)| {
            if v.get("ok").and_then(Value::as_bool) != Some(true) {
                Some(k.clone())
            } else {
                None
            }
        })
        .collect();
    let install_hint = if missing.is_empty() {
        Value::Null
    } else {
        Value::String("sudo apt install gtk-update-icon-cache".to_string())
    };

    json!({
        "ok_all": missing.is_empty(),
        "implementation": IMPLEMENTATION,
        "checks": checks,
        "missing": missing,
        "install_hint": install_hint,
    })
}

fn rows_to_groups(rows: &[Value], rules: &Map<String, Value>) -> Vec<Value> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut groups = Vec::with_capacity(rows.len());
    for row in rows {
        let icon_name = row
            .get("icon_name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let icon_id = hash_icon_name(icon_name);
        let rule = classification::lookup_rule(rules, icon_name);
        let skipped = rule.is_some_and(|r| is_truthy(r.get("skip")));
        let mut cls = row.get("class").cloned().unwrap_or(Value::Null);
        let auto_class = row
            .get("auto_class")
            .cloned()
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| cls.clone());
        let mut stale = false;
        if let Some(r) = rule
            && !is_truthy(r.get("skip"))
        {
            let cls_val = r.get("classification");
            let is_manual_cls =
                !matches!(cls_val, None | Some(Value::Null)) && cls_val.and_then(Value::as_str) != Some("auto");
            if is_manual_cls
                && let Some(expected_sha) = r
                    .get("source_sha256")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                && Some(expected_sha) != row.get("source_sha256").and_then(Value::as_str)
            {
                stale = true;
                cls = auto_class;
            }
        }
        let mut action = row.get("action").cloned().unwrap_or(Value::Null);
        let mut reason = row.get("reason").cloned().unwrap_or(Value::Null);
        if skipped {
            action = Value::String("skipped".to_string());
            reason = Value::String("user_skip".to_string());
        }
        if !is_truthy(row.get("source_path")) && action.as_str() != Some("excluded") {
            action = Value::String("unresolved".to_string());
            reason = row
                .get("reason")
                .cloned()
                .filter(|v| is_truthy(Some(v)))
                .unwrap_or_else(|| Value::String("source_unavailable".to_string()));
        }
        let manual_user = rule.is_some_and(|r| {
            !stale
                && !matches!(r.get("classification"), None | Some(Value::Null))
                && r.get("classification").and_then(Value::as_str) != Some("auto")
        });
        let conf = row
            .get("classification_confidence")
            .and_then(Value::as_str);
        let origin = if manual_user || conf == Some("user") {
            "user"
        } else if conf == Some("reviewed") {
            "reviewed"
        } else {
            "automatic"
        };

        groups.push(json!({
            "icon_id": icon_id,
            "icon_name": icon_name,
            "names": row.get("names").cloned().unwrap_or_else(|| json!([])),
            "desktop_ids": row.get("desktop_ids").cloned().unwrap_or_else(|| json!([])),
            "source_path": row.get("source_path").cloned().unwrap_or(Value::Null),
            "source_sha256": row.get("source_sha256").cloned().unwrap_or(Value::Null),
            "source_ratio": row.get("source_ratio").cloned().unwrap_or(Value::Null),
            "classification": cls,
            "classification_origin": origin,
            "classification_stale": stale,
            "suggested_class": row.get("suggested_class").cloned().unwrap_or(Value::Null),
            "action": action,
            "reason": reason,
            "skipped": skipped,
        }));
    }
    groups
}

fn op_scan(ctx: &OperationContext) -> Result<Value> {
    let engine = build_engine(&ctx.store, &ctx.policy, &ctx.paths, None, ctx.scheduled)?;
    let result = engine.sync(false, false, None, None)?;
    let rules_doc = ctx.store.load_rules()?;
    let empty_rules = Map::new();
    let rules = rules_doc
        .get("icons")
        .and_then(Value::as_object)
        .unwrap_or(&empty_rules);
    let apps = result
        .get("apps")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let groups = rows_to_groups(apps, rules);
    let checked_at_unix = now_unix_f64();
    let checked_at = format_utc_iso_f64(checked_at_unix);
    let summary = result.get("summary").cloned().unwrap_or(Value::Null);
    let payload = json!({
        "revision": ctx.revision,
        "checked_at_unix": checked_at_unix,
        "checked_at": checked_at,
        "summary": summary,
        "groups": groups,
    });
    write_json_file(&ctx.paths.last_scan_path(), &payload)?;
    let warnings_len = result
        .get("warnings")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let warnings = if warnings_len > 0 {
        vec![json!({
            "code": "UNRESOLVED",
            "message": "存在未解析图标",
            "details": {"count": warnings_len},
        })]
    } else {
        Vec::new()
    };
    Ok(json!({
        "revision": ctx.revision,
        "effective_policy": {
            "target": ctx.policy.target,
            "deadband": ctx.policy.deadband,
            "inner": ctx.policy.inner,
        },
        "summary": payload["summary"],
        "groups": payload["groups"],
        "checked_at": checked_at,
        "warnings": warnings,
    }))
}

fn op_preview(args: &PreviewArgs, ctx: &OperationContext) -> Result<Value> {
    let search_path = env_path_list("ICON_NORMALIZER_ICON_SEARCH_PATH");
    preview::preview(
        args,
        &ctx.paths,
        &ctx.store,
        &ctx.policy,
        &ctx.revision,
        search_path.as_deref(),
    )
}

fn op_configure(args: &ConfigureArgs, ctx: &OperationContext) -> Result<Value> {
    check_expected_revision(&args.expected_revision, &ctx.revision)?;
    let updated = ctx.store.apply_patch(&ctx.policy, &args.patch)?;
    let changed = ctx.store.write_policy_if_changed(&updated)?;
    let new_rev = ctx.store.revision(Some(&updated), None)?;
    Ok(json!({
        "revision": new_rev,
        "effective_policy": updated.to_value(),
        "changed": changed,
    }))
}

fn prune_local_override(store: &ConfigStore, icon_id: &str) -> Result<()> {
    let path = store.state_dir.join("overrides.json");
    if !path.exists() {
        return Ok(());
    }
    let Some(Value::Object(mut data)) = read_json_file(&path) else {
        return Ok(());
    };
    let Some(icons) = data.get_mut("icons").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    if icons.is_empty() {
        return Ok(());
    }
    let removed: Vec<String> = icons
        .keys()
        .filter(|key| *key == icon_id || sha_hex(key.as_bytes()) == icon_id)
        .cloned()
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    for key in removed {
        icons.remove(&key);
    }
    let bytes = serde_json::to_vec(&Value::Object(data))
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("serialize overrides.json: {e}")))?;
    atomic_write(&path, &bytes, 0o600)
}

fn is_legacy_skip_auto_entry(obj: &Map<String, Value>) -> bool {
    let skip_true = obj.get("skip").and_then(Value::as_bool) == Some(true);
    if !skip_true {
        return false;
    }
    obj.len() == 1
        || (obj.len() == 2 && obj.get("classification").and_then(Value::as_str) == Some("auto"))
}

fn op_rules_set(args: &RulesArgs, ctx: &OperationContext) -> Result<Value> {
    check_expected_revision(&args.expected_revision, &ctx.revision)?;
    let mut rules = ctx.store.load_rules()?;
    let icons = rules
        .get_mut("icons")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| ProtocolError::new("INVALID_CONFIG", "user-rules.json is corrupt"))?;

    let icon_id = &args.icon_id;
    let legacy_keys: Vec<String> = icons
        .keys()
        .filter(|k| k.as_str() != icon_id.as_str() && hash_icon_name(k) == *icon_id)
        .cloned()
        .collect();

    match &args.rule {
        ParsedRule::SkipOnly {
            skip,
            keep_desktop_override,
        } => {
            let previous = icons
                .get(icon_id)
                .cloned()
                .or_else(|| legacy_keys.first().and_then(|k| icons.get(k).cloned()));
            for k in &legacy_keys {
                icons.remove(k);
            }
            match previous {
                None => {
                    if !*skip {
                        return Ok(json!({
                            "revision": ctx.revision,
                            "rule": {"reset": true},
                        }));
                    }
                    let mut skip_entry = Map::new();
                    skip_entry.insert("skip".to_string(), Value::Bool(true));
                    if *keep_desktop_override == Some(true) {
                        skip_entry
                            .insert("keep_desktop_override".to_string(), Value::Bool(true));
                    }
                    icons.insert(icon_id.clone(), Value::Object(skip_entry));
                }
                Some(Value::Object(prev_obj)) => {
                    if !*skip && is_legacy_skip_auto_entry(&prev_obj) {
                        icons.remove(icon_id);
                    } else {
                        let mut updated = prev_obj;
                        if *skip
                            && !is_truthy(updated.get("skip"))
                            && updated.get("classification").and_then(Value::as_str) == Some("auto")
                        {
                            updated.insert("_skip_preserve_auto".to_string(), Value::Bool(true));
                        }
                        if !*skip {
                            updated.remove("_skip_preserve_auto");
                        }
                        if let Some(kdo) = keep_desktop_override {
                            if *kdo {
                                updated.insert(
                                    "keep_desktop_override".to_string(),
                                    Value::Bool(true),
                                );
                            } else {
                                updated.remove("keep_desktop_override");
                            }
                        }
                        updated.insert("skip".to_string(), Value::Bool(*skip));
                        icons.insert(icon_id.clone(), Value::Object(updated));
                    }
                }
                Some(_) => {
                    return Err(ProtocolError::new(
                        "INVALID_CONFIG",
                        "现有图标规则损坏；请先检查配置",
                    ));
                }
            }
        }
        ParsedRule::Reset { .. } => {
            icons.remove(icon_id);
            for k in &legacy_keys {
                icons.remove(k);
            }
            prune_local_override(&ctx.store, icon_id)?;
        }
        ParsedRule::Full {
            skip,
            classification,
            source_sha256,
            keep_desktop_override,
        } => {
            let mut entry = Map::new();
            entry.insert("skip".to_string(), Value::Bool(*skip));
            entry.insert(
                "classification".to_string(),
                Value::String(classification.clone()),
            );
            if let Some(sha) = source_sha256.as_deref().filter(|s| !s.is_empty()) {
                entry.insert("source_sha256".to_string(), Value::String(sha.to_string()));
            }
            if *keep_desktop_override == Some(true) {
                entry.insert("keep_desktop_override".to_string(), Value::Bool(true));
            }
            for k in &legacy_keys {
                icons.remove(k);
            }
            icons.insert(icon_id.clone(), Value::Object(entry));
        }
    }

    let rule_out = icons
        .get(icon_id)
        .cloned()
        .unwrap_or_else(|| json!({"reset": true}));
    ctx.store.write_rules_if_changed(&rules)?;
    let rev = ctx.store.revision(None, Some(&rules))?;
    Ok(json!({
        "revision": rev,
        "rule": rule_out,
    }))
}

fn apply_current(
    ctx: &mut OperationContext,
    activate: bool,
    automatic_follow: bool,
    sync_only: bool,
    expected_theme: Option<&str>,
    follow_variant: bool,
) -> Result<Value> {
    let paths = ctx.paths.clone();
    let settings = gsettings::load_interface_settings();
    let settings_ref = settings.as_ref().map(|s| s as &dyn ThemeSettings);
    let selected = gsettings::current_icon_theme(settings_ref);
    let unchanged = json!({
        "changed": false,
        "revision": ctx.revision,
        "source_theme": ctx.policy.base_theme,
    });

    if let Some(exp) = expected_theme
        && selected.as_deref() != Some(exp)
    {
        return Ok(json!({
            "changed": false,
            "revision": ctx.revision,
            "source_theme": ctx.policy.base_theme,
            "theme_activation": "superseded",
        }));
    }

    let manifest = read_json_file(&paths.manifest_path()).unwrap_or_else(|| json!({}));
    let initialized = is_truthy(manifest.get("policy_sha256"));
    if automatic_follow && (is_truthy(manifest.get("restored")) || !initialized) {
        return Ok(unchanged);
    }

    let following = theme_follow::enabled(&paths.state_dir)?;
    let source = ctx.policy.base_theme.clone();
    let mut target = source.clone();
    let raw_selection = selected
        .as_deref()
        .is_some_and(|s| !s.is_empty() && s != paths.theme_name);
    let search_paths = theme_follow::default_icon_search_paths(&paths.home);

    if following && (initialized || activate) {
        if raw_selection {
            let sel = selected.as_deref().expect("raw_selection guarantees Some");
            if automatic_follow {
                target = sel.to_string();
            } else if activate {
                match theme_follow::transition_policy(&ctx.policy, sel, &search_paths) {
                    Ok(_) => target = sel.to_string(),
                    Err(exc) if exc.code == "SOURCE_UNAVAILABLE" => {}
                    Err(exc) => return Err(exc),
                }
            }
        } else if follow_variant && selected.as_deref() == Some(paths.theme_name.as_str()) {
            let prefer_dark = gsettings::current_color_scheme(settings_ref) == "prefer-dark";
            let accent = gsettings::current_accent_color(settings_ref);
            target =
                theme_follow::resolve_system_variant(&source, prefer_dark, &accent, &search_paths);
        }
    }

    let reactivate = automatic_follow && following && initialized && raw_selection;
    if sync_only && target == source && !reactivate {
        return Ok(unchanged);
    }

    let baseline = read_json_file(&paths.baseline_path()).unwrap_or_else(|| json!({}));
    let update_restore = automatic_follow
        && following
        && raw_selection
        && baseline.get("icon_theme").and_then(Value::as_str) != Some(target.as_str());

    if target == source && !update_restore {
        let engine = build_engine(&ctx.store, &ctx.policy, &paths, None, ctx.scheduled)?;
        let mut result = engine.sync(true, activate || reactivate, None, selected.as_deref())?;
        if let (Some(res_obj), Some(unch_obj)) = (result.as_object_mut(), unchanged.as_object()) {
            for (k, v) in unch_obj {
                res_obj.insert(k.clone(), v.clone());
            }
        }
        return Ok(result);
    }

    let updated = theme_follow::transition_policy(&ctx.policy, &target, &search_paths)?;
    let baseline_doc = theme_follow::baseline_document(&paths.baseline_path(), &updated, &target)?;
    let engine = build_engine(
        &ctx.store,
        &updated,
        &paths,
        Some(ctx.policy.base_theme.clone()),
        ctx.scheduled,
    )?;
    let config_bytes = serde_json::to_vec_pretty(&ctx.store.policy_document(&updated))
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("Serialize policy: {e}")))?;
    let baseline_bytes = serde_json::to_vec_pretty(&baseline_doc)
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("Serialize baseline: {e}")))?;
    let changes = vec![
        (paths.config_path(), config_bytes),
        (paths.baseline_path(), baseline_bytes),
    ];
    let mut result = engine.sync(
        true,
        activate || reactivate,
        Some(changes),
        selected.as_deref(),
    )?;
    ctx.policy = updated;
    ctx.revision = ctx.store.revision(Some(&ctx.policy), None)?;
    if let Some(res_obj) = result.as_object_mut() {
        res_obj.insert("changed".to_string(), Value::Bool(true));
        res_obj.insert("revision".to_string(), Value::String(ctx.revision.clone()));
        res_obj.insert("source_theme".to_string(), Value::String(target));
    }
    Ok(result)
}

fn op_apply(args: &ApplyArgs, ctx: &mut OperationContext) -> Result<Value> {
    renderer_owner::guard(&ctx.paths.state_dir)?;
    check_expected_revision(&args.expected_revision, &ctx.revision)?;
    let result = apply_current(ctx, args.activate, false, false, None, false)?;
    health::resolve(&ctx.paths.state_dir, "maintenance");
    Ok(json!({
        "revision": ctx.revision,
        "summary": result.get("summary").cloned().unwrap_or(Value::Null),
        "file_operations": result.get("file_operations").cloned().unwrap_or(Value::Null),
        "recovered_transaction": result
            .get("recovered_transaction")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        "theme_activation": result.get("theme_activation").cloned().unwrap_or(Value::Null),
        "applied": result
            .get("applied")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    }))
}

fn op_profiles_list(ctx: &OperationContext) -> Result<Value> {
    let catalog = ProfilesStore::new(&ctx.paths.state_dir).catalog()?;
    serde_json::to_value(catalog)
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("Serialize profiles: {e}")))
}

fn op_profiles_save(args: &ProfileSaveArgs, ctx: &OperationContext) -> Result<Value> {
    let saved = ProfilesStore::new(&ctx.paths.state_dir).save(args)?;
    serde_json::to_value(saved)
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("Serialize profiles: {e}")))
}

fn op_profiles_delete(args: &ProfileDeleteArgs, ctx: &OperationContext) -> Result<Value> {
    let deleted = ProfilesStore::new(&ctx.paths.state_dir).delete(args)?;
    serde_json::to_value(deleted)
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("Serialize profiles: {e}")))
}

fn op_theme_follow(args: &AutomationArgs, ctx: &OperationContext) -> Result<Value> {
    theme_follow::set_enabled(&ctx.paths.state_dir, args.enabled)?;
    Ok(json!({ "enabled": args.enabled }))
}

fn op_theme_sync(args: &ThemeSyncArgs, ctx: &mut OperationContext) -> Result<Value> {
    if !theme_follow::enabled(&ctx.paths.state_dir)?
        || !matches!(
            service_control::units_status()["automatic"].as_str(),
            Some("on" | "partial")
        )
    {
        return Ok(json!({
            "changed": false,
            "revision": ctx.revision,
            "source_theme": ctx.policy.base_theme,
        }));
    }
    let result = apply_current(
        ctx,
        false,
        true,
        true,
        args.expected_icon_theme.as_deref(),
        args.follow_system_variant.unwrap_or(true),
    )?;
    if result.get("applied").and_then(Value::as_bool) == Some(true) {
        health::resolve(&ctx.paths.state_dir, "maintenance");
    }
    Ok(result)
}

fn op_automation(args: &AutomationArgs, ctx: &OperationContext) -> Result<Value> {
    let result = service_control::set_enabled(args.enabled)?;
    if result.get("ok").and_then(Value::as_bool) != Some(true) {
        let mut details = Map::new();
        details.insert("units".to_string(), result["units"].clone());
        return Err(ProtocolError::new(
            "AUTOMATION_FAILED",
            "systemd 触发器操作失败，已尝试恢复操作前状态",
        )
        .with_details(details));
    }
    health::resolve(&ctx.paths.state_dir, "automation");
    Ok(json!({
        "enabled": args.enabled,
        "units": result["units"],
    }))
}

fn file_sha(path: &Path) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(path)
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("read {}: {e}", path.display())))?;
    Ok(Some(sha_hex(&bytes)))
}

fn op_revert(ctx: &OperationContext) -> Result<Value> {
    renderer_owner::guard(&ctx.paths.state_dir)?;
    let engine = build_engine(&ctx.store, &ctx.policy, &ctx.paths, None, ctx.scheduled)?;
    let before = service_control::units_status();
    let known = ["timer", "path"].iter().all(|name| {
        before[name]["enabled"].is_boolean() && before[name]["active"].is_boolean()
    });
    if !known {
        return Err(ProtocolError::new(
            "AUTOMATION_FAILED",
            "无法确认自动维护状态；还原尚未开始",
        ));
    }

    let paths = &ctx.paths;
    let journal = json!({
        "stage": "revert_prepared",
        "units_before": before,
        "manifest_before_sha": file_sha(&paths.manifest_path())?,
        "manifest_after_sha": sha_hex(&engine.revert_manifest_bytes()),
    });
    let journal_bytes = serde_json::to_vec(&journal)
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("serialize revert journal: {e}")))?;
    atomic_write(&paths.revert_pending_path(), &journal_bytes, 0o600)?;

    let automation = service_control::set_enabled(false)?;
    if automation.get("ok").and_then(Value::as_bool) != Some(true) {
        let restored = service_control::restore_units(&before);
        if restored.get("ok").and_then(Value::as_bool) == Some(true) {
            let _ = durable_unlink(&paths.revert_pending_path());
        }
        let mut details = Map::new();
        details.insert("units".to_string(), restored["units"].clone());
        details.insert("restored".to_string(), restored["ok"].clone());
        return Err(
            ProtocolError::new("AUTOMATION_FAILED", "停止自动维护失败；未执行文件还原")
                .with_details(details),
        );
    }

    let result = match engine.revert() {
        Ok(res) => res,
        Err(err) => {
            if !paths.pending_path().exists() && !paths.settings_pending_path().exists() {
                let restored = service_control::restore_units(&before);
                if restored.get("ok").and_then(Value::as_bool) == Some(true) {
                    let _ = durable_unlink(&paths.revert_pending_path());
                }
            }
            return Err(err);
        }
    };

    durable_unlink(&paths.revert_pending_path())?;
    durable_unlink(&paths.state_dir.join(FAST_STAMP_NAME))?;
    health::resolve(&paths.state_dir, "maintenance");

    Ok(json!({
        "restored_theme": result.get("restored_theme").cloned().unwrap_or(Value::Null),
        "removed_managed_files": result
            .get("removed_managed_files")
            .cloned()
            .unwrap_or_else(|| Value::from(0)),
        "automation": automation["units"],
        "ok": result.get("ok").and_then(Value::as_bool).unwrap_or(true),
        "reverted": result
            .get("reverted")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    }))
}

// ------------------------------------------------------------------ recovery

fn finish_settings_commit(paths: &RuntimePaths) -> Result<()> {
    let settings = gsettings::load_interface_settings();
    let settings_ref = settings.as_ref().map(|s| s as &dyn ThemeSettings);
    gsettings::finish_pending_theme(
        settings_ref,
        &paths.settings_pending_path(),
        &paths.manifest_path(),
    )
}

fn finish_revert_commit(paths: &RuntimePaths) -> Result<()> {
    let data = read_json_file(&paths.revert_pending_path()).unwrap_or_else(|| json!({}));
    if data.get("stage").and_then(Value::as_str) != Some("revert_prepared") {
        return Err(ProtocolError::new(
            "INTERNAL_ERROR",
            "Unknown revert recovery journal stage",
        ));
    }
    let digest = file_sha(&paths.manifest_path())?;
    let after_sha = data.get("manifest_after_sha").and_then(Value::as_str);
    let before_sha = data.get("manifest_before_sha").and_then(Value::as_str);
    let result = if digest.as_deref() == after_sha {
        service_control::set_enabled(false)?
    } else if digest.as_deref() == before_sha {
        service_control::restore_units(&data["units_before"])
    } else {
        return Err(ProtocolError::new(
            "INTERNAL_ERROR",
            "Manifest changed externally during revert recovery",
        ));
    };
    if result.get("ok").and_then(Value::as_bool) != Some(true) {
        let mut details = Map::new();
        details.insert("units".to_string(), result["units"].clone());
        return Err(
            ProtocolError::new("AUTOMATION_FAILED", "还原恢复尚未完成；自动维护状态恢复失败")
                .with_details(details),
        );
    }
    durable_unlink(&paths.revert_pending_path())
}

fn recover_transactions(ctx: &OperationContext) -> Result<()> {
    let paths = &ctx.paths;
    if paths.pending_path().exists() {
        let engine = build_engine(&ctx.store, &ctx.policy, paths, None, ctx.scheduled)?;
        engine.recover()?;
    }
    if paths.settings_pending_path().exists() {
        finish_settings_commit(paths)?;
    }
    if paths.revert_pending_path().exists() {
        finish_revert_commit(paths)?;
    }
    Ok(())
}

// ------------------------------------------------------------------ fast-stamp & scheduled

fn walk_desktop_stamps(dir: &Path, entries: &mut Vec<(String, i64, u64)>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ftype) = entry.file_type() else {
            continue;
        };
        if ftype.is_dir() {
            walk_desktop_stamps(&path, entries);
        } else if path.extension().and_then(|e| e.to_str()) == Some("desktop")
            && let Ok(meta) = fs::metadata(&path)
        {
            let mtime_ns = (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128);
            entries.push((path.to_string_lossy().into_owned(), mtime_ns as i64, meta.size()));
        }
    }
}

fn launcher_stamp(paths: &RuntimePaths) -> Vec<(String, i64, u64)> {
    let directories: Vec<PathBuf> = match env_path_list("ICON_NORMALIZER_APPLICATION_DIRS") {
        Some(roots) => roots.into_iter().map(PathBuf::from).collect(),
        None => desktop::application_roots(&paths.home, None, None),
    };
    let mut entries = Vec::new();
    for dir in directories {
        walk_desktop_stamps(&dir, &mut entries);
    }
    entries.sort();
    entries
}

fn stat_pair(path: &Path) -> Option<[i64; 2]> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128);
    Some([mtime_ns as i64, meta.size() as i64])
}

fn stat_pair_value(path: &Path) -> Value {
    match stat_pair(path) {
        Some([mtime_ns, size]) => json!([mtime_ns, size]),
        None => Value::Null,
    }
}

fn launcher_stamp_digest(stamp: &[(String, i64, u64)]) -> String {
    use std::fmt::Write as _;
    let mut buf = String::new();
    for (p, mtime_ns, size) in stamp {
        let _ = writeln!(&mut buf, "{p}\0{mtime_ns}\0{size}");
    }
    sha_hex(buf.as_bytes())
}

fn icon_search_watch_paths(paths: &RuntimePaths, base_theme: &str) -> Vec<PathBuf> {
    let roots = theme_follow::default_icon_search_paths(&paths.home);
    let theme_resolved = if paths.theme_dir.exists() {
        fs::canonicalize(&paths.theme_dir).ok()
    } else {
        None
    };
    let mut watched = Vec::new();
    let mut seen = HashSet::new();
    for root_str in roots {
        let root = PathBuf::from(&root_str);
        if let Some(ref tr) = theme_resolved
            && root.exists()
            && fs::canonicalize(&root).ok().as_ref() == Some(tr)
        {
            continue;
        }
        if seen.insert(root.clone()) {
            watched.push(root.clone());
        }
        let names: Vec<&str> = if base_theme == "hicolor" {
            vec![base_theme]
        } else {
            vec![base_theme, "hicolor"]
        };
        for name in names {
            let theme_root = root.join(name);
            if theme_root.exists() {
                if seen.insert(theme_root.clone()) {
                    watched.push(theme_root.clone());
                }
                let cache = theme_root.join("icon-theme.cache");
                if seen.insert(cache.clone()) {
                    watched.push(cache);
                }
            }
        }
    }
    watched
}

fn write_heartbeat(paths: &RuntimePaths, now: f64) -> Result<()> {
    let payload = json!({
        "schema_version": 1,
        "ok": true,
        "code": Value::Null,
        "at_unix": now,
        "checked_at_unix": now,
    });
    let bytes = serde_json::to_vec(&payload)
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("serialize heartbeat: {e}")))?;
    atomic_write(&paths.state_dir.join(HEARTBEAT_NAME), &bytes, 0o600)
}

fn env_overrides_vec() -> [Option<String>; 2] {
    [
        env::var("ICON_NORMALIZER_APPLICATION_DIRS").ok(),
        env::var("ICON_NORMALIZER_ICON_SEARCH_PATH").ok(),
    ]
}

fn write_fast_stamp(paths: &RuntimePaths, ctx: &OperationContext) -> Result<()> {
    let Some(Value::Object(manifest)) = read_json_file(&paths.manifest_path()) else {
        return Ok(());
    };
    if is_truthy(manifest.get("restored")) {
        return Ok(());
    }
    let base_theme = manifest
        .get("base_theme")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| ctx.policy.base_theme.clone());

    let mut sources = Map::new();
    let mut targets = Map::new();
    if let Some(items) = manifest.get("items").and_then(Value::as_object) {
        for item in items.values() {
            let Some(item_obj) = item.as_object() else {
                continue;
            };
            if let Some(src) = item_obj.get("source_path").and_then(Value::as_str)
                && !sources.contains_key(src)
            {
                sources.insert(src.to_string(), stat_pair_value(Path::new(src)));
            }
            if let Some(files) = item_obj.get("files").and_then(Value::as_object) {
                for tpath in files.keys() {
                    targets.insert(tpath.clone(), stat_pair_value(Path::new(tpath)));
                }
            }
        }
    }
    if let Some(overrides) = manifest.get("desktop_overrides").and_then(Value::as_object) {
        for dpath in overrides.keys() {
            targets.insert(dpath.clone(), stat_pair_value(Path::new(dpath)));
        }
    }
    for extra in [
        paths.theme_dir.join("index.theme"),
        paths.theme_dir.join(MARKER_FILE),
    ] {
        targets.insert(
            extra.to_string_lossy().into_owned(),
            stat_pair_value(&extra),
        );
    }

    let mut theme_dirs = Map::new();
    theme_dirs.insert(
        paths.theme_dir.to_string_lossy().into_owned(),
        stat_pair_value(&paths.theme_dir),
    );
    for n in &ctx.policy.sizes {
        let d = paths.theme_dir.join(format!("{n}x{n}")).join("apps");
        theme_dirs.insert(d.to_string_lossy().into_owned(), stat_pair_value(&d));
    }

    let mut search_stats = Map::new();
    for p in icon_search_watch_paths(paths, &base_theme) {
        search_stats.insert(p.to_string_lossy().into_owned(), stat_pair_value(&p));
    }

    let now = now_unix_f64();
    let shipped_overrides = paths.libexec.join("overrides.json");
    let user_overrides = paths.user_overrides_path();
    let mut overrides_stat = Map::new();
    overrides_stat.insert(
        shipped_overrides.to_string_lossy().into_owned(),
        stat_pair_value(&shipped_overrides),
    );
    overrides_stat.insert(
        user_overrides.to_string_lossy().into_owned(),
        stat_pair_value(&user_overrides),
    );

    let stamp = json!({
        "version": 1,
        "backend_version": BACKEND_VERSION,
        "core_version": CORE_VERSION,
        "implementation": IMPLEMENTATION,
        "revision": ctx.revision,
        "desktop": current_desktop(),
        "base_theme": base_theme,
        "theme_follow": theme_follow::enabled(&paths.state_dir)?,
        "owner": renderer_owner::owner(&paths.state_dir),
        "selected_theme": gsettings::read_icon_theme_cli(),
        "env_overrides": env_overrides_vec(),
        "manifest_stat": stat_pair_value(&paths.manifest_path()),
        "overrides_stat": overrides_stat,
        "launcher_sha": launcher_stamp_digest(&launcher_stamp(paths)),
        "sources": sources,
        "targets": targets,
        "theme_dirs": theme_dirs,
        "search_stats": search_stats,
        "full_verify_at_unix": now,
    });
    let bytes = serde_json::to_vec(&stamp)
        .map_err(|e| ProtocolError::new("INTERNAL_ERROR", format!("serialize fast-stamp: {e}")))?;
    atomic_write(&paths.state_dir.join(FAST_STAMP_NAME), &bytes, 0o600)?;
    write_heartbeat(paths, now)
}

fn stat_map_matches(map: Option<&Map<String, Value>>, require_non_null: bool) -> bool {
    let Some(entries) = map else {
        return true;
    };
    for (path_str, expected_val) in entries {
        if require_non_null && expected_val.is_null() {
            return false;
        }
        if stat_pair_value(Path::new(path_str)) != *expected_val {
            return false;
        }
    }
    true
}

fn fast_scheduled_ok(paths: &RuntimePaths, ctx: &OperationContext) -> Result<bool> {
    let following = theme_follow::enabled(&paths.state_dir)?;
    let Some(Value::Object(stamp)) = read_json_file(&paths.state_dir.join(FAST_STAMP_NAME)) else {
        return Ok(false);
    };
    if stamp.get("version").and_then(Value::as_i64) != Some(1) {
        return Ok(false);
    }
    if stamp.get("backend_version").and_then(Value::as_str) != Some(BACKEND_VERSION)
        || stamp.get("core_version").and_then(Value::as_str) != Some(CORE_VERSION)
        || stamp.get("implementation").and_then(Value::as_str) != Some(IMPLEMENTATION)
    {
        return Ok(false);
    }
    if stamp.get("revision").and_then(Value::as_str) != Some(ctx.revision.as_str()) {
        return Ok(false);
    }
    if stamp.get("desktop").and_then(Value::as_str) != Some(current_desktop().as_str()) {
        return Ok(false);
    }
    if stamp.get("theme_follow").and_then(Value::as_bool) != Some(following) {
        return Ok(false);
    }
    let stamp_owner = stamp.get("owner").and_then(Value::as_str);
    let current_owner = renderer_owner::owner(&paths.state_dir);
    if stamp_owner == Some(renderer_owner::GJS_OWNER)
        || stamp_owner != current_owner.as_deref()
    {
        return Ok(false);
    }
    let expected_env = json!(env_overrides_vec());
    if stamp.get("env_overrides") != Some(&expected_env) {
        return Ok(false);
    }
    let Some(full_at) = stamp
        .get("full_verify_at_unix")
        .filter(|v| !v.is_boolean())
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite())
    else {
        return Ok(false);
    };
    let now = now_unix_f64();
    if now - full_at >= FAST_FULL_VERIFY_INTERVAL_S {
        return Ok(false);
    }
    if stamp.get("manifest_stat") != Some(&stat_pair_value(&paths.manifest_path())) {
        return Ok(false);
    }
    if !stat_map_matches(
        stamp.get("overrides_stat").and_then(Value::as_object),
        false,
    ) {
        return Ok(false);
    }
    if stamp.get("launcher_sha").and_then(Value::as_str)
        != Some(launcher_stamp_digest(&launcher_stamp(paths)).as_str())
    {
        return Ok(false);
    }
    if !stat_map_matches(stamp.get("theme_dirs").and_then(Value::as_object), false) {
        return Ok(false);
    }
    if !stat_map_matches(stamp.get("targets").and_then(Value::as_object), true) {
        return Ok(false);
    }
    if !stat_map_matches(stamp.get("sources").and_then(Value::as_object), true) {
        return Ok(false);
    }

    let search_stats = stamp
        .get("search_stats")
        .and_then(Value::as_object);
    let base_theme = stamp
        .get("base_theme")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&ctx.policy.base_theme);
    let current_search = icon_search_watch_paths(paths, base_theme);
    let Some(ss) = search_stats else {
        if !current_search.is_empty() {
            return Ok(false);
        }
        return finish_fast_check(paths, &stamp, now);
    };
    if current_search.len() != ss.len() {
        return Ok(false);
    }
    for p in current_search {
        let key = p.to_string_lossy();
        let Some(expected) = ss.get(key.as_ref()) else {
            return Ok(false);
        };
        if stat_pair_value(&p) != *expected {
            return Ok(false);
        }
    }

    finish_fast_check(paths, &stamp, now)
}

fn finish_fast_check(
    paths: &RuntimePaths,
    stamp: &Map<String, Value>,
    now: f64,
) -> Result<bool> {
    let selected_now = gsettings::read_icon_theme_cli();
    let selected_stamp = stamp.get("selected_theme").and_then(Value::as_str);
    if selected_now.as_deref() != selected_stamp {
        return Ok(false);
    }
    if !ThemeDirectory::new(&paths.theme_dir, &paths.theme_name).cache_valid() {
        return Ok(false);
    }
    write_heartbeat(paths, now)?;
    Ok(true)
}

pub fn run_scheduled(paths: &RuntimePaths) -> i32 {
    let _lock = match acquire(paths, LOCK_TIMEOUT_WORKER) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            eprintln!("icon-normalizer: skipped, another instance holds sync.lock");
            return EXIT_BUSY;
        }
        Err(exc) => {
            health::record_error(&paths.state_dir, &exc);
            return exc.exit_code;
        }
    };

    let res: Result<()> = (|| {
        renderer_owner::guard(&paths.state_dir)?;
        let store = store_for(paths);
        let policy = store.load_policy()?;
        let revision = store.revision(Some(&policy), None)?;
        let mut ctx = OperationContext {
            paths: paths.clone(),
            store,
            policy,
            revision,
            scheduled: true,
        };
        recover_transactions(&ctx)?;
        ctx.policy = ctx.store.load_policy()?;
        ctx.revision = ctx.store.revision(Some(&ctx.policy), None)?;

        if service_control::units_status()["automatic"].as_str() == Some("off") {
            return Ok(());
        }
        if fast_scheduled_ok(paths, &ctx)? {
            health::resolve(&paths.state_dir, "maintenance");
            return Ok(());
        }

        for _attempt in 0..3 {
            let before = launcher_stamp(paths);
            let manifest = read_json_file(&paths.manifest_path()).unwrap_or_else(|| json!({}));
            if is_truthy(manifest.get("restored")) {
                break;
            }
            let owner = renderer_owner::owner(&paths.state_dir);
            // The Shell listener owns theme selection when owner == "python".
            // Timer and path maintenance refresh the saved source without changing it.
            let result = if owner.as_deref() == Some("python") || !is_truthy(Some(&manifest)) {
                let engine = build_engine(&ctx.store, &ctx.policy, paths, None, true)?;
                engine.sync(true, false, None, None)?
            } else {
                apply_current(&mut ctx, false, true, false, None, false)?
            };
            let ok = result.get("ok").and_then(Value::as_bool) == Some(true);
            let warnings_empty = result
                .get("warnings")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty);
            if ok && warnings_empty {
                write_fast_stamp(paths, &ctx)?;
            }
            if launcher_stamp(paths) == before {
                break;
            }
        }
        health::resolve(&paths.state_dir, "maintenance");
        Ok(())
    })();

    match res {
        Ok(()) => EXIT_OK,
        Err(exc) => {
            health::record_error(&paths.state_dir, &exc);
            exc.exit_code
        }
    }
}

// ------------------------------------------------------------------ dispatch

fn dispatch_locked(
    op: &str,
    parsed_args: &ParsedArguments,
    scheduled: bool,
    paths: RuntimePaths,
) -> Result<Value> {
    let store = store_for(&paths);
    let policy = store.load_policy()?;
    let revision = store.revision(Some(&policy), None)?;
    let mut ctx = OperationContext {
        paths,
        store,
        policy,
        revision,
        scheduled,
    };

    if op == "scan" || op == "preview" {
        if ctx.paths.pending_path().exists()
            || ctx.paths.settings_pending_path().exists()
            || ctx.paths.revert_pending_path().exists()
        {
            return Err(ProtocolError::new(
                "RECOVERY_REQUIRED",
                "存在未完成正式事务；请执行 apply 恢复",
            ));
        }
    } else if WRITE_OPS.contains(&op) {
        if matches!(op, "apply" | "revert" | "theme.sync") {
            renderer_owner::guard(&ctx.paths.state_dir)?;
        }
        recover_transactions(&ctx)?;
        ctx.policy = ctx.store.load_policy()?;
        ctx.revision = ctx.store.revision(Some(&ctx.policy), None)?;
    }

    match (op, parsed_args) {
        ("scan", ParsedArguments::Empty) => op_scan(&ctx),
        ("preview", ParsedArguments::Preview(a)) => op_preview(a, &ctx),
        ("configure", ParsedArguments::Configure(a)) => op_configure(a, &ctx),
        ("rules.set", ParsedArguments::RulesSet(a)) => op_rules_set(a, &ctx),
        ("apply", ParsedArguments::Apply(a)) => op_apply(a, &mut ctx),
        ("automation.set", ParsedArguments::AutomationSet(a)) => op_automation(a, &ctx),
        ("revert", ParsedArguments::Empty) => op_revert(&ctx),
        ("profiles.list", ParsedArguments::Empty) => op_profiles_list(&ctx),
        ("profiles.save", ParsedArguments::ProfilesSave(a)) => op_profiles_save(a, &ctx),
        ("profiles.delete", ParsedArguments::ProfilesDelete(a)) => op_profiles_delete(a, &ctx),
        ("theme.follow", ParsedArguments::ThemeFollow(a)) => op_theme_follow(a, &ctx),
        ("theme.sync", ParsedArguments::ThemeSync(a)) => op_theme_sync(a, &mut ctx),
        _ => Err(ProtocolError::new(
            "INTERNAL_ERROR",
            format!("Mismatched dispatch for operation {op}"),
        )),
    }
}

fn handle_inner(raw: &[u8], scheduled: bool, paths: Option<RuntimePaths>) -> (i32, Value) {
    let effective_paths = paths.unwrap_or_else(|| RuntimePaths::from_environment(None));
    let parsed = match protocol::parse_request(raw) {
        Ok(req) => req,
        Err(exc) => {
            return (exc.exit_code, protocol::response_err(&exc));
        }
    };
    let rid = parsed.request_id;
    let op = parsed.operation;
    let parsed_args = match protocol::validate(&op, &parsed.arguments) {
        Ok(args) => args,
        Err(err) => {
            let exc = err.with_context(Some(rid), Some(op));
            return (exc.exit_code, protocol::response_err(&exc));
        }
    };

    if op == "status" || op == "doctor" {
        let res = if op == "status" {
            op_status(&effective_paths)
        } else {
            Ok(op_doctor(&effective_paths))
        };
        return match res {
            Ok(result) => (
                EXIT_OK,
                protocol::response_ok(Some(&rid), Some(&op), result, None),
            ),
            Err(err) => {
                let exc = err.with_context(Some(rid), Some(op));
                health::record_error(&effective_paths.state_dir, &exc);
                (exc.exit_code, protocol::response_err(&exc))
            }
        };
    }

    let timeout = if scheduled {
        LOCK_TIMEOUT_WORKER
    } else if matches!(op.as_str(), "scan" | "preview" | "profiles.list") {
        LOCK_TIMEOUT_READ
    } else {
        LOCK_TIMEOUT_UI
    };

    let _lock = match acquire(&effective_paths, timeout) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            let exc = ProtocolError::new("BUSY", "后台正在处理图标，请稍后重试")
                .with_retryable(true)
                .with_context(Some(rid), Some(op));
            health::record_error(&effective_paths.state_dir, &exc);
            return (exc.exit_code, protocol::response_err(&exc));
        }
        Err(err) => {
            let exc = err.with_context(Some(rid), Some(op));
            health::record_error(&effective_paths.state_dir, &exc);
            return (exc.exit_code, protocol::response_err(&exc));
        }
    };

    match dispatch_locked(&op, &parsed_args, scheduled, effective_paths.clone()) {
        Ok(result) => (
            EXIT_OK,
            protocol::response_ok(Some(&rid), Some(&op), result, None),
        ),
        Err(err) => {
            let exc = err.with_context(Some(rid), Some(op));
            health::record_error(&effective_paths.state_dir, &exc);
            (exc.exit_code, protocol::response_err(&exc))
        }
    }
}

/// Handle a single JSON protocol request and emit the response envelope on stdout.
pub fn handle(raw: &[u8], scheduled: bool, paths: Option<RuntimePaths>) -> i32 {
    let (code, response) = handle_inner(raw, scheduled, paths);
    protocol::emit(&response);
    code
}

/// CLI entrypoint (`--json` or `--scheduled`), matching Python `control.main`.
pub fn main(args: &[String]) -> i32 {
    let mut flag_json = false;
    let mut flag_scheduled = false;

    for arg in args.iter().skip(1) {
        match arg.as_str() {
            "--json" => flag_json = true,
            "--scheduled" => flag_scheduled = true,
            "-h" | "--help" => {
                println!(
                    "usage: icon-normalizer [--json | --scheduled]\n\n\
                     Icon Normalizer unified backend control\n\n\
                     options:\n  \
                     --json       one JSON request on stdin, one JSON response on stdout\n  \
                     --scheduled  systemd worker mode: apply with current policy, no stdin"
                );
                return EXIT_OK;
            }
            other => {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "icon-normalizer: unrecognized argument: {other}");
                return EXIT_INPUT;
            }
        }
    }

    let paths = RuntimePaths::from_environment(None);
    if flag_scheduled {
        return run_scheduled(&paths);
    }
    if !flag_json {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "icon-normalizer: use --json (stdin request) or --scheduled");
        return EXIT_INPUT;
    }

    let mut raw = Vec::new();
    let stdin = io::stdin();
    let mut limited = stdin.lock().take((protocol::MAX_STDIN + 1) as u64);
    if let Err(err) = limited.read_to_end(&mut raw) {
        let exc = ProtocolError::new("IO_ERROR", format!("Failed to read stdin: {err}"));
        protocol::emit(&protocol::response_err(&exc));
        return EXIT_OTHER;
    }
    handle(&raw, false, Some(paths))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba, RgbaImage};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    static SANDBOX_SEQ: AtomicU64 = AtomicU64::new(0);

    struct EnvGuard {
        saved: Vec<(String, Option<String>)>,
    }

    impl EnvGuard {
        fn new() -> Self {
            Self { saved: Vec::new() }
        }

        fn set(&mut self, key: &str, val: Option<&str>) {
            if !self.saved.iter().any(|(k, _)| k == key) {
                self.saved.push((key.to_string(), env::var(key).ok()));
            }
            unsafe {
                match val {
                    Some(v) => env::set_var(key, v),
                    None => env::remove_var(key),
                }
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, prev) in self.saved.iter().rev() {
                unsafe {
                    match prev {
                        Some(v) => env::set_var(key, v),
                        None => env::remove_var(key),
                    }
                }
            }
        }
    }

    struct ControlSandbox {
        root: PathBuf,
        paths: RuntimePaths,
        icons_root: PathBuf,
        sys_apps_dir: PathBuf,
        bin_dir: PathBuf,
    }

    impl ControlSandbox {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let seq = SANDBOX_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = env::temp_dir().join(format!(
                "icon-norm-ctrl-{label}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            let home = root.join("home");
            let share = root.join("system/share");
            let icons_root = share.join("icons");
            let base = icons_root.join("FixtureBase");
            let user_applications = home.join(".local/share/applications");
            let sys_apps_dir = share.join("applications");
            let state_dir = home.join(".local/state/icon-normalizer");
            let theme_dir = home.join(".local/share/icons/DockNormalized");
            let preview_root = root.join("preview-cache");
            let libexec = root.join("libexec");
            let bin_dir = root.join("bin");

            fs::create_dir_all(base.join("256x256/apps")).unwrap();
            fs::create_dir_all(&user_applications).unwrap();
            fs::create_dir_all(&sys_apps_dir).unwrap();
            fs::create_dir_all(&state_dir).unwrap();
            fs::create_dir_all(&libexec).unwrap();
            fs::create_dir_all(&bin_dir).unwrap();
            fs::write(
                base.join("index.theme"),
                "[Icon Theme]\nName=FixtureBase\nComment=fixture\nDirectories=256x256/apps\n\n[256x256/apps]\nSize=256\nType=Fixed\nContext=Applications\n",
            )
            .unwrap();

            let paths = RuntimePaths {
                home,
                state_dir,
                theme_dir,
                theme_name: "DockNormalized".to_string(),
                user_applications,
                preview_root,
                libexec,
            };

            Self {
                root,
                paths,
                icons_root,
                sys_apps_dir,
                bin_dir,
            }
        }

        fn make_rect_png(&self, icon_name: &str, extent: u32) -> (PathBuf, String) {
            let path = self
                .icons_root
                .join("FixtureBase/256x256/apps")
                .join(format!("{icon_name}.png"));
            let mut img: RgbaImage = ImageBuffer::new(256, 256);
            let off = (256 - extent) / 2;
            for y in off..off + extent {
                for x in off..off + extent {
                    img.put_pixel(x, y, Rgba([220, 60, 60, 255]));
                }
            }
            img.save(&path).unwrap();
            let sha = sha_hex(&fs::read(&path).unwrap());
            (path, sha)
        }

        fn make_desktop(&self, filename: &str, name: &str, icon: &str) -> PathBuf {
            let path = self.sys_apps_dir.join(filename);
            fs::write(
                &path,
                format!(
                    "[Desktop Entry]\nType=Application\nName={name}\nIcon={icon}\nExec=/usr/bin/true\n"
                ),
            )
            .unwrap();
            path
        }

        fn install_systemctl_stub(&self, automatic_on: bool) {
            let state_file = self.root.join("systemctl-state.txt");
            fs::write(&state_file, if automatic_on { "on" } else { "off" }).unwrap();
            let script = format!(
                r#"#!/bin/sh
set -eu
STATE_FILE="{state_file}"
shift # --user
cmd="$1"
shift
case "$cmd" in
  show)
    mode="$(cat "$STATE_FILE")"
    if [ "$mode" = "on" ]; then
      uf="enabled"
      act="active"
    else
      uf="disabled"
      act="inactive"
    fi
    for u in "$@"; do
      case "$u" in
        --*) ;;
        icon-normalizer.*)
          printf "Id=%s\nLoadState=loaded\nUnitFileState=%s\nActiveState=%s\nSubState=running\n\n" "$u" "$uf" "$act"
          ;;
      esac
    done
    ;;
  enable)
    printf "on" > "$STATE_FILE"
    ;;
  disable)
    printf "off" > "$STATE_FILE"
    ;;
  start)
    printf "on" > "$STATE_FILE"
    ;;
  stop)
    printf "off" > "$STATE_FILE"
    ;;
esac
"#,
                state_file = state_file.display()
            );
            let bin = self.bin_dir.join("systemctl");
            fs::write(&bin, script).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn install_gsettings_stub(&self, initial_theme: &str) {
            let theme_file = self.root.join("gsettings-theme.txt");
            fs::write(&theme_file, initial_theme).unwrap();
            let script = format!(
                r#"#!/bin/sh
set -eu
THEME_FILE="{theme_file}"
cmd="$1"
case "$cmd" in
  --version)
    echo "2.80.0"
    ;;
  get)
    key="$3"
    case "$key" in
      icon-theme)
        printf "'%s'\n" "$(cat "$THEME_FILE")"
        ;;
      color-scheme)
        printf "'default'\n"
        ;;
      accent-color)
        printf "'blue'\n"
        ;;
    esac
    ;;
  set)
    key="$3"
    val="$4"
    if [ "$key" = "icon-theme" ]; then
      printf "%s" "$val" > "$THEME_FILE"
    fi
    ;;
esac
"#,
                theme_file = theme_file.display()
            );
            let bin = self.bin_dir.join("gsettings");
            fs::write(&bin, script).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn configure_env(&self, guard: &mut EnvGuard) {
            let app_dirs = format!(
                "{}:{}",
                self.paths.user_applications.display(),
                self.sys_apps_dir.display()
            );
            let search_path = format!(
                "{}:{}",
                self.paths.home.join(".local/share/icons").display(),
                self.icons_root.display()
            );
            let orig_path = env::var("PATH").unwrap_or_default();
            let new_path = format!("{}:{orig_path}", self.bin_dir.display());
            guard.set("PATH", Some(&new_path));
            guard.set("HOME", Some(self.paths.home.to_str().unwrap()));
            guard.set("ICON_NORMALIZER_APPLICATION_DIRS", Some(&app_dirs));
            guard.set("ICON_NORMALIZER_ICON_SEARCH_PATH", Some(&search_path));
            guard.set("ICON_NORMALIZER_LOCK_FD", None);
            guard.set("ICON_NORMALIZER_TEST_ICON_THEME", None);
            guard.set("XDG_CURRENT_DESKTOP", Some("GNOME"));
        }

        fn call(&self, op: &str, args: Value) -> (i32, Value) {
            let req = json!({
                "api_version": 1,
                "request_id": format!("req-{op}"),
                "operation": op,
                "arguments": args,
            });
            let raw = serde_json::to_vec(&req).unwrap();
            handle_inner(&raw, false, Some(self.paths.clone()))
        }
    }

    impl Drop for ControlSandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn cli_main_rejects_missing_or_invalid_flags() {
        assert_eq!(main(&["icon-normalizer".into()]), EXIT_INPUT);
        assert_eq!(
            main(&["icon-normalizer".into(), "--bogus".into()]),
            EXIT_INPUT
        );
        assert_eq!(main(&["icon-normalizer".into(), "--help".into()]), EXIT_OK);
    }

    #[test]
    fn status_doctor_configure_rules_profiles_theme_follow_via_handle() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sb = ControlSandbox::new("ops");
        sb.install_systemctl_stub(false);
        sb.install_gsettings_stub("FixtureBase");
        let mut guard = EnvGuard::new();
        sb.configure_env(&mut guard);

        // 1. status (via public handle() and handle_inner())
        let status_req = serde_json::to_vec(&json!({
            "api_version": 1,
            "request_id": "r1",
            "operation": "status",
            "arguments": {},
        }))
        .unwrap();
        assert_eq!(handle(&status_req, false, Some(sb.paths.clone())), EXIT_OK);

        let (code, status_resp) = sb.call("status", json!({}));
        assert_eq!(code, EXIT_OK);
        assert_eq!(status_resp["ok"], true);
        let res = &status_resp["result"];
        assert_eq!(res["installed"], false);
        assert_eq!(res["backend_version"], BACKEND_VERSION);
        assert!(res.get("implementation").is_none());
        assert_eq!(res["guarded_theme_sync"], true);
        assert_eq!(res["theme_follow"], true);
        let rev0 = res["revision"].as_str().unwrap().to_string();

        // 2. doctor
        let (code, doc_resp) = sb.call("doctor", json!({}));
        assert_eq!(code, EXIT_OK);
        assert_eq!(doc_resp["result"]["implementation"], IMPLEMENTATION);
        assert_eq!(doc_resp["result"]["checks"]["pillow"]["native"], true);
        assert_eq!(doc_resp["result"]["checks"]["numpy"]["native"], true);
        assert_eq!(doc_resp["result"]["checks"]["gtk3"]["native"], true);
        assert_eq!(doc_resp["result"]["checks"]["systemd_user"]["ok"], true);

        // 3. configure + revision conflict
        let (bad_code, bad_cfg) = sb.call(
            "configure",
            json!({
                "expected_revision": "f".repeat(64),
                "patch": {"target": 0.85},
            }),
        );
        assert_eq!(bad_code, EXIT_BUSY);
        assert_eq!(bad_cfg["error"]["code"], "REVISION_CONFLICT");

        let (code, cfg_resp) = sb.call(
            "configure",
            json!({
                "expected_revision": rev0,
                "patch": {"target": 0.85, "deadband": 0.03, "inner": 0.72},
            }),
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(cfg_resp["result"]["changed"], true);
        assert_eq!(cfg_resp["result"]["effective_policy"]["target"], 0.85);
        let rev1 = cfg_resp["result"]["revision"].as_str().unwrap().to_string();
        assert_ne!(rev1, rev0);

        // 4. rules.set (skip -> unskip -> full -> reset)
        let icon_id = hash_icon_name("demo-app");
        let (code, r1) = sb.call(
            "rules.set",
            json!({
                "expected_revision": rev1,
                "icon_id": icon_id,
                "rule": {"skip": true},
            }),
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(r1["result"]["rule"], json!({"skip": true}));
        let rev2 = r1["result"]["revision"].as_str().unwrap().to_string();

        let (code, r2) = sb.call(
            "rules.set",
            json!({
                "expected_revision": rev2,
                "icon_id": icon_id,
                "rule": {"skip": false},
            }),
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(r2["result"]["rule"], json!({"reset": true}));
        let rev3 = r2["result"]["revision"].as_str().unwrap().to_string();

        let src_sha = "a".repeat(64);
        let (code, r3) = sb.call(
            "rules.set",
            json!({
                "expected_revision": rev3,
                "icon_id": icon_id,
                "rule": {
                    "skip": false,
                    "classification": "glyph",
                    "source_sha256": src_sha,
                },
            }),
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(r3["result"]["rule"]["classification"], "glyph");
        let rev4 = r3["result"]["revision"].as_str().unwrap().to_string();

        let (code, r4) = sb.call(
            "rules.set",
            json!({
                "expected_revision": rev4,
                "icon_id": icon_id,
                "rule": {"reset": true},
            }),
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(r4["result"]["rule"], json!({"reset": true}));

        // 5. profiles.list -> profiles.save -> profiles.delete
        let (code, p_list) = sb.call("profiles.list", json!({}));
        assert_eq!(code, EXIT_OK);
        let p_rev0 = p_list["result"]["profiles_revision"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(p_list["result"]["profiles"], json!([]));

        let (code, p_save) = sb.call(
            "profiles.save",
            json!({
                "expected_profiles_revision": p_rev0,
                "name": "Balanced",
                "parameters": {"target": 0.84, "deadband": 0.02, "inner": 0.70},
            }),
        );
        assert_eq!(code, EXIT_OK);
        let pid = p_save["result"]["profile"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let p_rev1 = p_save["result"]["profiles_revision"]
            .as_str()
            .unwrap()
            .to_string();

        let (code, p_del) = sb.call(
            "profiles.delete",
            json!({
                "expected_profiles_revision": p_rev1,
                "profile_id": pid,
            }),
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(p_del["result"]["profiles"], json!([]));

        // 6. theme.follow
        let (code, tf) = sb.call("theme.follow", json!({"enabled": false}));
        assert_eq!(code, EXIT_OK);
        assert_eq!(tf["result"]["enabled"], false);
        assert!(!theme_follow::enabled(&sb.paths.state_dir).unwrap());
    }

    #[test]
    fn scan_preview_apply_and_revert_flow() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sb = ControlSandbox::new("flow");
        sb.install_systemctl_stub(true);
        sb.install_gsettings_stub("FixtureBase");
        let mut guard = EnvGuard::new();
        sb.configure_env(&mut guard);

        let (_icon_path, src_sha) = sb.make_rect_png("demo-small", 140);
        sb.make_desktop("demo.desktop", "Demo App", "demo-small");

        // Persist initial policy (as installer/configure does) so base_theme stays FixtureBase after activation.
        let (_, init_st) = sb.call("status", json!({}));
        let init_rev = init_st["result"]["revision"].as_str().unwrap().to_string();
        let (cfg_code, _) = sb.call(
            "configure",
            json!({
                "expected_revision": init_rev,
                "patch": {"target": 0.83},
            }),
        );
        assert_eq!(cfg_code, EXIT_OK);

        // 1. scan
        let (code, scan_resp) = sb.call("scan", json!({}));
        assert_eq!(code, EXIT_OK);
        assert_eq!(scan_resp["ok"], true);
        let groups = scan_resp["result"]["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["icon_name"], "demo-small");
        assert_eq!(groups[0]["action"], "enlarge");
        let icon_id = groups[0]["icon_id"].as_str().unwrap().to_string();
        let rev = scan_resp["result"]["revision"].as_str().unwrap().to_string();

        // 2. preview
        let (code, prev_resp) = sb.call(
            "preview",
            json!({
                "icon_id": icon_id,
                "source_sha256": src_sha,
                "size": 64,
                "draft": {"target": 0.85},
            }),
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(prev_resp["result"]["action"], "enlarge");
        assert!(!prev_resp["result"]["proposed_png_base64"]
            .as_str()
            .unwrap()
            .is_empty());

        if theme::cache_binary().is_none() {
            return;
        }

        // 3. apply (activate = true)
        let (code, apply_resp) = sb.call(
            "apply",
            json!({
                "expected_revision": rev,
                "activate": true,
            }),
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(apply_resp["result"]["applied"], true);
        assert_eq!(apply_resp["result"]["theme_activation"], "applied");
        assert!(sb.paths.theme_dir.join("256x256/apps/demo-small.png").is_file());

        // status shows installed and active
        let (code, st_resp) = sb.call("status", json!({}));
        assert_eq!(code, EXIT_OK);
        assert_eq!(st_resp["result"]["installed"], true);
        assert_eq!(st_resp["result"]["overlay_in_use"], true);
        assert_eq!(st_resp["result"]["stale"], false);

        // 4. revert
        let (code, rev_resp) = sb.call("revert", json!({}));
        assert_eq!(code, EXIT_OK);
        assert_eq!(rev_resp["result"]["reverted"], true);
        assert_eq!(rev_resp["result"]["restored_theme"], "FixtureBase");
        assert!(!sb.paths.theme_dir.join("256x256/apps/demo-small.png").exists());
        assert!(!sb.paths.state_dir.join(FAST_STAMP_NAME).exists());
    }

    #[test]
    fn run_scheduled_fast_stamp_hit_and_invalidation() {
        if theme::cache_binary().is_none() {
            return;
        }
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sb = ControlSandbox::new("sched");
        sb.install_systemctl_stub(true);
        sb.install_gsettings_stub("DockNormalized");
        let mut guard = EnvGuard::new();
        sb.configure_env(&mut guard);

        sb.make_rect_png("fast-icon", 160);
        sb.make_desktop("fast.desktop", "Fast App", "fast-icon");
        renderer_owner::claim(&sb.paths.state_dir, "rust").unwrap();
        let store = ConfigStore::new(
            &sb.paths.state_dir,
            Some(PolicyDefaults {
                base_theme: "FixtureBase".to_string(),
                ..PolicyDefaults::default()
            }),
        );
        store.write_policy_if_changed(&store.load_policy().unwrap()).unwrap();

        // First scheduled run builds theme and writes fast-stamp.json + heartbeat.
        assert_eq!(run_scheduled(&sb.paths), EXIT_OK);
        let stamp_path = sb.paths.state_dir.join(FAST_STAMP_NAME);
        assert!(stamp_path.is_file());
        let stamp = read_json_file(&stamp_path).unwrap();
        assert_eq!(stamp["version"], 1);
        assert_eq!(stamp["implementation"], IMPLEMENTATION);
        assert_eq!(stamp["owner"], "rust");
        assert!(sb.paths.state_dir.join(HEARTBEAT_NAME).is_file());

        let (_, first_status) = sb.call("status", json!({}));
        let first_check = first_status["result"]["last_check_at"].clone();
        let first_apply = first_status["result"]["last_apply_at"].clone();
        assert!(first_check.is_string());

        // Second scheduled run hits fast-stamp without re-running engine (last_apply_at unchanged, last_check_at advances).
        thread::sleep(Duration::from_millis(15));
        assert_eq!(run_scheduled(&sb.paths), EXIT_OK);
        let (_, second_status) = sb.call("status", json!({}));
        assert_ne!(second_status["result"]["last_check_at"], first_check);
        assert_eq!(second_status["result"]["last_apply_at"], first_apply);

        // Invalidate fast-stamp via stray PNG in DockNormalized; scheduled run cleans it up.
        let stray = sb.paths.theme_dir.join("16x16/apps/stray-alien.png");
        fs::write(&stray, b"alien").unwrap();
        assert_eq!(run_scheduled(&sb.paths), EXIT_OK);
        assert!(!stray.exists());

        // Invalidate fast-stamp via new .desktop file; scheduled run updates launcher_sha.
        let prev_launcher_sha = read_json_file(&stamp_path).unwrap()["launcher_sha"].clone();
        sb.make_desktop("second.desktop", "Second App", "fast-icon");
        assert_eq!(run_scheduled(&sb.paths), EXIT_OK);
        let next_launcher_sha = read_json_file(&stamp_path).unwrap()["launcher_sha"].clone();
        assert_ne!(next_launcher_sha, prev_launcher_sha);

        // Invalidate fast-stamp via expired full_verify_at_unix (> 86400s).
        let mut expired = read_json_file(&stamp_path).unwrap();
        expired["full_verify_at_unix"] = json!(now_unix_f64() - 90_000.0);
        fs::write(&stamp_path, serde_json::to_vec(&expired).unwrap()).unwrap();
        assert_eq!(run_scheduled(&sb.paths), EXIT_OK);
        let refreshed = read_json_file(&stamp_path).unwrap();
        assert!(
            now_unix_f64() - refreshed["full_verify_at_unix"].as_f64().unwrap() < 60.0
        );
    }

    #[test]
    fn busy_probe_and_nonblocking_lock_contention() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sb = ControlSandbox::new("lock");
        let mut guard = EnvGuard::new();
        sb.configure_env(&mut guard);

        assert!(!busy_probe(&sb.paths));
        let held = acquire(&sb.paths, 0.0).unwrap().expect("lock should succeed");
        assert!(busy_probe(&sb.paths));

        let (code, resp) = sb.call("scan", json!({}));
        assert_eq!(code, EXIT_BUSY);
        assert_eq!(resp["ok"], false);
        assert_eq!(resp["error"]["code"], "BUSY");
        assert_eq!(resp["error"]["retryable"], true);

        drop(held);
        assert!(!busy_probe(&sb.paths));
    }

    #[test]
    fn automation_theme_sync_renderer_guard_and_pending_recovery() {
        if theme::cache_binary().is_none() {
            return;
        }
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sb = ControlSandbox::new("extra");
        sb.install_systemctl_stub(false);
        sb.install_gsettings_stub("FixtureBase");
        let mut guard = EnvGuard::new();
        sb.configure_env(&mut guard);

        sb.make_rect_png("sync-icon", 150);
        sb.make_desktop("sync.desktop", "Sync App", "sync-icon");
        let store = ConfigStore::new(
            &sb.paths.state_dir,
            Some(PolicyDefaults {
                base_theme: "FixtureBase".to_string(),
                ..PolicyDefaults::default()
            }),
        );
        store.write_policy_if_changed(&store.load_policy().unwrap()).unwrap();

        // 1. automation.set enables units
        let (code, auto_resp) = sb.call("automation.set", json!({"enabled": true}));
        assert_eq!(code, EXIT_OK);
        assert_eq!(auto_resp["result"]["enabled"], true);
        assert_eq!(auto_resp["result"]["units"]["automatic"], "on");

        // 2. scan blocked when pending.json exists -> RECOVERY_REQUIRED, then apply recovers
        atomic_write(&sb.paths.pending_path(), br#"{"ops":[]}"#, 0o600).unwrap();
        let (scan_code, scan_err) = sb.call("scan", json!({}));
        assert_eq!(scan_code, crate::errors::EXIT_CONFLICT);
        assert_eq!(scan_err["error"]["code"], "RECOVERY_REQUIRED");

        let (_, st) = sb.call("status", json!({}));
        let rev = st["result"]["revision"].as_str().unwrap().to_string();
        let (apply_code, apply_resp) = sb.call(
            "apply",
            json!({"expected_revision": rev, "activate": true}),
        );
        assert_eq!(apply_code, EXIT_OK);
        assert_eq!(apply_resp["result"]["applied"], true);
        assert!(!sb.paths.pending_path().exists());

        // 3. theme.sync follows another installed theme when theme_follow is on and automatic is on
        let other = sb.icons_root.join("OtherTheme/256x256/apps");
        fs::create_dir_all(&other).unwrap();
        fs::write(
            sb.icons_root.join("OtherTheme/index.theme"),
            "[Icon Theme]\nName=OtherTheme\nDirectories=256x256/apps\n",
        )
        .unwrap();
        let mut img: RgbaImage = ImageBuffer::new(256, 256);
        for y in 48..208 {
            for x in 48..208 {
                img.put_pixel(x, y, Rgba([60, 120, 220, 255]));
            }
        }
        img.save(other.join("sync-icon.png")).unwrap();
        sb.install_gsettings_stub("OtherTheme");

        let (sync_code, sync_resp) = sb.call(
            "theme.sync",
            json!({"expected_icon_theme": "OtherTheme"}),
        );
        assert_eq!(sync_code, EXIT_OK);
        assert_eq!(sync_resp["result"]["changed"], true);
        assert_eq!(sync_resp["result"]["source_theme"], "OtherTheme");
        assert_eq!(sync_resp["result"]["theme_activation"], "applied");

        // 4. renderer_owner gjs blocks apply/revert/scheduled
        renderer_owner::claim(&sb.paths.state_dir, "gjs").unwrap();
        let (_, st2) = sb.call("status", json!({}));
        let rev2 = st2["result"]["revision"].as_str().unwrap().to_string();
        let (guard_code, guard_resp) = sb.call(
            "apply",
            json!({"expected_revision": rev2, "activate": false}),
        );
        assert_eq!(guard_code, EXIT_OTHER);
        assert_eq!(guard_resp["error"]["code"], "RENDERER_OWNED");
        assert_eq!(run_scheduled(&sb.paths), EXIT_OTHER);
    }

    #[test]
    fn scheduled_follows_theme_without_renderer_marker() {
        if theme::cache_binary().is_none() {
            return;
        }
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sb = ControlSandbox::new("sched-follow");
        sb.install_systemctl_stub(true);
        sb.install_gsettings_stub("FixtureBase");
        let mut guard = EnvGuard::new();
        sb.configure_env(&mut guard);

        sb.make_rect_png("follow-icon", 160);
        sb.make_desktop("follow.desktop", "Follow App", "follow-icon");
        let store = ConfigStore::new(
            &sb.paths.state_dir,
            Some(PolicyDefaults {
                base_theme: "FixtureBase".to_string(),
                ..PolicyDefaults::default()
            }),
        );
        store
            .write_policy_if_changed(&store.load_policy().unwrap())
            .unwrap();

        // Apply once so DockNormalized is installed, while leaving renderer.json absent.
        let (_, st) = sb.call("status", json!({}));
        let rev = st["result"]["revision"].as_str().unwrap().to_string();
        let (apply_code, apply_resp) = sb.call(
            "apply",
            json!({"expected_revision": rev, "activate": true}),
        );
        assert_eq!(apply_code, EXIT_OK);
        assert_eq!(apply_resp["result"]["applied"], true);
        assert!(!sb.paths.state_dir.join("renderer.json").exists());

        // Add AltTheme and simulate the user switching GNOME's icon theme to AltTheme.
        let alt_dir = sb.icons_root.join("AltTheme/256x256/apps");
        fs::create_dir_all(&alt_dir).unwrap();
        fs::write(
            sb.icons_root.join("AltTheme/index.theme"),
            "[Icon Theme]\nName=AltTheme\nDirectories=256x256/apps\n",
        )
        .unwrap();
        let mut img: RgbaImage = ImageBuffer::new(256, 256);
        for y in 40..216 {
            for x in 40..216 {
                img.put_pixel(x, y, Rgba([40, 180, 90, 255]));
            }
        }
        img.save(alt_dir.join("follow-icon.png")).unwrap();
        sb.install_gsettings_stub("AltTheme");

        // Scheduled run must follow AltTheme and reactivate DockNormalized.
        assert_eq!(run_scheduled(&sb.paths), EXIT_OK);
        assert_eq!(store.load_policy().unwrap().base_theme, "AltTheme");
        assert_eq!(
            crate::gsettings::current_icon_theme(None).as_deref(),
            Some("DockNormalized")
        );

        // When theme_follow is disabled, scheduled run keeps base_theme untouched.
        theme_follow::set_enabled(&sb.paths.state_dir, false).unwrap();
        sb.install_gsettings_stub("FixtureBase");
        assert_eq!(run_scheduled(&sb.paths), EXIT_OK);
        assert_eq!(store.load_policy().unwrap().base_theme, "AltTheme");

        // When renderer.json marks owner == "python" (Shell listener active),
        // scheduled run refreshes saved source without hijacking theme selection.
        theme_follow::set_enabled(&sb.paths.state_dir, true).unwrap();
        renderer_owner::claim(&sb.paths.state_dir, "python").unwrap();
        sb.install_gsettings_stub("FixtureBase");
        assert_eq!(run_scheduled(&sb.paths), EXIT_OK);
        assert_eq!(store.load_policy().unwrap().base_theme, "AltTheme");
    }
}
