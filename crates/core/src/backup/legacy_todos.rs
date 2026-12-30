//! 历史待办的只读检查与独立导出（#211 前置能力）。
//!
//! 严格只读：不调用 `TodoCommands::boot()`，不触发 30 天回收站清除，
//! 不执行 `movedAt` / `currentSince` 修复，也不把坏 JSON 改名隔离。
//! 不打开 `notes/`、`config.json`、`external-ai.json`、`reminder-sent.json`、
//! `todo-float.json`、`tool-*`、`tools/`、`logs/`、`cache/` 或任何密钥文件。
//! 收纳文件只提取 `todoId` / `todoIds` 关联关系与是否混有便签关联的计数，
//! 不导出 `refs`、`webRefs` 或 `noteIds` 原值。

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};

use super::error::BackupError;
use super::package::{self, Kind};
use super::service::{BackupService, read_zip};
use super::zipstore::StoredFile;
use crate::storage::{self, Store};
use crate::todos::PURGE_PENDING_FILE;

/// 独立导出的格式标识。
pub const LEGACY_TODO_EXPORT_FORMAT: &str = "lanwork-legacy-todos";
/// 独立导出的格式版本。
pub const LEGACY_TODO_EXPORT_VERSION: u32 = 1;

const KNOWN_LIST_KEYS: &[&str] = &["schemaVersion", "id", "name", "kind", "order", "items"];
const KNOWN_ITEM_KEYS: &[&str] = &[
    "id",
    "title",
    "completed",
    "everCompleted",
    "generatedUntouched",
    "generatedNext",
    "order",
    "due",
    "remindAt",
    "recurrence",
    "source",
    "current",
    "currentSince",
    "deletedAt",
    "originListId",
    "movedAt",
    "revision",
];

/// 读取失败或结构异常的文件条目。`reason` 不含文件正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnreadableFile {
    pub file: String,
    pub reason: String,
}

/// 非致命异常告警。对应数据均已原样保留。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyExportWarning {
    pub file: String,
    pub code: &'static str,
    pub message: String,
}

/// 导出摘要统计。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyTodoExportSummary {
    pub lists: usize,
    pub items: usize,
    pub active_items: usize,
    pub completed_items: usize,
    pub trashed_items: usize,
    pub shelves_scanned: usize,
    pub shelf_links: usize,
    pub mixed_shelves: usize,
    pub orphaned_shelf_todo_links: usize,
    /// `todo-purge-pending.json` 中的内部待解除关联队列计数；不导出队列中的待办 id。
    pub pending_purge_queue_count: usize,
    pub quarantined_files: usize,
    pub unreadable_files: usize,
    pub warnings: usize,
    /// `unreadable_files` 与 `quarantined_files` 都为 0 时才为真。
    pub complete: bool,
}

/// 历史待办只读导出错误。文字不含待办正文、便签正文或密钥。
#[derive(Debug)]
pub enum LegacyTodoExportError {
    Storage(storage::Error),
    Backup(BackupError),
    AlreadyExists { path: PathBuf },
    ForbiddenDestination { path: PathBuf, reason: &'static str },
    Partial { unreadable: Vec<UnreadableFile> },
    Encode,
    Io { path: PathBuf, action: &'static str },
}

impl std::fmt::Display for LegacyTodoExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Storage(err) => write!(f, "{err}"),
            Self::Backup(err) => write!(f, "{err}"),
            Self::AlreadyExists { path } => {
                write!(f, "目标文件已存在，已拒绝覆盖：{}", path.display())
            }
            Self::ForbiddenDestination { path, reason } => {
                write!(f, "{reason}：{}", path.display())
            }
            Self::Partial { unreadable } => {
                let first = unreadable
                    .first()
                    .map(|item| format!("{}（{}）", item.file, item.reason))
                    .unwrap_or_default();
                if unreadable.len() == 1 {
                    write!(f, "部分历史待办数据无法读取，未写出导出文件：{first}")
                } else {
                    write!(
                        f,
                        "有 {} 个历史待办相关文件无法读取，未写出导出文件，首个为：{first}",
                        unreadable.len()
                    )
                }
            }
            Self::Encode => write!(f, "导出 JSON 编码失败"),
            Self::Io { path, action } => write!(f, "{action}：{}", path.display()),
        }
    }
}

impl std::error::Error for LegacyTodoExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(err) => Some(err),
            Self::Backup(err) => Some(err),
            _ => None,
        }
    }
}

impl From<storage::Error> for LegacyTodoExportError {
    fn from(err: storage::Error) -> Self {
        Self::Storage(err)
    }
}

impl From<BackupError> for LegacyTodoExportError {
    fn from(err: BackupError) -> Self {
        Self::Backup(err)
    }
}

impl BackupService {
    /// 只读检查本地历史待办数量与异常，不写盘、不改数据。
    pub fn inspect_legacy_todos(&self) -> Result<LegacyTodoExportSummary, LegacyTodoExportError> {
        let store = self.store();
        let report = store.with_write_lock(|| collect_from_data_dir(store, 0))?;
        Ok(report.summary)
    }

    /// 只读导出本地历史待办为独立可读 JSON。
    ///
    /// 默认严格模式：目标已存在时拒绝覆盖；任一相关文件无法读取/解析时返回 `Partial`，
    /// 不写出目标文件，避免部分失败误报为成功。
    pub fn export_legacy_todos(
        &self,
        dest: &Path,
        now_ms: i64,
    ) -> Result<LegacyTodoExportSummary, LegacyTodoExportError> {
        let store = self.store();
        reject_forbidden_dest(dest, store)?;
        let report = store.with_write_lock(|| collect_from_data_dir(store, now_ms))?;
        write_report(dest, report)
    }

    /// 直接从现有备份或导出 ZIP 只读提取历史待办，不导入、不覆盖当前数据。
    pub fn export_legacy_todos_from_package(
        &self,
        package: &Path,
        dest: &Path,
        now_ms: i64,
    ) -> Result<LegacyTodoExportSummary, LegacyTodoExportError> {
        reject_forbidden_dest(dest, self.store())?;
        let files = read_zip(package)?;
        let _overview = package::inspect_files(&files)?;
        let report = collect_from_package_files(&files, now_ms);
        write_report(dest, report)
    }
}

const RESERVED_DATA_DIRS: &[&str] = &[
    "todos",
    "notes",
    "shelves",
    "tool-storage",
    "tool-windows",
    "tools",
    "backups",
    "logs",
    "cache",
    "github",
];

const RESERVED_DATA_FILES: &[&str] = &[
    "config.json",
    "user-apps.json",
    "search-usage.json",
    "todo-float.json",
    PURGE_PENDING_FILE,
    "reminder-sent.json",
    "tool-enabled.json",
    "external-ai.json",
    "import.pending",
];

fn reject_forbidden_dest(dest: &Path, store: &Store) -> Result<(), LegacyTodoExportError> {
    let dest_lex = storage::absolute_lexical(dest)?;
    let dest_real = resolve_for_safety(&dest_lex)?;
    let candidates = [&dest_lex, &dest_real];

    let maydolist = storage::maydolist_dir(store.user_profile());
    for candidate in candidates {
        storage::reject_maydolist(candidate, store.user_profile())?;
    }
    if let Ok(maydolist_real) = resolve_for_safety(&maydolist) {
        for candidate in candidates {
            if storage::is_same_or_under(candidate, &maydolist_real) {
                return Err(LegacyTodoExportError::Storage(storage::Error::MayDolist {
                    path: dest.to_path_buf(),
                }));
            }
        }
    }

    let mut data_bases = vec![storage::absolute_lexical(&store.data_dir())?];
    if let Ok(real) = resolve_for_safety(&data_bases[0])
        && real != data_bases[0]
    {
        data_bases.push(real);
    }

    for base in &data_bases {
        for candidate in candidates {
            if is_exact_path(candidate, base) {
                return Err(LegacyTodoExportError::ForbiddenDestination {
                    path: dest.to_path_buf(),
                    reason: "导出目标不能是 Lanwork 数据目录",
                });
            }
            for dir in RESERVED_DATA_DIRS {
                let forbidden = base.join(dir);
                if storage::is_same_or_under(candidate, &forbidden) {
                    return Err(LegacyTodoExportError::ForbiddenDestination {
                        path: dest.to_path_buf(),
                        reason: "导出目标不能位于 Lanwork 数据子目录内",
                    });
                }
            }
            for file in RESERVED_DATA_FILES {
                let forbidden = base.join(file);
                if is_exact_path(candidate, &forbidden) {
                    return Err(LegacyTodoExportError::ForbiddenDestination {
                        path: dest.to_path_buf(),
                        reason: "导出目标不能是 Lanwork 保留数据文件",
                    });
                }
            }
        }
    }

    let cache_dir = storage::absolute_lexical(store.cache_dir())?;
    let mut cache_bases = vec![cache_dir.clone()];
    if let Ok(real) = resolve_for_safety(&cache_dir)
        && real != cache_dir
    {
        cache_bases.push(real);
    }
    for base in &cache_bases {
        for candidate in candidates {
            if storage::is_same_or_under(candidate, base) {
                return Err(LegacyTodoExportError::ForbiddenDestination {
                    path: dest.to_path_buf(),
                    reason: "导出目标不能位于 Lanwork 缓存目录内",
                });
            }
        }
    }

    let bootstrap = storage::absolute_lexical(
        &store
            .local_app_data()
            .join("Lanwork")
            .join(storage::BOOTSTRAP_FILE),
    )?;
    let mut bootstrap_paths = vec![bootstrap.clone()];
    if let Ok(real) = resolve_for_safety(&bootstrap)
        && real != bootstrap
    {
        bootstrap_paths.push(real);
    }
    for forbidden in &bootstrap_paths {
        for candidate in candidates {
            if is_exact_path(candidate, forbidden) {
                return Err(LegacyTodoExportError::ForbiddenDestination {
                    path: dest.to_path_buf(),
                    reason: "导出目标不能是 Lanwork 引导文件",
                });
            }
        }
    }

    Ok(())
}

