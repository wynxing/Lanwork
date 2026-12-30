//! 「设置 → 数据」绑定预览的受保护导入/恢复纯状态机与展示格式化（#211）。
//!
//! 零 Slint / Win32 依赖，供 `crates/app` 设置页直接驱动：
//! - 预览文案使用将来时，结果文案使用过去时；
//! - 保留工具权限确认、空库恢复、本机历史保留、冲突分类、是否可从 ZIP 提取、
//!   旧收纳关联覆盖、孤立/不确定关联以及既有 `*.corrupt-*` 隔离不完整状态；
//! - 回滚包与错误文案仅展示相对路径或文件名，绝不泄露绝对路径；
//! - 无效结果、包被替换、目录切换、失败与启动异常均不伪报成功。

use std::path::{Path, PathBuf};

use crate::backup::{
    BackupError, LegacyConflictKind, LegacySafeImportConfirmation, LegacySafeImportOutcome,
    LegacySafeImportPreview, LegacyTodoRestoreDisposition, LegacyTodoRestoreReport, overview_text,
};
use crate::storage::{self, StartupError};

const MAX_LISTED_FILES: usize = 6;
const MAX_TEXT_CHARS: usize = 240;

/// 预览列表中一行。`heading` 为标题，普通说明用次要色，`warning` 为风险或冲突提示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeImportLine {
    pub text: String,
    pub heading: bool,
    pub warning: bool,
}

/// 确认前的受保护导入/恢复预览快照（将来时）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeImportPreviewView {
    pub overview: String,
    pub lines: Vec<SafeImportLine>,
}

/// 确认完成或失败后的结果展示（过去时，不含绝对路径）。
/// `lines` 按「本机保留/恢复与跳过」「收纳与隔离风险」「回滚包相对位置」分行，普通信息 `warning: false`，异常/风险 `warning: true`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeImportResultView {
    pub short: String,
    pub detail: String,
    pub lines: Vec<SafeImportLine>,
    pub is_error: bool,
}

/// 适合界面展示的已脱敏导入错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeImportError {
    pub message: String,
    pub category: &'static str,
    pub stale_preview: bool,
    pub local_changed: bool,
    /// 若磁盘替换已完成但内存重载失败，携带实际 `rollback_backup` 与恢复报告。
    pub applied_after_write: Option<Box<LegacySafeImportOutcome>>,
}

impl SafeImportError {
    #[must_use]
    pub fn from_backup_error(err: &BackupError, data_dir: &Path) -> Self {
        let stale_preview = is_stale_preview_error(err);
        let local_changed = matches!(
            err,
            BackupError::Rejected(msg) if msg.contains("本地历史待办状态已变化")
        );
        let applied_after_write = match err {
            BackupError::ReloadAfterImport { outcome, .. } => Some(outcome.clone()),
            _ => None,
        };
        Self {
            message: sanitize_backup_error_for_ui(err, data_dir),
            category: safe_import_error_category(err),
            stale_preview,
            local_changed,
            applied_after_write,
        }
    }

    #[must_use]
    pub fn internal(message: &str, category: &'static str) -> Self {
        Self {
            message: clip_clean(message, MAX_TEXT_CHARS),
            category,
            stale_preview: false,
            local_changed: false,
            applied_after_write: None,
        }
    }
}

/// 确认回调后的状态迁移结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeImportConfirmOutcome {
    Ignored,
    Applied {
        invalid: bool,
    },
    Rejected {
        stale_preview: bool,
        local_changed: bool,
    },
}

/// 推给 Slint `SettingsPageData` 的只读快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeImportView {
    pub confirming: bool,
    pub overview: String,
    pub lines: Vec<SafeImportLine>,
    pub status: String,
    pub result: String,
    pub result_lines: Vec<SafeImportLine>,
    pub result_error: bool,
}

#[derive(Debug, Clone)]
struct PendingSafeImport {
    path: PathBuf,
    data_dir: PathBuf,
    confirmation: LegacySafeImportConfirmation,
}

/// 「设置 → 数据」导入与备份恢复的纯状态机。
#[derive(Debug, Clone, Default)]
pub struct SafeImportState {
    seq: u64,
    pending: Option<PendingSafeImport>,
    preview_overview: String,
    preview_lines: Vec<SafeImportLine>,
    status: String,
    result: String,
    result_lines: Vec<SafeImportLine>,
    result_error: bool,
}

impl SafeImportState {
    #[must_use]
    pub fn is_confirming(&self) -> bool {
        self.pending.is_some()
    }

    #[must_use]
    pub fn expected_report(&self) -> Option<&LegacyTodoRestoreReport> {
        self.pending
            .as_ref()
            .map(|p| &p.confirmation.preview().legacy)
    }

    #[must_use]
    pub fn view(&self) -> SafeImportView {
        SafeImportView {
            confirming: self.pending.is_some(),
            overview: self.preview_overview.clone(),
            lines: self.preview_lines.clone(),
            status: self.status.clone(),
            result: self.result.clone(),
            result_lines: self.result_lines.clone(),
            result_error: self.result_error,
        }
    }

