//! 面板设置页的决定：各选项的顺序、各行显示的值，以及「先写 `config.json`，成功后才生效」的顺序。
//!
//! 不调用窗口、注册表和热键 API，这些在 `crates/app`。
//! 热键的注册、写盘和回退走 [`crate::shell::save_search_hotkey`]，不在这里重复。
//! 界面文字只有名称、状态和错误，不写说明（产品规格「全局规则」第 1 条）。

use std::path::{Path, PathBuf};

use crate::backup::{LegacyTodoExportError, LegacyTodoExportSummary};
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
pub const LEGACY_TODO_EMPTY_DETAIL: &str = "";
pub const LEGACY_TODO_CHECKING: &str = "检查中…";
pub const LEGACY_TODO_ZIP_IDLE: &str = "";

/// 启动导出/提取前的失败分类（仅用于安全日志，不含任何路径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyTodoStartFailure {
    NoWindow,
    Dialog,
    Spawn,
}

/// 导出/提取失败分类（仅用于安全日志，不含任何路径或文件正文）。
#[must_use]
pub fn legacy_todo_error_category(err: &LegacyTodoExportError) -> String {
    match err {
        LegacyTodoExportError::Storage(_) => "存储".to_owned(),
        LegacyTodoExportError::Backup(_) => "备份校验".to_owned(),
        LegacyTodoExportError::AlreadyExists { .. } => "目标已存在".to_owned(),
        LegacyTodoExportError::ForbiddenDestination { .. } => "禁止目标路径".to_owned(),
        LegacyTodoExportError::Partial { unreadable } => {
            format!("部分无法读取（文件 {}）", unreadable.len())
        }
        LegacyTodoExportError::Encode => "编码".to_owned(),
        LegacyTodoExportError::Io { action, .. } => format!("读写失败（{action}）"),
    }
}

/// 仅包含分类与必要计数的导出/提取失败日志行（绝不含源/目标路径或错误详情）。
#[must_use]
pub fn legacy_todo_export_error_log(source: LegacyTodoSource, category: &str) -> String {
    let op = match source {
        LegacyTodoSource::Local => "导出历史待办失败",
        LegacyTodoSource::Package => "旧备份提取失败",
    };
    format!("设置页：{op}（{category}）")
}

/// 仅包含分类的启动前失败日志行（绝不含路径或对话框返回详情）。
#[must_use]
pub fn legacy_todo_start_failure_log(
    source: LegacyTodoSource,
    reason: LegacyTodoStartFailure,
) -> String {
    let op = match source {
        LegacyTodoSource::Local => "导出历史待办未开始",
        LegacyTodoSource::Package => "旧备份提取未开始",
    };
    let label = match reason {
        LegacyTodoStartFailure::NoWindow => "无窗口句柄",
        LegacyTodoStartFailure::Dialog => "选择文件失败",
        LegacyTodoStartFailure::Spawn => "启动线程失败",
    };
    format!("设置页：{op}（{label}）")
}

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

/// 分离管理本地可用性与旧备份 ZIP 操作反馈的界面快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTodoView {
    pub local_status: String,
    pub local_error: bool,
    pub can_export: bool,
    pub zip_status: String,
    pub zip_error: bool,
    pub detail: String,
    pub detail_error: bool,
}

/// 「设置 → 数据」历史待办与旧备份 ZIP 的纯状态机（不依赖 Win32/Slint）。
///
/// - 每次显式重进数据页或重新显示时调用 [`Self::begin_inspect`] 发起新的后台检查，不永久缓存旧结果；
/// - 仅在递增序号匹配时接受回包，且总会解除 `inspecting` 状态，避免检查永久卡住；
/// - 本地可用性（`local_*` / `can_export`）与旧备份提取状态（`zip_*`）相互独立，迟到检查不会覆盖 ZIP 结果；
/// - 用户取消文件对话框时不调用任何状态修改方法，保留既有显示。
#[derive(Debug, Clone)]
pub struct LegacyTodoState {
    inspected_dir: Option<PathBuf>,
    inspect_seq: u64,
    inspect_start_op_gen: u64,
    inspecting: bool,
    op_gen: u64,
    can_export: bool,
    local_status: String,
    local_error: bool,
    zip_status: String,
    zip_error: bool,
    detail: String,
    detail_error: bool,
    last_detail_source: Option<LegacyTodoSource>,
}

