//! Preview generation: reuses the exact core rendering pipeline used by apply.
//!
//! Never writes the production theme/desktop/baseline/manifest/last-run/GSettings.
//! The cache lives only in the dedicated preview root with an LRU budget.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use base64::Engine as _;
use image::{ImageReader, RgbaImage};
use serde_json::{json, Map, Value};

use crate::config_store::{load_overrides, read_json_file, ConfigStore};
use crate::core::analyzer::{analyze, plan};
use crate::core::classification::{classify_source, lookup_rule};
use crate::core::renderer::{encode_png, fit_original, normalize};
use crate::core::resolver::{load_image, lookup_size_specific};
use crate::errors::{ProtocolError, Result};
use crate::policy::{canonical_json, sha_hex, validate_policy_values, Policy};
use crate::protocol::PreviewArgs;
use crate::version::CORE_VERSION;
use crate::xdg::RuntimePaths;

pub const CACHE_BUDGET: u64 = 32 * 1024 * 1024;
pub const MAX_PNG: usize = 2 * 1024 * 1024;

static PREVIEW_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[inline]
fn round4(x: f64) -> f64 {
    (x * 10000.0).round() / 10000.0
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

pub fn cache_key(
    source_sha: &str,
    policy: &Value,
    size: u32,
    cls: Option<&str>,
    skipped: bool,
) -> String {
    let basis = json!({
        "sha": source_sha,
        "policy": policy,
        "size": size,
        "class": cls,
        "skipped": skipped,
        "core": CORE_VERSION,
    });
    sha_hex(canonical_json(&basis).as_bytes())
}

pub fn lru_trim(root: &Path, budget: u64) -> Result<()> {
    let entries = match fs::read_dir(root) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(ProtocolError::new(
                "IO_ERROR",
                format!("read preview cache dir {}: {e}", root.display()),
            ))
        }
    };

    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            ProtocolError::new("IO_ERROR", format!("read preview cache entry: {e}"))
        })?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("png") {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(ProtocolError::new(
                    "IO_ERROR",
                    format!("stat preview cache {}: {e}", path.display()),
                ))
            }
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((mtime, meta.len(), path));
    }

    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    let mut total: u64 = files.iter().map(|(_, sz, _)| *sz).sum();
    for (_, sz, path) in files {
        if total <= budget {
            break;
        }
        total = total.saturating_sub(sz);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(ProtocolError::new(
                    "IO_ERROR",
                    format!("unlink preview cache {}: {e}", path.display()),
                ))
            }
        }
    }
    Ok(())
}

pub fn png_base64(image: &RgbaImage) -> Result<String> {
    let data = encode_png(image)?;
    if data.len() > MAX_PNG {
        return Err(ProtocolError::new(
            "IO_ERROR",
            "preview PNG exceeds 2 MiB envelope",
        ));
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(&data))
}

fn load_png(path: &Path) -> Result<RgbaImage> {
    let reader = ImageReader::open(path).map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!("Failed to open cached PNG {}: {e}", path.display()),
        )
    })?;
    let guessed = reader.with_guessed_format().map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!("Failed to detect cached PNG {}: {e}", path.display()),
        )
    })?;
    let decoded = guessed.decode().map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!("Failed to decode cached PNG {}: {e}", path.display()),
        )
    })?;
    Ok(decoded.to_rgba8())
}

struct TempPreviewGuard {
    path: Option<PathBuf>,
}

impl Drop for TempPreviewGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            let _ = fs::remove_file(p);
        }
    }
}

fn write_preview_png_atomic(cache_file: &Path, data: &[u8]) -> Result<()> {
    let parent = cache_file
        .parent()
        .ok_or_else(|| ProtocolError::new("IO_ERROR", "preview cache path has no parent"))?;
    let file_name = cache_file
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("preview.png");
    let pid = std::process::id();

    let (mut file, tmp_path) = loop {
        let seq = PREVIEW_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}-{pid}-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (f, candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(ProtocolError::new(
                    "IO_ERROR",
                    format!("create temp preview {}: {e}", candidate.display()),
                ))
            }
        }
    };

    let mut guard = TempPreviewGuard {
        path: Some(tmp_path.clone()),
    };

    file.write_all(data).map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!("write temp preview {}: {e}", tmp_path.display()),
        )
    })?;
    file.flush().map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!("flush temp preview {}: {e}", tmp_path.display()),
        )
    })?;
    drop(file);

    fs::rename(&tmp_path, cache_file).map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!(
                "rename {} -> {}: {e}",
                tmp_path.display(),
                cache_file.display()
            ),
        )
    })?;
    guard.path = None;
    Ok(())
}

