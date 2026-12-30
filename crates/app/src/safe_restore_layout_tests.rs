//! 「设置 → 数据」受保护导入/恢复界面的 Slint 布局、滚动、忙态、明暗色、窄窗、高 DPI
//! 与接线边界测试及静态截图生成（#211）。
//! 使用 Linux 软件渲染，不替代 Windows 11 实机原生文件对话框与键鼠交互验收。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use lanwork_core::backup::{
    LegacyConflictKind, LegacyFileConflict, LegacySafeImportOutcome, LegacySafeImportPreview,
    LegacyTodoRestoreDisposition, LegacyTodoRestoreReport, PackageOverview, PackagePreview,
    RestoreTool,
};
use lanwork_core::panel::{safe_import_preview_view, safe_import_result_view};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{ImportLine, Panel, SettingsBackup, SettingsLayoutBox, SettingsPageData};

thread_local! {
    static CREATED_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        CREATED_WINDOW.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&window)));
        Ok(window)
    }
}

fn ensure_platform() {
    let _ = slint::platform::set_platform(Box::new(Headless));
}

fn open(dark: bool, width: f32, height: f32, scale: f32) -> (Panel, Rc<MinimalSoftwareWindow>) {
    ensure_platform();
    let ui = Panel::new().expect("panel");
    let window = CREATED_WINDOW
        .with(|slot| slot.borrow_mut().take())
        .expect("window adapter");
    ui.set_dark(dark);
    ui.set_solid_color(slint::Color::from_argb_encoded(
        0xff00_0000 | lanwork_core::shell::solid_rgb(dark),
    ));
    ui.set_tab(4);
    ui.set_tab_titles(ModelRc::new(VecModel::from(
        lanwork_core::panel::PanelTab::ALL
            .iter()
            .map(|t| SharedString::from(t.title()))
            .collect::<Vec<_>>(),
    )));
    let data = ui.global::<SettingsPageData>();
    data.set_section(2);
    data.set_data_dir(r"C:\Users\demo\Documents\Lanwork".into());
    data.set_legacy_status("清单 2，待办 8".into());
    data.set_legacy_export_enabled(true);
    data.set_legacy_zip_enabled(true);
    let phys_w = (width * scale).round() as u32;
    let phys_h = (height * scale).round() as u32;
    window.set_size(slint::PhysicalSize::new(phys_w, phys_h));
    ui.set_panel_width(width);
    ui.set_panel_height(height);
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    ui.show().expect("show");
    slint::platform::update_timers_and_animations();
    (ui, window)
}

fn draw(window: &Rc<MinimalSoftwareWindow>) {
    let size = window.size();
    window.request_redraw();
    let _ = window.draw_if_needed(|renderer| {
        let mut buf = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
        renderer.render(&mut buf, size.width as usize);
    });
}

fn pump(ui: &Panel, window: &Rc<MinimalSoftwareWindow>) {
    let data = ui.global::<SettingsPageData>();
    slint::platform::update_timers_and_animations();
    draw(window);
    data.set_layout_tick(data.get_layout_tick() + 1);
    slint::platform::update_timers_and_animations();
    draw(window);
    data.set_layout_tick(data.get_layout_tick() + 1);
    slint::platform::update_timers_and_animations();
    draw(window);
}

