use crate::core::transaction::atomic_write;
use crate::errors::{ProtocolError, Result};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub const MARKER_NAME: &str = "renderer.json";
pub const ALLOW_ENV: &str = "ICON_NORMALIZER_ALLOW_FOREIGN_RENDER";
pub const GJS_OWNER: &str = "gjs";

pub fn marker_path(state: &Path) -> PathBuf {
    state.join(MARKER_NAME)
}

pub fn owner(state: &Path) -> Option<String> {
    let raw = fs::read_to_string(marker_path(state)).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    doc.as_object()
        .and_then(|obj| obj.get("owner"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

pub fn claim(state: &Path, value: &str) -> Result<()> {
    let path = marker_path(state);
    let mut doc = Map::new();
    doc.insert("schema_version".to_string(), Value::from(1));
    doc.insert("owner".to_string(), Value::String(value.to_string()));
    let bytes = serde_json::to_vec_pretty(&Value::Object(doc))
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("serialize renderer.json: {e}")))?;
    atomic_write(&path, &bytes, 0o600)
}

pub fn guard(state: &Path) -> Result<()> {
    let recorded = owner(state);
    if recorded.as_deref() != Some(GJS_OWNER)
        || std::env::var(ALLOW_ENV).ok().as_deref() == Some("1")
    {
        return Ok(());
    }
    let mut details = Map::new();
    details.insert(
        "owner".to_string(),
        Value::String(recorded.unwrap_or_default()),
    );
    details.insert(
        "override_env".to_string(),
        Value::String(ALLOW_ENV.to_string()),
    );
    Err(ProtocolError::new(
        "RENDERER_OWNED",
        "图标主题由扩展进程内引擎负责渲染；后台写入已停用以避免两套渲染器互相覆盖",
    )
    .with_retryable(false)
    .with_details(details))
}
