//! 面板窗口和定位接口。
//!
//! 启动时创建并保持隐藏。便签、收纳、应用分别由对应页面管理。
//! 设置页在 `settings_page`，拖入的 OLE 放下目标登记在这个窗口的句柄上（`shelf_dnd`）。
//! 面板搜索框还没有。
//! 热角在 `hotcorner`，到点调用 [`show`](crate::panel::show)。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lanwork_core::dispatch::IconCache;
use lanwork_core::external_ai::{ExternalAi, Notice};
use lanwork_core::notes::NoteCommands;
use lanwork_core::panel::{DropZone, PanelTab, PanelTarget, panel_origin, panel_size};
use lanwork_core::shell::{
    Backdrop, QuitFlush, WorkArea, flush_while_borrowed, solid_rgb, to_physical,
};
use lanwork_core::shelves::ShelfCommands;
use lanwork_core::storage::Store;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, VecModel};

use crate::Panel;
use crate::apps_page::AppsPage;
use crate::bar_win;
use crate::keycap;
use crate::notes_page::NotesPage;
use crate::settings_page::{self, SettingsPage, SettingsServices};
use crate::shelf_dnd::{self, DropState, Registration};
use crate::shelves_page::{self, ShelvesPage};

/// 显示后这段时间内的失焦不收起。托盘菜单关闭时焦点会迟到地变化一次。
const BLUR_GRACE: Duration = Duration::from_millis(400);

thread_local! {
    static PANEL: RefCell<Option<Controller>> = const { RefCell::new(None) };
}

/// 在界面线程上取面板。回调里可能已经借用着，这时放到下一轮事件循环。
pub(crate) fn with_panel(action: impl FnOnce(&mut Controller) + 'static) {
    let deferred = PANEL.with(|cell| match cell.try_borrow_mut() {
        Ok(mut slot) => {
            if let Some(panel) = slot.as_mut() {
                action(panel);
            }
            None
        }
        Err(_) => Some(action),
    });
    if let Some(action) = deferred {
        slint::Timer::single_shot(Duration::ZERO, move || with_panel(action));
    }
}

/// 便签页的动作。和面板共用同一个借用，所以也走 [`with_panel`]。
pub(crate) fn with_notes(action: impl FnOnce(&mut NotesPage, &Panel) + 'static) {
    with_panel(move |panel| action(&mut panel.notes, &panel.ui));
}

/// 应用页的动作。和面板共用同一个借用，所以也走 [`with_panel`]。
pub(crate) fn with_apps(action: impl FnOnce(&mut AppsPage, &Panel) + 'static) {
    with_panel(move |panel| action(&mut panel.apps, &panel.ui));
}

/// 收纳页的动作。和面板共用同一个借用，所以也走 [`with_panel`]。
pub(crate) fn with_shelves(action: impl FnOnce(&mut ShelvesPage, &Panel) + 'static) {
    with_panel(move |panel| action(&mut panel.shelves, &panel.ui));
}

/// 应用页换了分类或打开确认框之后，重新计算放下区域。
pub(crate) fn refresh_drop() {
    with_panel(|panel| panel.sync_drop());
}

/// 搜索条改了隐藏名单之后，设置页如果在，就重画那一节。
pub(crate) fn refresh_hidden_apps() {
    with_settings(|page, ui| page.refresh_hidden(ui));
}

/// 设置页的动作。和面板共用同一个借用，所以也走 [`with_panel`]。
pub(crate) fn with_settings(action: impl FnOnce(&mut SettingsPage, &Panel) + 'static) {
    with_panel(move |panel| action(&mut panel.settings, &panel.ui));
}

