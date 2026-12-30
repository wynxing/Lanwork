//! 绑定预览的受保护恢复与界面状态机端到端集成测试（#211）。
//! 全部使用隔离临时目录，不触碰外部夹具原件。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lanwork_core::backup::{BackupCommands, LegacyTodoRestoreDisposition};
use lanwork_core::panel::{SafeImportConfirmOutcome, SafeImportError, SafeImportState};
use lanwork_core::storage::{Store, StorePaths};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "lanwork-safe-restore-flow-{tag}-{nanos}-{}",
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_store(root: &Path, name: &str) -> Store {
    Store::open(StorePaths {
        data_dir: root.join(name),
        cache_dir: root.join(format!("{name}-cache")),
        user_profile: root.join(format!("{name}-profile")),
        local_app_data: root.join(format!("{name}-local")),
    })
    .unwrap()
}

fn write_json(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn todo_list_json(id: &str, name: &str, item_id: &str, title: &str) -> String {
    format!(
        r#"{{"schemaVersion":1,"id":"{id}","name":"{name}","items":[{{"id":"{item_id}","title":"{title}","completed":false,"deletedAt":null}}]}}"#
    )
}

fn note_json(id: &str, title: &str) -> String {
    format!(r#"{{"schemaVersion":1,"id":"{id}","title":"{title}","body":"正文"}}"#)
}

fn shelf_json(id: &str, name: &str, todo_ids: &[&str]) -> String {
    let ids = todo_ids
        .iter()
        .map(|tid| format!("\"{tid}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(r#"{{"schemaVersion":1,"id":"{id}","name":"{name}","items":[],"todoIds":[{ids}]}}"#)
}

#[test]
fn package_swap_rejects_without_writes_and_repreview_succeeds() {
    let temp = TempDir::new("swap");
    let src_rich = open_store(&temp.0, "src-rich");
    write_json(
        &src_rich.data_dir().join("todos/inbox.json"),
        &todo_list_json("inbox", "收件箱", "t-1", "包内旧待办"),
    );
    write_json(
        &src_rich.data_dir().join("notes/n1.json"),
        &note_json("n1", "包内便签"),
    );
    let rich_zip = temp.0.join("rich.zip");
    BackupCommands::open(src_rich)
        .export(&rich_zip, 1000)
        .unwrap();

    let src_empty = open_store(&temp.0, "src-empty");
    let empty_zip = temp.0.join("empty.zip");
    BackupCommands::open(src_empty)
        .export(&empty_zip, 2000)
        .unwrap();

    let local = open_store(&temp.0, "local");
    write_json(
        &local.data_dir().join("notes/keep.json"),
        &note_json("keep", "本机便签"),
    );
    write_json(
        &local.data_dir().join("todos/inbox.json"),
        &todo_list_json("inbox", "收件箱", "t-local", "本机待办"),
    );

    let pkg_path = temp.0.join("selected.zip");
    std::fs::copy(&rich_zip, &pkg_path).unwrap();

    let backup = BackupCommands::open(local.clone());
    let mut state = SafeImportState::default();
    let seq1 = state.begin_prepare();
    let conf1 = backup
        .prepare_import_preserving_legacy_todos(&pkg_path)
        .unwrap();
    assert!(state.finish_prepare(
        seq1,
        local.data_dir(),
        &local.data_dir(),
        pkg_path.clone(),
        Ok(conf1),
    ));
    assert!(state.is_confirming());
    let preview_text: String = state
        .view()
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(preview_text.contains("将保留本机 1 份历史文件"));
    assert!(preview_text.contains("todos/inbox.json"));

    // 预览后同路径包被替换为空包。
    std::fs::copy(&empty_zip, &pkg_path).unwrap();
    let (cseq, cpath, cdir, cconf) = state.begin_confirm().unwrap();
    let err = backup
        .confirm_import_preserving_legacy_todos(&cpath, &cconf, 3000)
        .unwrap_err();
    let ui_err = SafeImportError::from_backup_error(&err, &cdir);
    assert!(ui_err.stale_preview);
    assert!(!ui_err.message.contains(&temp.0.display().to_string()));
    assert_eq!(
        state.finish_confirm(cseq, cdir, &local.data_dir(), Err(ui_err), None),
        SafeImportConfirmOutcome::Rejected {
            stale_preview: true,
            local_changed: false,
        }
    );
    assert!(!state.is_confirming(), "预览失效后必须清除待确认凭据");
    assert_eq!(state.view().status, "导入失败");
    assert!(!local.data_dir().join("import.pending").exists());
    let zips: Vec<_> = std::fs::read_dir(local.backups_dir())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "zip"))
        .collect();
    assert!(zips.is_empty(), "拒绝时不创建回滚包：{zips:?}");
    assert!(local.data_dir().join("notes/keep.json").exists());

    // 回到重新预览后正常执行。
    let seq2 = state.begin_prepare();
    let conf2 = backup
        .prepare_import_preserving_legacy_todos(&pkg_path)
        .unwrap();
    assert!(state.finish_prepare(
        seq2,
        local.data_dir(),
        &local.data_dir(),
        pkg_path,
        Ok(conf2),
    ));
    let (cseq2, cpath2, cdir2, cconf2) = state.begin_confirm().unwrap();
    let out2 = backup
        .confirm_import_preserving_legacy_todos(&cpath2, &cconf2, 4000)
        .unwrap();
    assert_eq!(
        out2.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocal
    );
    assert_eq!(
        state.finish_confirm(cseq2, cdir2, &local.data_dir(), Ok(out2), None),
        SafeImportConfirmOutcome::Applied { invalid: false }
    );
    let view = state.view();
    assert_eq!(view.status, "导入完成");
    assert!(!view.result_error);
    assert!(view.result.contains("回滚包：backups/import-4000.zip"));
    assert!(!view.result.contains(&temp.0.display().to_string()));
    assert!(local.data_dir().join("todos/inbox.json").exists());
}

#[test]
fn empty_db_restore_collision_shows_actual_suffixed_rollback_name() {
    let temp = TempDir::new("collision");
    let src = open_store(&temp.0, "src");
    write_json(
        &src.data_dir().join("todos/inbox.json"),
        &todo_list_json("inbox", "收件箱", "t-1", "旧待办"),
    );
    write_json(
        &src.data_dir().join("todo-float.json"),
        r#"{"schemaVersion":1,"floatShown":false}"#,
    );
    write_json(
        &src.data_dir().join("notes/n1.json"),
        &note_json("n1", "恢复便签"),
    );
    let pkg = temp.0.join("export.zip");
    BackupCommands::open(src).export(&pkg, 1000).unwrap();

    let empty = open_store(&temp.0, "empty");
    // 预置同名回滚包触发 -1 后缀递增。
    write_json(&empty.backups_dir().join("import-5000.zip"), "existing");

    let backup = BackupCommands::open(empty.clone());
    let mut state = SafeImportState::default();
    let seq = state.begin_prepare();
    let conf = backup.prepare_import_preserving_legacy_todos(&pkg).unwrap();
    state.finish_prepare(seq, empty.data_dir(), &empty.data_dir(), pkg, Ok(conf));
    assert!(
        state
            .view()
            .lines
            .iter()
            .any(|l| l.text.contains("空库恢复：将从备份恢复 2 份历史文件"))
    );

    let (cseq, cpath, cdir, cconf) = state.begin_confirm().unwrap();
    let out = backup
        .confirm_import_preserving_legacy_todos(&cpath, &cconf, 5000)
        .unwrap();
    assert_eq!(
        out.legacy.disposition,
        LegacyTodoRestoreDisposition::RestoredFromPackage
    );
    assert!(out.rollback_backup.ends_with("import-5000-1.zip"));
    assert_eq!(
        state.finish_confirm(cseq, cdir, &empty.data_dir(), Ok(out), None),
        SafeImportConfirmOutcome::Applied { invalid: false }
    );
    let view = state.view();
    assert_eq!(view.status, "导入完成");
    assert!(view.result.contains("回滚包：backups/import-5000-1.zip"));
    assert!(!view.result.contains(&temp.0.display().to_string()));
    assert!(empty.data_dir().join("todos/inbox.json").exists());
    assert!(empty.data_dir().join("notes/n1.json").exists());
}

#[test]
fn conflicts_shelf_links_and_quarantine_surface_before_and_after_confirm() {
    let temp = TempDir::new("conflicts");
    let src = open_store(&temp.0, "src");
    write_json(
        &src.data_dir().join("todos/inbox.json"),
        &todo_list_json("inbox", "收件箱", "shared-id", "包内标题"),
    );
    write_json(
        &src.data_dir().join("todos/pkg-only.json"),
        &todo_list_json("pkg-only", "包内清单", "p-1", "独有待办"),
    );
    write_json(
        &src.data_dir().join("shelves/s1.json"),
        &shelf_json("s1", "收纳一", &["shared-id", "missing-id"]),
    );
    let pkg = temp.0.join("pkg.zip");
    BackupCommands::open(src).export(&pkg, 1000).unwrap();

    let local = open_store(&temp.0, "local");
    write_json(
        &local.data_dir().join("todos/inbox.json"),
        &todo_list_json("inbox", "收件箱", "shared-id", "本机不同标题"),
    );
    write_json(
        &local.data_dir().join("todos/broken.json.corrupt-1"),
        "{bad json",
    );
    write_json(
        &local.data_dir().join("shelves/s1.json"),
        &shelf_json("s1", "收纳一", &["local-only-id"]),
    );

    let backup = BackupCommands::open(local.clone());
    let mut state = SafeImportState::default();
    let seq = state.begin_prepare();
    let conf = backup.prepare_import_preserving_legacy_todos(&pkg).unwrap();
    state.finish_prepare(seq, local.data_dir(), &local.data_dir(), pkg, Ok(conf));

    let preview_joined: String = state
        .view()
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "内容不同，将跳过 1 份：todos/inbox.json",
        "仅备份中有，将跳过 1 份：todos/pkg-only.json",
        "确认后可从备份 ZIP 提取历史待办",
        "将覆盖 1 个旧收纳的待办关联（shelves/s1.json），可从回滚包取回",
        "导入后有 1 条收纳关联无对应本机待办",
        "导入后有 1 条收纳关联不确定或内容不同（shelves/s1.json）",
        "隔离文件 1 份（不完整），将原样保留：todos/broken.json.corrupt-1",
    ] {
        assert!(
            preview_joined.contains(expected),
            "预览缺少 {expected}：{preview_joined}"
        );
    }

    let (cseq, cpath, cdir, cconf) = state.begin_confirm().unwrap();
    let out = backup
        .confirm_import_preserving_legacy_todos(&cpath, &cconf, 6000)
        .unwrap();
    assert_eq!(
        state.finish_confirm(cseq, cdir, &local.data_dir(), Ok(out), None),
        SafeImportConfirmOutcome::Applied { invalid: false }
    );
    let view = state.view();
    assert_eq!(view.status, "已导入（不完整）");
    assert!(view.result_error);
    for expected in [
        "已保留本机 1 份历史文件",
        "内容不同，已跳过 1 份：todos/inbox.json",
        "仅备份中有，已跳过 1 份：todos/pkg-only.json",
        "已覆盖 1 个旧收纳的待办关联（shelves/s1.json），可从回滚包取回",
        "导入收纳有 1 条关联无对应本机待办",
        "导入收纳有 1 条关联不确定或内容不同（shelves/s1.json）",
        "隔离文件 1 份（不完整），已原样保留：todos/broken.json.corrupt-1",
        "回滚包：backups/import-6000.zip",
    ] {
        assert!(
            view.result.contains(expected),
            "结果缺少 {expected}：{}",
            view.result
        );
    }
    assert!(
        view.result_lines
            .iter()
            .any(|l| !l.warning && l.text == "已保留本机 1 份历史文件")
    );
    assert!(
        view.result_lines
            .iter()
            .any(|l| !l.warning && l.text == "回滚包：backups/import-6000.zip")
    );
    assert!(
        view.result_lines
            .iter()
            .any(|l| !l.warning && l.text == "可从备份 ZIP 提取历史待办")
    );
    assert!(
        view.result_lines
            .iter()
            .any(|l| l.warning && l.text.starts_with("仅备份中有，已跳过 1 份："))
    );
    assert!(
        view.result_lines
            .iter()
            .any(|l| l.warning && l.text.starts_with("隔离文件 1 份（不完整）"))
    );
    assert!(!view.result.contains(&temp.0.display().to_string()));
    assert!(
        local
            .data_dir()
            .join("todos/broken.json.corrupt-1")
            .exists()
    );
    assert!(!local.data_dir().join("todos/pkg-only.json").exists());
}

#[test]
fn panel_upgrade_keeps_expired_trash_and_links_on_import_reload_and_reboot() {
    use lanwork_core::{shelves::ShelfCommands, storage::BootHooks, todos::TodoCommands};
    let temp = TempDir::new("no-purge");
    let src = open_store(&temp.0, "source");
    let legacy = todo_list_json("inbox", "旧收件箱", "t-1", "历史条目").replace("null", "1");
    let links = shelf_json("s1", "资料", &["t-1"]);
    write_json(&src.data_dir().join("todos/inbox.json"), &legacy);
    write_json(&src.data_dir().join("shelves/s1.json"), &links);
    let zip = temp.0.join("old.zip");
    BackupCommands::open(src).export(&zip, 1000).unwrap();
    for first in [true, false] {
        let store = open_store(&temp.0, "live");
        let mut hooks = BootHooks::new();
        BackupCommands::register_boot_hooks(&mut hooks);
        store.boot(hooks).unwrap();
        let _shelves = ShelfCommands::open(store.clone()).unwrap();
        let snapshot = TodoCommands::open_legacy_snapshot(store.clone());
        let backup = BackupCommands::open(store.clone());
        let dir = store.data_dir();
        if first {
            assert!(snapshot.lists().unwrap().is_empty());
            assert!(!dir.join("todos/inbox.json").exists());
            let conf = backup.prepare_import_preserving_legacy_todos(&zip).unwrap();
            let out = backup
                .confirm_import_preserving_legacy_todos(&zip, &conf, 5000)
                .unwrap();
            assert_eq!(
                out.legacy.disposition,
                LegacyTodoRestoreDisposition::RestoredFromPackage
            );
        }
        assert_eq!(snapshot.lists().unwrap()[0].items[0].deleted_at, Some(1));
        let counts = backup.inspect_legacy_todos().unwrap();
        assert_eq!(
            (counts.items, counts.trashed_items, counts.shelf_links),
            (1, 1, 1)
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("todos/inbox.json")).unwrap(),
            legacy
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("shelves/s1.json")).unwrap(),
            links
        );
        assert!(!dir.join("todo-purge-pending.json").exists());
        assert!(!dir.join("import.pending").exists());
    }
}