fn is_exact_path(left: &Path, right: &Path) -> bool {
    storage::is_same_or_under(left, right) && storage::is_same_or_under(right, left)
}

fn resolve_for_safety(path: &Path) -> Result<PathBuf, LegacyTodoExportError> {
    let mut current = storage::absolute_lexical(path)?;
    let mut hops = 0usize;
    while let Ok(meta) = std::fs::symlink_metadata(&current) {
        if !meta.file_type().is_symlink() {
            break;
        }
        if hops >= 16 {
            return Err(LegacyTodoExportError::ForbiddenDestination {
                path: path.to_path_buf(),
                reason: "导出目标符号链接层级过多",
            });
        }
        hops += 1;
        let target = std::fs::read_link(&current).map_err(|_| LegacyTodoExportError::Io {
            path: path.to_path_buf(),
            action: "无法解析目标路径",
        })?;
        current = if target.is_absolute() {
            storage::normalize_lexical(&target)
        } else {
            let parent = current.parent().unwrap_or_else(|| Path::new("/"));
            storage::normalize_lexical(&parent.join(target))
        };
    }

    let mut tail = Vec::new();
    let mut probe = current.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(probe) {
            let mut out = storage::fs_logical_path(&real);
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return Ok(storage::normalize_lexical(&out));
        }
        let Some(name) = probe.file_name() else {
            return Ok(current);
        };
        tail.push(name.to_os_string());
        let Some(parent) = probe.parent() else {
            return Ok(current);
        };
        if parent == probe {
            return Ok(current);
        }
        probe = parent;
    }
}

