use crate::errors::{ProtocolError, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn sha_hex(data: Option<&[u8]>) -> Option<String> {
    data.map(crate::policy::sha_hex)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedRoot {
    pub path: PathBuf,
    pub file_mode: u32,
}

impl ProtectedRoot {
    pub fn new(path: impl Into<PathBuf>, file_mode: u32) -> Self {
        Self {
            path: path.into(),
            file_mode,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransactionError {
    pub message: String,
}

impl TransactionError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for TransactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransactionError {}

impl From<TransactionError> for ProtocolError {
    fn from(err: TransactionError) -> Self {
        ProtocolError::new("RECOVERY_REQUIRED", err.message)
    }
}

fn io_err(context: &str, err: std::io::Error) -> ProtocolError {
    ProtocolError::new("IO_ERROR", format!("{context}: {err}"))
}

fn check_not_symlink(candidate: &Path) -> Result<()> {
    match fs::symlink_metadata(candidate) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ProtocolError::new(
                    "OWNERSHIP_CONFLICT",
                    format!("Refusing to write through symlink: {}", candidate.display()),
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err(&format!("stat {}", candidate.display()), err)),
    }
}

fn absolutize_and_check_symlinks(path: &Path) -> Result<PathBuf> {
    let abs = if path.is_relative() {
        std::env::current_dir()
            .map_err(|e| io_err("current_dir", e))?
            .join(path)
    } else {
        path.to_path_buf()
    };

    // Check every lexical prefix before normalizing `..` so symlinks cannot be bypassed via `..`.
    let mut probe = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => probe.push(p.as_os_str()),
            Component::RootDir => probe.push(Component::RootDir),
            Component::CurDir => continue,
            Component::ParentDir => {
                probe.push(Component::ParentDir);
                check_not_symlink(&probe)?;
            }
            Component::Normal(part) => {
                probe.push(part);
                check_not_symlink(&probe)?;
            }
        }
    }

    // Also normalize `.` and `..` lexically so prefix checks against ProtectedRoot cannot be escaped.
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(Component::RootDir),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }

    let mut ancestor_check = PathBuf::new();
    for comp in normalized.components() {
        ancestor_check.push(comp);
        if comp != Component::RootDir {
            check_not_symlink(&ancestor_check)?;
        }
    }

    Ok(normalized)
}

fn absolutize_lexical(path: &Path) -> Result<PathBuf> {
    let abs = if path.is_relative() {
        std::env::current_dir()
            .map_err(|e| io_err("current_dir", e))?
            .join(path)
    } else {
        path.to_path_buf()
    };
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(Component::RootDir),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Ok(normalized)
}

/// Refuse to write through symlinks (target or any parent).
pub fn safe_path(path: &Path) -> Result<PathBuf> {
    absolutize_and_check_symlinks(path)
}

fn sync_directory(dir: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|e| io_err(&format!("open directory {}", dir.display()), e))?;
    file.sync_all()
        .map_err(|e| io_err(&format!("fsync directory {}", dir.display()), e))
}

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            let _ = fs::remove_file(p);
        }
    }
}

pub fn atomic_write(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let path = safe_path(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| ProtocolError::new("IO_ERROR", "target path has no parent directory"))?;
    fs::create_dir_all(parent).map_err(|e| io_err(&format!("mkdir {}", parent.display()), e))?;
    // Re-check symlinks after directory creation.
    let path = safe_path(&path)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tmp");
    let pid = std::process::id();

    let (mut file, tmp_path) = loop {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}-{pid}-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&candidate)
        {
            Ok(f) => break (f, candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(io_err(&format!("create temp {}", candidate.display()), err)),
        }
    };

    let mut guard = TempFileGuard {
        path: Some(tmp_path.clone()),
    };

    file.write_all(data)
        .map_err(|e| io_err(&format!("write temp {}", tmp_path.display()), e))?;
    file.flush()
        .map_err(|e| io_err(&format!("flush temp {}", tmp_path.display()), e))?;

    // Explicitly apply mode via fchmod so process umask cannot narrow permissions.
    let rc = unsafe { libc::fchmod(file.as_raw_fd(), mode as libc::mode_t) };
    if rc != 0 {
        return Err(io_err(
            &format!("fchmod {}", tmp_path.display()),
            std::io::Error::last_os_error(),
        ));
    }

    file.sync_all()
        .map_err(|e| io_err(&format!("fsync temp {}", tmp_path.display()), e))?;
    drop(file);

    fs::rename(&tmp_path, &path).map_err(|e| {
        io_err(
            &format!("rename {} -> {}", tmp_path.display(), path.display()),
            e,
        )
    })?;
    guard.disarm();

    sync_directory(parent)?;
    Ok(())
}

