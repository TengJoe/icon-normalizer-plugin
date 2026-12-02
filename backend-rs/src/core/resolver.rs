//! Pure Rust XDG icon theme resolution and raster/SVG artwork loading.
//!
//! Replaces the Python Gtk-3.0 / GdkPixbuf gateway with pure XDG directory
//! lookup (matching `extension/lib/engine/resolver.js`) plus `image` and
//! `resvg` decoding.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use flate2::read::GzDecoder;
use image::{ImageReader, RgbaImage};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{fontdb, Options, Tree};
use serde::{Deserialize, Serialize};

use crate::core::analyzer::py_round;
use crate::errors::{ProtocolError, Result};
use crate::xdg::THEME_NAME;

const CONTEXTS: [&str; 7] = [
    "apps",
    "mimetypes",
    "status",
    "categories",
    "devices",
    "actions",
    "places",
];

const SIZES: [&str; 13] = [
    "256x256",
    "256x256@2",
    "scalable",
    "512x512",
    "512x512@2",
    "128x128@2",
    "128x128",
    "96x96",
    "64x64",
    "48x48",
    "32x32",
    "24x24",
    "16x16",
];

const EXTENSIONS: [&str; 3] = [".png", ".svg", ".svgz"];
const PIXMAP_EXTENSIONS: [&str; 3] = [".png", ".svg", ".xpm"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMeta {
    pub kind: String,
    pub native_px: Option<[u32; 2]>,
    pub rasterized_px: Option<[u32; 2]>,
}

static SYSTEM_FONTDB: OnceLock<Arc<fontdb::Database>> = OnceLock::new();

fn shared_system_fontdb() -> Arc<fontdb::Database> {
    SYSTEM_FONTDB
        .get_or_init(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone()
}

fn empty_fontdb() -> Arc<fontdb::Database> {
    static EMPTY: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    EMPTY
        .get_or_init(|| Arc::new(fontdb::Database::new()))
        .clone()
}

fn standard_dirs_for_size(size: u32) -> Vec<String> {
    let mut dirs = Vec::new();
    let preferred = format!("{size}x{size}");
    let preferred_2x = format!("{size}x{size}@2");
    if size != 256 {
        for ctx in CONTEXTS {
            dirs.push(format!("{preferred}/{ctx}"));
        }
        for ctx in CONTEXTS {
            dirs.push(format!("{preferred_2x}/{ctx}"));
        }
        for ctx in CONTEXTS {
            dirs.push(format!("scalable/{ctx}"));
        }
    }
    for ctx in CONTEXTS {
        for sz in SIZES {
            let candidate = format!("{sz}/{ctx}");
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    dirs
}

/// Icon theme search roots in freedesktop precedence order.
pub fn icon_search_roots(home: Option<&Path>) -> Vec<PathBuf> {
    let default_home = crate::xdg::home_dir();
    let home_path = home.unwrap_or(&default_home);
    let mut candidates = Vec::new();
    candidates.push(home_path.join(".icons"));
    if home.is_none()
        && let Some(xdg_data) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty())
    {
        candidates.push(PathBuf::from(xdg_data).join("icons"));
    }
    candidates.push(home_path.join(".local/share/icons"));
    let sys_dirs = env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share/:/usr/share/".into());
    for dir in sys_dirs.split(':').filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(dir).join("icons"));
    }
    candidates.push(PathBuf::from("/usr/share/icons"));
    candidates.push(PathBuf::from("/usr/local/share/icons"));
    candidates.push(PathBuf::from("/var/lib/flatpak/exports/share/icons"));
    candidates.push(home_path.join(".local/share/flatpak/exports/share/icons"));

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in candidates {
        if seen.insert(c.clone()) {
            out.push(c);
        }
    }
    out
}

pub fn is_source_theme_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != THEME_NAME
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, Default)]
pub struct ThemeIndex {
    pub inherits: Vec<String>,
    pub directories: Vec<String>,
}

pub fn parse_theme_index(index_path: &Path) -> ThemeIndex {
    let Ok(text) = fs::read_to_string(index_path) else {
        return ThemeIndex::default();
    };
    let mut inherits = Vec::new();
    let mut directories = Vec::new();
    let mut in_main = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_main = line == "[Icon Theme]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let value = v.trim();
        if key == "Inherits" {
            inherits = value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
        } else if key == "Directories" || key == "ScaledDirectories" {
            directories.extend(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
            );
        }
    }
    ThemeIndex {
        inherits,
        directories,
    }
}

