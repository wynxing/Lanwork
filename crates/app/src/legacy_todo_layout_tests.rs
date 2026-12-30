//! 「设置 → 数据」历史待办只读导出与旧备份 ZIP 直接提取入口的 Slint 布局、交互、键盘、
//! 窄窗、高 DPI、明暗色检查与静态截图生成（#211）。
//! 使用软件渲染，不依赖 Win32 窗口，也不替代 Windows 11 实机交互验收。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use lanwork_core::panel::{
    LEGACY_TODO_EMPTY, LEGACY_TODO_EMPTY_DETAIL, LEGACY_TODO_ZIP_IDLE, LegacyTodoSource,
    LegacyTodoState, legacy_todo_inspect_status,
};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{Panel, SettingsBackup, SettingsLayoutBox, SettingsPageData};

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
    data.set_legacy_status(LEGACY_TODO_EMPTY.into());
    data.set_legacy_zip_status(LEGACY_TODO_ZIP_IDLE.into());
    data.set_legacy_zip_error(false);
    data.set_legacy_detail(LEGACY_TODO_EMPTY_DETAIL.into());
    data.set_legacy_detail_error(false);
    data.set_legacy_export_enabled(false);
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

fn press_key(ui: &Panel, text: SharedString) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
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

fn rich_summary() -> lanwork_core::backup::LegacyTodoExportSummary {
    lanwork_core::backup::LegacyTodoExportSummary {
        lists: 3,
        items: 12,
        active_items: 7,
        completed_items: 2,
        trashed_items: 3,
        shelves_scanned: 2,
        // 2 个含待办关联的收纳分组（样本内含 3 条待办引用）。
        shelf_links: 2,
        mixed_shelves: 1,
        orphaned_shelf_todo_links: 0,
        pending_purge_queue_count: 1,
        quarantined_files: 0,
        unreadable_files: 0,
        warnings: 0,
        complete: true,
    }
}

#[test]
fn legacy_todo_entries_stay_discoverable_and_zip_stays_enabled_when_empty() {
    let (ui, window) = open(false, 760.0, 560.0, 1.0);
    let data = ui.global::<SettingsPageData>();
    let exports = Rc::new(Cell::new(0));
    let extracts = Rc::new(Cell::new(0));
    {
        let exports = Rc::clone(&exports);
        data.on_export_legacy_todos(move || exports.set(exports.get() + 1));
        let extracts = Rc::clone(&extracts);
        data.on_extract_legacy_todos_from_zip(move || extracts.set(extracts.get() + 1));
    }
    pump(&ui, &window);

    let export_btn = data.get_legacy_export_btn();
    let zip_btn = data.get_legacy_zip_btn();
    assert!(export_btn.shown && export_btn.w > 0.0);
    assert!(zip_btn.shown && zip_btn.w > 0.0);

    click(
        &ui,
        export_btn.x + export_btn.w / 2.0,
        export_btn.y + export_btn.h / 2.0,
    );
    click(
        &ui,
        zip_btn.x + zip_btn.w / 2.0,
        zip_btn.y + zip_btn.h / 2.0,
    );
    assert_eq!(exports.get(), 0, "空态本地历史待办按钮禁用");
    assert_eq!(extracts.get(), 1, "零待办时旧备份 ZIP 提取入口仍可用");
}

