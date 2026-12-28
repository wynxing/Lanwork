//! 应用墙：搜索条右侧按钮打开的全屏本机应用网格。
//!
//! 列表来自 [`Dispatch::wall_apps`]，涵盖面向用户的可启动来源（开始菜单、商店应用与便携应用）
//! 中未隐藏的条目，不把 PATH 命令铺满应用墙。
//! 打开时搜索条窗口隐藏，应用墙按钮随这扇窗口离开屏幕。墙上空白处的点击留在墙上。
//! 右键菜单和启动与搜索条的应用结果共用 `app_menu` 和 Shell。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lanwork_core::apps::{
    AppEntry, LaunchError, PreparedUninstall, RefreshReport, RemovalPlan, format_refresh_feedback,
};
use lanwork_core::dispatch::{
    Dispatch, ICON_CACHE_ITEMS, IconCache, IconKey, PreloadLoad, RgbaImage, UserBatch, icon_of,
    load_preload, load_preload_disk,
};
use lanwork_core::shell::{AltRoute, WallGrid};
use lanwork_core::shell::{
    AppMenuAction, Backdrop, FILTER_BAND, MonitorArea, WorkArea, alt_route, app_menu_command_with,
    app_menu_with, first_screen, grid, monitor_at, pointed_row, preload_idle, solid_rgb, tile_xy,
    to_logical, visible_indices,
};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{CloseRequestResponse, ComponentHandle, Model as _, ModelRc, VecModel};
use windows::Win32::Foundation::HWND;

use crate::bar_win;
use crate::removal::{self, RemovalDialog, RemovalPhase};
use crate::{AppWall, BarMenuItem, RemovalLine, WallTile};

thread_local! {
    static WALL: RefCell<Option<Wall>> = const { RefCell::new(None) };
}

static WALL_OPEN: AtomicBool = AtomicBool::new(false);
static SEARCH_SHOWN: AtomicBool = AtomicBool::new(false);

/// 界面循环起来之后再等一会儿，让启动画完，然后才预取第一屏。
const PRELOAD_START: Duration = Duration::from_millis(400);
/// 一整轮预取之后再看列表有没有变。
const PRELOAD_PAUSE: Duration = Duration::from_secs(2);
/// 搜索条或应用墙在屏幕上时，隔一小会儿再看是不是空闲了。
const PRELOAD_BUSY: Duration = Duration::from_millis(150);

/// 搜索条窗口是否正在屏幕上。应用墙预取用它判断界面是不是空闲。
pub(crate) fn set_search_shown(shown: bool) {
    SEARCH_SHOWN.store(shown, Ordering::Relaxed);
}

fn set_wall_open(open: bool) {
    WALL_OPEN.store(open, Ordering::Relaxed);
}

fn with_wall(action: impl FnOnce(&mut Wall) + 'static) {
    let deferred = WALL.with(|cell| match cell.try_borrow_mut() {
        Ok(mut slot) => {
            if let Some(wall) = slot.as_mut() {
                action(wall);
            }
            None
        }
        Err(_) => Some(action),
    });
    if let Some(action) = deferred {
        slint::Timer::single_shot(Duration::ZERO, move || with_wall(action));
    }
}

/// 启动时和搜索条一起创建。窗口保持隐藏，直到搜索条上的按钮。
pub(crate) fn install(ui: AppWall, dispatch: Arc<Dispatch>, store: lanwork_core::storage::Store) {
    let tiles = Rc::new(VecModel::<WallTile>::default());
    ui.set_tiles(ModelRc::from(Rc::clone(&tiles)));
    ui.set_menu_items(ModelRc::new(VecModel::<BarMenuItem>::default()));
    let removal_lines = Rc::new(VecModel::<RemovalLine>::default());
    ui.set_removal_lines(ModelRc::from(Rc::clone(&removal_lines)));
    let icon_cache = dispatch.icon_cache();
    let icons = IconPump::start(Arc::clone(&icon_cache), store.clone());
    let (preload_tx, preload_rx) = mpsc::channel();
    start_preload(
        Arc::clone(&icon_cache),
        Arc::clone(&dispatch),
        store.clone(),
        preload_rx,
    );
    slint::Timer::single_shot(PRELOAD_START, move || {
        let _ = preload_tx.send(());
    });

    ui.on_edited(|text| {
        let text = text.to_string();
        with_wall(move |wall| wall.show_filter(&text));
    });
    ui.on_escape(|| with_wall(Wall::escape));
    ui.on_activate(|index| with_wall(move |wall| wall.activate(index)));
    ui.on_open_menu(|index, x, y| with_wall(move |wall| wall.open_menu(index, x, y)));
    ui.on_menu_activate(|index| with_wall(move |wall| wall.menu_activate(index)));
    ui.on_menu_shortcut(|digit| with_wall(move |wall| wall.menu_shortcut(digit)));
    ui.on_removal_cancel(|| with_wall(Wall::cancel_removal));
    ui.on_removal_confirm(|| with_wall(Wall::confirm_removal));
    ui.on_removal_toggle(|index| with_wall(move |wall| wall.toggle_removal(index)));
    ui.on_view_changed(|scroll, viewport| {
        with_wall(move |wall| wall.view_changed(scroll, viewport));
    });
    ui.on_refresh_requested(|| with_wall(Wall::refresh_apps));

    ui.window().on_winit_window_event(|_, event| {
        if matches!(event, winit::event::WindowEvent::Focused(false)) {
            with_wall(Wall::blur);
        }
        EventResult::Propagate
    });
    // Alt+F4 只收起应用墙，回到搜索条，不结束进程。
    ui.window().on_close_requested(|| {
        with_wall(Wall::dismiss_to_bar);
        CloseRequestResponse::KeepWindowShown
    });

    let ready = ui.clone_strong();
    let spawned = slint::spawn_local(async move {
        let window = ready.window().winit_window().await;
        if let Ok(window) = window {
            use winit::platform::windows::WindowExtWindows as _;
            window.set_skip_taskbar(true);
        }
        with_wall(Wall::window_ready);
    });
    if let Err(err) = spawned {
        store.log_warn(&format!("应用墙窗口初始化未排队：{err}"));
    }

    WALL.with(|cell| {
        *cell.borrow_mut() = Some(Wall {
            ui,
            dispatch,
            store,
            tiles,
            entries: Vec::new(),
            icons: HashMap::new(),
            failed: HashSet::new(),
            inflight: HashSet::new(),
            icon_pump: icons,
            grid: grid(1, 0),
            width: 1,
            scroll: 0,
            viewport: 0,
            open: false,
            dark: false,
            hwnd_ready: false,
            launching: false,
            refreshing: false,
            menu_target: None,
            removal: None,
            removal_lines,
            notice: None,
            notice_critical: true,
            window_height: 0,
        });
    });
}

