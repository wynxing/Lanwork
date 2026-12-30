//! #211 绑定只读预览的受保护恢复确认接口测试。
//!
//! 全部测试自包含（不依赖外部夹具目录），覆盖：
//! - 正常预览 → 确认（空库恢复、非空库保留本机历史、同字节不同路径）
//! - 同路径空包替换（复现并拦截 3 篇本地便签丢失风险）
//! - 相同概览/大小下不同便签正文或不同工具脚本
//! - 预览后本地历史变化（空变非空、同条数改标题、收纳关联变化、损坏）
//! - 预览后数据目录变化（跨 Store、符号链接切换）
//! - 取消 / 损坏 / 缺失 / 未写入保证
//! - 回滚包冲突（拒绝时零改动；成功时非覆盖递增；导入源就是同名回滚包时也不覆盖）
//! - 老数据（含未知字段与旧单条 `todoId`）与 `#230` API 兼容性

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lanwork_core::backup::{
    BackupCommands, LegacyConflictKind, LegacyFileConflict, LegacyTodoRestoreDisposition,
};
use lanwork_core::storage::{Store, StorePaths};
use serde_json::Value;
use sha2::{Digest, Sha256};

const TOOL_MANIFEST: &str = r#"
id = "example.quota"
name = "API 额度"
description = "剩余额度"
entry = "main.lua"
services = ["secret", "storage"]

[[secret]]
id = "api_key"
label = "API 密钥"
header = "Authorization"
prefix = "Bearer "

[[component]]
id = "summary"
component = "text"
text = "没有数据"
"#;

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
        let path = std::env::temp_dir().join(format!("lanwork-preview-bind-{nanos}-{seq}"));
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
    open_store_at(&root.join(sub).join("data"), &root.join(sub))
}

fn open_store_at(data_dir: &Path, base: &Path) -> Store {
    Store::open(StorePaths {
        data_dir: data_dir.to_path_buf(),
        cache_dir: base.join("cache"),
        user_profile: base.join("profile"),
        local_app_data: base.join("local"),
    })
    .unwrap()
}