#[test]
fn legacy_todo_entries_respect_enabled_busy_and_confirming_states() {
    let (ui, window) = open(true, 760.0, 560.0, 1.0);
    let data = ui.global::<SettingsPageData>();
    let status = legacy_todo_inspect_status(&rich_summary());
    data.set_legacy_status(status.short.into());
    data.set_legacy_detail(status.detail.into());
    data.set_legacy_error(status.is_error);
    data.set_legacy_export_enabled(status.can_export);
    data.set_legacy_zip_enabled(true);

    let exports = Rc::new(Cell::new(0));
    let extracts = Rc::new(Cell::new(0));
    {
        let exports = Rc::clone(&exports);
        data.on_export_legacy_todos(move || exports.set(exports.get() + 1));
        let extracts = Rc::clone(&extracts);
        data.on_extract_legacy_todos_from_zip(move || extracts.set(extracts.get() + 1));
    }
    pump(&ui, &window);

    let export_btn = data.get_legacy_export_btn();
    let zip_btn = data.get_legacy_zip_btn();
    click(
        &ui,
        export_btn.x + export_btn.w / 2.0,
        export_btn.y + export_btn.h / 2.0,
    );
    click(
        &ui,
        zip_btn.x + zip_btn.w / 2.0,
        zip_btn.y + zip_btn.h / 2.0,
    );
    assert_eq!(exports.get(), 1);
    assert_eq!(extracts.get(), 1);

    // 忙碌或确认导入期间，两者均禁用不触发。
    data.set_legacy_export_enabled(false);
    data.set_legacy_zip_enabled(false);
    slint::platform::update_timers_and_animations();
    click(
        &ui,
        export_btn.x + export_btn.w / 2.0,
        export_btn.y + export_btn.h / 2.0,
    );
    click(
        &ui,
        zip_btn.x + zip_btn.w / 2.0,
        zip_btn.y + zip_btn.h / 2.0,
    );
    assert_eq!(exports.get(), 1);
    assert_eq!(extracts.get(), 1);
}

#[test]
fn legacy_todo_buttons_respond_to_keyboard_and_let_escape_bubble() {
    let (ui, window) = open(false, 760.0, 560.0, 1.0);
    let data = ui.global::<SettingsPageData>();
    data.set_legacy_export_enabled(true);
    data.set_legacy_zip_enabled(true);
    data.set_legacy_status("清单 3，待办 12".into());

    let exports = Rc::new(Cell::new(0));
    let extracts = Rc::new(Cell::new(0));
    let escapes = Rc::new(Cell::new(0));
    {
        let exports = Rc::clone(&exports);
        data.on_export_legacy_todos(move || exports.set(exports.get() + 1));
        let extracts = Rc::clone(&extracts);
        data.on_extract_legacy_todos_from_zip(move || extracts.set(extracts.get() + 1));
        let escapes = Rc::clone(&escapes);
        ui.on_escape(move || escapes.set(escapes.get() + 1));
    }
    pump(&ui, &window);

    // 通过 Tab 依次聚焦到两个 ActionBtn，用 Enter/Space 触发、Shift+Tab 反向切换，并确认 Esc 放行给面板。
    ui.invoke_focus_root();
    let tab: SharedString = Key::Tab.into();
    let backtab: SharedString = Key::Backtab.into();
    let ret: SharedString = Key::Return.into();
    let space: SharedString = " ".into();
    let esc: SharedString = Key::Escape.into();

    let mut reached_export = false;
    for _ in 0..16 {
        press_key(&ui, tab.clone());
        slint::platform::update_timers_and_animations();
        if data.get_legacy_export_focused() {
            reached_export = true;
            break;
        }
    }
    assert!(reached_export, "Tab 应能到达「导出历史待办」按钮");
    press_key(&ui, ret);
    assert_eq!(exports.get(), 1, "Enter 触发「导出历史待办」");

    press_key(&ui, tab);
    slint::platform::update_timers_and_animations();
    assert!(
        data.get_legacy_zip_focused(),
        "再按 Tab 应到达「选择备份 ZIP」按钮"
    );
    press_key(&ui, space);
    assert_eq!(extracts.get(), 1, "Space 触发「选择备份 ZIP」");

    press_key(&ui, esc);
    assert_eq!(escapes.get(), 1, "ActionBtn 聚焦时 Esc 必须放行给面板关闭");

    press_key(&ui, backtab);
    slint::platform::update_timers_and_animations();
    assert!(
        data.get_legacy_export_focused(),
        "Shift+Tab 应反向回到「导出历史待办」按钮"
    );
}

fn apply_view(ui: &Panel, state: &LegacyTodoState) {
    let data = ui.global::<SettingsPageData>();
    let view = state.view();
    data.set_legacy_status(view.local_status.into());
    data.set_legacy_error(view.local_error);
    data.set_legacy_zip_status(view.zip_status.into());
    data.set_legacy_zip_error(view.zip_error);
    data.set_legacy_detail(view.detail.into());
    data.set_legacy_detail_error(view.detail_error);
    data.set_legacy_export_enabled(view.can_export);
    data.set_legacy_zip_enabled(true);
}