pub(crate) fn apply_theme(dark: bool) {
    with_wall(move |wall| {
        wall.dark = dark;
        wall.ui.set_dark(dark);
        wall.refresh_backdrop();
    });
}

/// 盖住锚点所在的显示器。锚点是搜索条窗口的屏幕左上角。
pub(crate) fn open(anchor: Option<(i32, i32)>) {
    with_wall(move |wall| wall.open_on(anchor));
}

/// 应用墙开着，并且前台就是这扇窗口。句柄还没有时为假。
pub(crate) fn has_foreground() -> bool {
    WALL.with(|cell| {
        let Ok(slot) = cell.try_borrow() else {
            return false;
        };
        let Some(wall) = slot.as_ref() else {
            return false;
        };
        if !wall.open {
            return false;
        }
        wall.hwnd()
            .is_some_and(|hwnd| bar_win::foreground_root() == Some(hwnd))
    })
}

/// 收起应用墙，不收起搜索条。
pub(crate) fn dismiss() {
    with_wall(Wall::dismiss);
}

pub(crate) fn is_open() -> bool {
    WALL.with(|cell| cell.borrow().as_ref().is_some_and(|wall| wall.open))
}

/// 应用墙开着，并且前台仍是应用墙或搜索条。句柄还没有时先留着，避免刚打开就被失焦收起。
pub(crate) fn focus_stays() -> bool {
    if !is_open() {
        return false;
    }
    let foreground = bar_win::foreground_root();
    holds_foreground(foreground) || foreground == crate::searchbar::bar_hwnd()
}

/// 前台是这块应用墙。句柄还没有时先算在内。借不到状态时也先留着。
pub(crate) fn holds_foreground(foreground: Option<HWND>) -> bool {
    WALL.with(|cell| {
        let Ok(slot) = cell.try_borrow() else {
            return true;
        };
        let Some(wall) = slot.as_ref() else {
            return false;
        };
        if !wall.open {
            return false;
        }
        match wall.hwnd() {
            Some(hwnd) => foreground == Some(hwnd),
            None => true,
        }
    })
}

/// 隐藏名单变了之后，开着的应用墙按当前过滤再列一次。
pub(crate) fn finish_uninstall(done: removal::UninstallDone) {
    with_wall(move |wall| wall.apply_uninstall(done));
}

pub(crate) fn finish_delete(rows: Vec<removal::RemovalRow>) {
    with_wall(move |wall| wall.apply_delete(rows));
}

pub(crate) fn finish_clean(result: Result<(), String>) {
    with_wall(move |wall| wall.apply_clean(result));
}

/// 卸载结果没有回到这扇窗口时放开启动中、忙碌和确认框。残留清单留着。
pub(crate) fn release_removal_lock() {
    with_wall(Wall::release_removal_lock);
}

pub(crate) fn reload() {
    with_wall(|wall| {
        if !wall.open {
            return;
        }
        let text = wall.ui.get_text().to_string();
        wall.publish(wall.filtered(&text));
    });
}

struct Wall {
    ui: AppWall,
    dispatch: Arc<Dispatch>,
    store: lanwork_core::storage::Store,
    tiles: Rc<VecModel<WallTile>>,
    entries: Vec<lanwork_core::apps::WallEntry>,
    icons: HashMap<IconKey, slint::Image>,
    failed: HashSet<IconKey>,
    inflight: HashSet<IconKey>,
    icon_pump: IconPump,
    grid: WallGrid,
    width: u32,
    scroll: u32,
    viewport: u32,
    open: bool,
    dark: bool,
    hwnd_ready: bool,
    launching: bool,
    refreshing: bool,
    menu_target: Option<(AppEntry, RemovalPlan)>,
    removal: Option<RemovalDialog>,
    removal_lines: Rc<VecModel<RemovalLine>>,
    notice: Option<String>,
    notice_critical: bool,
    window_height: u32,
}

