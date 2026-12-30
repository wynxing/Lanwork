//! #211 退役后防静默覆盖导入/恢复路径测试。
//!
//! 覆盖：
//! - 空待办包导入非空本地历史（写入/删除两个分支均不删除本地清单和 `todo-float.json`）
//! - 同名清单/同 ID 不同标题冲突（保留本机，报告冲突，支持从 ZIP 直接提取）
//! - 包内独有清单不混入非空本地目录
//! - 空库恢复 v0.5.9 包原样取回历史、悬浮窗、旧 `todoId` 与未知字段
//! - 零待办边界（双方均空、包内空清单恢复、本机空清单遇包内非空清单）
//! - 仅有 `todo-float.json` 的非空本地
//! - 收纳与便签按确认范围恢复，导入前原始收纳关联可从精确回滚包取回，不把旧关联错绑
//! - 导入后收纳中指向不存在待办的孤立关联计数
//! - 坏历史（语法损坏、结构异常、非法文件名、损坏 `todo-float.json` / `todo-purge-pending.json` / `shelves/*.json`）直接拒绝，不写盘、不跳过报完整
//! - 既有 `*.corrupt-*` 隔离文件不被删除，本机不视为空，`complete == false`
//! - `import.pending` 精确回滚
//! - 常规导出/手动备份继续包含 `todos/*.json` 和 `todo-float.json`
//! - 现有 `BackupCommands::import` 仍保留原整库替换语义

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lanwork_core::backup::{
    BackupCommands, LegacyConflictKind, LegacyFileConflict, LegacyTodoRestoreDisposition,
    restore_report_text,
};
use lanwork_core::storage::{BootHooks, Store, StorePaths};
use serde_json::Value;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("lanwork-legacy-restore-{nanos}-{seq}"));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn open_store(root: &Path, sub: &str) -> Store {
    let base = root.join(sub);
    Store::open(StorePaths {
        data_dir: base.join("data"),
        cache_dir: base.join("cache"),
        user_profile: base.join("profile"),
        local_app_data: base.join("local"),
    })
    .unwrap()
}