    /// 发起一次新的只读预览（`prepare_import_preserving_legacy_todos`），返回递增序号。
    pub fn begin_prepare(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    /// 预览后台线程启动失败。保留当前待确认状态（若无则显示错误）。
    pub fn fail_prepare_spawn(&mut self, seq: u64, message: &str) -> bool {
        if self.seq != seq {
            return false;
        }
        self.clear_pending();
        self.set_error_result("预览失败", clip_clean(message, MAX_TEXT_CHARS));
        true
    }

    /// 应用只读预览回包；若序号过期则丢弃，若数据目录已切换则拒收不进入确认态。
    pub fn finish_prepare(
        &mut self,
        seq: u64,
        expected_dir: PathBuf,
        current_dir: &Path,
        path: PathBuf,
        result: Result<LegacySafeImportConfirmation, SafeImportError>,
    ) -> bool {
        if self.seq != seq {
            return false;
        }
        if expected_dir.as_path() != current_dir {
            self.clear_pending();
            self.set_error_result("预览已失效", "数据目录已变化，请重新预览".to_owned());
            return true;
        }
        match result {
            Ok(confirmation) => {
                let preview_view = safe_import_preview_view(confirmation.preview());
                self.pending = Some(PendingSafeImport {
                    path,
                    data_dir: expected_dir,
                    confirmation,
                });
                self.preview_overview = preview_view.overview;
                self.preview_lines = preview_view.lines;
                self.clear_result();
            }
            Err(err) => {
                self.clear_pending();
                self.set_error_result("预览失败", err.message);
            }
        }
        true
    }

    /// 开始确认执行；先清除上一轮过时告警并返回 `(seq, path, data_dir, confirmation)` 供后台线程调用。
    /// 若无待确认凭据则返回 `None`（绝不误报成功）。
    pub fn begin_confirm(
        &mut self,
    ) -> Option<(u64, PathBuf, PathBuf, LegacySafeImportConfirmation)> {
        let pending = self.pending.as_ref()?.clone();
        self.seq = self.seq.wrapping_add(1);
        self.clear_result();
        Some((
            self.seq,
            pending.path,
            pending.data_dir,
            pending.confirmation,
        ))
    }

    /// 确认线程启动失败时调用；保留待确认凭据，允许用户直接重试或取消。
    pub fn fail_confirm_spawn(&mut self, seq: u64, message: &str) -> bool {
        if self.seq != seq {
            return false;
        }
        self.set_error_result("导入失败", clip_clean(message, MAX_TEXT_CHARS));
        true
    }

    /// 判断本次成功结果是否与当前目录和预览一致，供应用层决定是否执行运行时重载。
    #[must_use]
    pub fn outcome_is_valid_for(
        &self,
        seq: u64,
        expected_dir: &Path,
        current_dir: &Path,
        outcome: &LegacySafeImportOutcome,
    ) -> bool {
        if self.seq != seq || expected_dir != current_dir {
            return false;
        }
        let Some(pending) = &self.pending else {
            return false;
        };
        pending.data_dir == current_dir
            && outcome.legacy == pending.confirmation.preview().legacy
            && rollback_display_path(&outcome.rollback_backup, current_dir).is_some()
    }

    /// 应用受保护导入/恢复的后台结果。
    ///
    /// - 序号过期直接忽略；
    /// - `Ok` 时校验数据目录、回滚包路径与恢复报告一致性，异常时绝不误报成功；
    /// - `Err` 且 `stale_preview` 为真时清除待确认凭据，要求重新预览；
    /// - 其他 `Err` 保留待确认凭据，允许用户重试或取消。
    pub fn finish_confirm(
        &mut self,
        seq: u64,
        expected_dir: PathBuf,
        current_dir: &Path,
        result: Result<LegacySafeImportOutcome, SafeImportError>,
        post_error: Option<&str>,
    ) -> SafeImportConfirmOutcome {
        if self.seq != seq {
            return SafeImportConfirmOutcome::Ignored;
        }
        match result {
            Ok(outcome) => self.finish_applied(expected_dir, current_dir, outcome, post_error),
            Err(err) => {
                if let Some(applied) = err.applied_after_write {
                    let combined_post = match post_error {
                        Some(extra) if !extra.trim().is_empty() => {
                            format!("{}\n{}", err.message, extra.trim())
                        }
                        _ => err.message,
                    };
                    return self.finish_applied(
                        expected_dir,
                        current_dir,
                        *applied,
                        Some(&combined_post),
                    );
                }
                if err.stale_preview {
                    self.clear_pending();
                }
                self.set_error_result("导入失败", err.message);
                SafeImportConfirmOutcome::Rejected {
                    stale_preview: err.stale_preview,
                    local_changed: err.local_changed,
                }
            }
        }
    }

    fn finish_applied(
        &mut self,
        expected_dir: PathBuf,
        current_dir: &Path,
        outcome: LegacySafeImportOutcome,
        post_error: Option<&str>,
    ) -> SafeImportConfirmOutcome {
        if expected_dir.as_path() != current_dir {
            self.clear_pending();
            let mut lines = vec![SafeImportLine {
                text: "数据目录已变化，无法确认导入结果".to_owned(),
                heading: false,
                warning: true,
            }];
            if let Some(rel) = rollback_display_path(&outcome.rollback_backup, &expected_dir) {
                lines.push(SafeImportLine {
                    text: format!("回滚包：{rel}"),
                    heading: false,
                    warning: false,
                });
            }
            if let Some(err) = post_error {
                for part in clean_post_error_lines(err) {
                    lines.push(SafeImportLine {
                        text: format!("未生效：{part}"),
                        heading: false,
                        warning: true,
                    });
                }
            }
            self.status = "导入结果异常".to_owned();
            self.result = lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            self.result_lines = lines;
            self.result_error = true;
            return SafeImportConfirmOutcome::Applied { invalid: true };
        }
        let Some(pending) = self.pending.take() else {
            self.clear_pending();
            let mut lines = vec![SafeImportLine {
                text: "缺少预览确认凭据，无法确认导入结果".to_owned(),
                heading: false,
                warning: true,
            }];
            if let Some(rel) = rollback_display_path(&outcome.rollback_backup, current_dir) {
                lines.push(SafeImportLine {
                    text: format!("回滚包：{rel}"),
                    heading: false,
                    warning: false,
                });
            }
            if let Some(err) = post_error {
                for part in clean_post_error_lines(err) {
                    lines.push(SafeImportLine {
                        text: format!("未生效：{part}"),
                        heading: false,
                        warning: true,
                    });
                }
            }
            self.status = "导入结果异常".to_owned();
            self.result = lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            self.result_lines = lines;
            self.result_error = true;
            return SafeImportConfirmOutcome::Applied { invalid: true };
        };
        let expected_report = &pending.confirmation.preview().legacy;
        let view = safe_import_result_view(expected_report, &outcome, current_dir, post_error);
        let invalid = outcome.legacy != *expected_report
            || rollback_display_path(&outcome.rollback_backup, current_dir).is_none();
        self.preview_overview.clear();
        self.preview_lines.clear();
        self.status = view.short;
        self.result = view.detail;
        self.result_lines = view.lines;
        self.result_error = view.is_error;
        SafeImportConfirmOutcome::Applied { invalid }
    }

    /// 取消当前待确认预览，零写入。
    pub fn cancel(&mut self) {
        self.seq = self.seq.wrapping_add(1);
        self.clear_pending();
        self.clear_result();
    }

    /// 切换数据目录成功后作废全部待确认预览和旧结果，并丢弃进行中的过期回包。
    pub fn invalidate(&mut self) {
        self.cancel();
    }

    fn clear_pending(&mut self) {
        self.pending = None;
        self.preview_overview.clear();
        self.preview_lines.clear();
    }

    fn clear_result(&mut self) {
        self.status.clear();
        self.result.clear();
        self.result_lines.clear();
        self.result_error = false;
    }

    fn set_error_result(&mut self, status: &str, message: String) {
        self.status = status.to_owned();
        self.result = message.clone();
        self.result_lines = vec![SafeImportLine {
            text: message,
            heading: false,
            warning: true,
        }];
        self.result_error = true;
    }
}

/// 生成确认前的完整预览（保留工具权限句子 + 将来时历史待办与收纳预览）。
#[must_use]
pub fn safe_import_preview_view(preview: &LegacySafeImportPreview) -> SafeImportPreviewView {
    let mut lines: Vec<SafeImportLine> = preview
        .preview
        .tools
        .iter()
        .flat_map(|tool| tool.confirmation_lines())
        .map(|line| {
            let warning = !line.heading && line.text.starts_with("不会恢复");
            SafeImportLine {
                text: line.text,
                heading: line.heading,
                warning,
            }
        })
        .collect();

    lines.push(SafeImportLine {
        text: "历史待办与收纳".to_owned(),
        heading: true,
        warning: false,
    });

    let report = &preview.legacy;
    match report.disposition {
        LegacyTodoRestoreDisposition::NoneInEither => {
            lines.push(SafeImportLine {
                text: "本机与备份均无历史待办或悬浮窗".to_owned(),
                heading: false,
                warning: false,
            });
        }
        LegacyTodoRestoreDisposition::RestoredFromPackage => {
            lines.push(SafeImportLine {
                text: format!(
                    "空库恢复：将从备份恢复 {} 份历史文件",
                    report.restored_files.len()
                ),
                heading: false,
                warning: false,
            });
        }
        LegacyTodoRestoreDisposition::PreservedLocal => {
            let mut text = format!(
                "将保留本机 {} 份历史文件",
                report.preserved_local_files.len()
            );
            if !report.unchanged_files.is_empty() {
                text.push_str(&format!(
                    "（{} 份与备份一致）",
                    report.unchanged_files.len()
                ));
            }
            lines.push(SafeImportLine {
                text,
                heading: false,
                warning: false,
            });
        }
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts => {
            lines.push(SafeImportLine {
                text: format!(
                    "将保留本机 {} 份历史文件",
                    report.preserved_local_files.len()
                ),
                heading: false,
                warning: false,
            });
            let (diff, pkg_only) = split_conflicts(report);
            if !diff.is_empty() {
                lines.push(SafeImportLine {
                    text: format!(
                        "内容不同，将跳过 {} 份：{}",
                        diff.len(),
                        format_relative_files(&diff, MAX_LISTED_FILES)
                    ),
                    heading: false,
                    warning: true,
                });
            }
            if !pkg_only.is_empty() {
                lines.push(SafeImportLine {
                    text: format!(
                        "仅备份中有，将跳过 {} 份：{}",
                        pkg_only.len(),
                        format_relative_files(&pkg_only, MAX_LISTED_FILES)
                    ),
                    heading: false,
                    warning: true,
                });
            }
            if report.package_has_extractable_todos {
                lines.push(SafeImportLine {
                    text: "确认后可从备份 ZIP 提取历史待办".to_owned(),
                    heading: false,
                    warning: false,
                });
            } else {
                lines.push(SafeImportLine {
                    text: "备份不含可提取的历史待办 JSON（仅悬浮窗冲突）".to_owned(),
                    heading: false,
                    warning: true,
                });
            }
        }
    }

    if report.pre_import_shelf_links_changed {
        lines.push(SafeImportLine {
            text: format!(
                "将覆盖 {} 个旧收纳的待办关联（{}），可从回滚包取回",
                report.pre_import_shelf_links_changed_files.len(),
                format_relative_files(
                    &report.pre_import_shelf_links_changed_files,
                    MAX_LISTED_FILES
                )
            ),
            heading: false,
            warning: true,
        });
    }
    if report.orphaned_imported_shelf_todo_links > 0 {
        lines.push(SafeImportLine {
            text: format!(
                "导入后有 {} 条收纳关联无对应本机待办",
                report.orphaned_imported_shelf_todo_links
            ),
            heading: false,
            warning: true,
        });
    }
    if report.uncertain_imported_shelf_todo_links > 0 {
        lines.push(SafeImportLine {
            text: format!(
                "导入后有 {} 条收纳关联不确定或内容不同（{}）",
                report.uncertain_imported_shelf_todo_links,
                format_relative_files(
                    &report.uncertain_imported_shelf_todo_link_files,
                    MAX_LISTED_FILES
                )
            ),
            heading: false,
            warning: true,
        });
    }
    if !report.complete || !report.quarantined_files.is_empty() {
        lines.push(SafeImportLine {
            text: format!(
                "隔离文件 {} 份（不完整），将原样保留：{}",
                report.quarantined_files.len(),
                format_relative_files(&report.quarantined_files, MAX_LISTED_FILES)
            ),
            heading: false,
            warning: true,
        });
    }

    SafeImportPreviewView {
        overview: overview_text(&preview.preview.overview),
        lines,
    }
}

/// 生成受保护导入/恢复的结果摘要（过去时，按保留/跳过、收纳与隔离风险、回滚包相对位置分行）。
#[must_use]
pub fn safe_import_result_view(
    expected: &LegacyTodoRestoreReport,
    outcome: &LegacySafeImportOutcome,
    data_dir: &Path,
    post_error: Option<&str>,
) -> SafeImportResultView {
    let report = &outcome.legacy;
    let rollback_rel = rollback_display_path(&outcome.rollback_backup, data_dir);
    let invalid_rollback = rollback_rel.is_none();
    let report_mismatch = report != expected;
    let post_lines = post_error.map(clean_post_error_lines).unwrap_or_default();

    let mut lines = Vec::new();
    let push_line = |lines: &mut Vec<SafeImportLine>, text: String, warning: bool| {
        lines.push(SafeImportLine {
            text,
            heading: false,
            warning,
        });
    };

    // 1. 本机保留 / 恢复 / 跳过及原因
    match report.disposition {
        LegacyTodoRestoreDisposition::NoneInEither => {
            push_line(&mut lines, "无历史待办或悬浮窗".to_owned(), false);
        }
        LegacyTodoRestoreDisposition::RestoredFromPackage => {
            push_line(
                &mut lines,
                format!("已从备份恢复 {} 份历史文件", report.restored_files.len()),
                false,
            );
        }
        LegacyTodoRestoreDisposition::PreservedLocal => {
            let mut text = format!(
                "已保留本机 {} 份历史文件",
                report.preserved_local_files.len()
            );
            if !report.unchanged_files.is_empty() {
                text.push_str(&format!(
                    "（{} 份与备份一致）",
                    report.unchanged_files.len()
                ));
            }
            push_line(&mut lines, text, false);
        }
        LegacyTodoRestoreDisposition::PreservedLocalWithConflicts => {
            push_line(
                &mut lines,
                format!(
                    "已保留本机 {} 份历史文件",
                    report.preserved_local_files.len()
                ),
                false,
            );
            let (diff, pkg_only) = split_conflicts(report);
            if !diff.is_empty() {
                push_line(
                    &mut lines,
                    format!(
                        "内容不同，已跳过 {} 份：{}",
                        diff.len(),
                        format_relative_files(&diff, MAX_LISTED_FILES)
                    ),
                    true,
                );
            }
            if !pkg_only.is_empty() {
                push_line(
                    &mut lines,
                    format!(
                        "仅备份中有，已跳过 {} 份：{}",
                        pkg_only.len(),
                        format_relative_files(&pkg_only, MAX_LISTED_FILES)
                    ),
                    true,
                );
            }
            if report.package_has_extractable_todos {
                push_line(&mut lines, "可从备份 ZIP 提取历史待办".to_owned(), false);
            } else {
                push_line(&mut lines, "备份不含可提取的历史待办 JSON".to_owned(), true);
            }
        }
    }

    // 2. 收纳与隔离风险
    if report.pre_import_shelf_links_changed {
        push_line(
            &mut lines,
            format!(
                "已覆盖 {} 个旧收纳的待办关联（{}），可从回滚包取回",
                report.pre_import_shelf_links_changed_files.len(),
                format_relative_files(
                    &report.pre_import_shelf_links_changed_files,
                    MAX_LISTED_FILES
                )
            ),
            true,
        );
    }
    if report.orphaned_imported_shelf_todo_links > 0 {
        push_line(
            &mut lines,
            format!(
                "导入收纳有 {} 条关联无对应本机待办",
                report.orphaned_imported_shelf_todo_links
            ),
            true,
        );
    }
    if report.uncertain_imported_shelf_todo_links > 0 {
        push_line(
            &mut lines,
            format!(
                "导入收纳有 {} 条关联不确定或内容不同（{}）",
                report.uncertain_imported_shelf_todo_links,
                format_relative_files(
                    &report.uncertain_imported_shelf_todo_link_files,
                    MAX_LISTED_FILES
                )
            ),
            true,
        );
    }
    if !report.complete || !report.quarantined_files.is_empty() {
        push_line(
            &mut lines,
            format!(
                "隔离文件 {} 份（不完整），已原样保留：{}",
                report.quarantined_files.len(),
                format_relative_files(&report.quarantined_files, MAX_LISTED_FILES)
            ),
            true,
        );
    }

    // 3. 实际回滚包相对位置（普通信息用常规文字色）
    match rollback_rel {
        Some(rel) => push_line(&mut lines, format!("回滚包：{rel}"), false),
        None => push_line(&mut lines, "回滚包路径异常".to_owned(), true),
    }

    // 4. 异常与未生效提示
    if report_mismatch {
        push_line(&mut lines, "恢复结果与预览不一致".to_owned(), true);
    }
    for err in &post_lines {
        push_line(&mut lines, format!("未生效：{err}"), true);
    }

    let has_incomplete = !report.complete || !report.quarantined_files.is_empty();
    let has_conflicts =
        report.disposition == LegacyTodoRestoreDisposition::PreservedLocalWithConflicts;
    let has_shelf_attention = report.pre_import_shelf_links_changed
        || report.orphaned_imported_shelf_todo_links > 0
        || report.uncertain_imported_shelf_todo_links > 0;

    let (short, is_error) = if invalid_rollback || report_mismatch {
        ("导入结果异常", true)
    } else if !post_lines.is_empty() {
        ("已导入，部分未生效", true)
    } else if has_incomplete {
        ("已导入（不完整）", true)
    } else if has_conflicts {
        ("已导入（含冲突）", true)
    } else if has_shelf_attention {
        ("已导入（需核对）", true)
    } else {
        ("导入完成", false)
    };

    let detail = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    SafeImportResultView {
        short: short.to_owned(),
        detail,
        lines,
        is_error,
    }
}

/// 将回滚包或目标路径转为相对 `data_dir` 的正斜杠路径，或仅保留文件名；绝不返回绝对路径。
#[must_use]
pub fn rollback_display_path(path: &Path, data_dir: &Path) -> Option<String> {
    if let Ok(rel) = path.strip_prefix(data_dir) {
        let formatted = normalize_rel_segments(&rel.to_string_lossy());
        if !formatted.is_empty() {
            return Some(formatted);
        }
    }
    let norm_path = normalize_slashes(&path.to_string_lossy());
    let norm_dir = normalize_slashes(&data_dir.to_string_lossy())
        .trim_end_matches('/')
        .to_owned();
    if !norm_dir.is_empty()
        && let Some(rest) = norm_path.strip_prefix(&norm_dir)
        && let Some(rest) = rest.strip_prefix('/')
    {
        let formatted = normalize_rel_segments(rest);
        if !formatted.is_empty() {
            return Some(formatted);
        }
    }
    let file_name = norm_path.rsplit('/').next().unwrap_or("");
    let cleaned = strip_control(file_name).trim().to_owned();
    if cleaned.is_empty()
        || cleaned == "."
        || cleaned == ".."
        || cleaned.contains(':')
        || cleaned.contains('/')
        || cleaned.contains('\\')
    {
        return None;
    }
    Some(cleaned)
}

/// 判断错误是否要求回到重新预览。
#[must_use]
pub fn is_stale_preview_error(err: &BackupError) -> bool {
    matches!(err, BackupError::Rejected(msg) if msg.contains("请重新预览"))
}

/// 隐私安全的导入错误分类（用于日志，不含路径或内容）。
#[must_use]
pub fn safe_import_error_category(err: &BackupError) -> &'static str {
    match err {
        BackupError::Rejected(msg) if msg.contains("请重新预览") => "预览已失效",
        BackupError::Rejected(_) => "校验拒绝",
        BackupError::Entry { .. } => "包内条目异常",
        BackupError::Io { .. } => "读写失败",
        BackupError::Storage(_) => "存储错误",
        BackupError::ReloadAfterImport { .. } => "导入后重载失败",
    }
}

