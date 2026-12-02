use crate::errors::{ProtocolError, Result, EXIT_INPUT};
use crate::policy::{DEADBAND_RANGE, INNER_RANGE, SIZE_LADDER, TARGET_RANGE};
use crate::profiles::{validate_name, validate_parameters, ProfileParameters};
use crate::version::API_VERSION;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::io::Write;

pub const MAX_STDIN: usize = 64 * 1024;
pub const MAX_STDOUT: usize = 8 * 1024 * 1024;

pub const OPERATIONS: [&str; 14] = [
    "status",
    "doctor",
    "scan",
    "preview",
    "configure",
    "rules.set",
    "apply",
    "automation.set",
    "revert",
    "profiles.list",
    "profiles.save",
    "profiles.delete",
    "theme.follow",
    "theme.sync",
];

pub const SIZES: [u32; 9] = SIZE_LADDER;

#[derive(Debug, Clone)]
pub struct ParsedRequest {
    pub payload: Map<String, Value>,
    pub request_id: String,
    pub operation: String,
    pub arguments: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadband: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inner: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewArgs {
    pub icon_id: String,
    pub source_sha256: String,
    pub size: u32,
    pub draft: Patch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigureArgs {
    pub expected_revision: String,
    pub patch: Patch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParsedRule {
    Reset {
        reset: bool,
    },
    SkipOnly {
        skip: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        keep_desktop_override: Option<bool>,
    },
    Full {
        skip: bool,
        classification: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_sha256: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        keep_desktop_override: Option<bool>,
    },
}

impl ParsedRule {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("ParsedRule serialization never fails")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesArgs {
    pub expected_revision: String,
    pub icon_id: String,
    pub rule: ParsedRule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyArgs {
    pub expected_revision: String,
    pub activate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationArgs {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeSyncArgs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_icon_theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_system_variant: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileSaveArgs {
    pub expected_profiles_revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub name: String,
    pub parameters: ProfileParameters,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDeleteArgs {
    pub expected_profiles_revision: String,
    pub profile_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedArguments {
    Empty,
    Preview(PreviewArgs),
    Configure(ConfigureArgs),
    RulesSet(RulesArgs),
    Apply(ApplyArgs),
    AutomationSet(AutomationArgs),
    ProfilesSave(ProfileSaveArgs),
    ProfilesDelete(ProfileDeleteArgs),
    ThemeFollow(AutomationArgs),
    ThemeSync(ThemeSyncArgs),
}

fn input_err(code: &str, message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(code, message).with_exit_code(EXIT_INPUT)
}

fn is_request_id(s: &str) -> bool {
    let len = s.len();
    (1..=96).contains(&len)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

pub fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_hex32(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn detect_nonfinite_constant(text: &str, err: &serde_json::Error) -> Option<&'static str> {
    let line = err.line();
    let col = err.column();
    let target_line = text.lines().nth(line.saturating_sub(1))?;
    let idx = col.saturating_sub(1);
    let bytes = target_line.as_bytes();
    if idx >= bytes.len() {
        return None;
    }
    let slice = &target_line[idx..];
    for &(token, label) in &[
        ("NaN", "NaN"),
        ("Infinity", "Infinity"),
        ("-Infinity", "-Infinity"),
    ] {
        if slice.starts_with(token) {
            let after = slice.as_bytes().get(token.len()).copied();
            if after.is_none_or(|b| matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')) {
                return Some(label);
            }
        }
    }
    // Also check 1 byte left in case column points at 'I' after '-'
    if idx > 0 && target_line.as_bytes()[idx - 1] == b'-' && target_line[idx..].starts_with("Infinity") {
        return Some("-Infinity");
    }
    None
}

fn finite_number(value: &Value, field: &str) -> Result<f64> {
    if value.is_boolean() || !value.is_number() {
        return Err(input_err(
            "INVALID_REQUEST",
            format!("{field} must be a finite number"),
        ));
    }
    match value.as_f64() {
        Some(f) if f.is_finite() => Ok(f),
        _ => Err(input_err(
            "INVALID_REQUEST",
            format!("{field} must be a finite number"),
        )),
    }
}

fn no_unknown(payload: &Map<String, Value>, allowed: &[&str], where_ctx: &str) -> Result<()> {
    let allowed_set: BTreeSet<&str> = allowed.iter().copied().collect();
    let unknown: Vec<&str> = payload
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed_set.contains(k))
        .collect();
    if !unknown.is_empty() {
        return Err(input_err(
            "INVALID_REQUEST",
            format!("unknown field(s) in {where_ctx}: {}", unknown.join(", ")),
        ));
    }
    Ok(())
}

fn require_hex64(args: &Map<String, Value>, key: &str, message: &str) -> Result<String> {
    match args.get(key).and_then(Value::as_str) {
        Some(s) if is_hex64(s) => Ok(s.to_string()),
        _ => Err(input_err("INVALID_REQUEST", message)),
    }
}

pub fn parse_request(raw: &[u8]) -> Result<ParsedRequest> {
    if raw.len() > MAX_STDIN {
        return Err(input_err("INVALID_REQUEST", "request body exceeds 64 KiB"));
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| input_err("INVALID_REQUEST", "request is not valid UTF-8"))?;

    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(exc) => {
            if let Some(tok) = detect_nonfinite_constant(text, &exc) {
                return Err(input_err(
                    "INVALID_REQUEST",
                    format!("request contains non-finite constant {tok}"),
                ));
            }
            return Err(input_err(
                "INVALID_REQUEST",
                format!("request is not valid JSON: {exc}"),
            ));
        }
    };

    let payload = value
        .as_object()
        .cloned()
        .ok_or_else(|| input_err("INVALID_REQUEST", "request must be a JSON object"))?;

    no_unknown(
        &payload,
        &["api_version", "request_id", "operation", "arguments"],
        "request",
    )?;

    let api_ver = payload
        .get("api_version")
        .ok_or_else(|| input_err("INVALID_REQUEST", "api_version is required"))?;
    if api_ver.is_boolean() || api_ver.as_u64() != Some(API_VERSION as u64) {
        return Err(input_err(
            "UNSUPPORTED_VERSION",
            format!("api_version must be {API_VERSION}"),
        ));
    }

    let request_id = match payload.get("request_id").and_then(Value::as_str) {
        Some(rid) if is_request_id(rid) => rid.to_string(),
        _ => {
            return Err(input_err(
                "INVALID_REQUEST",
                "request_id must be 1..96 chars of [A-Za-z0-9_.:-]",
            ))
        }
    };

    let operation = match payload.get("operation").and_then(Value::as_str) {
        Some(op) if OPERATIONS.contains(&op) => op.to_string(),
        _ => return Err(input_err("INVALID_REQUEST", "unknown operation")),
    };

    let arguments = match payload.get("arguments") {
        None => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(input_err("INVALID_REQUEST", "arguments must be an object")),
    };

    Ok(ParsedRequest {
        payload,
        request_id,
        operation,
        arguments,
    })
}

pub fn parse_patch(args: &Map<String, Value>) -> Result<Patch> {
    no_unknown(args, &["target", "deadband", "inner"], "patch")?;
    if args.is_empty() {
        return Err(input_err(
            "INVALID_REQUEST",
            "patch requires at least one field",
        ));
    }

    let mut patch = Patch::default();
    for (key, (lo, hi)) in [
        ("target", TARGET_RANGE),
        ("deadband", DEADBAND_RANGE),
        ("inner", INNER_RANGE),
    ] {
        if let Some(raw) = args.get(key) {
            let value = finite_number(raw, &format!("patch.{key}"))?;
            if value < lo || value > hi {
                return Err(input_err(
                    "INVALID_CONFIG",
                    format!("patch.{key} out of range [{lo},{hi}]"),
                ));
            }
            match key {
                "target" => patch.target = Some(value),
                "deadband" => patch.deadband = Some(value),
                "inner" => patch.inner = Some(value),
                _ => unreachable!(),
            }
        }
    }

    if let (Some(target), Some(deadband)) = (patch.target, patch.deadband)
        && !(0.0 < target - deadband && target + deadband <= 1.0)
    {
        return Err(input_err(
            "INVALID_CONFIG",
            "requires 0 < target-deadband and target+deadband <= 1",
        ));
    }

    Ok(patch)
}

pub fn parse_preview(args: &Map<String, Value>) -> Result<PreviewArgs> {
    no_unknown(
        args,
        &["icon_id", "source_sha256", "size", "draft"],
        "preview",
    )?;
    let missing: Vec<&str> = ["icon_id", "source_sha256", "size"]
        .into_iter()
        .filter(|k| !args.contains_key(*k))
        .collect();
    if !missing.is_empty() {
        return Err(input_err(
            "INVALID_REQUEST",
            format!("preview requires {}", missing.join(", ")),
        ));
    }

    let icon_id = require_hex64(args, "icon_id", "preview.icon_id must be a 64-hex id")?;
    let source_sha256 = require_hex64(
        args,
        "source_sha256",
        "preview.source_sha256 must be a 64-hex id",
    )?;

    let size_val = &args["size"];
    let size_u32 = if !size_val.is_boolean() {
        size_val
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| SIZES.contains(n))
    } else {
        None
    };
    let size = size_u32.ok_or_else(|| {
        input_err(
            "INVALID_REQUEST",
            "preview.size must be one of the nine supported sizes",
        )
    })?;

    let draft = match args.get("draft") {
        None => Patch::default(),
        Some(Value::Object(map)) => parse_patch(map)?,
        Some(_) => {
            return Err(input_err(
                "INVALID_REQUEST",
                "preview.draft must be an object",
            ))
        }
    };

    Ok(PreviewArgs {
        icon_id,
        source_sha256,
        size,
        draft,
    })
}

pub fn parse_configure(args: &Map<String, Value>) -> Result<ConfigureArgs> {
    no_unknown(args, &["expected_revision", "patch"], "configure")?;
    for key in ["expected_revision", "patch"] {
        if !args.contains_key(key) {
            return Err(input_err("INVALID_REQUEST", format!("configure requires {key}")));
        }
    }
    let expected_revision = require_hex64(
        args,
        "expected_revision",
        "expected_revision must be a 64-hex revision",
    )?;
    let patch_map = args["patch"]
        .as_object()
        .ok_or_else(|| input_err("INVALID_REQUEST", "configure.patch must be an object"))?;
    Ok(ConfigureArgs {
        expected_revision,
        patch: parse_patch(patch_map)?,
    })
}

pub fn parse_rules(args: &Map<String, Value>) -> Result<RulesArgs> {
    no_unknown(args, &["expected_revision", "icon_id", "rule"], "rules.set")?;
    for key in ["expected_revision", "icon_id", "rule"] {
        if !args.contains_key(key) {
            return Err(input_err("INVALID_REQUEST", format!("rules.set requires {key}")));
        }
    }
    let expected_revision = require_hex64(
        args,
        "expected_revision",
        "expected_revision must be a 64-hex revision",
    )?;
    let icon_id = require_hex64(args, "icon_id", "icon_id must be a 64-hex id")?;

    let rule = args["rule"]
        .as_object()
        .ok_or_else(|| input_err("INVALID_REQUEST", "rule must be an object"))?;

    if rule.len() == 1 && rule.get("reset").and_then(Value::as_bool) == Some(true) {
        return Ok(RulesArgs {
            expected_revision,
            icon_id,
            rule: ParsedRule::Reset { reset: true },
        });
    }

    if rule.contains_key("skip")
        && rule
            .keys()
            .all(|k| k == "skip" || k == "keep_desktop_override")
    {
        let skip = rule["skip"]
            .as_bool()
            .ok_or_else(|| input_err("INVALID_REQUEST", "rule.skip must be a boolean"))?;
        let keep_desktop_override = match rule.get("keep_desktop_override") {
            None => None,
            Some(v) => Some(v.as_bool().ok_or_else(|| {
                input_err("INVALID_REQUEST", "rule.keep_desktop_override must be a boolean")
            })?),
        };
        return Ok(RulesArgs {
            expected_revision,
            icon_id,
            rule: ParsedRule::SkipOnly {
                skip,
                keep_desktop_override,
            },
        });
    }

    no_unknown(
        rule,
        &[
            "skip",
            "classification",
            "source_sha256",
            "keep_desktop_override",
        ],
        "rule",
    )?;

    if !rule.contains_key("skip") || !rule.contains_key("classification") {
        return Err(input_err(
            "INVALID_REQUEST",
            "rule requires skip and classification (or reset:true)",
        ));
    }

    let skip = rule["skip"]
        .as_bool()
        .ok_or_else(|| input_err("INVALID_REQUEST", "rule.skip must be a boolean"))?;

    let keep_desktop_override = match rule.get("keep_desktop_override") {
        None => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| {
            input_err("INVALID_REQUEST", "rule.keep_desktop_override must be a boolean")
        })?),
    };

    let cls = rule["classification"]
        .as_str()
        .filter(|c| {
            matches!(
                *c,
                "auto" | "plate-rect" | "plate-rounded" | "plate-circle" | "artwork" | "glyph"
            )
        })
        .ok_or_else(|| input_err("INVALID_REQUEST", "rule.classification invalid"))?
        .to_string();

    if cls == "auto" && rule.contains_key("source_sha256") {
        return Err(input_err(
            "INVALID_REQUEST",
            "classification=auto must not carry source_sha256",
        ));
    }

    let source_sha256 = if cls != "auto" {
        let raw_sha = rule
            .get("source_sha256")
            .ok_or_else(|| input_err("INVALID_REQUEST", "manual classification requires source_sha256"))?;
        let sha_str = raw_sha
            .as_str()
            .filter(|s| is_hex64(s))
            .ok_or_else(|| input_err("INVALID_REQUEST", "source_sha256 must be 64-hex"))?;
        Some(sha_str.to_string())
    } else {
        None
    };

    Ok(RulesArgs {
        expected_revision,
        icon_id,
        rule: ParsedRule::Full {
            skip,
            classification: cls,
            source_sha256,
            keep_desktop_override,
        },
    })
}

pub fn parse_apply(args: &Map<String, Value>) -> Result<ApplyArgs> {
    no_unknown(args, &["expected_revision", "activate"], "apply")?;
    if !args.contains_key("expected_revision") || !args.contains_key("activate") {
        return Err(input_err(
            "INVALID_REQUEST",
            "apply requires expected_revision and activate",
        ));
    }
    let expected_revision = require_hex64(
        args,
        "expected_revision",
        "expected_revision must be a 64-hex revision",
    )?;
    let activate = args["activate"]
        .as_bool()
        .ok_or_else(|| input_err("INVALID_REQUEST", "activate must be a boolean"))?;
    Ok(ApplyArgs {
        expected_revision,
        activate,
    })
}

pub fn parse_automation(args: &Map<String, Value>) -> Result<AutomationArgs> {
    no_unknown(args, &["enabled"], "automation.set")?;
    let enabled = args
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            input_err(
                "INVALID_REQUEST",
                "automation.set requires boolean enabled",
            )
        })?;
    Ok(AutomationArgs { enabled })
}

pub fn parse_theme_follow(args: &Map<String, Value>) -> Result<AutomationArgs> {
    parse_automation(args)
}

pub fn parse_theme_sync(args: &Map<String, Value>) -> Result<ThemeSyncArgs> {
    no_unknown(
        args,
        &["expected_icon_theme", "follow_system_variant"],
        "theme.sync",
    )?;
    let expected_icon_theme = match args.get("expected_icon_theme") {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                input_err(
                    "INVALID_REQUEST",
                    "expected_icon_theme must be a non-empty theme name",
                )
            })?;
            let count = s.chars().count();
            if !(1..=128).contains(&count) {
                return Err(input_err(
                    "INVALID_REQUEST",
                    "expected_icon_theme must be a non-empty theme name",
                ));
            }
            Some(s.to_string())
        }
    };
    let follow_system_variant = match args.get("follow_system_variant") {
        None => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| {
            input_err("INVALID_REQUEST", "follow_system_variant must be a boolean")
        })?),
    };
    Ok(ThemeSyncArgs {
        expected_icon_theme,
        follow_system_variant,
    })
}

