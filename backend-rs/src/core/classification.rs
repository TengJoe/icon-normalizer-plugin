//! Shared rule identity and classification for apply and preview.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Map, Value};

use crate::policy::{sha_hex, CLASSES};

use super::analyzer::{classify, Classification, IconMetrics};

// Rule outcome states. A rule that exists but does not apply must stay
// observable: silently falling back to automatic classification hides the
// reason an icon stops matching its reviewed appearance.
pub const RULE_STATE_NONE: &str = "none";
pub const RULE_STATE_ACTIVE: &str = "active";
pub const RULE_STATE_STALE: &str = "stale_source";
pub const RULE_STATE_UNBOUND: &str = "unbound";
pub const RULE_STATE_INVALID: &str = "invalid";

pub const ALERT_RULE_STATES: [&str; 3] = [
    RULE_STATE_STALE,
    RULE_STATE_UNBOUND,
    RULE_STATE_INVALID,
];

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

/// Return `(rule, matched_by)` with `matched_by` in `{"exact", "basename", "none"}`.
///
/// Exact matches (protocol SHA-256 ID, then raw icon string) always win. When
/// neither matches, a rule whose stored key shares the icon's file name is
/// reused if unambiguous.
pub fn lookup_rule_ex<'a>(
    rules: &'a Map<String, Value>,
    icon: &str,
    path_by_key: Option<&'a HashMap<String, String>>,
) -> (Option<&'a Map<String, Value>>, &'static str) {
    let sha_key = sha_hex(icon.as_bytes());
    let sha_hit = rules.get(&sha_key).and_then(|v| v.as_object());
    let exact = match sha_hit {
        Some(m) if !m.is_empty() => Some(m),
        _ => rules.get(icon).and_then(|v| v.as_object()),
    };
    if let Some(rule) = exact {
        return (Some(rule), "exact");
    }

    let Some(base) = Path::new(icon).file_name().and_then(|s| s.to_str()) else {
        return (None, "none");
    };
    if base.is_empty() {
        return (None, "none");
    }

    let key_path = |key: &'a str| -> &'a str {
        if let Some(map) = path_by_key
            && let Some(p) = map.get(key)
        {
            return p.as_str();
        }
        key
    };

    let mut matches = rules.iter().filter_map(|(k, v)| {
        let kp = key_path(k);
        let name = Path::new(kp).file_name().and_then(|s| s.to_str())?;
        if name == base {
            v.as_object()
        } else {
            None
        }
    });
    if let Some(first) = matches.next()
        && matches.next().is_none()
    {
        return (Some(first), "basename");
    }
    (None, "none")
}

pub fn lookup_rule<'a>(rules: &'a Map<String, Value>, icon: &str) -> Option<&'a Map<String, Value>> {
    lookup_rule_ex(rules, icon, None).0
}