struct Screen {
    bounds: WorkArea,
    dpi: u32,
}

impl Wall {
    fn window_ready(&mut self) {
        self.hwnd_ready = true;
        if let Some(hwnd) = self.hwnd()
            && !bar_win::remove_caption_buttons(hwnd)
        {
            self.store
                .log_warn("应用墙样式子类没有装上，显示时可能出现标题栏按钮");
        }
        self.refresh_backdrop();
    }

    fn hwnd(&self) -> Option<HWND> {
        if self.hwnd_ready {
            bar_win::hwnd_of(self.ui.window())
        } else {
            None
        }
    }

    fn refresh_backdrop(&mut self) {
        let actual = match self.hwnd() {
            Some(hwnd) => {
                let actual =
                    bar_win::apply_float_backdrop(hwnd, bar_win::current_backdrop(), self.dark);
                // 全屏四角若是圆的，会露出桌面。悬浮窗那一层亚克力在失焦时仍在，
                // 搜索条拿到焦点时墙不会变成一块不透明的纯色。
                bar_win::square_corners(hwnd);
                actual
            }
            None => Backdrop::Solid,
        };
        self.ui.set_acrylic(actual == Backdrop::Acrylic);
        self.ui.set_solid_color(rgb(solid_rgb(self.dark)));
    }

    fn open_on(&mut self, anchor: Option<(i32, i32)>) {
        self.open = true;
        set_wall_open(true);
        self.notice = None;
        self.push_notice();
        self.close_menu();
        self.ui.set_text("".into());
        let screen = screen_at(anchor);
        self.place(&screen);
        self.refresh_backdrop();
        if let Err(err) = self.ui.show() {
            self.open = false;
            set_wall_open(false);
            self.store.log_warn(&format!("应用墙没有显示：{err}"));
            crate::searchbar::set_wall_open(false);
            return;
        }
        if let Some(hwnd) = self.hwnd() {
            bar_win::place_rect(hwnd, screen.bounds);
            bar_win::square_corners(hwnd);
            match bar_win::bring_to_front(hwnd) {
                bar_win::ForegroundTake::Plain => {}
                bar_win::ForegroundTake::AfterInput => {
                    self.store.log_info("应用墙在注入输入后到前台");
                }
                bar_win::ForegroundTake::Failed => {
                    self.store.log_warn("应用墙没有到前台");
                }
            }
        }
        self.width = to_logical(screen.bounds.width(), screen.dpi).max(1);
        self.window_height = to_logical(screen.bounds.height(), screen.dpi);
        self.scroll = 0;
        self.viewport = 0;
        self.icons.clear();
        self.failed.clear();
        self.inflight.clear();
        self.ui.invoke_scroll_to_top();
        self.ui.set_history(0);
        self.publish(self.dispatch.wall_apps(""));
        self.ui.invoke_focus_filter();
        slint::Timer::single_shot(Duration::ZERO, || {
            with_wall(|wall| {
                if !wall.open {
                    return;
                }
                wall.relayout_from_window();
                wall.ui.invoke_report_view();
            });
        });
    }

    fn place(&self, screen: &Screen) {
        let width = u32::try_from(screen.bounds.width()).unwrap_or(1).max(1);
        let height = u32::try_from(screen.bounds.height()).unwrap_or(1).max(1);
        self.ui.window().set_position(slint::PhysicalPosition::new(
            screen.bounds.left,
            screen.bounds.top,
        ));
        self.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
    }

    fn dismiss(&mut self) {
        if self.removal.is_some() || removal::held() {
            return;
        }
        if !self.open {
            return;
        }
        self.open = false;
        set_wall_open(false);
        self.close_menu();
        let _ = self.ui.hide();
        crate::searchbar::set_wall_open(false);
    }

    /// Alt+F4。收起墙并把焦点还给搜索条。
    fn dismiss_to_bar(&mut self) {
        let was_open = self.open;
        self.dismiss();
        if was_open {
            crate::searchbar::focus_input();
        }
    }

    fn escape(&mut self) {
        if self.removal.as_ref().is_some_and(|dialog| dialog.busy) {
            return;
        }
        if self.removal.is_some() {
            self.cancel_removal();
            return;
        }
        if self.ui.get_menu_open() {
            self.close_menu();
            return;
        }
        self.dismiss_to_bar();
    }

    fn blur(&mut self) {
        if !self.open || removal::held() {
            return;
        }
        slint::Timer::single_shot(Duration::ZERO, || {
            if removal::held() || !is_open() || focus_stays() {
                return;
            }
            crate::searchbar::hide_if_visible();
        });
    }

    fn show_filter(&mut self, text: &str) {
        if !self.open {
            return;
        }
        self.notice = None;
        self.push_notice();
        self.close_menu();
        self.scroll = 0;
        self.ui.invoke_scroll_to_top();
        self.publish(self.filtered(text));
    }

    fn filtered(&self, text: &str) -> Vec<lanwork_core::apps::WallEntry> {
        match self.ui.get_history() {
            1 => self.dispatch.wall_history(text, false),
            2 => self.dispatch.wall_history(text, true),
            _ => self.dispatch.wall_apps(text),
        }
    }

