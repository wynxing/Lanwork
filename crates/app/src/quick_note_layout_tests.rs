//! `/note` 快速收集预览、错误重试、便签结果菜单与收纳便签引用的 Slint 布局和交互检查。
//! 用软件渲染把真实组件摆出来，不依赖 Win32 窗口。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use lanwork_core::shell::{
    NOTE_CAPTURE_LABEL, NOTE_FLOAT_FAILED, note_capture_preview, note_result_menu,
};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{BarMenuItem, BarRow, Panel, SearchBar, ShelfGroupRow, ShelfRefRow, ShelvesPageData};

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

fn take_window() -> Rc<MinimalSoftwareWindow> {
    CREATED_WINDOW
        .with(|slot| slot.borrow_mut().take())
        .expect("window adapter created")
}

fn setup_bar(dark: bool, width: u32, height: u32) -> (SearchBar, Rc<MinimalSoftwareWindow>) {
    ensure_platform();
    let ui = SearchBar::new().expect("search bar");
    let window = take_window();
    ui.set_dark(dark);
    ui.set_solid_color(if dark {
        slint::Color::from_rgb_u8(0x1c, 0x19, 0x16)
    } else {
        slint::Color::from_rgb_u8(0xfb, 0xf6, 0xee)
    });
    window.set_size(slint::PhysicalSize::new(width, height));
    ui.window()
        .set_size(slint::PhysicalSize::new(width, height));
    ui.show().expect("show");
    slint::platform::update_timers_and_animations();
    (ui, window)
}

fn note_row(title: &str, matched: &str, tail: &str, location: &str) -> BarRow {
    BarRow {
        label_head: title.into(),
        label_match: matched.into(),
        label_tail: tail.into(),
        kind: "便签".into(),
        location: location.into(),
        location_always: false,
        icon: slint::Image::default(),
        has_icon: false,
        draw_glyph: true,
        glyph: 2,
        y: 6.0,
        group_start: false,
    }
}

fn to_bar_menu(body_copyable: bool, can_add_to_shelf: bool) -> Vec<BarMenuItem> {
    note_result_menu("n1", body_copyable, can_add_to_shelf)
        .into_iter()
        .map(|item| BarMenuItem {
            label: item.label.into(),
            hint: item.hint.into(),
            enabled: item.enabled,
        })
        .collect()
}

