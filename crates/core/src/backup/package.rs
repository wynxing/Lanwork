//! 导出包的白名单、清单和数据文件集合。
//!
//! 包内路径只用 `/`。拒绝 `..` 和绝对路径。JSON 缺少 `schemaVersion` 时按 1。
//! `search-usage.json` 无法解析或 `schemaVersion` 不是 1 时，不让整包失败。
//! 工具副本、`tool-storage/`、`tool-enabled.json` 和 `tool-windows/` 在这份名单里。
//! `tools/` 下以 `.` 开头的临时目录不在。密钥不在名单里。

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::error::BackupError;
use super::tools::{self, CopyGroup, RestoreTool};
use super::zipstore::StoredFile;
use crate::storage::{self, DocumentId, Store};

pub(crate) const PACKAGE_SCHEMA: u64 = 1;
pub(crate) const RETENTION: usize = 7;

const MANIFEST: &str = "manifest.json";
const SEARCH_USAGE_FILE: &str = "search-usage.json";
const SEARCH_USAGE_SKIP_LOG: &str = "搜索使用次数文件无法解析，未写入备份";

enum UsageBytes {
    Current,
    Foreign,
    Unreadable,
}

fn usage_bytes(bytes: &[u8]) -> UsageBytes {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return UsageBytes::Unreadable;
    };
    let Some(obj) = value.as_object() else {
        return UsageBytes::Unreadable;
    };
    match obj.get("schemaVersion") {
        None => UsageBytes::Current,
        Some(Value::Number(number)) if number.as_u64() == Some(1) => UsageBytes::Current,
        Some(_) => UsageBytes::Foreign,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageOverview {
    pub exported_at: i64,
    pub app_version: String,
    pub todos: u64,
    pub notes: u64,
    pub shelves: u64,
    pub config: bool,
    pub user_apps: bool,
    pub watchlist: bool,
    pub github_caches: u64,
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Manifest,
    Config,
    UserApps,
    Todo,
    Note,
    Shelf,
    /// 待办悬浮窗的位置。`manifest` 的 `counts` 不为它加一项，缺这项的旧包仍能导入。
    TodoFloat,
    /// 搜索使用次数。`counts` 不为它加一项，旧包照常导入。
    SearchUsage,
    /// 旧包里的 `github/watchlist.json`。导入时忽略，不写入。
    LegacyWatchlist,
    /// 旧包里的 `github/cache/<id>.json`。导入时忽略，不写入。
    LegacyCache,
    /// `tool-enabled.json`。`counts` 不为它加一项。
    ToolEnabled,
    /// `tool-storage/<id>.json`。
    ToolStorage,
    /// `tool-windows/<id>.json`。包里不含 `open`。
    ToolWindow,
    /// `tools/<id>/` 里的一个文件。内容由导入同一套校验决定写不写。
    ToolCopy,
}

/// 按 [`data_file_names`] 收集，并整理成导出和备份里的那一份。
///
/// 这份名单不含 `todo-purge-pending.json`、日志、`cache/web-icons`、备份目录和
/// `import.pending`。工具副本会再校验，窗口记录去掉 `open`。
pub(crate) fn collect(store: &Store) -> Result<Vec<StoredFile>, BackupError> {
    let mut files = Vec::new();
    let mut copies: std::collections::BTreeMap<String, CopyGroup> =
        std::collections::BTreeMap::new();
    for name in data_file_names(&store.data_dir())? {
        if let Some((id, rel)) = tools::split_copy(&name) {
            let path = disk_path(store, &name)?;
            tools::push_copy(&mut copies, id, rel, &path)?;
            continue;
        }
        let path = disk_path(store, &name)?;
        let bytes = read_file(&path)?;
        let kind = classify(&name)?;
        let bytes = if matches!(kind, Kind::SearchUsage) {
            match usage_bytes(&bytes) {
                UsageBytes::Unreadable => {
                    store.log_warn(SEARCH_USAGE_SKIP_LOG);
                    continue;
                }
                UsageBytes::Current | UsageBytes::Foreign => bytes,
            }
        } else if matches!(kind, Kind::ToolEnabled) {
            match tools::export_enabled(&bytes) {
                Some(bytes) => bytes,
                None => {
                    store.log_warn(&tools::skip_line("未导出", &name));
                    continue;
                }
            }
        } else if tools::is_sidecar(kind) {
            match tools::normalize_sidecar(kind, &bytes) {
                Some(bytes) => bytes,
                None => {
                    store.log_warn(&tools::skip_line("未导出", &name));
                    continue;
                }
            }
        } else {
            bytes
        };
        files.push(StoredFile { name, bytes });
    }
    files.extend(tools::export_copies(store, copies));
    for file in &files {
        check_entry(&file.name, &file.bytes)?;
    }
    files.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(files)
}

/// 导入前那份 `import-` 备份。白名单文件按磁盘上的字节复制，不重新校验工具，
/// 也不去掉 `open`。`search-usage.json` 无法解析时跳过并记日志，`schemaVersion`
/// 不是 1 时按原字节复制。其余校验失败的 JSON 让这次导入还没开始就停住。
pub(crate) fn collect_raw(store: &Store) -> Result<Vec<StoredFile>, BackupError> {
    let mut files = Vec::new();
    for name in data_file_names(&store.data_dir())? {
        let path = disk_path(store, &name)?;
        let bytes = read_file(&path)?;
        if matches!(classify(&name)?, Kind::SearchUsage) {
            match usage_bytes(&bytes) {
                UsageBytes::Unreadable => {
                    store.log_warn(SEARCH_USAGE_SKIP_LOG);
                    continue;
                }
                UsageBytes::Foreign => {
                    files.push(StoredFile { name, bytes });
                    continue;
                }
                UsageBytes::Current => {}
            }
        }
        check_entry(&name, &bytes)?;
        files.push(StoredFile { name, bytes });
    }
    files.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(files)
}

/// 导入或备份恢复确认前的结果。数量在 [`PackageOverview`]，工具在 `tools`。
///
/// 生成这份结果不写盘。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagePreview {
    pub overview: PackageOverview,
    pub tools: Vec<RestoreTool>,
}