    fn publish(&mut self, entries: Vec<lanwork_core::apps::WallEntry>) {
        crate::app_refresh::replace_wall_entries(
            &self.ui,
            &mut self.menu_target,
            &mut self.entries,
            entries,
        );
        let live: HashSet<IconKey> = self
            .entries
            .iter()
            .filter_map(|entry| icon_of(&entry.entry))
            .collect();
        self.icons.retain(|key, _| live.contains(key));
        self.failed.retain(|key| live.contains(key));
        self.inflight.retain(|key| live.contains(key));
        self.push_tiles();
        self.load_icons();
    }

    fn relayout_from_window(&mut self) {
        let size = self.ui.window().size();
        let scale = self.ui.window().scale_factor();
        if size.width == 0 || scale <= 0.0 {
            return;
        }
        let width = px_round(size.width as f32 / scale).max(1);
        if width == self.width {
            self.load_icons();
            return;
        }
        self.width = width;
        self.push_tiles();
        self.load_icons();
    }

    fn push_tiles(&mut self) {
        let laid = grid(self.width.max(1), self.entries.len());
        self.grid = laid;
        self.warm_from_memory();
        self.ui.set_cell_width(px(laid.cell_w));
        self.ui.set_cell_height(px(laid.cell_h));
        self.ui.set_content_height(px(laid.content_height));
        let tiles: Vec<WallTile> = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let (x, y) = tile_xy(&laid, index);
                let key = icon_of(&entry.entry);
                let image = key.as_ref().and_then(|key| self.icons.get(key));
                WallTile {
                    name: entry.entry.name.as_str().into(),
                    icon: image.cloned().unwrap_or_default(),
                    has_icon: image.is_some(),
                    x: px(x),
                    y: px(y),
                }
            })
            .collect();
        if tiles.len() == self.tiles.row_count() {
            for (index, tile) in tiles.into_iter().enumerate() {
                if self.tiles.row_data(index).as_ref() != Some(&tile) {
                    self.tiles.set_row_data(index, tile);
                }
            }
        } else {
            self.tiles.set_vec(tiles);
        }
    }

    fn push_notice(&mut self) {
        self.ui
            .set_notice(self.notice.clone().unwrap_or_default().into());
        self.ui.set_notice_critical(self.notice_critical);
    }

    fn show_notice(&mut self, message: impl Into<String>, critical: bool) {
        self.notice = Some(message.into());
        self.notice_critical = critical;
        self.push_notice();
    }

    fn refresh_apps(&mut self) {
        if !self.open || self.refreshing || self.launching || self.removal.is_some() {
            return;
        }
        self.close_menu();
        self.refreshing = true;
        self.ui.set_refreshing(true);
        self.show_notice("正在刷新", false);
        let dispatch = Arc::clone(&self.dispatch);
        let store = self.store.clone();
        let spawned = std::thread::Builder::new()
            .name("lanwork-apps-refresh".into())
            .spawn(move || {
                let result = dispatch.refresh_apps_report();
                if let Err(err) = slint::invoke_from_event_loop(move || {
                    with_wall(move |wall| wall.finish_refresh(result));
                }) {
                    store.log_warn(&format!("应用墙刷新结果没有交回界面：{err}"));
                }
            });
        if let Err(err) = spawned {
            self.refreshing = false;
            self.ui.set_refreshing(false);
            self.store.log_warn(&format!("应用墙刷新没有启动：{err}"));
            self.show_notice("刷新没有启动", true);
        }
    }

    fn finish_refresh(&mut self, result: Result<RefreshReport, String>) {
        self.refreshing = false;
        self.ui.set_refreshing(false);
        match &result {
            Ok(report) => {
                for err in &report.errors {
                    self.store.log_warn(&format!(
                        "应用墙刷新：{}失败：{}",
                        err.source.display_name(),
                        err.message
                    ));
                }
                if let Some(cache_error) = &report.cache_error {
                    self.store
                        .log_warn(&format!("应用墙刷新：缓存未保存：{cache_error}"));
                }
            }
            Err(message) => {
                self.store.log_warn(&format!("应用墙刷新失败：{message}"));
            }
        }
        let feedback = format_refresh_feedback(&result);
        // 列表只由索引发布回调更新，避免完成通知再关闭刚打开的新菜单。
        if !self.open {
            return;
        }
        self.show_notice(feedback.status, feedback.is_error);
    }

    fn view_changed(&mut self, scroll: f32, viewport: f32) {
        if !self.open {
            return;
        }
        self.scroll = px_round(scroll);
        self.viewport = px_round(viewport);
        self.load_icons();
    }

    fn icon_viewport(&self) -> u32 {
        if self.viewport > 0 {
            self.viewport
        } else {
            self.window_height.saturating_sub(FILTER_BAND)
        }
    }

    /// 内存里已经有的可见图标直接画上。磁盘和系统取图仍走图标线程。
    fn warm_from_memory(&mut self) {
        let range = visible_indices(
            &self.grid,
            self.entries.len(),
            self.scroll,
            self.icon_viewport(),
        );
        let Some(visible) = self.entries.get(range) else {
            return;
        };
        let mut found = Vec::new();
        {
            let mut cache = lock_cache(&self.icon_pump.cache);
            for entry in visible {
                let Some(key) = icon_of(&entry.entry) else {
                    continue;
                };
                if self.icons.contains_key(&key) {
                    continue;
                }
                if let Some(image) = cache.peek(&key) {
                    found.push((key, image));
                }
            }
        }
        for (key, image) in found {
            self.failed.remove(&key);
            self.icons.insert(key, to_image(&image));
        }
    }

    fn load_icons(&mut self) {
        let viewport = self.icon_viewport();
        let range = visible_indices(&self.grid, self.entries.len(), self.scroll, viewport);
        let mut needed = HashSet::new();
        if let Some(visible) = self.entries.get(range) {
            for entry in visible {
                let Some(key) = icon_of(&entry.entry) else {
                    continue;
                };
                if self.icons.contains_key(&key) || self.failed.contains(&key) {
                    continue;
                }
                needed.insert(key);
            }
        }
        // 工作线程只留最后一批。这一批必须是当前视口里还缺的全部键，
        // in-flight 也换成这一批，被丢掉的旧键才不会一直占着。
        let Some(keys) = replace_inflight(&mut self.inflight, needed) else {
            return;
        };
        if !self.icon_pump.request(keys) {
            self.inflight.clear();
        }
    }

    fn receive_icons(&mut self, requested: Vec<IconKey>, loaded: Vec<(IconKey, RgbaImage)>) {
        // 墙已经收起时也要清掉，否则这些键一直占着，下次打开取不到图标。
        for key in &requested {
            self.inflight.remove(key);
        }
        if !self.open {
            return;
        }
        let found: HashSet<&IconKey> = loaded.iter().map(|(key, _)| key).collect();
        for key in requested {
            if !found.contains(&key) {
                self.failed.insert(key);
            }
        }
        for (key, image) in loaded {
            self.failed.remove(&key);
            self.icons.insert(key, to_image(&image));
        }
        self.push_tiles();
    }

    fn activate(&mut self, index: i32) {
        if self.launching || self.ui.get_menu_open() || self.removal.is_some() {
            return;
        }
        let Some(index) = pointed_row(index, self.entries.len()) else {
            return;
        };
        let target = self.entries[index].entry.target.clone();
        self.launch(lanwork_core::shell::RowAction::Shell(target));
    }

    fn open_menu(&mut self, index: i32, x: f32, y: f32) {
        if self.launching || self.removal.is_some() {
            return;
        }
        let Some(index) = pointed_row(index, self.entries.len()) else {
            return;
        };
        let (plan, warning) = removal::plan_for(&self.entries[index].entry);
        if let Some(message) = warning {
            self.store.log_warn(&format!("读取卸载登记失败：{message}"));
        }
        let menu = app_menu_with(&self.entries[index].entry, &plan);
        self.menu_target = Some((self.entries[index].entry.clone(), plan));
        let items: Vec<BarMenuItem> = menu
            .into_iter()
            .map(|item| BarMenuItem {
                label: item.label.into(),
                hint: item.hint.into(),
                enabled: item.enabled,
            })
            .collect();
        self.ui.set_menu_items(ModelRc::new(VecModel::from(items)));
        self.ui.set_menu_anchor_x(x);
        self.ui.set_menu_anchor_y(y);
        self.ui.set_menu_open(true);
    }

    fn menu_activate(&mut self, index: i32) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Some(action) = [
            AppMenuAction::RunAsUser,
            AppMenuAction::RunAsAdmin,
            AppMenuAction::OpenFileFolder,
            AppMenuAction::OpenTargetFolder,
            AppMenuAction::Hide,
            AppMenuAction::CleanStartMenu,
            AppMenuAction::Uninstall,
        ]
        .get(index)
        .copied() else {
            return;
        };
        self.run_menu(action);
    }

    fn menu_shortcut(&mut self, digit: i32) {
        let Ok(digit) = u32::try_from(digit) else {
            return;
        };
        if let AltRoute::Menu(Some(action)) = alt_route(true, digit) {
            self.run_menu(action);
        }
    }

    fn run_menu(&mut self, action: AppMenuAction) {
        if self.launching {
            return;
        }
        // 菜单命令和卸载计划取自同一份快照，绝不按旧下标查询新列表。
        let Some((entry, plan)) = self.menu_target.as_ref() else {
            return;
        };
        let Some(command) = app_menu_command_with(entry, plan, action) else {
            return;
        };
        let Some((entry, plan)) = self.menu_target.take() else {
            return;
        };
        self.ui.set_menu_open(false);
        match command {
            lanwork_core::shell::RowAction::HideApp { key } => self.hide_entry(&key),
            lanwork_core::shell::RowAction::CleanStartMenu { path } => self.begin_clean(path),
            lanwork_core::shell::RowAction::UninstallApp => {
                if let Some(prepared) = plan.uninstall {
                    self.begin_uninstall(entry, prepared);
                }
            }
            other => self.launch(other),
        }
    }

    fn close_menu(&mut self) {
        self.menu_target = None;
        self.ui.set_menu_open(false);
    }

    fn begin_clean(&mut self, path: std::path::PathBuf) {
        if self.launching {
            return;
        }
        self.launching = true;
        let dispatch = Arc::clone(&self.dispatch);
        let store = self.store.clone();
        if !removal::spawn_clean(dispatch, store, path, false) {
            self.launching = false;
            self.show_notice("清理没有启动", true);
        }
    }

    fn begin_uninstall(&mut self, entry: AppEntry, prepared: PreparedUninstall) {
        if self.removal.is_some() {
            return;
        }
        if self.notice.as_deref() == Some(lanwork_core::apps::EMPTY_LEFTOVER_STATUS) {
            self.notice = None;
            self.notice_critical = true;
            self.push_notice();
        }
        self.removal = Some(RemovalDialog::confirm(entry, prepared));
        removal::set_hold(true);
        self.push_removal();
        self.ui.invoke_focus_filter();
    }

    fn confirm_removal(&mut self) {
        let Some(dialog) = self.removal.as_mut() else {
            return;
        };
        if !dialog.confirm_enabled() {
            return;
        }
        match dialog.phase {
            RemovalPhase::Confirm => {
                dialog.busy = true;
                let entry = dialog.entry.clone();
                let prepared = dialog.prepared.clone();
                self.push_removal();
                self.launching = true;
                let dispatch = Arc::clone(&self.dispatch);
                let store = self.store.clone();
                if !removal::spawn_uninstall(dispatch, store, entry, prepared, false) {
                    self.abort_uninstall("卸载没有启动");
                }
            }
            RemovalPhase::Checklist => {
                dialog.busy = true;
                let rows = dialog.rows.clone();
                self.push_removal();
                let store = self.store.clone();
                if !removal::spawn_delete(store, rows, false) {
                    if let Some(dialog) = self.removal.as_mut() {
                        dialog.busy = false;
                    }
                    self.show_notice("删除没有启动", true);
                    self.push_removal();
                }
            }
        }
    }

    fn cancel_removal(&mut self) {
        if self.removal.as_ref().is_some_and(|dialog| dialog.busy) {
            return;
        }
        self.removal = None;
        removal::set_hold(false);
        self.push_removal();
    }

    fn toggle_removal(&mut self, index: i32) {
        let Some(dialog) = self.removal.as_mut() else {
            return;
        };
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        removal::toggle(dialog, index);
        self.push_removal();
    }

    fn push_removal(&mut self) {
        let Some(dialog) = self.removal.clone() else {
            self.ui.set_removal_open(false);
            self.ui.set_removal_busy(false);
            self.removal_lines.set_vec(Vec::new());
            return;
        };
        self.ui.set_removal_open(true);
        self.ui.set_removal_busy(dialog.busy);
        self.ui
            .set_removal_checklist(dialog.phase == RemovalPhase::Checklist);
        self.ui.set_removal_heading(dialog.heading.as_str().into());
        self.ui.set_removal_body(dialog.body().into());
        self.ui
            .set_removal_confirm_text(dialog.confirm_label().into());
        self.ui
            .set_removal_confirm_enabled(dialog.confirm_enabled());
        self.removal_lines.set_vec(
            dialog
                .rows
                .iter()
                .map(|row| RemovalLine {
                    location: row.location.as_str().into(),
                    detail: row.error.clone().unwrap_or_default().into(),
                    checked: row.checked,
                    failed: row.error.is_some(),
                })
                .collect::<Vec<_>>(),
        );
    }

    fn apply_uninstall(&mut self, done: removal::UninstallDone) {
        self.launching = false;
        if done.rows.is_empty() {
            let error = done.error;
            let scanned = done.scanned;
            self.removal = None;
            removal::set_hold(false);
            self.push_removal();
            if done.refreshed {
                let text = self.ui.get_text().to_string();
                self.publish(self.filtered(&text));
                crate::searchbar::requery();
            }
            if let Some(message) = error {
                self.show_notice(message, true);
            } else if let Some(message) = lanwork_core::apps::empty_leftover_note(scanned, 0) {
                self.show_notice(message, false);
            }
            return;
        }
        if let Some(dialog) = self.removal.as_mut() {
            dialog.busy = false;
        }
        if done.refreshed {
            let text = self.ui.get_text().to_string();
            self.publish(self.filtered(&text));
            crate::searchbar::requery();
        }
        if self.removal.is_none() {
            removal::set_hold(false);
            self.store.log_warn("卸载残留清单没有写回界面");
            return;
        }
        self.notice = None;
        self.notice_critical = true;
        self.push_notice();
        if let Some(dialog) = self.removal.as_mut() {
            dialog.busy = false;
            dialog.phase = RemovalPhase::Checklist;
            dialog.rows = done.rows;
        }
        removal::set_hold(true);
        self.push_removal();
        self.ui.invoke_focus_filter();
    }

    fn abort_uninstall(&mut self, message: &str) {
        self.launching = false;
        self.removal = None;
        removal::set_hold(false);
        self.push_removal();
        self.store.log_warn(&format!("应用墙卸载：{message}"));
        self.show_notice(message, true);
    }

    fn release_removal_lock(&mut self) {
        self.launching = false;
        match self.removal.as_ref().map(|dialog| dialog.phase) {
            Some(RemovalPhase::Confirm) => {
                self.removal = None;
                removal::set_hold(false);
                self.push_removal();
            }
            Some(RemovalPhase::Checklist) => {
                if let Some(dialog) = self.removal.as_mut() {
                    dialog.busy = false;
                }
                removal::set_hold(true);
                self.push_removal();
            }
            // 没有这扇窗口的对话框时不动占用。另一扇可能还开着残留清单。
            None => {}
        }
    }

    fn apply_delete(&mut self, rows: Vec<removal::RemovalRow>) {
        let Some(dialog) = self.removal.as_mut() else {
            return;
        };
        dialog.busy = false;
        if rows.is_empty() {
            self.removal = None;
            removal::set_hold(false);
            self.push_removal();
            return;
        }
        dialog.rows = rows;
        self.push_removal();
        self.ui.invoke_focus_filter();
    }

    fn apply_clean(&mut self, result: Result<(), String>) {
        self.launching = false;
        match result {
            Ok(()) => {
                self.notice = None;
                self.push_notice();
                let text = self.ui.get_text().to_string();
                self.publish(self.filtered(&text));
                crate::searchbar::requery();
            }
            Err(message) => {
                self.show_notice(message, true);
            }
        }
    }

    fn hide_entry(&mut self, key: &str) {
        match self.dispatch.hide_app(key) {
            Ok(()) => {
                self.notice = None;
                self.push_notice();
                let text = self.ui.get_text().to_string();
                self.publish(self.filtered(&text));
                crate::panel::refresh_hidden_apps();
                crate::searchbar::requery();
            }
            Err(message) => {
                self.store
                    .log_warn(&format!("应用墙隐藏没有写入：{message}"));
                self.show_notice(message, true);
            }
        }
    }

    fn launch(&mut self, action: lanwork_core::shell::RowAction) {
        if self.launching {
            return;
        }
        self.launching = true;
        use lanwork_core::shell::RowAction;
        let dispatch = Arc::clone(&self.dispatch);
        let filter = self.ui.get_text().to_string();
        let spawned = std::thread::Builder::new()
            .name("lanwork-open".into())
            .spawn(move || {
                let result = crate::searchbar::run_shell(&action);
                if result.is_ok()
                    && let RowAction::Shell(target)
                    | RowAction::Elevated(target)
                    | RowAction::RunAsUser(target) = &action
                {
                    let key = lanwork_core::dispatch::UsageKey::App(
                        lanwork_core::apps::launch_key(target),
                    );
                    if dispatch.record_open_for_query(&key, &filter) {
                        dispatch.flush_usage();
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    with_wall(move |wall| wall.launched(result));
                });
            });
        if let Err(err) = spawned {
            self.launching = false;
            self.show_notice(format!("打开失败：{err}"), true);
        }
    }

    fn launched(&mut self, result: Result<(), LaunchError>) {
        self.launching = false;
        if !self.open {
            return;
        }
        match result {
            Ok(()) => {
                slint::Timer::single_shot(Duration::ZERO, crate::searchbar::hide_if_visible);
            }
            Err(err) if err.cancelled => {}
            Err(err) => {
                let message = err.message;
                self.store.log_warn(&format!("应用墙打开失败：{message}"));
                self.show_notice(message, true);
            }
        }
    }
}