/// 供界面展示的备份错误文案（不泄露绝对路径或控制字符）。
#[must_use]
pub fn sanitize_backup_error_for_ui(err: &BackupError, data_dir: &Path) -> String {
    match err {
        BackupError::Rejected(msg) => clip_clean(msg, MAX_TEXT_CHARS),
        BackupError::Entry { name, message } => {
            format!("{}：{}", strip_control(message), safe_entry_name(name))
        }
        BackupError::Io { path, action } => match rollback_display_path(path, data_dir) {
            Some(rel) => format!("{}：{rel}", strip_control(action)),
            None => strip_control(action),
        },
        BackupError::Storage(storage_err) => sanitize_storage_error(storage_err, data_dir),
        BackupError::ReloadAfterImport { source, .. } => sanitize_storage_error(source, data_dir),
    }
}

/// 脱敏导入后运行时刷新或目录重载错误，移除可能嵌入的绝对路径与控制字符。
#[must_use]
pub fn sanitize_post_import_error(raw: &str, data_dir: &Path) -> String {
    let cleaned = strip_control(raw.trim());
    if cleaned.is_empty() {
        return String::new();
    }
    if let Some((prefix, tail)) = cleaned.rsplit_once('：')
        && looks_like_abs_path(tail.trim())
    {
        return match rollback_display_path(Path::new(tail.trim()), data_dir) {
            Some(rel) => clip_clean(&format!("{}：{rel}", prefix.trim()), MAX_TEXT_CHARS),
            None => clip_clean(prefix.trim(), MAX_TEXT_CHARS),
        };
    }
    if looks_like_abs_path(&cleaned) {
        return rollback_display_path(Path::new(&cleaned), data_dir)
            .unwrap_or_else(|| "执行失败".to_owned());
    }
    clip_clean(&cleaned, MAX_TEXT_CHARS)
}