pub fn durable_unlink(path: &Path) -> Result<()> {
    let path = safe_path(path)?;
    match fs::remove_file(&path) {
        Ok(()) => {
            if let Some(parent) = path.parent() {
                sync_directory(parent)?;
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err(&format!("unlink {}", path.display()), err)),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JournalOp {
    path: String,
    before: Option<String>,
    before_sha: Option<String>,
    after_sha: Option<String>,
    #[serde(default = "default_before_mode")]
    before_mode: u32,
}

fn default_before_mode() -> u32 {
    0o644
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JournalDocument {
    ops: Vec<JournalOp>,
}

pub type FinalizeHook = Arc<dyn Fn(bool) -> Result<()> + Send + Sync>;

#[derive(Clone)]
pub struct TransactionStore {
    pub journal_path: PathBuf,
    pub roots: Vec<ProtectedRoot>,
    finalize: Option<FinalizeHook>,
}

impl fmt::Debug for TransactionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransactionStore")
            .field("journal_path", &self.journal_path)
            .field("roots", &self.roots)
            .field("has_finalize", &self.finalize.is_some())
            .finish()
    }
}

impl TransactionStore {
    pub fn new(journal_path: impl Into<PathBuf>, roots: Vec<ProtectedRoot>) -> Self {
        let normalized_roots = roots
            .into_iter()
            .map(|r| ProtectedRoot {
                path: absolutize_lexical(&r.path).unwrap_or(r.path),
                file_mode: r.file_mode,
            })
            .collect();
        Self {
            journal_path: journal_path.into(),
            roots: normalized_roots,
            finalize: None,
        }
    }

    pub fn with_finalize<F>(mut self, finalize: F) -> Self
    where
        F: Fn(bool) -> Result<()> + Send + Sync + 'static,
    {
        self.finalize = Some(Arc::new(finalize));
        self
    }

    pub fn under_root(&self, path: &Path, root: &Path) -> bool {
        path == root || path.starts_with(root)
    }

    pub fn allowed(&self, path: &Path) -> Result<PathBuf> {
        let p = safe_path(path)?;
        for root in &self.roots {
            if self.under_root(&p, &root.path) {
                return Ok(p);
            }
        }
        Err(ProtocolError::new(
            "OWNERSHIP_CONFLICT",
            format!("Unmanaged output path: {}", p.display()),
        ))
    }

    pub fn mode_for(&self, path: &Path) -> u32 {
        let p = absolutize_lexical(path).unwrap_or_else(|_| path.to_path_buf());
        for root in &self.roots {
            if self.under_root(&p, &root.path) {
                return root.file_mode;
            }
        }
        0o644
    }

    fn read_optional_bytes(path: &Path) -> Result<Option<(Vec<u8>, u32)>> {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(ProtocolError::new(
                        "OWNERSHIP_CONFLICT",
                        format!("Refusing to read through symlink: {}", path.display()),
                    ));
                }
                let mode = meta.permissions().mode() & 0o7777;
                let bytes = fs::read(path)
                    .map_err(|e| io_err(&format!("read {}", path.display()), e))?;
                Ok(Some((bytes, mode)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(io_err(&format!("stat {}", path.display()), err)),
        }
    }

    fn verify_expected(&self, expected: &BTreeMap<PathBuf, Option<String>>) -> Result<()> {
        let mut conflicts: BTreeMap<String, Value> = BTreeMap::new();
        for (path, digest) in expected {
            let p = self.allowed(path)?;
            let current = Self::read_optional_bytes(&p)?.map(|(bytes, _)| bytes);
            let actual_sha = sha_hex(current.as_deref());
            if actual_sha.as_deref() != digest.as_deref() {
                let mut row = Map::new();
                row.insert("path".to_string(), Value::String(p.to_string_lossy().into_owned()));
                row.insert(
                    "expected_sha256".to_string(),
                    digest
                        .as_ref()
                        .map(|s| Value::String(s.clone()))
                        .unwrap_or(Value::Null),
                );
                row.insert(
                    "actual_sha256".to_string(),
                    actual_sha
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                row.insert("icon_name".to_string(), Value::Null);
                row.insert(
                    "reason".to_string(),
                    Value::String("changed_since_inspection".to_string()),
                );
                conflicts.insert(p.to_string_lossy().into_owned(), Value::Object(row));
            }
        }
        if !conflicts.is_empty() {
            let total = conflicts.len();
            let ordered: Vec<Value> = conflicts.into_values().take(100).collect();
            let mut details = Map::new();
            details.insert("conflict_count".to_string(), Value::from(total));
            details.insert("conflicts".to_string(), Value::Array(ordered));
            details.insert("truncated".to_string(), Value::Bool(total > 100));
            return Err(ProtocolError::new(
                "OWNERSHIP_CONFLICT",
                "检测到外部修改或非托管文件冲突，已停止本轮写入",
            )
            .with_details(details));
        }
        Ok(())
    }

    pub fn commit(
        &self,
        changes: Vec<(PathBuf, Option<Vec<u8>>)>,
        expected_before: &BTreeMap<PathBuf, Option<String>>,
    ) -> Result<usize> {
        let (ops, _) = self.commit_with_last(changes, None, expected_before)?;
        Ok(ops)
    }

    pub fn commit_with_last(
        &self,
        changes: Vec<(PathBuf, Option<Vec<u8>>)>,
        committed_last: Option<(PathBuf, Vec<u8>)>,
        expected_before: &BTreeMap<PathBuf, Option<String>>,
    ) -> Result<(usize, bool)> {
        let mut guards: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
        for (path, digest) in expected_before {
            let p = self.allowed(path)?;
            guards.insert(p, digest.clone());
        }
        self.verify_expected(&guards)?;

        // Preserve insertion order while deduplicating by allowed path (last wins, matching dict).
        let mut ordered_changes: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::with_capacity(
            changes.len() + usize::from(committed_last.is_some()),
        );
        let mut index_by_path: BTreeMap<PathBuf, usize> = BTreeMap::new();
        for (path, data) in changes {
            let p = self.allowed(&path)?;
            if let Some(&idx) = index_by_path.get(&p) {
                ordered_changes[idx].1 = data;
            } else {
                index_by_path.insert(p.clone(), ordered_changes.len());
                ordered_changes.push((p, data));
            }
        }
        if let Some((path, data)) = committed_last {
            let p = self.allowed(&path)?;
            if let Some(&idx) = index_by_path.get(&p) {
                ordered_changes[idx].1 = Some(data);
            } else {
                ordered_changes.push((p, Some(data)));
            }
        }

        let mut ops: Vec<JournalOp> = Vec::new();
        let mut payloads: Vec<Option<Vec<u8>>> = Vec::new();
        let theme_root = self.roots.first().map(|r| r.path.clone());

        for (p, data) in ordered_changes {
            let before_info = Self::read_optional_bytes(&p)?;
            let (before_bytes, before_mode) = match before_info {
                Some((b, m)) => (Some(b), m),
                None => (None, 0o644),
            };
            guards
                .entry(p.clone())
                .or_insert_with(|| sha_hex(before_bytes.as_deref()));
            if before_bytes == data {
                continue;
            }
            let before_b64 = before_bytes
                .as_ref()
                .map(|b| base64::engine::general_purpose::STANDARD.encode(b));
            ops.push(JournalOp {
                path: p.to_string_lossy().into_owned(),
                before: before_b64,
                before_sha: sha_hex(before_bytes.as_deref()),
                after_sha: sha_hex(data.as_deref()),
                before_mode,
            });
            payloads.push(data);
        }

        if ops.is_empty() {
            if let Some(ref fin) = self.finalize {
                fin(false)?;
            }
            return Ok((0, false));
        }

        self.verify_expected(&guards)?;
        let journal_bytes = serde_json::to_vec(&JournalDocument { ops: ops.clone() })
            .map_err(|e| ProtocolError::new("IO_ERROR", format!("serialize journal: {e}")))?;
        atomic_write(&self.journal_path, &journal_bytes, 0o600)?;

        let mut attempted: Vec<JournalOp> = Vec::new();
        let apply_result: Result<bool> = (|| {
            self.verify_expected(&guards)?;
            let mut changed_theme = false;
            for (op, data) in ops.iter().zip(payloads.iter()) {
                let p = PathBuf::from(&op.path);
                let mut single = BTreeMap::new();
                single.insert(p.clone(), guards.get(&p).cloned().flatten());
                self.verify_expected(&single)?;

                attempted.push(op.clone());
                match data {
                    None => durable_unlink(&p)?,
                    Some(bytes) => atomic_write(&p, bytes, self.mode_for(&p))?,
                }
                if let Some(ref tr) = theme_root
                    && self.under_root(&p, tr)
                {
                    changed_theme = true;
                }
                guards.insert(p, sha_hex(data.as_deref()));
            }
            self.verify_expected(&guards)?;
            if let Some(ref fin) = self.finalize {
                fin(changed_theme)?;
            }
            self.verify_expected(&guards)?;
            durable_unlink(&self.journal_path)?;
            Ok(changed_theme)
        })();

        match apply_result {
            Ok(changed_theme) => Ok((ops.len(), changed_theme)),
            Err(err) => {
                if !attempted.is_empty() {
                    let rollback_bytes =
                        serde_json::to_vec(&JournalDocument { ops: attempted }).map_err(|e| {
                            ProtocolError::new("IO_ERROR", format!("serialize rollback: {e}"))
                        })?;
                    atomic_write(&self.journal_path, &rollback_bytes, 0o600)?;
                    self.recover()?;
                } else {
                    let _ = durable_unlink(&self.journal_path);
                }
                Err(err)
            }
        }
    }

    pub fn recover(&self) -> Result<bool> {
        match fs::symlink_metadata(&self.journal_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(ProtocolError::new(
                        "OWNERSHIP_CONFLICT",
                        format!(
                            "Refusing to read through symlink: {}",
                            self.journal_path.display()
                        ),
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => {
                return Err(io_err(
                    &format!("stat journal {}", self.journal_path.display()),
                    err,
                ))
            }
        }

        let journal_path = safe_path(&self.journal_path)?;
        let raw = fs::read_to_string(&journal_path)
            .map_err(|e| io_err(&format!("read journal {}", journal_path.display()), e))?;
        let txn: JournalDocument = serde_json::from_str(&raw).map_err(|e| {
            ProtocolError::from(TransactionError::new(format!(
                "Invalid transaction journal: {e}"
            )))
        })?;

        for op in txn.ops.iter().rev() {
            let p = self.allowed(Path::new(&op.path))?;
            let current = Self::read_optional_bytes(&p)?.map(|(b, _)| b);
            let current_sha = sha_hex(current.as_deref());
            if current_sha.as_deref() != op.after_sha.as_deref()
                && current_sha.as_deref() != op.before_sha.as_deref()
            {
                return Err(TransactionError::new(format!(
                    "External changes block transaction recovery: {}",
                    p.display()
                ))
                .into());
            }
            match op.before {
                None => durable_unlink(&p)?,
                Some(ref b64) => {
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            ProtocolError::from(TransactionError::new(format!(
                                "Corrupt base64 in journal for {}: {e}",
                                p.display()
                            )))
                        })?;
                    atomic_write(&p, &decoded, op.before_mode)?;
                }
            }
        }

        if let Some(ref fin) = self.finalize
            && let Some(first_root) = self.roots.first()
            && first_root.path.join("index.theme").is_file()
        {
            fin(true)?;
        }
        durable_unlink(&self.journal_path)?;
        Ok(true)
    }
}
