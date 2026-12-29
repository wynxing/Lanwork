//! 校验 `lanwork-fixture` 生成的数据能被生产服务原样读回、顺序一致且零隔离。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lanwork_core::notes::NoteCommands;
use lanwork_core::shelves::ShelfCommands;
use lanwork_core::storage::{CollectionKind, Store, StorePaths};
use lanwork_core::todos::{ListKind, TodoCommands};
use lanwork_fixture::{GenerateRequest, Scale, generate};

const EXPECTED_TIME_MS: i64 = 1_767_225_600_000;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "lanwork-fixture-compat-{label}-{nanos}-{seq}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn open_store(root: &Path, data_dir: PathBuf) -> Store {
    Store::open(StorePaths {
        data_dir,
        cache_dir: root.join("cache"),
        user_profile: root.join("profile"),
        local_app_data: root.join("local"),
    })
    .unwrap()
}

fn spread(total: usize, buckets: usize) -> Vec<usize> {
    if buckets == 0 {
        return Vec::new();
    }
    let base = total / buckets;
    let extra = total % buckets;
    (0..buckets)
        .map(|index| base + usize::from(index < extra))
        .collect()
}

fn digits(value: usize) -> usize {
    value.to_string().len().max(4)
}

fn expected_note_body(index: usize, bytes: usize) -> String {
    let mut body = format!("note-{index}\n");
    if body.len() >= bytes {
        body.truncate(bytes);
        return body;
    }
    body.push_str(&"x".repeat(bytes - body.len()));
    body
}

fn find_corrupt_files(dir: &Path) -> Vec<PathBuf> {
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

fn assert_fixture_loads_cleanly(label: &str, scale: Scale) {
    let temp = TempDir::new(label);
    let report = generate(&GenerateRequest {
        out: temp.path.join("fixture"),
        scale,
        user_profile: Some(temp.path.join("profile")),
    })
    .unwrap();

    let store = open_store(&temp.path, report.data_dir.clone());
    let todos = TodoCommands::open(store.clone());
    let boot = todos.boot().unwrap();
    assert!(!boot.import_recovered);
    let lists = todos.lists().unwrap();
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

#[test]
fn fixture_loads_through_core_services_with_expected_order_and_zero_quarantine() {
    assert_fixture_loads_cleanly(
        "small",
        Scale {
            todos: 25,
            lists: 3,
            notes: 12,
            note_bytes: 2048,
            shelves: 4,
            refs: 17,
            shortcuts: 5,
        },
    );
}

#[test]
fn legacy_string_timestamps_are_still_quarantined() {
    let temp = TempDir::new("legacy-quarantine");
    let data_dir = temp.path.join("data");
    fs::create_dir_all(data_dir.join("notes")).unwrap();
    fs::create_dir_all(data_dir.join("shelves")).unwrap();
    fs::write(
        data_dir.join("notes/note-0001.json"),
        r#"{
  "schemaVersion": 1,
  "id": "note-0001",
  "title": "旧时间戳便签",
  "body": "body",
  "tags": [],
  "pinned": false,
  "createdAt": "2026-01-01T00:00:00Z",
  "updatedAt": "2026-01-01T00:00:00Z",
  "deletedAt": null,
  "revision": 1
}"#,
    )
    .unwrap();
    fs::write(
        data_dir.join("shelves/shelf-0001.json"),
        r#"{
  "schemaVersion": 1,
  "id": "shelf-0001",
  "name": "旧时间戳分组",
  "sort": 0,
  "todoId": null,
  "refs": [
    {
      "path": "/tmp/ref-0001.txt",
      "name": "ref-0001.txt",
      "folder": false,
      "addedAt": "2026-01-01T00:00:00Z"
    }
  ]
}"#,
    )
    .unwrap();

    let store = open_store(&temp.path, data_dir.clone());
    let notes = NoteCommands::open(store.clone()).unwrap();
    let shelves = ShelfCommands::open(store).unwrap();
    assert!(notes.list().is_empty());
    assert!(shelves.list().unwrap().is_empty());
    assert_eq!(find_corrupt_files(&data_dir.join("notes")).len(), 1);
    assert_eq!(find_corrupt_files(&data_dir.join("shelves")).len(), 1);
}

#[test]
#[ignore = "协议全规模校验（10000 待办 / 1000 便签 / 1000 引用 / 5000 快捷方式），按需运行"]
fn protocol_scale_fixture_loads_with_zero_quarantine() {
    assert_fixture_loads_cleanly("protocol", Scale::protocol());
}
