use crate::core::transaction::atomic_write;
use crate::errors::{ProtocolError, Result};
use crate::fingerprints::numeric_canonical;
use crate::policy::{
    compute_revision, validate_policy_mapping, Policy, PolicyDefaults, SCHEMA_VERSION, SIZE_LADDER,
};
use crate::protocol::Patch;
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub fn read_json_file(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_json_file(path: &Path, payload: &Value) -> Result<()> {
    write_json_file_mode(path, payload, 0o600)
}

pub fn write_json_file_mode(path: &Path, payload: &Value, mode: u32) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(payload)
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("serialize json: {e}")))?;
    atomic_write(path, &bytes, mode)
}

fn invalid_config(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new("INVALID_CONFIG", message)
}

/// Accept schema v1/v2 documents, merge over defaults, and validate.
pub fn migrate_policy(data: &Value, defaults: &PolicyDefaults) -> Result<Policy> {
    let mut obj = data
        .as_object()
        .cloned()
        .ok_or_else(|| invalid_config("config.json must be an object"))?;

    if let Some(nested) = obj.get("policy") {
        let nested_obj = nested
            .as_object()
            .ok_or_else(|| invalid_config("config.policy must be an object"))?;
        let mut merged = nested_obj.clone();
        let sv = obj
            .get("schema_version")
            .cloned()
            .unwrap_or_else(|| Value::from(SCHEMA_VERSION));
        merged.insert("schema_version".to_string(), sv);
        obj = merged;
    }

    for key in ["target", "deadband", "inner"] {
        if let Some(val) = obj.get(key)
            && (val.is_boolean() || !val.is_number() || val.as_f64().is_none_or(|f| !f.is_finite()))
        {
            return Err(invalid_config(format!("config.{key} must be a number")));
        }
    }

    if let Some(base) = obj.get("base_theme") {
        let valid = base.as_str().is_some_and(|s| !s.trim().is_empty());
        if !valid {
            return Err(invalid_config("config.base_theme must be a non-empty string"));
        }
    }

    let mut version = match obj.get("schema_version") {
        None => 1_i64,
        Some(v) => {
            if v.is_boolean() || !v.is_number() {
                return Err(invalid_config("config.schema_version must be an integer"));
            }
            v.as_i64()
                .ok_or_else(|| invalid_config("config.schema_version must be an integer"))?
        }
    };
    if version == 1 {
        version = SCHEMA_VERSION as i64;
    }
    if version != SCHEMA_VERSION as i64 {
        return Err(invalid_config(format!(
            "unsupported config schema_version {version}"
        )));
    }

    let target = obj
        .get("target")
        .and_then(Value::as_f64)
        .unwrap_or(defaults.target);
    let deadband = obj
        .get("deadband")
        .and_then(Value::as_f64)
        .unwrap_or(defaults.deadband);
    let inner = obj
        .get("inner")
        .and_then(Value::as_f64)
        .unwrap_or(defaults.inner);
    let base_theme = obj
        .get("base_theme")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| defaults.base_theme.clone());

    let policy = Policy {
        target,
        deadband,
        inner,
        sizes: SIZE_LADDER.to_vec(),
        base_theme,
    };
    validate_policy_mapping(&policy.to_value()).map_err(invalid_config)?;
    Ok(policy)
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    pub state_dir: PathBuf,
    pub config_path: PathBuf,
    pub rules_path: PathBuf,
    pub defaults: PolicyDefaults,
}

impl ConfigStore {
    pub fn new(state_dir: impl Into<PathBuf>, defaults: Option<PolicyDefaults>) -> Self {
        let state_dir = state_dir.into();
        let config_path = state_dir.join("config.json");
        let rules_path = state_dir.join("user-rules.json");
        Self {
            state_dir,
            config_path,
            rules_path,
            defaults: defaults.unwrap_or_default(),
        }
    }

    pub fn load_policy(&self) -> Result<Policy> {
        if !self.config_path.exists() {
            return Ok(self.defaults.policy());
        }
        let raw = fs::read_to_string(&self.config_path)
            .map_err(|e| invalid_config(format!("config.json unreadable: {e}")))?;
        let data: Value = serde_json::from_str(&raw)
            .map_err(|e| invalid_config(format!("config.json is invalid JSON: {e}")))?;
        migrate_policy(&data, &self.defaults)
    }

    pub fn load_rules(&self) -> Result<Map<String, Value>> {
        if !self.rules_path.exists() {
            let mut empty = Map::new();
            empty.insert("schema_version".to_string(), Value::from(1));
            empty.insert("icons".to_string(), Value::Object(Map::new()));
            return Ok(empty);
        }
        let raw = fs::read_to_string(&self.rules_path)
            .map_err(|e| invalid_config(format!("user-rules.json unreadable: {e}")))?;
        let data: Value =
            serde_json::from_str(&raw).map_err(|_| invalid_config("user-rules.json is corrupt"))?;
        let obj = data
            .as_object()
            .ok_or_else(|| invalid_config("user-rules.json is corrupt"))?;
        let schema_ok = match obj.get("schema_version") {
            None => true,
            Some(v) => !v.is_boolean() && v.as_i64() == Some(1),
        };
        let icons_ok = obj.get("icons").is_some_and(Value::is_object);
        if !schema_ok || !icons_ok {
            return Err(invalid_config("user-rules.json is corrupt"));
        }
        Ok(obj.clone())
    }

