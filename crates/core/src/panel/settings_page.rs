//! 面板设置页的决定：各选项的顺序、各行显示的值，以及「先写 `config.json`，成功后才生效」的顺序。
//!
//! 不调用窗口、注册表和热键 API，这些在 `crates/app`。
//! 热键的注册、写盘和回退走 [`crate::shell::save_search_hotkey`]，不在这里重复。
//! 界面文字只有名称、状态和错误，不写说明（产品规格「全局规则」第 1 条）。

use crate::config::{
    Config, ConfigCommands, ConfigError, HotCorner, QuietHours, Theme, format_clock,
};
use crate::search::WebSearchEngine;

/// 热角选项，顺序与产品规格「面板」一致：右上（默认）、左上、左下、右下、关闭。
pub const HOT_CORNER_CHOICES: [HotCorner; 5] = [
    HotCorner::TopRight,
    HotCorner::TopLeft,
    HotCorner::BottomLeft,
    HotCorner::BottomRight,
    HotCorner::Off,
];

#[must_use]
pub fn hot_corner_title(corner: HotCorner) -> &'static str {
    match corner {
        HotCorner::TopRight => "右上",
        HotCorner::TopLeft => "左上",
        HotCorner::BottomLeft => "左下",
        HotCorner::BottomRight => "右下",
        HotCorner::Off => "关闭",
    }
}

#[must_use]
pub fn hot_corner_titles() -> [&'static str; 5] {
    HOT_CORNER_CHOICES.map(hot_corner_title)
}

#[must_use]
pub fn hot_corner_index(corner: HotCorner) -> usize {
    HOT_CORNER_CHOICES
        .iter()
        .position(|choice| *choice == corner)
        .unwrap_or(0)
}

#[must_use]
pub fn hot_corner_at(index: i32) -> Option<HotCorner> {
    usize::try_from(index)
        .ok()
        .and_then(|index| HOT_CORNER_CHOICES.get(index).copied())
}

/// 主题选项，顺序与产品规格一致：明、暗、跟随系统。
pub const THEME_CHOICES: [Theme; 3] = [Theme::Light, Theme::Dark, Theme::System];

#[must_use]
pub fn theme_title(theme: Theme) -> &'static str {
    match theme {
        Theme::Light => "明",
        Theme::Dark => "暗",
        Theme::System => "跟随系统",
    }
}

#[must_use]
pub fn theme_titles() -> [&'static str; 3] {
    THEME_CHOICES.map(theme_title)
}

#[must_use]
pub fn theme_index(theme: Theme) -> usize {
    THEME_CHOICES
        .iter()
        .position(|choice| *choice == theme)
        .unwrap_or(2)
}

#[must_use]
pub fn theme_at(index: i32) -> Option<Theme> {
    usize::try_from(index)
        .ok()
        .and_then(|index| THEME_CHOICES.get(index).copied())
}

/// 网页搜索引擎选项：Google、必应、百度。默认 Google。
pub const WEB_ENGINE_CHOICES: [WebSearchEngine; 3] = [
    WebSearchEngine::Google,
    WebSearchEngine::Bing,
    WebSearchEngine::Baidu,
];

#[must_use]
pub fn web_engine_titles() -> [&'static str; 3] {
    WEB_ENGINE_CHOICES.map(WebSearchEngine::display_name)
}

#[must_use]
pub fn web_engine_index(engine: WebSearchEngine) -> usize {
    WEB_ENGINE_CHOICES
        .iter()
        .position(|choice| *choice == engine)
        .unwrap_or(0)
}

#[must_use]
pub fn web_engine_at(index: i32) -> Option<WebSearchEngine> {
    usize::try_from(index)
        .ok()
        .and_then(|index| WEB_ENGINE_CHOICES.get(index).copied())
}

/// 设置页要显示的值，全部来自配置。安静时段关掉时，起止是空字符串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRows {
    pub launch_at_startup: bool,
    pub hot_corner: usize,
    pub search_hotkey: String,
    pub theme: usize,
    pub web_search_engine: usize,
    pub quiet_on: bool,
    pub quiet_start: String,
    pub quiet_end: String,
    pub snooze_days: String,
}

