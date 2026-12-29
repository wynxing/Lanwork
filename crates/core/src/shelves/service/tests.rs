use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::shelves::{IncomingRef, IncomingWeb};
use crate::storage::{DocumentId, Store, StorePaths};
use crate::todos::TodoNotice;

use super::ShelfService;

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
        let path = std::env::temp_dir().join(format!("lanwork-shelf-unit-{nanos}-{seq}"));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn service() -> (TempDir, Store, ShelfService) {
    let temp = TempDir::new();
    let store = Store::open(StorePaths {
        data_dir: temp.path.join("data"),
        cache_dir: temp.path.join("cache"),
        user_profile: temp.path.join("profile"),
        local_app_data: temp.path.join("local"),
    })
    .unwrap();
    let service = ShelfService::open_at(store.clone(), || 10).unwrap();
    (temp, store, service)
}

#[test]
fn second_write_failure_restores_the_first_group() {
    let (_temp, store, service) = service();
    let first = service.create_group("甲").unwrap();
    let second = service.create_group("乙").unwrap();
    service.link_todo(&first.id, "todo-a").unwrap();
    service.link_todo(&second.id, "todo-a").unwrap();
    let first_path = store
        .document_path(&DocumentId::Shelf(first.id.clone()))
        .unwrap();
    let second_path = store
        .document_path(&DocumentId::Shelf(second.id.clone()))
        .unwrap();
    let first_before = std::fs::read(&first_path).unwrap();
    let second_before = std::fs::read(&second_path).unwrap();
    let rx = store.subscribe();
    service.fail_next_write_at(1);
    let err = service.unlink_todo_everywhere("todo-a").unwrap_err();
    assert!(err.to_string().contains("写入失败"), "{err}");
    assert_eq!(
        service.get(&first.id).unwrap().todo_ids,
        ["todo-a".to_owned()]
    );
    assert_eq!(
        service.get(&second.id).unwrap().todo_ids,
        ["todo-a".to_owned()]
    );
    assert_eq!(std::fs::read(&first_path).unwrap(), first_before);
    assert_eq!(std::fs::read(&second_path).unwrap(), second_before);
    assert!(rx.try_recv().is_err());
}