fn write_rel(store: &Store, relative: &str, body: &str) {
    let mut path = store.data_dir();
    for part in relative.split('/') {
        path.push(part);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn read_rel(store: &Store, relative: &str) -> String {
    let mut path = store.data_dir();
    for part in relative.split('/') {
        path.push(part);
    }
    std::fs::read_to_string(path).unwrap()
}

fn exists_rel(store: &Store, relative: &str) -> bool {
    let mut path = store.data_dir();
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
            if rel.split('/').next() == Some("logs") {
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

fn backup_names(store: &Store) -> Vec<String> {
    let dir = store.backups_dir();
    if !dir.exists() {
        return Vec::new();
    }
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

fn sha256_hex_of_file(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap();
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn export_rich_package(root: &Path, name: &str, exported_at: i64) -> PathBuf {
    let src = open_store(root, &format!("src-{name}"));
    write_rel(
        &src,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","name":"收件箱","kind":"inbox","order":0,"items":[{"id":"t1","title":"旧待办一","completed":false,"order":0,"legacyExtra":"keep-me"}],"listExtra":42}"#,
    );
    write_rel(
        &src,
        "todo-float.json",
        r#"{"schemaVersion":1,"floatWindow":{"x":10,"y":20,"width":260,"height":300},"floatStack":{"id":"stack-mixed","order":0},"floatExtra":"keep"}"#,
    );
    write_rel(
        &src,
        "notes/n1.json",
        r#"{"schemaVersion":1,"id":"n1","title":"包内便签","body":"pkg-note-body"}"#,
    );
    write_rel(
        &src,
        "shelves/s1.json",
        r#"{"schemaVersion":1,"id":"s1","name":"资料","todoId":"t1","todoIds":["t1"],"noteIds":["n1"],"shelfExtra":true}"#,
    );
    write_rel(
        &src,
        "config.json",
        r#"{"schemaVersion":1,"quietHours":"22:30-08:00"}"#,
    );
    let pkg = root.join(format!("{name}.zip"));
    BackupCommands::open(src).export(&pkg, exported_at).unwrap();
    pkg
}

fn export_empty_package(root: &Path, name: &str, exported_at: i64) -> PathBuf {
    let src = open_store(root, &format!("empty-{name}"));
    let pkg = root.join(format!("{name}.zip"));
    BackupCommands::open(src).export(&pkg, exported_at).unwrap();
    pkg
}

fn assert_no_write_side_effects(store: &Store, before: &BTreeMap<String, Vec<u8>>) {
    assert!(
        !store.import_pending_path().exists(),
        "不应写入 import.pending"
    );
    assert_eq!(
        snapshot(&store.data_dir()),
        *before,
        "磁盘数据不应有任何变化"
    );
}

#[test]
fn normal_prepare_and_confirm_restores_empty_local_and_preserves_unknown_fields() {
    let tmp = TempDir::new();
    let pkg = export_rich_package(tmp.path(), "rich", 1000);
    let dst = open_store(tmp.path(), "dst");
    let cmds = BackupCommands::open(dst.clone());

    let before = snapshot(&dst.data_dir());
    let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
    // 只读预览不写盘、不建回滚包。
    assert_no_write_side_effects(&dst, &before);
    assert!(backup_names(&dst).is_empty());

    // #230 inspect_preserving_legacy_todos 结果与确认凭据内预览一致。
    let compat_preview = cmds.inspect_preserving_legacy_todos(&pkg).unwrap();
    assert_eq!(confirmation.preview(), &compat_preview);
    assert_eq!(confirmation.package_sha256_hex(), sha256_hex_of_file(&pkg));
    assert_eq!(confirmation.data_dir(), dst.data_dir());
    assert_eq!(
        confirmation.preview().legacy.disposition,
        LegacyTodoRestoreDisposition::RestoredFromPackage
    );

    let outcome = cmds
        .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2000)
        .unwrap();
    assert_eq!(
        outcome.legacy.disposition,
        LegacyTodoRestoreDisposition::RestoredFromPackage
    );
    assert!(outcome.rollback_backup.exists());
    assert!(!dst.import_pending_path().exists());

    let inbox: Value = serde_json::from_str(&read_rel(&dst, "todos/inbox.json")).unwrap();
    assert_eq!(inbox["listExtra"], 42);
    assert_eq!(inbox["items"][0]["legacyExtra"], "keep-me");
    let float: Value = serde_json::from_str(&read_rel(&dst, "todo-float.json")).unwrap();
    assert_eq!(float["floatExtra"], "keep");
    let shelf: Value = serde_json::from_str(&read_rel(&dst, "shelves/s1.json")).unwrap();
    assert_eq!(shelf["todoId"], "t1");
    assert_eq!(shelf["shelfExtra"], true);
}

#[test]
fn normal_prepare_and_confirm_preserves_local_history_and_matches_identical_bytes_elsewhere() {
    let tmp = TempDir::new();
    let pkg_a = export_rich_package(tmp.path(), "pkg-a", 1000);
    let pkg_b = tmp.path().join("pkg-b-copy.zip");
    std::fs::copy(&pkg_a, &pkg_b).unwrap();

    let dst = open_store(tmp.path(), "dst");
    write_rel(
        &dst,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","name":"收件箱","kind":"inbox","order":0,"items":[{"id":"t1","title":"本地版本","completed":false,"order":0}]}"#,
    );
    write_rel(
        &dst,
        "notes/local-note.json",
        r#"{"schemaVersion":1,"id":"local-note","title":"本地便签","body":"local"}"#,
    );
    let cmds = BackupCommands::open(dst.clone());

    let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg_a).unwrap();
    assert_eq!(
        confirmation.preview().legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts
    );
    assert_eq!(
        confirmation.preview().legacy.conflicts,
        vec![
            LegacyFileConflict {
                file: "todo-float.json".to_owned(),
                kind: LegacyConflictKind::PackageOnlyNotApplied,
            },
            LegacyFileConflict {
                file: "todos/inbox.json".to_owned(),
                kind: LegacyConflictKind::DifferentContent,
            },
        ]
    );

    // 使用另一路径上的完全相同字节仍可确认通过。
    let outcome = cmds
        .confirm_import_preserving_legacy_todos(&pkg_b, &confirmation, 2100)
        .unwrap();
    assert_eq!(
        outcome.legacy.disposition,
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts
    );
    assert!(read_rel(&dst, "todos/inbox.json").contains("本地版本"));
    assert!(!exists_rel(&dst, "todo-float.json"));
    assert!(exists_rel(&dst, "notes/n1.json"));
    assert!(!exists_rel(&dst, "notes/local-note.json"));
    assert!(outcome.rollback_backup.exists());
}

#[test]
fn same_path_empty_package_swap_rejects_without_losing_three_local_notes() {
    let tmp = TempDir::new();
    let rich = export_rich_package(tmp.path(), "rich", 1000);
    let empty = export_empty_package(tmp.path(), "empty", 1001);
    let pkg_path = tmp.path().join("selected-export.zip");
    std::fs::copy(&rich, &pkg_path).unwrap();

    let dst = open_store(tmp.path(), "dst");
    for i in 1..=3 {
        write_rel(
            &dst,
            &format!("notes/n{i}.json"),
            &format!(r#"{{"schemaVersion":1,"id":"n{i}","title":"便签{i}","body":"重要正文{i}"}}"#),
        );
    }
    write_rel(
        &dst,
        "todos/inbox.json",
        r#"{"schemaVersion":1,"id":"inbox","name":"收件箱","kind":"inbox","order":0,"items":[{"id":"lt1","title":"本地历史","completed":false,"order":0}]}"#,
    );
    let cmds = BackupCommands::open(dst.clone());
    let before = snapshot(&dst.data_dir());

    let confirmation = cmds
        .prepare_import_preserving_legacy_todos(&pkg_path)
        .unwrap();
    // 确认前把相同路径替换成空包。
    std::fs::copy(&empty, &pkg_path).unwrap();

    let err = cmds
        .confirm_import_preserving_legacy_todos(&pkg_path, &confirmation, 2000)
        .unwrap_err();
    assert!(
        err.to_string().contains("重新预览"),
        "错误应要求重新预览：{err}"
    );
    assert_no_write_side_effects(&dst, &before);
    assert!(backup_names(&dst).is_empty(), "拒绝前不应创建回滚包");
    for i in 1..=3 {
        assert!(
            read_rel(&dst, &format!("notes/n{i}.json")).contains(&format!("重要正文{i}")),
            "本地便签 {i} 应完好无损"
        );
    }
}

#[test]
fn same_overview_and_size_different_note_body_rejects_before_write() {
    let tmp = TempDir::new();
    let src_a = open_store(tmp.path(), "note-a");
    let src_b = open_store(tmp.path(), "note-b");
    write_rel(
        &src_a,
        "notes/n1.json",
        r#"{"schemaVersion":1,"id":"n1","title":"T","body":"body-marker-AAAA"}"#,
    );
    write_rel(
        &src_b,
        "notes/n1.json",
        r#"{"schemaVersion":1,"id":"n1","title":"T","body":"body-marker-BBBB"}"#,
    );
    let pkg_a = tmp.path().join("note-a.zip");
    let pkg_b = tmp.path().join("note-b.zip");
    let ov_a = BackupCommands::open(src_a).export(&pkg_a, 5000).unwrap();
    let ov_b = BackupCommands::open(src_b).export(&pkg_b, 5000).unwrap();
    assert_eq!(ov_a, ov_b);
    assert_eq!(
        std::fs::metadata(&pkg_a).unwrap().len(),
        std::fs::metadata(&pkg_b).unwrap().len()
    );

    let target_pkg = tmp.path().join("chosen.zip");
    std::fs::copy(&pkg_a, &target_pkg).unwrap();

    let dst = open_store(tmp.path(), "dst");
    write_rel(
        &dst,
        "notes/keep.json",
        r#"{"schemaVersion":1,"id":"keep","title":"保留","body":"stay"}"#,
    );
    let cmds = BackupCommands::open(dst.clone());
    let before = snapshot(&dst.data_dir());

    let confirmation = cmds
        .prepare_import_preserving_legacy_todos(&target_pkg)
        .unwrap();
    std::fs::copy(&pkg_b, &target_pkg).unwrap();

    let err = cmds
        .confirm_import_preserving_legacy_todos(&target_pkg, &confirmation, 6000)
        .unwrap_err();
    assert!(err.to_string().contains("重新预览"), "{err}");
    assert_no_write_side_effects(&dst, &before);
    assert!(backup_names(&dst).is_empty());
}

#[test]
fn same_overview_and_size_different_tool_content_rejects_before_write() {
    let tmp = TempDir::new();
    let make_tool_pkg = |label: &str, lua: &[u8]| -> PathBuf {
        let src = open_store(tmp.path(), label);
        lanwork_core::panel::install_copy(
            &src.data_dir(),
            "example.quota",
            "API 额度",
            "剩余额度",
            &[
                ("manifest.toml".to_string(), TOOL_MANIFEST.as_bytes().to_vec()),
                ("main.lua".to_string(), lua.to_vec()),
            ],
            br#"{"schemaVersion":1,"services":["secret","storage"],"domains":[],"secrets":["api_key"]}"#,
        )
        .unwrap();
        let pkg = tmp.path().join(format!("{label}.zip"));
        BackupCommands::open(src).export(&pkg, 7000).unwrap();
        pkg
    };

    let pkg_a = make_tool_pkg("tool-a", b"function on_load() return 1 end\n");
    let pkg_b = make_tool_pkg("tool-b", b"function on_load() return 2 end\n");
    assert_eq!(
        std::fs::metadata(&pkg_a).unwrap().len(),
        std::fs::metadata(&pkg_b).unwrap().len()
    );

    let target_pkg = tmp.path().join("tool-chosen.zip");
    std::fs::copy(&pkg_a, &target_pkg).unwrap();

    let dst = open_store(tmp.path(), "dst");
    write_rel(
        &dst,
        "notes/keep.json",
        r#"{"schemaVersion":1,"id":"keep","title":"保留","body":"stay"}"#,
    );
    let cmds = BackupCommands::open(dst.clone());
    let before = snapshot(&dst.data_dir());

    let confirmation = cmds
        .prepare_import_preserving_legacy_todos(&target_pkg)
        .unwrap();
    let preview_b = cmds.inspect_preserving_legacy_todos(&pkg_b).unwrap();
    assert_eq!(confirmation.preview(), &preview_b);

    std::fs::copy(&pkg_b, &target_pkg).unwrap();
    let err = cmds
        .confirm_import_preserving_legacy_todos(&target_pkg, &confirmation, 7100)
        .unwrap_err();
    assert!(err.to_string().contains("重新预览"), "{err}");
    assert_no_write_side_effects(&dst, &before);
    assert!(backup_names(&dst).is_empty());
}

#[test]
fn local_history_changes_and_corruption_after_preview_reject_before_write() {
    let tmp = TempDir::new();
    let pkg = export_rich_package(tmp.path(), "rich", 1000);

    // 场景 A：预览时本地为空，确认前新增待办清单。
    {
        let dst = open_store(tmp.path(), "case-a");
        let cmds = BackupCommands::open(dst.clone());
        let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
        write_rel(
            &dst,
            "todos/inbox.json",
            r#"{"schemaVersion":1,"id":"inbox","name":"收件箱","kind":"inbox","order":0,"items":[{"id":"new1","title":"新待办","completed":false,"order":0}]}"#,
        );
        let before = snapshot(&dst.data_dir());
        let err = cmds
            .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2000)
            .unwrap_err();
        assert!(err.to_string().contains("重新预览"), "{err}");
        assert_no_write_side_effects(&dst, &before);
        assert!(backup_names(&dst).is_empty());
    }

    // 场景 B：预览时已是 DifferentContent，确认前同条数修改标题（报告结构相同，指纹变化）。
    {
        let dst = open_store(tmp.path(), "case-b");
        write_rel(
            &dst,
            "todos/inbox.json",
            r#"{"schemaVersion":1,"id":"inbox","name":"收件箱","kind":"inbox","order":0,"items":[{"id":"t1","title":"标题一","completed":false,"order":0}]}"#,
        );
        let cmds = BackupCommands::open(dst.clone());
        let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
        write_rel(
            &dst,
            "todos/inbox.json",
            r#"{"schemaVersion":1,"id":"inbox","name":"收件箱","kind":"inbox","order":0,"items":[{"id":"t1","title":"标题二","completed":false,"order":0}]}"#,
        );
        let before = snapshot(&dst.data_dir());
        let err = cmds
            .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2001)
            .unwrap_err();
        assert!(err.to_string().contains("重新预览"), "{err}");
        assert_no_write_side_effects(&dst, &before);
        assert!(backup_names(&dst).is_empty());
    }

    // 场景 C：预览后收纳关联发生变化。
    {
        let dst = open_store(tmp.path(), "case-c");
        write_rel(
            &dst,
            "shelves/s1.json",
            r#"{"schemaVersion":1,"id":"s1","name":"资料","todoIds":["t1"]}"#,
        );
        let cmds = BackupCommands::open(dst.clone());
        let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
        write_rel(
            &dst,
            "shelves/s1.json",
            r#"{"schemaVersion":1,"id":"s1","name":"资料","todoIds":["t2"]}"#,
        );
        let before = snapshot(&dst.data_dir());
        let err = cmds
            .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2002)
            .unwrap_err();
        assert!(err.to_string().contains("重新预览"), "{err}");
        assert_no_write_side_effects(&dst, &before);
        assert!(backup_names(&dst).is_empty());
    }

    // 场景 D：预览后本地待办文件损坏。
    {
        let dst = open_store(tmp.path(), "case-d");
        let cmds = BackupCommands::open(dst.clone());
        let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
        write_rel(&dst, "todos/inbox.json", "{corrupted json");
        let before = snapshot(&dst.data_dir());
        let err = cmds
            .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2003)
            .unwrap_err();
        assert!(err.to_string().contains("损坏"), "{err}");
        assert_no_write_side_effects(&dst, &before);
        assert!(backup_names(&dst).is_empty());
    }
}

#[test]
fn data_dir_change_after_preview_rejects_before_write() {
    let tmp = TempDir::new();
    let pkg = export_rich_package(tmp.path(), "rich", 1000);
    let dst_a = open_store(tmp.path(), "dst-a");
    let dst_b = open_store(tmp.path(), "dst-b");
    let cmds_a = BackupCommands::open(dst_a.clone());
    let cmds_b = BackupCommands::open(dst_b.clone());

    let confirmation = cmds_a.prepare_import_preserving_legacy_todos(&pkg).unwrap();
    let before_a = snapshot(&dst_a.data_dir());
    let before_b = snapshot(&dst_b.data_dir());

    let err = cmds_b
        .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2000)
        .unwrap_err();
    assert!(err.to_string().contains("重新预览"), "{err}");
    assert_no_write_side_effects(&dst_a, &before_a);
    assert_no_write_side_effects(&dst_b, &before_b);
    assert!(backup_names(&dst_a).is_empty());
    assert!(backup_names(&dst_b).is_empty());
}