/// 启动时调用一次。窗口保持隐藏，直到托盘或搜索结果打开它。
pub(crate) fn install(
    ui: Panel,
    notes: Option<NoteCommands>,
    shelves: Option<ShelfCommands>,
    icons: Arc<Mutex<IconCache>>,
    settings: SettingsServices,
    store: Store,
) {
    let tab_titles: Vec<slint::SharedString> =
        PanelTab::ALL.iter().map(|tab| tab.title().into()).collect();
    ui.set_tab_titles(ModelRc::from(Rc::new(VecModel::from(tab_titles))));
    wire(&ui);

    ui.window().on_winit_window_event(|_, event| {
        match event {
            winit::event::WindowEvent::Focused(true) => with_panel(|panel| panel.focused = true),
            winit::event::WindowEvent::Focused(false) => with_panel(Controller::blur),
            _ => {}
        }
        EventResult::Propagate
    });
    // Alt+F4 只收起面板，与关闭按钮相同，不结束进程。
    // 外部 `taskkill`、注销和关机由隐藏的事件目标窗口和热键窗口处理。
    ui.window().on_close_requested(|| {
        with_panel(Controller::hide);
        CloseRequestResponse::KeepWindowShown
    });

    let ready = ui.clone_strong();
    let spawned = slint::spawn_local(async move {
        let window = ready.window().winit_window().await;
        if let Ok(window) = window {
            use winit::platform::windows::WindowExtWindows as _;
            window.set_skip_taskbar(true);
        }
        with_panel(Controller::window_ready);
    });
    if let Err(err) = spawned {
        store.log_warn(&format!("面板窗口初始化未排队：{err}"));
    }

    let external = ExternalAi::open(store.clone(), notes.clone());
    let notices = external.subscribe();
    let log = store.clone();
    let controller = Controller {
        notes: NotesPage::new(&ui, notes.clone(), store.clone()),
        shelves: ShelvesPage::new(&ui, shelves, notes, icons, store.clone()),
        apps: AppsPage::new(&ui, store.clone()),
        settings: SettingsPage::new(&ui, settings, store.clone(), external),
        drop_state: Arc::new(DropState::default()),
        drop_registration: None,
        ui,
        store,
        tab: PanelTab::default(),
        error: None,
        visible: false,
        shown_at: None,
        focused: false,
        dark: false,
        hwnd_ready: false,
        quit_notice: false,
    };
    PANEL.with(|cell| *cell.borrow_mut() = Some(controller));
    let spawned = std::thread::Builder::new()
        .name("lanwork-external-ai".to_owned())
        .spawn(move || {
            while let Ok(notice) = notices.recv() {
                let _ = slint::invoke_from_event_loop(move || {
                    with_panel(move |panel| panel.on_external(notice));
                });
            }
        });
    if spawned.is_err() {
        log.log_warn("外部 AI 的界面通知没有启动");
    }
}

/// 进程退出前调用：录入热键中就结束录入，把热键注册回去。
pub(crate) fn end_hotkey_recording() {
    PANEL.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && let Some(panel) = slot.as_mut()
        {
            panel.settings.cancel_recording(&panel.ui);
        }
    });
}

/// 托盘「打开面板」「设置」和面板热键。`tab` 为空时保持收起前的标签。
pub(crate) fn show(tab: Option<PanelTab>) {
    with_panel(move |panel| panel.show(tab));
}

/// 打开面板并定位到目标。用于打开搜索结果。
pub(crate) fn open_target(target: PanelTarget) {
    with_panel(move |panel| panel.open_target(&target));
}

/// 面板外的动作失败时，把原因显示在面板上。
pub(crate) fn show_error(message: &str) {
    let message = message.to_owned();
    with_panel(move |panel| {
        panel.show(None);
        panel.error = Some(message);
        panel.push_error();
    });
}

/// 退出还做不到时的提示。面板已经开着就写在错误条上；没开就打开，前台被占住也不收起。
/// 不走 [`show_error`]：那条在到不了前台时会把面板收起，提示跟着消失。
pub(crate) fn show_quit_blocked(message: &str) {
    let message = message.to_owned();
    with_panel(move |panel| {
        // `show` 里的 `prepare` 会清掉错误，所以提示写在显示之后。
        if !panel.visible {
            panel.quit_notice = true;
            panel.show(None);
            panel.quit_notice = false;
        }
        panel.error = Some(message);
        panel.push_error();
    });
}