fn screen_at(anchor: Option<(i32, i32)>) -> Screen {
    let point = anchor.or_else(bar_win::cursor_screen).unwrap_or((0, 0));
    let readings = bar_win::monitors();
    let areas: Vec<MonitorArea> = readings
        .iter()
        .map(|reading| MonitorArea {
            bounds: reading.bounds,
            work: reading.work,
        })
        .collect();
    if let Some(index) = monitor_at(&areas, point.0, point.1)
        && let Some(reading) = readings.get(index)
    {
        return Screen {
            bounds: reading.bounds,
            dpi: reading.dpi,
        };
    }
    Screen {
        bounds: WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        },
        dpi: lanwork_core::shell::BASE_DPI,
    }
}

fn receive_icons(requested: Vec<IconKey>, loaded: Vec<(IconKey, RgbaImage)>) {
    with_wall(move |wall| wall.receive_icons(requested, loaded));
}

struct IconPump {
    tx: Option<Sender<Vec<IconKey>>>,
    cache: Arc<Mutex<IconCache>>,
}

impl IconPump {
    fn start(cache: Arc<Mutex<IconCache>>, store: lanwork_core::storage::Store) -> Self {
        let (tx, rx) = mpsc::channel();
        let log = store.clone();
        let worker_cache = Arc::clone(&cache);
        let spawned = std::thread::Builder::new()
            .name("lanwork-wall".into())
            .spawn(move || icon_main(worker_cache, store, rx));
        match spawned {
            Ok(_) => Self {
                tx: Some(tx),
                cache,
            },
            Err(err) => {
                log.log_warn(&format!("应用墙图标线程没有启动：{err}"));
                Self { tx: None, cache }
            }
        }
    }