pub fn parse_profile_save(args: &Map<String, Value>) -> Result<ProfileSaveArgs> {
    no_unknown(
        args,
        &["expected_profiles_revision", "profile_id", "name", "parameters"],
        "profile",
    )?;
    let expected_profiles_revision = require_hex64(
        args,
        "expected_profiles_revision",
        "expected_profiles_revision must be a 64-hex revision",
    )?;
    let profile_id = if args.contains_key("profile_id") {
        let id = args
            .get("profile_id")
            .and_then(Value::as_str)
            .filter(|s| is_hex32(s))
            .ok_or_else(|| input_err("INVALID_REQUEST", "profile_id must be a 32-hex id"))?;
        Some(id.to_string())
    } else {
        None
    };
    let name = validate_name(args.get("name").unwrap_or(&Value::Null))?;
    let parameters = validate_parameters(args.get("parameters").unwrap_or(&Value::Null))?;
    Ok(ProfileSaveArgs {
        expected_profiles_revision,
        profile_id,
        name,
        parameters,
    })
}

pub fn parse_profile_delete(args: &Map<String, Value>) -> Result<ProfileDeleteArgs> {
    no_unknown(
        args,
        &["expected_profiles_revision", "profile_id"],
        "profile",
    )?;
    let expected_profiles_revision = require_hex64(
        args,
        "expected_profiles_revision",
        "expected_profiles_revision must be a 64-hex revision",
    )?;
    let profile_id = args
        .get("profile_id")
        .and_then(Value::as_str)
        .filter(|s| is_hex32(s))
        .ok_or_else(|| input_err("INVALID_REQUEST", "profile_id must be a 32-hex id"))?
        .to_string();
    Ok(ProfileDeleteArgs {
        expected_profiles_revision,
        profile_id,
    })
}