#[must_use]
pub fn settings_rows(config: &Config) -> SettingsRows {
    let (quiet_start, quiet_end) = match config.quiet_hours {
        Some(hours) => (format_clock(hours.start), format_clock(hours.end)),
        None => (String::new(), String::new()),
    };
    SettingsRows {
        launch_at_startup: config.launch_at_startup,
        hot_corner: hot_corner_index(config.hot_corner),
        search_hotkey: config.search_hotkey.clone(),
        theme: theme_index(config.theme),
        web_search_engine: web_engine_index(config.web_search_engine),
        quiet_on: config.quiet_hours.is_some(),
        quiet_start,
        quiet_end,
        snooze_days: config.process_snooze_days.to_string(),
    }
}

/// 「稍后」天数输入。只接受 1 至 2 位数字，范围仍由配置校验。
#[must_use]
pub fn parse_snooze_days(text: &str) -> Option<u32> {
    let text = text.trim();
    if text.is_empty() || text.len() > 2 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// 开机启动写进配置之后的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupChange {
    /// 配置里现在的值，界面显示它。
    pub enabled: bool,
    /// 注册表没写成时的原因。配置已经写下，不改回去：下一次启动仍按配置再同步一次。
    pub registry_error: Option<String>,
}

/// 开机启动开关：先写 `config.json`，写成了才调用 `apply` 去写或删 Run 值。
///
/// 写盘失败时不调用 `apply`，返回错误，界面保持原值。`apply` 失败不回滚配置。
pub fn change_launch_at_startup(
    commands: &ConfigCommands,
    enabled: bool,
    apply: impl FnOnce(bool) -> Result<(), String>,
) -> Result<StartupChange, ConfigError> {
    let saved = commands.set_launch_at_startup(enabled)?;
    let registry_error = apply(saved.launch_at_startup).err();
    Ok(StartupChange {
        enabled: saved.launch_at_startup,
        registry_error,
    })
}

/// 热角：先写 `config.json`，写成了才调用 `apply` 让轮询立即换角。写盘失败时不调用 `apply`。
pub fn change_hot_corner(
    commands: &ConfigCommands,
    corner: HotCorner,
    apply: impl FnOnce(HotCorner),
) -> Result<HotCorner, ConfigError> {
    let saved = commands.set_hot_corner(corner)?;
    apply(saved.hot_corner);
    Ok(saved.hot_corner)
}

/// 主题：先写 `config.json`，写成了才调用 `apply` 换界面颜色。写盘失败时不调用 `apply`。
pub fn change_theme(
    commands: &ConfigCommands,
    theme: Theme,
    apply: impl FnOnce(Theme),
) -> Result<Theme, ConfigError> {
    let saved = commands.set_theme(theme)?;
    apply(saved.theme);
    Ok(saved.theme)
}

/// 网页搜索引擎：先写 `config.json`，写成了才调用 `apply`。写盘失败时不调用 `apply`。
pub fn change_web_search_engine(
    commands: &ConfigCommands,
    engine: WebSearchEngine,
    apply: impl FnOnce(WebSearchEngine),
) -> Result<WebSearchEngine, ConfigError> {
    let saved = commands.set_web_search_engine(engine)?;
    apply(saved.web_search_engine);
    Ok(saved.web_search_engine)
}

/// 安静时段：先写 `config.json`。`None` 是关掉。写盘失败时配置保持原值。
pub fn change_quiet_hours(
    commands: &ConfigCommands,
    hours: Option<QuietHours>,
) -> Result<Option<QuietHours>, ConfigError> {
    Ok(commands.set_quiet_hours(hours)?.quiet_hours)
}

/// 「稍后」天数：先写 `config.json`。超出 1 至 30 时不写盘。
pub fn change_snooze_days(commands: &ConfigCommands, days: u32) -> Result<u32, ConfigError> {
    Ok(commands.set_process_snooze_days(days)?.process_snooze_days)
}