/// The actual resolved artwork for this size from the ORIGINAL theme, never our overlay.
fn slot_original(
    icon_name: &str,
    size: u32,
    base_theme: &str,
    source_path: Option<&str>,
    paths: &RuntimePaths,
    search_path: Option<&[String]>,
) -> RgbaImage {
    let theme = if base_theme.is_empty() {
        "hicolor"
    } else {
        base_theme
    };
    if !icon_name.is_empty()
        && !icon_name.starts_with('/')
        && let Some(hit) =
            lookup_size_specific(icon_name, size, theme, search_path, Some(&paths.theme_dir))
        && let Ok((img, _)) = load_image(&hit, size)
    {
        return fit_original(&img, size);
    }
    if let Some(sp) = source_path
        && let Ok((img, _)) = load_image(Path::new(sp), size)
    {
        return fit_original(&img, size);
    }
    RgbaImage::new(size, size)
}

pub fn preview(
    args: &PreviewArgs,
    paths: &RuntimePaths,
    store: &ConfigStore,
    policy: &Policy,
    revision: &str,
    search_path: Option<&[String]>,
) -> Result<Value> {
    let effective_target = args.draft.target.unwrap_or(policy.target);
    let effective_deadband = args.draft.deadband.unwrap_or(policy.deadband);
    let effective_inner = args.draft.inner.unwrap_or(policy.inner);
    if let Err(msg) = validate_policy_values(effective_target, effective_deadband, effective_inner) {
        return Err(ProtocolError::new("INVALID_CONFIG", msg));
    }

    let effective = json!({
        "target": effective_target,
        "deadband": effective_deadband,
        "inner": effective_inner,
        "sizes": policy.sizes,
        "base_theme": policy.base_theme,
    });

    // Identity comes from the last valid scan; arbitrary paths are rejected by design.
    let scan = read_json_file(&paths.last_scan_path());
    let group = scan
        .as_ref()
        .and_then(|s| s.get("groups"))
        .and_then(Value::as_array)
        .and_then(|groups| {
            groups.iter().find(|candidate| {
                candidate.get("icon_id").and_then(Value::as_str) == Some(args.icon_id.as_str())
            })
        });
    let Some(group) = group else {
        let mut details = Map::new();
        details.insert("icon_id".to_string(), Value::String(args.icon_id.clone()));
        return Err(ProtocolError::new(
            "NOT_FOUND",
            "图标组不存在或尚未扫描；请先执行 scan",
        )
        .with_details(details));
    };

    if group.get("source_sha256").and_then(Value::as_str) != Some(args.source_sha256.as_str()) {
        let mut details = Map::new();
        details.insert(
            "current_source_sha256".to_string(),
            group.get("source_sha256").cloned().unwrap_or(Value::Null),
        );
        return Err(
            ProtocolError::new("STALE_SOURCE", "源素材已更新；请刷新扫描").with_details(details),
        );
    }

    let source_theme = scan
        .as_ref()
        .and_then(|s| s.get("summary"))
        .and_then(|s| s.get("source_theme"))
        .and_then(Value::as_str);
    if let Some(theme) = source_theme
        && theme != policy.base_theme
    {
        let mut details = Map::new();
        details.insert(
            "source_theme".to_string(),
            Value::String(policy.base_theme.clone()),
        );
        return Err(
            ProtocolError::new("STALE_SOURCE", "来源主题已更新；请刷新扫描")
                .with_details(details),
        );
    }

    let source_path = group.get("source_path").and_then(Value::as_str);
    let current_sha = source_path
        .and_then(|p| fs::read(p).ok())
        .map(|bytes| sha_hex(&bytes));
    if current_sha.as_deref() != Some(args.source_sha256.as_str()) {
        let mut details = Map::new();
        details.insert(
            "current_source_sha256".to_string(),
            current_sha.map(Value::String).unwrap_or(Value::Null),
        );
        return Err(
            ProtocolError::new("STALE_SOURCE", "源素材已更新或删除；请刷新扫描")
                .with_details(details),
        );
    }
    let current_sha = current_sha.expect("checked equal to args.source_sha256");
    let source_path_str = source_path.expect("checked when hashing source bytes");

    let (img, _) = load_image(Path::new(source_path_str), 1024)?;
    let st = analyze(&img)?;

    let rules_doc = store.load_rules()?;
    let empty_rules = Map::new();
    let rules = rules_doc
        .get("icons")
        .and_then(Value::as_object)
        .unwrap_or(&empty_rules);

    let icon_name = group
        .get("icon_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let rule = lookup_rule(rules, icon_name);
    let skipped = rule.is_some_and(|r| is_truthy(r.get("skip")));

    let overrides = load_overrides(&paths.libexec, &paths.state_dir);
    let (classification, _auto_class) =
        classify_source(icon_name, &current_sha, &st, &overrides, rules, None);
    let cls = classification.cls;

    let decision = plan(&st, &cls, effective_target, effective_deadband, effective_inner);
    let action = if skipped {
        "skipped"
    } else {
        decision.action.as_str()
    };

    let classification_stale = rule.is_some_and(|r| {
        let manual = match r.get("classification") {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) => s != "auto",
            _ => true,
        };
        let rule_sha = r
            .get("source_sha256")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        manual && rule_sha.is_some_and(|s| s != current_sha)
    });

    let original_img = slot_original(
        icon_name,
        args.size,
        &policy.base_theme,
        Some(source_path_str),
        paths,
        search_path,
    );

    let key = cache_key(&current_sha, &effective, args.size, Some(&cls), skipped);
    let cache_file = paths.preview_root.join(format!("{key}.png"));

    let (proposed_img, metrics) = if skipped || (action == "keep" && cls != "plate-rounded") {
        let note = if skipped {
            "skipped: vendor artwork at this size"
        } else {
            "within deadband or excluded: no candidate"
        };
        (
            original_img.clone(),
            json!({
                "source_ratio": st.source_ratio,
                "note": note,
            }),
        )
    } else {
        fs::create_dir_all(&paths.preview_root).map_err(|e| {
            ProtocolError::new(
                "IO_ERROR",
                format!("mkdir preview root {}: {e}", paths.preview_root.display()),
            )
        })?;
        let proposed = if cache_file.exists() {
            load_png(&cache_file)?
        } else {
            let (rendered, _info) = normalize(
                &img,
                &st,
                &cls,
                args.size,
                decision.target_ratio,
                effective_inner,
                None,
            );
            let png_bytes = encode_png(&rendered)?;
            write_preview_png_atomic(&cache_file, &png_bytes)?;
            lru_trim(&paths.preview_root, CACHE_BUDGET)?;
            rendered
        };
        let measured = analyze(&proposed)?.source_ratio;
        (
            proposed,
            json!({
                "source_ratio": st.source_ratio,
                "target_ratio": round4(decision.target_ratio),
                "size": args.size,
                "measured_after_ratio": round4(measured),
            }),
        )
    };

    let classification_origin = match classification.confidence.as_str() {
        "user" => "user",
        "reviewed" => "reviewed",
        _ => "automatic",
    };

    Ok(json!({
        "effective_policy": {
            "target": effective_target,
            "deadband": effective_deadband,
            "inner": effective_inner,
        },
        "saved_revision": revision,
        "icon_id": args.icon_id,
        "icon_name": group.get("icon_name").cloned().unwrap_or(Value::Null),
        "source_sha256": group.get("source_sha256").cloned().unwrap_or(Value::Null),
        "action": action,
        "skipped": skipped,
        "classification": cls,
        "classification_origin": classification_origin,
        "classification_stale": classification_stale,
        "size": args.size,
        "metrics": metrics,
        "original_png_base64": png_base64(&original_img)?,
        "proposed_png_base64": png_base64(&proposed_img)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fingerprints::hash_icon_name;
    use crate::policy::PolicyDefaults;
    use crate::protocol::Patch;
    use image::Rgba;
    use std::io::Cursor;
    use std::time::{Duration, UNIX_EPOCH};

    struct TempSandbox {
        root: PathBuf,
        paths: RuntimePaths,
        search_path: Vec<String>,
    }

    impl TempSandbox {
        fn new(label: &str) -> Self {
            static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "icon-norm-preview-{label}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            let home = root.join("home");
            let state_dir = root.join("state");
            let icons_root = root.join("share/icons");
            let theme_dir = home.join(".local/share/icons/DockNormalized");
            let user_applications = home.join(".local/share/applications");
            let preview_root = root.join("preview-cache");
            let libexec = root.join("libexec");
            fs::create_dir_all(&state_dir).unwrap();
            fs::create_dir_all(icons_root.join("FixtureBase/256x256/apps")).unwrap();
            fs::create_dir_all(&user_applications).unwrap();
            fs::create_dir_all(&libexec).unwrap();
            fs::write(
                icons_root.join("FixtureBase/index.theme"),
                "[Icon Theme]\nName=FixtureBase\nDirectories=256x256/apps\n",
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
            let search_path = vec![icons_root.to_string_lossy().into_owned()];
            Self {
                root,
                paths,
                search_path,
            }
        }

        fn write_rect_icon(&self, icon_name: &str, extent: u32) -> (PathBuf, String) {
            let path = self
                .root
                .join("share/icons/FixtureBase/256x256/apps")
                .join(format!("{icon_name}.png"));
            let mut img = RgbaImage::new(256, 256);
            let off = (256 - extent) / 2;
            for y in off..off + extent {
                for x in off..off + extent {
                    img.put_pixel(x, y, Rgba([220, 64, 64, 255]));
                }
            }
            let png = encode_png(&img).unwrap();
            fs::write(&path, &png).unwrap();
            let sha = sha_hex(&png);
            (path, sha)
        }

        fn write_scan(&self, icon_name: &str, source_path: &Path, source_sha: &str, source_theme: &str) -> String {
            let icon_id = hash_icon_name(icon_name);
            let scan = json!({
                "revision": "0".repeat(64),
                "summary": {
                    "source_theme": source_theme,
                },
                "groups": [
                    {
                        "icon_id": icon_id,
                        "icon_name": icon_name,
                        "source_path": source_path.to_string_lossy(),
                        "source_sha256": source_sha,
                    }
                ],
            });
            fs::write(
                self.paths.last_scan_path(),
                serde_json::to_vec(&scan).unwrap(),
            )
            .unwrap();
            icon_id
        }
    }

    impl Drop for TempSandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn decode_b64_png(b64: &str) -> RgbaImage {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap()
            .to_rgba8()
    }

    #[test]
    fn preview_renders_caches_and_hits_cache() {
        let sb = TempSandbox::new("cache-hit");
        let (icon_path, source_sha) = sb.write_rect_icon("fixture-small", 196);
        let icon_id = sb.write_scan("fixture-small", &icon_path, &source_sha, "FixtureBase");

        let store = ConfigStore::new(
            sb.paths.state_dir.clone(),
            Some(PolicyDefaults {
                base_theme: "FixtureBase".to_string(),
                ..PolicyDefaults::default()
            }),
        );
        let policy = store.load_policy().unwrap();
        let revision = "0".repeat(64);
        let args = PreviewArgs {
            icon_id: icon_id.clone(),
            source_sha256: source_sha.clone(),
            size: 64,
            draft: Patch::default(),
        };

        let first = preview(
            &args,
            &sb.paths,
            &store,
            &policy,
            &revision,
            Some(&sb.search_path),
        )
        .unwrap();

        assert_eq!(first["icon_id"], icon_id);
        assert_eq!(first["icon_name"], "fixture-small");
        assert_eq!(first["source_sha256"], source_sha);
        assert_eq!(first["action"], "enlarge");
        assert_eq!(first["skipped"], false);
        assert_eq!(first["classification"], "plate-rect");
        assert_eq!(first["classification_origin"], "automatic");
        assert_eq!(first["classification_stale"], false);
        assert_eq!(first["size"], 64);
        assert_eq!(first["saved_revision"], revision);
        assert!(first["metrics"]["measured_after_ratio"].as_f64().is_some());

        let orig = decode_b64_png(first["original_png_base64"].as_str().unwrap());
        let prop = decode_b64_png(first["proposed_png_base64"].as_str().unwrap());
        assert_eq!(orig.dimensions(), (64, 64));
        assert_eq!(prop.dimensions(), (64, 64));

        let cached_pngs: Vec<PathBuf> = fs::read_dir(&sb.paths.preview_root)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("png"))
            .collect();
        assert_eq!(cached_pngs.len(), 1);

        // Second call must hit the cache and return identical bytes.
        let second = preview(
            &args,
            &sb.paths,
            &store,
            &policy,
            &revision,
            Some(&sb.search_path),
        )
        .unwrap();
        assert_eq!(first["proposed_png_base64"], second["proposed_png_base64"]);
        assert_eq!(first["original_png_base64"], second["original_png_base64"]);
    }

    #[test]
    fn preview_rejects_stale_source_and_not_found() {
        let sb = TempSandbox::new("stale");
        let (icon_path, source_sha) = sb.write_rect_icon("fixture-small", 196);
        let icon_id = sb.write_scan("fixture-small", &icon_path, &source_sha, "FixtureBase");

        let store = ConfigStore::new(
            sb.paths.state_dir.clone(),
            Some(PolicyDefaults {
                base_theme: "FixtureBase".to_string(),
                ..PolicyDefaults::default()
            }),
        );
        let policy = store.load_policy().unwrap();
        let revision = "0".repeat(64);

        // Missing icon_id -> NOT_FOUND.
        let not_found_err = preview(
            &PreviewArgs {
                icon_id: "e".repeat(64),
                source_sha256: source_sha.clone(),
                size: 48,
                draft: Patch::default(),
            },
            &sb.paths,
            &store,
            &policy,
            &revision,
            Some(&sb.search_path),
        )
        .unwrap_err();
        assert_eq!(not_found_err.code, "NOT_FOUND");

        // Mismatched request source_sha256 -> STALE_SOURCE.
        let stale_req_err = preview(
            &PreviewArgs {
                icon_id: icon_id.clone(),
                source_sha256: "f".repeat(64),
                size: 48,
                draft: Patch::default(),
            },
            &sb.paths,
            &store,
            &policy,
            &revision,
            Some(&sb.search_path),
        )
        .unwrap_err();
        assert_eq!(stale_req_err.code, "STALE_SOURCE");

        // Mismatched scan summary source_theme -> STALE_SOURCE.
        let mut wrong_policy = policy.clone();
        wrong_policy.base_theme = "OtherTheme".to_string();
        let stale_theme_err = preview(
            &PreviewArgs {
                icon_id: icon_id.clone(),
                source_sha256: source_sha.clone(),
                size: 48,
                draft: Patch::default(),
            },
            &sb.paths,
            &store,
            &wrong_policy,
            &revision,
            Some(&sb.search_path),
        )
        .unwrap_err();
        assert_eq!(stale_theme_err.code, "STALE_SOURCE");

        // Source file changed on disk since scan -> STALE_SOURCE.
        let _ = sb.write_rect_icon("fixture-small", 210);
        let stale_disk_err = preview(
            &PreviewArgs {
                icon_id,
                source_sha256: source_sha,
                size: 48,
                draft: Patch::default(),
            },
            &sb.paths,
            &store,
            &policy,
            &revision,
            Some(&sb.search_path),
        )
        .unwrap_err();
        assert_eq!(stale_disk_err.code, "STALE_SOURCE");
    }

    #[test]
    fn preview_keep_and_lru_trim_and_cache_key() {
        let sb = TempSandbox::new("keep-lru");
        let (icon_path, source_sha) = sb.write_rect_icon("fixture-keep", 208);
        let icon_id = sb.write_scan("fixture-keep", &icon_path, &source_sha, "FixtureBase");

        let store = ConfigStore::new(
            sb.paths.state_dir.clone(),
            Some(PolicyDefaults {
                base_theme: "FixtureBase".to_string(),
                ..PolicyDefaults::default()
            }),
        );
        let policy = store.load_policy().unwrap();
        let res = preview(
            &PreviewArgs {
                icon_id,
                source_sha256: source_sha.clone(),
                size: 48,
                draft: Patch::default(),
            },
            &sb.paths,
            &store,
            &policy,
            &"0".repeat(64),
            Some(&sb.search_path),
        )
        .unwrap();
        assert_eq!(res["action"], "keep");
        assert!(res["metrics"]["note"].as_str().is_some());
        assert!(!sb.paths.preview_root.exists());

        // LRU trim evicts oldest PNGs until within budget.
        fs::create_dir_all(&sb.paths.preview_root).unwrap();
        let old = sb.paths.preview_root.join("old.png");
        let mid = sb.paths.preview_root.join("mid.png");
        let fresh = sb.paths.preview_root.join("fresh.png");
        for (idx, p) in [&old, &mid, &fresh].iter().enumerate() {
            fs::write(p, vec![b'x'; 100]).unwrap();
            let f = OpenOptions::new().write(true).open(p).unwrap();
            f.set_modified(UNIX_EPOCH + Duration::from_secs(1000 + idx as u64 * 10))
                .unwrap();
        }
        lru_trim(&sb.paths.preview_root, 200).unwrap();
        assert!(!old.exists());
        assert!(mid.exists());
        assert!(fresh.exists());

        let policy_val = policy.to_value();
        let k1 = cache_key(&source_sha, &policy_val, 48, Some("plate-rect"), false);
        let k2 = cache_key(&source_sha, &policy_val, 48, Some("plate-rect"), false);
        let k3 = cache_key(&source_sha, &policy_val, 64, Some("plate-rect"), false);
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
    }
}
