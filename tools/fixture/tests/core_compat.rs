//! 校验 `lanwork-fixture` 生成的数据能被生产服务原样读回、顺序一致且零隔离。

mod common;

use std::fs;

use lanwork_core::notes::NoteCommands;
use lanwork_core::shelves::ShelfCommands;
use lanwork_fixture::{GenerateRequest, Scale, generate};

fn assert_fixture_loads_cleanly(label: &str, scale: Scale) {
    let temp = common::TempDir::new(label);
    let report = generate(&GenerateRequest {
        out: temp.path.join("fixture"),
        scale,
        user_profile: Some(temp.path.join("profile")),
    })
    .unwrap();
    common::assert_store_reads_fixture(&temp.path, &report, scale);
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
    let temp = common::TempDir::new("legacy-quarantine");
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

    let store = common::open_store(&temp.path, data_dir.clone());
    let notes = NoteCommands::open(store.clone()).unwrap();
    let shelves = ShelfCommands::open(store).unwrap();
    assert!(notes.list().is_empty());
    assert!(shelves.list().unwrap().is_empty());
    assert_eq!(common::find_corrupt_files(&data_dir.join("notes")).len(), 1);
    assert_eq!(
        common::find_corrupt_files(&data_dir.join("shelves")).len(),
        1
    );
}

#[test]
#[ignore = "协议全规模校验（10000 待办 / 1000 便签 / 1000 引用 / 5000 快捷方式），按需运行"]
fn protocol_scale_fixture_loads_with_zero_quarantine() {
    assert_fixture_loads_cleanly("protocol", Scale::protocol());
}

#[test]
fn fresh_install_without_todo_lists_does_not_generate_an_inbox() {
    assert_fixture_loads_cleanly(
        "fresh",
        Scale {
            todos: 0,
            lists: 0,
            notes: 12,
            shelves: 4,
            refs: 17,
            shortcuts: 5,
            ..Scale::protocol()
        },
    );
}

#[test]
#[ignore = "新装全规模校验（无待办清单，其余与升级样本一致），按需运行"]
fn fresh_install_protocol_scale_loads_with_zero_quarantine() {
    assert_fixture_loads_cleanly(
        "fresh-full",
        Scale {
            todos: 0,
            lists: 0,
            ..Scale::protocol()
        },
    );
}