fn write_report(
    dest: &Path,
    report: LegacyTodoExportDocument,
) -> Result<LegacyTodoExportSummary, LegacyTodoExportError> {
    if !report.unreadable_files.is_empty() {
        return Err(LegacyTodoExportError::Partial {
            unreadable: report.unreadable_files,
        });
    }
    let summary = report.summary.clone();
    let mut bytes =
        serde_json::to_vec_pretty(&report).map_err(|_| LegacyTodoExportError::Encode)?;
    bytes.push(b'\n');
    storage::atomic_write_new(dest, &bytes).map_err(|err| {
        if err.kind() == io::ErrorKind::AlreadyExists {
            LegacyTodoExportError::AlreadyExists {
                path: dest.to_path_buf(),
            }
        } else {
            LegacyTodoExportError::Io {
                path: dest.to_path_buf(),
                action: "无法写入导出文件",
            }
        }
    })?;
    Ok(summary)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LegacyTodoExportDocument {
    format: &'static str,
    format_version: u32,
    exported_at: i64,
    app_version: &'static str,
    source: ExportSource,
    summary: LegacyTodoExportSummary,
    lists: Vec<ExportedList>,
    shelf_links: Vec<ExportedShelfLink>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    quarantined_files: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unreadable_files: Vec<UnreadableFile>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<LegacyExportWarning>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportSource {
    kind: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkedShelfRef {
    shelf_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportedList {
    file: String,
    file_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema_version: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    order: Option<Value>,
    items: Vec<ExportedItem>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    extra_fields: Map<String, Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportedItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<Value>,
    status: &'static str,
    completed: bool,
    in_trash: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ever_completed: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generated_untouched: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generated_next: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    order: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    due: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remind_at: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recurrence: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_since: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_at: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin_list_id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    moved_at: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    linked_shelves: Vec<LinkedShelfRef>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    extra_fields: Map<String, Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportedShelfLink {
    file: String,
    shelf_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    todo_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_todo_id: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    orphaned_todo_ids: Vec<String>,
    has_note_links: bool,
    note_link_count: usize,
}

#[derive(Default)]
struct Collector {
    lists: Vec<ExportedList>,
    shelf_links: Vec<ExportedShelfLink>,
    shelves_scanned: usize,
    pending_purge_queue_count: usize,
    quarantined_files: Vec<String>,
    unreadable_files: Vec<UnreadableFile>,
    warnings: Vec<LegacyExportWarning>,
}

fn collect_from_data_dir(
    store: &Store,
    now_ms: i64,
) -> Result<LegacyTodoExportDocument, LegacyTodoExportError> {
    let data_dir = store.data_dir();
    let mut collector = Collector::default();

    read_todo_dir(&data_dir.join("todos"), &mut collector);
    read_shelf_dir(&data_dir.join("shelves"), &mut collector);
    read_purge_pending(&data_dir.join(PURGE_PENDING_FILE), &mut collector);

    Ok(collector.finish("data-dir", now_ms))
}

fn collect_from_package_files(
    files: &[super::zipstore::StoredFile],
    now_ms: i64,
) -> LegacyTodoExportDocument {
    let mut collector = Collector::default();
    for file in files {
        match package::classify(&file.name) {
            Ok(Kind::Todo) => {
                let file_id = file_id_from_rel(&file.name);
                collector.ingest_todo_bytes(&file.name, &file_id, &file.bytes);
            }
            Ok(Kind::Shelf) => {
                let shelf_id = file_id_from_rel(&file.name);
                collector.ingest_shelf_bytes(&file.name, &shelf_id, &file.bytes);
            }
            _ => {}
        }
    }
    collector.finish("backup-package", now_ms)
}

fn file_id_from_rel(rel: &str) -> String {
    let file_name = rel.rsplit_once('/').map_or(rel, |(_, name)| name);
    file_name
        .strip_suffix(".json")
        .unwrap_or(file_name)
        .to_owned()
}

fn read_todo_dir(dir: &Path, collector: &mut Collector) {
    if !storage::fs_exists(dir) {
        return;
    }
    let entries = match storage::fs_read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => {
            collector.unreadable_files.push(UnreadableFile {
                file: "todos".to_owned(),
                reason: "无法读取目录".to_owned(),
            });
            return;
        }
    };
    let mut files = Vec::new();
    for entry in entries {
        if !entry.is_file {
            continue;
        }
        let Some(name) = entry.path.file_name().and_then(|n| n.to_str()) else {
            collector.unreadable_files.push(UnreadableFile {
                file: "todos/<非UTF-8文件名>".to_owned(),
                reason: "文件名不是有效 UTF-8".to_owned(),
            });
            continue;
        };
        let rel = format!("todos/{name}");
        if name.contains(".corrupt-") {
            collector.quarantined_files.push(rel.clone());
            collector.warnings.push(LegacyExportWarning {
                file: rel,
                code: "quarantined_file_present",
                message: "存在已隔离的历史待办文件，未读取其内容".to_owned(),
            });
            continue;
        }
        if !name.ends_with(".json") {
            continue;
        }
        files.push((
            rel,
            name.strip_suffix(".json").unwrap_or(name).to_owned(),
            entry.path,
        ));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    for (rel, file_id, path) in files {
        match storage::fs_read(&path) {
            Ok(bytes) => collector.ingest_todo_bytes(&rel, &file_id, &bytes),
            Err(_) => collector.unreadable_files.push(UnreadableFile {
                file: rel,
                reason: "无法读取文件".to_owned(),
            }),
        }
    }
}

fn read_shelf_dir(dir: &Path, collector: &mut Collector) {
    if !storage::fs_exists(dir) {
        return;
    }
    let entries = match storage::fs_read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => {
            collector.unreadable_files.push(UnreadableFile {
                file: "shelves".to_owned(),
                reason: "无法读取目录".to_owned(),
            });
            return;
        }
    };
    let mut files = Vec::new();
    for entry in entries {
        if !entry.is_file {
            continue;
        }
        let Some(name) = entry.path.file_name().and_then(|n| n.to_str()) else {
            collector.unreadable_files.push(UnreadableFile {
                file: "shelves/<非UTF-8文件名>".to_owned(),
                reason: "文件名不是有效 UTF-8".to_owned(),
            });
            continue;
        };
        let rel = format!("shelves/{name}");
        if name.contains(".corrupt-") {
            collector.quarantined_files.push(rel.clone());
            collector.warnings.push(LegacyExportWarning {
                file: rel,
                code: "quarantined_file_present",
                message: "存在已隔离的历史收纳文件，未读取其内容".to_owned(),
            });
            continue;
        }
        if !name.ends_with(".json") {
            continue;
        }
        files.push((
            rel,
            name.strip_suffix(".json").unwrap_or(name).to_owned(),
            entry.path,
        ));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    for (rel, shelf_id, path) in files {
        match storage::fs_read(&path) {
            Ok(bytes) => collector.ingest_shelf_bytes(&rel, &shelf_id, &bytes),
            Err(_) => collector.unreadable_files.push(UnreadableFile {
                file: rel,
                reason: "无法读取文件".to_owned(),
            }),
        }
    }
}

fn read_purge_pending(path: &Path, collector: &mut Collector) {
    if !storage::fs_exists(path) {
        return;
    }
    let bytes = match storage::fs_read(path) {
        Ok(bytes) => bytes,
        Err(_) => {
            collector.unreadable_files.push(UnreadableFile {
                file: PURGE_PENDING_FILE.to_owned(),
                reason: "无法读取文件".to_owned(),
            });
            return;
        }
    };
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&bytes) else {
        collector.unreadable_files.push(UnreadableFile {
            file: PURGE_PENDING_FILE.to_owned(),
            reason: "JSON 无法解析或不是对象".to_owned(),
        });
        return;
    };
    if let Some(version) = obj.get("schemaVersion")
        && !is_schema_one(version)
    {
        collector.warnings.push(LegacyExportWarning {
            file: PURGE_PENDING_FILE.to_owned(),
            code: "unsupported_schema_version",
            message: "schemaVersion 不是 1，已按原样读取待解除 id".to_owned(),
        });
    }
    match obj.get("ids") {
        None => {}
        Some(Value::Array(items)) => {
            let mut ids = BTreeSet::new();
            for item in items {
                let Some(id) = item.as_str() else {
                    collector.unreadable_files.push(UnreadableFile {
                        file: PURGE_PENDING_FILE.to_owned(),
                        reason: "ids 字段包含非字符串元素".to_owned(),
                    });
                    return;
                };
                if !id.is_empty() {
                    ids.insert(id.to_owned());
                }
            }
            let count = ids.len();
            collector.pending_purge_queue_count = count;
            if count > 0 {
                collector.warnings.push(LegacyExportWarning {
                    file: PURGE_PENDING_FILE.to_owned(),
                    code: "pending_purge_queue_present",
                    message: format!(
                        "本地存在 {count} 条内部待解除关联记录，按隐私边界未导出队列内容"
                    ),
                });
            }
        }
        Some(_) => {
            collector.unreadable_files.push(UnreadableFile {
                file: PURGE_PENDING_FILE.to_owned(),
                reason: "ids 字段不是数组".to_owned(),
            });
        }
    }
}

impl Collector {
    fn ingest_todo_bytes(&mut self, rel: &str, file_id: &str, bytes: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            self.unreadable_files.push(UnreadableFile {
                file: rel.to_owned(),
                reason: "JSON 无法解析".to_owned(),
            });
            return;
        };
        let Value::Object(mut obj) = value else {
            self.unreadable_files.push(UnreadableFile {
                file: rel.to_owned(),
                reason: "不是 JSON 对象".to_owned(),
            });
            return;
        };
        let schema_version = obj.remove("schemaVersion");
        if let Some(ref version) = schema_version
            && !is_schema_one(version)
        {
            self.warnings.push(LegacyExportWarning {
                file: rel.to_owned(),
                code: "unsupported_schema_version",
                message: "schemaVersion 不是 1，已按原样导出全部字段".to_owned(),
            });
        }
        let id = obj.remove("id");
        if let Some(Value::String(ref declared_id)) = id
            && declared_id != file_id
        {
            self.warnings.push(LegacyExportWarning {
                file: rel.to_owned(),
                code: "file_id_mismatch",
                message: "文件内 id 与文件名不一致，已同时保留".to_owned(),
            });
        }
        let name = obj.remove("name");
        let kind = obj.remove("kind");
        let order = obj.remove("order");

        let mut items = Vec::new();
        if let Some(raw_items) = obj.remove("items") {
            match raw_items {
                Value::Array(entries) => {
                    for (idx, entry) in entries.into_iter().enumerate() {
                        match entry {
                            Value::Object(item_obj) => match export_item(item_obj) {
                                Ok(item) => items.push(item),
                                Err(reason) => {
                                    self.unreadable_files.push(UnreadableFile {
                                        file: rel.to_owned(),
                                        reason: format!("items[{idx}] 的{reason}"),
                                    });
                                }
                            },
                            _ => {
                                self.unreadable_files.push(UnreadableFile {
                                    file: rel.to_owned(),
                                    reason: format!("items[{idx}] 不是 JSON 对象"),
                                });
                            }
                        }
                    }
                }
                _ => {
                    self.unreadable_files.push(UnreadableFile {
                        file: rel.to_owned(),
                        reason: "items 字段不是数组".to_owned(),
                    });
                    return;
                }
            }
        }

        let extra_fields: Map<String, Value> = obj
            .into_iter()
            .filter(|(k, _)| !KNOWN_LIST_KEYS.contains(&k.as_str()))
            .collect();

        self.lists.push(ExportedList {
            file: rel.to_owned(),
            file_id: file_id.to_owned(),
            schema_version,
            id,
            name,
            kind,
            order,
            items,
            extra_fields,
        });
    }

    fn ingest_shelf_bytes(&mut self, rel: &str, shelf_id: &str, bytes: &[u8]) {
        self.shelves_scanned += 1;
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            self.unreadable_files.push(UnreadableFile {
                file: rel.to_owned(),
                reason: "JSON 无法解析".to_owned(),
            });
            return;
        };
        let Value::Object(obj) = value else {
            self.unreadable_files.push(UnreadableFile {
                file: rel.to_owned(),
                reason: "不是 JSON 对象".to_owned(),
            });
            return;
        };

        let legacy_raw = obj.get("todoId").filter(|v| !v.is_null()).cloned();
        let mut todo_ids: Vec<String> = Vec::new();
        if let Some(ref raw_legacy) = legacy_raw {
            match raw_legacy.as_str() {
                Some(id) => {
                    let trimmed = id.trim();
                    if !trimmed.is_empty() && !todo_ids.iter().any(|existing| existing == trimmed) {
                        todo_ids.push(trimmed.to_owned());
                    }
                }
                None => {
                    self.unreadable_files.push(UnreadableFile {
                        file: rel.to_owned(),
                        reason: "todoId 字段不是字符串".to_owned(),
                    });
                    return;
                }
            }
        }

        if let Some(raw_list) = obj.get("todoIds").filter(|v| !v.is_null()) {
            let Some(arr) = raw_list.as_array() else {
                self.unreadable_files.push(UnreadableFile {
                    file: rel.to_owned(),
                    reason: "todoIds 字段不是数组".to_owned(),
                });
                return;
            };
            for (idx, entry) in arr.iter().enumerate() {
                let Some(id) = entry.as_str() else {
                    self.unreadable_files.push(UnreadableFile {
                        file: rel.to_owned(),
                        reason: format!("todoIds[{idx}] 不是字符串"),
                    });
                    return;
                };
                let trimmed = id.trim();
                if !trimmed.is_empty() && !todo_ids.iter().any(|existing| existing == trimmed) {
                    todo_ids.push(trimmed.to_owned());
                }
            }
        }

        if todo_ids.is_empty() && legacy_raw.is_none() {
            return;
        }

        if let Some(version) = obj.get("schemaVersion")
            && !is_schema_one(version)
        {
            self.warnings.push(LegacyExportWarning {
                file: rel.to_owned(),
                code: "unsupported_schema_version",
                message: "收纳分组 schemaVersion 不是 1，已保留待办关联".to_owned(),
            });
        }

        let name = obj.get("name").and_then(Value::as_str).map(str::to_owned);
        let note_link_count = obj
            .get("noteIds")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);

        self.shelf_links.push(ExportedShelfLink {
            file: rel.to_owned(),
            shelf_id: shelf_id.to_owned(),
            name,
            todo_ids,
            legacy_todo_id: legacy_raw,
            orphaned_todo_ids: Vec::new(),
            has_note_links: note_link_count > 0,
            note_link_count,
        });
    }

    pub(crate) fn finish(
        mut self,
        source_kind: &'static str,
        exported_at: i64,
    ) -> LegacyTodoExportDocument {
        self.lists.sort_by(|left, right| {
            value_order(&left.order)
                .cmp(&value_order(&right.order))
                .then_with(|| left.file.cmp(&right.file))
        });
        self.shelf_links
            .sort_by(|left, right| left.file.cmp(&right.file));
        self.quarantined_files.sort();
        self.unreadable_files
            .sort_by(|left, right| left.file.cmp(&right.file));

        let mut seen_item_ids: BTreeMap<String, usize> = BTreeMap::new();
        let mut current_count = 0usize;
        for list in &self.lists {
            for item in &list.items {
                if let Some(Value::String(ref id)) = item.id {
                    let count = seen_item_ids.entry(id.clone()).or_insert(0);
                    *count += 1;
                    if *count == 2 {
                        self.warnings.push(LegacyExportWarning {
                            file: list.file.clone(),
                            code: "duplicate_todo_id",
                            message: format!("存在重复待办 id「{id}」，已全部保留未去重"),
                        });
                    }
                }
                if item.current.as_ref().and_then(Value::as_bool) == Some(true) {
                    current_count += 1;
                }
            }
        }
        if current_count > 1 {
            self.warnings.push(LegacyExportWarning {
                file: "todos".to_owned(),
                code: "multiple_current_todos",
                message: format!("存在 {current_count} 条 current=true 的待办，已全部保留未修复"),
            });
        }

        let mut item_to_shelves: BTreeMap<String, Vec<LinkedShelfRef>> = BTreeMap::new();
        let mut orphaned_total = 0usize;
        for link in &mut self.shelf_links {
            let shelf_ref = LinkedShelfRef {
                shelf_id: link.shelf_id.clone(),
                name: link.name.clone(),
            };
            for todo_id in &link.todo_ids {
                if seen_item_ids.contains_key(todo_id) {
                    item_to_shelves
                        .entry(todo_id.clone())
                        .or_default()
                        .push(shelf_ref.clone());
                } else {
                    link.orphaned_todo_ids.push(todo_id.clone());
                    orphaned_total += 1;
                    self.warnings.push(LegacyExportWarning {
                        file: link.file.clone(),
                        code: "orphaned_shelf_todo_link",
                        message: format!(
                            "收纳关联的待办 id「{todo_id}」不在现有清单中，已保留关联"
                        ),
                    });
                }
            }
        }

        let mut total_items = 0usize;
        let mut active_items = 0usize;
        let mut completed_items = 0usize;
        let mut trashed_items = 0usize;
        for list in &mut self.lists {
            for item in &mut list.items {
                total_items += 1;
                match item.status {
                    "trash" => trashed_items += 1,
                    "completed" => completed_items += 1,
                    _ => active_items += 1,
                }
                if let Some(Value::String(ref id)) = item.id
                    && let Some(shelves) = item_to_shelves.get(id)
                {
                    item.linked_shelves = shelves.clone();
                }
            }
        }

        let mixed_shelves = self.shelf_links.iter().filter(|s| s.has_note_links).count();
        let summary = LegacyTodoExportSummary {
            lists: self.lists.len(),
            items: total_items,
            active_items,
            completed_items,
            trashed_items,
            shelves_scanned: self.shelves_scanned,
            shelf_links: self.shelf_links.len(),
            mixed_shelves,
            orphaned_shelf_todo_links: orphaned_total,
            pending_purge_queue_count: self.pending_purge_queue_count,
            quarantined_files: self.quarantined_files.len(),
            unreadable_files: self.unreadable_files.len(),
            warnings: self.warnings.len(),
            complete: self.unreadable_files.is_empty() && self.quarantined_files.is_empty(),
        };

        LegacyTodoExportDocument {
            format: LEGACY_TODO_EXPORT_FORMAT,
            format_version: LEGACY_TODO_EXPORT_VERSION,
            exported_at,
            app_version: env!("CARGO_PKG_VERSION"),
            source: ExportSource { kind: source_kind },
            summary,
            lists: self.lists,
            shelf_links: self.shelf_links,
            quarantined_files: self.quarantined_files,
            unreadable_files: self.unreadable_files,
            warnings: self.warnings,
        }
    }
}

fn export_item(mut obj: Map<String, Value>) -> Result<ExportedItem, &'static str> {
    let completed_val = obj.remove("completed");
    let completed = match completed_val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => flag,
        Some(_) => return Err("completed 字段不是布尔值"),
    };
    let deleted_at = obj.remove("deletedAt");
    let in_trash = match deleted_at {
        None | Some(Value::Null) => false,
        Some(Value::Number(ref num)) if num.as_i64().is_some() => true,
        Some(_) => return Err("deletedAt 字段不是整数时间戳"),
    };
    let status = if in_trash {
        "trash"
    } else if completed {
        "completed"
    } else {
        "active"
    };

    let id = obj.remove("id");
    let title = obj.remove("title");
    let ever_completed = obj.remove("everCompleted");
    let generated_untouched = obj.remove("generatedUntouched");
    let generated_next = obj.remove("generatedNext");
    let order = obj.remove("order");
    let due = obj.remove("due");
    let remind_at = obj.remove("remindAt");
    let recurrence = obj.remove("recurrence");
    let source = obj.remove("source");
    let current = obj.remove("current");
    let current_since = obj.remove("currentSince");
    let origin_list_id = obj.remove("originListId");
    let moved_at = obj.remove("movedAt");
    let revision = obj.remove("revision");

    let extra_fields: Map<String, Value> = obj
        .into_iter()
        .filter(|(k, _)| !KNOWN_ITEM_KEYS.contains(&k.as_str()))
        .collect();

    Ok(ExportedItem {
        id,
        title,
        status,
        completed,
        in_trash,
        ever_completed,
        generated_untouched,
        generated_next,
        order,
        due,
        remind_at,
        recurrence,
        source,
        current,
        current_since,
        deleted_at,
        origin_list_id,
        moved_at,
        revision,
        linked_shelves: Vec::new(),
        extra_fields,
    })
}