/// 托盘「新建便签」：创建一篇，打开面板的便签页并选中它。
pub(crate) fn new_note() {
    with_panel(Controller::new_note);
}

/// 便签有变更消息时调用。面板隐藏时不重画，下次显示再读。
pub(crate) fn on_notes_changed() {
    with_panel(|panel| {
        if panel.visible && panel.tab == PanelTab::Notes {
            panel.notes.reload(&panel.ui);
            panel.notes.refresh_editor(&panel.ui);
        }
    });
}

/// 退出前保存便签页里没写盘的修改。借不到表是正忙，不是没写盘。真有没写盘的，面板打开到便签页。
pub(crate) fn flush_notes_for_quit() -> QuitFlush {
    PANEL.with(|cell| {
        flush_while_borrowed(cell, |slot| {
            let Some(panel) = slot.as_mut() else {
                return 0;
            };
            let blocked = panel.notes.flush_for_quit(&panel.ui);
            if blocked > 0 {
                panel.show(Some(PanelTab::Notes));
            }
            blocked
        })
    })
}

pub(crate) fn apply_theme(dark: bool) {
    with_panel(move |panel| {
        panel.dark = dark;
        panel.ui.set_dark(dark);
        panel.refresh_backdrop();
    });
}

/// 分组变更只刷新可见的收纳页。
pub(crate) fn on_shelves_changed() {
    with_panel(|panel| {
        if !panel.visible {
            return;
        }
        if panel.tab == PanelTab::Shelves {
            panel.shelves.reload(&panel.ui);
        }
    });
}

fn wire(ui: &Panel) {
    ui.on_tab_selected(|index| {
        if let Some(tab) = PanelTab::from_index(index) {
            with_panel(move |panel| panel.select_tab(tab));
        }
    });
    ui.on_close_panel(|| with_panel(Controller::hide));
    ui.on_escape(|| {
        with_panel(|panel| {
            if panel.tab != PanelTab::Settings || !panel.settings.cancel_app_editor(&panel.ui) {
                panel.hide();
            }
        })
    });
    ui.on_drag_window(|| with_panel(Controller::drag));
}

pub(crate) struct Controller {
    ui: Panel,
    notes: NotesPage,
    shelves: ShelvesPage,
    apps: AppsPage,
    settings: SettingsPage,
    drop_state: Arc<DropState>,
    drop_registration: Option<Registration>,
    store: Store,
    tab: PanelTab,
    error: Option<String>,
    visible: bool,
    shown_at: Option<Instant>,
    /// 这次显示之后窗口拿到过焦点。显示瞬间的 `Focused(false)` 不收起。
    focused: bool,
    dark: bool,
    hwnd_ready: bool,
    /// 这次显示是退出受阻的提示。前台失败时不收起，错误条要留在窗口上。
    quit_notice: bool,
}

impl Controller {
    fn window_ready(&mut self) {
        self.hwnd_ready = true;
        if let Some(hwnd) = self.hwnd()
            && !bar_win::remove_caption_buttons(hwnd)
        {
            self.store
                .log_warn("面板样式子类没有装上，显示时可能出现标题栏按钮");
        }
        let capture_ready = self
            .hwnd()
            .is_some_and(|hwnd| keycap::install(hwnd, settings_page::on_recorded));
        self.settings.set_capture_ready(capture_ready);
        if !capture_ready {
            self.store
                .log_warn("面板按键子类没有装上，设置页不能录入热键");
        }
        if let Some(hwnd) = self.hwnd() {
            let state = Arc::clone(&self.drop_state);
            match shelf_dnd::register(
                hwnd,
                Arc::clone(&self.drop_state),
                Arc::new(move |incoming| {
                    if state.files_only() {
                        crate::apps_page::dropped(incoming);
                    } else {
                        shelves_page::dropped(incoming);
                    }
                }),
            ) {
                Ok(registration) => self.drop_registration = Some(registration),
                Err(message) => self
                    .store
                    .log_warn(&format!("收纳页拖入没有装上，不能拖入文件：{message}")),
            }
        }
        self.refresh_backdrop();
    }

