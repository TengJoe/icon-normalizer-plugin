use crate::policy::{canonical_json, sha_hex, Policy};
use crate::version::CORE_VERSION;
use serde_json::{Map, Number, Value};

pub fn hash_icon_name(name: &str) -> String {
    sha_hex(name.as_bytes())
}

/// Fold integral floats to ints so both JSON serializers agree (1.0 vs 1, 0.0 vs 0).
pub fn numeric_canonical(value: Value) -> Value {
    match value {
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                return Value::Number(n);
            }
            if let Some(f) = n.as_f64()
                && f.is_finite()
                && f.fract() == 0.0
            {
                if f >= 0.0 && f <= (u64::MAX as f64) {
                    let u = f as u64;
                    if (u as f64) == f {
                        return Value::Number(Number::from(u));
                    }
                } else if f < 0.0 && f >= (i64::MIN as f64) {
                    let i = f as i64;
                    if (i as f64) == f {
                        return Value::Number(Number::from(i));
                    }
                }
            }
            Value::Number(n)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(numeric_canonical).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(k, numeric_canonical(v));
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// Engine-agnostic policy fingerprint, shared with the Python and GJS engines.
pub fn policy_fingerprint(policy: &Policy) -> String {
    let canonical = canonical_json(&numeric_canonical(policy.strategy_value()));
    let mut input = Vec::with_capacity(canonical.len() + CORE_VERSION.len());
    input.extend_from_slice(canonical.as_bytes());
    input.extend_from_slice(CORE_VERSION.as_bytes());
    sha_hex(&input)
}
