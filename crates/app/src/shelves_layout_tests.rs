//! 收纳页多选的布局和点击。软件渲染摆出面板的收纳标签，确认「选择」、勾选和底部操作条互不重叠，
//! 分组行和条目行在行外松开不算点击，右键菜单点得到，Esc 清选择或退出分组多选时不收起面板。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{Panel, ShelfGroupRow, ShelfMenuRow, ShelfRefRow, ShelvesPageData};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn group(name: &str, checked: bool) -> ShelfGroupRow {
    ShelfGroupRow {
        name: name.into(),
        count: 2,
        checked,
    }
}

fn item(name: &str, selected: bool) -> ShelfRefRow {
    ShelfRefRow {
        name: name.into(),
        icon: slint::Image::default(),
        has_icon: false,
        missing: false,
        web: false,
        folder: false,
        note: false,
        badge: SharedString::default(),
        selected,
    }
}

fn menu_row(label: &str, enabled: bool) -> ShelfMenuRow {
    ShelfMenuRow {
        label: label.into(),
        enabled,
        danger: false,
    }
}

fn open() -> Panel {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let _ = slint::platform::set_platform(Box::new(Headless(Rc::clone(&window))));
    window.set_size(slint::PhysicalSize::new(760, 560));
    let ui = Panel::new().expect("panel");
    ui.set_dark(false);
    ui.set_tab(1);
    let data = ui.global::<ShelvesPageData>();
    data.set_groups(ModelRc::new(VecModel::from(vec![
        group("资料", false),
        group("网页", false),
    ])));
    data.set_selected_group(0);
    data.set_group_name("资料".into());
    data.set_refs(ModelRc::new(VecModel::from(vec![
        item("说明.txt", false),
        item("记录.txt", true),
    ])));
    data.set_selected_ref(-1);
    data.set_selecting(false);
    data.set_group_selected_count(0);
    data.set_confirm_groups(false);
    data.set_ref_count(0);
    data.set_confirm_refs(false);
    data.set_menu_open(false);
    data.set_ref_dragging(false);
    ui.show().expect("show");
    slint::platform::update_timers_and_animations();
    refresh(&ui.global::<ShelvesPageData>());
    ui
}

fn refresh(data: &ShelvesPageData) {
    data.set_geometry_refresh(data.get_geometry_refresh().wrapping_add(1));
    slint::platform::update_timers_and_animations();
}

fn click(ui: &Panel, x: f32, y: f32) {
    stroke(ui, (x, y), (x, y), PointerEventButton::Left);
}

fn stroke(ui: &Panel, from: (f32, f32), to: (f32, f32), button: PointerEventButton) {
    let from = slint::LogicalPosition::new(from.0, from.1);
    let to = slint::LogicalPosition::new(to.0, to.1);
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: from });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: from,
        button,
    });
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: to });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: to,
        button,
    });
}

fn press_escape(ui: &Panel) {
    ui.invoke_focus_root();
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: "\u{001b}".into(),
    });
}

fn press_escape_where_focused(ui: &Panel) {
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: "\u{001b}".into(),
    });
}

/// 分组行高与 `shelvespage.slint` 里没有待办标题的行一致。
const GROUP_ROW: f32 = 40.0;

#[test]
fn group_select_bar_sits_between_the_list_and_new_group() {
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let selecting = Rc::new(RefCell::new(Vec::new()));
    let escapes = Rc::new(Cell::new(0));
    {
        let selecting = Rc::clone(&selecting);
        data.on_set_group_selecting(move |active| selecting.borrow_mut().push(active));
        let escapes = Rc::clone(&escapes);
        ui.on_escape(move || escapes.set(escapes.get() + 1));
    }

    let choose_y = data.get_choose_y();
    let choose_h = data.get_choose_h();
    let list_y = data.get_list_y();
    let list_h = data.get_list_h();
    let new_y = data.get_new_y();
    assert!(choose_h > 0.0, "选择按钮有高度");
    assert!(data.get_choose_x() >= 64.0, "选择在侧栏右侧");
    assert!(list_h > 0.0, "分组列表有高度");
    assert!(choose_y + choose_h <= list_y, "选择在列表上方");
    assert_eq!(data.get_bar_h(), 0.0, "未多选时操作条不占高度");
    assert!(
        list_y + list_h <= new_y + 1.0,
        "未多选时列表不压住新建 {list_y}+{list_h} vs {new_y}"
    );
    assert_eq!(data.get_count_label().as_str(), "已选 0 个");

    click(
        &ui,
        data.get_choose_x() + data.get_choose_w() / 2.0,
        choose_y + choose_h / 2.0,
    );
    assert_eq!(*selecting.borrow(), [true]);

    data.set_selecting(true);
    data.set_group_selected_count(1);
    refresh(&data);

    let list_y = data.get_list_y();
    let list_h = data.get_list_h();
    let bar_y = data.get_bar_y();
    let bar_h = data.get_bar_h();
    let new_y = data.get_new_y();
    assert!(bar_h > 40.0, "操作条有计数和按钮");
    assert!(
        list_y + list_h <= bar_y + 1.0,
        "列表不压住操作条 {list_y}+{list_h} vs {bar_y}"
    );
    assert!(
        bar_y + bar_h <= new_y + 1.0,
        "操作条不压住新建 {bar_y}+{bar_h} vs {new_y}"
    );
    assert_eq!(data.get_count_label().as_str(), "已选 1 个");
    assert!(data.get_delete_h() > 0.0, "删除按钮可点");

    press_escape(&ui);
    assert_eq!(selecting.borrow().as_slice(), &[true, false]);
    assert_eq!(escapes.get(), 0, "分组多选时 Esc 不收起面板");

    data.set_selecting(false);
    refresh(&data);
    press_escape(&ui);
    assert_eq!(escapes.get(), 1, "退出多选之后 Esc 仍收起面板");
}