fn clean_post_error_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(|s| clip_clean(s.trim(), MAX_TEXT_CHARS))
        .filter(|s| !s.is_empty())
        .collect()
}

fn looks_like_abs_path(raw: &str) -> bool {
    let norm = normalize_slashes(raw);
    if norm.starts_with('/') || norm.starts_with("//") {
        return true;
    }
    let bytes = norm.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
}

fn sanitize_storage_error(err: &storage::Error, data_dir: &Path) -> String {
    match err {
        storage::Error::Io { path, .. } => match rollback_display_path(path, data_dir) {
            Some(rel) => format!("读写失败：{rel}"),
            None => "读写失败".to_owned(),
        },
        storage::Error::Encode => "无法编码 JSON".to_owned(),
        storage::Error::Quarantined { path, .. } => match rollback_display_path(path, data_dir) {
            Some(rel) => format!("文件已损坏：{rel}"),
            None => "文件已损坏".to_owned(),
        },
        storage::Error::InvalidId { id } => format!("标识无效：{}", clip_clean(id, 80)),
        storage::Error::MayDolist { .. } => "不能使用该数据目录".to_owned(),
        storage::Error::Bootstrap { message, .. } => {
            format!("引导文件错误：{}", strip_control(message))
        }
        storage::Error::MissingEnv { .. } => "缺少必要环境变量".to_owned(),
        storage::Error::MissingSchema => "缺少 schemaVersion".to_owned(),
        storage::Error::InvalidSchema => "schemaVersion 无效".to_owned(),
        storage::Error::UnsupportedSchema { found, supported } => {
            format!("schemaVersion {found} 不受支持，当前为 {supported}")
        }
        storage::Error::Startup(startup) => match startup {
            StartupError::ImportRecoveryMissing { backup } => {
                match rollback_display_path(backup, data_dir) {
                    Some(rel) => format!("导入未完成，无法恢复：{rel}"),
                    None => "导入未完成，无法恢复".to_owned(),
                }
            }
            StartupError::ImportRecovery { .. }
            | StartupError::ImportStillPending
            | StartupError::PendingInvalid => "导入未完成".to_owned(),
            StartupError::Load { .. } => "加载失败".to_owned(),
            StartupError::Repair { name, .. } => {
                format!("加载修复失败：{}", safe_entry_name(name))
            }
        },
        storage::Error::NotReady => "启动未完成".to_owned(),
        storage::Error::ImportPending { message } => clip_clean(message, MAX_TEXT_CHARS),
        storage::Error::Batch { .. } => "写入失败".to_owned(),
    }
}