/// Resolve a user rule and explain the outcome.
///
/// Returns `(decision, state, detail)` where `state` is one of `RULE_STATE_*`.
pub fn describe_rule(
    rule: Option<&Map<String, Value>>,
    digest: Option<&str>,
    matched_by: &str,
) -> (Option<Map<String, Value>>, &'static str, Map<String, Value>) {
    let Some(rule) = rule else {
        return (None, RULE_STATE_NONE, Map::new());
    };
    if rule.is_empty() || is_truthy(rule.get("reset")) {
        return (None, RULE_STATE_NONE, Map::new());
    }
    if is_truthy(rule.get("skip")) {
        let mut dec = Map::new();
        dec.insert("skip".to_string(), Value::Bool(true));
        dec.insert("class".to_string(), Value::Null);
        let mut detail = Map::new();
        detail.insert("mode".to_string(), Value::String("skip".to_string()));
        return (Some(dec), RULE_STATE_ACTIVE, detail);
    }

    let c_primary = rule.get("classification").filter(|v| is_truthy(Some(v)));
    let c_alias = rule.get("class").filter(|v| is_truthy(Some(v)));
    if let (Some(p), Some(a)) = (c_primary, c_alias)
        && p != a
    {
        let mut detail = Map::new();
        detail.insert("classification".to_string(), p.clone());
        detail.insert("class".to_string(), a.clone());
        detail.insert(
            "reason".to_string(),
            Value::String("conflicting_alias".to_string()),
        );
        return (None, RULE_STATE_INVALID, detail);
    }

    let cls_val = c_primary.or(c_alias);
    if cls_val.and_then(|v| v.as_str()) == Some("auto") {
        let mut dec = Map::new();
        dec.insert("skip".to_string(), Value::Bool(false));
        dec.insert("class".to_string(), Value::Null);
        dec.insert("drop_manual".to_string(), Value::Bool(true));
        let mut detail = Map::new();
        detail.insert("mode".to_string(), Value::String("auto".to_string()));
        return (Some(dec), RULE_STATE_ACTIVE, detail);
    }

    let cls_str = cls_val.and_then(|v| v.as_str());
    if !cls_str.is_some_and(|c| CLASSES.contains(&c)) {
        let mut detail = Map::new();
        detail.insert(
            "classification".to_string(),
            cls_val.cloned().unwrap_or(Value::Null),
        );
        return (None, RULE_STATE_INVALID, detail);
    }
    let cls_str = cls_str.expect("checked in CLASSES");

    let expected = rule
        .get("source_sha256")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    if let Some(exp) = expected
        && digest != Some(exp)
    {
        let has_digest = digest.is_some_and(|d| !d.is_empty());
        let state = if has_digest {
            RULE_STATE_STALE
        } else {
            RULE_STATE_UNBOUND
        };
        let mut detail = Map::new();
        detail.insert("expected_sha256".to_string(), Value::String(exp.to_string()));
        detail.insert(
            "actual_sha256".to_string(),
            digest.map(|d| Value::String(d.to_string())).unwrap_or(Value::Null),
        );
        detail.insert(
            "matched_by".to_string(),
            Value::String(matched_by.to_string()),
        );
        return (None, state, detail);
    }

    let mut dec = Map::new();
    dec.insert("skip".to_string(), Value::Bool(false));
    dec.insert("class".to_string(), Value::String(cls_str.to_string()));
    let mut detail = Map::new();
    detail.insert(
        "classification".to_string(),
        Value::String(cls_str.to_string()),
    );
    detail.insert(
        "matched_by".to_string(),
        Value::String(matched_by.to_string()),
    );
    (Some(dec), RULE_STATE_ACTIVE, detail)
}

pub fn resolve_rule(
    rule: Option<&Map<String, Value>>,
    digest: Option<&str>,
) -> Option<Map<String, Value>> {
    describe_rule(rule, digest, "exact").0
}

pub fn classify_source_ex(
    icon: &str,
    digest: &str,
    metrics: &IconMetrics,
    overrides: &Map<String, Value>,
    rules: &Map<String, Value>,
    path_by_key: Option<&HashMap<String, String>>,
) -> (Classification, String, &'static str, Map<String, Value>) {
    let automatic = classify(metrics);
    let mut result = automatic.clone();

    if let Some(ov) = overrides.get(icon).and_then(|v| v.as_object())
        && !ov.is_empty()
        && ov.get("source_sha256").and_then(|v| v.as_str()) == Some(digest)
        && let Some(ov_cls) = ov.get("class").and_then(|v| v.as_str())
    {
        let reason = ov
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("reviewed_override");
        result = Classification {
            cls: ov_cls.to_string(),
            reason: reason.to_string(),
            confidence: "reviewed".to_string(),
        };
    }

    let (raw_rule, matched_by) = lookup_rule_ex(rules, icon, path_by_key);
    let (decision, state, detail) = describe_rule(raw_rule, Some(digest), matched_by);
    if let Some(dec) = decision {
        if is_truthy(dec.get("drop_manual")) {
            result = Classification {
                cls: automatic.cls.clone(),
                reason: "automatic_classification".to_string(),
                confidence: "automatic".to_string(),
            };
        } else if let Some(cls) = dec.get("class").and_then(|v| v.as_str())
            && !cls.is_empty()
        {
            result = Classification {
                cls: cls.to_string(),
                reason: "user_classification".to_string(),
                confidence: "user".to_string(),
            };
        }
    }

    (result, automatic.cls, state, detail)
}