/// 注册表写不成时显示的错误。
#[must_use]
pub fn startup_error_text(reason: &str) -> String {
    format!("开机启动项未更新：{reason}")
}

/// 历史待办只读导出 UI 提示常量（#211）。
pub const LEGACY_TODO_EMPTY: &str = "没有可导出的历史待办";
pub const LEGACY_TODO_EMPTY_DETAIL: &str =
    "当前数据目录没有历史待办记录；仍可从旧备份 ZIP 直接提取另存。";
pub const LEGACY_TODO_CHECKING: &str = "检查中…";

/// 历史待办导出的数据来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyTodoSource {
    Local,
    Package,
}

/// 「设置 → 数据」历史待办区域的展示状态（不包含文件路径、正文或密钥）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTodoStatus {
    pub short: String,
    pub detail: String,
    pub is_error: bool,
    pub can_export: bool,
}

/// 默认导出文件名：`lanwork-legacy-todos-YYYYMMDD.json`（按 UTC 日期）。
#[must_use]
pub fn legacy_todo_filename(now_ms: i64) -> String {
    let days = now_ms.div_euclid(1000).div_euclid(86_400);
    let (year, month, day) = crate::backup::civil_from_days(days);
    format!("lanwork-legacy-todos-{year:04}{month:02}{day:02}.json")
}

/// 本地目录是否存在任何历史待办相关文件或记录（包括空清单、孤立关联、队列计数或异常/隔离文件）。
#[must_use]
pub fn legacy_todo_has_local_data(summary: &crate::backup::LegacyTodoExportSummary) -> bool {
    summary.lists > 0
        || summary.items > 0
        || summary.shelf_links > 0
        || summary.pending_purge_queue_count > 0
        || summary.quarantined_files > 0
        || summary.unreadable_files > 0
}

fn legacy_todo_counts(summary: &crate::backup::LegacyTodoExportSummary) -> String {
    // summary.shelf_links 是含待办关联的收纳分组数，不是单条引用数。
    format!(
        "清单 {}，待办 {}（已完成 {}，回收站 {}），关联收纳 {} 组",
        summary.lists,
        summary.items,
        summary.completed_items,
        summary.trashed_items,
        summary.shelf_links
    )
}

/// 根据只读检查结果生成界面状态文案与按钮可用态。
#[must_use]
pub fn legacy_todo_inspect_status(
    summary: &crate::backup::LegacyTodoExportSummary,
) -> LegacyTodoStatus {
    if summary.unreadable_files > 0 {
        let mut detail = format!(
            "发现 {} 个无法读取的历史待办相关文件，严格导出会拒绝写出以避免遗漏；原始内容未被修改。",
            summary.unreadable_files
        );
        if summary.quarantined_files > 0 {
            detail.push_str(&format!(
                "另发现 {} 个历史隔离文件（未读取内容）。",
                summary.quarantined_files
            ));
        }
        return LegacyTodoStatus {
            short: format!("发现异常文件（{}）", summary.unreadable_files),
            detail,
            is_error: true,
            can_export: true,
        };
    }
    if !legacy_todo_has_local_data(summary) {
        return LegacyTodoStatus {
            short: LEGACY_TODO_EMPTY.to_owned(),
            detail: LEGACY_TODO_EMPTY_DETAIL.to_owned(),
            is_error: false,
            can_export: false,
        };
    }
    let mut detail = legacy_todo_counts(summary);
    if summary.pending_purge_queue_count > 0 {
        detail.push_str(&format!(
            "；含内部清除队列计数 {}",
            summary.pending_purge_queue_count
        ));
    }
    if summary.quarantined_files > 0 {
        detail.push_str(&format!(
            "；另发现 {} 个历史隔离文件（未读取内容，导出将标记为不完整）。",
            summary.quarantined_files
        ));
        return LegacyTodoStatus {
            short: format!("含隔离文件（{}）", summary.quarantined_files),
            detail,
            is_error: true,
            can_export: true,
        };
    }
    if summary.warnings > 0 {
        detail.push_str(&format!("；含 {} 项提示（原样保留）。", summary.warnings));
        return LegacyTodoStatus {
            short: format!(
                "清单 {}，待办 {}（{} 项提示）",
                summary.lists, summary.items, summary.warnings
            ),
            detail,
            is_error: false,
            can_export: true,
        };
    }
    LegacyTodoStatus {
        short: format!("清单 {}，待办 {}", summary.lists, summary.items),
        detail,
        is_error: false,
        can_export: true,
    }
}