impl Default for LegacyTodoState {
    fn default() -> Self {
        Self {
            inspected_dir: None,
            inspect_seq: 0,
            inspect_start_op_gen: 0,
            inspecting: false,
            op_gen: 0,
            can_export: false,
            local_status: String::new(),
            local_error: false,
            zip_status: LEGACY_TODO_ZIP_IDLE.to_owned(),
            zip_error: false,
            detail: String::new(),
            detail_error: false,
            last_detail_source: None,
        }
    }
}

impl LegacyTodoState {
    #[must_use]
    pub fn is_inspecting(&self) -> bool {
        self.inspecting
    }

    #[must_use]
    pub fn can_export_local(&self) -> bool {
        !self.inspecting && self.can_export
    }

    #[must_use]
    pub fn view(&self) -> LegacyTodoView {
        LegacyTodoView {
            local_status: self.local_status.clone(),
            local_error: self.local_error,
            can_export: self.can_export_local(),
            zip_status: self.zip_status.clone(),
            zip_error: self.zip_error,
            detail: self.detail.clone(),
            detail_error: self.detail_error,
        }
    }

    /// 显式进入/重进数据页或数据目录变化后发起新一轮本地检查，返回本轮序号。
    pub fn begin_inspect(&mut self) -> u64 {
        self.inspect_seq = self.inspect_seq.wrapping_add(1);
        self.inspect_start_op_gen = self.op_gen;
        self.inspecting = true;
        self.can_export = false;
        self.local_status = LEGACY_TODO_CHECKING.to_owned();
        self.local_error = false;
        self.inspect_seq
    }

    /// 检查线程启动失败时调用，确保 `inspecting` 不卡住且不覆盖 ZIP 结果。
    pub fn fail_inspect_spawn(&mut self, seq: u64, message: &str) -> bool {
        if self.inspect_seq != seq {
            return false;
        }
        self.inspecting = false;
        self.inspected_dir = None;
        self.can_export = false;
        let op_changed = self.op_gen != self.inspect_start_op_gen;
        let keep_package_detail = self.last_detail_source == Some(LegacyTodoSource::Package);
        let keep_local_op_result =
            op_changed && self.last_detail_source == Some(LegacyTodoSource::Local);
        if !keep_local_op_result {
            self.local_status = "检查失败".to_owned();
            self.local_error = true;
        }
        if !op_changed && !keep_package_detail {
            self.detail = message.to_owned();
            self.detail_error = true;
            self.last_detail_source = None;
        }
        true
    }

    /// 应用后台本地检查结果；若序号过期则忽略，若目录已切换则解除 `inspecting` 且不写入旧结果。
    pub fn finish_inspect(
        &mut self,
        seq: u64,
        dir: PathBuf,
        current_dir: &Path,
        result: Result<LegacyTodoExportSummary, String>,
    ) -> bool {
        if self.inspect_seq != seq {
            return false;
        }
        self.inspecting = false;
        if dir.as_path() != current_dir {
            self.inspected_dir = None;
            self.can_export = false;
            return true;
        }
        let status = match result {
            Ok(summary) => {
                self.inspected_dir = Some(dir);
                legacy_todo_inspect_status(&summary)
            }
            Err(message) => {
                self.inspected_dir = None;
                LegacyTodoStatus {
                    short: "检查失败".to_owned(),
                    detail: message,
                    is_error: true,
                    can_export: true,
                }
            }
        };
        let op_changed = self.op_gen != self.inspect_start_op_gen;
        let keep_package_detail = self.last_detail_source == Some(LegacyTodoSource::Package);
        let keep_local_op_result =
            op_changed && self.last_detail_source == Some(LegacyTodoSource::Local);
        if !keep_local_op_result {
            self.can_export = status.can_export;
            self.local_status = status.short;
            self.local_error = status.is_error;
        } else {
            self.inspected_dir = Some(current_dir.to_path_buf());
        }
        if !op_changed && !keep_package_detail {
            self.detail = status.detail;
            self.detail_error = status.is_error;
            self.last_detail_source = None;
        }
        true
    }