/// 导入确认前给设置页看的概览。只有数量和有没有配置、应用名单。
///
/// 不写导出时刻、程序版本，也不写旧包里的 GitHub 计数：那些文件导入时不写入。
#[must_use]
pub fn overview_text(overview: &PackageOverview) -> String {
    let mut text = format!(
        "待办 {}，便签 {}，收纳 {}",
        overview.todos, overview.notes, overview.shelves
    );
    if overview.config {
        text.push_str("，配置");
    }
    if overview.user_apps {
        text.push_str("，应用");
    }
    text
}

pub(crate) fn with_manifest(
    files: Vec<StoredFile>,
    exported_at: i64,
) -> Result<(Vec<StoredFile>, PackageOverview), BackupError> {
    let overview = recount(&files, exported_at, env!("CARGO_PKG_VERSION"))?;
    let manifest = StoredFile {
        name: MANIFEST.to_owned(),
        bytes: manifest_bytes(&overview)?,
    };
    let mut all = vec![manifest];
    all.extend(files);
    Ok((all, overview))
}

pub(crate) fn inspect_files(files: &[StoredFile]) -> Result<PackageOverview, BackupError> {
    let mut seen = std::collections::BTreeSet::new();
    let mut manifest = None;
    let mut data = Vec::new();
    for file in files {
        if !seen.insert(file.name.clone()) {
            return Err(BackupError::entry(&file.name, "压缩包含有重复路径"));
        }
        let kind = classify(&file.name)?;
        if !matches!(kind, Kind::Manifest | Kind::ToolCopy | Kind::SearchUsage) {
            check_document(&file.bytes).map_err(|err| match err {
                BackupError::Rejected(message) => BackupError::entry(&file.name, message),
                other => other,
            })?;
        }
        if matches!(kind, Kind::ToolEnabled) {
            tools::reject_disallowed_enabled(&file.name, &file.bytes)?;
        }
        if matches!(kind, Kind::Manifest) {
            manifest = Some(file);
        } else {
            data.push(file);
        }
    }
    let Some(manifest) = manifest else {
        return Err(BackupError::Rejected("压缩包缺少 manifest.json"));
    };
    let declared = parse_manifest(&manifest.bytes)?;
    let actual = recount_refs(&data, declared.exported_at, &declared.app_version)?;
    if declared != actual {
        return Err(BackupError::Rejected("清单与内容不一致"));
    }
    Ok(declared)
}