fn click(ui: &SearchBar, x: f32, y: f32) {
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

#[test]
fn note_capture_preview_and_blank_guard_work_in_search_bar() {
    let (ui, _window) = setup_bar(false, 680, 160);
    let entered = Rc::new(Cell::new(0usize));
    {
        let entered = Rc::clone(&entered);
        ui.on_enter(move |ctrl, shift, alt, meta| {
            assert!(!ctrl && !shift && !alt && !meta);
            entered.set(entered.get() + 1);
        });
    }

    // 输入 `/note 会议纪要`：只显示预览，隐藏旧搜索结果。
    let preview = note_capture_preview("/note 会议纪要").expect("capture preview");
    ui.set_rows(ModelRc::new(VecModel::from(vec![note_row(
        "旧搜索结果",
        "",
        "",
        "",
    )])));
    ui.set_list_content_height(60.0);
    ui.set_text("/note 会议纪要".into());
    ui.set_capture_active(true);
    ui.set_capture_kind(NOTE_CAPTURE_LABEL.into());
    ui.set_capture_title(preview.title.into());
    ui.set_capture_submittable(preview.submittable);
    slint::platform::update_timers_and_animations();

    assert!(ui.get_capture_active());
    assert_eq!(ui.get_capture_title().as_str(), "会议纪要");
    assert!(ui.get_capture_submittable());
    click(&ui, 120.0, 56.0 + 1.0 + 6.0 + 24.0);
    assert_eq!(
        entered.get(),
        0,
        "预览行点击不模拟 Enter，只在普通 Enter 创建"
    );

    // 只有前缀或空白：显示无标题且不可提交，点击同样不触发提交。
    let blank = note_capture_preview("/note   ").expect("blank capture preview");
    assert_eq!(blank.title, "无标题");
    assert!(!blank.submittable);
    ui.set_text("/note   ".into());
    ui.set_capture_title(blank.title.into());
    ui.set_capture_submittable(blank.submittable);
    slint::platform::update_timers_and_animations();
    click(&ui, 120.0, 56.0 + 1.0 + 6.0 + 24.0);
    assert_eq!(entered.get(), 0, "空白收集不可提交");

    // `/notes` 回到普通搜索。
    assert!(note_capture_preview("/notes").is_none());
}

#[test]
fn note_result_menu_disables_empty_body_copy_and_dispatches_enabled_items() {
    let (ui, _window) = setup_bar(false, 680, 240);
    ui.set_rows(ModelRc::new(VecModel::from(vec![note_row(
        "",
        "会议",
        "纪要",
        "第一行\n第二行",
    )])));
    ui.set_list_content_height(60.0);
    ui.set_selected(0);

    let fired = Rc::new(RefCell::new(Vec::<i32>::new()));
    {
        let fired = Rc::clone(&fired);
        ui.on_menu_activate(move |idx| {
            fired.borrow_mut().push(idx);
            idx == 2
        });
    }

    // 空正文：Alt+2 复制正文置灰不可点，Alt+3 加入收纳仍可用。
    ui.set_menu_items(ModelRc::new(VecModel::from(to_bar_menu(false, true))));
    ui.set_menu_anchor_x(180.0);
    ui.set_menu_anchor_y(80.0);
    ui.set_menu_open(true);
    slint::platform::update_timers_and_animations();

    let x = 180.0 + 136.0;
    click(&ui, x, 80.0 + 4.0 + 36.0 + 18.0);
    assert!(fired.borrow().is_empty(), "空正文时复制正文不可点");

    click(&ui, x, 80.0 + 4.0 + 36.0 * 2.0 + 18.0);
    assert_eq!(*fired.borrow(), vec![2]);
    assert!(ui.get_menu_open(), "加入收纳切换到分组列表时保持菜单打开");
}

#[test]
fn shelf_note_ref_open_folder_button_is_disabled_and_ignores_clicks() {
    ensure_platform();
    let panel = Panel::new().expect("panel");
    let win = take_window();
    panel.set_dark(false);
    panel.set_tab(2);
    let data = panel.global::<ShelvesPageData>();
    data.set_groups(ModelRc::new(VecModel::from(vec![ShelfGroupRow {
        name: "资料".into(),
        count: 1,
        todo: SharedString::default(),
        checked: false,
    }])));
    data.set_selected_group(0);
    data.set_group_name("资料".into());
    data.set_refs(ModelRc::new(VecModel::from(vec![ShelfRefRow {
        name: "会议纪要".into(),
        icon: slint::Image::default(),
        has_icon: false,
        missing: false,
        web: false,
        folder: false,
        note: true,
        badge: "便签".into(),
        selected: true,
    }])));
    data.set_selected_ref(0);
    data.set_selected_path("便签 · 会议纪要".into());
    data.set_ref_count(1);
    data.set_can_open_folder(false);
    let folder_clicked = Rc::new(Cell::new(0usize));
    {
        let folder_clicked = Rc::clone(&folder_clicked);
        data.on_open_ref_folder(move || folder_clicked.set(folder_clicked.get() + 1));
    }
    win.set_size(slint::PhysicalSize::new(760, 560));
    panel.window().set_size(slint::PhysicalSize::new(760, 560));
    panel.show().expect("show panel");
    slint::platform::update_timers_and_animations();

    // 「打开所在目录」位于「打开」与「移除引用」之间（底部栏 y≈530）。
    let pos = slint::LogicalPosition::new(620.0, 535.0);
    panel
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: pos });
    panel.window().dispatch_event(WindowEvent::PointerPressed {
        position: pos,
        button: PointerEventButton::Left,
    });
    panel.window().dispatch_event(WindowEvent::PointerReleased {
        position: pos,
        button: PointerEventButton::Left,
    });
    assert!(!data.get_can_open_folder());
    assert_eq!(
        folder_clicked.get(),
        0,
        "便签引用禁用态「打开所在目录」不可触发"
    );
}