pub fn validate(op: &str, args: &Map<String, Value>) -> Result<ParsedArguments> {
    match op {
        "status" | "doctor" | "scan" | "revert" | "profiles.list" => {
            no_unknown(args, &[], if op.is_empty() { "arguments" } else { op })?;
            Ok(ParsedArguments::Empty)
        }
        "preview" => Ok(ParsedArguments::Preview(parse_preview(args)?)),
        "configure" => Ok(ParsedArguments::Configure(parse_configure(args)?)),
        "rules.set" => Ok(ParsedArguments::RulesSet(parse_rules(args)?)),
        "apply" => Ok(ParsedArguments::Apply(parse_apply(args)?)),
        "automation.set" => Ok(ParsedArguments::AutomationSet(parse_automation(args)?)),
        "profiles.save" => Ok(ParsedArguments::ProfilesSave(parse_profile_save(args)?)),
        "profiles.delete" => Ok(ParsedArguments::ProfilesDelete(parse_profile_delete(args)?)),
        "theme.follow" => Ok(ParsedArguments::ThemeFollow(parse_theme_follow(args)?)),
        "theme.sync" => Ok(ParsedArguments::ThemeSync(parse_theme_sync(args)?)),
        _ => Err(input_err("INVALID_REQUEST", "unknown operation")),
    }
}

