//! Normalization engine: scan -> classify -> decide -> render -> transact.
//!
//! Orchestration only; geometry lives in `analyzer` / `renderer` and disk
//! safety in `transaction`. Concurrency model: the main thread performs every
//! XDG icon theme lookup and owns all decisions and disk checks; Rayon worker
//! threads decode images and run analysis or 9-size rendering per icon.
//! Output ordering is deterministic regardless of worker scheduling.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rayon::prelude::*;
use serde_json::{json, Map, Value};

use crate::config_store::read_json_file;
use crate::core::analyzer::{self, IconMetrics, Plan};
use crate::core::classification::{self, ALERT_RULE_STATES};
use crate::core::renderer;
use crate::core::resolver::{load_image, resolve_source, IconResolver};
use crate::core::transaction::{atomic_write, ProtectedRoot, TransactionStore};
use crate::desktop::{self, DesktopRef, DesktopScanResult};
use crate::errors::{ProtocolError, Result};
use crate::fingerprints::policy_fingerprint;
use crate::gsettings::{self, ThemeSettings};
use crate::health;
use crate::policy::{canonical_json, compute_revision, sha_hex, Policy};
use crate::theme::{theme_index, ThemeDirectory, MANIFEST_VERSION, MARKER, MARKER_FILE};

const VECTOR_LOAD_SIZE: u32 = 1024;
const THEME_RESOLVE_SIZE: u32 = 256;

fn analysis_code_sha() -> &'static str {
    static DIGEST: OnceLock<String> = OnceLock::new();
    DIGEST.get_or_init(|| {
        let mut s = sha_hex(include_bytes!("classification.rs"));
        s.push_str(&sha_hex(include_bytes!("analyzer.rs")));
        s
    })
}

pub fn default_max_workers(scheduled: bool) -> usize {
    if let Ok(override_val) = env::var("ICON_NORMALIZER_WORKERS")
        && !override_val.is_empty()
        && override_val.bytes().all(|b| b.is_ascii_digit())
        && let Ok(parsed) = override_val.parse::<usize>()
        && parsed > 0
    {
        return parsed;
    }
    if scheduled {
        return 2;
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(2, 4)
}

#[derive(Clone)]
pub struct EngineConfig {
    pub home: PathBuf,
    pub theme_dir: PathBuf,
    pub theme_name: String,
    pub state_dir: PathBuf,
    pub user_applications: PathBuf,
    pub desktop: String,
    pub policy: Policy,
    pub overrides: Map<String, Value>,
    pub user_rules: Map<String, Value>,
    pub application_dirs: Option<Vec<String>>,
    pub icon_search_path: Option<Vec<String>>,
    pub settings: Option<Arc<dyn ThemeSettings + Send + Sync>>,
    pub max_workers: usize,
    pub previous_source_theme: Option<String>,
}

impl fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineConfig")
            .field("home", &self.home)
            .field("theme_dir", &self.theme_dir)
            .field("theme_name", &self.theme_name)
            .field("state_dir", &self.state_dir)
            .field("user_applications", &self.user_applications)
            .field("desktop", &self.desktop)
            .field("policy", &self.policy)
            .field("overrides_len", &self.overrides.len())
            .field("user_rules_len", &self.user_rules.len())
            .field("application_dirs", &self.application_dirs)
            .field("icon_search_path", &self.icon_search_path)
            .field(
                "settings",
                &self.settings.as_ref().map(|s| s.describe()),
            )
            .field("max_workers", &self.max_workers)
            .field("previous_source_theme", &self.previous_source_theme)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct InspectResult {
    pub changes: Vec<(PathBuf, Option<Vec<u8>>)>,
    pub manifest: Value,
    pub payload: Value,
    pub expected_before: BTreeMap<PathBuf, Option<String>>,
}

#[derive(Debug, Clone)]
struct IconPlan {
    icon: String,
    path: PathBuf,
    digest: String,
    refs: Vec<DesktopRef>,
    names: Vec<String>,
    cls: String,
    output_name: String,
    input_key: String,
    prior: Option<Map<String, Value>>,
    reusable: bool,
}

struct AnalysisOutcome {
    metrics: IconMetrics,
    cls: String,
    reason: String,
    confidence: String,
    auto_class: Option<String>,
    cache_entry: Value,
}

struct RenderJob {
    icon: String,
    path: PathBuf,
    metrics: IconMetrics,
    cls: String,
    sizes: Vec<u32>,
    target_ratio: f64,
}

/// Ordered map preserving insertion order with last-write-wins semantics (like Python `dict`).
#[derive(Default)]
struct ChangeSet {
    entries: Vec<(PathBuf, Option<Vec<u8>>)>,
    index: HashMap<PathBuf, usize>,
}

impl ChangeSet {
    fn new() -> Self {
        Self::default()
    }

    fn set(&mut self, path: PathBuf, data: Option<Vec<u8>>) {
        if let Some(&idx) = self.index.get(&path) {
            self.entries[idx].1 = data;
        } else {
            let idx = self.entries.len();
            self.index.insert(path.clone(), idx);
            self.entries.push((path, data));
        }
    }

    fn get(&self, path: &Path) -> Option<&Option<Vec<u8>>> {
        self.index.get(path).map(|&idx| &self.entries[idx].1)
    }

    fn contains_key(&self, path: &Path) -> bool {
        self.index.contains_key(path)
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn into_vec(self) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        self.entries
    }
}

#[inline]
fn is_valid_theme_icon_name(icon: &str) -> bool {
    !icon.is_empty()
        && icon
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
}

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

fn read_bytes_if_exists(path: &Path) -> Result<Option<Vec<u8>>> {
    if !path.exists() {
        return Ok(None);
    }
    fs::read(path)
        .map(Some)
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("Failed to read {}: {e}", path.display())))
}

fn read_bytes_if_file(path: &Path) -> Result<Option<Vec<u8>>> {
    if !path.is_file() {
        return Ok(None);
    }
    fs::read(path)
        .map(Some)
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("Failed to read {}: {e}", path.display())))
}