#[test]
fn legacy_todo_layout_fits_on_normal_narrow_and_hidpi_without_overlap() {
    let cases = [
        (false, 760.0, 560.0, 1.0, false, 0),
        (true, 760.0, 560.0, 1.0, false, 2),
        (false, 634.0, 560.0, 1.0, true, 2),
        (true, 760.0, 560.0, 1.5, false, 5),
        (false, 760.0, 560.0, 2.0, false, 1),
    ];
    for (dark, width, height, scale, recovered, backup_count) in cases {
        let (ui, window) = open(dark, width, height, scale);
        let data = ui.global::<SettingsPageData>();
        data.set_import_recovered(recovered);
        data.set_backups(ModelRc::new(VecModel::from(
            (0..backup_count)
                .map(|i| SettingsBackup {
                    label: format!("手动 2026-12-2{} 08:00", i).into(),
                })
                .collect::<Vec<_>>(),
        )));
        let mut quarantined = rich_summary();
        quarantined.quarantined_files = 2;
        quarantined.complete = false;
        let mut state = LegacyTodoState::default();
        state.finish_transfer(LegacyTodoSource::Local, Ok(quarantined));
        apply_view(&ui, &state);
        pump(&ui, &window);

        let scroll = data.get_data_scroll_box();
        let exp_row = data.get_legacy_export_row();
        let exp_btn = data.get_legacy_export_btn();
        let zip_row = data.get_legacy_zip_row();
        let zip_btn = data.get_legacy_zip_btn();
        let detail = data.get_legacy_detail_box();

        assert!(scroll.shown && scroll.w > 0.0 && scroll.h > 0.0);
        assert!(exp_btn.shown && zip_btn.shown && detail.shown);
        assert!(
            exp_btn.x >= scroll.x && exp_btn.x + exp_btn.w <= scroll.x + scroll.w + 0.5,
            "导出按钮越界: w={width} scale={scale} btn={exp_btn:?} scroll={scroll:?}"
        );
        assert!(
            zip_btn.x >= scroll.x && zip_btn.x + zip_btn.w <= scroll.x + scroll.w + 0.5,
            "ZIP 按钮越界: w={width} scale={scale} btn={zip_btn:?} scroll={scroll:?}"
        );
        assert_apart("export_row vs zip_row", &exp_row, &zip_row);
        assert_apart("zip_row vs detail", &zip_row, &detail);
        assert!(
            detail.y >= zip_row.y + zip_row.h - 0.5,
            "详情应在两行下方: detail={detail:?} zip_row={zip_row:?}"
        );
    }
}

#[test]
fn legacy_todo_app_module_logs_only_categories_and_counts() {
    let source = include_str!("settings_page/legacy.rs");
    for forbidden in [
        "status.detail",
        "log_warn(&format!",
        "dest.display()",
        "package.display()",
    ] {
        assert!(
            !source.contains(forbidden),
            "legacy.rs 日志包含禁用片段：{forbidden}"
        );
    }
    assert!(source.contains("legacy_todo_start_failure_log"));
    assert!(source.contains("legacy_todo_export_error_log"));
    assert!(source.contains("legacy_todo_error_category"));
}

#[test]
fn legacy_todo_ui_separates_local_and_zip_status_properties() {
    let (ui, window) = open(false, 760.0, 560.0, 1.0);
    let mut state = LegacyTodoState::default();
    let dir = std::path::PathBuf::from("data-a");
    let seq = state.begin_inspect();
    state.finish_transfer(LegacyTodoSource::Package, Ok(rich_summary()));
    let mut quarantined = rich_summary();
    quarantined.quarantined_files = 2;
    quarantined.complete = false;
    state.finish_inspect(seq, dir.clone(), &dir, Ok(quarantined));
    apply_view(&ui, &state);
    pump(&ui, &window);

    let data = ui.global::<SettingsPageData>();
    assert_eq!(data.get_legacy_status().as_str(), "含隔离文件（2）");
    assert!(data.get_legacy_error());
    assert_eq!(data.get_legacy_zip_status().as_str(), "已提取 12 条");
    assert!(!data.get_legacy_zip_error());
    assert!(data.get_legacy_detail().starts_with("已从备份提取："));
    assert!(!data.get_legacy_detail_error());
    assert_eq!(ui.get_error().as_str(), "");
}