#[test]
fn releasing_outside_a_group_or_item_row_does_not_activate_it() {
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let groups = Rc::new(RefCell::new(Vec::new()));
    let refs = Rc::new(RefCell::new(Vec::new()));
    {
        let groups = Rc::clone(&groups);
        data.on_group_clicked(move |index, ctrl, shift| {
            groups.borrow_mut().push((index, ctrl, shift));
        });
        let refs = Rc::clone(&refs);
        data.on_ref_click(move |index, ctrl, shift| {
            refs.borrow_mut().push((index, ctrl, shift));
        });
    }

    let gx = data.get_groups_x() + 16.0;
    let gy = data.get_groups_y();
    assert!(data.get_groups_h() > GROUP_ROW, "分组列表够两行");
    let row0 = gy + GROUP_ROW / 2.0;
    let row1 = gy + GROUP_ROW + GROUP_ROW / 2.0;
    stroke(&ui, (gx, row0), (gx, row1), PointerEventButton::Left);
    assert!(groups.borrow().is_empty(), "松在下一行没有动作");
    stroke(
        &ui,
        (gx, row0),
        (gx + 400.0, row0),
        PointerEventButton::Left,
    );
    assert!(groups.borrow().is_empty(), "松在列表右侧没有动作");
    click(&ui, gx, row0);
    assert_eq!(groups.borrow().as_slice(), &[(0, false, false)]);

    data.set_selecting(true);
    refresh(&data);
    let before = groups.borrow().len();
    stroke(&ui, (gx, row0), (gx, row1), PointerEventButton::Left);
    assert_eq!(groups.borrow().len(), before, "多选时松在行外也不改勾选");

    let rx = data.get_refs_x() + data.get_tile_w() / 2.0;
    let item0 = data.get_refs_y() + data.get_tile_h() / 2.0;
    assert!(data.get_tile_h() >= 100.0, "取用格够高");
    assert!(data.get_refs_h() > data.get_tile_h(), "条目区高过一格");
    stroke(
        &ui,
        (rx, item0),
        (rx, item0 + data.get_tile_h()),
        PointerEventButton::Left,
    );
    assert!(refs.borrow().is_empty(), "格子外松开没有动作");
    click(&ui, rx, item0);
    assert_eq!(refs.borrow().as_slice(), &[(0, false, false)]);
}

#[test]
fn escape_clears_item_selection_before_leaving_group_select() {
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let cleared = Rc::new(Cell::new(0));
    let selecting = Rc::new(RefCell::new(Vec::new()));
    let escapes = Rc::new(Cell::new(0));
    {
        let cleared = Rc::clone(&cleared);
        data.on_clear_refs(move || cleared.set(cleared.get() + 1));
        let selecting = Rc::clone(&selecting);
        data.on_set_group_selecting(move |active| selecting.borrow_mut().push(active));
        let escapes = Rc::clone(&escapes);
        ui.on_escape(move || escapes.set(escapes.get() + 1));
    }

    data.set_ref_count(2);
    data.set_selecting(true);
    refresh(&data);
    press_escape(&ui);
    assert_eq!(cleared.get(), 1, "先清条目选择");
    assert!(selecting.borrow().is_empty(), "条目还在时不退出分组多选");
    assert_eq!(escapes.get(), 0);

    data.set_ref_count(0);
    press_escape(&ui);
    assert_eq!(selecting.borrow().as_slice(), &[false]);
    assert_eq!(escapes.get(), 0);
}