/// 导出或从备份 ZIP 提取成功后的状态文案；含隔离文件时显式标明不完整。
#[must_use]
pub fn legacy_todo_export_status(
    source: LegacyTodoSource,
    summary: &crate::backup::LegacyTodoExportSummary,
) -> LegacyTodoStatus {
    let (prefix, verb) = match source {
        LegacyTodoSource::Local => ("已导出", "导出"),
        LegacyTodoSource::Package => ("已从备份提取", "提取"),
    };
    let counts = legacy_todo_counts(summary);
    let can_export = match source {
        LegacyTodoSource::Local => legacy_todo_has_local_data(summary),
        LegacyTodoSource::Package => false,
    };
    if !summary.complete || summary.quarantined_files > 0 || summary.unreadable_files > 0 {
        let mut detail = format!("{prefix}（不完整）：{counts}");
        if summary.quarantined_files > 0 {
            detail.push_str(&format!(
                "；发现 {} 个未读取的历史隔离文件，请另行核查。",
                summary.quarantined_files
            ));
        }
        if summary.unreadable_files > 0 {
            detail.push_str(&format!(
                "；发现 {} 个无法读取的文件。",
                summary.unreadable_files
            ));
        }
        return LegacyTodoStatus {
            short: format!("{verb}未完整"),
            detail,
            is_error: true,
            can_export,
        };
    }
    if !legacy_todo_has_local_data(summary) {
        let note = match source {
            LegacyTodoSource::Local => "当前数据目录没有历史待办记录。",
            LegacyTodoSource::Package => "所选备份中没有历史待办记录，原数据未受影响。",
        };
        return LegacyTodoStatus {
            short: format!("{prefix} 0 条"),
            detail: format!("{prefix}：{counts}。{note}"),
            is_error: false,
            can_export,
        };
    }
    let mut detail = format!("{prefix}：{counts}");
    if summary.pending_purge_queue_count > 0 {
        detail.push_str(&format!(
            "；含内部清除队列计数 {}",
            summary.pending_purge_queue_count
        ));
    }
    if summary.warnings > 0 {
        detail.push_str(&format!(
            "；含 {} 项提示（异常字段与重复记录均已原样保留，未改动原件）。",
            summary.warnings
        ));
        return LegacyTodoStatus {
            short: format!("{prefix} {} 条（含提示）", summary.items),
            detail,
            is_error: false,
            can_export,
        };
    }
    LegacyTodoStatus {
        short: format!("{prefix} {} 条", summary.items),
        detail,
        is_error: false,
        can_export,
    }
}