#[test]
#[ignore]
fn legacy_todo_shots() {
    let dir = std::env::var("LANWORK_211_SHOTS").expect("set LANWORK_211_SHOTS");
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

    // 1. 浅色常规窗：有历史待办 + 2 份备份 + 导出成功摘要（无内部术语）
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        data.set_backups(ModelRc::new(VecModel::from(vec![
            SettingsBackup {
                label: "手动 2026-12-29 12:00".into(),
            },
            SettingsBackup {
                label: "自动 2026-12-29".into(),
            },
        ])));
        let mut state = LegacyTodoState::default();
        state.finish_transfer(LegacyTodoSource::Local, Ok(rich_summary()));
        apply_view(&ui, &state);
        save_ppm("data-legacy-rich-light", &ui, &window);
    }

    // 2. 深色常规窗：空态（零待办，本地导出禁用，ZIP 提取可用）
    {
        let (ui, window) = open(true, 760.0, 560.0, 1.0);
        save_ppm("data-legacy-empty-dark", &ui, &window);
    }

    // 3. 浅色常规窗：含隔离文件，显式标示「导出不完整」
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.0);
        let mut q = rich_summary();
        q.quarantined_files = 2;
        q.complete = false;
        let mut state = LegacyTodoState::default();
        state.finish_transfer(LegacyTodoSource::Local, Ok(q));
        apply_view(&ui, &state);
        save_ppm("data-legacy-quarantine-light", &ui, &window);
    }

    // 4. 深色常规窗：Partial 损坏错误（仅数据页展示可读错误及相对路径，底栏不重复）
    {
        let (ui, window) = open(true, 760.0, 560.0, 1.0);
        let d = std::path::PathBuf::from("data-a");
        let msg = "部分历史待办数据无法读取，未写出导出文件：todos/broken.json（JSON 格式无效）";
        let mut state = LegacyTodoState::default();
        let seq = state.begin_inspect();
        state.finish_inspect(seq, d.clone(), &d, Ok(rich_summary()));
        state.finish_transfer(LegacyTodoSource::Local, Err(msg.to_owned()));
        apply_view(&ui, &state);
        save_ppm("data-legacy-error-dark", &ui, &window);
    }

    // 5. 浅色窄窗 (634x560) + 「导入未完成」偏移
    {
        let (ui, window) = open(false, 634.0, 560.0, 1.0);
        let data = ui.global::<SettingsPageData>();
        data.set_import_recovered(true);
        let mut q = rich_summary();
        q.quarantined_files = 1;
        q.complete = false;
        let mut state = LegacyTodoState::default();
        state.finish_transfer(LegacyTodoSource::Local, Ok(q));
        apply_view(&ui, &state);
        save_ppm("data-legacy-narrow-light", &ui, &window);
    }

    // 6. 深色高 DPI (1.5x -> 1140x840)：本地状态与旧备份提取状态分列
    {
        let (ui, window) = open(true, 760.0, 560.0, 1.5);
        let data = ui.global::<SettingsPageData>();
        data.set_backups(ModelRc::new(VecModel::from(vec![SettingsBackup {
            label: "手动 2026-12-29 12:00".into(),
        }])));
        let d = std::path::PathBuf::from("data-a");
        let mut state = LegacyTodoState::default();
        let seq = state.begin_inspect();
        state.finish_transfer(LegacyTodoSource::Package, Ok(rich_summary()));
        state.finish_inspect(seq, d.clone(), &d, Ok(rich_summary()));
        apply_view(&ui, &state);
        save_ppm("data-legacy-hidpi-150-dark", &ui, &window);
    }

    // 7. 浅色常规窗：本地含隔离文件（红色）且迟到检查返回后，旧备份提取成功（正常色）不被覆盖
    {
        let (ui, window) = open(false, 760.0, 560.0, 1.0);
        let d = std::path::PathBuf::from("data-a");
        let mut q = rich_summary();
        q.quarantined_files = 2;
        q.complete = false;
        let mut state = LegacyTodoState::default();
        let seq = state.begin_inspect();
        state.finish_transfer(LegacyTodoSource::Package, Ok(rich_summary()));
        state.finish_inspect(seq, d.clone(), &d, Ok(q));
        apply_view(&ui, &state);
        save_ppm("data-legacy-split-state-light", &ui, &window);
    }
}
