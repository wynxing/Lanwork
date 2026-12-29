//! Windows 自动化核验：`lanwork-fixture` 现场生成的 5,000 个快捷方式全部经真实 `AppIndex` 枚举成功。
//!
//! 仅验证夹具生成与真实 `AppIndex` 枚举兼容性；不启动目标程序，也不作为 Windows 11 实机性能验收。
//! 通过子进程注入隔离的 `LOCALAPPDATA`、`USERPROFILE`、`LANWORK_DATA_DIR` 和 `LANWORK_EXTRA_SHORTCUT_DIR`，
//! 避免修改父进程环境变量引发并发污染，也不使用 `unsafe`。

#[cfg(windows)]
mod common;

#[cfg(windows)]
mod windows_tests {
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Instant;

    use lanwork_core::apps::{AppIndex, AppSource, LaunchTarget, launch_key};
    use lanwork_core::storage::{DataDirSource, resolve_from_process};
    use lanwork_fixture::{GenerateRequest, Scale, generate};

    use super::common;

    const CHILD_FLAG: &str = "LANWORK_FIXTURE_APPINDEX_CHILD";
    const CHILD_DATA_DIR: &str = "LANWORK_FIXTURE_DATA_DIR";
    const CHILD_SHORTCUTS_DIR: &str = "LANWORK_FIXTURE_SHORTCUTS_DIR";
    const CHILD_LOCAL_APP_DATA: &str = "LANWORK_FIXTURE_LOCAL_APPDATA";
    const CHILD_USER_PROFILE: &str = "LANWORK_FIXTURE_USER_PROFILE";
    const CHILD_SHORTCUT_COUNT: &str = "LANWORK_FIXTURE_SHORTCUT_COUNT";

    fn norm_win_key(path: &Path) -> String {
        let raw = fs::canonicalize(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .replace('/', "\\");
        raw.strip_prefix(r"\\?\")
            .unwrap_or(&raw)
            .to_ascii_lowercase()
    }

    fn format_sample<'a>(mut items: impl Iterator<Item = &'a str>) -> String {
        let mut out = Vec::new();
        for item in items.by_ref().take(10) {
            out.push(item);
        }
        if out.is_empty() {
            "none".to_owned()
        } else {
            out.join(", ")
        }
    }

    #[test]
    fn protocol_scale_fixture_shortcuts_enumerate_through_real_app_index() {
        let temp = common::TempDir::new_short("lwf");
        let root = &temp.path;
        let profile = root.join("profile");
        let local_app_data = root.join("local");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&local_app_data).unwrap();

        let scale = Scale::protocol();
        let gen_started = Instant::now();
        let report = generate(&GenerateRequest {
            out: root.join("fixture"),
            scale,
            user_profile: Some(profile.clone()),
        })
        .unwrap();
        let gen_elapsed = gen_started.elapsed();
        eprintln!(
            "fixture_generated root={} shortcuts={} gen_ms={}",
            report.root.display(),
            report.shortcuts,
            gen_elapsed.as_millis()
        );

        // 复用真实 Store 读回用例，同一份现场夹具一并核验待办/便签/收纳零隔离。
        common::assert_store_reads_fixture(root, &report, scale);

        let exe = std::env::current_exe().unwrap();
        let output = Command::new(exe)
            .args([
                "--exact",
                "windows_tests::app_index_child_verify",
                "--nocapture",
            ])
            .env("LOCALAPPDATA", &local_app_data)
            .env("USERPROFILE", &profile)
            .env("LANWORK_DATA_DIR", &report.data_dir)
            .env("LANWORK_EXTRA_SHORTCUT_DIR", &report.shortcuts_dir)
            .env(CHILD_FLAG, "1")
            .env(CHILD_DATA_DIR, &report.data_dir)
            .env(CHILD_SHORTCUTS_DIR, &report.shortcuts_dir)
            .env(CHILD_LOCAL_APP_DATA, &local_app_data)
            .env(CHILD_USER_PROFILE, &profile)
            .env(CHILD_SHORTCUT_COUNT, report.shortcuts.to_string())
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stdout.is_empty() {
            eprintln!("child_stdout:\n{stdout}");
        }
        if !stderr.is_empty() {
            eprintln!("child_stderr:\n{stderr}");
        }
        assert!(
            output.status.success(),
            "真实 AppIndex 子进程核验失败（退出码 {:?}）",
            output.status.code()
        );
    }