#[test]
fn right_click_opens_a_menu_that_can_be_hit_and_dismissed() {
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let menus = Rc::new(RefCell::new(Vec::new()));
    let activated = Rc::new(RefCell::new(Vec::new()));
    let closed = Rc::new(Cell::new(0));
    {
        let menus = Rc::clone(&menus);
        data.on_ref_menu(move |index, x, y| menus.borrow_mut().push((index, x, y)));
        let activated = Rc::clone(&activated);
        data.on_menu_activate(move |index| activated.borrow_mut().push(index));
        let closed = Rc::clone(&closed);
        data.on_close_menu(move || closed.set(closed.get() + 1));
    }

    let rx = data.get_refs_x() + data.get_tile_w() / 2.0;
    let item0 = data.get_refs_y() + data.get_tile_h() / 2.0;
    stroke(&ui, (rx, item0), (rx, item0), PointerEventButton::Right);
    assert_eq!(menus.borrow().len(), 1, "行内右键打开菜单");
    assert_eq!(menus.borrow()[0].0, 0);

    data.set_menu_rows(ModelRc::new(VecModel::from(vec![
        menu_row("打开", true),
        menu_row("移动到分组", false),
        menu_row("资料", true),
    ])));
    data.set_menu_x(300.0);
    data.set_menu_y(100.0);
    data.set_menu_open(true);
    slint::platform::update_timers_and_animations();

    let page_x = data.get_page_x();
    let page_y = data.get_page_y();
    assert!(page_x >= 64.0, "页面在侧栏右侧");
    // 菜单相对收纳页。第一项高 32，内边距 4。
    click(&ui, page_x + 300.0 + 40.0, page_y + 100.0 + 4.0 + 16.0);
    assert_eq!(activated.borrow().as_slice(), &[0]);

    data.set_menu_open(true);
    slint::platform::update_timers_and_animations();
    click(
        &ui,
        page_x + 300.0 + 40.0,
        page_y + 100.0 + 4.0 + 32.0 + 16.0,
    );
    assert_eq!(activated.borrow().as_slice(), &[0], "禁用行不触发");

    click(&ui, data.get_page_x() + 24.0, page_y + 80.0);
    assert_eq!(closed.get(), 1, "点菜单外关闭");
}

#[test]
fn group_actions_sit_in_the_more_menu_and_the_path_bar_stays() {
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let moves = Rc::new(RefCell::new(Vec::new()));
    let opens = Rc::new(Cell::new(0));
    {
        let moves = Rc::clone(&moves);
        data.on_move_group(move |up| moves.borrow_mut().push(up));
        let opens = Rc::clone(&opens);
        data.on_open_ref(move || opens.set(opens.get() + 1));
    }

    data.set_can_up(true);
    data.set_ref_count(1);
    data.set_selected_path("D:\\虚构\\封面.pdf".into());
    refresh(&data);
    refresh(&data);
    assert!(data.get_ref_bar_h() >= 30.0, "选中后底部有路径操作");
    assert!(data.get_tile_cols() >= 2, "面板宽度上至少两列取用格");
    let open_x = data.get_open_x();
    let open_y = data.get_open_y();
    let open_w = data.get_open_w();
    let open_h = data.get_open_h();
    click(&ui, open_x + open_w / 2.0, open_y + open_h / 2.0);
    assert_eq!(
        opens.get(),
        1,
        "底部「打开」能点到 x={open_x} y={open_y} w={open_w} h={open_h}"
    );

    click(
        &ui,
        data.get_more_x() + data.get_more_w() / 2.0,
        data.get_more_y() + data.get_more_h() / 2.0,
    );
    let menu_x = data.get_more_x() + data.get_more_w() - 168.0 + 40.0;
    let up_y = data.get_more_y() + data.get_more_h() + 4.0 + 4.0 + 32.0 + 16.0;
    click(&ui, menu_x, up_y);
    assert_eq!(moves.borrow().as_slice(), &[true], "⋯ 里的上移");
}

#[test]
fn page_escape_closes_the_menu_before_rename_and_keeps_composition() {
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let closed = Rc::new(Cell::new(0));
    let deleted = Rc::new(Cell::new(0));
    let escapes = Rc::new(Cell::new(0));
    {
        let closed = Rc::clone(&closed);
        data.on_close_menu(move || closed.set(closed.get() + 1));
        let deleted = Rc::clone(&deleted);
        data.on_delete_group(move || deleted.set(deleted.get() + 1));
        let escapes = Rc::clone(&escapes);
        ui.on_escape(move || escapes.set(escapes.get() + 1));
    }

    click(
        &ui,
        data.get_more_x() + data.get_more_w() / 2.0,
        data.get_more_y() + data.get_more_h() / 2.0,
    );
    assert!(data.get_group_menu_open(), "点⋯后菜单开着，焦点在页面");
    data.set_composing(true);
    press_escape_where_focused(&ui);
    assert!(data.get_group_menu_open(), "页面组字时 Esc 不关⋯");
    assert_eq!(escapes.get(), 0, "页面组字时不收起");

    data.set_composing(false);
    data.set_menu_open(true);
    data.set_renaming(true);
    press_escape_where_focused(&ui);
    assert!(!data.get_group_menu_open(), "页面上先关⋯");
    assert!(data.get_menu_open(), "右键菜单还在");
    assert!(data.get_renaming(), "重命名还在");
    assert_eq!(closed.get(), 0);
    assert_eq!(escapes.get(), 0);

    press_escape_where_focused(&ui);
    data.set_menu_open(false);
    assert_eq!(closed.get(), 1, "再关右键菜单");
    assert!(data.get_renaming());
    assert_eq!(escapes.get(), 0);

    data.set_confirm_delete(true);
    press_escape_where_focused(&ui);
    assert!(!data.get_renaming(), "然后取消重命名");
    assert!(data.get_confirm_delete());
    // 重命名框消失后焦点不在页面上。点一条取用格把焦点交回页面，再按 Esc。
    click(
        &ui,
        data.get_refs_x() + data.get_tile_w() / 2.0,
        data.get_refs_y() + 24.0,
    );
    press_escape_where_focused(&ui);
    assert!(!data.get_confirm_delete(), "单组确认只撤回");
    assert_eq!(deleted.get(), 0, "不触发删除");
    assert_eq!(escapes.get(), 0, "面板还在");
}