#[test]
fn legacy_snapshot_never_quarantines_unreadable_or_future_lists() {
    use lanwork_core::{storage::BootHooks, todos::TodoCommands};
    let temp = TempDir::new("passive");
    let store = open_store(&temp.0, "data");
    let dir = store.data_dir().join("todos");
    let files = [
        ("bad.json", "{"),
        (
            "future.json",
            r#"{"schemaVersion":99,"id":"future","name":"x"}"#,
        ),
        ("wrong.json", r#"{"id":"other","name":"x"}"#),
    ];
    for (name, text) in files {
        write_json(&dir.join(name), text);
    }
    let mut hooks = BootHooks::new();
    BackupCommands::register_boot_hooks(&mut hooks);
    store.boot(hooks).unwrap();
    let snapshot = TodoCommands::open_legacy_snapshot(store);
    assert!(snapshot.lists().unwrap().is_empty());
    for (name, text) in files {
        assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), text);
    }
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), files.len());
}

#[test]
fn legacy_single_link_with_null_array_survives_live_restore_and_reopen() {
    use lanwork_core::{shelves::ShelfCommands, storage::BootHooks};
    let temp = TempDir::new("null-links");
    let src = open_store(&temp.0, "source");
    let raw = r#"{"schemaVersion":1,"id":"s1","name":"资料","todoId":"t1","todoIds":null,"noteIds":["n1"]}"#;
    write_json(&src.data_dir().join("shelves/s1.json"), raw);
    write_json(
        &src.data_dir().join("todos/old.json"),
        &todo_list_json("old", "旧清单", "t1", "记录"),
    );
    let zip = temp.0.join("old.zip");
    BackupCommands::open(src).export(&zip, 1000).unwrap();
    for first in [true, false] {
        let live = open_store(&temp.0, "live");
        let mut hooks = BootHooks::new();
        BackupCommands::register_boot_hooks(&mut hooks);
        live.boot(hooks).unwrap();
        let shelves = ShelfCommands::open(live.clone()).unwrap();
        let backup = BackupCommands::open(live.clone());
        if first {
            let preview = backup.prepare_import_preserving_legacy_todos(&zip).unwrap();
            backup
                .confirm_import_preserving_legacy_todos(&zip, &preview, 6000)
                .unwrap();
        }
        let groups = shelves.list().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].todo_ids, ["t1"]);
        assert_eq!(groups[0].note_ids, ["n1"]);
        assert_eq!(
            std::fs::read_to_string(live.data_dir().join("shelves/s1.json")).unwrap(),
            raw
        );
        let report = backup.inspect_legacy_todos().unwrap();
        assert!(report.complete);
        assert_eq!(report.shelf_links, 1);
    }
}