pub fn classify_source(
    icon: &str,
    digest: &str,
    metrics: &IconMetrics,
    overrides: &Map<String, Value>,
    rules: &Map<String, Value>,
    path_by_key: Option<&HashMap<String, String>>,
) -> (Classification, String) {
    let (result, automatic, _state, _detail) =
        classify_source_ex(icon, digest, metrics, overrides, rules, path_by_key);
    (result, automatic)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn as_map(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn lookup_rule_precedence_and_basename_fallback() {
        let icon = "/x/256x256/apps/foo.png";
        let rules = as_map(json!({
            sha_hex(icon.as_bytes()): {"classification": "artwork"},
            icon: {"classification": "glyph"}
        }));
        let (hit, how) = lookup_rule_ex(&rules, icon, None);
        assert_eq!(how, "exact");
        assert_eq!(hit.unwrap()["classification"], "artwork");

        let moved_rules = as_map(json!({
            "/x/256x256/apps/foo.png": {"classification": "glyph"}
        }));
        let (hit2, how2) = lookup_rule_ex(&moved_rules, "/x/512x512/apps/foo.png", None);
        assert_eq!(how2, "basename");
        assert_eq!(hit2.unwrap()["classification"], "glyph");

        let old = "/x/256x256/apps/foo.png";
        let sha_rules = as_map(json!({
            sha_hex(old.as_bytes()): {"classification": "glyph"}
        }));
        let mut prev = HashMap::new();
        prev.insert(sha_hex(old.as_bytes()), old.to_string());
        let (hit3, how3) = lookup_rule_ex(&sha_rules, "/x/512x512/apps/foo.png", Some(&prev));
        assert_eq!(how3, "basename");
        assert_eq!(hit3.unwrap()["classification"], "glyph");

        let ambig = as_map(json!({
            "/x/256x256/apps/foo.png": {"classification": "glyph"},
            "/y/24x24/apps/foo.png": {"classification": "artwork"}
        }));
        assert_eq!(lookup_rule_ex(&ambig, "/x/512x512/apps/foo.png", None), (None, "none"));
    }

    #[test]
    fn describe_rule_states() {
        assert_eq!(describe_rule(None, Some("a"), "exact"), (None, RULE_STATE_NONE, Map::new()));
        let reset = as_map(json!({"reset": true}));
        assert_eq!(describe_rule(Some(&reset), Some("a"), "exact"), (None, RULE_STATE_NONE, Map::new()));

        let conflict = as_map(json!({"classification": "glyph", "class": "artwork"}));
        let (dec, state, detail) = describe_rule(Some(&conflict), Some("a"), "exact");
        assert!(dec.is_none());
        assert_eq!(state, RULE_STATE_INVALID);
        assert_eq!(detail["reason"], "conflicting_alias");

        let stale = as_map(json!({"classification": "glyph", "source_sha256": "fff"}));
        let (dec, state, detail) = describe_rule(Some(&stale), Some("aaa"), "exact");
        assert!(dec.is_none());
        assert_eq!(state, RULE_STATE_STALE);
        assert_eq!(detail["expected_sha256"], "fff");
        assert_eq!(detail["actual_sha256"], "aaa");

        let (dec, state, _) = describe_rule(Some(&stale), None, "exact");
        assert!(dec.is_none());
        assert_eq!(state, RULE_STATE_UNBOUND);

        let active = as_map(json!({"class": "plate-rounded"}));
        let (dec, state, _) = describe_rule(Some(&active), Some("aaa"), "exact");
        assert_eq!(state, RULE_STATE_ACTIVE);
        assert_eq!(dec.unwrap()["class"], "plate-rounded");
    }
}