fn is_schema_one(value: &Value) -> bool {
    value.as_u64() == Some(1)
}

pub(crate) struct ShelfLinkSnapshot {
    pub todo_ids: Vec<String>,
    pub legacy_todo_id: Option<Value>,
}

/// 供退役后恢复保护路径复用的严格审计快照（不改盘、不隔离、不跳过坏历史）。
pub(crate) struct LegacyAudit {
    /// 合法 `todos/*.json` 与 `todo-float.json` 的相对路径及原字节。
    pub files: BTreeMap<String, Vec<u8>>,
    /// 所有 `todos/*.json` 内出现过的条目 `id`。
    pub todo_ids: BTreeSet<String>,
    /// 每个条目 `id` 对应的 `(清单相对路径, 原始 JSON 对象)` 列表，用于核对导入收纳关联是否一致。
    pub items_by_id: BTreeMap<String, Vec<(String, Value)>>,
    pub item_count: usize,
    /// `shelves/<id>.json` 中带 `todoId`/`todoIds` 的关联快照。
    pub shelf_links: BTreeMap<String, ShelfLinkSnapshot>,
    pub pending_purge_queue_count: usize,
    pub quarantined_files: Vec<String>,
    pub unreadable_files: Vec<UnreadableFile>,
}

impl LegacyAudit {
    pub(crate) fn has_legacy_files(&self) -> bool {
        !self.files.is_empty()
            || self.quarantined_files.iter().any(|name| {
                name.starts_with("todos/") || name.starts_with("todo-float.json.corrupt-")
            })
    }

    pub(crate) fn ensure_valid(&self, from_package: bool) -> Result<(), BackupError> {
        let Some(first) = self.unreadable_files.first() else {
            return Ok(());
        };
        let message = if from_package {
            "压缩包中的历史待办数据损坏或无法读取"
        } else {
            "历史待办数据损坏或无法读取"
        };
        Err(BackupError::entry(&first.file, message))
    }
}