#[test]
fn unreadable_shelf_in_zip_is_rejected_before_changes_but_links_remain_extractable() {
    let temp = TempDir::new("bad-shelf");
    let source = open_store(&temp.0, "source");
    let raw = r#"{"schemaVersion":1,"name":"资料","todoId":"t1","refs":42}"#;
    write_json(&source.data_dir().join("shelves/s1.json"), raw);
    let zip = temp.0.join("invalid.zip");
    BackupCommands::open(source).export(&zip, 1000).unwrap();
    let live = open_store(&temp.0, "live");
    let backup = BackupCommands::open(live.clone());
    let original = live.data_dir().join("shelves/s2.json");
    write_json(&original, r#"{"name":"原组"}"#);
    assert!(backup.prepare_import_preserving_legacy_todos(&zip).is_err());
    assert!(backup.import_preserving_legacy_todos(&zip, 2000).is_err());
    assert_eq!(
        std::fs::read_to_string(original).unwrap(),
        r#"{"name":"原组"}"#
    );
    assert!(!live.data_dir().join("import.pending").exists());
    assert!(!live.backups_dir().join("import-2000.zip").exists());
    let target = temp.0.join("links.json");
    backup
        .export_legacy_todos_from_package(&zip, &target, 2001)
        .unwrap();
    assert!(std::fs::read_to_string(target).unwrap().contains("t1"));
}