    /// 切换数据目录或完成导入后清空全部本地与操作反馈，并作废进行中的检查回包。
    pub fn invalidate(&mut self) {
        self.inspect_seq = self.inspect_seq.wrapping_add(1);
        self.op_gen = self.op_gen.wrapping_add(1);
        self.inspected_dir = None;
        self.inspecting = false;
        self.can_export = false;
        self.local_status.clear();
        self.local_error = false;
        self.zip_status = LEGACY_TODO_ZIP_IDLE.to_owned();
        self.zip_error = false;
        self.detail.clear();
        self.detail_error = false;
        self.last_detail_source = None;
    }

    /// 应用导出/提取启动前失败（无窗口句柄、文件对话框出错或线程启动失败）。
    pub fn fail_start(&mut self, source: LegacyTodoSource, message: &str) -> LegacyTodoStatus {
        self.op_gen = self.op_gen.wrapping_add(1);
        let status = legacy_todo_error_status(source, message);
        match source {
            LegacyTodoSource::Local => {
                self.local_status = status.short.clone();
                self.local_error = true;
            }
            LegacyTodoSource::Package => {
                self.zip_status = status.short.clone();
                self.zip_error = true;
            }
        }
        self.detail = status.detail.clone();
        self.detail_error = true;
        self.last_detail_source = Some(source);
        status
    }

