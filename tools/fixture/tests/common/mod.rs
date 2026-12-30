//! `lanwork-fixture` 集成测试共用的临时目录与 `Store` 读回断言。

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lanwork_core::backup::BackupCommands;
use lanwork_core::notes::NoteCommands;
use lanwork_core::shelves::ShelfCommands;
use lanwork_core::storage::{BootHooks, CollectionKind, Store, StorePaths};
use lanwork_core::todos::{ListKind, TodoCommands};
use lanwork_fixture::{GenerateReport, Scale};

pub const EXPECTED_TIME_MS: i64 = 1_767_225_600_000;

pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    #[allow(dead_code)]
    pub fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = next_seq();
        let path = std::env::temp_dir().join(format!(
            "lanwork-fixture-compat-{label}-{nanos}-{seq}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    /// 优先在短盘符根目录创建临时目录，避免 Windows `MAX_PATH` 和空格干扰；不可写时退回系统临时目录。
    #[allow(dead_code)]
    pub fn new_short(prefix: &str) -> Self {
        let pid = std::process::id();
        let seq = next_seq();
        let leaf = format!("{prefix}-{pid:x}-{seq:x}");
        let temp_root = std::env::temp_dir();
        if let Some(drive_root) = drive_root_of(&temp_root) {
            let candidate = drive_root.join(&leaf);
            if fs::create_dir(&candidate).is_ok() {
                return Self { path: candidate };
            }
        }
        let fallback = temp_root.join(&leaf);
        fs::create_dir_all(&fallback).unwrap();
        Self { path: fallback }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn next_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

#[allow(dead_code)]
fn drive_root_of(path: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    match (parts.next(), parts.next()) {
        (Some(Component::Prefix(prefix)), Some(Component::RootDir)) => {
            let mut root = PathBuf::from(prefix.as_os_str());
            root.push(std::path::MAIN_SEPARATOR_STR);
            Some(root)
        }
        _ => None,
    }
}

pub fn open_store(root: &Path, data_dir: PathBuf) -> Store {
    Store::open(StorePaths {
        data_dir,
        cache_dir: root.join("cache"),
        user_profile: root.join("profile"),
        local_app_data: root.join("local"),
    })
    .unwrap()
}

pub fn spread(total: usize, buckets: usize) -> Vec<usize> {
    if buckets == 0 {
        return Vec::new();
    }
    let base = total / buckets;
    let extra = total % buckets;
    (0..buckets)
        .map(|index| base + usize::from(index < extra))
        .collect()
}

pub fn digits(value: usize) -> usize {
    value.to_string().len().max(4)
}

pub fn expected_note_body(index: usize, bytes: usize) -> String {
    let mut body = format!("note-{index}\n");
    if body.len() >= bytes {
        body.truncate(bytes);
        return body;
    }
    body.push_str(&"x".repeat(bytes - body.len()));
    body
}

pub fn find_corrupt_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains(".corrupt-"))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[allow(dead_code)]
pub fn assert_store_reads_fixture(root: &Path, report: &GenerateReport, scale: Scale) {
    let store = open_store(root, report.data_dir.clone());
    // 与应用一致，只注册导入恢复。额外的只读快照仅用于逐项核对旧夹具。
    let mut hooks = BootHooks::new();
    BackupCommands::register_boot_hooks(&mut hooks);
    let boot = store.boot(hooks).unwrap();
    assert!(!boot.import_recovered);
    let lists = if scale.lists == 0 {
        Vec::new()
    } else {
        TodoCommands::open_legacy_snapshot(store.clone())
            .lists()
            .unwrap()
    };
    let notes = NoteCommands::open(store.clone()).unwrap().list();
    let shelves = ShelfCommands::open(store.clone()).unwrap().list().unwrap();

    assert!(
        find_corrupt_files(&report.data_dir).is_empty(),
        "生成的数据不应被隔离"
    );
    for (kind, expected_files) in [
        (CollectionKind::Todos, scale.lists),
        (CollectionKind::Notes, scale.notes),
        (CollectionKind::Shelves, scale.shelves),
    ] {
        let loaded = store.read_collection::<serde_json::Value>(kind).unwrap();
        assert!(loaded.quarantined.is_empty(), "{kind:?} 不应有隔离文件");
        assert_eq!(loaded.files.len(), expected_files, "{kind:?} 文件数不符");
    }

    // 待办清单与条目内容、顺序
    let todo_counts = spread(scale.todos, scale.lists);
    let list_width = digits(scale.lists.max(1));
    let todo_width = digits(scale.todos.max(1));
    assert_eq!(lists.len(), scale.lists);
    let mut next_todo = 1usize;
    let mut total_todos = 0usize;
    for (index, (list, expected_count)) in lists.iter().zip(todo_counts).enumerate() {
        let number = index + 1;
        assert_eq!(list.id, format!("list-{number:0list_width$}"));
        assert_eq!(list.order, i64::try_from(index).unwrap());
        if index == 0 {
            assert_eq!(list.kind, ListKind::Inbox);
            assert_eq!(list.name, "收件箱");
        } else {
            assert_eq!(list.kind, ListKind::Normal);
            assert_eq!(list.name, format!("清单 {number}"));
        }
        assert_eq!(list.items.len(), expected_count);
        for (offset, item) in list.items.iter().enumerate() {
            let todo_number = next_todo + offset;
            assert_eq!(item.id, format!("todo-{todo_number:0todo_width$}"));
            assert_eq!(item.title, format!("待办 {todo_number:0todo_width$}"));
            assert_eq!(item.order, i64::try_from(offset).unwrap());
            assert!(!item.completed);
            assert!(!item.current);
            assert!(item.current_since.is_none());
            assert!(item.deleted_at.is_none());
            assert!(item.origin_list_id.is_none());
            assert!(item.moved_at.is_none());
            assert_eq!(item.revision, 0);
        }
        next_todo += expected_count;
        total_todos += list.items.len();
    }
    assert_eq!(total_todos, scale.todos);

    // 便签内容、时间戳、顺序（全部未置顶且 updatedAt 相同，按 id 升序）
    let note_width = digits(scale.notes.max(1));
    assert_eq!(notes.len(), scale.notes);
    for (index, note) in notes.iter().enumerate() {
        let number = index + 1;
        assert_eq!(note.id, format!("note-{number:0note_width$}"));
        assert_eq!(note.title, format!("便签 {number:0note_width$}"));
        assert_eq!(note.body, expected_note_body(number, scale.note_bytes));
        assert!(note.tags.is_empty());
        assert!(!note.pinned);
        assert_eq!(note.created_at.as_millis(), EXPECTED_TIME_MS);
        assert_eq!(note.updated_at.as_millis(), EXPECTED_TIME_MS);
        assert!(note.deleted_at.is_none());
        assert_eq!(note.revision, 1);
    }

    // 收纳分组与引用内容、时间戳、顺序
    let ref_counts = spread(scale.refs, scale.shelves);
    let shelf_width = digits(scale.shelves.max(1));
    let ref_width = digits(scale.refs.max(1));
    assert_eq!(shelves.len(), scale.shelves);
    let mut next_ref = 1usize;
    let mut total_refs = 0usize;
    for (index, (shelf, expected_count)) in shelves.iter().zip(ref_counts).enumerate() {
        let number = index + 1;
        assert_eq!(shelf.id, format!("shelf-{number:0shelf_width$}"));
        assert_eq!(shelf.name, format!("分组 {number}"));
        assert_eq!(shelf.order, i64::try_from(index).unwrap());
        assert!(shelf.todo_ids.is_empty());
        assert!(shelf.web_refs.is_empty());
        assert_eq!(shelf.refs.len(), expected_count);
        for (offset, item) in shelf.refs.iter().enumerate() {
            let ref_number = next_ref + offset;
            let file_name = format!("ref-{ref_number:0ref_width$}.txt");
            assert_eq!(item.name, file_name);
            assert!(!item.folder);
            assert_eq!(item.added_at, EXPECTED_TIME_MS);
            assert!(Path::new(&item.path).is_file());
        }
        next_ref += expected_count;
        total_refs += shelf.refs.len();
    }
    assert_eq!(total_refs, scale.refs);
    assert!(find_corrupt_files(&report.data_dir).is_empty());

    // 快捷方式与目标文件
    let shortcut_width = digits(scale.shortcuts.max(1));
    let targets_dir = report.shortcuts_dir.join("targets");
    for number in 1..=scale.shortcuts {
        let stem = format!("App {number:0shortcut_width$}");
        assert!(report.shortcuts_dir.join(format!("{stem}.lnk")).is_file());
        assert!(targets_dir.join(format!("{stem}.exe")).is_file());
    }
}