    pub fn policy_document(&self, policy: &Policy) -> Value {
        let mut doc = match policy.to_value() {
            Value::Object(map) => map,
            _ => unreachable!(),
        };
        doc.insert("schema_version".to_string(), Value::from(SCHEMA_VERSION));
        Value::Object(doc)
    }

    pub fn write_policy_if_changed(&self, policy: &Policy) -> Result<bool> {
        let document = self.policy_document(policy);
        if self.config_path.exists()
            && let Some(existing) = read_json_file(&self.config_path)
            && numeric_canonical(existing) == numeric_canonical(document.clone())
        {
            return Ok(false);
        }
        let bytes = serde_json::to_vec_pretty(&document)
            .map_err(|e| ProtocolError::new("IO_ERROR", format!("serialize config.json: {e}")))?;
        atomic_write(&self.config_path, &bytes, 0o600)?;
        Ok(true)
    }

    pub fn write_rules_if_changed(&self, rules: &Map<String, Value>) -> Result<bool> {
        let document = Value::Object(rules.clone());
        if self.rules_path.exists()
            && let Some(existing) = read_json_file(&self.rules_path)
            && numeric_canonical(existing) == numeric_canonical(document.clone())
        {
            return Ok(false);
        }
        let bytes = serde_json::to_vec_pretty(&document)
            .map_err(|e| ProtocolError::new("IO_ERROR", format!("serialize user-rules.json: {e}")))?;
        atomic_write(&self.rules_path, &bytes, 0o600)?;
        Ok(true)
    }

    pub fn revision(
        &self,
        policy: Option<&Policy>,
        rules: Option<&Map<String, Value>>,
    ) -> Result<String> {
        let loaded_policy;
        let effective = match policy {
            Some(p) => p,
            None => {
                loaded_policy = self.load_policy()?;
                &loaded_policy
            }
        };
        let loaded_rules;
        let rules_map = match rules {
            Some(r) => r,
            None => {
                loaded_rules = self.load_rules()?;
                &loaded_rules
            }
        };
        let empty = Map::new();
        let icons = rules_map
            .get("icons")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        Ok(compute_revision(effective, icons))
    }

    pub fn apply_patch(&self, policy: &Policy, patch: &Patch) -> Result<Policy> {
        let updated = Policy {
            target: patch.target.unwrap_or(policy.target),
            deadband: patch.deadband.unwrap_or(policy.deadband),
            inner: patch.inner.unwrap_or(policy.inner),
            sizes: policy.sizes.clone(),
            base_theme: policy.base_theme.clone(),
        };
        validate_policy_mapping(&updated.to_value()).map_err(invalid_config)?;
        Ok(updated)
    }

    pub fn apply_patch_map(&self, policy: &Policy, patch: &Map<String, Value>) -> Result<Policy> {
        let extract = |key: &str, default: f64| -> Result<f64> {
            match patch.get(key) {
                None => Ok(default),
                Some(v) => {
                    if v.is_boolean() || !v.is_number() {
                        return Err(invalid_config(format!("patch.{key} must be a number")));
                    }
                    v.as_f64()
                        .filter(|f| f.is_finite())
                        .ok_or_else(|| invalid_config(format!("patch.{key} must be finite")))
                }
            }
        };
        let updated = Policy {
            target: extract("target", policy.target)?,
            deadband: extract("deadband", policy.deadband)?,
            inner: extract("inner", policy.inner)?,
            sizes: policy.sizes.clone(),
            base_theme: policy.base_theme.clone(),
        };
        validate_policy_mapping(&updated.to_value()).map_err(invalid_config)?;
        Ok(updated)
    }
}

fn read_override_file(path: &Path) -> Map<String, Value> {
    let Some(Value::Object(data)) = read_json_file(path) else {
        return Map::new();
    };
    match data.get("icons") {
        Some(Value::Object(icons)) => icons.clone(),
        _ => Map::new(),
    }
}

fn find_shipped_overrides(libexec: &Path) -> Option<PathBuf> {
    let direct = libexec.join("overrides.json");
    if direct.is_file() {
        return Some(direct);
    }
    // In local dev runs (e.g. target/debug or target/release), locate backend/overrides.json.
    for ancestor in libexec.ancestors().take(4) {
        let candidate = ancestor.join("backend").join("overrides.json");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Merged reviewed classifications.
///
/// Reads shipped `overrides.json` (from `libexec/overrides.json` or repo `backend/overrides.json`)
/// and merges `<state_dir>/overrides.json` on top so machine-specific entries win on collision.
pub fn load_overrides(libexec: &Path, state_dir: &Path) -> Map<String, Value> {
    let mut overrides = Map::new();
    if let Some(shipped) = find_shipped_overrides(libexec) {
        for (k, v) in read_override_file(&shipped) {
            overrides.insert(k, v);
        }
    }
    for (k, v) in read_override_file(&state_dir.join("overrides.json")) {
        overrides.insert(k, v);
    }
    overrides
}
