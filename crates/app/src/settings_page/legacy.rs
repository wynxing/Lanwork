//! 「设置 → 数据」的历史待办只读导出与旧备份 ZIP 直接提取（#211）。
//!
//! 后台线程调用 `BackupCommands::inspect_legacy_todos`、`export_legacy_todos` 与
//! `export_legacy_todos_from_package`，不阻塞界面，也不在 `push` 或每帧渲染时读盘。
//! 按 `data_dir` 与递增序号丢弃过期检查结果，避免切换数据目录后残留旧目录计数。

use std::path::PathBuf;

use lanwork_core::backup::{BackupCommands, LegacyTodoExportError, LegacyTodoExportSummary};
use lanwork_core::panel::{
    LEGACY_TODO_CHECKING, LegacyTodoSource, legacy_todo_error_status, legacy_todo_export_status,
    legacy_todo_filename, legacy_todo_has_local_data, legacy_todo_inspect_status,
};
use slint::ComponentHandle;

use super::{Hold, Panel, SettingsPage, SettingsPageData, with_settings};

#[derive(Default)]
pub(super) struct LegacyState {
    inspected_dir: Option<PathBuf>,
    seq: u64,
    inspecting: bool,
    can_export: bool,
    status: String,
    detail: String,
    is_error: bool,
}

pub(super) fn wire(ui: &Panel) {
    let data = ui.global::<SettingsPageData>();
    data.on_export_legacy_todos(|| with_settings(SettingsPage::export_legacy_todos));
    data.on_extract_legacy_todos_from_zip(|| {
        with_settings(SettingsPage::extract_legacy_todos_from_zip)
    });
}

impl SettingsPage {
    pub(super) fn push_legacy(&self, ui: &Panel) {
        let data = ui.global::<SettingsPageData>();
        let busy = self.busy.get();
        let confirming = self.pending_import.borrow().is_some();
        let legacy = self.legacy.borrow();
        data.set_legacy_status(legacy.status.as_str().into());
        data.set_legacy_detail(legacy.detail.as_str().into());
        data.set_legacy_error(legacy.is_error);
        if !busy {
            data.set_legacy_export_action("导出历史待办".into());
            data.set_legacy_zip_action("选择备份 ZIP".into());
        }
        data.set_legacy_export_enabled(
            !busy && !confirming && !legacy.inspecting && legacy.can_export,
        );
        // 即使当前目录零待办，也不禁用或隐藏从旧备份 ZIP 直接提取入口。
        data.set_legacy_zip_enabled(!busy && !confirming);
    }

    pub(super) fn ensure_legacy_inspected(&self, ui: &Panel) {
        let dir = self.store.data_dir().to_path_buf();
        let seq = {
            let mut legacy = self.legacy.borrow_mut();
            if legacy.inspected_dir.as_deref() == Some(dir.as_path()) {
                return;
            }
            if legacy.inspecting {
                return;
            }
            legacy.seq = legacy.seq.wrapping_add(1);
            legacy.inspecting = true;
            legacy.can_export = false;
            legacy.status = LEGACY_TODO_CHECKING.to_owned();
            legacy.detail.clear();
            legacy.is_error = false;
            legacy.seq
        };
        self.push_legacy(ui);
        let store = self.store.clone();
        let expected_dir = dir.clone();
        let spawned = std::thread::Builder::new()
            .name("lanwork-legacy-inspect".to_owned())
            .spawn(move || {
                let result = BackupCommands::open(store.clone())
                    .inspect_legacy_todos()
                    .map_err(|err| err.to_string());
                if let Err(err) = slint::invoke_from_event_loop(move || {
                    with_settings(move |page, ui| {
                        page.finish_legacy_inspect(ui, seq, expected_dir, result);
                    });
                }) {
                    store.log_warn(&format!("设置页历史待办检查结果没有交回界面：{err}"));
                }
            });
        if let Err(err) = spawned {
            self.store
                .log_warn(&format!("设置页：无法启动历史待办检查：{err}"));
            let status = legacy_todo_error_status(LegacyTodoSource::Local, "不能检查历史待办");
            let mut legacy = self.legacy.borrow_mut();
            if legacy.seq == seq {
                legacy.inspecting = false;
                legacy.can_export = status.can_export;
                legacy.status = status.short;
                legacy.detail = status.detail;
                legacy.is_error = true;
            }
            drop(legacy);
            self.push_legacy(ui);
        }
    }