#[cfg(unix)]
#[test]
fn data_dir_symlink_switch_after_preview_rejects_before_write() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new();
    let pkg = export_rich_package(tmp.path(), "rich", 1000);
    let real_a = tmp.path().join("real-a");
    let real_b = tmp.path().join("real-b");
    std::fs::create_dir_all(&real_a).unwrap();
    std::fs::create_dir_all(&real_b).unwrap();
    for dir in [&real_a, &real_b] {
        for sub in ["todos", "notes", "shelves", "backups", "logs"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
    }
    let link = tmp.path().join("data-link");
    symlink(&real_a, &link).unwrap();

    let dst = open_store_at(&link, &tmp.path().join("host"));
    let cmds = BackupCommands::open(dst.clone());
    let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();

    std::fs::remove_file(&link).unwrap();
    symlink(&real_b, &link).unwrap();
    let before_a = snapshot(&real_a);
    let before_b = snapshot(&real_b);

    let err = cmds
        .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2000)
        .unwrap_err();
    assert!(err.to_string().contains("重新预览"), "{err}");
    assert_eq!(snapshot(&real_a), before_a);
    assert_eq!(snapshot(&real_b), before_b);
    assert!(!real_b.join("import.pending").exists());
    assert!(backup_names(&dst).is_empty());
}

