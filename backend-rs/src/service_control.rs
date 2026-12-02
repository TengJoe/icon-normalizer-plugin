use crate::errors::Result;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const UNITS: [&str; 2] = ["icon-normalizer.timer", "icon-normalizer.path"];
pub const ALL_UNITS: [&str; 3] = [
    "icon-normalizer.service",
    "icon-normalizer.timer",
    "icon-normalizer.path",
];
pub const SERVICE_UNIT: &str = "icon-normalizer.service";

const DEFAULT_SHOW_TIMEOUT: Duration = Duration::from_secs(8);
const DEFAULT_ACTION_TIMEOUT: Duration = Duration::from_secs(25);

fn systemctl(args: &[&str], timeout: Duration) -> (Option<i32>, String, String) {
    let mut cmd = Command::new("systemctl");
    cmd.arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return (None, String::new(), err.to_string()),
    };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => match child.wait_with_output() {
                Ok(out) => {
                    return (
                        out.status.code(),
                        String::from_utf8_lossy(&out.stdout).into_owned(),
                        String::from_utf8_lossy(&out.stderr).into_owned(),
                    );
                }
                Err(err) => return (None, String::new(), err.to_string()),
            },
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (None, String::new(), "systemctl timed out".to_string());
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return (None, String::new(), err.to_string());
            }
        }
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn parse_show_fields(fields: &HashMap<String, String>) -> Map<String, Value> {
    let mut out = Map::new();
    if fields.get("LoadState").map(String::as_str) == Some("not-found") {
        out.insert("enabled".to_string(), Value::Null);
        out.insert("active".to_string(), Value::Null);
        out.insert(
            "diagnostic".to_string(),
            Value::String("unit not found".to_string()),
        );
        return out;
    }
    let unit_file_state = fields.get("UnitFileState").map(String::as_str).unwrap_or("");
    let active_state = fields.get("ActiveState").map(String::as_str).unwrap_or("");

    let enabled = match unit_file_state {
        "enabled" | "enabled-runtime" | "generated" | "transient" => Some(true),
        "static" | "disabled" | "masked" | "indirect" => Some(false),
        _ => None,
    };
    let active = match active_state {
        "active" | "activating" | "reloading" | "deactivating" => Some(true),
        "inactive" | "failed" => Some(false),
        _ => None,
    };

    let mut diag = Vec::new();
    if enabled.is_none() {
        diag.push(format!(
            "UnitFileState={}",
            fields
                .get("UnitFileState")
                .map(String::as_str)
                .unwrap_or("None")
        ));
    }
    if active.is_none() {
        diag.push(format!(
            "ActiveState={}",
            fields
                .get("ActiveState")
                .map(String::as_str)
                .unwrap_or("None")
        ));
    }

    out.insert(
        "enabled".to_string(),
        enabled.map(Value::Bool).unwrap_or(Value::Null),
    );
    out.insert(
        "active".to_string(),
        active.map(Value::Bool).unwrap_or(Value::Null),
    );
    if !diag.is_empty() {
        out.insert("diagnostic".to_string(), Value::String(diag.join("; ")));
    }
    out
}

