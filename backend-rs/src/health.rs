use crate::errors::ProtocolError;
use crate::policy::{canonical_json, sha_hex};
use serde_json::{Map, Value, json};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const EVENT_LIMIT: usize = 64;
pub const EXPECTED: [&str; 6] = [
    "BUSY",
    "REVISION_CONFLICT",
    "INVALID_REQUEST",
    "INVALID_CONFIG",
    "NOT_FOUND",
    "STALE_SOURCE",
];

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Format a non-negative Unix timestamp (seconds) as UTC RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_utc_rfc3339(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

pub fn now_utc_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_utc_rfc3339(secs)
}

fn safe_path(path: &Path) -> io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()?.join(path)
    };
    let mut cur = Some(abs.as_path());
    while let Some(candidate) = cur {
        match fs::symlink_metadata(candidate) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("Refusing to write through symlink: {}", candidate.display()),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        cur = candidate.parent();
    }
    Ok(abs)
}

fn atomic_write(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let abs = safe_path(path)?;
    let parent = abs
        .parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "Missing parent directory"))?;
    fs::create_dir_all(parent)?;

    let name = abs.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}-{}-{seq}.tmp", std::process::id()));

    let res = (|| -> io::Result<()> {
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
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn durable_unlink(path: &Path) -> io::Result<()> {
    let abs = safe_path(path)?;
    match fs::remove_file(&abs) {
        Ok(()) => {
            if let Some(parent) = abs.parent()
                && let Ok(dir) = File::open(parent)
            {
                let _ = dir.sync_all();
            }
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn read_json_file(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_json_file(path: &Path, payload: &Value) -> io::Result<()> {
    let text = serde_json::to_string_pretty(payload)
        .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    atomic_write(path, text.as_bytes(), 0o600)
}

struct HealthLock {
    file: File,
}

impl Drop for HealthLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn acquire_lock(state_dir: &Path) -> io::Result<HealthLock> {
    fs::create_dir_all(state_dir)?;
    let lock_path = state_dir.join("health.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&lock_path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;

    let deadline = Instant::now() + Duration::from_millis(100);
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(HealthLock { file });
        }
        let err = io::Error::last_os_error();
        let raw = err.raw_os_error();
        if raw == Some(libc::EINTR) {
            continue;
        }
        if raw == Some(libc::EWOULDBLOCK) || raw == Some(libc::EAGAIN) {
            if Instant::now() >= deadline {
                return Err(io::Error::new(ErrorKind::TimedOut, "health.lock is busy"));
            }
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        return Err(err);
    }
}

fn extract_active(data: Option<&Value>) -> Map<String, Value> {
    let Some(obj) = data.and_then(Value::as_object) else {
        return Map::new();
    };
    if let Some(active) = obj.get("active").and_then(Value::as_object) {
        return active.clone();
    }
    if obj
        .get("code")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        let mut legacy = Map::new();
        for (k, v) in obj {
            if k != "active" {
                legacy.insert(k.clone(), v.clone());
            }
        }
        let mut active = Map::new();
        active.insert("maintenance".to_string(), Value::Object(legacy));
        return active;
    }
    Map::new()
}

fn save_active(state_dir: &Path, active: &Map<String, Value>) -> io::Result<()> {
    let path = state_dir.join("last-error.json");
    if active.is_empty() {
        return durable_unlink(&path);
    }
    let latest = active
        .get("maintenance")
        .or_else(|| active.get("automation"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut doc = latest;
    doc.insert("active".to_string(), Value::Object(active.clone()));
    write_json_file(&path, &Value::Object(doc))
}

fn append_event(state_dir: &Path, kind: &str, record: &Map<String, Value>) -> io::Result<()> {
    let path = state_dir.join("health-events.json");
    let mut history = match read_json_file(&path) {
        Some(Value::Array(arr)) => arr,
        _ => Vec::new(),
    };

    let mut event = Map::new();
    event.insert("kind".to_string(), Value::String(kind.to_string()));
    event.insert("at_unix".to_string(), json!(now_unix_f64()));
    for key in [
        "code",
        "operation",
        "first_seen_unix",
        "last_seen_unix",
        "count",
    ] {
        if let Some(val) = record.get(key) {
            event.insert(key.to_string(), val.clone());
        }
    }
    history.push(Value::Object(event));
    if history.len() > EVENT_LIMIT {
        let excess = history.len() - EVENT_LIMIT;
        history.drain(..excess);
    }
    write_json_file(&path, &Value::Array(history))
}

/// Record a non-error lifecycle event (e.g. `"degraded"` when a rule goes stale).
pub fn record_event(state_dir: &Path, kind: &str, payload: &Map<String, Value>) {
    if let Err(err) = append_event(state_dir, kind, payload) {
        eprintln!("icon-normalizer: could not record health event: {err}");
    }
}

pub fn record_error(state_dir: &Path, err: &ProtocolError) {
    let persisted_config_failure = err.code == "INVALID_CONFIG"
        && err.details.get("reason").and_then(Value::as_str) == Some("PERSISTED_CONFIG_INVALID");
    if (EXPECTED.contains(&err.code.as_str()) && !persisted_config_failure)
        || matches!(
            err.operation.as_deref(),
            Some("profiles.list" | "profiles.save" | "profiles.delete" | "theme.follow")
        )
    {
        return;
    }
    if matches!(
        err.operation.as_deref(),
        Some("preview" | "status" | "doctor")
    ) && err.code != "DEPENDENCY_MISSING"
    {
        return;
    }

    let category = if err.operation.as_deref() == Some("automation.set") {
        "automation"
    } else {
        "maintenance"
    };

    let result: io::Result<()> = (|| {
        let _guard = acquire_lock(state_dir)?;
        let mut active = extract_active(read_json_file(&state_dir.join("last-error.json")).as_ref());
        let old = active.get(category).and_then(Value::as_object).cloned();

        let sig_input = json!({
            "code": err.code,
            "message": err.message,
            "details": Value::Object((*err.details).clone()),
        });
        let signature = sha_hex(canonical_json(&sig_input).as_bytes());

        let same = match old.as_ref() {
            Some(o) => {
                if let Some(old_sig) = o.get("signature").and_then(Value::as_str) {
                    old_sig == signature
                } else {
                    o.get("code").and_then(Value::as_str) == Some(err.code.as_str())
                        && o.get("message").and_then(Value::as_str) == Some(err.message.as_str())
                }
            }
            None => false,
        };

        let now = now_unix_f64();
        let first_seen = if same {
            old.as_ref()
                .and_then(|o| o.get("first_seen_unix").or_else(|| o.get("at_unix")))
                .cloned()
                .unwrap_or_else(|| json!(now))
        } else {
            json!(now)
        };
        let count = if same {
            old.as_ref()
                .and_then(|o| o.get("count"))
                .and_then(Value::as_u64)
                .unwrap_or(1)
                + 1
        } else {
            1
        };

        let mut record = Map::new();
        record.insert("code".to_string(), Value::String(err.code.clone()));
        record.insert("message".to_string(), Value::String(err.message.clone()));
        record.insert("details".to_string(), Value::Object((*err.details).clone()));
        record.insert(
            "operation".to_string(),
            Value::String(
                err.operation
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| "scheduled".to_string()),
            ),
        );
        record.insert("at_unix".to_string(), json!(now));
        record.insert("first_seen_unix".to_string(), first_seen);
        record.insert("last_seen_unix".to_string(), json!(now));
        record.insert("count".to_string(), json!(count));
        record.insert("signature".to_string(), Value::String(signature));

        active.insert(category.to_string(), Value::Object(record.clone()));
        save_active(state_dir, &active)?;
        if !same {
            let kind = if old.is_some() { "changed" } else { "failed" };
            append_event(state_dir, kind, &record)?;
            eprintln!(
                "icon-normalizer: {category} blocked: {}: {}",
                err.code, err.message
            );
        } else if count % 10 == 0 {
            eprintln!("icon-normalizer: {} persists ({count} failures)", err.code);
        }
        Ok(())
    })();

    if let Err(failure) = result {
        eprintln!("icon-normalizer: could not record health: {failure}");
    }
}

pub fn resolve(state_dir: &Path, category: &str) {
    let result: io::Result<()> = (|| {
        let _guard = acquire_lock(state_dir)?;
        let mut active = extract_active(read_json_file(&state_dir.join("last-error.json")).as_ref());
        if let Some(Value::Object(old)) = active.remove(category) {
            save_active(state_dir, &active)?;
            append_event(state_dir, "recovered", &old)?;
            let count = old.get("count").and_then(Value::as_u64).unwrap_or(1);
            eprintln!("icon-normalizer: {category} recovered after {count} failures");
        }
        Ok(())
    })();

    if let Err(failure) = result {
        eprintln!("icon-normalizer: could not resolve health: {failure}");
    }
}

pub fn status_error(state_dir: &Path) -> Option<Value> {
    let path = state_dir.join("last-error.json");
    let active = extract_active(read_json_file(&path).as_ref());
    let record = active
        .get("maintenance")
        .or_else(|| active.get("automation"))
        .and_then(Value::as_object);

    let Some(rec) = record else {
        return if path.exists() {
            Some(json!({
                "code": "IO_ERROR",
                "message": "Health receipt is unreadable",
                "details": {"reason": "invalid_health_receipt"},
            }))
        } else {
            None
        };
    };

    if !rec.get("code").is_some_and(Value::is_string)
        || !rec.get("message").is_some_and(Value::is_string)
    {
        return if path.exists() {
            Some(json!({
                "code": "IO_ERROR",
                "message": "Health receipt is unreadable",
                "details": {"reason": "invalid_health_receipt"},
            }))
        } else {
            None
        };
    }

    let mut out = Map::new();
    for (k, v) in rec {
        if k != "signature" && k != "active" {
            out.insert(k.clone(), v.clone());
        }
    }
    Some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_formatting_epoch_and_modern_dates() {
        assert_eq!(format_utc_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}