#[test]
fn cancel_corrupted_and_missing_package_leave_disk_untouched() {
    let tmp = TempDir::new();
    let rich = export_rich_package(tmp.path(), "rich", 1000);
    let pkg = tmp.path().join("pkg.zip");
    std::fs::copy(&rich, &pkg).unwrap();

    let dst = open_store(tmp.path(), "dst");
    write_rel(
        &dst,
        "notes/keep.json",
        r#"{"schemaVersion":1,"id":"keep","title":"保留","body":"untouched"}"#,
    );
    let cmds = BackupCommands::open(dst.clone());
    let before = snapshot(&dst.data_dir());

    // 取消：直接丢弃凭据，零写入。
    let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
    drop(confirmation);
    assert_no_write_side_effects(&dst, &before);
    assert!(backup_names(&dst).is_empty());

    // 预览后单字节损坏。
    let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
    let mut raw = std::fs::read(&pkg).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 0x01;
    std::fs::write(&pkg, &raw).unwrap();
    let err = cmds
        .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2000)
        .unwrap_err();
    assert!(err.to_string().contains("重新预览"), "{err}");
    assert_no_write_side_effects(&dst, &before);
    assert!(backup_names(&dst).is_empty());

    // 预览后替换成非 zip 垃圾。
    std::fs::write(&pkg, b"not-a-zip-archive").unwrap();
    let err = cmds
        .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2001)
        .unwrap_err();
    assert!(err.to_string().contains("重新预览"), "{err}");
    assert_no_write_side_effects(&dst, &before);
    assert!(backup_names(&dst).is_empty());

    // 预览后文件缺失。
    std::fs::remove_file(&pkg).unwrap();
    assert!(
        cmds.confirm_import_preserving_legacy_todos(&pkg, &confirmation, 2002)
            .is_err()
    );
    assert_no_write_side_effects(&dst, &before);
    assert!(backup_names(&dst).is_empty());
}