/// 导出或提取失败时的状态文案（不伪装为成功，不修改原始数据）。
#[must_use]
pub fn legacy_todo_error_status(source: LegacyTodoSource, message: &str) -> LegacyTodoStatus {
    let short = match source {
        LegacyTodoSource::Local => "导出失败",
        LegacyTodoSource::Package => "提取失败",
    };
    LegacyTodoStatus {
        short: short.to_owned(),
        detail: message.to_owned(),
        is_error: true,
        can_export: true,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::config::{Theme, default_quiet_hours, is_quiet_now, parse_clock};
    use crate::search::WebSearchEngine;
    use crate::storage::{DocumentId, Store, StorePaths};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "lanwork-settings-{nanos}-{}",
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

    fn open() -> (TempDir, Store, ConfigCommands) {
        let temp = TempDir::new();
        let store = Store::open(StorePaths {
            data_dir: temp.0.join("data"),
            cache_dir: temp.0.join("cache"),
            user_profile: temp.0.join("profile"),
            local_app_data: temp.0.join("local"),
        })
        .unwrap();
        let commands = ConfigCommands::open(store.clone()).unwrap();
        (temp, store, commands)
    }

    #[test]
    fn corner_options_follow_the_product_order_and_default_first() {
        assert_eq!(
            hot_corner_titles(),
            ["右上", "左上", "左下", "右下", "关闭"]
        );
        assert_eq!(HOT_CORNER_CHOICES[0], HotCorner::default());
        for (index, corner) in HOT_CORNER_CHOICES.iter().enumerate() {
            assert_eq!(hot_corner_index(*corner), index);
            assert_eq!(hot_corner_at(i32::try_from(index).unwrap()), Some(*corner));
        }
        assert_eq!(hot_corner_at(-1), None);
        assert_eq!(hot_corner_at(5), None);
    }

    #[test]
    fn rows_show_the_configured_values() {
        let rows = settings_rows(&Config::default());
        assert_eq!(
            rows,
            SettingsRows {
                launch_at_startup: false,
                hot_corner: 0,
                search_hotkey: "Ctrl+Alt+M".into(),
                theme: 2,
                web_search_engine: 0,
                quiet_on: false,
                quiet_start: String::new(),
                quiet_end: String::new(),
                snooze_days: "3".into(),
            }
        );
        assert_eq!(theme_titles(), ["明", "暗", "跟随系统"]);
        assert_eq!(web_engine_titles(), ["Google", "必应", "百度"]);
        assert_eq!(theme_at(2), Some(Theme::System));
        assert_eq!(theme_at(3), None);
        assert_eq!(web_engine_at(1), Some(WebSearchEngine::Bing));
        assert_eq!(web_engine_at(-1), None);
        let rows = settings_rows(&Config {
            launch_at_startup: true,
            hot_corner: HotCorner::Off,
            search_hotkey: "Ctrl+Alt+K".into(),
            ..Config::default()
        });
        assert_eq!(rows.hot_corner, 4);
        assert!(rows.launch_at_startup);
        assert_eq!(rows.search_hotkey, "Ctrl+Alt+K");
        assert!(!rows.quiet_on);
        assert_eq!(rows.snooze_days, "3");
    }

    #[test]
    fn theme_engine_quiet_hours_and_snooze_apply_only_after_the_write() {
        let (_temp, store, commands) = open();
        let path = store.document_path(&DocumentId::Config).unwrap();
        let applied = Cell::new(None);
        let theme = change_theme(&commands, Theme::Dark, |theme| {
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["theme"], "dark");
            applied.set(Some(theme));
        })
        .unwrap();
        assert_eq!(theme, Theme::Dark);
        assert_eq!(applied.get(), Some(Theme::Dark));

        let engine = change_web_search_engine(&commands, WebSearchEngine::Baidu, |engine| {
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["webSearchEngine"], "baidu");
            assert_eq!(engine, WebSearchEngine::Baidu);
        })
        .unwrap();
        assert_eq!(engine, WebSearchEngine::Baidu);

        let hours = change_quiet_hours(&commands, Some(default_quiet_hours())).unwrap();
        assert!(is_quiet_now(hours, parse_clock("23:00").unwrap()));
        assert_eq!(
            ConfigCommands::open(store.clone())
                .unwrap()
                .current()
                .quiet_hours,
            Some(default_quiet_hours())
        );
        assert!(change_quiet_hours(&commands, None).unwrap().is_none());

        assert_eq!(change_snooze_days(&commands, 1).unwrap(), 1);
        assert_eq!(change_snooze_days(&commands, 30).unwrap(), 30);
        assert!(change_snooze_days(&commands, 0).is_err());
        assert!(change_snooze_days(&commands, 31).is_err());
        assert_eq!(commands.current().process_snooze_days, 30);
        assert_eq!(parse_snooze_days(" 03 "), Some(3));
        assert_eq!(parse_snooze_days("3a"), None);
        assert_eq!(parse_snooze_days(""), None);

        let rows = settings_rows(&commands.current());
        assert!(!rows.quiet_on);
        assert_eq!(rows.quiet_start, "");
        assert_eq!(rows.snooze_days, "30");
        assert_eq!(rows.theme, theme_index(Theme::Dark));
        assert_eq!(
            rows.web_search_engine,
            web_engine_index(WebSearchEngine::Baidu)
        );
    }

    #[test]
    fn startup_is_written_to_config_before_the_registry_is_touched() {
        let (_temp, store, commands) = open();
        let seen_in_file = RefCell::new(None);
        let path = store.document_path(&DocumentId::Config).unwrap();
        let change = change_launch_at_startup(&commands, true, |enabled| {
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            *seen_in_file.borrow_mut() = Some((enabled, saved["launchAtStartup"].clone()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            change,
            StartupChange {
                enabled: true,
                registry_error: None
            }
        );
        assert_eq!(
            seen_in_file.into_inner(),
            Some((true, serde_json::Value::Bool(true)))
        );

        let off = change_launch_at_startup(&commands, false, |enabled| {
            assert!(!enabled);
            Ok(())
        })
        .unwrap();
        assert!(!off.enabled);
        assert!(
            !ConfigCommands::open(store)
                .unwrap()
                .current()
                .launch_at_startup
        );
    }

    #[test]
    fn a_registry_failure_keeps_the_config_value_and_reports_the_reason() {
        let (_temp, store, commands) = open();
        let change =
            change_launch_at_startup(&commands, true, |_| Err("注册表写入失败".into())).unwrap();
        assert!(change.enabled);
        assert_eq!(change.registry_error.as_deref(), Some("注册表写入失败"));
        assert!(commands.current().launch_at_startup);
        assert!(
            ConfigCommands::open(store)
                .unwrap()
                .current()
                .launch_at_startup
        );
        assert_eq!(
            startup_error_text("注册表写入失败"),
            "开机启动项未更新：注册表写入失败"
        );
    }

    #[test]
    fn a_failed_config_write_never_touches_the_registry_or_the_corner() {
        let (_temp, store, commands) = open();
        let mut start = commands.current();
        start.theme = Theme::Dark;
        commands.replace(start).unwrap();
        let path = store.document_path(&DocumentId::Config).unwrap();
        let before = std::fs::read(&path).unwrap();
        std::fs::create_dir(path.with_file_name("config.json.tmp")).unwrap();

        let touched = Cell::new(false);
        let err = change_launch_at_startup(&commands, true, |_| {
            touched.set(true);
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(err, ConfigError::Store(_)), "{err}");
        let err =
            change_hot_corner(&commands, HotCorner::BottomLeft, |_| touched.set(true)).unwrap_err();
        assert!(matches!(err, ConfigError::Store(_)), "{err}");
        let err = change_theme(&commands, Theme::Light, |_| touched.set(true)).unwrap_err();
        assert!(matches!(err, ConfigError::Store(_)), "{err}");
        let err = change_web_search_engine(&commands, WebSearchEngine::Bing, |_| touched.set(true))
            .unwrap_err();
        assert!(matches!(err, ConfigError::Store(_)), "{err}");
        let err = change_quiet_hours(&commands, Some(default_quiet_hours())).unwrap_err();
        assert!(matches!(err, ConfigError::Store(_)), "{err}");
        let err = change_snooze_days(&commands, 9).unwrap_err();
        assert!(matches!(err, ConfigError::Store(_)), "{err}");

        assert!(!touched.get());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let rows = settings_rows(&commands.current());
        assert!(!rows.launch_at_startup);
        assert_eq!(rows.hot_corner, 0);
    }

    #[test]
    fn every_corner_is_saved_then_applied_and_survives_a_restart() {
        let (_temp, store, commands) = open();
        let applied = RefCell::new(Vec::new());
        for corner in [
            HotCorner::BottomRight,
            HotCorner::Off,
            HotCorner::TopLeft,
            HotCorner::BottomLeft,
            HotCorner::TopRight,
        ] {
            let saved =
                change_hot_corner(&commands, corner, |c| applied.borrow_mut().push(c)).unwrap();
            assert_eq!(saved, corner);
            assert_eq!(
                ConfigCommands::open(store.clone())
                    .unwrap()
                    .current()
                    .hot_corner,
                corner
            );
        }
        assert_eq!(
            applied.into_inner(),
            [
                HotCorner::BottomRight,
                HotCorner::Off,
                HotCorner::TopLeft,
                HotCorner::BottomLeft,
                HotCorner::TopRight,
            ]
        );
    }

    fn empty_legacy_summary() -> crate::backup::LegacyTodoExportSummary {
        crate::backup::LegacyTodoExportSummary {
            lists: 0,
            items: 0,
            active_items: 0,
            completed_items: 0,
            trashed_items: 0,
            shelves_scanned: 0,
            shelf_links: 0,
            mixed_shelves: 0,
            orphaned_shelf_todo_links: 0,
            pending_purge_queue_count: 0,
            quarantined_files: 0,
            unreadable_files: 0,
            warnings: 0,
            complete: true,
        }
    }

    #[test]
    fn legacy_todo_filename_uses_utc_date() {
        assert_eq!(
            legacy_todo_filename(0),
            "lanwork-legacy-todos-19700101.json"
        );
        assert_eq!(
            legacy_todo_filename(1_767_012_000_000),
            "lanwork-legacy-todos-20251229.json"
        );
    }

    #[test]
    fn legacy_todo_status_handles_empty_rich_quarantined_and_unreadable() {
        let empty = legacy_todo_inspect_status(&empty_legacy_summary());
        assert_eq!(empty.short, LEGACY_TODO_EMPTY);
        assert!(!empty.can_export);
        assert!(!empty.is_error);

        let pkg_empty =
            legacy_todo_export_status(LegacyTodoSource::Package, &empty_legacy_summary());
        assert_eq!(pkg_empty.short, "已从备份提取 0 条");
        assert!(!pkg_empty.is_error);

        let mut list_only = empty_legacy_summary();
        list_only.lists = 1;
        assert!(legacy_todo_inspect_status(&list_only).can_export);

        let mut rich = empty_legacy_summary();
        rich.lists = 3;
        rich.items = 12;
        rich.active_items = 7;
        rich.completed_items = 2;
        rich.trashed_items = 3;
        // 样本中 2 个收纳组关联了共 3 条待办引用，shelf_links 计数为组数 2。
        rich.shelf_links = 2;
        rich.pending_purge_queue_count = 1;
        let ok = legacy_todo_export_status(LegacyTodoSource::Local, &rich);
        assert!(!ok.is_error);
        assert_eq!(ok.short, "已导出 12 条");
        assert!(
            ok.detail
                .contains("清单 3，待办 12（已完成 2，回收站 3），关联收纳 2 组")
        );
        assert!(!ok.detail.contains("收纳关联 2"));
        assert!(ok.detail.contains("内部清除队列计数 1"));

        let mut quarantined = rich.clone();
        quarantined.quarantined_files = 2;
        quarantined.complete = false;
        let q_inspect = legacy_todo_inspect_status(&quarantined);
        assert!(q_inspect.is_error);
        assert!(q_inspect.can_export);
        assert!(q_inspect.detail.contains("2 个历史隔离文件"));
        let q_export = legacy_todo_export_status(LegacyTodoSource::Local, &quarantined);
        assert!(q_export.is_error);
        assert_eq!(q_export.short, "导出未完整");
        assert!(q_export.detail.contains("不完整"));

        let mut unreadable = empty_legacy_summary();
        unreadable.unreadable_files = 1;
        unreadable.quarantined_files = 1;
        unreadable.complete = false;
        let u_inspect = legacy_todo_inspect_status(&unreadable);
        assert!(u_inspect.is_error);
        assert!(u_inspect.can_export);
        assert!(u_inspect.short.contains("异常文件"));

        let err = legacy_todo_error_status(LegacyTodoSource::Local, "目标文件已存在");
        assert!(err.is_error);
        assert_eq!(err.short, "导出失败");
        assert_eq!(err.detail, "目标文件已存在");
    }
}