#[test]
fn group_menu_indexes_shift_cleanly_after_retiring_todo_link_entry() {
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let floated = Rc::new(Cell::new(0));
    let deleted = Rc::new(Cell::new(0));
    {
        let floated = Rc::clone(&floated);
        data.on_float_group(move || floated.set(floated.get() + 1));
        let deleted = Rc::clone(&deleted);
        data.on_delete_group(move || deleted.set(deleted.get() + 1));
    }

    // ⋯ 菜单顺序：0 重命名、1 上移、2 下移、3 悬浮、4 删除分组。
    let open_more = || {
        click(
            &ui,
            data.get_more_x() + data.get_more_w() / 2.0,
            data.get_more_y() + data.get_more_h() / 2.0,
        );
    };
    let menu_x = data.get_more_x() + data.get_more_w() - 168.0 + 40.0;
    let menu_item_y =
        |index: f32| data.get_more_y() + data.get_more_h() + 4.0 + 4.0 + index * 32.0 + 16.0;

    open_more();
    click(&ui, menu_x, menu_item_y(3.0));
    assert_eq!(floated.get(), 1, "索引 3 现在是「悬浮」而不是「关联待办」");
    assert!(!data.get_confirm_delete());

    open_more();
    click(&ui, menu_x, menu_item_y(4.0));
    assert!(
        data.get_confirm_delete(),
        "索引 4 现在是「删除分组」并进入确认"
    );
    assert_eq!(deleted.get(), 0, "进入确认不立即删除");

    // 确认高度已收缩为 5 项，点原第 6 项位置不再触发删除或重开菜单误触。
    data.set_confirm_delete(false);
    open_more();
    click(&ui, menu_x, menu_item_y(5.0));
    assert!(!data.get_confirm_delete(), "原索引 5 已不存在");
    assert_eq!(deleted.get(), 0);

    let page_src = include_str!("../ui/shelvespage.slint");
    for retired in [
        "TodoPicker",
        "ShelfLinkRow",
        "ShelfTodoRow",
        "links-open",
        "picker-open",
        "unlink-todo",
        "complete-todo",
        "open-todo",
        "关联待办",
        "解除关联",
    ] {
        assert!(
            !page_src.contains(retired),
            "shelvespage.slint 不应再包含已退役的 {retired}"
        );
    }
}

#[test]
fn group_hit_testing_matches_uniform_40px_rows() {
    use lanwork_core::panel::{ListViewport, group_row_height, hit_row};
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let view = ListViewport {
        x: data.get_groups_x(),
        y: data.get_groups_y(),
        width: data.get_groups_w(),
        height: data.get_groups_h(),
        content_y: data.get_groups_content_y(),
    };
    let row_h = group_row_height(false);
    assert_eq!(row_h, GROUP_ROW);
    let heights = [row_h, row_h, row_h];
    assert_eq!(
        hit_row(view, &heights, view.x + 12.0, view.y + 20.0),
        Some(0)
    );
    assert_eq!(
        hit_row(view, &heights, view.x + 12.0, view.y + 60.0),
        Some(1)
    );
    assert_eq!(
        hit_row(view, &heights, view.x + 12.0, view.y + 100.0),
        Some(2)
    );
}

fn open_sized(
    logical_w: f32,
    logical_h: f32,
    scale: f32,
    dark: bool,
) -> (Panel, Rc<MinimalSoftwareWindow>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let _ = slint::platform::set_platform(Box::new(Headless(Rc::clone(&window))));
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    let phys_w = (logical_w * scale).round() as u32;
    let phys_h = (logical_h * scale).round() as u32;
    window.set_size(slint::PhysicalSize::new(phys_w, phys_h));
    let ui = Panel::new().expect("panel");
    ui.set_panel_width(logical_w);
    ui.set_panel_height(logical_h);
    ui.set_dark(dark);
    ui.set_solid_color(if dark {
        slint::Color::from_rgb_u8(0x1c, 0x19, 0x16)
    } else {
        slint::Color::from_rgb_u8(0xfb, 0xf6, 0xee)
    });
    ui.set_tab(1);
    ui.set_tab_titles(ModelRc::new(VecModel::from(
        lanwork_core::panel::PanelTab::ALL
            .iter()
            .map(|t| slint::SharedString::from(t.title()))
            .collect::<Vec<_>>(),
    )));
    let data = ui.global::<ShelvesPageData>();
    data.set_groups(ModelRc::new(VecModel::from(vec![
        group("工作资料", false),
        group("混合旧组", false),
        group("仅待办历史组", false),
    ])));
    data.set_selected_group(0);
    data.set_group_name("工作资料".into());
    data.set_can_up(false);
    data.set_can_down(true);
    data.set_refs(ModelRc::new(VecModel::from(vec![
        item("项目说明.md", true),
        item("设计文档", false),
        item("Lanwork 规格", false),
        item("会议纪要", false),
        item("归档表格.xlsx", false),
        item("发布会清单.txt", false),
    ])));
    data.set_selected_ref(0);
    data.set_ref_count(1);
    data.set_can_open_folder(true);
    data.set_selected_path(r"C:\Lanwork\项目说明.md".into());
    data.set_selecting(false);
    data.set_group_selected_count(0);
    data.set_confirm_groups(false);
    data.set_confirm_delete(false);
    data.set_confirm_refs(false);
    data.set_menu_open(false);
    data.set_group_menu_open(false);
    data.set_ref_dragging(false);
    ui.window()
        .set_size(slint::PhysicalSize::new(phys_w, phys_h));
    ui.show().expect("show");
    slint::platform::update_timers_and_animations();
    refresh(&ui.global::<ShelvesPageData>());
    (ui, window)
}