    fn request(&self, keys: Vec<IconKey>) -> bool {
        if keys.is_empty() {
            return true;
        }
        self.tx.as_ref().is_some_and(|tx| tx.send(keys).is_ok())
    }
}

/// 视口没变就不重复发。变了就把 in-flight 换成新的一整组，并返回要发给工作线程的键。
fn replace_inflight(
    inflight: &mut HashSet<IconKey>,
    needed: HashSet<IconKey>,
) -> Option<Vec<IconKey>> {
    if needed == *inflight {
        return None;
    }
    let keys = needed.iter().cloned().collect();
    *inflight = needed;
    Some(keys)
}

fn icon_main(
    cache: Arc<Mutex<IconCache>>,
    store: lanwork_core::storage::Store,
    rx: Receiver<Vec<IconKey>>,
) {
    while let Ok(mut requested) = rx.recv() {
        // 通道里新的一批已经是那时的整个视口，旧的一批丢掉。
        while let Ok(newer) = rx.try_recv() {
            requested = newer;
        }
        let loaded = {
            let batch = UserBatch::enter(&cache);
            let mut loaded = Vec::new();
            for key in &requested {
                if let Some(image) = batch.load(key) {
                    loaded.push((key.clone(), image));
                }
            }
            loaded
        };
        let requested_for_ui = requested;
        if let Err(err) = slint::invoke_from_event_loop(move || {
            receive_icons(requested_for_ui, loaded);
        }) {
            store.log_warn(&format!("应用墙图标没有交回界面：{err}"));
        }
    }
}