#[test]
fn rollback_backup_conflict_is_never_overwritten_and_untouched_on_reject() {
    let tmp = TempDir::new();
    let rich = export_rich_package(tmp.path(), "rich", 1000);
    let empty = export_empty_package(tmp.path(), "empty", 1001);
    let pkg = tmp.path().join("pkg.zip");
    std::fs::copy(&rich, &pkg).unwrap();

    let dst = open_store(tmp.path(), "dst");
    write_rel(
        &dst,
        "notes/local.json",
        r#"{"schemaVersion":1,"id":"local","title":"本地","body":"original"}"#,
    );
    let existing = dst.backups_dir().join("import-5000.zip");
    std::fs::write(&existing, b"EXISTING-ROLLBACK-SENTINEL").unwrap();
    let cmds = BackupCommands::open(dst.clone());
    let before = snapshot(&dst.data_dir());

    // 失败路径：既不覆盖现有 import-5000.zip，也不生成 import-5000-1.zip。
    let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
    std::fs::copy(&empty, &pkg).unwrap();
    assert!(
        cmds.confirm_import_preserving_legacy_todos(&pkg, &confirmation, 5000)
            .is_err()
    );
    assert_eq!(
        std::fs::read(&existing).unwrap(),
        b"EXISTING-ROLLBACK-SENTINEL"
    );
    assert_eq!(backup_names(&dst), vec!["import-5000.zip"]);
    assert_no_write_side_effects(&dst, &before);

    // 成功路径：保留现有 import-5000.zip，新建 import-5000-1.zip 返回。
    std::fs::copy(&rich, &pkg).unwrap();
    let confirmation = cmds.prepare_import_preserving_legacy_todos(&pkg).unwrap();
    let outcome = cmds
        .confirm_import_preserving_legacy_todos(&pkg, &confirmation, 5000)
        .unwrap();
    assert_eq!(
        std::fs::read(&existing).unwrap(),
        b"EXISTING-ROLLBACK-SENTINEL"
    );
    assert_eq!(
        outcome.rollback_backup.file_name().and_then(|n| n.to_str()),
        Some("import-5000-1.zip")
    );
    assert_eq!(
        backup_names(&dst),
        vec!["import-5000-1.zip", "import-5000.zip"]
    );

    // 源包本身就是 backups/import-6000.zip 时也不覆盖源包。
    let in_place = dst.backups_dir().join("import-6000.zip");
    std::fs::copy(&empty, &in_place).unwrap();
    let original_bytes = std::fs::read(&in_place).unwrap();
    let confirmation = cmds
        .prepare_import_preserving_legacy_todos(&in_place)
        .unwrap();
    let outcome = cmds
        .confirm_import_preserving_legacy_todos(&in_place, &confirmation, 6000)
        .unwrap();
    assert_eq!(std::fs::read(&in_place).unwrap(), original_bytes);
    assert_eq!(
        outcome.rollback_backup.file_name().and_then(|n| n.to_str()),
        Some("import-6000-1.zip")
    );
}