    pub(super) fn finish_legacy_inspect(
        &self,
        ui: &Panel,
        seq: u64,
        dir: PathBuf,
        result: Result<LegacyTodoExportSummary, String>,
    ) {
        if dir != self.store.data_dir() {
            return;
        }
        {
            let mut legacy = self.legacy.borrow_mut();
            if legacy.seq != seq {
                return;
            }
            legacy.inspecting = false;
            match result {
                Ok(summary) => {
                    let status = legacy_todo_inspect_status(&summary);
                    legacy.inspected_dir = Some(dir);
                    legacy.can_export = status.can_export;
                    legacy.status = status.short;
                    legacy.detail = status.detail;
                    legacy.is_error = status.is_error;
                }
                Err(message) => {
                    let status = legacy_todo_error_status(LegacyTodoSource::Local, &message);
                    legacy.inspected_dir = None;
                    legacy.can_export = status.can_export;
                    legacy.status = status.short;
                    legacy.detail = status.detail;
                    legacy.is_error = true;
                }
            }
        }
        self.push_legacy(ui);
    }

    pub(super) fn invalidate_legacy_state(&self, ui: &Panel) {
        {
            let mut legacy = self.legacy.borrow_mut();
            legacy.seq = legacy.seq.wrapping_add(1);
            legacy.inspected_dir = None;
            legacy.inspecting = false;
            legacy.can_export = false;
            legacy.status.clear();
            legacy.detail.clear();
            legacy.is_error = false;
        }
        self.push_legacy(ui);
        if ui.global::<SettingsPageData>().get_section() == 2 {
            self.ensure_legacy_inspected(ui);
        }
    }

    pub(super) fn export_legacy_todos(&mut self, ui: &Panel) {
        let allowed = {
            let legacy = self.legacy.borrow();
            !self.busy.get()
                && self.pending_import.borrow().is_none()
                && !legacy.inspecting
                && legacy.can_export
        };
        if !allowed {
            return;
        }
        self.cancel_recording(ui);
        let Some(hwnd) = crate::bar_win::hwnd_of(ui.window()) else {
            self.fail_legacy_start(ui, LegacyTodoSource::Local, "不能选择文件");
            return;
        };
        let now = crate::host::unix_now_ms();
        let suggested = legacy_todo_filename(now);
        match crate::file_pick::pick_legacy_todo_save(hwnd, &suggested) {
            Ok(None) => {}
            Ok(Some(dest)) => self.begin_legacy_export(ui, dest, now),
            Err(message) => self.fail_legacy_start(ui, LegacyTodoSource::Local, &message),
        }
    }

    fn begin_legacy_export(&mut self, ui: &Panel, dest: PathBuf, now_ms: i64) {
        self.hold(ui, Hold::LegacyExport);
        let store = self.store.clone();
        let spawned = std::thread::Builder::new()
            .name("lanwork-legacy-export".to_owned())
            .spawn(move || {
                let result = BackupCommands::open(store.clone()).export_legacy_todos(&dest, now_ms);
                if let Ok(summary) = &result {
                    store.log_info(&format!(
                        "设置页：已只读导出历史待办（清单 {}，待办 {}，隔离 {}，完整 {}）",
                        summary.lists, summary.items, summary.quarantined_files, summary.complete
                    ));
                }
                if let Err(err) = slint::invoke_from_event_loop(move || {
                    with_settings(move |page, ui| {
                        page.finish_legacy_transfer(ui, LegacyTodoSource::Local, result);
                    });
                }) {
                    store.log_warn(&format!("设置页历史待办导出结果没有交回界面：{err}"));
                }
            });
        if spawned.is_err() {
            self.busy.set(false);
            self.fail_legacy_start(ui, LegacyTodoSource::Local, "不能开始导出历史待办");
        }
    }