#[test]
fn search_bar_swallows_repeat_for_return_escape_and_alt_digits_and_keeps_arrows_and_fresh_press() {
    use slint::platform::Key;

    let (ui, _window) = setup_bar(false, 680, 240);
    let entered = Rc::new(Cell::new(0usize));
    let escaped = Rc::new(Cell::new(0usize));
    let moved = Rc::new(RefCell::new(Vec::<bool>::new()));
    let menu_shortcuts = Rc::new(RefCell::new(Vec::<i32>::new()));
    let shortcuts = Rc::new(RefCell::new(Vec::<i32>::new()));
    {
        let entered = Rc::clone(&entered);
        ui.on_enter(move |_, _, _, _| entered.set(entered.get() + 1));
    }
    {
        let escaped = Rc::clone(&escaped);
        ui.on_escape(move || escaped.set(escaped.get() + 1));
    }
    {
        let moved = Rc::clone(&moved);
        ui.on_move_selection(move |down| moved.borrow_mut().push(down));
    }
    {
        let menu_shortcuts = Rc::clone(&menu_shortcuts);
        ui.on_menu_shortcut(move |d| menu_shortcuts.borrow_mut().push(d));
    }
    {
        let shortcuts = Rc::clone(&shortcuts);
        ui.on_shortcut(move |d| shortcuts.borrow_mut().push(d));
    }

    ui.invoke_focus_input();
    ui.set_text("/note 会议纪要".into());
    ui.set_capture_active(true);
    ui.set_capture_title("会议纪要".into());
    ui.set_capture_submittable(true);
    ui.set_status(NOTE_FLOAT_FAILED.into());
    ui.set_status_is_error(true);
    slint::platform::update_timers_and_animations();

    let send_press = |text: SharedString| {
        ui.window().dispatch_event(WindowEvent::KeyPressed { text });
    };
    let send_repeat = |text: SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressRepeated { text });
    };
    let send_release = |text: SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };

    // Return：首次触发，长按重复忽略，松手再按触发一次（避免保存/悬浮失败下连续创建或重试）。
    let ret: SharedString = Key::Return.into();
    send_press(ret.clone());
    send_repeat(ret.clone());
    send_repeat(ret.clone());
    assert_eq!(entered.get(), 1, "长按 Return 重复不应重复提交");
    send_release(ret.clone());
    send_press(ret.clone());
    assert_eq!(entered.get(), 2, "松手后重新按下 Return 应允许重试");

    // 菜单打开时 Esc：首次仅关菜单，长按重复不级联触发 escape()；松手再按才触发 escape()。
    ui.set_capture_active(false);
    ui.set_menu_items(ModelRc::new(VecModel::from(to_bar_menu(true, true))));
    ui.set_menu_open(true);
    slint::platform::update_timers_and_animations();
    let esc: SharedString = Key::Escape.into();
    send_press(esc.clone());
    assert!(!ui.get_menu_open());
    assert_eq!(escaped.get(), 0);
    send_repeat(esc.clone());
    send_repeat(esc.clone());
    assert_eq!(escaped.get(), 0, "按住 Esc 关菜单后重复不得误清/误收起");
    send_release(esc.clone());
    send_press(esc.clone());
    assert_eq!(escaped.get(), 1, "松手后重新按下 Esc 应正常触发");

    // Alt+数字：菜单态与搜索态都拦截重复，避免误触下一层。
    let alt: SharedString = Key::Alt.into();
    let two: SharedString = "2".into();
    ui.set_menu_open(true);
    send_press(alt.clone());
    send_press(two.clone());
    send_repeat(two.clone());
    send_release(two.clone());
    assert_eq!(*menu_shortcuts.borrow(), vec![2]);
    assert!(shortcuts.borrow().is_empty());
    ui.set_menu_open(false);
    send_press(two.clone());
    send_repeat(two.clone());
    send_release(two.clone());
    send_release(alt.clone());
    assert_eq!(*shortcuts.borrow(), vec![2]);

    // 方向键连发保留。
    let down: SharedString = Key::DownArrow.into();
    let up: SharedString = Key::UpArrow.into();
    send_press(down.clone());
    send_repeat(down.clone());
    send_release(down.clone());
    send_press(up.clone());
    send_repeat(up.clone());
    send_release(up.clone());
    assert_eq!(*moved.borrow(), vec![true, true, false, false]);
}