pub fn response_ok(
    request_id: Option<&str>,
    operation: Option<&str>,
    result: Value,
    warnings: Option<Vec<Value>>,
) -> Value {
    let mut map = Map::new();
    map.insert("api_version".to_string(), Value::from(API_VERSION));
    map.insert(
        "request_id".to_string(),
        request_id
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    map.insert(
        "operation".to_string(),
        operation
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    map.insert("ok".to_string(), Value::Bool(true));
    map.insert("result".to_string(), result);
    map.insert(
        "warnings".to_string(),
        Value::Array(warnings.unwrap_or_default()),
    );
    Value::Object(map)
}

pub fn response_err(exc: &ProtocolError) -> Value {
    let mut err_obj = Map::new();
    err_obj.insert("code".to_string(), Value::String(exc.code.clone()));
    err_obj.insert("message".to_string(), Value::String(exc.message.clone()));
    err_obj.insert("retryable".to_string(), Value::Bool(exc.retryable));
    err_obj.insert("details".to_string(), Value::Object((*exc.details).clone()));

    let mut map = Map::new();
    map.insert("api_version".to_string(), Value::from(API_VERSION));
    map.insert(
        "request_id".to_string(),
        exc.request_id
            .as_deref()
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    map.insert(
        "operation".to_string(),
        exc.operation
            .as_deref()
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    map.insert("ok".to_string(), Value::Bool(false));
    map.insert("error".to_string(), Value::Object(err_obj));
    Value::Object(map)
}

pub fn emit(payload: &Value) {
    emit_with_limit(payload, MAX_STDOUT);
}

pub fn emit_with_limit(payload: &Value, max_stdout: usize) {
    let mut text = serde_json::to_string(payload).unwrap_or_else(|e| {
        let fallback = ProtocolError::new("INTERNAL_ERROR", format!("serialize response: {e}"));
        serde_json::to_string(&response_err(&fallback)).expect("fallback error serializes")
    });
    if text.len() > max_stdout {
        let req_id = payload
            .get("request_id")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let op = payload
            .get("operation")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let overflow = ProtocolError::new("IO_ERROR", "response exceeded 8 MiB envelope limit")
            .with_context(req_id, op);
        text = serde_json::to_string(&response_err(&overflow)).expect("overflow error serializes");
    }
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}