    pub(super) fn extract_legacy_todos_from_zip(&mut self, ui: &Panel) {
        if self.busy.get() || self.pending_import.borrow().is_some() {
            return;
        }
        self.cancel_recording(ui);
        let Some(hwnd) = crate::bar_win::hwnd_of(ui.window()) else {
            self.fail_legacy_start(ui, LegacyTodoSource::Package, "不能选择文件");
            return;
        };
        let package = match crate::file_pick::pick_legacy_todo_package(hwnd) {
            Ok(None) => return,
            Ok(Some(path)) => path,
            Err(message) => {
                self.fail_legacy_start(ui, LegacyTodoSource::Package, &message);
                return;
            }
        };
        let now = crate::host::unix_now_ms();
        let suggested = legacy_todo_filename(now);
        match crate::file_pick::pick_legacy_todo_save(hwnd, &suggested) {
            Ok(None) => {}
            Ok(Some(dest)) => self.begin_legacy_extract(ui, package, dest, now),
            Err(message) => self.fail_legacy_start(ui, LegacyTodoSource::Package, &message),
        }
    }

    fn begin_legacy_extract(&mut self, ui: &Panel, package: PathBuf, dest: PathBuf, now_ms: i64) {
        self.hold(ui, Hold::LegacyExtract);
        let store = self.store.clone();
        let spawned = std::thread::Builder::new()
            .name("lanwork-legacy-zip".to_owned())
            .spawn(move || {
                let result = BackupCommands::open(store.clone())
                    .export_legacy_todos_from_package(&package, &dest, now_ms);
                if let Ok(summary) = &result {
                    store.log_info(&format!(
                        "设置页：已从旧备份提取历史待办（清单 {}，待办 {}，隔离 {}，完整 {}）",
                        summary.lists, summary.items, summary.quarantined_files, summary.complete
                    ));
                }
                if let Err(err) = slint::invoke_from_event_loop(move || {
                    with_settings(move |page, ui| {
                        page.finish_legacy_transfer(ui, LegacyTodoSource::Package, result);
                    });
                }) {
                    store.log_warn(&format!("设置页旧备份提取结果没有交回界面：{err}"));
                }
            });
        if spawned.is_err() {
            self.busy.set(false);
            self.fail_legacy_start(ui, LegacyTodoSource::Package, "不能开始从旧备份提取");
        }
    }

    fn fail_legacy_start(&self, ui: &Panel, source: LegacyTodoSource, message: &str) {
        let status = legacy_todo_error_status(source, message);
        {
            let mut legacy = self.legacy.borrow_mut();
            legacy.status = status.short;
            legacy.detail = status.detail.clone();
            legacy.is_error = true;
        }
        self.arm_idle(ui);
        self.fail(ui, message);
    }

    fn finish_legacy_transfer(
        &mut self,
        ui: &Panel,
        source: LegacyTodoSource,
        result: Result<LegacyTodoExportSummary, LegacyTodoExportError>,
    ) {
        self.busy.set(false);
        let status = match result {
            Ok(summary) => {
                if source == LegacyTodoSource::Local {
                    self.legacy.borrow_mut().can_export = legacy_todo_has_local_data(&summary);
                }
                legacy_todo_export_status(source, &summary)
            }
            Err(err) => legacy_todo_error_status(source, &err.to_string()),
        };
        let error_bar = status.is_error.then(|| status.detail.clone());
        {
            let mut legacy = self.legacy.borrow_mut();
            legacy.status = status.short;
            legacy.detail = status.detail;
            legacy.is_error = status.is_error;
        }
        match error_bar {
            Some(message) => {
                self.store.log_warn(&format!("设置页：{message}"));
                ui.set_error(message.into());
            }
            None => ui.set_error(self.hotkey_error().unwrap_or_default().into()),
        }
        self.arm_idle(ui);
    }
}