fn split_conflicts(report: &LegacyTodoRestoreReport) -> (Vec<String>, Vec<String>) {
    let mut diff = Vec::new();
    let mut pkg_only = Vec::new();
    for conflict in &report.conflicts {
        match conflict.kind {
            LegacyConflictKind::DifferentContent => diff.push(conflict.file.clone()),
            LegacyConflictKind::PackageOnlyNotApplied => pkg_only.push(conflict.file.clone()),
        }
    }
    diff.sort();
    pkg_only.sort();
    (diff, pkg_only)
}

fn format_relative_files(files: &[String], max: usize) -> String {
    let mut shown = Vec::new();
    for file in files.iter().take(max) {
        shown.push(safe_entry_name(file));
    }
    if files.len() > max {
        format!("{} 等 {} 份", shown.join("、"), files.len())
    } else {
        shown.join("、")
    }
}

fn safe_entry_name(name: &str) -> String {
    let normalized = normalize_slashes(name);
    if normalized.starts_with('/') || normalized.contains(':') {
        return normalized
            .rsplit('/')
            .find(|s| !s.is_empty())
            .map(|s| clip_clean(s, 80))
            .unwrap_or_else(|| "文件".to_owned());
    }
    let rel = normalize_rel_segments(&normalized);
    if rel.is_empty() {
        "文件".to_owned()
    } else {
        clip_clean(&rel, 120)
    }
}

fn normalize_slashes(raw: &str) -> String {
    strip_control(raw).replace('\\', "/")
}

fn normalize_rel_segments(raw: &str) -> String {
    let normalized = normalize_slashes(raw);
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .collect();
    if parts.iter().any(|part| part.contains(':')) {
        return String::new();
    }
    parts.join("/")
}

fn strip_control(raw: &str) -> String {
    raw.chars().filter(|ch| !ch.is_control()).collect()
}