fn assert_rect_in_bounds(name: &str, x: f32, y: f32, w: f32, h: f32, win_w: f32, win_h: f32) {
    assert!(w > 0.0 && h > 0.0, "{name}: 尺寸应为正 ({w}x{h})");
    assert!(x >= 0.0, "{name}: 左边界越界 x={x}");
    assert!(y >= 0.0, "{name}: 上边界越界 y={y}");
    assert!(
        x + w <= win_w + 0.5,
        "{name}: 右边界越界 {x}+{w}={right} > {win_w}",
        right = x + w
    );
    assert!(
        y + h <= win_h + 0.5,
        "{name}: 下边界越界 {y}+{h}={bottom} > {win_h}",
        bottom = y + h
    );
}

#[test]
fn narrow_window_keeps_all_shelf_controls_in_bounds_and_scrolls() {
    let win_w = 634.0;
    let win_h = 440.0;
    let (ui, _window) = open_sized(win_w, win_h, 1.0, false);
    for scale in [1.0_f32, 1.5_f32] {
        let phys_w = (win_w * scale).round() as u32;
        let phys_h = (win_h * scale).round() as u32;
        ui.window().dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        ui.window()
            .set_size(slint::PhysicalSize::new(phys_w, phys_h));
        ui.set_panel_width(win_w);
        ui.set_panel_height(win_h);
        let data = ui.global::<ShelvesPageData>();
        data.set_confirm_delete(false);
        data.set_group_menu_open(false);
        slint::platform::update_timers_and_animations();
        refresh(&data);
        let tag = format!("634x440@{scale}x");

        assert!(data.get_page_x() >= 64.0, "{tag}: 收纳页在侧栏右侧");
        assert_rect_in_bounds(
            &format!("{tag} page"),
            data.get_page_x(),
            data.get_page_y(),
            data.get_page_w(),
            data.get_page_h(),
            win_w,
            win_h,
        );
        assert_rect_in_bounds(
            &format!("{tag} more"),
            data.get_more_x(),
            data.get_more_y(),
            data.get_more_w(),
            data.get_more_h(),
            win_w,
            win_h,
        );
        assert_rect_in_bounds(
            &format!("{tag} refs"),
            data.get_refs_x(),
            data.get_refs_y(),
            data.get_refs_w(),
            data.get_refs_h(),
            win_w,
            win_h,
        );
        assert!(data.get_tile_cols() >= 2, "{tag}: 右侧取用格至少两列");
        assert!(
            data.get_tile_w() <= data.get_refs_w(),
            "{tag}: 单格宽度不超引用区"
        );
        assert_rect_in_bounds(
            &format!("{tag} new-group"),
            data.get_new_x(),
            data.get_new_y(),
            data.get_new_w(),
            data.get_new_h(),
            win_w,
            win_h,
        );
        assert!(
            data.get_list_y() + data.get_list_h() <= data.get_new_y() + 1.0,
            "{tag}: 分组列表不压住新建输入框"
        );

        assert_rect_in_bounds(
            &format!("{tag} ref-bar"),
            data.get_ref_bar_x(),
            data.get_ref_bar_y(),
            data.get_ref_bar_w(),
            data.get_ref_bar_h(),
            win_w,
            win_h,
        );
        assert!(
            data.get_refs_y() + data.get_refs_h() <= data.get_ref_bar_y() + 1.0,
            "{tag}: 引用区不压住底部操作条"
        );
        let open_r = (data.get_open_x(), data.get_open_w());
        let folder_r = (data.get_open_folder_x(), data.get_open_folder_w());
        let remove_r = (data.get_remove_ref_x(), data.get_remove_ref_w());
        assert_rect_in_bounds(
            &format!("{tag} open"),
            open_r.0,
            data.get_open_y(),
            open_r.1,
            data.get_open_h(),
            win_w,
            win_h,
        );
        assert_rect_in_bounds(
            &format!("{tag} open-folder"),
            folder_r.0,
            data.get_open_folder_y(),
            folder_r.1,
            data.get_open_folder_h(),
            win_w,
            win_h,
        );
        assert_rect_in_bounds(
            &format!("{tag} remove-ref"),
            remove_r.0,
            data.get_remove_ref_y(),
            remove_r.1,
            data.get_remove_ref_h(),
            win_w,
            win_h,
        );
        assert!(
            open_r.0 + open_r.1 <= folder_r.0 + 0.5,
            "{tag}: 打开与打开所在目录不重叠"
        );
        assert!(
            folder_r.0 + folder_r.1 <= remove_r.0 + 0.5,
            "{tag}: 打开所在目录与移除引用不重叠"
        );

        // 6 条引用在 2 列窄窗下共 3 行，应超出可视高度并支持纵向滚动。
        assert!(
            data.get_refs_content_h() > data.get_refs_h(),
            "{tag}: 6 条引用在窄窗下应可纵向滚动 ({} <= {})",
            data.get_refs_content_h(),
            data.get_refs_h()
        );
        let before_y = data.get_refs_content_y();
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(
                data.get_refs_x() + data.get_refs_w() / 2.0,
                data.get_refs_y() + data.get_refs_h() / 2.0,
            ),
            delta_x: 0.0,
            delta_y: -120.0,
        });
        slint::platform::update_timers_and_animations();
        refresh(&data);
        assert!(
            data.get_refs_content_y() < before_y,
            "{tag}: 向下滚轮后 content-y 应变小 ({before_y} -> {})",
            data.get_refs_content_y()
        );
        // 滚回顶部，供下一轮缩放检查复用。
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(
                data.get_refs_x() + data.get_refs_w() / 2.0,
                data.get_refs_y() + data.get_refs_h() / 2.0,
            ),
            delta_x: 0.0,
            delta_y: 120.0,
        });
        slint::platform::update_timers_and_animations();
        refresh(&data);
        assert!(
            data.get_refs_content_y() >= before_y - 0.5,
            "{tag}: 向上滚轮应能滚回顶部 ({before_y} vs {})",
            data.get_refs_content_y()
        );

        // ⋯ 菜单展开后必须在窗口内。
        click(
            &ui,
            data.get_more_x() + data.get_more_w() / 2.0,
            data.get_more_y() + data.get_more_h() / 2.0,
        );
        refresh(&data);
        assert!(data.get_group_menu_open(), "{tag}: ⋯ 菜单打开");
        assert_rect_in_bounds(
            &format!("{tag} group-menu"),
            data.get_group_menu_draw_x(),
            data.get_group_menu_draw_y(),
            data.get_group_menu_draw_w(),
            data.get_group_menu_draw_h(),
            win_w,
            win_h,
        );
        press_escape_where_focused(&ui);
        assert!(!data.get_group_menu_open(), "{tag}: Esc 关闭 ⋯ 菜单");

        // 删除确认条展开后必须在窗口内，且不压住引用区与底部操作条。
        data.set_confirm_delete(true);
        slint::platform::update_timers_and_animations();
        refresh(&data);
        assert_rect_in_bounds(
            &format!("{tag} confirm-delete"),
            data.get_confirm_delete_x(),
            data.get_confirm_delete_y(),
            data.get_confirm_delete_w(),
            data.get_confirm_delete_h(),
            win_w,
            win_h,
        );
        assert!(
            data.get_confirm_delete_y() + data.get_confirm_delete_h() <= data.get_refs_y() + 1.0,
            "{tag}: 删除确认条不压住引用区"
        );
        assert!(
            data.get_refs_y() + data.get_refs_h() <= data.get_ref_bar_y() + 1.0,
            "{tag}: 删除确认展开后引用区仍不压住底栏"
        );
    }
}