/// 磁盘上的白名单数据文件，不解析 JSON。供导入时删除包里没有的文件。
pub(crate) fn list_data_files(store: &Store) -> Result<Vec<(String, PathBuf)>, BackupError> {
    let mut found = Vec::new();
    for name in data_file_names(&store.data_dir())? {
        found.push((name.clone(), disk_path(store, &name)?));
    }
    Ok(found)
}

/// 导出白名单里实际存在的相对路径。迁移和导入删除用同一份名单。
pub(crate) fn data_file_names(data_dir: &Path) -> Result<Vec<String>, BackupError> {
    let mut names = Vec::new();
    for name in [
        "config.json",
        "user-apps.json",
        "search-usage.json",
        "todo-float.json",
        "tool-enabled.json",
    ] {
        if storage::fs_exists(&join(data_dir, name)) {
            names.push(name.to_owned());
        }
    }
    for relative in ["todos", "notes", "shelves", "tool-storage", "tool-windows"] {
        for (name, _) in dir_files(data_dir, relative)? {
            names.push(name);
        }
    }
    names.extend(tools::copy_names(data_dir)?);
    Ok(names)
}

pub(crate) fn disk_path(store: &Store, name: &str) -> Result<PathBuf, BackupError> {
    let kind = classify(name)?;
    let path = match kind {
        Kind::Manifest => {
            return Err(BackupError::entry(name, "压缩包含有不允许的路径"));
        }
        Kind::Config => store.document_path(&DocumentId::Config)?,
        Kind::UserApps => store.user_apps_path(),
        Kind::SearchUsage => store.search_usage_path(),
        Kind::TodoFloat => store.data_dir().join("todo-float.json"),
        Kind::ToolEnabled => store.data_dir().join("tool-enabled.json"),
        Kind::ToolStorage | Kind::ToolWindow | Kind::ToolCopy => join(&store.data_dir(), name),
        Kind::Todo => store.document_path(&DocumentId::Todo(id_of(name)?))?,
        Kind::Note => store.document_path(&DocumentId::Note(id_of(name)?))?,
        Kind::Shelf => store.document_path(&DocumentId::Shelf(id_of(name)?))?,
        Kind::LegacyWatchlist | Kind::LegacyCache => {
            return Err(BackupError::entry(name, "压缩包含有不允许的路径"));
        }
    };
    Ok(path)
}

pub(crate) fn retention_millis(file_name: &str) -> Option<u64> {
    let stem = file_name.strip_suffix(".zip")?;
    if let Some(rest) = stem.strip_prefix("manual-") {
        return rest.parse().ok();
    }
    if let Some(rest) = stem.strip_prefix("auto-") {
        let millis = rest.rsplit_once('-')?.1;
        return millis.parse().ok();
    }
    None
}

fn recount(
    files: &[StoredFile],
    exported_at: i64,
    app_version: &str,
) -> Result<PackageOverview, BackupError> {
    recount_refs(&files.iter().collect::<Vec<_>>(), exported_at, app_version)
}

fn recount_refs(
    files: &[&StoredFile],
    exported_at: i64,
    app_version: &str,
) -> Result<PackageOverview, BackupError> {
    let mut overview = PackageOverview {
        exported_at,
        app_version: app_version.to_owned(),
        todos: 0,
        notes: 0,
        shelves: 0,
        config: false,
        user_apps: false,
        watchlist: false,
        github_caches: 0,
    };
    for file in files {
        match classify(&file.name)? {
            Kind::Manifest => return Err(BackupError::entry(&file.name, "压缩包含有重复路径")),
            Kind::Config => overview.config = true,
            Kind::UserApps => overview.user_apps = true,
            Kind::TodoFloat
            | Kind::SearchUsage
            | Kind::ToolEnabled
            | Kind::ToolStorage
            | Kind::ToolWindow
            | Kind::ToolCopy => {}
            Kind::LegacyWatchlist => overview.watchlist = true,
            Kind::Todo => overview.todos += 1,
            Kind::Note => overview.notes += 1,
            Kind::Shelf => overview.shelves += 1,
            Kind::LegacyCache => overview.github_caches += 1,
        }
    }
    Ok(overview)
}