fn start_preload(
    cache: Arc<Mutex<IconCache>>,
    dispatch: Arc<Dispatch>,
    store: lanwork_core::storage::Store,
    start: Receiver<()>,
) {
    let spawned = std::thread::Builder::new()
        .name("lanwork-icon-preload".into())
        .spawn(move || preload_main(cache, dispatch, start));
    if let Err(err) = spawned {
        store.log_warn(&format!("应用墙图标预取没有启动：{err}"));
    }
}

fn preload_main(cache: Arc<Mutex<IconCache>>, dispatch: Arc<Dispatch>, start: Receiver<()>) {
    if start.recv().is_err() {
        return;
    }
    loop {
        if !preload_idle(
            WALL_OPEN.load(Ordering::Relaxed),
            SEARCH_SHOWN.load(Ordering::Relaxed),
        ) {
            std::thread::sleep(PRELOAD_BUSY);
            continue;
        }
        let (width, height) = preload_screen();
        let keys = preload_keys(&dispatch, width, height);
        let front = keys.len().min(ICON_CACHE_ITEMS);
        // 墙头先进入内存。后段只写磁盘，避免 128 项上限把开头挤掉。
        if !preload_slice(&cache, &keys[..front], false) {
            std::thread::sleep(PRELOAD_BUSY);
            continue;
        }
        {
            let mut cache = lock_cache(&cache);
            cache.prefer(&keys);
        }
        if !preload_slice(&cache, &keys[front..], true) {
            std::thread::sleep(PRELOAD_BUSY);
            continue;
        }
        {
            let mut cache = lock_cache(&cache);
            cache.prefer(&keys);
        }
        std::thread::sleep(PRELOAD_PAUSE);
    }
}