#[test]
fn group_menu_and_confirm_block_underlying_ref_shortcuts_and_keep_escape_ime() {
    let ui = open();
    let data = ui.global::<ShelvesPageData>();
    let removed = Rc::new(Cell::new(0));
    let opened = Rc::new(Cell::new(0));
    let folder = Rc::new(Cell::new(0));
    let selected_all = Rc::new(Cell::new(0));
    let escapes = Rc::new(Cell::new(0));
    {
        let removed = Rc::clone(&removed);
        data.on_remove_ref(move || removed.set(removed.get() + 1));
        let opened = Rc::clone(&opened);
        data.on_open_ref(move || opened.set(opened.get() + 1));
        let folder = Rc::clone(&folder);
        data.on_open_ref_folder(move || folder.set(folder.get() + 1));
        let selected_all = Rc::clone(&selected_all);
        data.on_select_all_refs(move || selected_all.set(selected_all.get() + 1));
        let escapes = Rc::clone(&escapes);
        ui.on_escape(move || escapes.set(escapes.get() + 1));
    }

    data.set_ref_count(1);
    refresh(&data);
    let send_shortcuts = || {
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Delete.into(),
        });
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Return.into(),
        });
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: "\u{0001}".into(),
        });
    };

    // 打开 ⋯ 菜单后焦点在 page-scope，Delete/Enter/Ctrl+A 不得穿透操作底层引用。
    click(
        &ui,
        data.get_more_x() + data.get_more_w() / 2.0,
        data.get_more_y() + data.get_more_h() / 2.0,
    );
    assert!(data.get_group_menu_open());
    send_shortcuts();
    assert_eq!(
        (
            removed.get(),
            opened.get(),
            folder.get(),
            selected_all.get()
        ),
        (0, 0, 0, 0),
        "分组⋯菜单打开时不得误删、误开或全选底层引用"
    );

    // 组字期间 Esc 交给输入法，不关菜单、不收起面板。
    data.set_composing(true);
    press_escape_where_focused(&ui);
    assert!(data.get_group_menu_open(), "组字时 Esc 不关⋯菜单");
    assert_eq!(escapes.get(), 0);
    data.set_composing(false);

    // 确认删除展开时也不得穿透。
    press_escape_where_focused(&ui);
    assert!(!data.get_group_menu_open());
    data.set_confirm_delete(true);
    refresh(&data);
    send_shortcuts();
    assert_eq!(
        (
            removed.get(),
            opened.get(),
            folder.get(),
            selected_all.get()
        ),
        (0, 0, 0, 0),
        "删除确认展开时不得穿透操作底层引用"
    );
    assert!(data.get_confirm_delete());

    // 关闭确认后正常快捷键恢复可用。
    press_escape_where_focused(&ui);
    assert!(!data.get_confirm_delete());
    assert_eq!(escapes.get(), 0);
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: slint::platform::Key::Delete.into(),
    });
    assert_eq!(removed.get(), 1, "无浮层后 Delete 正常触发移除引用");
}