fn manifest_bytes(overview: &PackageOverview) -> Result<Vec<u8>, BackupError> {
    let mut counts = Map::new();
    counts.insert("todos".to_owned(), Value::from(overview.todos));
    counts.insert("notes".to_owned(), Value::from(overview.notes));
    counts.insert("shelves".to_owned(), Value::from(overview.shelves));
    counts.insert("config".to_owned(), Value::from(u64::from(overview.config)));
    counts.insert(
        "userApps".to_owned(),
        Value::from(u64::from(overview.user_apps)),
    );
    let mut root = Map::new();
    root.insert(
        "packageSchemaVersion".to_owned(),
        Value::from(PACKAGE_SCHEMA),
    );
    root.insert("exportedAt".to_owned(), Value::from(overview.exported_at));
    root.insert(
        "appVersion".to_owned(),
        Value::String(overview.app_version.clone()),
    );
    root.insert("counts".to_owned(), Value::Object(counts));
    let mut bytes = serde_json::to_vec(&Value::Object(root)).map_err(|_| storage::Error::Encode)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn parse_manifest(bytes: &[u8]) -> Result<PackageOverview, BackupError> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| BackupError::entry(MANIFEST, "压缩包中的 JSON 无法解析"))?;
    let obj = value
        .as_object()
        .ok_or(BackupError::entry(MANIFEST, "压缩包中的 JSON 无法解析"))?;
    let version = obj
        .get("packageSchemaVersion")
        .and_then(Value::as_u64)
        .ok_or(BackupError::Rejected("packageSchemaVersion 不受支持"))?;
    if version != PACKAGE_SCHEMA {
        return Err(BackupError::Rejected("packageSchemaVersion 不受支持"));
    }
    let exported_at = obj
        .get("exportedAt")
        .and_then(Value::as_i64)
        .ok_or(BackupError::entry(MANIFEST, "压缩包中的 JSON 无法解析"))?;
    let app_version = obj
        .get("appVersion")
        .and_then(Value::as_str)
        .ok_or(BackupError::entry(MANIFEST, "压缩包中的 JSON 无法解析"))?
        .to_owned();
    let counts = obj
        .get("counts")
        .and_then(Value::as_object)
        .ok_or(BackupError::entry(MANIFEST, "压缩包中的 JSON 无法解析"))?;
    Ok(PackageOverview {
        exported_at,
        app_version,
        todos: count_field(counts, "todos")?,
        notes: count_field(counts, "notes")?,
        shelves: count_field(counts, "shelves")?,
        config: count_field(counts, "config")? == 1,
        user_apps: count_field(counts, "userApps")? == 1,
        watchlist: optional_count(counts, "watchlist")? == 1,
        github_caches: optional_count(counts, "githubCaches")?,
    })
}

/// 旧清单里有这两项。新包不再写。缺了按 0。
fn optional_count(counts: &Map<String, Value>, name: &str) -> Result<u64, BackupError> {
    match counts.get(name) {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .ok_or(BackupError::entry(MANIFEST, "压缩包中的 JSON 无法解析")),
    }
}

fn count_field(counts: &Map<String, Value>, name: &str) -> Result<u64, BackupError> {
    counts
        .get(name)
        .and_then(Value::as_u64)
        .ok_or(BackupError::entry(MANIFEST, "压缩包中的 JSON 无法解析"))
}

fn check_entry(name: &str, bytes: &[u8]) -> Result<(), BackupError> {
    let kind = classify(name)?;
    if matches!(kind, Kind::ToolCopy) {
        return Ok(());
    }
    if matches!(kind, Kind::SearchUsage) && !matches!(usage_bytes(bytes), UsageBytes::Current) {
        return Ok(());
    }
    check_document(bytes).map_err(|err| match err {
        BackupError::Rejected(message) => BackupError::entry(name, message),
        other => other,
    })
}