#[test]
fn failed_web_write_does_not_leave_a_group() {
    let (_temp, store, service) = service();
    let rx = store.subscribe();
    service.fail_next_write_at(0);
    let err = service
        .add_web_refs(
            None,
            &[IncomingWeb {
                url: "https://example.com/a".to_owned(),
                title: "页".to_owned(),
            }],
        )
        .unwrap_err();
    assert!(err.to_string().contains("写入失败"), "{err}");
    assert!(service.list().unwrap().is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn moving_refs_relocates_paths_and_web_pages_without_touching_the_file() {
    let (temp, store, service) = service();
    let file = temp.path.join("note.txt");
    std::fs::write(&file, b"keep").unwrap();
    let source = service.create_group("甲").unwrap();
    let target = service.create_group("乙").unwrap();
    let other = service.create_group("丙").unwrap();
    let path = file.to_str().unwrap().to_owned();
    service
        .add_refs(
            Some(&source.id),
            &[IncomingRef {
                path: path.clone(),
                folder: false,
            }],
        )
        .unwrap();
    service
        .add_refs(
            Some(&target.id),
            &[IncomingRef {
                path: path.clone(),
                folder: false,
            }],
        )
        .unwrap();
    service
        .add_web_refs(
            Some(&source.id),
            &[IncomingWeb {
                url: "https://Example.com/a/".to_owned(),
                title: "页".to_owned(),
            }],
        )
        .unwrap();
    let rx = store.subscribe();
    let same = service
        .move_refs(&source.id, &source.id, std::slice::from_ref(&path), &[])
        .unwrap();
    assert_eq!(same.moved, 0);
    assert!(rx.try_recv().is_err(), "同一分组不写盘");

    let moved = service
        .move_refs(
            &source.id,
            &other.id,
            std::slice::from_ref(&path),
            &["https://example.com/a".to_owned()],
        )
        .unwrap();
    assert_eq!(moved.moved, 2);
    assert!(moved.source.refs.is_empty());
    assert!(moved.source.web_refs.is_empty());
    assert_eq!(moved.target.refs.len(), 1);
    assert_eq!(moved.target.web_refs.len(), 1);
    assert_eq!(moved.target.web_refs[0].title, "页");
    assert_eq!(service.get(&target.id).unwrap().refs.len(), 1);
    assert_eq!(std::fs::read(&file).unwrap(), b"keep");

    let collapsed = service
        .move_refs(&target.id, &other.id, &[path], &[])
        .unwrap();
    assert_eq!(collapsed.moved, 1);
    assert!(collapsed.source.refs.is_empty());
    assert_eq!(
        collapsed.target.refs.len(),
        1,
        "目标里已有同一路径时不留第二条"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"keep");
}

#[test]
fn a_failed_move_leaves_both_groups_unchanged() {
    let (_temp, store, service) = service();
    let source = service.create_group("甲").unwrap();
    let target = service.create_group("乙").unwrap();
    service
        .add_web_refs(
            Some(&source.id),
            &[IncomingWeb {
                url: "https://example.com/a".to_owned(),
                title: "页".to_owned(),
            }],
        )
        .unwrap();
    let rx = store.subscribe();
    service.fail_next_write_at(1);
    let err = service
        .move_refs(
            &source.id,
            &target.id,
            &[],
            &["https://example.com/a".to_owned()],
        )
        .unwrap_err();
    assert!(err.to_string().contains("写入失败"), "{err}");
    assert_eq!(service.get(&source.id).unwrap().web_refs.len(), 1);
    assert!(service.get(&target.id).unwrap().web_refs.is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn timed_out_probe_counts_as_missing() {
    let (_temp, _store, service) = service();
    service.set_exists_check(Duration::from_millis(40), |_path| {
        std::thread::sleep(Duration::from_secs(30));
        true
    });
    let started = std::time::Instant::now();
    let found = service.check_exists(&[r"\\server\share\offline.txt".to_owned()]);
    assert_eq!(found, vec![false]);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn purge_notice_clears_every_link() {
    let (_temp, _store, service) = service();
    let (sender, receiver) = std::sync::mpsc::channel();
    let first = service.create_group("甲").unwrap();
    let second = service.create_group("乙").unwrap();
    service.link_todo(&first.id, "todo-a").unwrap();
    service.link_todo(&second.id, "todo-b").unwrap();
    service.watch_notices(receiver);
    sender
        .send(TodoNotice::Purged {
            item_id: "todo-a".into(),
        })
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !service.get(&first.id).unwrap().todo_ids.is_empty()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        service.get(&first.id).unwrap().todo_ids,
        Vec::<String>::new()
    );
    assert_eq!(
        service.get(&second.id).unwrap().todo_ids,
        ["todo-b".to_owned()]
    );
}

#[test]
fn note_refs_create_default_group_dedup_and_never_copy_or_delete_note() {
    let (_temp, store, service) = service();
    let notes = crate::notes::NoteCommands::open(store.clone()).unwrap();
    let note = notes
        .create(&crate::notes::NoteInput {
            title: "会议纪要".into(),
            body: "第一行\n第二行".into(),
            tags: Vec::new(),
            pinned: false,
        })
        .unwrap();

    // 写盘失败时不留下空分组。
    service.fail_next_write_at(0);
    let err = service.add_note_ref(None, &note.id).unwrap_err();
    assert!(err.to_string().contains("写入失败"), "{err}");
    assert!(service.list().unwrap().is_empty());

    // 没有分组时创建默认「收纳」分组并引用稳定 ID。
    let outcome = service.add_note_ref(None, &note.id).unwrap();
    assert_eq!(outcome.added, 1);
    let group = outcome.group.unwrap();
    assert_eq!(group.name, "收纳");
    assert_eq!(group.note_ids, std::slice::from_ref(&note.id));

    // 分组文件里只有 noteIds，不包含正文副本。
    let raw = std::fs::read_to_string(
        store
            .document_path(&DocumentId::Shelf(group.id.clone()))
            .unwrap(),
    )
    .unwrap();
    assert!(raw.contains("noteIds"), "{raw}");
    assert!(raw.contains(&note.id), "{raw}");
    assert!(!raw.contains("第一行"), "不能把正文复制进分组文件：{raw}");

    // 同组内去重。
    let dup = service.add_note_ref(Some(&group.id), &note.id).unwrap();
    assert_eq!(dup.added, 0);
    assert_eq!(
        service.get(&group.id).unwrap().note_ids,
        std::slice::from_ref(&note.id)
    );

    // 移除引用不删除原便签。
    let after_remove = service.remove_note_ref(&group.id, &note.id).unwrap();
    assert!(after_remove.note_ids.is_empty());
    assert_eq!(notes.get(&note.id).unwrap().body, "第一行\n第二行");

    // 再次加入后删除整个分组，原便签仍完整保留。
    let _ = service.add_note_ref(Some(&group.id), &note.id).unwrap();
    service.delete_group(&group.id).unwrap();
    assert_eq!(notes.get(&note.id).unwrap().title, "会议纪要");
    assert_eq!(notes.get(&note.id).unwrap().body, "第一行\n第二行");
}

#[test]
fn note_refs_handle_legacy_json_trash_and_missing_safely() {
    let (_temp, store, service) = service();
    let notes = crate::notes::NoteCommands::open(store.clone()).unwrap();
    let note = notes
        .create(&crate::notes::NoteInput {
            title: "待归档".into(),
            body: "正文".into(),
            tags: Vec::new(),
            pinned: false,
        })
        .unwrap();

    // 旧文件没有 noteIds 仍可打开。
    let legacy_path = store
        .document_path(&DocumentId::Shelf("legacy1".into()))
        .unwrap();
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_path,
        r#"{"schemaVersion":1,"id":"legacy1","name":"旧组","order":0,"refs":[]}"#,
    )
    .unwrap();
    let reopened = ShelfService::open_at(store.clone(), || 10).unwrap();
    assert!(reopened.get("legacy1").unwrap().note_ids.is_empty());

    // 正常 -> 回收站 -> 永久删除：引用安全保留，状态逐级变化。
    let group = service.create_group("项目").unwrap();
    service.add_note_ref(Some(&group.id), &note.id).unwrap();
    let active_lines =
        crate::panel::shelf_lines_with_notes(&service.get(&group.id).unwrap(), Some(&notes));
    assert_eq!(active_lines.len(), 1);
    assert_eq!(active_lines[0].name, "待归档");
    assert_eq!(
        active_lines[0].note_status,
        Some(crate::panel::NoteRefStatus::Active)
    );

    let trashed = notes.soft_delete(&note.id, note.revision).unwrap();
    let trash_lines =
        crate::panel::shelf_lines_with_notes(&service.get(&group.id).unwrap(), Some(&notes));
    assert_eq!(trash_lines[0].name, "待归档");
    assert_eq!(
        trash_lines[0].note_status,
        Some(crate::panel::NoteRefStatus::Trashed)
    );

    notes.purge(&note.id, trashed.revision).unwrap();
    let missing_lines =
        crate::panel::shelf_lines_with_notes(&service.get(&group.id).unwrap(), Some(&notes));
    assert_eq!(missing_lines[0].name, "便签");
    assert_eq!(
        missing_lines[0].note_status,
        Some(crate::panel::NoteRefStatus::Missing)
    );

    // 仍可安全移除失效引用。
    let cleaned = service.remove_note_ref(&group.id, &note.id).unwrap();
    assert!(cleaned.note_ids.is_empty());

    // 非法 ID 被拒绝。
    let err = service
        .add_note_ref(Some(&group.id), "../escape")
        .unwrap_err();
    assert!(
        matches!(err, crate::shelves::ShelfError::InvalidNoteId { .. }),
        "{err}"
    );
}
