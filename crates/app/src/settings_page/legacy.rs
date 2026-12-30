//! 「设置 → 数据」的历史待办只读导出与旧备份 ZIP 直接提取（#211）。
//!
//! 后台线程调用 `BackupCommands::inspect_legacy_todos`、`export_legacy_todos` 与
//! `export_legacy_todos_from_package`，不阻塞界面，也不在 `push` 或每帧渲染时读盘。
//! 状态迁移、并发保护与本地/ZIP 分离由核心层 [`LegacyTodoState`] 统一维护。

use std::path::PathBuf;

use lanwork_core::backup::{BackupCommands, LegacyTodoExportSummary};
use lanwork_core::panel::{LegacyTodoSource, legacy_todo_filename};
use slint::ComponentHandle;

use super::{Hold, Panel, SettingsPage, SettingsPageData, with_settings};

pub(super) fn wire(ui: &Panel) {
    let data = ui.global::<SettingsPageData>();
    data.on_export_legacy_todos(|| with_settings(SettingsPage::export_legacy_todos));
    data.on_extract_legacy_todos_from_zip(|| {
        with_settings(SettingsPage::extract_legacy_todos_from_zip)
    });
}

fn catch_panic<T>(label: &str, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(format!("{label}时发生异常")))
}

impl SettingsPage {
    pub(super) fn push_legacy(&self, ui: &Panel) {
        let data = ui.global::<SettingsPageData>();
        let busy = self.busy.get();
        let confirming = self.pending_import.borrow().is_some();
        let view = self.legacy.borrow().view();
        data.set_legacy_status(view.local_status.as_str().into());
        data.set_legacy_error(view.local_error);
        data.set_legacy_zip_status(view.zip_status.as_str().into());
        data.set_legacy_zip_error(view.zip_error);
        data.set_legacy_detail(view.detail.as_str().into());
        data.set_legacy_detail_error(view.detail_error);
        if !busy {
            data.set_legacy_export_action("导出历史待办".into());
            data.set_legacy_zip_action("选择备份 ZIP".into());
        }
        data.set_legacy_export_enabled(!busy && !confirming && view.can_export);
        // 即使当前目录零待办或正在检查，也不禁用或隐藏从旧备份 ZIP 直接提取入口。
        data.set_legacy_zip_enabled(!busy && !confirming);
    }

    pub(super) fn request_legacy_inspect(&self, ui: &Panel) {
        if self.busy.get() {
            return;
        }
        let dir = self.store.data_dir().to_path_buf();
        let seq = self.legacy.borrow_mut().begin_inspect();
        self.push_legacy(ui);
        let store = self.store.clone();
        let expected_dir = dir.clone();
        let spawned = std::thread::Builder::new()
            .name("lanwork-legacy-inspect".to_owned())
            .spawn(move || {
                let result = catch_panic("检查历史待办", || {
                    BackupCommands::open(store.clone())
                        .inspect_legacy_todos()
                        .map_err(|err| err.to_string())
                });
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
            if self
                .legacy
                .borrow_mut()
                .fail_inspect_spawn(seq, "不能检查历史待办")
            {
                self.push_legacy(ui);
            }
        }
    }

    pub(super) fn finish_legacy_inspect(
        &self,
        ui: &Panel,
        seq: u64,
        dir: PathBuf,
        result: Result<LegacyTodoExportSummary, String>,
    ) {
        let current_dir = self.store.data_dir();
        if self
            .legacy
            .borrow_mut()
            .finish_inspect(seq, dir, current_dir, result)
        {
            self.push_legacy(ui);
        }
    }

    pub(super) fn invalidate_legacy_state(&self, ui: &Panel) {
        self.legacy.borrow_mut().invalidate();
        self.push_legacy(ui);
        if ui.global::<SettingsPageData>().get_section() == 2 {
            self.request_legacy_inspect(ui);
        }
    }

    pub(super) fn export_legacy_todos(&mut self, ui: &Panel) {
        let allowed = !self.busy.get()
            && self.pending_import.borrow().is_none()
            && self.legacy.borrow().can_export_local();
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
                let result = catch_panic("导出历史待办", || {
                    BackupCommands::open(store.clone())
                        .export_legacy_todos(&dest, now_ms)
                        .map_err(|err| err.to_string())
                });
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
                let result = catch_panic("从旧备份提取历史待办", || {
                    BackupCommands::open(store.clone())
                        .export_legacy_todos_from_package(&package, &dest, now_ms)
                        .map_err(|err| err.to_string())
                });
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
        let status = self.legacy.borrow_mut().fail_start(source, message);
        self.store.log_warn(&format!("设置页：{}", status.detail));
        // 可读错误与相对路径仅在数据页详情区展示，不在底栏重复同一完整错误。
        ui.set_error(self.hotkey_error().unwrap_or_default().into());
        self.arm_idle(ui);
    }

    fn finish_legacy_transfer(
        &mut self,
        ui: &Panel,
        source: LegacyTodoSource,
        result: Result<LegacyTodoExportSummary, String>,
    ) {
        self.busy.set(false);
        let status = self.legacy.borrow_mut().finish_transfer(source, result);
        if status.is_error {
            self.store.log_warn(&format!("设置页：{}", status.detail));
        }
        // 可读错误与相对路径仅在数据页详情区展示，不在底栏重复同一完整错误。
        ui.set_error(self.hotkey_error().unwrap_or_default().into());
        self.arm_idle(ui);
    }
}