fn conflict(
    path: &Path,
    expected: Option<&str>,
    icon: Option<&str>,
    reason: &str,
) -> Map<String, Value> {
    let actual = if path.is_file() {
        fs::read(path).ok().map(|b| Value::String(sha_hex(&b)))
    } else {
        None
    };
    let mut row = Map::new();
    row.insert(
        "path".to_string(),
        Value::String(path.to_string_lossy().into_owned()),
    );
    row.insert(
        "expected_sha256".to_string(),
        expected
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    row.insert("actual_sha256".to_string(), actual.unwrap_or(Value::Null));
    row.insert(
        "icon_name".to_string(),
        icon.map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    row.insert("reason".to_string(), Value::String(reason.to_string()));
    row
}

fn reject_conflicts(conflicts: Vec<Map<String, Value>>) -> ProtocolError {
    let mut unique: BTreeMap<String, Value> = BTreeMap::new();
    for row in conflicts {
        if let Some(p) = row.get("path").and_then(Value::as_str) {
            unique.insert(p.to_string(), Value::Object(row));
        }
    }
    let total = unique.len();
    let ordered: Vec<Value> = unique.into_values().take(100).collect();
    let mut details = Map::new();
    details.insert("conflict_count".to_string(), Value::from(total));
    details.insert("conflicts".to_string(), Value::Array(ordered));
    details.insert("truncated".to_string(), Value::Bool(total > 100));
    ProtocolError::new(
        "OWNERSHIP_CONFLICT",
        "检测到外部修改或非托管文件冲突，已停止本轮写入",
    )
    .with_details(details)
}

fn collect_stale_theme_pngs(theme_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(top_entries) = fs::read_dir(theme_dir) else {
        return out;
    };
    for entry in top_entries.flatten() {
        let apps_dir = entry.path().join("apps");
        if !apps_dir.is_dir() {
            continue;
        }
        let Ok(app_entries) = fs::read_dir(&apps_dir) else {
            continue;
        };
        for file in app_entries.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) == Some("png") && path.is_file() {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Owns one overlay theme and its state directory. Caller holds `sync.lock`.
pub struct Engine {
    pub config: EngineConfig,
    pub theme_dir: PathBuf,
    pub state_dir: PathBuf,
    pub apps_dir: PathBuf,
    pub base_theme: String,
    pub theme_name: String,
    pub resolver: IconResolver,
    pub themedir: ThemeDirectory,
    pub store: TransactionStore,
    pub policy_sha: String,
    pub analysis_policy: String,
}

impl Engine {
    pub fn new(config: EngineConfig) -> Result<Self> {
        if config.policy.base_theme == config.theme_name {
            return Err(ProtocolError::new(
                "INVALID_CONFIG",
                "Source and generated theme must be different",
            ));
        }
        let theme_dir = config.theme_dir.clone();
        let state_dir = config.state_dir.clone();
        let apps_dir = config.user_applications.clone();
        let base_theme = config.policy.base_theme.clone();
        let theme_name = config.theme_name.clone();

        let resolver = IconResolver::new(&base_theme, config.icon_search_path.as_deref());
        let themedir = ThemeDirectory::new(&theme_dir, &theme_name);
        let finalize_themedir = themedir.clone();
        let store = TransactionStore::new(
            state_dir.join("pending.json"),
            vec![
                ProtectedRoot::new(&theme_dir, 0o644),
                ProtectedRoot::new(&state_dir, 0o600),
                ProtectedRoot::new(&apps_dir, 0o644),
            ],
        )
        .with_finalize(move |changed| {
            if changed || !finalize_themedir.cache_valid() {
                finalize_themedir.rebuild()?;
            }
            Ok(())
        });

        let policy_sha = policy_fingerprint(&config.policy);
        let overrides_canon = canonical_json(&Value::Object(config.overrides.clone()));
        let rules_canon = canonical_json(&Value::Object(config.user_rules.clone()));
        let mut policy_input = String::with_capacity(
            policy_sha.len() + overrides_canon.len() + rules_canon.len() + analysis_code_sha().len(),
        );
        policy_input.push_str(&policy_sha);
        policy_input.push_str(&overrides_canon);
        policy_input.push_str(&rules_canon);
        policy_input.push_str(analysis_code_sha());
        let analysis_policy = sha_hex(policy_input.as_bytes());

        Ok(Self {
            config,
            theme_dir,
            state_dir,
            apps_dir,
            base_theme,
            theme_name,
            resolver,
            themedir,
            store,
            policy_sha,
            analysis_policy,
        })
    }

    fn settings_ref(&self) -> Option<&dyn ThemeSettings> {
        self.config
            .settings
            .as_ref()
            .map(|s| s.as_ref() as &dyn ThemeSettings)
    }

    // ------------------------------------------------------------------ basics
    pub fn manifest(&self) -> Result<Value> {
        let path = self.state_dir.join("manifest.json");
        if !path.exists() {
            return Ok(json!({
                "version": MANIFEST_VERSION,
                "base_theme": self.base_theme,
                "items": {},
                "desktop_overrides": {},
            }));
        }
        let raw = fs::read_to_string(&path).map_err(|e| {
            ProtocolError::new("INVALID_CONFIG", format!("manifest.json unreadable: {e}"))
        })?;
        let data: Value = serde_json::from_str(&raw).map_err(|e| {
            ProtocolError::new("INVALID_CONFIG", format!("manifest.json invalid JSON: {e}"))
        })?;
        let manifest_base = data.get("base_theme").and_then(Value::as_str);
        if manifest_base != Some(self.base_theme.as_str())
            && manifest_base != self.config.previous_source_theme.as_deref()
        {
            return Err(ProtocolError::new(
                "INVALID_CONFIG",
                "Baseline changed; revert before changing source theme",
            ));
        }
        Ok(data)
    }

    pub fn allowed(&self, path: &Path) -> Result<PathBuf> {
        self.store.allowed(path)
    }

    pub fn cache_valid(&self) -> bool {
        self.themedir.cache_valid()
    }

    pub fn rebuild_cache(&self) -> Result<()> {
        self.themedir.rebuild()
    }

    pub fn recover(&self) -> Result<bool> {
        self.store.recover()
    }

    fn remember_before(
        expected: &mut BTreeMap<PathBuf, Option<String>>,
        path: &Path,
        current: Option<&[u8]>,
    ) -> Result<()> {
        let digest = current.map(sha_hex);
        if let Some(prev) = expected.get(path)
            && *prev != digest
        {
            return Err(reject_conflicts(vec![conflict(
                path,
                prev.as_deref(),
                None,
                "changed_since_inspection",
            )]));
        }
        expected.insert(path.to_path_buf(), digest);
        Ok(())
    }

    fn owned_icon_conflicts(
        &self,
        old: &Value,
        expected_before: &mut BTreeMap<PathBuf, Option<String>>,
    ) -> Result<Vec<Map<String, Value>>> {
        let mut conflicts = Vec::new();
        let Some(items) = old.get("items").and_then(Value::as_object) else {
            return Ok(conflicts);
        };
        for (icon, item) in items {
            let Some(files) = item.get("files").and_then(Value::as_object) else {
                continue;
            };
            for (name, expected_val) in files {
                let target = self.allowed(Path::new(name))?;
                let current = read_bytes_if_exists(&target)?;
                Self::remember_before(expected_before, &target, current.as_deref())?;
                let expected = expected_val.as_str();
                if let Some(ref bytes) = current
                    && Some(sha_hex(bytes).as_str()) != expected
                {
                    conflicts.push(conflict(&target, expected, Some(icon), "externally_modified"));
                }
            }
        }
        Ok(conflicts)
    }

    // ------------------------------------------------------------------ inputs
    pub fn user_rule(&self, icon: &str, digest: Option<&str>) -> Option<Map<String, Value>> {
        let rule = classification::lookup_rule(&self.config.user_rules, icon);
        let owned_digest: Option<String>;
        let eff_digest = if rule.is_some_and(|r| is_truthy(r.get("source_sha256"))) && digest.is_none() {
            owned_digest = resolve_source(icon, Some(&self.resolver), THEME_RESOLVE_SIZE, None)
                .ok()
                .and_then(|p| fs::read(p).ok())
                .map(|b| sha_hex(&b));
            owned_digest.as_deref()
        } else {
            digest
        };
        classification::resolve_rule(rule, eff_digest)
    }

    fn collect(&self, old: &Value) -> Result<DesktopScanResult> {
        let app_dirs: Option<Vec<PathBuf>> = self
            .config
            .application_dirs
            .as_ref()
            .map(|dirs| dirs.iter().map(PathBuf::from).collect());
        let managed = old
            .get("desktop_overrides")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut transform_err: Option<ProtocolError> = None;

        let mut transform =
            |path: &Path, entry: &HashMap<String, String>| -> Option<HashMap<String, String>> {
                let key = path.to_string_lossy();
                let Some(record) = managed.get(key.as_ref()).and_then(Value::as_object) else {
                    return Some(entry.clone());
                };
                let output_icon = record
                    .get("output_icon")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if entry.get("Icon").map(String::as_str) != Some(output_icon) {
                    return Some(entry.clone());
                }
                let data = match fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        transform_err = Some(ProtocolError::new(
                            "IO_ERROR",
                            format!("Failed to read {}: {e}", path.display()),
                        ));
                        return None;
                    }
                };
                let source_icon = record
                    .get("source_icon")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if record
                    .get("original_existed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    match desktop::rewrite_icon_line(&data, source_icon)
                        .and_then(|bytes| desktop::read_desktop_section(&bytes))
                    {
                        Ok(parsed) => return Some(parsed),
                        Err(e) => {
                            transform_err = Some(e);
                            return None;
                        }
                    }
                }
                let source_desktop = record
                    .get("source_desktop")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let source = Path::new(source_desktop);
                if !source.is_file() {
                    return None;
                }
                let output_sha = record
                    .get("output_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if sha_hex(&data) != output_sha {
                    match desktop::rewrite_icon_line(&data, source_icon)
                        .and_then(|bytes| desktop::read_desktop_section(&bytes))
                    {
                        Ok(parsed) => Some(parsed),
                        Err(e) => {
                            transform_err = Some(e);
                            None
                        }
                    }
                } else {
                    match fs::read(source)
                        .map_err(|e| {
                            ProtocolError::new(
                                "IO_ERROR",
                                format!("Failed to read {}: {e}", source.display()),
                            )
                        })
                        .and_then(|bytes| desktop::read_desktop_section(&bytes))
                    {
                        Ok(parsed) => Some(parsed),
                        Err(e) => {
                            transform_err = Some(e);
                            None
                        }
                    }
                }
            };

        let scan = desktop::collect_desktop_entries(
            &self.config.desktop,
            &self.config.home,
            Some(&mut transform),
            app_dirs.as_deref(),
            None,
        );
        if let Some(err) = transform_err {
            return Err(err);
        }
        Ok(scan)
    }

    // ------------------------------------------------------------------ inspect
    pub fn inspect(&self) -> Result<InspectResult> {
        let mut expected_before: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
        for path in [
            self.state_dir.join("manifest.json"),
            self.state_dir.join("config.json"),
            self.state_dir.join("baseline.json"),
            self.theme_dir.join("index.theme"),
            self.theme_dir.join(MARKER_FILE),
        ] {
            let allowed_path = self.allowed(&path)?;
            let current = read_bytes_if_exists(&allowed_path)?;
            Self::remember_before(&mut expected_before, &allowed_path, current.as_deref())?;
        }
        let old = self.manifest()?;
        if let Some(old_overrides) = old.get("desktop_overrides").and_then(Value::as_object) {
            for name in old_overrides.keys() {
                let target = self.allowed(Path::new(name))?;
                let current = read_bytes_if_exists(&target)?;
                Self::remember_before(&mut expected_before, &target, current.as_deref())?;
            }
        }
        let owned = self.themedir.owned()?;
        let scan = self.collect(&old)?;
        if !scan.errors.is_empty() {
            let err_json =
                serde_json::to_string(&scan.errors).unwrap_or_else(|_| "[]".to_string());
            return Err(ProtocolError::new(
                "INVALID_CONFIG",
                format!("Desktop entries could not be parsed: {err_json}"),
            ));
        }

        let mut items: Map<String, Value> = Map::new();
        let mut analysis_cache: Map<String, Value> = Map::new();
        let mut rows: Vec<Value> = Vec::new();
        let mut unresolved: Vec<Value> = Vec::new();
        let mut rule_warnings: Vec<Value> = Vec::new();
        let mut changes = ChangeSet::new();
        let mut desired_desktops: Map<String, Value> = Map::new();
        let mut used_overrides: BTreeSet<String> = BTreeSet::new();
        let mut backup_data: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();

        let empty_map = Map::new();
        let old_cache = old
            .get("analysis_cache")
            .and_then(Value::as_object)
            .unwrap_or(&empty_map);
        let old_items = old
            .get("items")
            .and_then(Value::as_object)
            .unwrap_or(&empty_map);

        // Previous source paths let a rule follow its icon when an application
        // re-exports the same artwork into a different size directory.
        let mut previous_paths: HashMap<String, String> = HashMap::new();
        for (key, item) in old_items {
            if let Some(source) = item
                .as_object()
                .and_then(|obj| obj.get("source_path"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                previous_paths.insert(key.clone(), source.to_string());
                previous_paths
                    .entry(sha_hex(key.as_bytes()))
                    .or_insert_with(|| source.to_string());
            }
        }

        let policy = &self.config.policy;
        let sizes = policy.sizes.clone();
        let mut conflicts = self.owned_icon_conflicts(&old, &mut expected_before)?;

        // ---- phase A: exclusions, resolution, analysis-cache dispatch ----
        let mut order: Vec<String> = Vec::new();
        let mut refs_by_icon: HashMap<String, Vec<DesktopRef>> = HashMap::new();
        let mut resolved: HashMap<String, (PathBuf, String)> = HashMap::new();
        let mut analysis_jobs: Vec<(String, PathBuf, String)> = Vec::new();
        let mut analysis_failures: HashMap<String, String> = HashMap::new();

        for (icon, refs) in &scan.grouped {
            order.push(icon.clone());
            if !refs.iter().any(|r| r.visibility == "visible") {
                let names: Vec<&str> = refs.iter().map(|r| r.name.as_str()).collect();
                let desktop_ids: Vec<&str> = refs.iter().map(|r| r.desktop_id.as_str()).collect();
                rows.push(json!({
                    "icon_name": icon,
                    "action": "excluded",
                    "reason": refs[0].visibility,
                    "names": names,
                    "desktop_ids": desktop_ids,
                }));
                continue;
            }
            refs_by_icon.insert(icon.clone(), refs.clone());
            let path = match resolve_source(
                icon,
                Some(&self.resolver),
                THEME_RESOLVE_SIZE,
                Some(&self.theme_dir),
            ) {
                Ok(p) => p,
                Err(exc) => {
                    analysis_failures.insert(icon.clone(), exc.to_string());
                    continue;
                }
            };
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(exc) => {
                    analysis_failures.insert(icon.clone(), exc.to_string());
                    continue;
                }
            };
            let digest = sha_hex(&bytes);
            resolved.insert(icon.clone(), (path.clone(), digest.clone()));
            let analysis_key = sha_hex(
                format!("{}{}{}", path.display(), digest, self.analysis_policy).as_bytes(),
            );
            if let Some(cached) = old_cache.get(icon)
                && cached.get("key").and_then(Value::as_str) == Some(analysis_key.as_str())
            {
                analysis_cache.insert(icon.clone(), cached.clone());
            } else {
                analysis_jobs.push((icon.clone(), path, digest));
            }
        }

        // ---- phase B: concurrent analysis of cache misses ----------------
        let mut analysis_results: HashMap<String, AnalysisOutcome> = HashMap::new();
        if !analysis_jobs.is_empty() {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(self.config.max_workers.max(1))
                .build()
                .map_err(|e| {
                    ProtocolError::new("INTERNAL_ERROR", format!("Failed to build rayon pool: {e}"))
                })?;
            let outcomes: Vec<(String, Result<AnalysisOutcome>)> = pool.install(|| {
                analysis_jobs
                    .par_iter()
                    .map(|(icon, path, digest)| {
                        (
                            icon.clone(),
                            self.analyze_one(icon, path, digest, Some(&previous_paths)),
                        )
                    })
                    .collect()
            });
            for (icon, res) in outcomes {
                match res {
                    Ok(outcome) => {
                        analysis_results.insert(icon, outcome);
                    }
                    Err(exc) => {
                        analysis_failures.insert(icon, exc.to_string());
                    }
                }
            }
        }

        // ---- phase C: decisions, skips, render dispatch -------------------
        let mut plans: HashMap<String, IconPlan> = HashMap::new();
        let mut render_jobs: Vec<RenderJob> = Vec::new();
        for icon in &order {
            let Some(refs) = refs_by_icon.get(icon) else {
                continue;
            };
            let names: Vec<String> = refs.iter().map(|r| r.name.clone()).collect();
            let desktop_ids: Vec<String> = refs.iter().map(|r| r.desktop_id.clone()).collect();
            if let Some(err_msg) = analysis_failures.get(icon) {
                Self::retain_previous(
                    icon,
                    &names,
                    &desktop_ids,
                    err_msg,
                    &old,
                    old_cache,
                    &mut items,
                    &mut analysis_cache,
                    &mut desired_desktops,
                    &mut used_overrides,
                    &mut rows,
                    &mut unresolved,
                );
                continue;
            }
            let (path, digest) = resolved
                .get(icon)
                .ok_or_else(|| ProtocolError::new("INTERNAL_ERROR", "Missing resolved icon"))?;
            let (metrics, cls, reason, confidence, auto_class) =
                if let Some(analysis) = analysis_results.remove(icon) {
                    analysis_cache.insert(icon.clone(), analysis.cache_entry);
                    let auto = analysis
                        .auto_class
                        .unwrap_or_else(|| analysis.cls.clone());
                    (
                        analysis.metrics,
                        analysis.cls,
                        analysis.reason,
                        analysis.confidence,
                        auto,
                    )
                } else {
                    let cached = analysis_cache.get(icon).ok_or_else(|| {
                        ProtocolError::new("INTERNAL_ERROR", "Missing cached analysis")
                    })?;
                    let metrics = IconMetrics::from_value(
                        cached.get("metrics").unwrap_or(&Value::Null),
                    )?;
                    let cls = cached
                        .get("class")
                        .and_then(Value::as_str)
                        .unwrap_or("artwork")
                        .to_string();
                    let reason = cached
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let confidence = cached
                        .get("confidence")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let auto = cls.clone();
                    (metrics, cls, reason, confidence, auto)
                };

            let decision: Plan = analyzer::plan(
                &metrics,
                &cls,
                policy.target,
                policy.deadband,
                policy.inner,
            );

            let mut row = Map::new();
            row.insert("icon_name".to_string(), Value::String(icon.clone()));
            row.insert("names".to_string(), json!(names));
            row.insert("desktop_ids".to_string(), json!(desktop_ids));
            row.insert(
                "source_path".to_string(),
                Value::String(path.to_string_lossy().into_owned()),
            );
            row.insert("source_sha256".to_string(), Value::String(digest.clone()));
            row.insert("class".to_string(), Value::String(cls.clone()));
            row.insert(
                "classification_reason".to_string(),
                Value::String(reason),
            );
            row.insert(
                "classification_confidence".to_string(),
                Value::String(confidence),
            );
            row.insert("auto_class".to_string(), Value::String(auto_class));
            row.insert("source_ratio".to_string(), json!(metrics.source_ratio));
            row.insert(
                "suggested_class".to_string(),
                analyzer::suggest_class(&metrics)
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
            );
            if let Value::Object(dec_map) = decision.as_value() {
                for (k, v) in dec_map {
                    row.insert(k, v);
                }
            }

            let (raw_rule, rule_matched_by) = classification::lookup_rule_ex(
                &self.config.user_rules,
                icon,
                Some(&previous_paths),
            );
            let (_rule_decision, rule_state, rule_detail) =
                classification::describe_rule(raw_rule, Some(digest.as_str()), rule_matched_by);
            row.insert(
                "rule_matched_by".to_string(),
                Value::String(rule_matched_by.to_string()),
            );
            row.insert(
                "rule_state".to_string(),
                Value::String(rule_state.to_string()),
            );
            if !rule_detail.is_empty() {
                row.insert(
                    "rule_detail".to_string(),
                    Value::Object(rule_detail.clone()),
                );
            }
            if ALERT_RULE_STATES.contains(&rule_state) {
                rule_warnings.push(json!({
                    "icon_name": icon,
                    "names": names,
                    "error": format!("RULE_{}", rule_state.to_ascii_uppercase()),
                    "rule_key": sha_hex(icon.as_bytes()),
                    "detail": Value::Object(rule_detail),
                }));
            }
            if let Some(rule_obj) = raw_rule
                && is_truthy(rule_obj.get("skip"))
            {
                row.insert("action".to_string(), Value::String("skipped".to_string()));
                row.insert(
                    "reason".to_string(),
                    Value::String("user_skip".to_string()),
                );
                let keep_desktop = is_truthy(rule_obj.get("keep_desktop_override"));
                self.apply_skip(
                    icon,
                    path,
                    digest,
                    &row,
                    &old,
                    &mut items,
                    &mut desired_desktops,
                    &mut changes,
                    &mut used_overrides,
                    keep_desktop,
                )?;
                rows.push(Value::Object(row));
                continue;
            }
            rows.push(Value::Object(row));
            if decision.action == "keep" && cls != "plate-rounded" {
                continue;
            }
            let absolute = Path::new(icon).is_absolute();
            if !absolute && !is_valid_theme_icon_name(icon) {
                unresolved.push(json!({
                    "icon_name": icon,
                    "error": "Unsupported theme icon name",
                }));
                continue;
            }
            let output_name = if absolute {
                format!("docknormalized-{}", &sha_hex(icon.as_bytes())[..16])
            } else {
                icon.clone()
            };
            let prior = old_items.get(icon).and_then(Value::as_object).cloned();
            let input_key = sha_hex(
                format!("{}{}{}{}", path.display(), digest, cls, self.policy_sha).as_bytes(),
            );
            let reusable = prior.as_ref().is_some_and(|p| {
                p.get("input_key").and_then(Value::as_str) == Some(input_key.as_str())
            });
            let missing_sizes = self.verify_targets(
                icon,
                &output_name,
                &sizes,
                prior.as_ref(),
                reusable,
                &mut conflicts,
                &mut expected_before,
            )?;
            let plan_record = IconPlan {
                icon: icon.clone(),
                path: path.clone(),
                digest: digest.clone(),
                refs: refs.clone(),
                names,
                cls: cls.clone(),
                output_name,
                input_key,
                prior,
                reusable,
            };
            plans.insert(icon.clone(), plan_record);
            if !missing_sizes.is_empty() {
                render_jobs.push(RenderJob {
                    icon: icon.clone(),
                    path: path.clone(),
                    metrics,
                    cls,
                    sizes: missing_sizes,
                    target_ratio: decision.target_ratio,
                });
            }
        }

        if !conflicts.is_empty() {
            return Err(reject_conflicts(conflicts));
        }

        // ---- phase D: concurrent rendering --------------------------------
        type RenderedSizes = BTreeMap<u32, (Vec<u8>, Value)>;
        let mut render_outputs: HashMap<String, RenderedSizes> = HashMap::new();
        if !render_jobs.is_empty() {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(self.config.max_workers.max(1))
                .build()
                .map_err(|e| {
                    ProtocolError::new("INTERNAL_ERROR", format!("Failed to build rayon pool: {e}"))
                })?;
            let rendered: Vec<(String, Result<RenderedSizes>)> = pool
                .install(|| {
                    render_jobs
                        .par_iter()
                        .map(|job| {
                            let res = self.render_sizes(
                                &job.icon,
                                &job.path,
                                &job.metrics,
                                &job.cls,
                                &job.sizes,
                                Some(job.target_ratio),
                            );
                            (job.icon.clone(), res)
                        })
                        .collect()
                });
            for (icon, res) in rendered {
                render_outputs.insert(icon, res?);
            }
        }

        // ---- phase E: materialize per icon --------------------------------
        for icon in &order {
            let Some(record) = plans.get(icon) else {
                continue;
            };
            let rendered_for_icon = render_outputs.get(icon);
            self.materialize(
                record,
                &sizes,
                rendered_for_icon,
                &old,
                &mut items,
                &mut changes,
                &mut desired_desktops,
                &mut used_overrides,
                &mut backup_data,
                &mut expected_before,
            )?;
        }

        // ---- phase F: stale cleanup + manifest -----------------------------
        let mut wanted: BTreeSet<String> = BTreeSet::new();
        for item in items.values() {
            if let Some(files) = item.get("files").and_then(Value::as_object) {
                for p in files.keys() {
                    wanted.insert(p.clone());
                }
            }
        }
        for item in old_items.values() {
            let Some(files) = item.get("files").and_then(Value::as_object) else {
                continue;
            };
            for (p, digest_val) in files {
                let target = Path::new(p);
                if !wanted.contains(p) && target.exists() {
                    let current = fs::read(target).map_err(|e| {
                        ProtocolError::new(
                            "IO_ERROR",
                            format!("Failed to read {}: {e}", target.display()),
                        )
                    })?;
                    let expected = digest_val.as_str();
                    if Some(sha_hex(&current).as_str()) != expected {
                        return Err(reject_conflicts(vec![conflict(
                            target,
                            expected,
                            None,
                            "externally_modified",
                        )]));
                    }
                    let norm = self.allowed(target)?;
                    changes.set(norm, None);
                }
            }
        }
        if let Some(old_overrides) = old.get("desktop_overrides").and_then(Value::as_object) {
            for (p, record_val) in old_overrides {
                if used_overrides.contains(p) {
                    continue;
                }
                let Some(record) = record_val.as_object() else {
                    continue;
                };
                let target = Path::new(p);
                if target.exists() {
                    let current = fs::read(target).map_err(|e| {
                        ProtocolError::new(
                            "IO_ERROR",
                            format!("Failed to read {}: {e}", target.display()),
                        )
                    })?;
                    let norm = self.allowed(target)?;
                    let output_sha = record.get("output_sha256").and_then(Value::as_str);
                    if Some(sha_hex(&current).as_str()) == output_sha {
                        if record
                            .get("original_existed")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                        {
                            let b64 = record
                                .get("original_data")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let decoded = base64::engine::general_purpose::STANDARD
                                .decode(b64)
                                .map_err(|e| {
                                    ProtocolError::new(
                                        "RECOVERY_REQUIRED",
                                        format!("Corrupt base64 in manifest for {p}: {e}"),
                                    )
                                })?;
                            changes.set(norm, Some(decoded));
                        } else {
                            changes.set(norm, None);
                        }
                    } else if desktop::read_desktop_section(&current)?
                        .get("Icon")
                        .map(String::as_str)
                        == record.get("output_icon").and_then(Value::as_str)
                    {
                        let source_icon = record
                            .get("source_icon")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let rewritten = desktop::rewrite_icon_line(&current, source_icon)?;
                        changes.set(norm, Some(rewritten));
                    }
                }
            }
        }

        let new_manifest = json!({
            "version": MANIFEST_VERSION,
            "base_theme": self.base_theme,
            "policy_sha256": self.policy_sha,
            "analysis_cache": analysis_cache,
            "items": items,
            "desktop_overrides": desired_desktops,
        });

        for stale in collect_stale_theme_pngs(&self.theme_dir) {
            let stale_str = stale.to_string_lossy();
            if wanted.contains(stale_str.as_ref()) {
                continue;
            }
            let norm = self.allowed(&stale)?;
            let bytes = fs::read(&norm).map_err(|e| {
                ProtocolError::new(
                    "IO_ERROR",
                    format!("Failed to read {}: {e}", norm.display()),
                )
            })?;
            Self::remember_before(&mut expected_before, &norm, Some(&bytes))?;
            changes.set(norm, None);
        }

        let index = theme_index(&self.theme_name, &self.base_theme, &sizes);
        let index_path = self.theme_dir.join("index.theme");
        let norm_index = self.allowed(&index_path)?;
        let existing_index = read_bytes_if_exists(&norm_index)?;
        if existing_index.as_deref() != Some(index.as_slice()) {
            changes.set(norm_index, Some(index));
        }

        if !owned {
            let marker_path = self.allowed(&self.theme_dir.join(MARKER_FILE))?;
            changes.set(marker_path, Some(MARKER.as_bytes().to_vec()));
        }

        for (p, data) in backup_data {
            if !p.exists() {
                changes.set(p, Some(data));
            }
        }

        let mut override_keys: Vec<&String> = self.config.overrides.keys().collect();
        override_keys.sort();
        for icon in override_keys {
            let Some(ov) = self.config.overrides.get(icon).and_then(Value::as_object) else {
                continue;
            };
            let Some(expected) = ov
                .get("source_sha256")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Ok(path) = resolve_source(
                icon,
                Some(&self.resolver),
                THEME_RESOLVE_SIZE,
                Some(&self.theme_dir),
            ) else {
                continue;
            };
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let current_digest = sha_hex(&bytes);
            if current_digest == expected {
                continue;
            }
            rule_warnings.push(json!({
                "icon_name": icon,
                "names": [],
                "error": "OVERRIDE_STALE_SOURCE",
                "rule_key": sha_hex(icon.as_bytes()),
                "detail": {
                    "expected_sha256": expected,
                    "actual_sha256": current_digest,
                },
            }));
        }

        let mut actions: BTreeMap<String, usize> = BTreeMap::new();
        for r in &rows {
            if let Some(a) = r.get("action").and_then(Value::as_str) {
                *actions.entry(a.to_string()).or_insert(0) += 1;
            }
        }
        let summary = json!({
            "candidate_icons": scan.grouped.len(),
            "visible_desktop_entries": scan.counts.get("visible").copied().unwrap_or(0),
            "actions": actions,
            "managed_icons": items.len(),
            "managed_desktop_overrides": desired_desktops.len(),
            "unresolved": unresolved,
            "rule_warnings": rule_warnings.len(),
            "planned_file_changes": changes.len(),
            "cache_valid": self.cache_valid(),
            "source_theme": self.base_theme,
            "active_theme": gsettings::current_icon_theme(self.settings_ref()),
        });
        let payload = json!({
            "ok": true,
            "summary": summary,
            "warnings": unresolved,
            "rule_warnings": rule_warnings,
            "apps": rows,
        });

        Ok(InspectResult {
            changes: changes.into_vec(),
            manifest: new_manifest,
            payload,
            expected_before,
        })
    }

    // ------------------------------------------------------------- workers
    fn analyze_one(
        &self,
        icon: &str,
        path: &Path,
        digest: &str,
        path_by_key: Option<&HashMap<String, String>>,
    ) -> Result<AnalysisOutcome> {
        let (img, _meta) = load_image(path, VECTOR_LOAD_SIZE)?;
        let metrics = analyzer::analyze(&img)?;
        let (classification, auto_class) = classification::classify_source(
            icon,
            digest,
            &metrics,
            &self.config.overrides,
            &self.config.user_rules,
            path_by_key,
        );
        let cls = classification.cls;
        let reason = classification.reason;
        let confidence = classification.confidence;
        let cache_key = sha_hex(
            format!("{}{}{}", path.display(), digest, self.analysis_policy).as_bytes(),
        );
        let cache_entry = json!({
            "key": cache_key,
            "metrics": metrics.to_value(),
            "class": cls,
            "reason": reason,
            "confidence": confidence,
        });
        let auto_diff = if cls != auto_class {
            Some(auto_class)
        } else {
            None
        };
        Ok(AnalysisOutcome {
            metrics,
            cls,
            reason,
            confidence,
            auto_class: auto_diff,
            cache_entry,
        })
    }

    fn render_sizes(
        &self,
        _icon: &str,
        path: &Path,
        metrics: &IconMetrics,
        cls: &str,
        sizes: &[u32],
        target_ratio: Option<f64>,
    ) -> Result<BTreeMap<u32, (Vec<u8>, Value)>> {
        let (img, _meta) = load_image(path, VECTOR_LOAD_SIZE)?;
        let policy = &self.config.policy;
        let eff_target = target_ratio.unwrap_or(policy.target);
        let plate_dark = if cls == "glyph" {
            Some(renderer::glyph_is_dark_plate(&img))
        } else {
            None
        };
        let mut out = BTreeMap::new();
        for &n in sizes {
            let (image, info) = renderer::normalize(
                &img,
                metrics,
                cls,
                n,
                eff_target,
                policy.inner,
                plate_dark,
            );
            let png = renderer::encode_png(&image)?;
            out.insert(n, (png, info.as_value()));
        }
        Ok(out)
    }

    // ------------------------------------------------------- disk verification
    #[allow(clippy::too_many_arguments)]
    fn verify_targets(
        &self,
        icon: &str,
        output_name: &str,
        sizes: &[u32],
        prior: Option<&Map<String, Value>>,
        reusable: bool,
        conflicts: &mut Vec<Map<String, Value>>,
        expected_before: &mut BTreeMap<PathBuf, Option<String>>,
    ) -> Result<Vec<u32>> {
        let mut missing = Vec::new();
        let empty_files = Map::new();
        let prior_files = prior
            .and_then(|p| p.get("files"))
            .and_then(Value::as_object)
            .unwrap_or(&empty_files);

        for &n in sizes {
            let target = self
                .theme_dir
                .join(format!("{n}x{n}"))
                .join("apps")
                .join(format!("{output_name}.png"));
            let norm_target = self.allowed(&target)?;
            let target_key = target.to_string_lossy();
            let norm_key = norm_target.to_string_lossy();
            let prior_sha = prior_files
                .get(target_key.as_ref())
                .or_else(|| prior_files.get(norm_key.as_ref()))
                .and_then(Value::as_str);

            if prior_sha.is_some()
                && let Some(prev_digest) = expected_before.get(&norm_target)
            {
                if !(reusable && prev_digest.is_some()) {
                    missing.push(n);
                }
                continue;
            }
            let current = read_bytes_if_file(&target)?;
            Self::remember_before(expected_before, &norm_target, current.as_deref())?;
            if let Some(ref bytes) = current {
                if prior_sha.is_none() {
                    conflicts.push(conflict(
                        &target,
                        None,
                        Some(icon),
                        "unowned_collision",
                    ));
                } else if prior_sha != Some(sha_hex(bytes).as_str()) {
                    conflicts.push(conflict(
                        &target,
                        prior_sha,
                        Some(icon),
                        "externally_modified",
                    ));
                }
            }
            if !(reusable && current.is_some()) {
                missing.push(n);
            }
        }
        Ok(missing)
    }

    // ------------------------------------------------------- materialization
    #[allow(clippy::too_many_arguments)]
    fn materialize(
        &self,
        record: &IconPlan,
        sizes: &[u32],
        rendered: Option<&BTreeMap<u32, (Vec<u8>, Value)>>,
        old: &Value,
        items: &mut Map<String, Value>,
        changes: &mut ChangeSet,
        desired_desktops: &mut Map<String, Value>,
        used_overrides: &mut BTreeSet<String>,
        backup_data: &mut BTreeMap<PathBuf, Vec<u8>>,
        expected_before: &mut BTreeMap<PathBuf, Option<String>>,
    ) -> Result<()> {
        let empty_files = Map::new();
        let prior_files = record
            .prior
            .as_ref()
            .and_then(|p| p.get("files"))
            .and_then(Value::as_object)
            .unwrap_or(&empty_files);

        let mut files = Map::new();
        for &n in sizes {
            let target = self
                .theme_dir
                .join(format!("{n}x{n}"))
                .join("apps")
                .join(format!("{}.png", record.output_name));
            let norm_target = self.allowed(&target)?;
            let current = read_bytes_if_file(&target)?;
            Self::remember_before(expected_before, &norm_target, current.as_deref())?;
            let result = if record.reusable
                && let Some(ref cur) = current
            {
                cur.clone()
            } else {
                rendered
                    .and_then(|map| map.get(&n))
                    .map(|(bytes, _)| bytes.clone())
                    .ok_or_else(|| {
                        ProtocolError::new(
                            "INTERNAL_ERROR",
                            format!("Render output missing for {}", target.display()),
                        )
                    })?
            };
            files.insert(
                target.to_string_lossy().into_owned(),
                Value::String(sha_hex(&result)),
            );
            if current.as_deref() != Some(result.as_slice()) {
                changes.set(norm_target, Some(result));
            }
        }

        let item_key = record.icon.clone();
        if !Path::new(&record.icon).is_absolute() {
            items.insert(
                item_key,
                json!({
                    "input_key": record.input_key,
                    "source_path": record.path.to_string_lossy(),
                    "source_sha256": record.digest,
                    "class": record.cls,
                    "files": files,
                    "names": record.names,
                }),
            );
            return Ok(());
        }

        // Absolute-path icons additionally get a content-addressed 256px copy and
        // per-desktop-file overrides under the user applications directory.
        let candidate = self
            .theme_dir
            .join("256x256")
            .join("apps")
            .join(format!("{}.png", record.output_name));
        let norm_candidate = self.allowed(&candidate)?;
        let rendered_candidate = match changes.get(&norm_candidate) {
            Some(Some(bytes)) => bytes.clone(),
            _ => read_bytes_if_exists(&candidate)?.ok_or_else(|| {
                ProtocolError::new(
                    "INTERNAL_ERROR",
                    format!("Rendered candidate missing for {}", candidate.display()),
                )
            })?,
        };
        let cand_sha = sha_hex(&rendered_candidate);
        let versioned = self
            .theme_dir
            .join("256x256")
            .join("apps")
            .join(format!("{}-{}.png", record.output_name, &cand_sha[..16]));
        let norm_versioned = self.allowed(&versioned)?;
        let versioned_str = versioned.to_string_lossy().into_owned();
        let known = prior_files
            .get(&versioned_str)
            .or_else(|| prior_files.get(norm_versioned.to_string_lossy().as_ref()))
            .and_then(Value::as_str);
        let versioned_current = read_bytes_if_exists(&versioned)?;
        Self::remember_before(
            expected_before,
            &norm_versioned,
            versioned_current.as_deref(),
        )?;
        if let Some(ref vc) = versioned_current {
            if known.is_none() {
                return Err(reject_conflicts(vec![conflict(
                    &versioned,
                    None,
                    Some(&record.icon),
                    "unowned_collision",
                )]));
            }
            if Some(sha_hex(vc).as_str()) != known {
                return Err(reject_conflicts(vec![conflict(
                    &versioned,
                    known,
                    Some(&record.icon),
                    "externally_modified",
                )]));
            }
        } else {
            changes.set(norm_versioned, Some(rendered_candidate));
        }
        files.insert(versioned_str.clone(), Value::String(cand_sha));
        items.insert(
            item_key,
            json!({
                "input_key": record.input_key,
                "source_path": record.path.to_string_lossy(),
                "source_sha256": record.digest,
                "class": record.cls,
                "files": files,
                "names": record.names,
            }),
        );

        let empty_overrides = Map::new();
        let old_overrides = old
            .get("desktop_overrides")
            .and_then(Value::as_object)
            .unwrap_or(&empty_overrides);

        for desktop_ref in &record.refs {
            if desktop_ref.visibility != "visible" {
                continue;
            }
            let target = self.apps_dir.join(&desktop_ref.desktop_id);
            let norm_target = self.allowed(&target)?;
            let target_str = target.to_string_lossy().into_owned();
            let source = PathBuf::from(&desktop_ref.desktop_path);
            let previous = old_overrides
                .get(&target_str)
                .or_else(|| old_overrides.get(norm_target.to_string_lossy().as_ref()))
                .and_then(Value::as_object);
            let current = read_bytes_if_exists(&target)?;
            Self::remember_before(expected_before, &norm_target, current.as_deref())?;

            let (original, existed, origin) = if let Some(prev) = previous {
                if let Some(ref cur) = current {
                    let cur_icon = desktop::read_desktop_section(cur)?
                        .get("Icon")
                        .cloned();
                    let prev_out_icon = prev.get("output_icon").and_then(Value::as_str);
                    if cur_icon.as_deref() == prev_out_icon {
                        let prev_existed = prev
                            .get("original_existed")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let prev_out_sha = prev.get("output_sha256").and_then(Value::as_str);
                        if prev_existed || Some(sha_hex(cur).as_str()) != prev_out_sha {
                            (
                                desktop::rewrite_icon_line(cur, &record.icon)?,
                                true,
                                target.clone(),
                            )
                        } else {
                            let origin_path = PathBuf::from(
                                prev.get("source_desktop")
                                    .and_then(Value::as_str)
                                    .unwrap_or(""),
                            );
                            let origin_bytes = fs::read(&origin_path).map_err(|e| {
                                ProtocolError::new(
                                    "IO_ERROR",
                                    format!("Failed to read {}: {e}", origin_path.display()),
                                )
                            })?;
                            (origin_bytes, false, origin_path)
                        }
                    } else {
                        (cur.clone(), true, target.clone())
                    }
                } else {
                    let b64 = prev
                        .get("original_data")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            ProtocolError::new(
                                "RECOVERY_REQUIRED",
                                format!("Corrupt base64 in desktop override: {e}"),
                            )
                        })?;
                    let existed = prev
                        .get("original_existed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let origin_path = PathBuf::from(
                        prev.get("source_desktop")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    );
                    (decoded, existed, origin_path)
                }
            } else {
                let existed = source == target;
                let orig = if existed && let Some(ref cur) = current {
                    cur.clone()
                } else {
                    fs::read(&source).map_err(|e| {
                        ProtocolError::new(
                            "IO_ERROR",
                            format!("Failed to read {}: {e}", source.display()),
                        )
                    })?
                };
                if target.exists() && !existed {
                    return Err(reject_conflicts(vec![conflict(
                        &target,
                        None,
                        Some(&record.icon),
                        "unowned_collision",
                    )]));
                }
                (orig, existed, source)
            };

            let edited = desktop::rewrite_icon_line(&original, &versioned_str)?;
            let orig_sha = sha_hex(&original);
            desired_desktops.insert(
                target_str.clone(),
                json!({
                    "source_icon": record.icon,
                    "output_icon": versioned_str,
                    "original_existed": existed,
                    "source_desktop": origin.to_string_lossy(),
                    "original_data": base64::engine::general_purpose::STANDARD.encode(&original),
                    "original_sha256": orig_sha,
                    "output_sha256": sha_hex(&edited),
                }),
            );
            used_overrides.insert(target_str);
            if current.as_deref() != Some(edited.as_slice()) {
                changes.set(norm_target, Some(edited));
            }
            let backup_path = self.allowed(
                &self
                    .state_dir
                    .join("backups")
                    .join(format!("desktop-{orig_sha}.before")),
            )?;
            backup_data.insert(backup_path, original);
        }
        Ok(())
    }

    // ----------------------------------------------------------- skip handling
    #[allow(clippy::too_many_arguments)]
    fn apply_skip(
        &self,
        icon: &str,
        path: &Path,
        digest: &str,
        row: &Map<String, Value>,
        old: &Value,
        items: &mut Map<String, Value>,
        desired_desktops: &mut Map<String, Value>,
        changes: &mut ChangeSet,
        used_overrides: &mut BTreeSet<String>,
        keep_desktop: bool,
    ) -> Result<()> {
        let Some(prior) = old
            .get("items")
            .and_then(Value::as_object)
            .and_then(|m| m.get(icon))
            .and_then(Value::as_object)
        else {
            return Ok(());
        };
        if let Some(files) = prior.get("files").and_then(Value::as_object) {
            for (p, prior_digest_val) in files {
                let target = Path::new(p);
                if target.exists() {
                    let bytes = fs::read(target).map_err(|e| {
                        ProtocolError::new(
                            "IO_ERROR",
                            format!("Failed to read {}: {e}", target.display()),
                        )
                    })?;
                    if Some(sha_hex(&bytes).as_str()) == prior_digest_val.as_str() {
                        let norm = self.allowed(target)?;
                        changes.set(norm, None);
                    }
                }
            }
        }
        if let Some(old_overrides) = old.get("desktop_overrides").and_then(Value::as_object) {
            for (target_str, record_val) in old_overrides {
                let Some(record) = record_val.as_object() else {
                    continue;
                };
                if record.get("source_icon").and_then(Value::as_str) != Some(icon) {
                    continue;
                }
                if keep_desktop {
                    used_overrides.insert(target_str.clone());
                    continue;
                }
                let target = Path::new(target_str);
                let norm = self.allowed(target)?;
                let current = read_bytes_if_exists(target)?;
                if let Some(cur) = current {
                    if desktop::read_desktop_section(&cur)?
                        .get("Icon")
                        .map(String::as_str)
                        == record.get("output_icon").and_then(Value::as_str)
                    {
                        let source_icon = record
                            .get("source_icon")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        changes.set(norm, Some(desktop::rewrite_icon_line(&cur, source_icon)?));
                    }
                } else if record
                    .get("original_existed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let b64 = record
                        .get("original_data")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            ProtocolError::new(
                                "RECOVERY_REQUIRED",
                                format!("Corrupt base64 in manifest for {target_str}: {e}"),
                            )
                        })?;
                    changes.set(norm, Some(decoded));
                }
            }
        }
        desired_desktops.retain(|_, v| {
            v.get("source_icon").and_then(Value::as_str) != Some(icon)
        });
        items.insert(
            icon.to_string(),
            json!({
                "input_key": format!("skipped:{}", sha_hex(format!("{}{}", path.display(), digest).as_bytes())),
                "source_path": path.to_string_lossy(),
                "source_sha256": digest,
                "class": Value::Null,
                "files": {},
                "names": row.get("names").cloned().unwrap_or_else(|| json!([])),
            }),
        );
        Ok(())
    }

    // ----------------------------------------------------- unresolved handling
    #[allow(clippy::too_many_arguments)]
    fn retain_previous(
        icon: &str,
        names: &[String],
        desktop_ids: &[String],
        error: &str,
        old: &Value,
        old_cache: &Map<String, Value>,
        items: &mut Map<String, Value>,
        analysis_cache: &mut Map<String, Value>,
        desired_desktops: &mut Map<String, Value>,
        used_overrides: &mut BTreeSet<String>,
        rows: &mut Vec<Value>,
        unresolved: &mut Vec<Value>,
    ) {
        unresolved.push(json!({
            "icon_name": icon,
            "error": error,
        }));
        let prior = old
            .get("items")
            .and_then(Value::as_object)
            .and_then(|m| m.get(icon))
            .cloned();
        if let Some(ref prior_val) = prior {
            items.insert(icon.to_string(), prior_val.clone());
            if let Some(cached) = old_cache.get(icon) {
                analysis_cache.insert(icon.to_string(), cached.clone());
            }
            if let Some(old_overrides) = old.get("desktop_overrides").and_then(Value::as_object) {
                for (target, record) in old_overrides {
                    if record.get("source_icon").and_then(Value::as_str) == Some(icon) {
                        desired_desktops.insert(target.clone(), record.clone());
                        used_overrides.insert(target.clone());
                    }
                }
            }
        }
        rows.push(json!({
            "icon_name": icon,
            "names": names,
            "desktop_ids": desktop_ids,
            "action": if prior.is_some() { "retain_previous" } else { "unresolved" },
            "reason": "source_unavailable",
        }));
    }

    // ------------------------------------------------------------------ sync
    pub fn sync(
        &self,
        apply: bool,
        activate: bool,
        state_changes: Option<Vec<(PathBuf, Vec<u8>)>>,
        activate_if_theme: Option<&str>,
    ) -> Result<Value> {
        let recovered = if apply { self.recover()? } else { false };
        let result = self.inspect()?;
        if !apply {
            return Ok(result.payload);
        }

        let mut changes = ChangeSet::new();
        for (p, data) in result.changes {
            changes.set(p, data);
        }

        if let Some(sc) = state_changes
            && !sc.is_empty()
        {
            let allowed_config = self.allowed(&self.state_dir.join("config.json"))?;
            let allowed_baseline = self.allowed(&self.state_dir.join("baseline.json"))?;
            for (path, bytes) in sc {
                let norm = self.allowed(&path)?;
                if norm != allowed_config && norm != allowed_baseline {
                    return Err(ProtocolError::new(
                        "INVALID_CONFIG",
                        "Theme migration metadata is outside its whitelist",
                    ));
                }
                changes.set(norm, Some(bytes));
            }
        }

        fs::create_dir_all(&self.state_dir).map_err(|e| {
            ProtocolError::new(
                "IO_ERROR",
                format!("Failed to create state_dir {}: {e}", self.state_dir.display()),
            )
        })?;
        let baseline_path = self.state_dir.join("baseline.json");
        let norm_baseline = self.allowed(&baseline_path)?;
        if !baseline_path.exists() && !changes.contains_key(&norm_baseline) {
            let baseline = json!({
                "icon_theme": gsettings::current_icon_theme(self.settings_ref())
                    .unwrap_or_else(|| self.base_theme.clone()),
                "config": {
                    "policy": self.config.policy.to_value(),
                    "theme_name": self.theme_name,
                    "theme_dir": self.theme_dir.to_string_lossy(),
                    "state_dir": self.state_dir.to_string_lossy(),
                    "user_applications": self.apps_dir.to_string_lossy(),
                    "desktop": self.config.desktop,
                },
            });
            let baseline_bytes = serde_json::to_vec_pretty(&baseline).map_err(|e| {
                ProtocolError::new("INTERNAL_ERROR", format!("Serialize baseline: {e}"))
            })?;
            changes.set(norm_baseline, Some(baseline_bytes));
        }

        let manifest_bytes = serde_json::to_vec(&result.manifest).map_err(|e| {
            ProtocolError::new("INTERNAL_ERROR", format!("Serialize manifest: {e}"))
        })?;
        let changed_paths: Vec<PathBuf> = changes.entries.iter().map(|(p, _)| p.clone()).collect();
        let (opcount, _changed) = self.store.commit_with_last(
            changes.into_vec(),
            Some((self.state_dir.join("manifest.json"), manifest_bytes)),
            &result.expected_before,
        )?;

        let activation = if activate {
            if self.config.settings.is_none() {
                "unavailable"
            } else {
                let current_theme = gsettings::current_icon_theme(self.settings_ref());
                if let Some(guard) = activate_if_theme
                    && current_theme.as_deref() != Some(guard)
                    && current_theme.as_deref() != Some(self.theme_name.as_str())
                {
                    "superseded"
                } else {
                    let pending = self.state_dir.join("settings-pending.json");
                    let mut pending_doc = Map::new();
                    pending_doc.insert(
                        "stage".to_string(),
                        Value::String("files_committed".to_string()),
                    );
                    pending_doc.insert(
                        "activate_theme".to_string(),
                        Value::String(self.theme_name.clone()),
                    );
                    if let Some(guard) = activate_if_theme
                        && !guard.is_empty()
                    {
                        pending_doc.insert(
                            "only_if_current_theme".to_string(),
                            Value::String(guard.to_string()),
                        );
                    }
                    let pending_bytes =
                        serde_json::to_vec(&Value::Object(pending_doc)).map_err(|e| {
                            ProtocolError::new("INTERNAL_ERROR", format!("Serialize pending: {e}"))
                        })?;
                    atomic_write(&pending, &pending_bytes, 0o600)?;
                    gsettings::finish_pending_theme(
                        self.settings_ref(),
                        &pending,
                        &self.state_dir.join("manifest.json"),
                    )?;
                    if gsettings::current_icon_theme(self.settings_ref()).as_deref()
                        == Some(self.theme_name.as_str())
                    {
                        "applied"
                    } else {
                        "superseded"
                    }
                }
            }
        } else {
            "not_requested"
        };

        let mut payload = result.payload;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("applied".to_string(), Value::Bool(true));
            obj.insert("recovered_transaction".to_string(), Value::Bool(recovered));
            obj.insert("file_operations".to_string(), Value::from(opcount));
            obj.insert(
                "theme_activation".to_string(),
                Value::String(activation.to_string()),
            );
            let active_theme = gsettings::current_icon_theme(self.settings_ref());
            let theme_active = active_theme.as_deref() == Some(self.theme_name.as_str());
            if let Some(summary) = obj.get_mut("summary").and_then(Value::as_object_mut) {
                if opcount > 0 {
                    summary.insert("cache_valid".to_string(), Value::Bool(self.cache_valid()));
                }
                summary.insert(
                    "active_theme".to_string(),
                    active_theme.map(Value::String).unwrap_or(Value::Null),
                );
                summary.insert("theme_active".to_string(), Value::Bool(theme_active));
            }
        }

        let previous = self.state_dir.join("last-run.json");
        let previous_run = read_json_file(&previous)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

        let rule_warning_count = payload
            .get("rule_warnings")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if rule_warning_count > 0 {
            let mut ev = Map::new();
            ev.insert("code".to_string(), Value::String("RULE_STALE".to_string()));
            ev.insert("operation".to_string(), Value::String("sync".to_string()));
            ev.insert("count".to_string(), Value::from(rule_warning_count));
            health::record_event(&self.state_dir, "degraded", &ev);
        } else if is_truthy(previous_run.get("rule_warnings")) {
            let mut ev = Map::new();
            ev.insert("code".to_string(), Value::String("RULE_STALE".to_string()));
            ev.insert("operation".to_string(), Value::String("sync".to_string()));
            ev.insert("count".to_string(), Value::from(0));
            health::record_event(&self.state_dir, "recovered", &ev);
        }

        let mut record = Map::new();
        if let Some(obj) = payload.as_object() {
            for (k, v) in obj {
                if k != "apps" {
                    record.insert(k.clone(), v.clone());
                }
            }
        }
        let checked_at = now_unix_f64();
        record.insert("checked_at_unix".to_string(), json!(checked_at));
        let theme_root = self.store.roots.first().map(|r| r.path.as_path());
        let apps_root = self.store.roots.get(2).map(|r| r.path.as_path());
        let output_changed = opcount > 0
            && changed_paths.iter().any(|path| {
                theme_root.is_some_and(|tr| self.store.under_root(path, tr))
                    || apps_root.is_some_and(|ar| self.store.under_root(path, ar))
            });
        let last_updated = if output_changed {
            json!(checked_at)
        } else {
            previous_run
                .get("last_updated_at_unix")
                .cloned()
                .unwrap_or(Value::Null)
        };
        record.insert("last_updated_at_unix".to_string(), last_updated);
        record.insert(
            "policy_sha256".to_string(),
            Value::String(self.policy_sha.clone()),
        );
        record.insert(
            "revision".to_string(),
            Value::String(compute_revision(&self.config.policy, &self.config.user_rules)),
        );
        let record_bytes = serde_json::to_vec_pretty(&Value::Object(record)).map_err(|e| {
            ProtocolError::new("INTERNAL_ERROR", format!("Serialize last-run.json: {e}"))
        })?;
        atomic_write(&self.state_dir.join("last-run.json"), &record_bytes, 0o600)?;

        let apps_path = self.state_dir.join("last-run-apps.json");
        let apps_val = payload.get("apps").cloned().unwrap_or_else(|| json!([]));
        let apps_blob = serde_json::to_vec(&apps_val).map_err(|e| {
            ProtocolError::new(
                "INTERNAL_ERROR",
                format!("Serialize last-run-apps.json: {e}"),
            )
        })?;
        let existing_apps = read_bytes_if_exists(&apps_path)?;
        if existing_apps.as_deref() != Some(apps_blob.as_slice()) {
            atomic_write(&apps_path, &apps_blob, 0o600)?;
        }

        Ok(payload)
    }

    // ------------------------------------------------------------------ revert
    pub fn revert(&self) -> Result<Value> {
        self.recover()?;
        let mut expected_before: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
        for path in [
            self.state_dir.join("manifest.json"),
            self.state_dir.join("baseline.json"),
        ] {
            let norm = self.allowed(&path)?;
            let current = read_bytes_if_exists(&norm)?;
            Self::remember_before(&mut expected_before, &norm, current.as_deref())?;
        }
        let old = self.manifest()?;
        self.themedir.owned()?;

        let mut changes = ChangeSet::new();
        let mut conflicts: Vec<Map<String, Value>> = Vec::new();

        if let Some(old_overrides) = old.get("desktop_overrides").and_then(Value::as_object) {
            for (target_str, record_val) in old_overrides {
                let Some(record) = record_val.as_object() else {
                    continue;
                };
                let target = Path::new(target_str);
                let norm = self.allowed(target)?;
                let current = read_bytes_if_exists(target)?;
                Self::remember_before(&mut expected_before, &norm, current.as_deref())?;
                let Some(ref cur) = current else {
                    continue;
                };
                let output_sha = record.get("output_sha256").and_then(Value::as_str);
                let output_icon = record.get("output_icon").and_then(Value::as_str);
                let source_icon = record.get("source_icon").and_then(Value::as_str);
                if Some(sha_hex(cur).as_str()) == output_sha {
                    if record
                        .get("original_existed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        let b64 = record
                            .get("original_data")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let decoded = base64::engine::general_purpose::STANDARD
                            .decode(b64)
                            .map_err(|e| {
                                ProtocolError::new(
                                    "RECOVERY_REQUIRED",
                                    format!("Corrupt base64 in manifest for {target_str}: {e}"),
                                )
                            })?;
                        changes.set(norm, Some(decoded));
                    } else {
                        changes.set(norm, None);
                    }
                } else if desktop::read_desktop_section(cur)?
                    .get("Icon")
                    .map(String::as_str)
                    == output_icon
                {
                    let rewritten =
                        desktop::rewrite_icon_line(cur, source_icon.unwrap_or(""))?;
                    changes.set(norm, Some(rewritten));
                } else {
                    conflicts.push(conflict(
                        target,
                        output_sha,
                        source_icon,
                        "externally_modified",
                    ));
                }
            }
        }

        if let Some(old_items) = old.get("items").and_then(Value::as_object) {
            for item in old_items.values() {
                let Some(files) = item.get("files").and_then(Value::as_object) else {
                    continue;
                };
                for (p, digest_val) in files {
                    let target = Path::new(p);
                    let norm = self.allowed(target)?;
                    let current = read_bytes_if_exists(target)?;
                    Self::remember_before(&mut expected_before, &norm, current.as_deref())?;
                    let Some(ref cur) = current else {
                        continue;
                    };
                    let digest = digest_val.as_str();
                    if Some(sha_hex(cur).as_str()) == digest {
                        changes.set(norm, None);
                    } else {
                        conflicts.push(conflict(target, digest, None, "externally_modified"));
                    }
                }
            }
        }

        if !conflicts.is_empty() {
            return Err(reject_conflicts(conflicts));
        }

        let previous = gsettings::current_icon_theme(self.settings_ref());
        let baseline_path = self.state_dir.join("baseline.json");
        let baseline: Value = if baseline_path.exists() {
            let raw = fs::read_to_string(&baseline_path).map_err(|e| {
                ProtocolError::new("RECOVERY_REQUIRED", format!("baseline.json unreadable: {e}"))
            })?;
            serde_json::from_str(&raw).map_err(|e| {
                ProtocolError::new("RECOVERY_REQUIRED", format!("baseline.json invalid: {e}"))
            })?
        } else {
            json!({
                "icon_theme": previous.clone().unwrap_or_else(|| self.base_theme.clone()),
            })
        };

        let restore_theme = old
            .get("base_theme")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                baseline
                    .get("icon_theme")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.base_theme)
                    .to_string()
            });

        let manifest_path = self.state_dir.join("manifest.json");
        let manifest_bytes = self.revert_manifest_bytes();
        let pending = self.state_dir.join("settings-pending.json");
        let change_theme =
            self.config.settings.is_some() && previous.as_deref() == Some(self.theme_name.as_str());

        if change_theme {
            let manifest_before_sha = read_bytes_if_exists(&manifest_path)?
                .map(|b| Value::String(sha_hex(&b)))
                .unwrap_or(Value::Null);
            let pending_doc = json!({
                "stage": "revert_prepared",
                "previous_theme": previous,
                "restore_theme": restore_theme,
                "manifest_before_sha": manifest_before_sha,
                "manifest_after_sha": sha_hex(&manifest_bytes),
            });
            let pending_bytes = serde_json::to_vec(&pending_doc).map_err(|e| {
                ProtocolError::new("INTERNAL_ERROR", format!("Serialize pending: {e}"))
            })?;
            atomic_write(&pending, &pending_bytes, 0o600)?;
        }

        let removed_managed_files = changes.len();
        let commit_res: Result<()> = (|| {
            if change_theme {
                let settings = self.settings_ref().expect("checked is_some");
                gsettings::set_icon_theme_on(settings, &restore_theme)?;
            }
            self.store.commit_with_last(
                changes.into_vec(),
                Some((manifest_path.clone(), manifest_bytes)),
                &expected_before,
            )?;
            Ok(())
        })();

        if let Err(err) = commit_res {
            if change_theme && !self.store.journal_path.exists() {
                let _ = gsettings::finish_pending_theme(
                    self.settings_ref(),
                    &pending,
                    &manifest_path,
                );
            }
            return Err(err);
        }

        if change_theme {
            gsettings::finish_pending_theme(self.settings_ref(), &pending, &manifest_path)?;
        }

        let restored = gsettings::current_icon_theme(self.settings_ref()).unwrap_or(restore_theme);
        Ok(json!({
            "ok": true,
            "reverted": true,
            "restored_theme": restored,
            "removed_managed_files": removed_managed_files,
        }))
    }

    pub fn revert_manifest_bytes(&self) -> Vec<u8> {
        let new = json!({
            "version": MANIFEST_VERSION,
            "base_theme": self.base_theme,
            "restored": true,
            "items": {},
            "desktop_overrides": {},
        });
        serde_json::to_vec_pretty(&new).expect("revert manifest serialization never fails")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::cache_binary;
    use image::{ImageBuffer, Rgba, RgbaImage};
    use std::sync::Mutex;

    struct MockSettings {
        theme: Mutex<String>,
    }

    impl MockSettings {
        fn new(initial: &str) -> Self {
            Self {
                theme: Mutex::new(initial.to_string()),
            }
        }
    }

    impl ThemeSettings for MockSettings {
        fn get_string(&self, key: &str) -> Result<String> {
            match key {
                "icon-theme" => Ok(self.theme.lock().unwrap().clone()),
                _ => Ok(String::new()),
            }
        }

        fn set_string(&self, key: &str, value: &str) -> Result<bool> {
            if key == "icon-theme" {
                *self.theme.lock().unwrap() = value.to_string();
            }
            Ok(true)
        }

        fn describe(&self) -> &'static str {
            "MockSettings"
        }
    }

    struct TempSandbox {
        root: PathBuf,
        home: PathBuf,
        theme_dir: PathBuf,
        state_dir: PathBuf,
        apps_dir: PathBuf,
        sys_apps_dir: PathBuf,
        icons_root: PathBuf,
    }

    impl TempSandbox {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "icon-norm-engine-{label}-{}-{nanos}",
                std::process::id()
            ));
            let home = root.join("home");
            let share = root.join("system/share");
            let icons_root = share.join("icons");
            let base = icons_root.join("FixtureBase");
            let apps_dir = home.join(".local/share/applications");
            let sys_apps_dir = share.join("applications");
            let state_dir = home.join(".local/state/icon-normalizer");
            let theme_dir = home.join(".local/share/icons/DockNormalized");

            fs::create_dir_all(base.join("256x256/apps")).unwrap();
            fs::create_dir_all(&apps_dir).unwrap();
            fs::create_dir_all(&sys_apps_dir).unwrap();
            fs::create_dir_all(&state_dir).unwrap();
            fs::write(
                base.join("index.theme"),
                "[Icon Theme]\nName=FixtureBase\nComment=fixture\nDirectories=256x256/apps\n\n[256x256/apps]\nSize=256\nType=Fixed\nContext=Applications\n",
            )
            .unwrap();

            Self {
                root,
                home,
                theme_dir,
                state_dir,
                apps_dir,
                sys_apps_dir,
                icons_root,
            }
        }

        fn make_rect_png(&self, path: &Path, extent: u32, color: [u8; 4]) {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            let mut img: RgbaImage = ImageBuffer::new(256, 256);
            let off = (256 - extent) / 2;
            for y in off..off + extent {
                for x in off..off + extent {
                    img.put_pixel(x, y, Rgba(color));
                }
            }
            img.save(path).unwrap();
        }

        fn make_desktop(&self, path: &Path, name: &str, icon: &str) {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(
                path,
                format!(
                    "[Desktop Entry]\nType=Application\nName={name}\nIcon={icon}\nExec=/usr/bin/true\n\n[Desktop Action Extra]\nIcon=action-untouched\nExec=/usr/bin/true\n"
                ),
            )
            .unwrap();
        }

        fn build_engine(
            &self,
            user_rules: Map<String, Value>,
            settings: Option<Arc<dyn ThemeSettings + Send + Sync>>,
        ) -> Engine {
            let policy = Policy {
                base_theme: "FixtureBase".to_string(),
                ..Default::default()
            };
            Engine::new(EngineConfig {
                home: self.home.clone(),
                theme_dir: self.theme_dir.clone(),
                theme_name: "DockNormalized".to_string(),
                state_dir: self.state_dir.clone(),
                user_applications: self.apps_dir.clone(),
                desktop: "GNOME".to_string(),
                policy,
                overrides: Map::new(),
                user_rules,
                application_dirs: Some(vec![
                    self.apps_dir.to_string_lossy().into_owned(),
                    self.sys_apps_dir.to_string_lossy().into_owned(),
                ]),
                icon_search_path: Some(vec![
                    self.home.join(".local/share/icons").to_string_lossy().into_owned(),
                    self.icons_root.to_string_lossy().into_owned(),
                ]),
                settings,
                max_workers: 2,
                previous_source_theme: None,
            })
            .unwrap()
        }
    }

    impl Drop for TempSandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn reject_same_source_and_generated_theme() {
        let sb = TempSandbox::new("same-theme");
        let policy = Policy {
            base_theme: "DockNormalized".to_string(),
            ..Default::default()
        };
        let err = Engine::new(EngineConfig {
            home: sb.home.clone(),
            theme_dir: sb.theme_dir.clone(),
            theme_name: "DockNormalized".to_string(),
            state_dir: sb.state_dir.clone(),
            user_applications: sb.apps_dir.clone(),
            desktop: "GNOME".to_string(),
            policy,
            overrides: Map::new(),
            user_rules: Map::new(),
            application_dirs: None,
            icon_search_path: None,
            settings: None,
            max_workers: default_max_workers(true),
            previous_source_theme: None,
        })
        .err()
        .expect("should reject identical source and generated theme");
        assert_eq!(err.code, "INVALID_CONFIG");
        assert_eq!(default_max_workers(true), 2);
    }

    #[test]
    fn sandbox_inspect_sync_skip_override_and_revert() {
        let sb = TempSandbox::new("e2e");
        let base_apps = sb.icons_root.join("FixtureBase/256x256/apps");
        sb.make_rect_png(&base_apps.join("small_app.png"), 128, [220, 40, 40, 255]);
        sb.make_rect_png(&base_apps.join("skipped_app.png"), 128, [40, 200, 40, 255]);

        let abs_icon = sb.root.join("vendor/custom_abs.png");
        sb.make_rect_png(&abs_icon, 128, [40, 80, 220, 255]);
        let abs_icon_str = abs_icon.to_string_lossy().into_owned();

        sb.make_desktop(&sb.sys_apps_dir.join("small.desktop"), "SmallApp", "small_app");
        sb.make_desktop(&sb.sys_apps_dir.join("skipped.desktop"), "SkippedApp", "skipped_app");
        sb.make_desktop(&sb.sys_apps_dir.join("abs.desktop"), "AbsApp", &abs_icon_str);

        let mut rules = Map::new();
        rules.insert(sha_hex(b"skipped_app"), json!({"skip": true}));

        let settings = Arc::new(MockSettings::new("FixtureBase"));
        let engine = sb.build_engine(rules, Some(settings.clone()));

        // 1. Inspect (dry-run)
        let inspected = engine.inspect().unwrap();
        assert_eq!(inspected.payload["ok"], true);
        assert_eq!(inspected.payload["summary"]["candidate_icons"], 3);
        assert_eq!(inspected.payload["summary"]["actions"]["enlarge"], 2);
        assert_eq!(inspected.payload["summary"]["actions"]["skipped"], 1);
        assert_eq!(inspected.payload["summary"]["managed_desktop_overrides"], 1);
        assert!(!sb.theme_dir.exists());

        if cache_binary().is_none() {
            // Without gtk-update-icon-cache, verify whitelist guard on state_changes and return.
            let bad = vec![(sb.state_dir.join("unlisted.json"), b"{}".to_vec())];
            let err = engine.sync(true, false, Some(bad), None).unwrap_err();
            assert_eq!(err.code, "INVALID_CONFIG");
            return;
        }

        // 2. Sync (apply + activate)
        let synced = engine.sync(true, true, None, None).unwrap();
        assert_eq!(synced["applied"], true);
        assert_eq!(synced["theme_activation"], "applied");
        assert_eq!(synced["summary"]["theme_active"], true);
        assert_eq!(synced["summary"]["cache_valid"], true);
        assert!(sb.theme_dir.join(MARKER_FILE).is_file());
        assert!(sb.theme_dir.join("index.theme").is_file());
        assert!(sb.theme_dir.join("256x256/apps/small_app.png").is_file());
        assert!(!sb.theme_dir.join("256x256/apps/skipped_app.png").exists());
        assert!(sb.state_dir.join("baseline.json").is_file());
        assert!(sb.state_dir.join("manifest.json").is_file());
        assert!(sb.state_dir.join("last-run.json").is_file());
        assert!(sb.state_dir.join("last-run-apps.json").is_file());

        // Desktop override created in user_applications pointing to versioned 256px PNG
        let override_desktop = sb.apps_dir.join("abs.desktop");
        assert!(override_desktop.is_file());
        let parsed = desktop::read_desktop_section(&fs::read(&override_desktop).unwrap()).unwrap();
        let icon_val = parsed.get("Icon").unwrap();
        assert!(icon_val.contains("docknormalized-"));
        assert!(Path::new(icon_val).is_file());

        // 3. Re-inspect is idempotent and sees original absolute icon via entry_transform
        let second = engine.inspect().unwrap();
        assert_eq!(second.changes.len(), 0);
        assert_eq!(second.payload["summary"]["managed_icons"], 2);
        assert_eq!(second.payload["summary"]["managed_desktop_overrides"], 1);

        // 4. Revert restores theme and cleans managed files + desktop override
        let reverted = engine.revert().unwrap();
        assert_eq!(reverted["reverted"], true);
        assert_eq!(reverted["restored_theme"], "FixtureBase");
        assert!(!override_desktop.exists());
        assert!(!sb.theme_dir.join("256x256/apps/small_app.png").exists());
        let manifest_after: Value =
            serde_json::from_str(&fs::read_to_string(sb.state_dir.join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest_after["restored"], true);
        assert_eq!(manifest_after["items"], json!({}));
    }
}