fn show_one(unit: &str) -> Map<String, Value> {
    let (rc, out, err) = systemctl(
        &[
            "show",
            unit,
            "--no-page",
            "--property=LoadState,ActiveState,UnitFileState,SubState",
        ],
        DEFAULT_SHOW_TIMEOUT,
    );
    let mut result = Map::new();
    let Some(code) = rc else {
        result.insert("enabled".to_string(), Value::Null);
        result.insert("active".to_string(), Value::Null);
        result.insert(
            "diagnostic".to_string(),
            Value::String(format!("systemctl unavailable: {}", truncate_chars(&err, 200))),
        );
        return result;
    };
    if code != 0 {
        let trimmed = err.trim();
        let msg = if trimmed.is_empty() {
            "unit not found".to_string()
        } else {
            truncate_chars(trimmed, 200)
        };
        result.insert("enabled".to_string(), Value::Null);
        result.insert("active".to_string(), Value::Null);
        result.insert("diagnostic".to_string(), Value::String(msg));
        return result;
    }
    let mut fields = HashMap::new();
    for line in out.lines() {
        if let Some((k, v)) = line.split_once('=') {
            fields.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    parse_show_fields(&fields)
}

fn show_many(units: &[&str]) -> HashMap<String, Map<String, Value>> {
    let mut args = vec!["show"];
    args.extend_from_slice(units);
    args.push("--no-page");
    args.push("--property=Id,LoadState,ActiveState,UnitFileState,SubState");

    let (rc, out, err) = systemctl(&args, DEFAULT_SHOW_TIMEOUT);
    let Some(code) = rc else {
        let msg = format!("systemctl unavailable: {}", truncate_chars(&err, 200));
        return units
            .iter()
            .map(|&u| {
                let mut m = Map::new();
                m.insert("enabled".to_string(), Value::Null);
                m.insert("active".to_string(), Value::Null);
                m.insert("diagnostic".to_string(), Value::String(msg.clone()));
                (u.to_string(), m)
            })
            .collect();
    };
    if code != 0 {
        return units
            .iter()
            .map(|&u| (u.to_string(), show_one(u)))
            .collect();
    }

    let mut parsed: HashMap<String, Map<String, Value>> = HashMap::new();
    for block in out.trim().split("\n\n") {
        if block.trim().is_empty() {
            continue;
        }
        let mut fields = HashMap::new();
        for line in block.lines() {
            if let Some((k, v)) = line.split_once('=') {
                fields.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        let Some(unit_id) = fields.get("Id").cloned() else {
            // Test stubs that return single-unit output without Id= fall back to per-unit show.
            return units
                .iter()
                .map(|&u| (u.to_string(), show_one(u)))
                .collect();
        };
        parsed.insert(unit_id, parse_show_fields(&fields));
    }

    units
        .iter()
        .map(|&u| {
            let entry = parsed.remove(u).unwrap_or_else(|| show_one(u));
            (u.to_string(), entry)
        })
        .collect()
}

fn clean_unit(unit: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert(
        "enabled".to_string(),
        unit.get("enabled").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "active".to_string(),
        unit.get("active").cloned().unwrap_or(Value::Null),
    );
    if let Some(diag) = unit.get("diagnostic").filter(|v| !v.is_null()) {
        out.insert("diagnostic".to_string(), diag.clone());
    }
    Value::Object(out)
}

/// Query systemd user units (`service`, `timer`, `path`) in a single batched `systemctl --user show`.
pub fn units_status() -> Value {
    let shown = show_many(&ALL_UNITS);
    let service = &shown[SERVICE_UNIT];
    let timer = &shown[UNITS[0]];
    let path_unit = &shown[UNITS[1]];

    let timer_enabled = timer.get("enabled").and_then(Value::as_bool);
    let path_enabled = path_unit.get("enabled").and_then(Value::as_bool);
    let timer_active = timer.get("active").and_then(Value::as_bool);
    let path_active = path_unit.get("active").and_then(Value::as_bool);

    let automatic = match (timer_enabled, path_enabled, timer_active, path_active) {
        (Some(true), Some(true), Some(true), Some(true)) => "on",
        (Some(false), Some(false), Some(false), Some(false)) => "off",
        (Some(_), Some(_), Some(_), Some(_)) => "partial",
        _ => "unknown",
    };

    let available = !(timer_enabled.is_none() && timer_active.is_none());

    json!({
        "timer": clean_unit(timer),
        "path": clean_unit(path_unit),
        "service": clean_unit(service),
        "automatic": automatic,
        "available": available,
    })
}

fn known_triggers(status: &Value) -> bool {
    ["timer", "path"].iter().all(|name| {
        status
            .get(*name)
            .and_then(|u| u.get("enabled"))
            .and_then(Value::as_bool)
            .is_some()
            && status
                .get(*name)
                .and_then(|u| u.get("active"))
                .and_then(Value::as_bool)
                .is_some()
    })
}

fn matches_triggers(status: &Value, want: bool) -> bool {
    ["timer", "path"].iter().all(|name| {
        status
            .get(*name)
            .and_then(|u| u.get("enabled"))
            .and_then(Value::as_bool)
            == Some(want)
            && status
                .get(*name)
                .and_then(|u| u.get("active"))
                .and_then(Value::as_bool)
                == Some(want)
    })
}

/// `enable --now` / `disable --now` both triggers; restores prior state on failure.
pub fn set_enabled(enabled: bool) -> Result<Value> {
    set_enabled_timeout(enabled, DEFAULT_ACTION_TIMEOUT)
}

pub fn set_enabled_timeout(enabled: bool, timeout: Duration) -> Result<Value> {
    let before = units_status();
    if !known_triggers(&before) {
        return Ok(json!({
            "ok": false,
            "units": before,
            "before": before,
            "diagnostic": "Cannot change unknown trigger state",
        }));
    }

    let action = if enabled { "enable" } else { "disable" };
    let mut ok_all = true;
    for unit in UNITS {
        let (rc, _out, _err) = systemctl(&[action, "--now", unit], timeout);
        ok_all &= rc == Some(0);
    }

    let after = units_status();
    if !ok_all || !matches_triggers(&after, enabled) {
        let restored = restore_units_timeout(&before, timeout);
        let restored_ok = restored.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let diagnostic = if restored_ok {
            "automation change failed; prior states restored"
        } else {
            "automation change and compensation failed"
        };
        return Ok(json!({
            "ok": false,
            "units": restored["units"],
            "before": before,
            "restored": restored_ok,
            "diagnostic": diagnostic,
        }));
    }

    Ok(json!({
        "ok": true,
        "units": after,
        "before": before,
    }))
}

/// Restore each `enabled` and `active` bit independently, then verify.
pub fn restore_units(before: &Value) -> Value {
    restore_units_timeout(before, DEFAULT_ACTION_TIMEOUT)
}

pub fn restore_units_timeout(before: &Value, timeout: Duration) -> Value {
    if !known_triggers(before) {
        return json!({
            "ok": false,
            "units": units_status(),
            "diagnostic": "Unknown prior state",
        });
    }

    let mut ok = true;
    for (name, unit) in [("timer", UNITS[0]), ("path", UNITS[1])] {
        let want_enabled = before[name]["enabled"].as_bool().unwrap_or(false);
        let want_active = before[name]["active"].as_bool().unwrap_or(false);
        for action in [
            if want_enabled { "enable" } else { "disable" },
            if want_active { "start" } else { "stop" },
        ] {
            let (rc, _out, _err) = systemctl(&[action, unit], timeout);
            ok = ok && rc == Some(0);
        }
    }

    let after = units_status();
    let exact = ["timer", "path"].iter().all(|name| {
        after[*name]["enabled"] == before[*name]["enabled"]
            && after[*name]["active"] == before[*name]["active"]
    });
    json!({
        "ok": ok && exact,
        "units": after,
    })
}

/// Return `true` when `icon-normalizer.service` is `inactive` or `failed`.
pub fn wait_service_idle(timeout_secs: f64) -> bool {
    let timeout = if timeout_secs.is_finite() && timeout_secs > 0.0 {
        Duration::from_secs_f64(timeout_secs)
    } else {
        Duration::ZERO
    };
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let (rc, out, _err) = systemctl(
            &["show", SERVICE_UNIT, "--no-page", "--property=ActiveState"],
            DEFAULT_SHOW_TIMEOUT,
        );
        if rc == Some(0) {
            let mut value = "";
            for line in out.lines() {
                if let Some(rest) = line.strip_prefix("ActiveState=") {
                    value = rest.trim();
                }
            }
            if value == "inactive" || value == "failed" {
                return true;
            }
        }
        thread::sleep(Duration::from_millis(400));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_show_fields_handles_states() {
        let mut fields = HashMap::new();
        fields.insert("LoadState".into(), "loaded".into());
        fields.insert("UnitFileState".into(), "enabled".into());
        fields.insert("ActiveState".into(), "active".into());
        let parsed = parse_show_fields(&fields);
        assert_eq!(parsed.get("enabled"), Some(&Value::Bool(true)));
        assert_eq!(parsed.get("active"), Some(&Value::Bool(true)));
        assert!(!parsed.contains_key("diagnostic"));

        fields.insert("LoadState".into(), "not-found".into());
        let missing = parse_show_fields(&fields);
        assert_eq!(missing.get("enabled"), Some(&Value::Null));
        assert_eq!(missing.get("active"), Some(&Value::Null));
    }
}
