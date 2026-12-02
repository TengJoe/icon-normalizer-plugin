use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const SCHEMA_VERSION: u32 = 2;
pub const DEFAULT_TARGET: f64 = 0.83;
pub const DEFAULT_DEADBAND: f64 = 0.02;
pub const DEFAULT_INNER: f64 = 0.70;
pub const SIZE_LADDER: [u32; 9] = [16, 24, 32, 48, 64, 96, 128, 256, 512];
pub const CLASSES: [&str; 5] = ["plate-rect", "plate-rounded", "plate-circle", "artwork", "glyph"];

pub const TARGET_RANGE: (f64, f64) = (0.50, 0.98);
pub const DEADBAND_RANGE: (f64, f64) = (0.0, 0.10);
pub const INNER_RANGE: (f64, f64) = (0.40, 0.95);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub target: f64,
    pub deadband: f64,
    pub inner: f64,
    pub sizes: Vec<u32>,
    pub base_theme: String,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            target: DEFAULT_TARGET,
            deadband: DEFAULT_DEADBAND,
            inner: DEFAULT_INNER,
            sizes: SIZE_LADDER.to_vec(),
            base_theme: "hicolor".to_string(),
        }
    }
}

impl Policy {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("Policy serialization never fails")
    }

    pub fn from_mapping(val: &Value) -> Result<Self, String> {
        let obj = val.as_object().ok_or_else(|| "policy must be an object".to_string())?;
        let target = obj
            .get("target")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| "policy.target must be a number".to_string())?;
        let deadband = obj
            .get("deadband")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| "policy.deadband must be a number".to_string())?;
        let inner = obj
            .get("inner")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| "policy.inner must be a number".to_string())?;
        let sizes = match obj.get("sizes") {
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|v| v.as_u64().map(|n| n as u32))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| "policy.sizes must be integers".to_string())?,
            None => SIZE_LADDER.to_vec(),
            _ => return Err("policy.sizes must be an array".to_string()),
        };
        let base_theme = obj
            .get("base_theme")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "policy.base_theme must be a string".to_string())?
            .to_string();
        Ok(Self {
            target,
            deadband,
            inner,
            sizes,
            base_theme,
        })
    }

    pub fn strategy_value(&self) -> Value {
        self.to_value()
    }
}

#[derive(Debug, Clone)]
pub struct PolicyDefaults {
    pub target: f64,
    pub deadband: f64,
    pub inner: f64,
    pub base_theme: String,
}

impl Default for PolicyDefaults {
    fn default() -> Self {
        Self {
            target: DEFAULT_TARGET,
            deadband: DEFAULT_DEADBAND,
            inner: DEFAULT_INNER,
            base_theme: "hicolor".to_string(),
        }
    }
}

impl PolicyDefaults {
    pub fn policy(&self) -> Policy {
        Policy {
            target: self.target,
            deadband: self.deadband,
            inner: self.inner,
            sizes: SIZE_LADDER.to_vec(),
            base_theme: self.base_theme.clone(),
        }
    }
}

pub fn validate_policy_values(target: f64, deadband: f64, inner: f64) -> Result<(), String> {
    for (key, (lo, hi), value) in [
        ("target", TARGET_RANGE, target),
        ("deadband", DEADBAND_RANGE, deadband),
        ("inner", INNER_RANGE, inner),
    ] {
        if !value.is_finite() {
            return Err(format!("policy.{key} not finite"));
        }
        if value < lo || value > hi {
            return Err(format!("policy.{key} out of range [{lo},{hi}]"));
        }
    }
    if !(0.0 < target - deadband && target + deadband <= 1.0) {
        return Err(
            "cross-field rule violated: 0 < target-deadband and target+deadband <= 1".to_string(),
        );
    }
    Ok(())
}

pub fn validate_policy_mapping(val: &Value) -> Result<(), String> {
    let obj = val.as_object().ok_or_else(|| "policy must be an object".to_string())?;
    let mut vals = [0.0_f64; 3];
    for (idx, (key, (lo, hi))) in [
        ("target", TARGET_RANGE),
        ("deadband", DEADBAND_RANGE),
        ("inner", INNER_RANGE),
    ]
    .into_iter()
    .enumerate()
    {
        let raw = obj.get(key).ok_or_else(|| format!("policy.{key} must be a number"))?;
        if raw.is_boolean() || !raw.is_number() {
            return Err(format!("policy.{key} must be a number"));
        }
        let num = raw.as_f64().unwrap_or(f64::NAN);
        if !num.is_finite() || num < lo || num > hi {
            return Err(format!("policy.{key} out of range"));
        }
        vals[idx] = num;
    }
    validate_policy_values(vals[0], vals[1], vals[2])?;
    let sizes = obj
        .get("sizes")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "policy.sizes must be the fixed nine-size ladder".to_string())?;
    let valid_sizes = sizes.len() == SIZE_LADDER.len()
        && sizes
            .iter()
            .zip(SIZE_LADDER.iter())
            .all(|(v, &want)| !v.is_boolean() && v.as_u64() == Some(want as u64));
    if !valid_sizes {
        return Err("policy.sizes must be the fixed nine-size ladder".to_string());
    }
    let base = obj.get("base_theme").and_then(|v| v.as_str()).unwrap_or("");
    if base.trim().is_empty() {
        return Err("policy.base_theme must be a non-empty string".to_string());
    }
    Ok(())
}

/// Sort object keys recursively and serialize compactly (`sort_keys=True, separators=(",", ":")`).
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string serialize"));
                out.push(':');
                out.push_str(&canonical_json(&map[*k]));
            }
            out.push('}');
            out
        }
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(item));
            }
            out.push(']');
            out
        }
        _ => serde_json::to_string(value).expect("scalar serialize"),
    }
}

pub fn sha_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut s, "{:02x}", b);
    }
    s
}

pub fn compute_revision(policy: &Policy, user_rules: &Map<String, Value>) -> String {
    let mut basis = Map::new();
    basis.insert("policy".to_string(), policy.strategy_value());
    basis.insert("user_rules".to_string(), Value::Object(user_rules.clone()));
    sha_hex(canonical_json(&Value::Object(basis)).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_nested_keys() {
        let val = serde_json::json!({"b": 1, "a": {"d": 2, "c": 3}});
        assert_eq!(canonical_json(&val), r#"{"a":{"c":3,"d":2},"b":1}"#);
    }

    #[test]
    fn default_policy_validates() {
        let p = Policy::default();
        assert_eq!(p.target, 0.83);
        assert_eq!(p.inner, 0.70);
        assert!(validate_policy_mapping(&p.to_value()).is_ok());
    }
}