/// 生成 #212 的实际 Slint 软件渲染截图（PPM）。默认忽略，避免测试写盘。
/// `LANWORK_212_SHOTS=/tmp/lanwork-212-shots cargo test --bin lanwork quick_note_layout_tests::quick_note_shots -- --ignored --exact`
#[test]
#[ignore]
fn quick_note_shots() {
    let dir =
        std::env::var("LANWORK_212_SHOTS").unwrap_or_else(|_| "/tmp/lanwork-212-shots".into());
    std::fs::create_dir_all(&dir).expect("shot dir");

    let paint_bar = |ui: &SearchBar,
                     window: &Rc<MinimalSoftwareWindow>,
                     name: &str,
                     width: u32,
                     height: u32| {
        window.set_size(slint::PhysicalSize::new(width, height));
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let w = width as usize;
        let h = height as usize;
        let rendered = window.draw_if_needed(|renderer| {
            let mut buffer = vec![PremultipliedRgbaColor::default(); w * h];
            renderer.render(&mut buffer, w);
            write_ppm(&format!("{dir}/{name}.ppm"), w, h, &buffer);
        });
        assert!(rendered, "frame {name} should render");
    };

    // 1. 浅色：`/note 会议纪要` 预览。
    let (ui, win) = setup_bar(false, 680, 120);
    ui.set_text("/note 会议纪要".into());
    ui.set_capture_active(true);
    ui.set_capture_kind(NOTE_CAPTURE_LABEL.into());
    ui.set_capture_title("会议纪要".into());
    ui.set_capture_submittable(true);
    ui.set_status("".into());
    ui.set_status_is_error(false);
    paint_bar(&ui, &win, "capture-preview-light", 680, 120);

    // 2. 深色：已保存但悬浮失败，保留草稿并提示重试。
    let (ui, win) = setup_bar(true, 680, 156);
    ui.set_text("/note 会议纪要".into());
    ui.set_capture_active(true);
    ui.set_capture_kind(NOTE_CAPTURE_LABEL.into());
    ui.set_capture_title("会议纪要".into());
    ui.set_capture_submittable(true);
    ui.set_status(NOTE_FLOAT_FAILED.into());
    ui.set_status_is_error(true);
    paint_bar(&ui, &win, "capture-error-retry-dark", 680, 156);

    // 3. 窄窗浅色：只有 `/note ` 空白前缀，显示「无标题」不可提交。
    let (ui, win) = setup_bar(false, 420, 120);
    ui.set_text("/note ".into());
    ui.set_capture_active(true);
    ui.set_capture_kind(NOTE_CAPTURE_LABEL.into());
    ui.set_capture_title("无标题".into());
    ui.set_capture_submittable(false);
    ui.set_status("".into());
    ui.set_status_is_error(false);
    paint_bar(&ui, &win, "capture-blank-narrow", 420, 120);

    // 4. 浅色：便签结果右键菜单（悬浮 / 复制正文 / 加入收纳…）。
    let (ui, win) = setup_bar(false, 680, 232);
    ui.set_text("会议".into());
    ui.set_capture_active(false);
    ui.set_rows(ModelRc::new(VecModel::from(vec![note_row(
        "",
        "会议",
        "纪要",
        "周三评审 #212 验收标准",
    )])));
    ui.set_list_content_height(60.0);
    ui.set_selected(0);
    ui.set_first_shortcut(0);
    ui.set_end_shortcut(1);
    ui.set_menu_items(ModelRc::new(VecModel::from(to_bar_menu(true, true))));
    ui.set_menu_anchor_x(300.0);
    ui.set_menu_anchor_y(84.0);
    ui.set_menu_open(true);
    paint_bar(&ui, &win, "note-menu-light", 680, 232);

    // 5. 深色：空正文时「复制正文」置灰不可点。
    let (ui, win) = setup_bar(true, 680, 232);
    ui.set_text("空白".into());
    ui.set_capture_active(false);
    ui.set_rows(ModelRc::new(VecModel::from(vec![note_row(
        "", "空白", "便签", "",
    )])));
    ui.set_list_content_height(60.0);
    ui.set_selected(0);
    ui.set_first_shortcut(0);
    ui.set_end_shortcut(1);
    ui.set_menu_items(ModelRc::new(VecModel::from(to_bar_menu(false, true))));
    ui.set_menu_anchor_x(300.0);
    ui.set_menu_anchor_y(84.0);
    ui.set_menu_open(true);
    paint_bar(&ui, &win, "note-menu-empty-dark", 680, 232);

    // 6. 深色：面板收纳页显示便签稳定 ID 引用（正常 / 回收站 / 已失效）。
    ensure_platform();
    let panel = Panel::new().expect("panel");
    let panel_win = take_window();
    panel.set_dark(true);
    panel.set_solid_color(slint::Color::from_rgb_u8(0x1c, 0x19, 0x16));
    panel.set_tab(2);
    let data = panel.global::<ShelvesPageData>();
    data.set_groups(ModelRc::new(VecModel::from(vec![ShelfGroupRow {
        name: "Lanwork #212".into(),
        count: 3,
        todo: SharedString::default(),
        checked: false,
    }])));
    data.set_selected_group(0);
    data.set_group_name("Lanwork #212".into());
    data.set_refs(ModelRc::new(VecModel::from(vec![
        ShelfRefRow {
            name: "会议纪要".into(),
            icon: slint::Image::default(),
            has_icon: false,
            missing: false,
            web: false,
            folder: false,
            note: true,
            badge: "便签".into(),
            selected: true,
        },
        ShelfRefRow {
            name: "旧草稿".into(),
            icon: slint::Image::default(),
            has_icon: false,
            missing: false,
            web: false,
            folder: false,
            note: true,
            badge: "回收站".into(),
            selected: false,
        },
        ShelfRefRow {
            name: "便签".into(),
            icon: slint::Image::default(),
            has_icon: false,
            missing: true,
            web: false,
            folder: false,
            note: true,
            badge: "便签已失效".into(),
            selected: false,
        },
    ])));
    data.set_selected_ref(0);
    data.set_selected_path("便签 · 会议纪要".into());
    data.set_ref_count(1);
    data.set_can_open_folder(false);
    panel_win.set_size(slint::PhysicalSize::new(760, 560));
    panel.window().set_size(slint::PhysicalSize::new(760, 560));
    panel.show().expect("show panel");
    slint::platform::update_timers_and_animations();
    panel_win.request_redraw();
    let rendered = panel_win.draw_if_needed(|renderer| {
        let mut buffer = vec![PremultipliedRgbaColor::default(); 760 * 560];
        renderer.render(&mut buffer, 760);
        write_ppm(
            &format!("{dir}/shelf-note-refs-dark.ppm"),
            760,
            560,
            &buffer,
        );
    });
    assert!(rendered, "panel frame should render");
}

fn write_ppm(path: &str, w: usize, h: usize, buffer: &[PremultipliedRgbaColor]) {
    use std::io::Write;
    let mut file = std::fs::File::create(path).expect("ppm");
    write!(file, "P6\n{w} {h}\n255\n").expect("header");
    for pixel in buffer {
        file.write_all(&[pixel.red, pixel.green, pixel.blue])
            .expect("pixel");
    }
}