    fn hwnd(&self) -> Option<windows::Win32::Foundation::HWND> {
        if self.hwnd_ready {
            bar_win::hwnd_of(self.ui.window())
        } else {
            None
        }
    }

    fn refresh_backdrop(&mut self) {
        let actual = match self.hwnd() {
            Some(hwnd) => bar_win::apply_dwm(hwnd, bar_win::current_backdrop(), self.dark),
            None => Backdrop::Solid,
        };
        self.ui.set_acrylic(actual == Backdrop::Acrylic);
        self.ui.set_solid_color(rgb(solid_rgb(self.dark)));
    }

    fn show(&mut self, tab: Option<PanelTab>) {
        if let Some(tab) = tab {
            self.tab = tab;
        }
        self.prepare();
        self.present();
    }

    fn open_target(&mut self, target: &PanelTarget) {
        self.tab = match target {
            PanelTarget::Todo { .. } => PanelTab::Settings,
            PanelTarget::Note { .. } => PanelTab::Notes,
            PanelTarget::Shelf { .. } => PanelTab::Shelves,
        };
        self.prepare();
        match target {
            PanelTarget::Todo { .. } => self.settings.open_history(&self.ui),
            PanelTarget::Note { note_id } => self.notes.locate(&self.ui, note_id),
            PanelTarget::Shelf { group_id } => self.shelves.locate(&self.ui, group_id),
        }
        self.present();
    }

    fn new_note(&mut self) {
        self.tab = PanelTab::Notes;
        self.prepare();
        self.notes.create_new(&self.ui);
        self.present();
    }

    /// 读最新数据并推给界面。窗口还没显示时也调用，这样第一帧就是对的。
    fn prepare(&mut self) {
        self.error = None;
        self.ui
            .set_tab(i32::try_from(self.tab.index()).unwrap_or(0));
        self.push_error();
        if self.tab == PanelTab::Notes {
            self.notes.entered(&self.ui);
        }
        if self.tab == PanelTab::Shelves {
            self.shelves.entered(&self.ui);
        }
        if self.tab == PanelTab::Apps {
            self.apps.entered(&self.ui);
        }
        if self.tab == PanelTab::Settings {
            self.settings.entered(&self.ui);
        } else {
            self.settings.cancel_recording(&self.ui);
            self.settings.stop_session_refresh();
        }
    }

    fn present(&mut self) {
        let (work, dpi) = bar_win::cursor_monitor().unwrap_or((
            WorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            lanwork_core::shell::BASE_DPI,
        ));
        let (width, height) = panel_size(work, dpi);
        self.ui.set_panel_width(px(width));
        self.ui.set_panel_height(px(height));
        let origin = panel_origin(work, to_physical(width, dpi), to_physical(height, dpi));
        if !self.visible {
            self.focused = false;
            self.ui
                .window()
                .set_position(slint::PhysicalPosition::new(origin.0, origin.1));
        }
        self.refresh_backdrop();
        self.visible = true;
        self.shown_at = Some(Instant::now());
        if let Err(err) = self.ui.show() {
            self.visible = false;
            self.store.log_warn(&format!("面板没有显示：{err}"));
            return;
        }
        let hwnd = self.hwnd();
        if let Some(hwnd) = hwnd
            && bar_win::window_origin(hwnd) != Some(origin)
            && !self.focused
        {
            bar_win::move_window(hwnd, origin.0, origin.1);
        }
        // 没拿到前台就收起。visible 已经是真，但失焦收起还要求曾经拿到焦点；
        // 焦点没到时会停在已显示，下一次热角再 show 也出不来。规格没写这种失败，待定。
        match hwnd.map(bar_win::bring_to_front) {
            Some(bar_win::ForegroundTake::Plain) => {}
            Some(bar_win::ForegroundTake::AfterInput) => {
                self.store.log_info("面板在注入输入后到前台");
            }
            Some(bar_win::ForegroundTake::Failed) | None => {
                if self.quit_notice {
                    self.store.log_warn("退出提示已打开面板，但没有到前台");
                    return;
                }
                self.store.log_warn(if hwnd.is_none() {
                    "面板没有窗口句柄，已收起"
                } else {
                    "面板没有到前台，已收起"
                });
                self.focused = false;
                self.hide();
                return;
            }
        }
        self.ui.invoke_focus_root();
        self.sync_drop();
    }