fn clip_clean(raw: &str, max_chars: usize) -> String {
    let cleaned = strip_control(raw);
    let mut out: String = cleaned.chars().take(max_chars).collect();
    if cleaned.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::{
        BackupCommands, LegacyFileConflict, PackageOverview, PackagePreview, RestoreTool,
    };
    use crate::storage::{Store, StorePaths};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "lanwork-safe-import-ui-{nanos}-{}",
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

    fn base_report(disposition: LegacyTodoRestoreDisposition) -> LegacyTodoRestoreReport {
        LegacyTodoRestoreReport {
            disposition,
            local_todo_items: 0,
            package_todo_items: 0,
            restored_files: Vec::new(),
            preserved_local_files: Vec::new(),
            unchanged_files: Vec::new(),
            conflicts: Vec::new(),
            package_has_extractable_todos: false,
            pre_import_shelves_with_todo_links: 0,
            pre_import_shelf_links_changed: false,
            pre_import_shelf_links_changed_files: Vec::new(),
            orphaned_imported_shelf_todo_links: 0,
            uncertain_imported_shelf_todo_links: 0,
            uncertain_imported_shelf_todo_link_files: Vec::new(),
            local_pending_purge_queue_count: 2,
            quarantined_files: Vec::new(),
            complete: true,
        }
    }

    fn base_overview() -> PackageOverview {
        PackageOverview {
            exported_at: 1_700_000_000_000,
            app_version: "0.5.9".to_owned(),
            todos: 12,
            notes: 3,
            shelves: 2,
            config: true,
            user_apps: false,
            watchlist: false,
            github_caches: 0,
        }
    }

    fn make_preview(legacy: LegacyTodoRestoreReport) -> LegacySafeImportPreview {
        LegacySafeImportPreview {
            preview: PackagePreview {
                overview: base_overview(),
                tools: vec![
                    RestoreTool {
                        name: "配额工具".to_owned(),
                        permissions: vec!["访问 api.example.com".to_owned()],
                        skip_reason: None,
                    },
                    RestoreTool {
                        name: "坏工具".to_owned(),
                        permissions: Vec::new(),
                        skip_reason: Some("清单无效".to_owned()),
                    },
                ],
            },
            legacy,
        }
    }

    #[test]
    fn preview_uses_future_tense_and_keeps_tool_permissions_and_warnings() {
        let mut report = base_report(LegacyTodoRestoreDisposition::PreservedLocalWithConflicts);
        report.preserved_local_files = vec!["todos/inbox.json".into(), "todo-float.json".into()];
        report.conflicts = vec![
            LegacyFileConflict {
                file: "todos/inbox.json".into(),
                kind: LegacyConflictKind::DifferentContent,
            },
            LegacyFileConflict {
                file: "todos/work.json".into(),
                kind: LegacyConflictKind::PackageOnlyNotApplied,
            },
        ];
        report.package_has_extractable_todos = true;
        report.pre_import_shelf_links_changed = true;
        report.pre_import_shelf_links_changed_files = vec!["shelves/a.json".into()];
        report.orphaned_imported_shelf_todo_links = 2;
        report.uncertain_imported_shelf_todo_links = 1;
        report.uncertain_imported_shelf_todo_link_files = vec!["shelves/b.json".into()];
        report.quarantined_files = vec!["todos/bad.corrupt-1".into()];
        report.complete = false;

        let view = safe_import_preview_view(&make_preview(report));
        assert_eq!(view.overview, "待办 12，便签 3，收纳 2，配置");
        assert!(view.lines.iter().any(|l| l.heading && l.text == "配额工具"));
        assert!(view.lines.iter().any(|l| l.text == "访问 api.example.com"));
        assert!(
            view.lines
                .iter()
                .any(|l| l.warning && l.text.contains("不会恢复：清单无效"))
        );
        let joined: String = view
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "将保留本机 2 份历史文件",
            "内容不同，将跳过 1 份：todos/inbox.json",
            "仅备份中有，将跳过 1 份：todos/work.json",
            "确认后可从备份 ZIP 提取历史待办",
            "将覆盖 1 个旧收纳的待办关联（shelves/a.json），可从回滚包取回",
            "导入后有 2 条收纳关联无对应本机待办",
            "导入后有 1 条收纳关联不确定或内容不同（shelves/b.json）",
            "隔离文件 1 份（不完整），将原样保留：todos/bad.corrupt-1",
        ] {
            assert!(joined.contains(expected), "缺少 {expected}：{joined}");
        }
        assert!(
            view.lines
                .iter()
                .any(|l| !l.warning && l.text == "将保留本机 2 份历史文件")
        );
        assert!(
            view.lines
                .iter()
                .any(|l| !l.warning && l.text == "确认后可从备份 ZIP 提取历史待办")
        );
        assert!(!joined.contains("已从备份恢复"));
        assert!(!joined.contains("已保留本机"));
        assert!(!joined.contains("清除队列"));
        assert!(!joined.contains("包内独有未混入"));
    }

    #[test]
    fn empty_db_restore_preview_and_result_show_relative_rollback_path() {
        let mut report = base_report(LegacyTodoRestoreDisposition::RestoredFromPackage);
        report.restored_files = vec!["todos/inbox.json".into(), "todo-float.json".into()];
        let preview = safe_import_preview_view(&make_preview(report.clone()));
        assert!(
            preview
                .lines
                .iter()
                .any(|l| l.text.contains("空库恢复：将从备份恢复 2 份历史文件"))
        );

        let data_dir = Path::new("/secret/user/lanwork-data");
        let outcome = LegacySafeImportOutcome {
            overview: base_overview(),
            rollback_backup: data_dir.join("backups").join("import-1700000000000-1.zip"),
            legacy: report.clone(),
        };
        let result = safe_import_result_view(&report, &outcome, data_dir, None);
        assert_eq!(result.short, "导入完成");
        assert!(!result.is_error);
        assert!(result.detail.contains("已从备份恢复 2 份历史文件"));
        assert!(
            result
                .detail
                .contains("回滚包：backups/import-1700000000000-1.zip")
        );
        assert!(!result.detail.contains("/secret/user"));
    }

    #[test]
    fn float_only_conflict_states_no_extractable_todos() {
        let mut report = base_report(LegacyTodoRestoreDisposition::PreservedLocalWithConflicts);
        report.preserved_local_files = vec!["todo-float.json".into()];
        report.conflicts = vec![LegacyFileConflict {
            file: "todo-float.json".into(),
            kind: LegacyConflictKind::DifferentContent,
        }];
        report.package_has_extractable_todos = false;

        let preview = safe_import_preview_view(&make_preview(report.clone()));
        assert!(
            preview
                .lines
                .iter()
                .any(|l| l.warning && l.text.contains("备份不含可提取的历史待办 JSON"))
        );

        let data_dir = Path::new(r"C:\Users\private\Lanwork");
        let outcome = LegacySafeImportOutcome {
            overview: base_overview(),
            rollback_backup: PathBuf::from(r"C:\Users\private\Lanwork\backups\import-99.zip"),
            legacy: report.clone(),
        };
        let result = safe_import_result_view(&report, &outcome, data_dir, None);
        assert_eq!(result.short, "已导入（含冲突）");
        assert!(result.is_error);
        assert!(result.detail.contains("备份不含可提取的历史待办 JSON"));
        assert!(result.detail.contains("回滚包：backups/import-99.zip"));
        assert!(
            result
                .lines
                .iter()
                .any(|l| !l.warning && l.text == "已保留本机 1 份历史文件")
        );
        assert!(
            result
                .lines
                .iter()
                .any(|l| !l.warning && l.text == "回滚包：backups/import-99.zip")
        );
        assert!(
            result
                .lines
                .iter()
                .any(|l| l.warning && l.text == "备份不含可提取的历史待办 JSON")
        );
        assert!(!result.detail.contains(r"C:\Users\private"));
    }

    #[test]
    fn rollback_display_and_errors_never_leak_absolute_paths() {
        let data_dir = Path::new("/private/home/alice/lanwork");
        assert_eq!(
            rollback_display_path(&data_dir.join("backups/import-1.zip"), data_dir).as_deref(),
            Some("backups/import-1.zip")
        );
        assert_eq!(
            rollback_display_path(Path::new("/other/secret/export-v059.zip"), data_dir).as_deref(),
            Some("export-v059.zip")
        );
        assert_eq!(rollback_display_path(Path::new("/"), data_dir), None);
        assert_eq!(
            rollback_display_path(
                Path::new(r"C:\Users\bob\Lanwork\backups\import-2-1.zip"),
                Path::new(r"C:\Users\bob\Lanwork")
            )
            .as_deref(),
            Some("backups/import-2-1.zip")
        );

        let err = BackupError::io("无法读取", Path::new("/private/home/alice/secret.zip"));
        let msg = sanitize_backup_error_for_ui(&err, data_dir);
        assert_eq!(msg, "无法读取：secret.zip");
        assert!(!msg.contains("/private/home"));
        assert_eq!(safe_import_error_category(&err), "读写失败");

        let stale = BackupError::Rejected("备份包内容已变化或损坏，请重新预览");
        assert!(is_stale_preview_error(&stale));
        assert_eq!(safe_import_error_category(&stale), "预览已失效");
    }

    #[test]
    fn rollback_display_path_normalizes_backslashes_and_control_chars() {
        let base = Path::new("/demo/lanwork");
        assert_eq!(
            rollback_display_path(&base.join(r"backups\import-1.zip"), base).as_deref(),
            Some("backups/import-1.zip")
        );
        assert_eq!(
            rollback_display_path(&base.join(r"backups\nested\import-2-1.zip"), base).as_deref(),
            Some("backups/nested/import-2-1.zip")
        );
        assert_eq!(
            rollback_display_path(&base.join("backups\\.\\imp\nort-1.zip"), base).as_deref(),
            Some("backups/import-1.zip")
        );
        assert_eq!(
            rollback_display_path(&base.join("backups\\..\\import-3.zip"), base).as_deref(),
            Some("backups/import-3.zip")
        );
        assert_eq!(
            rollback_display_path(
                Path::new(r"C:\Users\bob\Lanwork\backups\import-2-1.zip"),
                Path::new(r"C:\Users\bob\Lanwork\")
            )
            .as_deref(),
            Some("backups/import-2-1.zip")
        );
        assert_eq!(
            rollback_display_path(Path::new(r"C:\Users\bob\other\secret.zip"), base).as_deref(),
            Some("secret.zip")
        );
        assert_eq!(
            rollback_display_path(&base.join(r"backups\D:evil.zip"), base),
            None
        );
        assert_eq!(
            rollback_display_path(Path::new(r"C:\"), Path::new(r"C:\")),
            None
        );
        assert_eq!(
            safe_entry_name("todos\\sub\\bad\t.json"),
            "todos/sub/bad.json"
        );
    }

    #[test]
    fn invalid_outcome_and_post_error_never_report_clean_success() {
        let report = base_report(LegacyTodoRestoreDisposition::NoneInEither);
        let data_dir = Path::new("/private/data");

        let bad_rollback = LegacySafeImportOutcome {
            overview: base_overview(),
            rollback_backup: PathBuf::from("/"),
            legacy: report.clone(),
        };
        let r1 = safe_import_result_view(&report, &bad_rollback, data_dir, None);
        assert_eq!(r1.short, "导入结果异常");
        assert!(r1.is_error);
        assert!(r1.detail.contains("回滚包路径异常"));

        let mut mismatch = report.clone();
        mismatch.disposition = LegacyTodoRestoreDisposition::RestoredFromPackage;
        let bad_report = LegacySafeImportOutcome {
            overview: base_overview(),
            rollback_backup: data_dir.join("backups/import-1.zip"),
            legacy: mismatch,
        };
        let r2 = safe_import_result_view(&report, &bad_report, data_dir, None);
        assert_eq!(r2.short, "导入结果异常");
        assert!(r2.is_error);
        assert!(r2.detail.contains("恢复结果与预览不一致"));

        let ok_outcome = LegacySafeImportOutcome {
            overview: base_overview(),
            rollback_backup: data_dir.join("backups/import-1.zip"),
            legacy: report.clone(),
        };
        let r3 = safe_import_result_view(&report, &ok_outcome, data_dir, Some("热键服务没有应答"));
        assert_eq!(r3.short, "已导入，部分未生效");
        assert!(r3.is_error);
        assert!(r3.detail.contains("热键服务没有应答"));
        assert!(r3.detail.contains("回滚包：backups/import-1.zip"));
    }

    #[test]
    fn state_machine_handles_cancel_dir_switch_swap_retry_and_late_replies() {
        let temp = TempDir::new();
        let dir_a = temp.0.join("data-a");
        let dir_b = temp.0.join("data-b");
        let store = Store::open(StorePaths {
            data_dir: dir_a.clone(),
            cache_dir: temp.0.join("cache"),
            user_profile: temp.0.join("profile"),
            local_app_data: temp.0.join("local"),
        })
        .unwrap();
        let backup = BackupCommands::open(store);
        let pkg = temp.0.join("pkg.zip");
        backup.export(&pkg, 1000).unwrap();
        let confirmation = backup.prepare_import_preserving_legacy_todos(&pkg).unwrap();

        let mut state = SafeImportState::default();

        // 过期序号被丢弃。
        let s1 = state.begin_prepare();
        let s2 = state.begin_prepare();
        assert!(!state.finish_prepare(
            s1,
            dir_a.clone(),
            &dir_a,
            pkg.clone(),
            Ok(confirmation.clone())
        ));
        assert!(!state.is_confirming());

        // 目录已切换时拒收预览。
        assert!(state.finish_prepare(
            s2,
            dir_a.clone(),
            &dir_b,
            pkg.clone(),
            Ok(confirmation.clone())
        ));
        assert!(!state.is_confirming());
        assert_eq!(state.view().status, "预览已失效");

        // 正常预览并取消。
        let s3 = state.begin_prepare();
        assert!(state.finish_prepare(
            s3,
            dir_a.clone(),
            &dir_a,
            pkg.clone(),
            Ok(confirmation.clone())
        ));
        assert!(state.is_confirming());
        state.cancel();
        assert!(!state.is_confirming());
        assert_eq!(state.view().status, "");

        // 预览后临时错误（如线程启动失败）保留待确认凭据，支持重试。
        let s4 = state.begin_prepare();
        state.finish_prepare(
            s4,
            dir_a.clone(),
            &dir_a,
            pkg.clone(),
            Ok(confirmation.clone()),
        );
        let (c1, _, _, _) = state.begin_confirm().unwrap();
        assert!(state.fail_confirm_spawn(c1, "不能开始导入"));
        assert!(state.is_confirming());
        assert_eq!(state.view().status, "导入失败");

        // 包被换错误必须清除待确认凭据，要求重新预览。
        let (c2, _, _, _) = state.begin_confirm().unwrap();
        let stale_err = SafeImportError::from_backup_error(
            &BackupError::Rejected("备份包内容已变化或损坏，请重新预览"),
            &dir_a,
        );
        assert_eq!(
            state.finish_confirm(c2, dir_a.clone(), &dir_a, Err(stale_err), None),
            SafeImportConfirmOutcome::Rejected {
                stale_preview: true,
                local_changed: false,
            }
        );
        assert!(!state.is_confirming());
        assert_eq!(state.view().status, "导入失败");

        // 无待确认凭据时不能开始确认。
        assert!(state.begin_confirm().is_none());

        // 切换数据目录作废待确认预览。
        let s5 = state.begin_prepare();
        state.finish_prepare(s5, dir_a.clone(), &dir_a, pkg, Ok(confirmation));
        assert!(state.is_confirming());
        state.invalidate();
        assert!(!state.is_confirming());
    }

    #[test]
    fn reload_after_import_clears_confirmation_and_keeps_rollback_and_errors() {
        let temp = TempDir::new();
        let dir_a = temp.0.join("data-a");
        let store = Store::open(StorePaths {
            data_dir: dir_a.clone(),
            cache_dir: temp.0.join("cache"),
            user_profile: temp.0.join("profile"),
            local_app_data: temp.0.join("local"),
        })
        .unwrap();
        let backup = BackupCommands::open(store);
        let pkg = temp.0.join("pkg.zip");
        backup.export(&pkg, 1000).unwrap();
        let confirmation = backup.prepare_import_preserving_legacy_todos(&pkg).unwrap();

        let mut state = SafeImportState::default();
        let s = state.begin_prepare();
        assert!(state.finish_prepare(s, dir_a.clone(), &dir_a, pkg, Ok(confirmation.clone())));
        let (cseq, _, cdir, _) = state.begin_confirm().unwrap();
        let reload_err = BackupError::ReloadAfterImport {
            outcome: Box::new(LegacySafeImportOutcome {
                overview: confirmation.preview().preview.overview.clone(),
                rollback_backup: dir_a.join("backups").join("import-9000-1.zip"),
                legacy: confirmation.preview().legacy.clone(),
            }),
            source: storage::Error::Startup(StartupError::Load {
                message: format!("坏路径：{}", dir_a.join("secret.json").display()),
            }),
        };
        assert_eq!(safe_import_error_category(&reload_err), "导入后重载失败");
        let ui_err = SafeImportError::from_backup_error(&reload_err, &dir_a);
        assert!(ui_err.applied_after_write.is_some());
        assert!(std::mem::size_of::<SafeImportError>() <= 128);
        assert_eq!(ui_err.message, "加载失败");
        assert!(!ui_err.message.contains("secret.json"));

        assert_eq!(
            state.finish_confirm(cseq, cdir, &dir_a, Err(ui_err), None),
            SafeImportConfirmOutcome::Applied { invalid: false }
        );
        assert!(!state.is_confirming(), "已写盘后必须清除待确认凭据");
        assert!(state.begin_confirm().is_none());
        let view = state.view();
        assert_eq!(view.status, "已导入，部分未生效");
        assert!(view.result_error);
        assert!(
            view.result_lines
                .iter()
                .any(|l| !l.warning && l.text == "回滚包：backups/import-9000-1.zip")
        );
        assert!(
            view.result_lines
                .iter()
                .any(|l| l.warning && l.text == "未生效：加载失败")
        );

        let sanitized = sanitize_post_import_error(
            &format!("无法读取：{}", dir_a.join("user-apps.json").display()),
            &dir_a,
        );
        assert_eq!(sanitized, "无法读取：user-apps.json");
        assert!(!sanitized.contains(&temp.0.display().to_string()));
        assert_eq!(
            sanitize_post_import_error(
                r"写入失败：C:\Users\secret\cfg.json",
                Path::new(r"C:\Users\secret")
            ),
            "写入失败：cfg.json"
        );

        // 多项未生效错误分别分行展示。
        let ok = LegacySafeImportOutcome {
            overview: base_overview(),
            rollback_backup: dir_a.join("backups").join("import-9001.zip"),
            legacy: base_report(LegacyTodoRestoreDisposition::NoneInEither),
        };
        let multi = safe_import_result_view(
            &ok.legacy,
            &ok,
            &dir_a,
            Some("热键服务没有应答\n自定义应用重载失败"),
        );
        assert_eq!(multi.short, "已导入，部分未生效");
        assert!(
            multi
                .lines
                .iter()
                .any(|l| l.warning && l.text == "未生效：热键服务没有应答")
        );
        assert!(
            multi
                .lines
                .iter()
                .any(|l| l.warning && l.text == "未生效：自定义应用重载失败")
        );
    }

    #[test]
    fn retryable_confirm_error_clears_on_retry_updates_and_clears_on_cancel_or_stale() {
        let temp = TempDir::new();
        let dir_a = temp.0.join("data-a");
        let store = Store::open(StorePaths {
            data_dir: dir_a.clone(),
            cache_dir: temp.0.join("cache"),
            user_profile: temp.0.join("profile"),
            local_app_data: temp.0.join("local"),
        })
        .unwrap();
        let backup = BackupCommands::open(store);
        let pkg = temp.0.join("copy.zip");
        backup.export(&pkg, 1000).unwrap();
        let confirmation = backup.prepare_import_preserving_legacy_todos(&pkg).unwrap();

        let mut state = SafeImportState::default();
        let pseq = state.begin_prepare();
        assert!(state.finish_prepare(
            pseq,
            dir_a.clone(),
            &dir_a,
            pkg.clone(),
            Ok(confirmation.clone())
        ));
        assert!(state.is_confirming());

        // 1. 可重试的写前失败：保留预览与待确认凭据，同时写入脱敏告警行。
        let (c1, _, cdir1, _) = state.begin_confirm().unwrap();
        let read_err = SafeImportError::from_backup_error(
            &BackupError::Io {
                path: pkg.clone(),
                action: "无法读取",
            },
            &dir_a,
        );
        assert_eq!(
            state.finish_confirm(c1, cdir1, &dir_a, Err(read_err), None),
            SafeImportConfirmOutcome::Rejected {
                stale_preview: false,
                local_changed: false,
            }
        );
        let v1 = state.view();
        assert!(v1.confirming);
        assert!(!v1.lines.is_empty());
        assert_eq!(v1.status, "导入失败");
        assert!(v1.result_error);
        assert_eq!(v1.result_lines.len(), 1);
        assert!(v1.result_lines[0].warning);
        assert_eq!(v1.result_lines[0].text, "无法读取：copy.zip");

        // 2. 重试 begin_confirm() 立即清除上一轮过时告警，且保留预览与待确认凭据。
        let (c2, _, _, _) = state.begin_confirm().unwrap();
        let v_retry = state.view();
        assert!(v_retry.confirming);
        assert!(!v_retry.lines.is_empty());
        assert_eq!(v_retry.status, "");
        assert_eq!(v_retry.result, "");
        assert!(v_retry.result_lines.is_empty());
        assert!(!v_retry.result_error);

        // 3. 再次失败（线程启动失败）只显示最新原因，不拼接上一轮错误。
        assert!(state.fail_confirm_spawn(c2, "不能开始导入，可重试或取消"));
        let v2 = state.view();
        assert!(v2.confirming);
        assert_eq!(v2.result_lines.len(), 1);
        assert_eq!(v2.result_lines[0].text, "不能开始导入，可重试或取消");

        // 4. 取消后同时清除预览、凭据与旧告警。
        state.cancel();
        let v_cancel = state.view();
        assert!(!v_cancel.confirming);
        assert!(v_cancel.lines.is_empty());
        assert_eq!(v_cancel.status, "");
        assert!(v_cancel.result_lines.is_empty());
        assert!(!v_cancel.result_error);

        // 5. 重新预览后：可重试失败 -> 重试 -> 旧包被换，必须清除待确认凭据并要求重新预览。
        let pseq2 = state.begin_prepare();
        assert!(state.finish_prepare(
            pseq2,
            dir_a.clone(),
            &dir_a,
            pkg.clone(),
            Ok(confirmation.clone())
        ));
        let (c3, _, cdir3, _) = state.begin_confirm().unwrap();
        assert_eq!(
            state.finish_confirm(
                c3,
                cdir3,
                &dir_a,
                Err(SafeImportError::internal("暂不可用", "读取")),
                None
            ),
            SafeImportConfirmOutcome::Rejected {
                stale_preview: false,
                local_changed: false,
            }
        );
        assert!(state.is_confirming());
        let (c4, _, cdir4, _) = state.begin_confirm().unwrap();
        assert!(state.view().result_lines.is_empty());
        let stale_err = SafeImportError::from_backup_error(
            &BackupError::Rejected("备份包内容已变化或损坏，请重新预览"),
            &dir_a,
        );
        assert_eq!(
            state.finish_confirm(c4, cdir4, &dir_a, Err(stale_err), None),
            SafeImportConfirmOutcome::Rejected {
                stale_preview: true,
                local_changed: false,
            }
        );
        let v_stale = state.view();
        assert!(!v_stale.confirming);
        assert!(v_stale.lines.is_empty());
        assert_eq!(v_stale.result_lines.len(), 1);
        assert_eq!(
            v_stale.result_lines[0].text,
            "备份包内容已变化或损坏，请重新预览"
        );
        assert!(state.begin_confirm().is_none());

        // 6. 可重试失败 -> 重试成功：清除待确认凭据且结果不包含旧告警。
        let pseq3 = state.begin_prepare();
        assert!(state.finish_prepare(pseq3, dir_a.clone(), &dir_a, pkg, Ok(confirmation.clone())));
        let (c5, _, cdir5, _) = state.begin_confirm().unwrap();
        let _ = state.finish_confirm(
            c5,
            cdir5,
            &dir_a,
            Err(SafeImportError::internal("首次失败", "读取")),
            None,
        );
        let (c6, _, cdir6, _) = state.begin_confirm().unwrap();
        assert!(state.view().result_lines.is_empty());
        let ok = LegacySafeImportOutcome {
            overview: confirmation.preview().preview.overview.clone(),
            rollback_backup: dir_a.join("backups").join("import-9002.zip"),
            legacy: confirmation.preview().legacy.clone(),
        };
        assert_eq!(
            state.finish_confirm(c6, cdir6, &dir_a, Ok(ok), None),
            SafeImportConfirmOutcome::Applied { invalid: false }
        );
        let v_ok = state.view();
        assert!(!v_ok.confirming);
        assert!(v_ok.result_lines.iter().all(|l| l.text != "首次失败"));
        assert!(
            v_ok.result_lines
                .iter()
                .any(|l| !l.warning && l.text == "回滚包：backups/import-9002.zip")
        );
    }
}