    /// 应用导出或从旧备份提取的结果；ZIP 操作绝不改动本地可用性与本地导出状态。
    pub fn finish_transfer(
        &mut self,
        source: LegacyTodoSource,
        result: Result<LegacyTodoExportSummary, String>,
    ) -> LegacyTodoStatus {
        self.op_gen = self.op_gen.wrapping_add(1);
        let status = match result {
            Ok(summary) => {
                if source == LegacyTodoSource::Local {
                    self.can_export = legacy_todo_has_local_data(&summary);
                }
                legacy_todo_export_status(source, &summary)
            }
            Err(message) => legacy_todo_error_status(source, &message),
        };
        match source {
            LegacyTodoSource::Local => {
                self.local_status = status.short.clone();
                self.local_error = status.is_error;
            }
            LegacyTodoSource::Package => {
                self.zip_status = status.short.clone();
                self.zip_error = status.is_error;
            }
        }
        self.detail = status.detail.clone();
        self.detail_error = status.is_error;
        self.last_detail_source = Some(source);
        status
    }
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

/// 根据只读检查结果生成界面状态文案与按钮可用态（仅名称、状态、错误，不写说明）。
#[must_use]
pub fn legacy_todo_inspect_status(
    summary: &crate::backup::LegacyTodoExportSummary,
) -> LegacyTodoStatus {
    if summary.unreadable_files > 0 {
        let mut detail = format!("无法读取的文件 {} 个", summary.unreadable_files);
        if summary.quarantined_files > 0 {
            detail.push_str(&format!("；隔离文件 {} 个", summary.quarantined_files));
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
            detail: String::new(),
            is_error: false,
            can_export: false,
        };
    }
    let mut detail = legacy_todo_counts(summary);
    if summary.quarantined_files > 0 {
        detail.push_str(&format!("；隔离文件 {} 个", summary.quarantined_files));
        return LegacyTodoStatus {
            short: format!("含隔离文件（{}）", summary.quarantined_files),
            detail,
            is_error: true,
            can_export: true,
        };
    }
    if summary.warnings > 0 {
        detail.push_str(&format!("；提示 {} 项", summary.warnings));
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
    let (prefix, short_prefix, verb) = match source {
        LegacyTodoSource::Local => ("已导出", "已导出", "导出"),
        LegacyTodoSource::Package => ("已从备份提取", "已提取", "提取"),
    };
    let counts = legacy_todo_counts(summary);
    let can_export = match source {
        LegacyTodoSource::Local => legacy_todo_has_local_data(summary),
        LegacyTodoSource::Package => false,
    };
    if !summary.complete || summary.quarantined_files > 0 || summary.unreadable_files > 0 {
        let mut detail = format!("{prefix}（不完整）：{counts}");
        if summary.quarantined_files > 0 {
            detail.push_str(&format!("；隔离文件 {} 个", summary.quarantined_files));
        }
        if summary.unreadable_files > 0 {
            detail.push_str(&format!("；无法读取 {} 个", summary.unreadable_files));
        }
        return LegacyTodoStatus {
            short: format!("{verb}不完整"),
            detail,
            is_error: true,
            can_export,
        };
    }
    if !legacy_todo_has_local_data(summary) {
        return LegacyTodoStatus {
            short: format!("{short_prefix} 0 条"),
            detail: format!("{prefix}：{counts}"),
            is_error: false,
            can_export,
        };
    }
    let mut detail = format!("{prefix}：{counts}");
    if summary.warnings > 0 {
        detail.push_str(&format!("；提示 {} 项", summary.warnings));
        return LegacyTodoStatus {
            short: format!("{short_prefix} {} 条（含提示）", summary.items),
            detail,
            is_error: false,
            can_export,
        };
    }
    LegacyTodoStatus {
        short: format!("{short_prefix} {} 条", summary.items),
        detail,
        is_error: false,
        can_export,
    }
}

/// 导出或提取失败时的状态文案（不伪装为成功，不修改原始数据）。
#[must_use]
pub fn legacy_todo_error_status(source: LegacyTodoSource, message: &str) -> LegacyTodoStatus {
    let (short, detail) = match source {
        LegacyTodoSource::Local => ("导出失败", message.to_owned()),
        LegacyTodoSource::Package => {
            let detail = if message.starts_with("从旧备份提取失败") {
                message.to_owned()
            } else {
                format!("从旧备份提取失败：{message}")
            };
            ("提取失败", detail)
        }
    };
    LegacyTodoStatus {
        short: short.to_owned(),
        detail,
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
        assert_eq!(pkg_empty.short, "已提取 0 条");
        assert!(pkg_empty.detail.starts_with("已从备份提取："));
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
        assert!(
            !ok.detail.contains("清除队列"),
            "正常界面不展示内部实现术语：{}",
            ok.detail
        );
        let inspect_ok = legacy_todo_inspect_status(&rich);
        assert!(
            !inspect_ok.detail.contains("清除队列"),
            "检查状态不展示内部实现术语：{}",
            inspect_ok.detail
        );

        let mut quarantined = rich.clone();
        quarantined.quarantined_files = 2;
        quarantined.complete = false;
        let q_inspect = legacy_todo_inspect_status(&quarantined);
        assert!(q_inspect.is_error);
        assert!(q_inspect.can_export);
        assert!(q_inspect.detail.contains("隔离文件 2 个"));
        assert!(!q_inspect.detail.contains("核查"));
        let q_export = legacy_todo_export_status(LegacyTodoSource::Local, &quarantined);
        assert!(q_export.is_error);
        assert_eq!(q_export.short, "导出不完整");
        assert!(q_export.detail.contains("不完整"));
        assert!(!q_export.detail.contains("核查"));
        let q_zip = legacy_todo_export_status(LegacyTodoSource::Package, &quarantined);
        assert!(q_zip.is_error);
        assert_eq!(q_zip.short, "提取不完整");

        let mut unreadable = empty_legacy_summary();
        unreadable.unreadable_files = 1;
        unreadable.quarantined_files = 1;
        unreadable.complete = false;
        let u_inspect = legacy_todo_inspect_status(&unreadable);
        assert!(u_inspect.is_error);
        assert!(u_inspect.can_export);
        assert!(u_inspect.short.contains("异常文件"));
        assert!(!u_inspect.detail.contains("严格导出"));
        assert!(!u_inspect.detail.contains("原始内容"));

        let err = legacy_todo_error_status(LegacyTodoSource::Local, "目标文件已存在");
        assert!(err.is_error);
        assert_eq!(err.short, "导出失败");
        assert_eq!(err.detail, "目标文件已存在");

        let zip_err = legacy_todo_error_status(
            LegacyTodoSource::Package,
            "部分历史待办数据无法读取，未写出导出文件：todos/broken.json（JSON 格式无效）",
        );
        assert!(zip_err.is_error);
        assert_eq!(zip_err.short, "提取失败");
        assert!(zip_err.detail.starts_with("从旧备份提取失败："));
        assert!(zip_err.detail.contains("todos/broken.json"));
    }

    #[test]
    fn legacy_todo_error_logs_never_leak_paths() {
        let sentinel = "SENTINEL_PRIVATE_DIR/SECRET_USER_FILE.json";
        let sentinel_rel = "todos/SENTINEL_BROKEN.json";
        let cases = [
            (
                LegacyTodoExportError::AlreadyExists {
                    path: PathBuf::from(sentinel),
                },
                "目标已存在",
            ),
            (
                LegacyTodoExportError::ForbiddenDestination {
                    path: PathBuf::from(sentinel),
                    reason: "禁止写入数据目录",
                },
                "禁止目标路径",
            ),
            (
                LegacyTodoExportError::Partial {
                    unreadable: vec![crate::backup::UnreadableFile {
                        file: sentinel_rel.to_owned(),
                        reason: "JSON 格式无效".to_owned(),
                    }],
                },
                "部分无法读取（文件 1）",
            ),
            (
                LegacyTodoExportError::Io {
                    path: PathBuf::from(sentinel),
                    action: "写入",
                },
                "读写失败（写入）",
            ),
            (LegacyTodoExportError::Encode, "编码"),
        ];
        for (err, expected) in cases {
            let cat = legacy_todo_error_category(&err);
            assert_eq!(cat, expected);
            for source in [LegacyTodoSource::Local, LegacyTodoSource::Package] {
                let line = legacy_todo_export_error_log(source, &cat);
                assert!(line.contains(expected));
                assert!(!line.contains("SENTINEL"), "日志泄漏路径：{line}");
                assert!(!line.contains("SECRET_USER_FILE"), "日志泄漏路径：{line}");
                assert!(!line.contains("todos/"), "日志泄漏相对路径：{line}");
            }
        }
        for source in [LegacyTodoSource::Local, LegacyTodoSource::Package] {
            for reason in [
                LegacyTodoStartFailure::NoWindow,
                LegacyTodoStartFailure::Dialog,
                LegacyTodoStartFailure::Spawn,
            ] {
                let line = legacy_todo_start_failure_log(source, reason);
                assert!(line.contains("未开始"));
                assert!(!line.contains("SENTINEL"));
            }
        }
    }

    #[test]
    fn legacy_todo_state_refreshes_on_reentry_without_stale_cache() {
        let mut state = LegacyTodoState::default();
        let dir = PathBuf::from("data-a");

        // 首次进入空目录。
        let seq1 = state.begin_inspect();
        assert!(state.is_inspecting());
        assert!(!state.can_export_local());
        assert!(state.finish_inspect(seq1, dir.clone(), &dir, Ok(empty_legacy_summary())));
        let v1 = state.view();
        assert_eq!(v1.local_status, LEGACY_TODO_EMPTY);
        assert!(!v1.can_export);

        // 离开数据页 -> 用户新建了待办 -> 同目录再次显式进入，必须刷新而不是永久命中缓存。
        let seq2 = state.begin_inspect();
        assert_ne!(seq1, seq2);
        assert!(state.is_inspecting());
        assert!(!state.can_export_local());
        let mut one = empty_legacy_summary();
        one.lists = 1;
        one.items = 1;
        assert!(state.finish_inspect(seq2, dir.clone(), &dir, Ok(one)));
        let v2 = state.view();
        assert_eq!(v2.local_status, "清单 1，待办 1");
        assert!(v2.can_export);
        assert!(!v2.local_error);
        assert_eq!(v2.zip_status, LEGACY_TODO_ZIP_IDLE);
    }

    #[test]
    fn legacy_todo_state_keeps_zip_results_when_late_inspect_arrives() {
        let dir = PathBuf::from("data-a");
        let mut rich = empty_legacy_summary();
        rich.lists = 2;
        rich.items = 5;

        // 场景 A：检查未结束时 ZIP 成功，随后迟到的空库检查回来。
        let mut state = LegacyTodoState::default();
        let seq1 = state.begin_inspect();
        let zip_ok = state.finish_transfer(LegacyTodoSource::Package, Ok(rich.clone()));
        assert_eq!(zip_ok.short, "已提取 5 条");
        assert!(state.finish_inspect(seq1, dir.clone(), &dir, Ok(empty_legacy_summary())));
        let v = state.view();
        assert_eq!(v.local_status, LEGACY_TODO_EMPTY);
        assert!(!v.can_export, "ZIP 成功不能把空本地目录变成可导出");
        assert_eq!(v.zip_status, "已提取 5 条");
        assert!(!v.zip_error);
        assert!(v.detail.starts_with("已从备份提取："));
        assert!(!v.detail_error);

        // 场景 B：检查未结束时 ZIP 失败，随后迟到的正常检查回来。
        let mut state = LegacyTodoState::default();
        let seq1 = state.begin_inspect();
        state.finish_transfer(
            LegacyTodoSource::Package,
            Err("目标文件已存在：out.json".to_owned()),
        );
        assert!(state.finish_inspect(seq1, dir.clone(), &dir, Ok(rich.clone())));
        let v = state.view();
        assert_eq!(v.local_status, "清单 2，待办 5");
        assert!(v.can_export);
        assert!(!v.local_error);
        assert_eq!(v.zip_status, "提取失败");
        assert!(v.zip_error);
        assert!(v.detail.contains("out.json"));
        assert!(v.detail_error);

        // 场景 C：本地含隔离文件（红色），ZIP 成功（正常），详情颜色跟 ZIP 走。
        let mut quarantined = rich.clone();
        quarantined.quarantined_files = 1;
        quarantined.complete = false;
        let seq2 = state.begin_inspect();
        assert!(state.finish_inspect(seq2, dir.clone(), &dir, Ok(quarantined)));
        // 再次进入前保留上一次 ZIP 详情，且 ZIP 成功后再刷新本地也不覆盖 ZIP 状态。
        let v = state.view();
        assert_eq!(v.local_status, "含隔离文件（1）");
        assert!(v.local_error);
        assert_eq!(v.zip_status, "提取失败");
        assert!(v.zip_error);
        state.finish_transfer(LegacyTodoSource::Package, Ok(rich));
        let v = state.view();
        assert_eq!(v.local_status, "含隔离文件（1）");
        assert!(v.local_error);
        assert_eq!(v.zip_status, "已提取 5 条");
        assert!(!v.zip_error);
        assert!(!v.detail_error);
    }

    #[test]
    fn legacy_todo_state_never_gets_stuck_or_clobbered_by_stale_dir_or_spawn_fail() {
        let dir_a = PathBuf::from("data-a");
        let dir_b = PathBuf::from("data-b");
        let mut state = LegacyTodoState::default();

        // 旧目录检查返回时当前目录已变成 dir_b：必须解除 inspecting 且不应用旧结果。
        let seq1 = state.begin_inspect();
        assert!(state.finish_inspect(seq1, dir_a.clone(), &dir_b, Ok(empty_legacy_summary())));
        assert!(!state.is_inspecting());
        assert!(!state.can_export_local());

        // 启动失败解除 inspecting 且保留后续 ZIP 状态。
        let seq2 = state.begin_inspect();
        let mut one = empty_legacy_summary();
        one.items = 1;
        state.finish_transfer(LegacyTodoSource::Package, Ok(one.clone()));
        assert!(state.fail_inspect_spawn(seq2, "不能检查历史待办"));
        assert!(!state.is_inspecting());
        let v = state.view();
        assert_eq!(v.local_status, "检查失败");
        assert!(v.local_error);
        assert_eq!(v.zip_status, "已提取 1 条");
        assert!(v.detail.starts_with("已从备份提取："));

        // 过期序号被完全丢弃。
        let seq3 = state.begin_inspect();
        let seq4 = state.begin_inspect();
        assert!(!state.finish_inspect(seq3, dir_b.clone(), &dir_b, Ok(empty_legacy_summary())));
        assert!(state.is_inspecting());
        assert!(state.finish_inspect(seq4, dir_b.clone(), &dir_b, Ok(one)));
        assert!(!state.is_inspecting());
        assert!(state.can_export_local());

        // 本地导出成功后，迟到的更早检查结果不会覆盖本地导出摘要。
        let seq5 = state.begin_inspect();
        let mut exported = empty_legacy_summary();
        exported.lists = 1;
        exported.items = 3;
        state.finish_transfer(LegacyTodoSource::Local, Ok(exported));
        assert!(state.finish_inspect(seq5, dir_b.clone(), &dir_b, Ok(empty_legacy_summary())));
        let v = state.view();
        assert_eq!(v.local_status, "已导出 3 条");
        assert!(v.detail.starts_with("已导出："));

        // invalidate 清理全部状态并丢弃旧回包。
        let seq6 = state.begin_inspect();
        state.invalidate();
        assert!(!state.is_inspecting());
        assert!(!state.finish_inspect(seq6, dir_b.clone(), &dir_b, Ok(empty_legacy_summary())));
        let v = state.view();
        assert_eq!(v.local_status, "");
        assert_eq!(v.zip_status, LEGACY_TODO_ZIP_IDLE);
        assert_eq!(v.detail, "");
    }
}