fn write_ppm(
    path: &str,
    w: usize,
    h: usize,
    buffer: &[slint::platform::software_renderer::PremultipliedRgbaColor],
) {
    use std::io::Write;
    let mut file = std::fs::File::create(path).expect("ppm");
    write!(file, "P6\n{w} {h}\n255\n").expect("header");
    for pixel in buffer {
        file.write_all(&[pixel.red, pixel.green, pixel.blue])
            .expect("pixel");
    }
}

fn render_ppm(
    window: &Rc<MinimalSoftwareWindow>,
    ui: &impl ComponentHandle,
    path: &str,
    phys_w: u32,
    phys_h: u32,
    scale: f32,
) {
    use slint::platform::software_renderer::PremultipliedRgbaColor;

    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    window.set_size(slint::PhysicalSize::new(phys_w, phys_h));
    ui.window()
        .set_size(slint::PhysicalSize::new(phys_w, phys_h));
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    let w = phys_w as usize;
    let h = phys_h as usize;
    let drawn = window.draw_if_needed(|renderer| {
        let mut buffer = vec![PremultipliedRgbaColor::default(); w * h];
        renderer.render(&mut buffer, w);
        write_ppm(path, w, h, &buffer);
    });
    assert!(drawn, "frame {path} should render");
}

/// 生成 #211 收纳面板与悬浮窗静态渲染截图（PPM）。默认忽略，避免常规测试写盘。
/// `LANWORK_211_SHELF_SHOTS=/tmp/lanwork-211-shelf-shots cargo test -p lanwork --bin lanwork shelves_layout_tests::shelf_retire_shots -- --ignored --exact`
#[test]
#[ignore]
fn shelf_retire_shots() {
    let dir = std::env::var("LANWORK_211_SHELF_SHOTS")
        .unwrap_or_else(|_| "/tmp/lanwork-211-shelf-shots".into());
    std::fs::create_dir_all(&dir).expect("shot dir");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let _ = slint::platform::set_platform(Box::new(Headless(Rc::clone(&window))));

    let setup_panel = |logical_w: f32,
                       logical_h: f32,
                       scale: f32,
                       dark: bool,
                       menu_open: bool,
                       selected_path: &str| {
        let phys_w = (logical_w * scale).round() as u32;
        let phys_h = (logical_h * scale).round() as u32;
        window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        window.set_size(slint::PhysicalSize::new(phys_w, phys_h));
        let ui = Panel::new().expect("panel");
        ui.set_panel_width(logical_w);
        ui.set_panel_height(logical_h);
        ui.set_dark(dark);
        ui.set_solid_color(if dark {
            slint::Color::from_rgb_u8(0x1c, 0x19, 0x16)
        } else {
            slint::Color::from_rgb_u8(0xfb, 0xf6, 0xee)
        });
        ui.set_tab(1);
        ui.set_tab_titles(ModelRc::new(VecModel::from(
            lanwork_core::panel::PanelTab::ALL
                .iter()
                .map(|t| slint::SharedString::from(t.title()))
                .collect::<Vec<_>>(),
        )));
        let data = ui.global::<ShelvesPageData>();
        data.set_groups(ModelRc::new(VecModel::from(vec![
            ShelfGroupRow {
                name: "工作资料".into(),
                count: 4,
                checked: false,
            },
            ShelfGroupRow {
                name: "混合旧组".into(),
                count: 2,
                checked: false,
            },
            ShelfGroupRow {
                name: "仅待办历史组".into(),
                count: 0,
                checked: false,
            },
        ])));
        data.set_selected_group(0);
        data.set_group_name("工作资料".into());
        data.set_can_up(false);
        data.set_can_down(true);
        data.set_refs(ModelRc::new(VecModel::from(vec![
            ShelfRefRow {
                name: "项目说明.md".into(),
                icon: slint::Image::default(),
                has_icon: false,
                missing: false,
                web: false,
                folder: false,
                note: false,
                badge: SharedString::default(),
                selected: true,
            },
            ShelfRefRow {
                name: "设计文档".into(),
                icon: slint::Image::default(),
                has_icon: false,
                missing: false,
                web: false,
                folder: true,
                note: false,
                badge: SharedString::default(),
                selected: false,
            },
            ShelfRefRow {
                name: "Lanwork 规格".into(),
                icon: slint::Image::default(),
                has_icon: false,
                missing: false,
                web: true,
                folder: false,
                note: false,
                badge: SharedString::default(),
                selected: false,
            },
            ShelfRefRow {
                name: "会议纪要".into(),
                icon: slint::Image::default(),
                has_icon: false,
                missing: false,
                web: false,
                folder: false,
                note: true,
                badge: "便签".into(),
                selected: false,
            },
        ])));
        data.set_selected_ref(0);
        data.set_ref_count(1);
        data.set_can_open_folder(true);
        data.set_selected_path(selected_path.into());
        data.set_group_menu_open(false);
        ui.window()
            .set_size(slint::PhysicalSize::new(phys_w, phys_h));
        ui.show().expect("show");
        slint::platform::update_timers_and_animations();
        refresh(&data);
        if menu_open {
            click(
                &ui,
                data.get_more_x() + data.get_more_w() / 2.0,
                data.get_more_y() + data.get_more_h() / 2.0,
            );
        }
        ui
    };

    let panel_light = setup_panel(760.0, 560.0, 1.0, false, false, r"C:\Lanwork\项目说明.md");
    render_ppm(
        &window,
        &panel_light,
        &format!("{dir}/shelf-panel-light.ppm"),
        760,
        560,
        1.0,
    );

    let panel_dark = setup_panel(760.0, 560.0, 1.0, true, false, r"C:\Lanwork\项目说明.md");
    render_ppm(
        &window,
        &panel_dark,
        &format!("{dir}/shelf-panel-dark.ppm"),
        760,
        560,
        1.0,
    );

    let panel_menu = setup_panel(760.0, 560.0, 1.0, false, true, r"C:\Lanwork\项目说明.md");
    render_ppm(
        &window,
        &panel_menu,
        &format!("{dir}/shelf-panel-menu-light.ppm"),
        760,
        560,
        1.0,
    );

    let panel_narrow = setup_panel(634.0, 440.0, 1.0, false, false, r"C:\Lanwork\项目说明.md");
    render_ppm(
        &window,
        &panel_narrow,
        &format!("{dir}/shelf-panel-narrow-light.ppm"),
        634,
        440,
        1.0,
    );

    let panel_narrow_menu = setup_panel(634.0, 440.0, 1.0, false, true, r"C:\Lanwork\项目说明.md");
    render_ppm(
        &window,
        &panel_narrow_menu,
        &format!("{dir}/shelf-panel-narrow-menu-light.ppm"),
        634,
        440,
        1.0,
    );

    let panel_hidpi = setup_panel(760.0, 560.0, 1.5, true, false, r"C:\Lanwork\项目说明.md");
    render_ppm(
        &window,
        &panel_hidpi,
        &format!("{dir}/shelf-panel-hidpi-150-dark.ppm"),
        1140,
        840,
        1.5,
    );

    let setup_float = |dark: bool, selected: bool| {
        let ui = crate::ShelfFloat::new().expect("shelf float");
        ui.set_dark(dark);
        ui.set_acrylic(false);
        ui.set_solid_color(if dark {
            slint::Color::from_rgb_u8(0x1c, 0x19, 0x16)
        } else {
            slint::Color::from_rgb_u8(0xfb, 0xf6, 0xee)
        });
        ui.set_source("收纳 · 工作资料".into());
        let data = ui.global::<ShelvesPageData>();
        data.set_refs(ModelRc::new(VecModel::from(vec![
            ShelfRefRow {
                name: "项目说明.md".into(),
                icon: slint::Image::default(),
                has_icon: false,
                missing: false,
                web: false,
                folder: false,
                note: false,
                badge: SharedString::default(),
                selected,
            },
            ShelfRefRow {
                name: "会议纪要".into(),
                icon: slint::Image::default(),
                has_icon: false,
                missing: false,
                web: false,
                folder: false,
                note: true,
                badge: "便签".into(),
                selected: false,
            },
        ])));
        data.set_selected_ref(if selected { 0 } else { -1 });
        data.set_selected_path(if selected {
            r"C:\Lanwork\项目说明.md".into()
        } else {
            SharedString::default()
        });
        ui.show().expect("show");
        ui
    };

    let float_light = setup_float(false, false);
    render_ppm(
        &window,
        &float_light,
        &format!("{dir}/shelf-float-light.ppm"),
        320,
        360,
        1.0,
    );

    let float_dark = setup_float(true, true);
    render_ppm(
        &window,
        &float_dark,
        &format!("{dir}/shelf-float-dark-selected.ppm"),
        320,
        360,
        1.0,
    );

    let float_hidpi = setup_float(false, true);
    render_ppm(
        &window,
        &float_hidpi,
        &format!("{dir}/shelf-float-hidpi-150-light.ppm"),
        480,
        540,
        1.5,
    );
}