/// 包里没有 `search-usage.json` 时，本机无法解析或 `schemaVersion` 不是 1 的那一份留着。
/// 可解析且 `schemaVersion` 缺少或为 1 的本机文件仍按白名单删除。读失败时也留着。
pub(crate) fn preserve_local_search_usage(name: &str, path: &Path) -> bool {
    if name != SEARCH_USAGE_FILE {
        return false;
    }
    let Ok(bytes) = storage::fs_read(path) else {
        return true;
    };
    !matches!(usage_bytes(&bytes), UsageBytes::Current)
}

pub(crate) fn check_document(bytes: &[u8]) -> Result<(), BackupError> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| BackupError::Rejected("压缩包中的 JSON 无法解析"))?;
    let obj = value
        .as_object()
        .ok_or(BackupError::Rejected("压缩包中的 JSON 无法解析"))?;
    match obj.get("schemaVersion") {
        None => Ok(()),
        Some(Value::Number(number)) => match number.as_u64() {
            Some(1) => Ok(()),
            Some(_) => Err(BackupError::Rejected("schemaVersion 不受支持")),
            None => Err(BackupError::Rejected("schemaVersion 不受支持")),
        },
        Some(_) => Err(BackupError::Rejected("schemaVersion 不受支持")),
    }
}

pub(crate) fn classify(name: &str) -> Result<Kind, BackupError> {
    if name.is_empty()
        || name.as_bytes().contains(&0)
        || name.contains('\\')
        || name.contains(':')
        || name.starts_with('/')
    {
        return Err(BackupError::entry(name, "压缩包含有不允许的路径"));
    }
    let parts: Vec<&str> = name.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return Err(BackupError::entry(name, "压缩包含有不允许的路径"));
    }
    if let Some(rest) = name.strip_prefix("tools/") {
        return classify_tool_copy(name, rest);
    }
    let kind = match name {
        MANIFEST => Kind::Manifest,
        "config.json" => Kind::Config,
        "user-apps.json" => Kind::UserApps,
        SEARCH_USAGE_FILE => Kind::SearchUsage,
        "todo-float.json" => Kind::TodoFloat,
        "tool-enabled.json" => Kind::ToolEnabled,
        "github/watchlist.json" => Kind::LegacyWatchlist,
        _ => kind_from_collection(name)?,
    };
    Ok(kind)
}

fn classify_tool_copy(name: &str, rest: &str) -> Result<Kind, BackupError> {
    let Some((id, rel)) = rest.split_once('/') else {
        return Err(BackupError::entry(name, "压缩包含有不允许的路径"));
    };
    if rel.is_empty() {
        return Err(BackupError::entry(name, "压缩包含有不允许的路径"));
    }
    if !id.starts_with('.') {
        storage::validate_id(id).map_err(|_| BackupError::entry(name, "压缩包含有不允许的路径"))?;
    }
    Ok(Kind::ToolCopy)
}

fn kind_from_collection(name: &str) -> Result<Kind, BackupError> {
    let (dir, file) = name
        .rsplit_once('/')
        .ok_or_else(|| BackupError::entry(name, "压缩包含有不允许的路径"))?;
    let id = file
        .strip_suffix(".json")
        .ok_or_else(|| BackupError::entry(name, "压缩包含有不允许的路径"))?;
    storage::validate_id(id).map_err(|_| BackupError::entry(name, "压缩包含有不允许的路径"))?;
    match dir {
        "todos" => Ok(Kind::Todo),
        "notes" => Ok(Kind::Note),
        "shelves" => Ok(Kind::Shelf),
        "tool-storage" | "tool-windows" => {
            if !tools::tool_id_allowed(id) {
                return Err(BackupError::entry(name, "压缩包含有不允许的路径"));
            }
            if dir == "tool-storage" {
                Ok(Kind::ToolStorage)
            } else {
                Ok(Kind::ToolWindow)
            }
        }
        "github/cache" => Ok(Kind::LegacyCache),
        _ => Err(BackupError::entry(name, "压缩包含有不允许的路径")),
    }
}