pub(crate) fn audit_local_legacy(store: &Store) -> LegacyAudit {
    let data_dir = store.data_dir();
    let mut collector = Collector::default();
    let mut files = BTreeMap::new();

    // 扫描 `todos/`：保留 `*.corrupt-*` 计数，拒绝非 UTF-8、非法文件名及损坏 JSON。
    let todos_dir = data_dir.join("todos");
    if storage::fs_exists(&todos_dir) {
        match storage::fs_read_dir(&todos_dir) {
            Ok(entries) => {
                let mut todo_entries = Vec::new();
                for entry in entries {
                    if !entry.is_file {
                        continue;
                    }
                    let Some(name) = entry.path.file_name().and_then(|n| n.to_str()) else {
                        collector.unreadable_files.push(UnreadableFile {
                            file: "todos/<非UTF-8文件名>".to_owned(),
                            reason: "文件名不是有效 UTF-8".to_owned(),
                        });
                        continue;
                    };
                    let rel = format!("todos/{name}");
                    if name.contains(".corrupt-") {
                        collector.quarantined_files.push(rel);
                        continue;
                    }
                    if !name.ends_with(".json") {
                        continue;
                    }
                    if !matches!(package::classify(&rel), Ok(Kind::Todo)) {
                        collector.unreadable_files.push(UnreadableFile {
                            file: rel,
                            reason: "待办清单文件名无效".to_owned(),
                        });
                        continue;
                    }
                    todo_entries.push((
                        rel,
                        name.strip_suffix(".json").unwrap_or(name).to_owned(),
                        entry.path,
                    ));
                }
                todo_entries.sort_by(|left, right| left.0.cmp(&right.0));
                for (rel, file_id, path) in todo_entries {
                    match storage::fs_read(&path) {
                        Ok(bytes) => {
                            if let Err(err) = package::check_document(&bytes) {
                                collector.unreadable_files.push(UnreadableFile {
                                    file: rel,
                                    reason: err.to_string(),
                                });
                                continue;
                            }
                            collector.ingest_todo_bytes(&rel, &file_id, &bytes);
                            files.insert(rel, bytes);
                        }
                        Err(_) => collector.unreadable_files.push(UnreadableFile {
                            file: rel,
                            reason: "无法读取文件".to_owned(),
                        }),
                    }
                }
            }
            Err(_) => collector.unreadable_files.push(UnreadableFile {
                file: "todos".to_owned(),
                reason: "无法读取目录".to_owned(),
            }),
        }
    }

    // 扫描数据目录根下的 `todo-float.json` 及 `todo-float.json.corrupt-*`。
    if storage::fs_exists(&data_dir) {
        match storage::fs_read_dir(&data_dir) {
            Ok(entries) => {
                let mut root_quarantined = Vec::new();
                for entry in entries {
                    if !entry.is_file {
                        continue;
                    }
                    let Some(name) = entry.path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if name.starts_with("todo-float.json.corrupt-") {
                        root_quarantined.push(name.to_owned());
                    }
                }
                root_quarantined.sort();
                collector.quarantined_files.extend(root_quarantined);
            }
            Err(_) => collector.unreadable_files.push(UnreadableFile {
                file: "todo-float.json".to_owned(),
                reason: "无法读取数据目录".to_owned(),
            }),
        }
    }

    let float_path = data_dir.join("todo-float.json");
    if storage::fs_exists(&float_path) {
        match storage::fs_read(&float_path) {
            Ok(bytes) => {
                if let Err(reason) = validate_todo_float_bytes(&bytes) {
                    collector.unreadable_files.push(UnreadableFile {
                        file: "todo-float.json".to_owned(),
                        reason,
                    });
                } else {
                    files.insert("todo-float.json".to_owned(), bytes);
                }
            }
            Err(_) => collector.unreadable_files.push(UnreadableFile {
                file: "todo-float.json".to_owned(),
                reason: "无法读取文件".to_owned(),
            }),
        }
    }

    let shelves_dir = data_dir.join("shelves");
    read_shelf_dir(&shelves_dir, &mut collector);
    // `read_shelf_dir` 对导出保留不支持的 `schemaVersion`，但恢复路径必须与 `collect_raw`
    // 保持一致，在预览与写盘前拒绝。
    if storage::fs_exists(&shelves_dir)
        && let Ok(entries) = storage::fs_read_dir(&shelves_dir)
    {
        for entry in entries {
            if !entry.is_file {
                continue;
            }
            let Some(name) = entry.path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.contains(".corrupt-") || !name.ends_with(".json") {
                continue;
            }
            let rel = format!("shelves/{name}");
            let check = storage::fs_read(&entry.path)
                .map_err(|_| "无法读取收纳分组".to_owned())
                .and_then(|bytes| validate_restore_shelf(&bytes));
            if let Err(reason) = check {
                collector
                    .unreadable_files
                    .push(UnreadableFile { file: rel, reason });
            }
        }
    }
    let purge_path = data_dir.join(PURGE_PENDING_FILE);
    read_purge_pending(&purge_path, &mut collector);
    // `read_purge_pending` 对 #229 只读导出保持宽容告警；恢复保护路径在此额外拒绝不支持的 `schemaVersion`。
    if storage::fs_exists(&purge_path)
        && let Ok(bytes) = storage::fs_read(&purge_path)
        && let Err(err) = package::check_document(&bytes)
    {
        collector.unreadable_files.push(UnreadableFile {
            file: PURGE_PENDING_FILE.to_owned(),
            reason: err.to_string(),
        });
    }

    finish_audit(collector, files)
}

// 预览和应用必须能用运行时收纳模型重载。独立提取仍只读取历史关联。
fn validate_restore_shelf(bytes: &[u8]) -> Result<(), String> {
    package::check_document(bytes).map_err(|err| err.to_string())?;
    serde_json::from_slice::<crate::shelves::ShelfFile>(bytes)
        .map(|_| ())
        .map_err(|_| "收纳分组格式无效".to_owned())
}

pub(crate) fn audit_package_legacy(files: &[StoredFile]) -> LegacyAudit {
    let mut collector = Collector::default();
    let mut legacy_files = BTreeMap::new();
    for file in files {
        match package::classify(&file.name) {
            Ok(Kind::Todo) => {
                if let Err(err) = package::check_document(&file.bytes) {
                    collector.unreadable_files.push(UnreadableFile {
                        file: file.name.clone(),
                        reason: err.to_string(),
                    });
                    continue;
                }
                let file_id = file_id_from_rel(&file.name);
                collector.ingest_todo_bytes(&file.name, &file_id, &file.bytes);
                legacy_files.insert(file.name.clone(), file.bytes.clone());
            }
            Ok(Kind::TodoFloat) => {
                if let Err(reason) = validate_todo_float_bytes(&file.bytes) {
                    collector.unreadable_files.push(UnreadableFile {
                        file: file.name.clone(),
                        reason,
                    });
                    continue;
                }
                legacy_files.insert(file.name.clone(), file.bytes.clone());
            }
            Ok(Kind::Shelf) => {
                if let Err(reason) = validate_restore_shelf(&file.bytes) {
                    collector.unreadable_files.push(UnreadableFile {
                        file: file.name.clone(),
                        reason,
                    });
                    continue;
                }
                let shelf_id = file_id_from_rel(&file.name);
                collector.ingest_shelf_bytes(&file.name, &shelf_id, &file.bytes);
            }
            _ => {}
        }
    }
    finish_audit(collector, legacy_files)
}

/// 严格校验 `todo-float.json` 的已知字段类型；缺省或 `null` 以及未知扩展字段均允许并保留。
fn validate_todo_float_bytes(bytes: &[u8]) -> Result<(), String> {
    package::check_document(bytes).map_err(|err| err.to_string())?;
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "JSON 无法解析".to_owned())?;
    let Some(obj) = value.as_object() else {
        return Err("不是 JSON 对象".to_owned());
    };
    if let Some(window) = obj.get("floatWindow").filter(|v| !v.is_null()) {
        let Some(wobj) = window.as_object() else {
            return Err("floatWindow 字段不是对象".to_owned());
        };
        let x_ok = wobj
            .get("x")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .is_some();
        let y_ok = wobj
            .get("y")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .is_some();
        let w_ok = wobj
            .get("width")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .is_some();
        let h_ok = wobj
            .get("height")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .is_some();
        if !(x_ok && y_ok && w_ok && h_ok) {
            return Err("floatWindow 字段格式无效".to_owned());
        }
    }
    if let Some(dock) = obj.get("floatDock").filter(|v| !v.is_null())
        && crate::notes::FloatDock::from_json(dock).is_none()
    {
        return Err("floatDock 字段格式无效".to_owned());
    }
    if let Some(stack) = obj.get("floatStack").filter(|v| !v.is_null())
        && crate::notes::FloatStackSlot::from_json(stack).is_none()
    {
        return Err("floatStack 字段格式无效".to_owned());
    }
    if let Some(shown) = obj.get("floatShown").filter(|v| !v.is_null())
        && !shown.is_boolean()
    {
        return Err("floatShown 字段不是布尔值".to_owned());
    }
    Ok(())
}

fn collect_raw_items_by_id(
    files: &BTreeMap<String, Vec<u8>>,
) -> BTreeMap<String, Vec<(String, Value)>> {
    let mut by_id: BTreeMap<String, Vec<(String, Value)>> = BTreeMap::new();
    for (rel, bytes) in files {
        if !rel.starts_with("todos/") {
            continue;
        }
        let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(bytes) else {
            continue;
        };
        let Some(Value::Array(items)) = obj.get("items") else {
            continue;
        };
        for item in items {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                by_id
                    .entry(id.to_owned())
                    .or_default()
                    .push((rel.clone(), item.clone()));
            }
        }
    }
    by_id
}

fn finish_audit(mut collector: Collector, files: BTreeMap<String, Vec<u8>>) -> LegacyAudit {
    collector.quarantined_files.sort();
    collector
        .unreadable_files
        .sort_by(|left, right| left.file.cmp(&right.file));
    let mut todo_ids = BTreeSet::new();
    let mut item_count = 0usize;
    for list in &collector.lists {
        for item in &list.items {
            item_count += 1;
            if let Some(Value::String(ref id)) = item.id {
                todo_ids.insert(id.clone());
            }
        }
    }
    let items_by_id = collect_raw_items_by_id(&files);
    let shelf_links = collector
        .shelf_links
        .into_iter()
        .map(|link| {
            (
                link.file,
                ShelfLinkSnapshot {
                    todo_ids: link.todo_ids,
                    legacy_todo_id: link.legacy_todo_id,
                },
            )
        })
        .collect();
    LegacyAudit {
        files,
        todo_ids,
        items_by_id,
        item_count,
        shelf_links,
        pending_purge_queue_count: collector.pending_purge_queue_count,
        quarantined_files: collector.quarantined_files,
        unreadable_files: collector.unreadable_files,
    }
}