    #[test]
    fn app_index_child_verify() {
        if std::env::var_os(CHILD_FLAG).is_none() {
            return;
        }
        let expected_data_dir = PathBuf::from(std::env::var_os(CHILD_DATA_DIR).unwrap());
        let shortcuts_dir = PathBuf::from(std::env::var_os(CHILD_SHORTCUTS_DIR).unwrap());
        let expected_local = PathBuf::from(std::env::var_os(CHILD_LOCAL_APP_DATA).unwrap());
        let expected_profile = PathBuf::from(std::env::var_os(CHILD_USER_PROFILE).unwrap());
        let expected_count: usize = std::env::var(CHILD_SHORTCUT_COUNT)
            .unwrap()
            .parse()
            .unwrap();

        // 核对进程级路径隔离已生效，不碰真实用户数据与缓存目录。
        let resolved = resolve_from_process().unwrap();
        assert_eq!(resolved.source, DataDirSource::Env);
        assert_eq!(
            norm_win_key(&resolved.data_dir),
            norm_win_key(&expected_data_dir)
        );
        assert_eq!(
            norm_win_key(&resolved.user_profile),
            norm_win_key(&expected_profile)
        );
        assert!(
            norm_win_key(&resolved.cache_dir).starts_with(&norm_win_key(&expected_local)),
            "缓存目录未隔离: {}",
            resolved.cache_dir.display()
        );

        let wait_started = Instant::now();
        let index = AppIndex::open_from_process().unwrap();
        let refresh = index.wait_idle().unwrap();
        let wait_elapsed = wait_started.elapsed();

        assert!(index.revision() >= 1, "首次索引完成后 revision 应 >= 1");
        assert!(
            refresh.errors.is_empty(),
            "真实 AppIndex 枚举出现错误: {:?}",
            refresh.errors
        );
        assert!(
            refresh.cache_saved && refresh.cache_error.is_none(),
            "隔离缓存保存失败: saved={} error={:?}",
            refresh.cache_saved,
            refresh.cache_error
        );
        assert!(
            resolved.cache_dir.join("apps.json").is_file(),
            "隔离目录下应生成 apps.json 缓存"
        );

        let width = common::digits(expected_count.max(1));
        let targets_dir = shortcuts_dir.join("targets");
        let expected_working_key = norm_win_key(&targets_dir);
        let shortcuts_prefix = format!("{}\\", norm_win_key(&shortcuts_dir));

        let mut expected_targets: HashMap<String, String> = HashMap::with_capacity(expected_count);
        for number in 1..=expected_count {
            let stem = format!("App {number:0width$}");
            let lnk = shortcuts_dir.join(format!("{stem}.lnk"));
            let exe = targets_dir.join(format!("{stem}.exe"));
            expected_targets.insert(norm_win_key(&lnk), norm_win_key(&exe));
        }

        let entries = index.entries();
        let mut all_keys: HashSet<String> = HashSet::with_capacity(entries.len());
        let mut matched_sources: HashSet<String> = HashSet::with_capacity(expected_count);
        let mut matched_keys: HashSet<String> = HashSet::with_capacity(expected_count);
        let mut unexpected_sources: Vec<String> = Vec::new();
        let mut duplicate_sources: Vec<String> = Vec::new();

        for entry in &entries {
            let key = launch_key(&entry.target);
            assert!(!key.is_empty(), "索引条目 {:?} 的启动键为空", entry.name);
            assert!(
                all_keys.insert(key.clone()),
                "索引中出现重复启动键: {key} ({:?})",
                entry.name
            );

            let Some(source_path) = entry.source_path.as_ref() else {
                continue;
            };
            let source_key = norm_win_key(source_path);
            if !source_key.starts_with(&shortcuts_prefix) {
                continue;
            }
            assert_eq!(
                entry.source,
                AppSource::StartMenu,
                "夹具快捷方式来源不是 StartMenu: {} -> {:?}",
                source_path.display(),
                entry.source
            );
            let Some(expected_target) = expected_targets.get(&source_key) else {
                unexpected_sources.push(source_path.display().to_string());
                continue;
            };
            if !matched_sources.insert(source_key.clone()) {
                duplicate_sources.push(source_path.display().to_string());
                continue;
            }
            match &entry.target {
                LaunchTarget::Path {
                    path,
                    args,
                    working_directory,
                } => {
                    assert_eq!(
                        norm_win_key(path),
                        *expected_target,
                        "快捷方式目标不符: {}",
                        source_path.display()
                    );
                    assert_eq!(
                        args,
                        "fixture",
                        "快捷方式参数不符: {}",
                        source_path.display()
                    );
                    let wd = working_directory.as_ref().expect("快捷方式应包含工作目录");
                    assert_eq!(
                        norm_win_key(wd),
                        expected_working_key,
                        "快捷方式工作目录不符: {}",
                        source_path.display()
                    );
                }
                other => panic!(
                    "夹具快捷方式目标不是 Path: {} -> {other:?}",
                    source_path.display()
                ),
            }
            assert!(
                matched_keys.insert(key),
                "夹具快捷方式之间存在重复启动键: {}",
                source_path.display()
            );
        }

        let missing: Vec<&str> = expected_targets
            .keys()
            .filter(|key| !matched_sources.contains(*key))
            .map(String::as_str)
            .collect();
        assert!(
            duplicate_sources.is_empty(),
            "夹具来源路径重复 ({}): {}",
            duplicate_sources.len(),
            format_sample(duplicate_sources.iter().map(String::as_str))
        );
        assert!(
            unexpected_sources.is_empty(),
            "出现预期外夹具路径 ({}): {}",
            unexpected_sources.len(),
            format_sample(unexpected_sources.iter().map(String::as_str))
        );
        assert_eq!(
            matched_sources.len(),
            expected_count,
            "夹具快捷方式枚举数量不符: matched={}/{} missing={}: {}",
            matched_sources.len(),
            expected_count,
            missing.len(),
            format_sample(missing.iter().copied())
        );
        assert_eq!(matched_keys.len(), expected_count);

        // 同步核对应用墙视图（空筛选）也完整包含全部夹具快捷方式。
        let wall_fixture_count = index
            .wall("")
            .iter()
            .filter(|item| {
                item.entry
                    .source_path
                    .as_ref()
                    .is_some_and(|path| matched_sources.contains(&norm_win_key(path)))
            })
            .count();
        assert_eq!(wall_fixture_count, expected_count);

        eprintln!(
            "app_index_verified total_entries={} fixture_entries={} distinct_keys={} wall_fixture_entries={} refresh_ms={} wait_idle_ms={} cache_saved={} errors={} (CI enumeration check only, not Windows 11 desktop perf acceptance)",
            entries.len(),
            matched_sources.len(),
            matched_keys.len(),
            wall_fixture_count,
            refresh.elapsed.as_millis(),
            wait_elapsed.as_millis(),
            refresh.cache_saved,
            refresh.errors.len()
        );

        // 先释放索引与目录监视句柄，再交回父进程清理临时目录。
        drop(index);
    }
}