    /// 收纳标签接受文件和网址。应用页在没有确认框时只接受一个文件夹或 zip。
    fn sync_drop(&self) {
        let shelves = self.visible && self.tab == PanelTab::Shelves;
        let apps = self.visible && self.tab == PanelTab::Apps && self.apps.accepts_drop();
        self.drop_state.set_files_only(apps);
        self.drop_state.set_accepting(shelves || apps);
        self.drop_state.set_zone(DropZone {
            x: self.ui.get_shelf_zone_x(),
            y: self.ui.get_shelf_zone_y(),
            width: self.ui.get_shelf_zone_w(),
            height: self.ui.get_shelf_zone_h(),
            scale: self.ui.window().scale_factor(),
        });
    }

    fn hide(&mut self) {
        self.settings.cancel_recording(&self.ui);
        self.settings.stop_session_refresh();
        self.apps.dismiss(&self.ui);
        self.visible = false;
        self.error = None;
        self.sync_drop();
        let _ = self.ui.hide();
    }

    fn blur(&mut self) {
        // 录入中失焦，哪怕在刚显示的宽限期内，也要结束录入并把热键注册回去。
        self.settings.cancel_recording(&self.ui);
        let settling = self
            .shown_at
            .is_some_and(|shown| shown.elapsed() < BLUR_GRACE);
        if self.visible && self.focused && !settling && !self.shelves.is_dragging() {
            self.hide();
        }
    }

    fn drag(&mut self) {
        let _ = self.ui.window().with_winit_window(|window| {
            let _ = window.drag_window();
        });
    }

    fn select_tab(&mut self, tab: PanelTab) {
        self.tab = tab;
        self.ui.set_tab(i32::try_from(tab.index()).unwrap_or(0));
        if tab != PanelTab::Settings {
            self.settings.cancel_recording(&self.ui);
            self.settings.stop_session_refresh();
        }
        if tab != PanelTab::Apps {
            self.apps.dismiss(&self.ui);
        }
        if tab == PanelTab::Notes {
            self.notes.entered(&self.ui);
        } else if tab == PanelTab::Shelves {
            self.shelves.entered(&self.ui);
        } else if tab == PanelTab::Apps {
            self.error = None;
            self.push_error();
            self.apps.entered(&self.ui);
        } else if tab == PanelTab::Settings {
            self.error = None;
            self.push_error();
            self.settings.entered(&self.ui);
        }
        self.sync_drop();
        self.ui.invoke_focus_root();
    }

    fn push_error(&mut self) {
        let text = self
            .error
            .clone()
            .or_else(|| self.settings.hotkey_error())
            .unwrap_or_default();
        self.ui.set_error(text.into());
    }
    fn on_external(&mut self, notice: Notice) {
        match notice {
            Notice::Clients => self.settings.push_external(&self.ui),
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn px(value: u32) -> f32 {
    value as f32
}

fn rgb(value: u32) -> slint::Color {
    let [_, r, g, b] = value.to_be_bytes();
    slint::Color::from_rgb_u8(r, g, b)
}