/// 这一段全部取完返回真。界面忙起来，或用户取图插进来，就停并返回假。
fn preload_slice(cache: &Mutex<IconCache>, keys: &[IconKey], disk_only: bool) -> bool {
    for key in keys {
        if !preload_idle(
            WALL_OPEN.load(Ordering::Relaxed),
            SEARCH_SHOWN.load(Ordering::Relaxed),
        ) {
            return false;
        }
        let loaded = if disk_only {
            load_preload_disk(cache, key)
        } else {
            load_preload(cache, key)
        };
        if matches!(loaded, PreloadLoad::Yield) {
            return false;
        }
    }
    true
}

fn preload_screen() -> (u32, u32) {
    let screen = screen_at(bar_win::cursor_screen());
    (
        to_logical(screen.bounds.width(), screen.dpi).max(1),
        to_logical(screen.bounds.height(), screen.dpi),
    )
}

fn preload_keys(dispatch: &Dispatch, width: u32, height: u32) -> Vec<IconKey> {
    let entries = dispatch.wall_apps("");
    let range = first_screen(width, height, entries.len());
    let Some(visible) = entries.get(range) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    for entry in visible {
        let Some(key) = icon_of(&entry.entry) else {
            continue;
        };
        if seen.insert(key.clone()) {
            keys.push(key);
        }
    }
    keys
}

fn lock_cache(cache: &Mutex<IconCache>) -> std::sync::MutexGuard<'_, IconCache> {
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn px_round(value: f32) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let rounded = value.round();
    if rounded >= u32::MAX as f32 {
        u32::MAX
    } else {
        rounded as u32
    }
}

#[allow(clippy::cast_precision_loss)]
fn px(value: u32) -> f32 {
    value as f32
}

fn rgb(value: u32) -> slint::Color {
    let [_, red, green, blue] = value.to_be_bytes();
    slint::Color::from_rgb_u8(red, green, blue)
}

fn to_image(image: &RgbaImage) -> slint::Image {
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &image.pixels,
        image.width,
        image.height,
    );
    slint::Image::from_rgba8(buffer)
}

#[cfg(test)]
mod tests {
    use super::replace_inflight;
    use lanwork_core::dispatch::IconKey;
    use std::collections::HashSet;

    fn key(path: &str) -> IconKey {
        IconKey {
            path: path.to_owned(),
            index: 0,
        }
    }

    #[test]
    fn a_new_visible_set_replaces_keys_from_the_dropped_batch() {
        let mut inflight = HashSet::new();
        let first = replace_inflight(&mut inflight, HashSet::from([key("a"), key("b")]))
            .expect("first batch");
        assert_eq!(first.len(), 2);
        assert!(inflight.contains(&key("a")));

        let second = replace_inflight(&mut inflight, HashSet::from([key("b"), key("c")]))
            .expect("scrolled batch");
        assert_eq!(second.len(), 2);
        assert!(
            !inflight.contains(&key("a")),
            "a key from the dropped batch stayed in-flight"
        );
        assert!(inflight.contains(&key("b")));
        assert!(inflight.contains(&key("c")));

        assert!(replace_inflight(&mut inflight, HashSet::from([key("c"), key("b")])).is_none());
    }
}