fn write_rel(store: &Store, relative: &str, body: &str) {
    let mut path = store.data_dir().to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn read_rel(store: &Store, relative: &str) -> String {
    let mut path = store.data_dir().to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    std::fs::read_to_string(path).unwrap()
}

fn exists_rel(store: &Store, relative: &str) -> bool {
    let mut path = store.data_dir().to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    path.exists()
}

fn snapshot(data_dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let top = rel.split('/').next().unwrap_or("");
            if matches!(top, "logs" | "backups") {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.is_file() {
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(data_dir, data_dir, &mut out);
    out
}

fn seed_rich_legacy(store: &Store) {
    write_rel(
        store,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","name":"收件箱","kind":"inbox","order":0,"customListMeta":"keep-me","items":[{"id":"t1","title":"本机待办一","completed":false,"extraItem":"val-1"},{"id":"t2","title":"已完成项","completed":true,"everCompleted":true}]}"#,
    );
    write_rel(
        store,
        "todos/work-1.json",
        r#"{"schemaVersion":1,"id":"work-1","name":"工作","order":1,"items":[{"id":"t3","title":"回收站项","completed":false,"deletedAt":1700000000000,"originListId":"work-1"}]}"#,
    );
    write_rel(
        store,
        "todos/life-2.json",
        r#"{"schemaVersion":1,"id":"life-2","name":"生活","order":2,"items":[{"id":"t4","title":"周期项","completed":false,"recurrence":{"kind":"weekly","interval":1}}]}"#,
    );
    write_rel(
        store,
        "todo-float.json",
        r#"{"schemaVersion":1,"floatWindow":{"x":12,"y":34,"width":280,"height":360},"floatShown":true}"#,
    );
    write_rel(
        store,
        "notes/n1.json",
        r#"{"schemaVersion":1,"title":"本机便签","body":"local-note"}"#,
    );
    write_rel(
        store,
        "shelves/s1.json",
        r#"{"schemaVersion":1,"name":"混合收纳","todoIds":["t1","t2"],"noteIds":["n1"],"shelfExtra":"stay"}"#,
    );
    write_rel(
        store,
        "shelves/s2.json",
        r#"{"schemaVersion":1,"name":"旧单关联收纳","todoId":"t4"}"#,
    );
}

#[test]
fn empty_todo_package_preserves_local_history_and_backs_up_shelf_links() {
    let temp = TempDir::new();
    let local = open_store(temp.path(), "local");
    seed_rich_legacy(&local);

    let pkg_src = open_store(temp.path(), "pkg-src");
    write_rel(
        &pkg_src,
        "notes/n2.json",
        r#"{"schemaVersion":1,"title":"包内便签","body":"pkg-note"}"#,
    );
    write_rel(
        &pkg_src,
        "shelves/s1.json",
        r#"{"schemaVersion":1,"name":"仅便签收纳","noteIds":["n2"]}"#,
    );
    let pkg = temp.path().join("notes-shelves-only.zip");
    BackupCommands::open(pkg_src).export(&pkg, 100).unwrap();

    let commands = BackupCommands::open(local.clone());
    let before = snapshot(&local.data_dir());

    // 预览严格只读
    let preview = commands.inspect_preserving_legacy_todos(&pkg).unwrap();
    assert_eq!(snapshot(&local.data_dir()), before);
    assert_eq!(
        preview.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocal
    );
    assert!(preview.legacy.pre_import_shelf_links_changed);
    assert_eq!(preview.legacy.pre_import_shelves_with_todo_links, 2);
    assert!(!preview.legacy.package_has_extractable_todos);
    assert!(preview.legacy.complete);

    let outcome = commands.import_preserving_legacy_todos(&pkg, 2000).unwrap();
    assert_eq!(outcome.legacy, preview.legacy);
    assert!(restore_report_text(&outcome.legacy).contains("已保留本机 4 份历史文件"));
    assert!(restore_report_text(&outcome.legacy).contains("回滚包"));
    assert!(local.read_import_pending().unwrap().is_none());

    // 本地 3 份清单 + todo-float.json 均原字节保留
    for rel in [
        "todos/inbox.json",
        "todos/work-1.json",
        "todos/life-2.json",
        "todo-float.json",
    ] {
        assert_eq!(
            std::fs::read(local.data_dir().join(rel)).unwrap(),
            before[rel],
            "{rel} should be untouched"
        );
    }

    // 便签与收纳按确认范围恢复，未把旧 todoId/todoIds 错绑到导入收纳上
    assert!(!exists_rel(&local, "notes/n1.json"));
    assert!(read_rel(&local, "notes/n2.json").contains("pkg-note"));
    let imported_shelf: Value = serde_json::from_str(&read_rel(&local, "shelves/s1.json")).unwrap();
    assert_eq!(imported_shelf["name"], "仅便签收纳");
    assert!(imported_shelf.get("todoIds").is_none());
    assert!(imported_shelf.get("todoId").is_none());
    assert!(!exists_rel(&local, "shelves/s2.json"));

    // 导入前原始待办与收纳关联（含旧 todoId 与未知字段）可从精确回滚包只读取回
    let rollback_out = temp.path().join("rollback-todos.json");
    let extracted = commands
        .export_legacy_todos_from_package(&outcome.rollback_backup, &rollback_out, 3000)
        .unwrap();
    assert_eq!(extracted.items, 4);
    assert_eq!(extracted.shelf_links, 2);
    let doc: Value = serde_json::from_slice(&std::fs::read(&rollback_out).unwrap()).unwrap();
    assert!(
        doc["shelfLinks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|link| link["legacyTodoId"] == "t4")
    );
}

#[test]
fn colliding_package_preserves_local_reports_conflict_and_allows_zip_extraction() {
    let temp = TempDir::new();
    let local = open_store(temp.path(), "local");
    seed_rich_legacy(&local);

    let pkg_src = open_store(temp.path(), "pkg-src");
    seed_rich_legacy(&pkg_src);
    write_rel(
        &pkg_src,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","name":"收件箱","kind":"inbox","order":0,"items":[{"id":"t1","title":"包内冲突标题","completed":false},{"id":"t2","title":"已完成项","completed":true,"everCompleted":true}]}"#,
    );
    write_rel(
        &pkg_src,
        "todos/pkg-only.json",
        r#"{"schemaVersion":1,"id":"pkg-only","name":"包内独有","order":9,"items":[{"id":"t99","title":"包内独有待办","completed":false}]}"#,
    );
    let pkg = temp.path().join("colliding.zip");
    BackupCommands::open(pkg_src).export(&pkg, 500).unwrap();

    let commands = BackupCommands::open(local.clone());
    let before = snapshot(&local.data_dir());

    let outcome = commands.import_preserving_legacy_todos(&pkg, 2100).unwrap();
    assert_eq!(
        outcome.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts
    );
    assert!(outcome.legacy.package_has_extractable_todos);
    assert_eq!(
        outcome.legacy.conflicts,
        vec![
            LegacyFileConflict {
                file: "todos/inbox.json".to_owned(),
                kind: LegacyConflictKind::DifferentContent,
            },
            LegacyFileConflict {
                file: "todos/pkg-only.json".to_owned(),
                kind: LegacyConflictKind::PackageOnlyNotApplied,
            },
        ]
    );
    assert_eq!(
        outcome.legacy.unchanged_files,
        vec![
            "todo-float.json".to_owned(),
            "todos/life-2.json".to_owned(),
            "todos/work-1.json".to_owned(),
        ]
    );
    assert!(restore_report_text(&outcome.legacy).contains("可直接从备份 ZIP 提取"));

    // 本机原文件未被覆盖，包内独有清单未被混入本机目录
    assert_eq!(
        std::fs::read(local.data_dir().join("todos/inbox.json")).unwrap(),
        before["todos/inbox.json"]
    );
    assert!(read_rel(&local, "todos/inbox.json").contains("本机待办一"));
    assert!(!exists_rel(&local, "todos/pkg-only.json"));

    // 冲突包仍可直接从 ZIP 只读提取，不修改本机数据
    let extracted_path = temp.path().join("pkg-extracted.json");
    let extracted = commands
        .export_legacy_todos_from_package(&pkg, &extracted_path, 2200)
        .unwrap();
    assert_eq!(extracted.items, 5);
    let doc: Value = serde_json::from_slice(&std::fs::read(&extracted_path).unwrap()).unwrap();
    let doc_text = doc.to_string();
    assert!(doc_text.contains("包内冲突标题"));
    assert!(doc_text.contains("包内独有待办"));
    assert!(read_rel(&local, "todos/inbox.json").contains("本机待办一"));
}

#[test]
fn empty_local_restores_v059_package_verbatim_with_legacy_todo_id_and_unknown_fields() {
    let temp = TempDir::new();
    let pkg_src = open_store(temp.path(), "pkg-src");
    seed_rich_legacy(&pkg_src);
    let pkg = temp.path().join("rich-v059.zip");
    BackupCommands::open(pkg_src.clone())
        .export(&pkg, 100)
        .unwrap();

    let empty = open_store(temp.path(), "empty");
    let commands = BackupCommands::open(empty.clone());
    let outcome = commands.import_preserving_legacy_todos(&pkg, 2000).unwrap();

    assert_eq!(
        outcome.legacy.disposition,
        LegacyTodoRestoreDisposition::RestoredFromPackage
    );
    assert_eq!(outcome.legacy.local_todo_items, 0);
    assert_eq!(outcome.legacy.package_todo_items, 4);
    assert!(outcome.legacy.conflicts.is_empty());
    assert!(outcome.legacy.complete);
    assert_eq!(outcome.legacy.orphaned_imported_shelf_todo_links, 0);

    // 逐文件字节一致，含旧 todoId、todo-float.json 和未知字段
    for rel in [
        "todos/inbox.json",
        "todos/work-1.json",
        "todos/life-2.json",
        "todo-float.json",
        "notes/n1.json",
        "shelves/s1.json",
        "shelves/s2.json",
    ] {
        assert_eq!(
            std::fs::read(empty.data_dir().join(rel)).unwrap(),
            std::fs::read(pkg_src.data_dir().join(rel)).unwrap(),
            "{rel} mismatch"
        );
    }
    assert!(read_rel(&empty, "shelves/s2.json").contains("\"todoId\":\"t4\""));
    assert!(read_rel(&empty, "todos/inbox.json").contains("\"customListMeta\":\"keep-me\""));
    assert!(read_rel(&empty, "todos/inbox.json").contains("\"extraItem\":\"val-1\""));
}

#[test]
fn zero_todo_and_float_only_edge_cases() {
    let temp = TempDir::new();

    // 1. 双方均无待办与悬浮窗
    let empty_a = open_store(temp.path(), "empty-a");
    let empty_pkg_src = open_store(temp.path(), "empty-pkg");
    write_rel(
        &empty_pkg_src,
        "notes/n1.json",
        r#"{"schemaVersion":1,"body":"only-note"}"#,
    );
    let empty_pkg = temp.path().join("empty-pkg.zip");
    BackupCommands::open(empty_pkg_src)
        .export(&empty_pkg, 10)
        .unwrap();

    let out = BackupCommands::open(empty_a)
        .import_preserving_legacy_todos(&empty_pkg, 11)
        .unwrap();
    assert_eq!(
        out.legacy.disposition,
        LegacyTodoRestoreDisposition::NoneInEither
    );
    assert!(out.legacy.complete);

    // 2. 空库恢复含零条目的清单文件
    let empty_b = open_store(temp.path(), "empty-b");
    let zero_list_src = open_store(temp.path(), "zero-list-src");
    write_rel(
        &zero_list_src,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","name":"空清单","items":[]}"#,
    );
    let zero_list_pkg = temp.path().join("zero-list.zip");
    BackupCommands::open(zero_list_src)
        .export(&zero_list_pkg, 20)
        .unwrap();

    let out = BackupCommands::open(empty_b.clone())
        .import_preserving_legacy_todos(&zero_list_pkg, 21)
        .unwrap();
    assert_eq!(
        out.legacy.disposition,
        LegacyTodoRestoreDisposition::RestoredFromPackage
    );
    assert_eq!(out.legacy.package_todo_items, 0);
    assert_eq!(
        out.legacy.restored_files,
        vec!["todos/inbox.json".to_owned()]
    );
    assert!(exists_rel(&empty_b, "todos/inbox.json"));

    // 3. 本机只有零条目 inbox.json，遇包内非空 inbox.json -> 保留本机并报冲突
    let non_empty_src = open_store(temp.path(), "non-empty-src");
    write_rel(
        &non_empty_src,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","name":"包内清单","items":[{"id":"t1","title":"不该覆盖","completed":false}]}"#,
    );
    let non_empty_pkg = temp.path().join("non-empty.zip");
    BackupCommands::open(non_empty_src)
        .export(&non_empty_pkg, 30)
        .unwrap();

    let out = BackupCommands::open(empty_b.clone())
        .import_preserving_legacy_todos(&non_empty_pkg, 31)
        .unwrap();
    assert_eq!(
        out.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts
    );
    assert_eq!(out.legacy.conflicts.len(), 1);
    assert_eq!(
        out.legacy.conflicts[0].kind,
        LegacyConflictKind::DifferentContent
    );
    assert!(read_rel(&empty_b, "todos/inbox.json").contains("空清单"));

    // 4. 本机仅有 todo-float.json（无 todos/）-> 不删除、不覆盖、不混入包内 todos/
    let float_only = open_store(temp.path(), "float-only");
    write_rel(
        &float_only,
        "todo-float.json",
        r#"{"schemaVersion":1,"floatWindow":{"x":1,"y":2,"width":200,"height":300}}"#,
    );
    let out_empty = BackupCommands::open(float_only.clone())
        .import_preserving_legacy_todos(&empty_pkg, 40)
        .unwrap();
    assert_eq!(
        out_empty.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocal
    );
    assert!(exists_rel(&float_only, "todo-float.json"));

    let out_non_empty = BackupCommands::open(float_only.clone())
        .import_preserving_legacy_todos(&non_empty_pkg, 41)
        .unwrap();
    assert_eq!(
        out_non_empty.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts
    );
    assert_eq!(
        out_non_empty.legacy.conflicts,
        vec![LegacyFileConflict {
            file: "todos/inbox.json".to_owned(),
            kind: LegacyConflictKind::PackageOnlyNotApplied,
        }]
    );
    assert!(!exists_rel(&float_only, "todos/inbox.json"));
}

#[test]
fn orphaned_imported_shelf_todo_links_are_reported_without_rebinding() {
    let temp = TempDir::new();
    let local = open_store(temp.path(), "local");
    write_rel(
        &local,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","items":[{"id":"local-1","title":"local","completed":false}]}"#,
    );

    let pkg_src = open_store(temp.path(), "pkg-src");
    write_rel(
        &pkg_src,
        "shelves/s1.json",
        r#"{"schemaVersion":1,"name":"导入分组","todoId":"missing-todo"}"#,
    );
    let pkg = temp.path().join("orphan-shelf.zip");
    BackupCommands::open(pkg_src).export(&pkg, 50).unwrap();

    let out = BackupCommands::open(local.clone())
        .import_preserving_legacy_todos(&pkg, 51)
        .unwrap();
    assert_eq!(out.legacy.orphaned_imported_shelf_todo_links, 1);
    assert!(restore_report_text(&out.legacy).contains("1 条未匹配本机历史待办"));
    let shelf = read_rel(&local, "shelves/s1.json");
    assert!(shelf.contains("\"todoId\":\"missing-todo\""));
    assert!(!shelf.contains("local-1"));
}

#[test]
fn malformed_history_is_rejected_without_touching_data_or_pending() {
    let temp = TempDir::new();
    let pkg_src = open_store(temp.path(), "pkg-src");
    write_rel(
        &pkg_src,
        "notes/n1.json",
        r#"{"schemaVersion":1,"body":"new-note"}"#,
    );
    let pkg = temp.path().join("clean.zip");
    BackupCommands::open(pkg_src).export(&pkg, 100).unwrap();

    let bad_local_cases: &[(&str, &str, &str)] = &[
        ("bad-json", "todos/bad.json", r#"{"schemaVersion":1,"#),
        (
            "bad-items",
            "todos/bad.json",
            r#"{"schemaVersion":1,"items":"not-an-array"}"#,
        ),
        (
            "bad-completed",
            "todos/bad.json",
            r#"{"schemaVersion":1,"items":[{"id":"t1","completed":"yes"}]}"#,
        ),
        (
            "bad-deleted-at",
            "todos/bad.json",
            r#"{"schemaVersion":1,"items":[{"id":"t1","deletedAt":"later"}]}"#,
        ),
        ("bad-filename", "todos/ bad.json", r#"{"schemaVersion":1}"#),
        ("bad-float", "todo-float.json", r#"{"schemaVersion":99}"#),
        (
            "bad-purge",
            "todo-purge-pending.json",
            r#"{"schemaVersion":1,"ids":"not-array"}"#,
        ),
        (
            "bad-shelf-todoid",
            "shelves/s1.json",
            r#"{"schemaVersion":1,"todoId":123}"#,
        ),
        (
            "bad-shelf-schema",
            "shelves/s1.json",
            r#"{"schemaVersion":99,"name":"future"}"#,
        ),
    ];

    for (label, rel, content) in bad_local_cases {
        let local = open_store(temp.path(), label);
        write_rel(&local, rel, content);
        let before = snapshot(&local.data_dir());
        let commands = BackupCommands::open(local.clone());
        assert!(
            commands.inspect_preserving_legacy_todos(&pkg).is_err(),
            "preview should reject {label}"
        );
        assert!(
            commands.import_preserving_legacy_todos(&pkg, 200).is_err(),
            "import should reject {label}"
        );
        assert!(local.read_import_pending().unwrap().is_none(), "{label}");
        assert_eq!(snapshot(&local.data_dir()), before, "{label}");
    }

    // 包内结构损坏的历史也直接拒绝
    let bad_pkg_src = open_store(temp.path(), "bad-pkg-src");
    write_rel(
        &bad_pkg_src,
        "todos/bad.json",
        r#"{"schemaVersion":1,"items":"oops"}"#,
    );
    let bad_pkg = temp.path().join("bad-pkg.zip");
    BackupCommands::open(bad_pkg_src)
        .export(&bad_pkg, 300)
        .unwrap();

    let clean_local = open_store(temp.path(), "clean-local");
    write_rel(
        &clean_local,
        "notes/keep.json",
        r#"{"schemaVersion":1,"body":"stay"}"#,
    );
    let before = snapshot(&clean_local.data_dir());
    let commands = BackupCommands::open(clean_local.clone());
    assert!(
        commands
            .import_preserving_legacy_todos(&bad_pkg, 301)
            .is_err()
    );
    assert!(clean_local.read_import_pending().unwrap().is_none());
    assert_eq!(snapshot(&clean_local.data_dir()), before);
}

#[test]
fn quarantined_files_block_silent_restore_and_mark_incomplete() {
    let temp = TempDir::new();
    let local = open_store(temp.path(), "local");
    write_rel(&local, "todos/inbox.json.corrupt-123", "{broken");
    write_rel(&local, "todo-float.json.corrupt-456", "{broken");

    let pkg_src = open_store(temp.path(), "pkg-src");
    seed_rich_legacy(&pkg_src);
    let pkg = temp.path().join("rich.zip");
    BackupCommands::open(pkg_src).export(&pkg, 100).unwrap();

    let commands = BackupCommands::open(local.clone());
    let out = commands.import_preserving_legacy_todos(&pkg, 200).unwrap();
    assert!(!out.legacy.complete);
    assert_eq!(
        out.legacy.quarantined_files,
        vec![
            "todo-float.json.corrupt-456".to_owned(),
            "todos/inbox.json.corrupt-123".to_owned(),
        ]
    );
    assert_eq!(
        out.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts
    );
    assert!(exists_rel(&local, "todos/inbox.json.corrupt-123"));
    assert!(exists_rel(&local, "todo-float.json.corrupt-456"));
    // 未把包内待办或悬浮窗静默混入
    assert!(!exists_rel(&local, "todos/inbox.json"));
    assert!(!exists_rel(&local, "todo-float.json"));
}

#[test]
fn import_pending_exact_rollback_remains_intact() {
    let temp = TempDir::new();
    let local = open_store(temp.path(), "local");
    seed_rich_legacy(&local);
    let before = snapshot(&local.data_dir());

    let commands = BackupCommands::open(local.clone());
    let guard = commands.backup_manual(1000).unwrap();
    local.write_import_pending(&guard).unwrap();

    // 模拟导入中断：修改待办、删除悬浮窗、改动旧收纳、新增文件
    write_rel(
        &local,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","items":[]}"#,
    );
    std::fs::remove_file(local.data_dir().join("todo-float.json")).unwrap();
    write_rel(&local, "notes/extra.json", r#"{"schemaVersion":1}"#);

    let mut hooks = BootHooks::new();
    BackupCommands::register_boot_hooks(&mut hooks);
    let report = local.boot(hooks).unwrap();
    assert!(report.import_recovered);
    assert!(local.read_import_pending().unwrap().is_none());
    assert_eq!(snapshot(&local.data_dir()), before);
}

#[test]
fn legacy_import_keeps_replace_semantics_and_backups_include_todos_and_float() {
    let temp = TempDir::new();
    let local = open_store(temp.path(), "local");
    seed_rich_legacy(&local);

    let commands = BackupCommands::open(local.clone());
    let manual = commands.backup_manual(500).unwrap();
    let exported = temp.path().join("full.zip");
    commands.export(&exported, 501).unwrap();
    let summary_manual = commands
        .export_legacy_todos_from_package(&manual, &temp.path().join("from-manual.json"), 502)
        .unwrap();
    assert_eq!(summary_manual.items, 4);
    let raw_zip = std::fs::read(&exported).unwrap();
    let text = String::from_utf8_lossy(&raw_zip);
    assert!(text.contains("todo-float.json"));
    assert!(text.contains("todos/inbox.json"));

    let empty_pkg_src = open_store(temp.path(), "empty-pkg");
    write_rel(
        &empty_pkg_src,
        "notes/n9.json",
        r#"{"schemaVersion":1,"body":"replace-all"}"#,
    );
    let empty_pkg = temp.path().join("empty.zip");
    BackupCommands::open(empty_pkg_src)
        .export(&empty_pkg, 600)
        .unwrap();

    // 现有 BackupCommands::import 仍保持原整库替换语义
    let preview = commands.inspect(&empty_pkg).unwrap();
    assert_eq!(commands.import(&empty_pkg, 601).unwrap(), preview.overview);
    assert!(!exists_rel(&local, "todos/inbox.json"));
    assert!(!exists_rel(&local, "todo-float.json"));
    assert!(read_rel(&local, "notes/n9.json").contains("replace-all"));

    // 且 import-601.zip 仍保存导入前精确数据
    let rollback_out = temp.path().join("from-replace-rollback.json");
    let recovered = commands
        .export_legacy_todos_from_package(
            &local.backups_dir().join("import-601.zip"),
            &rollback_out,
            602,
        )
        .unwrap();
    assert_eq!(recovered.items, 4);
}

#[test]
fn rollback_backup_never_overwrites_existing_or_source_import_zip() {
    let temp = TempDir::new();
    let local = open_store(temp.path(), "local");
    seed_rich_legacy(&local);

    let pkg_src = open_store(temp.path(), "pkg-src");
    write_rel(
        &pkg_src,
        "notes/n9.json",
        r#"{"schemaVersion":1,"body":"from-same-name-source"}"#,
    );
    let backups_dir = local.backups_dir();
    std::fs::create_dir_all(&backups_dir).unwrap();

    // 1. 预占 import-2000.zip 为旧回滚包（且作为导入源包），验证源字节不变且不覆盖
    let pre_existing = backups_dir.join("import-2000.zip");
    BackupCommands::open(pkg_src)
        .export(&pre_existing, 2000)
        .unwrap();
    let source_bytes = std::fs::read(&pre_existing).unwrap();

    let commands = BackupCommands::open(local.clone());
    let outcome = commands
        .import_preserving_legacy_todos(&pre_existing, 2000)
        .unwrap();
    assert_eq!(std::fs::read(&pre_existing).unwrap(), source_bytes);
    assert_eq!(
        outcome.rollback_backup,
        backups_dir.join("import-2000-1.zip")
    );
    assert!(local.read_import_pending().unwrap().is_none());
    assert!(read_rel(&local, "notes/n9.json").contains("from-same-name-source"));

    // 新生成的 import-2000-1.zip 可完整取回导入前 4 条历史待办与 2 条旧收纳关联
    let extracted_out = temp.path().join("rollback-1.json");
    let extracted = commands
        .export_legacy_todos_from_package(&outcome.rollback_backup, &extracted_out, 2001)
        .unwrap();
    assert_eq!(extracted.items, 4);
    assert_eq!(extracted.shelf_links, 2);

    // 2. 再次同时间戳导入，自动递进到 import-2000-2.zip，且前两份均完好
    let first_rollback_bytes = std::fs::read(&outcome.rollback_backup).unwrap();
    let outcome2 = commands
        .import_preserving_legacy_todos(&pre_existing, 2000)
        .unwrap();
    assert_eq!(std::fs::read(&pre_existing).unwrap(), source_bytes);
    assert_eq!(
        std::fs::read(&outcome.rollback_backup).unwrap(),
        first_rollback_bytes
    );
    assert_eq!(
        outcome2.rollback_backup,
        backups_dir.join("import-2000-2.zip")
    );
    assert!(local.read_import_pending().unwrap().is_none());

    // 3. 模拟使用 import-2000-2.zip 的 import.pending 中断恢复，不破坏预占的 import-2000.zip
    let before_crash = snapshot(&local.data_dir());
    local
        .write_import_pending(&outcome2.rollback_backup)
        .unwrap();
    write_rel(&local, "notes/extra.json", r#"{"schemaVersion":1}"#);
    let mut hooks = BootHooks::new();
    BackupCommands::register_boot_hooks(&mut hooks);
    let report = local.boot(hooks).unwrap();
    assert!(report.import_recovered);
    assert!(local.read_import_pending().unwrap().is_none());
    assert_eq!(snapshot(&local.data_dir()), before_crash);
    assert_eq!(std::fs::read(&pre_existing).unwrap(), source_bytes);
}

#[test]
fn strict_purge_and_float_validation_keeps_optional_unknown_fields_and_tolerant_export() {
    let temp = TempDir::new();
    let pkg_src = open_store(temp.path(), "pkg-src");
    write_rel(
        &pkg_src,
        "notes/n1.json",
        r#"{"schemaVersion":1,"body":"clean"}"#,
    );
    let pkg = temp.path().join("clean.zip");
    BackupCommands::open(pkg_src).export(&pkg, 100).unwrap();

    // 1. todo-purge-pending.json schemaVersion=99：保护导入/预览必须拒绝，且不破坏 #229 宽容只读提取
    let purge_local = open_store(temp.path(), "purge-99");
    write_rel(
        &purge_local,
        "todo-purge-pending.json",
        r#"{"schemaVersion":99,"ids":["abc"]}"#,
    );
    let before = snapshot(&purge_local.data_dir());
    let commands = BackupCommands::open(purge_local.clone());
    assert!(commands.inspect_preserving_legacy_todos(&pkg).is_err());
    assert!(commands.import_preserving_legacy_todos(&pkg, 200).is_err());
    assert!(purge_local.read_import_pending().unwrap().is_none());
    assert_eq!(snapshot(&purge_local.data_dir()), before);
    // #229 只读导出仍保持宽容告警
    let export_out = temp.path().join("legacy-export.json");
    let export_summary = commands.export_legacy_todos(&export_out, 201).unwrap();
    assert_eq!(export_summary.pending_purge_queue_count, 1);

    // 2. todo-float.json 字段类型异常（本地及包内）必须拒绝
    for (label, content) in [
        (
            "float-bad-shown-window",
            r#"{"schemaVersion":1,"floatShown":42,"floatWindow":"bad"}"#,
        ),
        (
            "float-bad-dock",
            r#"{"schemaVersion":1,"floatDock":{"edge":"bottom","offset":1,"collapsed":false}}"#,
        ),
        (
            "float-bad-stack",
            r#"{"schemaVersion":1,"floatStack":{"id":"","index":0,"current":true}}"#,
        ),
    ] {
        let local = open_store(temp.path(), label);
        write_rel(&local, "todo-float.json", content);
        let snap = snapshot(&local.data_dir());
        let cmds = BackupCommands::open(local.clone());
        assert!(
            cmds.inspect_preserving_legacy_todos(&pkg).is_err(),
            "{label}"
        );
        assert!(
            cmds.import_preserving_legacy_todos(&pkg, 300).is_err(),
            "{label}"
        );
        assert!(local.read_import_pending().unwrap().is_none(), "{label}");
        assert_eq!(snapshot(&local.data_dir()), snap, "{label}");
    }

    let bad_float_pkg_src = open_store(temp.path(), "bad-float-pkg-src");
    write_rel(
        &bad_float_pkg_src,
        "todo-float.json",
        r#"{"schemaVersion":1,"floatShown":42,"floatWindow":"bad"}"#,
    );
    let bad_float_pkg = temp.path().join("bad-float.zip");
    BackupCommands::open(bad_float_pkg_src)
        .export(&bad_float_pkg, 301)
        .unwrap();
    let clean = open_store(temp.path(), "clean-for-bad-float-pkg");
    assert!(
        BackupCommands::open(clean)
            .import_preserving_legacy_todos(&bad_float_pkg, 302)
            .is_err()
    );

    // 3. 缺省可选字段与未知扩展字段仍允许通过并原样保留
    let ext_local = open_store(temp.path(), "ext-ok");
    write_rel(
        &ext_local,
        "todo-purge-pending.json",
        r#"{"schemaVersion":1,"customPurgeExt":true}"#,
    );
    write_rel(
        &ext_local,
        "todo-float.json",
        r#"{"schemaVersion":1,"customFloatExt":{"keep":1}}"#,
    );
    let ext_out = BackupCommands::open(ext_local.clone())
        .import_preserving_legacy_todos(&pkg, 310)
        .unwrap();
    assert!(ext_out.legacy.complete);
    assert!(read_rel(&ext_local, "todo-float.json").contains("\"customFloatExt\":{\"keep\":1}"));
}

#[test]
fn conflicting_same_id_shelf_links_and_float_only_conflict_messages() {
    let temp = TempDir::new();

    // 1. 同 ID 不同标题 + 包内收纳引用该 ID（本机收纳已移除 todoIds）
    let local = open_store(temp.path(), "same-id-local");
    write_rel(
        &local,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","items":[{"id":"i1a2c1e09045-6","title":"本机修改标题","completed":false}]}"#,
    );
    write_rel(
        &local,
        "shelves/s19b6a1f61001.json",
        r#"{"schemaVersion":1,"name":"收纳一组"}"#,
    );

    let pkg_src = open_store(temp.path(), "same-id-pkg");
    write_rel(
        &pkg_src,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","items":[{"id":"i1a2c1e09045-6","title":"包内原始标题","completed":false}]}"#,
    );
    write_rel(
        &pkg_src,
        "shelves/s19b6a1f61001.json",
        r#"{"schemaVersion":1,"name":"收纳一组","todoIds":["i1a2c1e09045-6"]}"#,
    );
    let pkg = temp.path().join("same-id.zip");
    BackupCommands::open(pkg_src).export(&pkg, 400).unwrap();

    let out = BackupCommands::open(local.clone())
        .import_preserving_legacy_todos(&pkg, 401)
        .unwrap();
    assert_eq!(
        out.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts
    );
    assert_eq!(out.legacy.orphaned_imported_shelf_todo_links, 0);
    assert_eq!(out.legacy.uncertain_imported_shelf_todo_links, 1);
    assert_eq!(
        out.legacy.uncertain_imported_shelf_todo_link_files,
        vec!["shelves/s19b6a1f61001.json".to_owned()]
    );
    let msg = restore_report_text(&out.legacy);
    assert!(msg.contains("同 ID 内容不同或来源不确定"), "{msg}");
    assert!(msg.contains("对照原包核对"), "{msg}");
    // 包内收纳原字节保留，未重写；本机待办未覆盖
    assert!(read_rel(&local, "shelves/s19b6a1f61001.json").contains("i1a2c1e09045-6"));
    assert!(read_rel(&local, "todos/inbox.json").contains("本机修改标题"));

    // 2. 包内收纳引用了本机碰巧存在的 ID，但包内本身未定义该待办 -> 来源不确定
    let src_no_todo = open_store(temp.path(), "src-no-todo");
    write_rel(
        &src_no_todo,
        "shelves/s19b6a1f61001.json",
        r#"{"schemaVersion":1,"name":"无待办包的收纳","todoIds":["i1a2c1e09045-6"]}"#,
    );
    let pkg_no_todo = temp.path().join("no-todo-shelf.zip");
    BackupCommands::open(src_no_todo)
        .export(&pkg_no_todo, 402)
        .unwrap();
    let out_uncertain = BackupCommands::open(local)
        .import_preserving_legacy_todos(&pkg_no_todo, 403)
        .unwrap();
    assert_eq!(out_uncertain.legacy.orphaned_imported_shelf_todo_links, 0);
    assert_eq!(out_uncertain.legacy.uncertain_imported_shelf_todo_links, 1);

    // 3. 仅 todo-float.json 冲突时，不提示可从 ZIP 提取历史待办 JSON
    let float_local = open_store(temp.path(), "float-conflict-local");
    write_rel(
        &float_local,
        "todo-float.json",
        r#"{"schemaVersion":1,"floatWindow":{"x":10,"y":20,"width":200,"height":300}}"#,
    );
    let float_pkg_src = open_store(temp.path(), "float-conflict-pkg");
    write_rel(
        &float_pkg_src,
        "todo-float.json",
        r#"{"schemaVersion":1,"floatWindow":{"x":99,"y":88,"width":200,"height":300}}"#,
    );
    let float_pkg = temp.path().join("float-conflict.zip");
    BackupCommands::open(float_pkg_src)
        .export(&float_pkg, 410)
        .unwrap();
    let out_float = BackupCommands::open(float_local.clone())
        .import_preserving_legacy_todos(&float_pkg, 411)
        .unwrap();
    assert_eq!(
        out_float.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts
    );
    assert!(!out_float.legacy.package_has_extractable_todos);
    let float_msg = restore_report_text(&out_float.legacy);
    assert!(!float_msg.contains("可直接从备份 ZIP 提取"), "{float_msg}");
    assert!(float_msg.contains("不含可提取的历史待办"), "{float_msg}");
    assert!(read_rel(&float_local, "todo-float.json").contains("\"x\":10"));
}