fn value_order(value: &Option<Value>) -> (u8, i64) {
    match value.as_ref().and_then(Value::as_i64) {
        Some(order) => (0, order),
        None => (1, 0),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use serde_json::{Value, json};

    use super::*;
    use crate::backup::BackupCommands;
    use crate::backup::zipstore::{StoredFile, write_stored};
    use crate::notes::NoteCommands;
    use crate::shelves::ShelfCommands;
    use crate::storage::{StorePaths, test_temp::TempDir};
    use crate::todos::TodoCommands;

    fn open_store(temp: &TempDir) -> Store {
        Store::open(StorePaths {
            data_dir: temp.path().join("data"),
            cache_dir: temp.path().join("cache"),
            user_profile: temp.path().join("profile"),
            local_app_data: temp.path().join("local"),
        })
        .unwrap()
    }

    fn snapshot_dir(root: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        walk_dir(root, root, &mut out);
        out
    }

    fn walk_dir(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk_dir(root, &path, out);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn write_zip(path: &Path, files: Vec<StoredFile>) {
        fs::write(path, write_stored(&files).unwrap()).unwrap();
    }

    fn seed_unrelated_secrets(data_dir: &Path) {
        fs::create_dir_all(data_dir.join("notes")).unwrap();
        fs::create_dir_all(data_dir.join("tool-storage")).unwrap();
        fs::create_dir_all(data_dir.join("tools").join("example.quota")).unwrap();
        fs::write(
            data_dir.join("notes").join("secret-note.json"),
            r#"{"schemaVersion":1,"id":"secret-note","title":"私密便签","body":"NOTE_BODY_DO_NOT_LEAK","tags":[],"pinned":false,"createdAt":1,"updatedAt":1,"revision":1}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("config.json"),
            r#"{"schemaVersion":1,"theme":"dark","customSecret":"CONFIG_SECRET_DO_NOT_LEAK"}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("external-ai.json"),
            r#"{"schemaVersion":1,"enabled":true,"clients":[{"tokenHash":"EXT_AI_HASH_DO_NOT_LEAK"}]}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("token.json"),
            br#"{"token":"lw_deadbeefSECRET_TOKEN_DO_NOT_LEAK"}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("reminder-sent.json"),
            r#"{"schemaVersion":1,"sent":[{"id":"t-active","due":"2026-12-30","remindAt":"09:00"}]}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("todo-float.json"),
            r#"{"schemaVersion":1,"floatWindow":{"x":10,"y":20,"width":320,"height":360},"floatShown":true}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("tool-storage").join("example.quota.json"),
            r#"{"schemaVersion":1,"secret":"TOOL_STORAGE_DO_NOT_LEAK"}"#,
        )
        .unwrap();
        fs::write(
            data_dir
                .join("tools")
                .join("example.quota")
                .join("manifest.toml"),
            b"id = \"example.quota\"\nTOOL_MANIFEST_DO_NOT_LEAK\n",
        )
        .unwrap();
    }

    #[test]
    fn synthetic_v059_export_preserves_all_fields_without_modifying_source_or_leaking_secrets() {
        let temp = TempDir::new();
        let store = open_store(&temp);
        let data_dir = store.data_dir();
        seed_unrelated_secrets(&data_dir);

        fs::write(
            data_dir.join("todos").join("inbox.json"),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 1,
                "id": "declared-other-id",
                "name": "收件箱",
                "kind": "inbox",
                "order": 0,
                "unknownListField": { "keep": true, "v": 42 },
                "items": [
                    {
                        "id": "t-active",
                        "title": "月度账单",
                        "completed": false,
                        "order": 2,
                        "due": "2026-01-31",
                        "remindAt": "09:30",
                        "recurrence": { "rule": "monthly", "until": "2027-01-31", "monthDay": 31, "extraRec": "keep-rec" },
                        "source": { "type": "github-issue", "url": "https://github.com/wynxing/Lanwork/issues/211", "repo": "wynxing/Lanwork", "number": 211, "extraSrc": "keep-src" },
                        "current": true,
                        "currentSince": 1767225600100_i64,
                        "revision": 3,
                        "unknownItemField": "preserve-me"
                    },
                    {
                        "id": "t-done",
                        "title": "已完成重复任务",
                        "completed": true,
                        "everCompleted": true,
                        "generatedUntouched": false,
                        "generatedNext": { "id": "t-next", "title": "下一次", "due": "2026-02-07" },
                        "order": 1,
                        "revision": 4
                    },
                    {
                        "id": "t-trash",
                        "title": "回收站任务",
                        "completed": false,
                        "order": 5,
                        "deletedAt": 1000,
                        "originListId": "work",
                        "movedAt": 900,
                        "revision": 1
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            data_dir.join("todos").join("future.json"),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 2,
                "id": "future",
                "name": "未来版本清单",
                "kind": "normal",
                "order": 1,
                "items": [
                    {
                        "id": "t-active",
                        "title": "重复 id 的另一份",
                        "completed": false,
                        "current": true,
                        "currentSince": 1767225600200_i64
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        // 混合便签与待办的收纳分组 + 孤立待办关联 + 旧 todoId 合并
        fs::write(
            data_dir.join("shelves").join("mixed.json"),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 1,
                "id": "mixed",
                "name": "工作资料",
                "order": 0,
                "todoId": "t-active",
                "todoIds": ["t-active", "t-orphan"],
                "noteIds": ["secret-note", "other-note-id"],
                "refs": [{ "path": "/secret/path/doc.pdf", "name": "SHELF_REF_PATH_DO_NOT_LEAK", "folder": false, "addedAt": 1 }],
                "webRefs": [{ "url": "https://private.example/token=abc", "title": "SHELF_WEB_DO_NOT_LEAK", "addedAt": 2 }]
            }))
            .unwrap(),
        )
        .unwrap();
        // 纯便签收纳分组不应出现在 shelfLinks 里
        fs::write(
            data_dir.join("shelves").join("notes-only.json"),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 1,
                "id": "notes-only",
                "name": "纯便签组",
                "noteIds": ["secret-note"]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            data_dir.join("todo-purge-pending.json"),
            br#"{"schemaVersion":1,"ids":["t-purged-1"]}"#,
        )
        .unwrap();

        let before = snapshot_dir(&data_dir);
        let commands = BackupCommands::open(store.clone());
        let inspected = commands.inspect_legacy_todos().unwrap();

        let dest = temp.path().join("out").join("legacy-todos.json");
        let summary = commands
            .export_legacy_todos(&dest, 1_767_225_600_999)
            .unwrap();
        assert_eq!(inspected, summary);
        assert_eq!(summary.lists, 2);
        assert_eq!(summary.items, 4);
        assert_eq!(summary.active_items, 2);
        assert_eq!(summary.completed_items, 1);
        assert_eq!(summary.trashed_items, 1);
        assert_eq!(summary.shelves_scanned, 2);
        assert_eq!(summary.shelf_links, 1);
        assert_eq!(summary.mixed_shelves, 1);
        assert_eq!(summary.orphaned_shelf_todo_links, 1);
        assert_eq!(summary.pending_purge_queue_count, 1);
        assert!(summary.complete);

        let after = snapshot_dir(&data_dir);
        assert_eq!(before, after, "只读导出不得修改、删除或隔离任何原始文件");

        let raw_text = fs::read_to_string(&dest).unwrap();
        for forbidden in [
            "NOTE_BODY_DO_NOT_LEAK",
            "CONFIG_SECRET_DO_NOT_LEAK",
            "EXT_AI_HASH_DO_NOT_LEAK",
            "SECRET_TOKEN_DO_NOT_LEAK",
            "TOOL_STORAGE_DO_NOT_LEAK",
            "TOOL_MANIFEST_DO_NOT_LEAK",
            "SHELF_REF_PATH_DO_NOT_LEAK",
            "SHELF_WEB_DO_NOT_LEAK",
            "t-purged-1",
            "pendingPurgeTodoIds",
            "other-note-id",
            "reminder-sent",
            "todo-float",
        ] {
            assert!(!raw_text.contains(forbidden), "leaked: {forbidden}");
        }

        let doc = read_json(&dest);
        assert_eq!(doc["format"], LEGACY_TODO_EXPORT_FORMAT);
        assert_eq!(doc["formatVersion"], LEGACY_TODO_EXPORT_VERSION);
        assert_eq!(doc["lists"][0]["unknownListField"], Value::Null);
        assert_eq!(doc["lists"][0]["extraFields"]["unknownListField"]["v"], 42);
        let active = &doc["lists"][0]["items"][0];
        assert_eq!(active["status"], "active");
        assert_eq!(active["order"], 2);
        assert_eq!(active["due"], "2026-01-31");
        assert_eq!(active["remindAt"], "09:30");
        assert_eq!(active["recurrence"]["monthDay"], 31);
        assert_eq!(active["recurrence"]["extraRec"], "keep-rec");
        assert_eq!(active["source"]["type"], "github-issue");
        assert_eq!(active["source"]["extraSrc"], "keep-src");
        assert_eq!(active["extraFields"]["unknownItemField"], "preserve-me");
        assert_eq!(active["linkedShelves"][0]["shelfId"], "mixed");
        assert_eq!(active["linkedShelves"][0]["name"], "工作资料");

        let done = &doc["lists"][0]["items"][1];
        assert_eq!(done["status"], "completed");
        assert_eq!(done["everCompleted"], true);
        assert_eq!(done["generatedNext"]["id"], "t-next");

        let trash = &doc["lists"][0]["items"][2];
        assert_eq!(trash["status"], "trash");
        assert_eq!(trash["deletedAt"], 1000);
        assert_eq!(trash["originListId"], "work");
        assert_eq!(trash["movedAt"], 900);

        assert_eq!(
            doc["shelfLinks"][0]["todoIds"],
            json!(["t-active", "t-orphan"])
        );
        assert_eq!(doc["shelfLinks"][0]["legacyTodoId"], "t-active");
        assert_eq!(doc["shelfLinks"][0]["orphanedTodoIds"], json!(["t-orphan"]));
        assert_eq!(doc["shelfLinks"][0]["hasNoteLinks"], true);
        assert_eq!(doc["shelfLinks"][0]["noteLinkCount"], 2);
        assert!(doc.get("pendingPurgeTodoIds").is_none());
        assert_eq!(doc["summary"]["pendingPurgeQueueCount"], 1);

        let codes: Vec<&str> = doc["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["code"].as_str())
            .collect();
        assert!(codes.contains(&"file_id_mismatch"));
        assert!(codes.contains(&"unsupported_schema_version"));
        assert!(codes.contains(&"duplicate_todo_id"));
        assert!(codes.contains(&"multiple_current_todos"));
        assert!(codes.contains(&"orphaned_shelf_todo_link"));
        assert!(codes.contains(&"pending_purge_queue_present"));
    }

    #[test]
    fn empty_data_exports_cleanly_with_complete_true() {
        let temp = TempDir::new();
        let store = open_store(&temp);
        let dest = temp.path().join("empty-export.json");
        let commands = BackupCommands::open(store);
        let summary = commands.export_legacy_todos(&dest, 100).unwrap();
        assert_eq!(summary.lists, 0);
        assert_eq!(summary.items, 0);
        assert_eq!(summary.shelf_links, 0);
        assert!(summary.complete);
        let doc = read_json(&dest);
        assert_eq!(doc["lists"], json!([]));
        assert_eq!(doc["shelfLinks"], json!([]));
        assert_eq!(doc["summary"]["complete"], true);
    }

    #[test]
    fn corrupt_files_return_partial_error_without_writing_output_or_quarantining() {
        let temp = TempDir::new();
        let store = open_store(&temp);
        let data_dir = store.data_dir();
        fs::write(
            data_dir.join("todos").join("good.json"),
            br#"{"schemaVersion":1,"id":"good","name":"ok","items":[{"id":"t1","title":"ok"}]}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("todos").join("bad.json"),
            b"{CORRUPT_RAW_SECRET_TEXT",
        )
        .unwrap();
        fs::write(
            data_dir.join("shelves").join("bad-shelf.json"),
            br#"{"schemaVersion":1,"id":"bad-shelf","name":"bad","todoIds":"not-an-array"}"#,
        )
        .unwrap();
        let before = snapshot_dir(&data_dir);

        let dest = temp.path().join("should-not-exist.json");
        let err = BackupCommands::open(store)
            .export_legacy_todos(&dest, 200)
            .unwrap_err();
        match &err {
            LegacyTodoExportError::Partial { unreadable } => {
                assert_eq!(unreadable.len(), 2);
                assert_eq!(unreadable[0].file, "shelves/bad-shelf.json");
                assert_eq!(unreadable[1].file, "todos/bad.json");
            }
            other => panic!("expected Partial error, got: {other:?}"),
        }
        assert!(!err.to_string().contains("CORRUPT_RAW_SECRET_TEXT"));
        assert!(!dest.exists(), "部分失败时不应写出容易误判为成功的导出文件");
        assert_eq!(before, snapshot_dir(&data_dir));
    }

    #[test]
    fn quarantined_corrupt_file_is_reported_without_reading_bytes_and_marks_incomplete() {
        let temp = TempDir::new();
        let store = open_store(&temp);
        let data_dir = store.data_dir();
        fs::write(
            data_dir.join("todos").join("ok.json"),
            br#"{"schemaVersion":1,"id":"ok","name":"ok","items":[{"id":"t1","title":"ok"}]}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("todos").join("old.json.corrupt-123-0"),
            b"QUARANTINED_RAW_CONTENT_DO_NOT_READ",
        )
        .unwrap();
        fs::write(
            data_dir
                .join("shelves")
                .join("test.json.corrupt-1767012000000"),
            b"QUARANTINED_SHELF_RAW_CONTENT_DO_NOT_READ",
        )
        .unwrap();
        let dest = temp.path().join("with-quarantine.json");
        let summary = BackupCommands::open(store)
            .export_legacy_todos(&dest, 300)
            .unwrap();
        assert_eq!(summary.items, 1);
        assert_eq!(summary.quarantined_files, 2);
        assert!(!summary.complete);
        let text = fs::read_to_string(&dest).unwrap();
        assert!(text.contains("todos/old.json.corrupt-123-0"));
        assert!(text.contains("shelves/test.json.corrupt-1767012000000"));
        assert!(!text.contains("QUARANTINED_RAW_CONTENT_DO_NOT_READ"));
        assert!(!text.contains("QUARANTINED_SHELF_RAW_CONTENT_DO_NOT_READ"));
    }

    #[test]
    fn overwrite_and_write_failure_do_not_clobber_or_report_success() {
        let temp = TempDir::new();
        let store = open_store(&temp);
        let commands = BackupCommands::open(store.clone());
        let existing = temp.path().join("existing.json");
        fs::write(&existing, b"KEEP_OLD_EXPORT").unwrap();

        let err = commands.export_legacy_todos(&existing, 10).unwrap_err();
        assert!(matches!(err, LegacyTodoExportError::AlreadyExists { .. }));
        assert_eq!(fs::read(&existing).unwrap(), b"KEEP_OLD_EXPORT");

        let file_as_parent = temp.path().join("not-a-dir");
        fs::write(&file_as_parent, b"blocker").unwrap();
        let bad_dest = file_as_parent.join("out.json");
        let err = commands.export_legacy_todos(&bad_dest, 10).unwrap_err();
        assert!(matches!(err, LegacyTodoExportError::Io { .. }));
        assert!(!bad_dest.exists());

        let maydolist_dest = store
            .user_profile()
            .join("Documents")
            .join("MayDolist")
            .join("out.json");
        let err = commands
            .export_legacy_todos(&maydolist_dest, 10)
            .unwrap_err();
        assert!(matches!(err, LegacyTodoExportError::Storage(_)));
        assert!(!maydolist_dest.exists());
    }

    #[test]
    fn extract_from_legacy_backup_zip_and_roundtrip_import_preserve_mixed_associations() {
        let temp = TempDir::new();
        let store = open_store(&temp);
        seed_unrelated_secrets(&store.data_dir());

        let legacy_zip = temp.path().join("legacy-backup.zip");
        let manifest = br#"{"packageSchemaVersion":1,"exportedAt":5,"appVersion":"0.1.0","counts":{"todos":1,"notes":1,"shelves":1,"config":1,"userApps":0,"watchlist":1,"githubCaches":1}}"#;
        write_zip(
            &legacy_zip,
            vec![
                StoredFile {
                    name: "manifest.json".to_owned(),
                    bytes: manifest.to_vec(),
                },
                StoredFile {
                    name: "config.json".to_owned(),
                    bytes: br#"{"schemaVersion":1,"theme":"light","secret":"PKG_CONFIG_SECRET"}"#.to_vec(),
                },
                StoredFile {
                    name: "notes/n1.json".to_owned(),
                    bytes: r#"{"schemaVersion":1,"id":"n1","title":"便签1","body":"PKG_NOTE_BODY_KEEP_IN_IMPORT","tags":[],"pinned":false,"createdAt":1,"updatedAt":1,"revision":1}"#.as_bytes().to_vec(),
                },
                StoredFile {
                    name: "todos/inbox.json".to_owned(),
                    bytes: r#"{"id":"inbox","name":"收件箱","kind":"inbox","order":0,"items":[{"id":"t-legacy","title":"旧包待办","completed":true,"order":3,"due":"2026-03-31","recurrence":{"rule":"monthly"},"extra":"legacy-extra"}]}"#.as_bytes().to_vec(),
                },
                StoredFile {
                    name: "shelves/s1.json".to_owned(),
                    bytes: r#"{"id":"s1","name":"混合组","order":0,"todoId":"t-legacy","noteIds":["n1"],"refs":[{"path":"/tmp/a.txt","name":"a.txt","folder":false,"addedAt":1}]}"#.as_bytes().to_vec(),
                },
                StoredFile {
                    name: "github/watchlist.json".to_owned(),
                    bytes: br#"{"schemaVersion":1,"repos":["acme/app"]}"#.to_vec(),
                },
                StoredFile {
                    name: "github/cache/acme%2Fapp.json".to_owned(),
                    bytes: br#"{"schemaVersion":1,"repo":"acme/app"}"#.to_vec(),
                },
            ],
        );

        let before = snapshot_dir(&store.data_dir());
        let commands = BackupCommands::open(store.clone());
        let extracted = temp.path().join("from-legacy-zip.json");
        let summary = commands
            .export_legacy_todos_from_package(&legacy_zip, &extracted, 999)
            .unwrap();
        assert_eq!(summary.lists, 1);
        assert_eq!(summary.items, 1);
        assert_eq!(summary.completed_items, 1);
        assert_eq!(summary.shelf_links, 1);
        assert_eq!(summary.mixed_shelves, 1);
        assert!(summary.complete);
        assert_eq!(
            before,
            snapshot_dir(&store.data_dir()),
            "从包提取不得改动本地数据"
        );

        let extracted_text = fs::read_to_string(&extracted).unwrap();
        assert!(!extracted_text.contains("PKG_NOTE_BODY_KEEP_IN_IMPORT"));
        assert!(!extracted_text.contains("PKG_CONFIG_SECRET"));
        let doc = read_json(&extracted);
        assert_eq!(doc["source"]["kind"], "backup-package");
        assert_eq!(
            doc["lists"][0]["items"][0]["extraFields"]["extra"],
            "legacy-extra"
        );
        assert_eq!(doc["shelfLinks"][0]["legacyTodoId"], "t-legacy");
        assert_eq!(doc["shelfLinks"][0]["todoIds"], json!(["t-legacy"]));
        assert_eq!(doc["shelfLinks"][0]["hasNoteLinks"], true);

        // 防止从包提取覆盖已有文件
        let err = commands
            .export_legacy_todos_from_package(&legacy_zip, &extracted, 1000)
            .unwrap_err();
        assert!(matches!(err, LegacyTodoExportError::AlreadyExists { .. }));

        // 旧备份导入恢复兼容：待办、便签、混合收纳关联完整恢复
        let overview = commands.import(&legacy_zip, 1001).unwrap();
        assert_eq!(overview.todos, 1);
        assert_eq!(overview.notes, 1);
        assert_eq!(overview.shelves, 1);

        let todos = TodoCommands::open(store.clone());
        todos.boot().unwrap();
        let loaded_todo = todos.item("t-legacy").unwrap();
        assert_eq!(loaded_todo.item.title, "旧包待办");
        assert!(loaded_todo.item.completed);

        let notes = NoteCommands::open(store.clone()).unwrap();
        let loaded_note = notes.get("n1").unwrap();
        assert_eq!(loaded_note.body, "PKG_NOTE_BODY_KEEP_IN_IMPORT");

        let shelves = ShelfCommands::open(store).unwrap();
        let loaded_shelf = shelves.get("s1").unwrap();
        assert_eq!(loaded_shelf.todo_ids, vec!["t-legacy".to_owned()]);
        assert_eq!(loaded_shelf.note_ids, vec!["n1".to_owned()]);
    }

    #[test]
    fn non_bool_completed_and_bad_deleted_at_return_partial_for_data_dir_and_zip() {
        let temp = TempDir::new();
        let store = open_store(&temp);
        let data_dir = store.data_dir();
        let bad_list = r#"{"schemaVersion":1,"id":"bad","name":"异常清单","items":[{"id":"x1","title":"字符串完成状态","completed":"true"}]}"#;
        fs::write(data_dir.join("todos").join("bad.json"), bad_list).unwrap();
        let bad_trash = r#"{"schemaVersion":1,"id":"bad2","name":"异常回收站","items":[{"id":"x2","title":"字符串删除时间","deletedAt":"2026-01-01T00:00:00Z"}]}"#;
        fs::write(data_dir.join("todos").join("bad2.json"), bad_trash).unwrap();
        // 缺省 completed 与 null deletedAt 的旧版兼容记录仍应正常导出
        let legacy_min = r#"{"id":"min","name":"极简旧清单","items":[{"id":"m1","title":"缺省字段"},{"id":"m2","title":"显式空值","completed":null,"deletedAt":null}]}"#;
        fs::write(data_dir.join("todos").join("min.json"), legacy_min).unwrap();

        let commands = BackupCommands::open(store.clone());
        let dest = temp.path().join("bad-out.json");
        let err = commands.export_legacy_todos(&dest, 500).unwrap_err();
        match err {
            LegacyTodoExportError::Partial { unreadable } => {
                assert_eq!(unreadable.len(), 2);
                assert!(
                    unreadable
                        .iter()
                        .any(|u| u.file == "todos/bad.json" && u.reason.contains("completed"))
                );
                assert!(
                    unreadable
                        .iter()
                        .any(|u| u.file == "todos/bad2.json" && u.reason.contains("deletedAt"))
                );
            }
            other => panic!("expected Partial, got: {other:?}"),
        }
        assert!(!dest.exists());

        // ZIP 来源走同一个 export_item，也必须拒绝且不写出
        let bad_zip = temp.path().join("bad.zip");
        let manifest = br#"{"packageSchemaVersion":1,"exportedAt":1,"appVersion":"0.5.9","counts":{"todos":1,"notes":0,"shelves":0,"config":0,"userApps":0}}"#;
        write_zip(
            &bad_zip,
            vec![
                StoredFile {
                    name: "manifest.json".to_owned(),
                    bytes: manifest.to_vec(),
                },
                StoredFile {
                    name: "todos/bad.json".to_owned(),
                    bytes: bad_list.as_bytes().to_vec(),
                },
            ],
        );
        let zip_dest = temp.path().join("bad-zip-out.json");
        let err = commands
            .export_legacy_todos_from_package(&bad_zip, &zip_dest, 501)
            .unwrap_err();
        assert!(matches!(err, LegacyTodoExportError::Partial { .. }));
        assert!(!zip_dest.exists());

        // 移除异常清单后，缺省字段旧清单正常导出为 active 且 complete=true
        fs::remove_file(data_dir.join("todos").join("bad.json")).unwrap();
        fs::remove_file(data_dir.join("todos").join("bad2.json")).unwrap();
        let ok_dest = temp.path().join("min-ok.json");
        let summary = commands.export_legacy_todos(&ok_dest, 502).unwrap();
        assert_eq!(summary.items, 2);
        assert_eq!(summary.active_items, 2);
        assert!(summary.complete);
    }

    #[test]
    fn rejects_managed_data_dirs_reserved_files_and_aliases_for_both_sources() {
        let temp = TempDir::new();
        let store = open_store(&temp);
        let data_dir = store.data_dir();
        let commands = BackupCommands::open(store.clone());

        let zip = temp.path().join("empty.zip");
        commands.export(&zip, 1).unwrap();

        let forbidden_targets = vec![
            data_dir.join("todos").join("report.json"),
            data_dir.join("todos").join("nested").join("report.json"),
            data_dir.join("notes").join("report.json"),
            data_dir.join("shelves").join("report.json"),
            data_dir.join("backups").join("report.json"),
            data_dir.join("logs").join("report.json"),
            data_dir.join("cache").join("report.json"),
            data_dir.join("tools").join("report.json"),
            data_dir.join("tool-storage").join("report.json"),
            data_dir.join("tool-windows").join("report.json"),
            data_dir.join("github").join("report.json"),
            data_dir.join("config.json"),
            data_dir.join("todo-purge-pending.json"),
            data_dir.join("reminder-sent.json"),
            data_dir.join("external-ai.json"),
            data_dir.join("import.pending"),
            data_dir
                .join("todos")
                .join("..")
                .join("notes")
                .join("x.json"),
            store.cache_dir().join("report.json"),
            store
                .local_app_data()
                .join("Lanwork")
                .join(storage::BOOTSTRAP_FILE),
        ];

        #[cfg(unix)]
        let forbidden_targets = {
            let mut targets = forbidden_targets;
            let todos_alias = temp.path().join("todos-alias");
            std::os::unix::fs::symlink(data_dir.join("todos"), &todos_alias).unwrap();
            targets.push(todos_alias.join("via-alias.json"));

            let config_alias = temp.path().join("config-alias.json");
            std::os::unix::fs::symlink(data_dir.join("config.json"), &config_alias).unwrap();
            targets.push(config_alias);

            let data_alias = temp.path().join("data-alias");
            std::os::unix::fs::symlink(&data_dir, &data_alias).unwrap();
            targets.push(data_alias.join("todos").join("nested-alias.json"));
            targets
        };

        for target in &forbidden_targets {
            let err = commands.export_legacy_todos(target, 10).unwrap_err();
            assert!(
                matches!(err, LegacyTodoExportError::ForbiddenDestination { .. }),
                "local export should reject {target:?}, got {err:?}"
            );
            let err = commands
                .export_legacy_todos_from_package(&zip, target, 10)
                .unwrap_err();
            assert!(
                matches!(err, LegacyTodoExportError::ForbiddenDestination { .. }),
                "zip export should reject {target:?}, got {err:?}"
            );
            assert!(!target.exists(), "must not create {target:?}");
        }

        // 合理的外部目标（以及不冲突的 data_dir/todos-export.json）仍可正常导出
        let external_ok = temp.path().join("exports").join("legacy-todos.json");
        let summary = commands.export_legacy_todos(&external_ok, 11).unwrap();
        assert!(summary.complete);
        assert!(external_ok.exists());

        let prefix_sibling = data_dir.join("todos-export.json");
        let summary = commands.export_legacy_todos(&prefix_sibling, 12).unwrap();
        assert!(summary.complete);
        assert!(prefix_sibling.exists());
    }
}