fn click(ui: &Panel, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

fn assert_apart(label: &str, a: &SettingsLayoutBox, b: &SettingsLayoutBox) {
    let overlaps = a.shown
        && b.shown
        && a.w > 0.0
        && a.h > 0.0
        && b.w > 0.0
        && b.h > 0.0
        && a.x < b.x + b.w
        && b.x < a.x + a.w
        && a.y < b.y + b.h
        && b.y < a.y + a.h;
    assert!(
        !overlaps,
        "{label} 重叠: ({}, {}, {}, {}) vs ({}, {}, {}, {})",
        a.x, a.y, a.w, a.h, b.x, b.y, b.w, b.h
    );
}

fn rich_conflict_preview() -> LegacySafeImportPreview {
    LegacySafeImportPreview {
        preview: PackagePreview {
            overview: PackageOverview {
                exported_at: 1_700_000_000_000,
                app_version: "0.5.9".to_owned(),
                todos: 12,
                notes: 3,
                shelves: 2,
                config: true,
                user_apps: true,
                watchlist: false,
                github_caches: 0,
            },
            tools: vec![
                RestoreTool {
                    name: "示例配额工具".to_owned(),
                    permissions: vec![
                        "访问 api.example.com".to_owned(),
                        "读取密钥 API_TOKEN 并放入 Authorization 请求头".to_owned(),
                    ],
                    skip_reason: None,
                },
                RestoreTool {
                    name: "broken.tool".to_owned(),
                    permissions: Vec::new(),
                    skip_reason: Some("清单无效".to_owned()),
                },
            ],
        },
        legacy: LegacyTodoRestoreReport {
            disposition: LegacyTodoRestoreDisposition::PreservedLocalWithConflicts,
            local_todo_items: 8,
            package_todo_items: 12,
            restored_files: Vec::new(),
            preserved_local_files: vec!["todos/inbox.json".into(), "todo-float.json".into()],
            unchanged_files: Vec::new(),
            conflicts: vec![
                LegacyFileConflict {
                    file: "todos/inbox.json".into(),
                    kind: LegacyConflictKind::DifferentContent,
                },
                LegacyFileConflict {
                    file: "todos/work.json".into(),
                    kind: LegacyConflictKind::PackageOnlyNotApplied,
                },
            ],
            package_has_extractable_todos: true,
            pre_import_shelves_with_todo_links: 1,
            pre_import_shelf_links_changed: true,
            pre_import_shelf_links_changed_files: vec!["shelves/project.json".into()],
            orphaned_imported_shelf_todo_links: 2,
            uncertain_imported_shelf_todo_links: 1,
            uncertain_imported_shelf_todo_link_files: vec!["shelves/shared.json".into()],
            local_pending_purge_queue_count: 1,
            quarantined_files: vec!["todos/broken.json.corrupt-1".into()],
            complete: false,
        },
    }
}

fn empty_restore_preview() -> LegacySafeImportPreview {
    LegacySafeImportPreview {
        preview: PackagePreview {
            overview: PackageOverview {
                exported_at: 1_700_000_000_000,
                app_version: "0.5.9".to_owned(),
                todos: 12,
                notes: 3,
                shelves: 2,
                config: true,
                user_apps: false,
                watchlist: false,
                github_caches: 0,
            },
            tools: Vec::new(),
        },
        legacy: LegacyTodoRestoreReport {
            disposition: LegacyTodoRestoreDisposition::RestoredFromPackage,
            local_todo_items: 0,
            package_todo_items: 12,
            restored_files: vec!["todos/inbox.json".into(), "todo-float.json".into()],
            preserved_local_files: Vec::new(),
            unchanged_files: Vec::new(),
            conflicts: Vec::new(),
            package_has_extractable_todos: true,
            pre_import_shelves_with_todo_links: 0,
            pre_import_shelf_links_changed: false,
            pre_import_shelf_links_changed_files: Vec::new(),
            orphaned_imported_shelf_todo_links: 0,
            uncertain_imported_shelf_todo_links: 0,
            uncertain_imported_shelf_todo_link_files: Vec::new(),
            local_pending_purge_queue_count: 0,
            quarantined_files: Vec::new(),
            complete: true,
        },
    }
}

fn to_import_lines(lines: Vec<lanwork_core::panel::SafeImportLine>) -> ModelRc<ImportLine> {
    let items: Vec<ImportLine> = lines
        .into_iter()
        .map(|l| ImportLine {
            text: l.text.into(),
            heading: l.heading,
            warning: l.warning,
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn apply_preview(ui: &Panel, preview: &LegacySafeImportPreview) {
    let view = safe_import_preview_view(preview);
    let data = ui.global::<SettingsPageData>();
    data.set_import_confirming(true);
    data.set_import_action("确认导入".into());
    data.set_import_enabled(true);
    data.set_import_overview(view.overview.into());
    data.set_import_status("".into());
    data.set_import_result_lines(ModelRc::new(VecModel::from(Vec::<ImportLine>::new())));
    data.set_import_result_error(false);
    data.set_import_lines(to_import_lines(view.lines));
    data.set_legacy_export_enabled(false);
    data.set_legacy_zip_enabled(false);
}

fn apply_result(ui: &Panel, res: lanwork_core::panel::SafeImportResultView) {
    let data = ui.global::<SettingsPageData>();
    data.set_import_confirming(false);
    data.set_import_status(res.short.into());
    data.set_import_result_lines(to_import_lines(res.lines));
    data.set_import_result_error(res.is_error);
}

fn apply_error_result(ui: &Panel, status: &str, message: &str) {
    let data = ui.global::<SettingsPageData>();
    data.set_import_confirming(false);
    data.set_import_status(status.into());
    data.set_import_result_lines(ModelRc::new(VecModel::from(vec![ImportLine {
        text: message.into(),
        heading: false,
        warning: true,
    }])));
    data.set_import_result_error(true);
}

fn apply_confirm_error(ui: &Panel, preview: &LegacySafeImportPreview, status: &str, message: &str) {
    apply_preview(ui, preview);
    let data = ui.global::<SettingsPageData>();
    data.set_import_status(status.into());
    data.set_import_result_lines(ModelRc::new(VecModel::from(vec![ImportLine {
        text: message.into(),
        heading: false,
        warning: true,
    }])));
    data.set_import_result_error(true);
}

fn clear_confirm_and_result(ui: &Panel) {
    let data = ui.global::<SettingsPageData>();
    data.set_import_confirming(false);
    data.set_import_action("导入".into());
    data.set_import_enabled(true);
    data.set_import_overview("".into());
    data.set_import_lines(ModelRc::new(VecModel::from(Vec::<ImportLine>::new())));
    data.set_import_status("".into());
    data.set_import_result_lines(ModelRc::new(VecModel::from(Vec::<ImportLine>::new())));
    data.set_import_result_error(false);
}

fn long_path_preview() -> LegacySafeImportPreview {
    let mut preview = rich_conflict_preview();
    preview.legacy.conflicts = vec![
        LegacyFileConflict {
            file: "todos/archive-2026-project-alpha-very-long-list-name-01.json".into(),
            kind: LegacyConflictKind::DifferentContent,
        },
        LegacyFileConflict {
            file: "todos/backup-only-historical-sprint-records-2026-q4.json".into(),
            kind: LegacyConflictKind::PackageOnlyNotApplied,
        },
    ];
    preview.legacy.pre_import_shelf_links_changed_files =
        vec!["shelves/research-reading-list-and-references-group.json".into()];
    preview.legacy.uncertain_imported_shelf_todo_link_files =
        vec!["shelves/shared-team-handoff-checklist-2026-12.json".into()];
    preview.legacy.quarantined_files =
        vec!["todos/corrupted-legacy-inbox-snapshot.json.corrupt-1735520000".into()];
    preview
}

#[test]
fn settings_page_wires_only_preview_bound_safe_restore() {
    let settings = include_str!("settings_page.rs");
    let legacy = include_str!("settings_page/legacy.rs");
    assert!(settings.contains("prepare_import_preserving_legacy_todos"));
    assert!(settings.contains("confirm_import_preserving_legacy_todos"));
    assert!(settings.contains("SafeImportState"));
    assert!(settings.contains("self.safe_import.borrow_mut().invalidate()"));
    assert!(settings.contains("catch_unwind"));
    let catalog_pos = settings
        .find("apps.reload_user_catalog()")
        .expect("reload_user_catalog");
    let before_catalog = &settings[catalog_pos.saturating_sub(200)..catalog_pos];
    assert!(
        before_catalog.contains("catch_unwind"),
        "reload_user_catalog 必须包在 catch_unwind 内"
    );
    assert!(settings.contains("applied_after_write"));
    assert!(settings.contains("sanitize_post_import_error"));
    assert!(settings.contains("受保护导入已写入但内存重载失败"));
    assert!(settings.contains("导入后应用运行时配置失败"));
    assert!(settings.contains("导入后重载自定义应用失败"));
    assert!(settings.contains("settle_import_windows(false)"));
    assert!(settings.contains("settle_import_windows(true)"));
    let hold_import_pos = settings.find("Hold::Import =>").expect("Hold::Import arm");
    let hold_import_end = hold_import_pos
        + settings[hold_import_pos..]
            .find("Hold::LegacyExport =>")
            .expect("Hold::LegacyExport arm");
    let hold_import_arm = &settings[hold_import_pos..hold_import_end];
    assert!(
        hold_import_arm.contains("set_import_status(\"\".into())")
            && hold_import_arm.contains("set_import_result_lines")
            && hold_import_arm.contains("set_import_result_error(false)"),
        "Hold::Import 必须立即清除上一轮过时告警"
    );
    assert!(!settings.contains(".import(&path"));
    assert!(!settings.contains(".inspect(&path"));
    assert!(!settings.contains(".import_preserving_legacy_todos("));
    assert!(!settings.contains(".inspect_preserving_legacy_todos("));
    assert!(!settings.contains("pending_import"));
    assert!(legacy.contains("self.safe_import.borrow().is_confirming()"));
    assert!(!legacy.contains("pending_import"));
}

#[test]
fn safe_restore_preview_and_result_fit_small_narrow_and_hidpi_without_overlap() {
    let preview = rich_conflict_preview();
    let cases = [
        (false, 760.0, 560.0, 1.0, false),
        (true, 634.0, 460.0, 1.0, true),
        (false, 760.0, 560.0, 1.5, false),
    ];
    for (dark, width, height, scale, recovered) in cases {
        let (ui, window) = open(dark, width, height, scale);
        let data = ui.global::<SettingsPageData>();
        data.set_import_recovered(recovered);
        data.set_backups(ModelRc::new(VecModel::from(vec![
            SettingsBackup {
                label: "手动 2026-12-30 08:00".into(),
            },
            SettingsBackup {
                label: "自动 2026-12-30".into(),
            },
        ])));
        apply_preview(&ui, &preview);
        pump(&ui, &window);

        let scroll = data.get_data_scroll_box();
        let row = data.get_import_row();
        let tools = data.get_import_tools_box();
        let exp_row = data.get_legacy_export_row();
        assert!(scroll.shown && row.shown && tools.shown);
        assert!(
            tools.x >= scroll.x && tools.x + tools.w <= scroll.x + scroll.w + 0.5,
            "预览区域越界: tools={tools:?} scroll={scroll:?}"
        );
        assert_apart("import_row vs import_tools", &row, &tools);
        assert!(tools.y >= row.y + row.h - 0.5);
        assert!(
            tools.h <= 176.5,
            "预览区域应限制高度以便滚动: h={}",
            tools.h
        );
        assert!(exp_row.shown);
    }

    // 结果区在窄窗、长路径、2.0x 高 DPI 下不越界、不与行重叠且限高可滚动。
    let long_preview = long_path_preview();
    for (dark, width, height, scale) in [
        (false, 634.0, 460.0, 1.0),
        (true, 634.0, 440.0, 1.0),
        (false, 760.0, 560.0, 2.0),
    ] {
        let (ui, window) = open(dark, width, height, scale);
        let data = ui.global::<SettingsPageData>();
        let data_dir = std::path::Path::new(r"C:\Users\demo\Documents\Lanwork");
        let outcome = LegacySafeImportOutcome {
            overview: long_preview.preview.overview.clone(),
            rollback_backup: data_dir.join("backups").join("import-1735520000000-12.zip"),
            legacy: long_preview.legacy.clone(),
        };
        let res = safe_import_result_view(&long_preview.legacy, &outcome, data_dir, None);
        assert!(
            res.lines
                .iter()
                .any(|l| !l.warning && l.text.starts_with("回滚包：backups/import-"))
        );
        assert!(res.lines.iter().any(|l| l.warning));
        apply_result(&ui, res);
        pump(&ui, &window);

        let scroll = data.get_data_scroll_box();
        let row = data.get_import_row();
        let result_box = data.get_import_result_box();
        assert!(result_box.shown && result_box.h > 0.0);
        assert!(
            result_box.h <= 176.5,
            "结果区域应限制高度以便滚动: h={}",
            result_box.h
        );
        assert!(result_box.x + result_box.w <= scroll.x + scroll.w + 0.5);
        assert_apart("import_row vs import_result", &row, &result_box);
    }
}

#[test]
fn safe_restore_busy_state_blocks_import_cancel_and_backup_restore() {
    let (ui, window) = open(false, 760.0, 560.0, 1.0);
    let data = ui.global::<SettingsPageData>();
    let confirms = Rc::new(Cell::new(0));
    let cancels = Rc::new(Cell::new(0));
    let restores = Rc::new(Cell::new(0));
    {
        let confirms = Rc::clone(&confirms);
        data.on_confirm_import(move || confirms.set(confirms.get() + 1));
        let cancels = Rc::clone(&cancels);
        data.on_cancel_import(move || cancels.set(cancels.get() + 1));
        let restores = Rc::clone(&restores);
        data.on_restore_backup(move |_| restores.set(restores.get() + 1));
    }
    data.set_backups(ModelRc::new(VecModel::from(vec![SettingsBackup {
        label: "手动 2026-12-30 08:00".into(),
    }])));
    apply_preview(&ui, &empty_restore_preview());
    data.set_import_enabled(false);
    data.set_backup_enabled(false);
    data.set_import_action("正在导入".into());
    pump(&ui, &window);

    // 点确认导入 / 取消均不触发回调。
    click(&ui, 760.0 - 16.0 - 36.0, 8.0 + 48.0 * 3.0 + 24.0);
    click(
        &ui,
        760.0 - 16.0 - 72.0 - 8.0 - 23.0,
        8.0 + 48.0 * 3.0 + 24.0,
    );
    assert_eq!(confirms.get(), 0);
    assert_eq!(cancels.get(), 0);
    assert_eq!(restores.get(), 0);
}

#[test]
fn safe_restore_confirming_error_is_visible_without_overlap_and_clears_on_retry_or_cancel() {
    let preview = rich_conflict_preview();
    let cases = [
        (false, 760.0, 560.0, 1.0),
        (true, 634.0, 440.0, 1.0),
        (false, 634.0, 440.0, 1.0),
        (false, 760.0, 560.0, 1.5),
    ];
    for (dark, width, height, scale) in cases {
        let (ui, window) = open(dark, width, height, scale);
        let data = ui.global::<SettingsPageData>();
        data.set_backups(ModelRc::new(VecModel::from(vec![SettingsBackup {
            label: "手动 2026-12-30 08:00".into(),
        }])));
        apply_confirm_error(&ui, &preview, "导入失败", "无法读取：copy.zip");
        pump(&ui, &window);

        let scroll = data.get_data_scroll_box();
        let row = data.get_import_row();
        let result_box = data.get_import_result_box();
        let tools = data.get_import_tools_box();
        assert!(scroll.shown && row.shown, "scroll/row 应可见");
        assert!(
            result_box.shown && result_box.h > 0.0,
            "确认态保留预览时错误区必须可见 ({width}x{height}@{scale}, dark={dark}): {result_box:?}"
        );
        assert!(tools.shown && tools.h > 0.0, "预览区必须保留: {tools:?}");
        assert!(result_box.h <= 176.5 && tools.h <= 176.5);
        assert!(
            result_box.x >= scroll.x && result_box.x + result_box.w <= scroll.x + scroll.w + 0.5
        );
        assert!(tools.x >= scroll.x && tools.x + tools.w <= scroll.x + scroll.w + 0.5);
        assert_apart("import_row vs import_result", &row, &result_box);
        assert_apart("import_result vs import_tools", &result_box, &tools);
        assert_apart("import_row vs import_tools", &row, &tools);
        assert!(
            result_box.y >= row.y + row.h - 0.5 && tools.y >= result_box.y + result_box.h - 0.5,
            "错误应紧贴确认行下方且在预览区上方: row={row:?} result={result_box:?} tools={tools:?}"
        );
        assert!(
            result_box.y + result_box.h <= scroll.y + scroll.h + 0.5,
            "即使窄窗长权限预览也必须立刻看见错误: scroll={scroll:?} result={result_box:?}"
        );
    }

    // 真实点击重试与取消：重试期间清除旧告警，新失败只显示最新错误，取消后两者皆隐藏。
    let (ui, window) = open(false, 634.0, 440.0, 1.0);
    let data = ui.global::<SettingsPageData>();
    let confirms = Rc::new(Cell::new(0));
    let cancels = Rc::new(Cell::new(0));
    {
        let confirms = Rc::clone(&confirms);
        data.on_confirm_import(move || confirms.set(confirms.get() + 1));
        let cancels = Rc::clone(&cancels);
        data.on_cancel_import(move || cancels.set(cancels.get() + 1));
    }
    apply_confirm_error(&ui, &preview, "导入失败", "无法读取：copy.zip");
    pump(&ui, &window);
    assert!(data.get_import_result_box().shown);
    assert!(data.get_import_tools_box().shown);

    let row = data.get_import_row();
    // 点击「确认导入」发起重试，模拟 hold(Import) 清除旧告警并进入忙态。
    click(&ui, row.x + row.w - 36.0, row.y + row.h / 2.0);
    assert_eq!(confirms.get(), 1, "点击确认导入应触发重试");
    data.set_import_enabled(false);
    data.set_import_action("正在导入".into());
    data.set_import_status("".into());
    data.set_import_result_lines(ModelRc::new(VecModel::from(Vec::<ImportLine>::new())));
    data.set_import_result_error(false);
    pump(&ui, &window);
    assert!(
        !data.get_import_result_box().shown,
        "重试期间必须清除旧告警"
    );
    assert!(data.get_import_tools_box().shown, "重试期间保留预览");

    // 模拟重试再次失败，更新为新原因。
    apply_confirm_error(&ui, &preview, "导入失败", "不能开始导入，可重试或取消");
    pump(&ui, &window);
    assert!(data.get_import_result_box().shown);
    assert_eq!(data.get_import_result_lines().row_count(), 1);
    assert_eq!(
        data.get_import_result_lines()
            .row_data(0)
            .expect("error line")
            .text
            .as_str(),
        "不能开始导入，可重试或取消"
    );

    // 点击「取消」清除确认态与错误。
    let row = data.get_import_row();
    click(&ui, row.x + row.w - 72.0 - 8.0 - 23.0, row.y + row.h / 2.0);
    assert_eq!(cancels.get(), 1, "点击取消应触发取消回调");
    clear_confirm_and_result(&ui);
    pump(&ui, &window);
    assert!(!data.get_import_result_box().shown);
    assert!(!data.get_import_tools_box().shown);
}

#[test]
#[ignore]
fn safe_restore_shots() {
    let dir = std::env::var("LANWORK_211_RESTORE_SHOTS").expect("set LANWORK_211_RESTORE_SHOTS");
    std::fs::create_dir_all(&dir).expect("create shots dir");

    let save_ppm = |name: &str, ui: &Panel, window: &Rc<MinimalSoftwareWindow>| {
        pump(ui, window);
        let size = window.size();
        let w = size.width as usize;
        let h = size.height as usize;
        window.request_redraw();
        assert!(window.draw_if_needed(|renderer| {
            let mut buf = vec![PremultipliedRgbaColor::default(); w * h];
            renderer.render(&mut buf, w);
            let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
            for p in buf {
                bytes.extend_from_slice(&[p.red, p.green, p.blue]);
            }
            std::fs::write(format!("{dir}/{name}.ppm"), bytes).expect("write ppm");
        }));
    };

    let preview = rich_conflict_preview();
    let data_dir = std::path::Path::new(r"C:\Users\demo\Documents\Lanwork");

    // 1. 浅色常规窗：预览（工具权限 + 冲突 + 收纳关联不确定/孤立/覆盖 + 隔离不完整，将来时）
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        data.set_backups(ModelRc::new(VecModel::from(vec![
            SettingsBackup {
                label: "手动 2026-12-30 08:00".into(),
            },
            SettingsBackup {
                label: "自动 2026-12-30".into(),
            },
        ])));
        apply_preview(&ui, &preview);
        save_ppm("restore-preview-conflicts-light", &ui, &window);
    }

    // 2. 深色常规窗：空库恢复预览（将来时）
    {
        let (ui, window) = open(true, 760.0, 560.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        data.set_backups(ModelRc::new(VecModel::from(vec![SettingsBackup {
            label: "自动 2026-12-30".into(),
        }])));
        apply_preview(&ui, &empty_restore_preview());
        save_ppm("restore-preview-empty-dark", &ui, &window);
    }

    // 3. 浅色常规窗：导入结果（含冲突 + 关联变更/孤立/不确定 + 隔离不完整 + 实际回滚包 -1.zip 相对路径）
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        data.set_backups(ModelRc::new(VecModel::from(vec![SettingsBackup {
            label: "手动 2026-12-30 08:00".into(),
        }])));
        let outcome = LegacySafeImportOutcome {
            overview: preview.preview.overview.clone(),
            rollback_backup: data_dir.join("backups").join("import-1735520000000-1.zip"),
            legacy: preview.legacy.clone(),
        };
        let res = safe_import_result_view(&preview.legacy, &outcome, data_dir, None);
        apply_result(&ui, res);
        save_ppm("restore-result-conflicts-light", &ui, &window);
    }

    // 4. 深色常规窗：包被替换失败提示（无绝对路径泄露，回到可重新预览状态）
    {
        let (ui, window) = open(true, 760.0, 560.0, 1.0);
        apply_error_result(&ui, "导入失败", "备份包内容已变化或损坏，请重新预览");
        save_ppm("restore-error-swapped-dark", &ui, &window);
    }

    // 5. 浅色小窗 (634x440) + 「导入未完成」偏移：长预览可滚动无截断
    {
        let (ui, window) = open(false, 634.0, 440.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        data.set_import_recovered(true);
        apply_preview(&ui, &preview);
        save_ppm("restore-preview-narrow-small-light", &ui, &window);
    }

    // 6. 深色 1.5x 高 DPI：部分未生效告警（磁盘已完成，运行时刷新失败）
    {
        let (ui, window) = open(true, 760.0, 560.0, 1.5);
        let empty = empty_restore_preview();
        let outcome = LegacySafeImportOutcome {
            overview: empty.preview.overview.clone(),
            rollback_backup: data_dir.join("backups").join("import-1735520000000.zip"),
            legacy: empty.legacy.clone(),
        };
        let res =
            safe_import_result_view(&empty.legacy, &outcome, data_dir, Some("热键服务没有应答"));
        apply_result(&ui, res);
        save_ppm("restore-result-partial-hidpi-dark", &ui, &window);
    }

    // 7. 浅色常规窗：忙态禁用（正在导入）
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        apply_preview(&ui, &empty_restore_preview());
        data.set_import_enabled(false);
        data.set_backup_enabled(false);
        data.set_data_dir_enabled(false);
        data.set_export_enabled(false);
        data.set_import_action("正在导入".into());
        save_ppm("restore-busy-light", &ui, &window);
    }

    // 8. 深色窄窗 (634x440)：长相对路径分行结果与可滚动裁剪
    {
        let (ui, window) = open(true, 634.0, 440.0, 1.0);
        let long_preview = long_path_preview();
        let outcome = LegacySafeImportOutcome {
            overview: long_preview.preview.overview.clone(),
            rollback_backup: data_dir.join("backups").join("import-1735520000000-12.zip"),
            legacy: long_preview.legacy.clone(),
        };
        let res = safe_import_result_view(&long_preview.legacy, &outcome, data_dir, None);
        apply_result(&ui, res);
        save_ppm("restore-result-longpath-narrow-dark", &ui, &window);
    }

    // 9. 浅色常规窗：写盘完成但内存重载失败（已导入，部分未生效 + 常规色回滚包 -1.zip + 警示色未生效）
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        data.set_backups(ModelRc::new(VecModel::from(vec![SettingsBackup {
            label: "手动 2026-12-30 08:00".into(),
        }])));
        let outcome = LegacySafeImportOutcome {
            overview: preview.preview.overview.clone(),
            rollback_backup: data_dir.join("backups").join("import-9000-1.zip"),
            legacy: preview.legacy.clone(),
        };
        let res = safe_import_result_view(&preview.legacy, &outcome, data_dir, Some("加载失败"));
        apply_result(&ui, res);
        save_ppm("restore-result-reload-error-light", &ui, &window);
    }

    // 10. 浅色常规窗：确认态可重试写前失败（保留预览 + 取消/确认导入 + 紧贴下方的脱敏错误）
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        data.set_backups(ModelRc::new(VecModel::from(vec![SettingsBackup {
            label: "手动 2026-12-30 08:00".into(),
        }])));
        apply_confirm_error(&ui, &preview, "导入失败", "无法读取：copy.zip");
        save_ppm("restore-confirm-retry-error-light", &ui, &window);
    }

    // 11. 深色窄小窗 (634x440)：确认态可重试写前失败（长权限预览下错误仍立即可见、无重叠）
    {
        let (ui, window) = open(true, 634.0, 440.0, 1.0);
        apply_confirm_error(&ui, &preview, "导入失败", "无法读取：copy.zip");
        save_ppm("restore-confirm-retry-error-narrow-dark", &ui, &window);
    }

    // 12. 浅色 1.5x 高 DPI：确认态可重试写前失败
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.5);
        apply_confirm_error(&ui, &preview, "导入失败", "无法读取：copy.zip");
        save_ppm("restore-confirm-retry-error-hidpi-light", &ui, &window);
    }
}