pub(crate) fn is_legacy_github(name: &str) -> bool {
    matches!(
        classify(name),
        Ok(Kind::LegacyWatchlist | Kind::LegacyCache)
    )
}

fn id_of(name: &str) -> Result<String, BackupError> {
    let file = name
        .rsplit_once('/')
        .map(|(_, file)| file)
        .ok_or_else(|| BackupError::entry(name, "压缩包含有不允许的路径"))?;
    let id = file
        .strip_suffix(".json")
        .ok_or_else(|| BackupError::entry(name, "压缩包含有不允许的路径"))?;
    Ok(id.to_owned())
}

fn dir_files(data_dir: &Path, relative: &str) -> Result<Vec<(String, PathBuf)>, BackupError> {
    let dir = join(data_dir, relative);
    if !storage::fs_exists(&dir) {
        return Ok(Vec::new());
    }
    let entries = storage::fs_read_dir(&dir).map_err(|_| BackupError::io("无法读取", &dir))?;
    let mut found = Vec::new();
    for entry in entries {
        if let Some(pair) = named_json(relative, &entry) {
            found.push(pair);
        }
    }
    Ok(found)
}

fn named_json(relative: &str, entry: &storage::FsDirEntry) -> Option<(String, PathBuf)> {
    if !entry.is_file {
        return None;
    }
    let file_name = entry.path.file_name().and_then(|name| name.to_str())?;
    if !file_name.ends_with(".json") {
        return None;
    }
    let name = format!("{relative}/{file_name}");
    classify(&name).ok()?;
    Some((name, entry.path.clone()))
}

fn read_file(path: &Path) -> Result<Vec<u8>, BackupError> {
    storage::fs_read(path).map_err(|_| BackupError::io("无法读取", path))
}

pub(crate) fn join(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    path
}

#[cfg(test)]
mod export_list_tests {
    use super::data_file_names;

    #[test]
    fn tool_files_are_on_the_export_list_and_scratch_dirs_are_not() {
        let dir = std::env::temp_dir().join(format!("lanwork-export-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), b"{}\n").unwrap();
        std::fs::write(dir.join("tool-enabled.json"), b"{}\n").unwrap();
        let tool = dir.join("tools").join("example.quota");
        std::fs::create_dir_all(&tool).unwrap();
        std::fs::write(tool.join("manifest.toml"), b"id\n").unwrap();
        std::fs::write(tool.join("card.json"), b"{}\n").unwrap();
        for scratch in [
            ".incoming-example.quota",
            ".previous-example.quota",
            ".hold-example.quota.0",
        ] {
            let path = dir.join("tools").join(scratch);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("leak.txt"), b"no").unwrap();
        }
        std::fs::create_dir_all(dir.join("tool-storage")).unwrap();
        std::fs::write(dir.join("tool-storage").join("example.quota.json"), b"{}\n").unwrap();
        std::fs::create_dir_all(dir.join("tool-windows")).unwrap();
        std::fs::write(dir.join("tool-windows").join("example.quota.json"), b"{}\n").unwrap();
        std::fs::write(
            dir.join("tool-windows")
                .join("lanwork.float-shell-demo.json"),
            b"{}\n",
        )
        .unwrap();
        std::fs::write(dir.join("tool-storage").join(".hidden.json"), b"{}\n").unwrap();
        std::fs::write(dir.join("tool-windows").join(".hidden.json"), b"{}\n").unwrap();
        let names = data_file_names(&dir).unwrap();
        for expected in [
            "config.json",
            "tool-enabled.json",
            "tools/example.quota/manifest.toml",
            "tools/example.quota/card.json",
            "tool-storage/example.quota.json",
            "tool-windows/example.quota.json",
        ] {
            assert!(names.iter().any(|name| name == expected), "{expected}");
        }
        assert!(names.iter().all(|name| !name.contains(".incoming-")));
        assert!(names.iter().all(|name| !name.contains(".previous-")));
        assert!(names.iter().all(|name| !name.contains(".hold-")));
        assert!(names.iter().all(|name| !name.contains("lanwork.")));
        assert!(names.iter().all(|name| !name.contains("/.hidden.json")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