fn safe_relative_dir(dir: &str) -> bool {
    !dir.is_empty()
        && !dir.starts_with('/')
        && dir
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

#[derive(Debug, Clone)]
struct ThemeEntry {
    theme_dir: PathBuf,
    declared_dirs: Vec<String>,
}

fn collect_theme_entries(base_theme: &str, search_roots: &[PathBuf]) -> Vec<ThemeEntry> {
    fn add_theme(
        theme: &str,
        search_roots: &[PathBuf],
        seen: &mut HashSet<String>,
        entries: &mut Vec<ThemeEntry>,
    ) {
        if !is_source_theme_name(theme) || !seen.insert(theme.to_string()) {
            return;
        }
        let mut inherited: Vec<String> = Vec::new();
        let mut seen_inherited = HashSet::new();
        for root in search_roots {
            let theme_dir = root.join(theme);
            if !theme_dir.is_dir() {
                continue;
            }
            let idx = parse_theme_index(&theme_dir.join("index.theme"));
            let mut declared = Vec::new();
            let mut seen_dirs = HashSet::new();
            for dir in idx.directories {
                if safe_relative_dir(&dir) && seen_dirs.insert(dir.clone()) {
                    declared.push(dir);
                }
            }
            entries.push(ThemeEntry {
                theme_dir,
                declared_dirs: declared,
            });
            for parent in idx.inherits {
                if seen_inherited.insert(parent.clone()) {
                    inherited.push(parent);
                }
            }
        }
        for parent in inherited {
            add_theme(&parent, search_roots, seen, entries);
        }
    }

    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    add_theme(base_theme, search_roots, &mut seen, &mut entries);
    add_theme("hicolor", search_roots, &mut seen, &mut entries);
    entries
}

fn find_icon_in_dir(theme_dir: &Path, dirs: &[String], name: &str) -> Option<PathBuf> {
    for dir in dirs {
        let base = theme_dir.join(dir);
        if !base.is_dir() {
            continue;
        }
        for ext in EXTENSIONS {
            let candidate = base.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn ordered_dirs_for_entry(entry: &ThemeEntry, size: u32) -> Vec<String> {
    let std_dirs = standard_dirs_for_size(size);
    let mut seen: HashSet<String> = std_dirs.iter().cloned().collect();
    let mut out = Vec::with_capacity(std_dirs.len() + entry.declared_dirs.len());
    if size != 256 {
        let prefix = format!("{size}x{size}");
        for d in &entry.declared_dirs {
            if (d.starts_with(&prefix) || d.starts_with("scalable")) && seen.insert(d.clone()) {
                out.push(d.clone());
            }
        }
    }
    out.extend(std_dirs);
    for d in &entry.declared_dirs {
        if seen.insert(d.clone()) {
            out.push(d.clone());
        }
    }
    out
}

fn find_theme_icon(
    name: &str,
    size: u32,
    search_roots: &[PathBuf],
    entries: &[ThemeEntry],
    include_pixmaps: bool,
) -> Option<PathBuf> {
    for entry in entries {
        let dirs = ordered_dirs_for_entry(entry, size);
        if let Some(hit) = find_icon_in_dir(&entry.theme_dir, &dirs, name) {
            return Some(hit);
        }
    }
    for root in search_roots {
        for ext in EXTENSIONS {
            let candidate = root.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if include_pixmaps {
        let pixmaps = Path::new("/usr/share/pixmaps");
        for ext in PIXMAP_EXTENSIONS {
            let candidate = pixmaps.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[derive(Debug)]
pub struct IconResolver {
    pub base_theme: String,
    roots: Vec<PathBuf>,
    entries: Vec<ThemeEntry>,
    include_pixmaps: bool,
    cache: Mutex<HashMap<(String, u32), PathBuf>>,
}

impl IconResolver {
    pub fn new(base_theme: impl Into<String>, search_path: Option<&[String]>) -> Self {
        let base_theme = base_theme.into();
        let (roots, include_pixmaps) = match search_path {
            Some(paths) if !paths.is_empty() => (paths.iter().map(PathBuf::from).collect(), false),
            _ => (icon_search_roots(None), true),
        };
        let entries = collect_theme_entries(&base_theme, &roots);
        Self {
            base_theme,
            roots,
            entries,
            include_pixmaps,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn lookup(&self, icon: &str, size: u32) -> Result<PathBuf> {
        let key = (icon.to_string(), size);
        if let Ok(guard) = self.cache.lock()
            && let Some(hit) = guard.get(&key)
        {
            return Ok(hit.clone());
        }
        let hit = find_theme_icon(icon, size, &self.roots, &self.entries, self.include_pixmaps)
            .ok_or_else(|| {
                ProtocolError::new("SOURCE_UNAVAILABLE", format!("No icon for {icon}"))
            })?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(key, hit.clone());
        }
        Ok(hit)
    }

    pub fn search_paths(&self) -> Vec<String> {
        self.roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }
}

fn is_inside(path: &Path, dir: &Path) -> bool {
    let parent = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let child = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    child == parent || child.starts_with(&parent)
}

/// Resolve an icon reference to a concrete source file outside `forbidden_dir`.
pub fn resolve_source(
    icon: &str,
    resolver: Option<&IconResolver>,
    size: u32,
    forbidden_dir: Option<&Path>,
) -> Result<PathBuf> {
    let path = if Path::new(icon).is_absolute() {
        PathBuf::from(icon)
    } else {
        let res = resolver.ok_or_else(|| {
            ProtocolError::new(
                "SOURCE_UNAVAILABLE",
                format!("No resolver for theme icon {icon}"),
            )
        })?;
        res.lookup(icon, size)?
    };
    if !path.is_file() {
        return Err(ProtocolError::new(
            "SOURCE_UNAVAILABLE",
            format!("No icon file at {}", path.display()),
        ));
    }
    if let Some(forbidden) = forbidden_dir
        && is_inside(&path, forbidden)
    {
        return Err(ProtocolError::new(
            "OWNERSHIP_CONFLICT",
            format!("Generated icon cannot be a source: {}", path.display()),
        ));
    }
    Ok(path)
}

/// Resolve the size-specific original artwork for preview slots.
pub fn lookup_size_specific(
    icon_name: &str,
    size: u32,
    base_theme: &str,
    search_path: Option<&[String]>,
    exclude_dir: Option<&Path>,
) -> Option<PathBuf> {
    let resolver = IconResolver::new(base_theme, search_path);
    let hit = resolver.lookup(icon_name, size).ok()?;
    if let Some(excl) = exclude_dir
        && is_inside(&hit, excl)
    {
        return None;
    }
    Some(hit)
}

fn contains_svg_text_tag(bytes: &[u8]) -> bool {
    bytes
        .windows(5)
        .any(|w| w.eq_ignore_ascii_case(b"<text"))
        || bytes
            .windows(6)
            .any(|w| w.eq_ignore_ascii_case(b"<tspan"))
}

fn unpremultiply_pixmap(pixmap: &Pixmap) -> RgbaImage {
    let w = pixmap.width();
    let h = pixmap.height();
    let src = pixmap.data();
    let mut dst = vec![0_u8; src.len()];
    for (s, d) in src.as_chunks::<4>().0.iter().zip(dst.as_chunks_mut::<4>().0.iter_mut()) {
        let a = s[3];
        if a == 0 {
            continue;
        }
        if a == 255 {
            d.copy_from_slice(s);
            continue;
        }
        let a32 = a as u32;
        let half = a32 / 2;
        d[0] = ((s[0] as u32 * 255 + half) / a32).min(255) as u8;
        d[1] = ((s[1] as u32 * 255 + half) / a32).min(255) as u8;
        d[2] = ((s[2] as u32 * 255 + half) / a32).min(255) as u8;
        d[3] = a;
    }
    RgbaImage::from_raw(w, h, dst).expect("pixmap dimensions match buffer length")
}

/// Load raster or SVG/SVGZ artwork into a straight-RGBA `RgbaImage`.
pub fn load_image(path: &Path, vector_size: u32) -> Result<(RgbaImage, SourceMeta)> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if ext == "svg" || ext == "svgz" {
        let raw = fs::read(path).map_err(|e| {
            ProtocolError::new("IO_ERROR", format!("Failed to read SVG {}: {e}", path.display()))
        })?;
        let svg_bytes = if ext == "svgz" || raw.starts_with(&[0x1f, 0x8b]) {
            let mut dec = GzDecoder::new(&raw[..]);
            let mut out = Vec::new();
            dec.read_to_end(&mut out).map_err(|e| {
                ProtocolError::new(
                    "IO_ERROR",
                    format!("Failed to decompress SVGZ {}: {e}", path.display()),
                )
            })?;
            out
        } else {
            raw
        };
        let opt = Options {
            resources_dir: path.parent().map(Path::to_path_buf),
            fontdb: if contains_svg_text_tag(&svg_bytes) {
                shared_system_fontdb()
            } else {
                empty_fontdb()
            },
            ..Default::default()
        };
        let tree = Tree::from_data(&svg_bytes, &opt).map_err(|e| {
            ProtocolError::new(
                "IO_ERROR",
                format!("Failed to parse SVG {}: {e}", path.display()),
            )
        })?;
        let svg_w = tree.size().width().max(1.0) as f64;
        let svg_h = tree.size().height().max(1.0) as f64;
        let box_px = vector_size.max(1) as f64;
        let scale = (box_px / svg_w).min(box_px / svg_h);
        let pw = py_round(svg_w * scale).max(1) as u32;
        let ph = py_round(svg_h * scale).max(1) as u32;
        let mut pixmap = Pixmap::new(pw, ph).ok_or_else(|| {
            ProtocolError::new("IO_ERROR", format!("Invalid SVG pixmap size {pw}x{ph}"))
        })?;
        let transform = Transform::from_scale(
            pw as f32 / tree.size().width().max(1e-6),
            ph as f32 / tree.size().height().max(1e-6),
        );
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        let image = unpremultiply_pixmap(&pixmap);
        return Ok((
            image,
            SourceMeta {
                kind: "vector".to_string(),
                native_px: None,
                rasterized_px: Some([pw, ph]),
            },
        ));
    }

    let reader = ImageReader::open(path).map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!("Failed to open image {}: {e}", path.display()),
        )
    })?;
    let guessed = reader.with_guessed_format().map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!("Failed to detect format {}: {e}", path.display()),
        )
    })?;
    let decoded = guessed.decode().map_err(|e| {
        ProtocolError::new(
            "IO_ERROR",
            format!("Failed to decode image {}: {e}", path.display()),
        )
    })?;
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok((
        rgba,
        SourceMeta {
            kind: "raster".to_string(),
            native_px: Some([w, h]),
            rasterized_px: None,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("icon-norm-resolver-{label}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_theme_inheritance_and_forbids_overlay() {
        let root = temp_dir("inherit");
        let base = root.join("Yaru/256x256/apps");
        let parent = root.join("hicolor/scalable/apps");
        let overlay = root.join("DockNormalized/256x256/apps");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&parent).unwrap();
        fs::create_dir_all(&overlay).unwrap();
        fs::write(
            root.join("Yaru/index.theme"),
            "[Icon Theme]\nName=Yaru\nInherits=hicolor\nDirectories=256x256/apps\n",
        )
        .unwrap();
        let img = ImageBuffer::from_pixel(16, 16, Rgba([255_u8, 0, 0, 255]));
        img.save(base.join("alpha.png")).unwrap();
        fs::write(
            parent.join("beta.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="#00ff00"/></svg>"##,
        )
        .unwrap();
        let overlay_icon = overlay.join("gamma.png");
        img.save(&overlay_icon).unwrap();

        let search = vec![root.to_string_lossy().into_owned()];
        let resolver = IconResolver::new("Yaru", Some(&search));
        assert_eq!(
            resolve_source("alpha", Some(&resolver), 256, Some(&root.join("DockNormalized"))).unwrap(),
            base.join("alpha.png")
        );
        assert_eq!(
            resolve_source("beta", Some(&resolver), 256, Some(&root.join("DockNormalized"))).unwrap(),
            parent.join("beta.svg")
        );
        let err = resolve_source(
            overlay_icon.to_str().unwrap(),
            Some(&resolver),
            256,
            Some(&root.join("DockNormalized")),
        )
        .unwrap_err();
        assert_eq!(err.code, "OWNERSHIP_CONFLICT");

        let (svg_img, meta) = load_image(&parent.join("beta.svg"), 128).unwrap();
        assert_eq!(svg_img.dimensions(), (128, 128));
        assert_eq!(meta.kind, "vector");
        assert_eq!(meta.rasterized_px, Some([128, 128]));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn source_theme_name_rejects_overlay_and_traversal() {
        assert!(is_source_theme_name("Yaru-blue-dark"));
        assert!(!is_source_theme_name("DockNormalized"));
        assert!(!is_source_theme_name("../foo"));
        assert!(!is_source_theme_name(""));
    }
}
