//! 设置列表和搜索结果共用一个编辑器。序号只解释为打开列表时的快照下标。
use super::{Panel, SettingsPage, SettingsPageData, with_settings};
use lanwork_core::apps::{AppEntry, LaunchTarget, PortableForm, UserCatalog, launch_key};
use slint::{ComponentHandle, ModelRc, VecModel};

#[derive(Default)]
pub(super) struct Editor {
    snapshot: UserCatalog,
    target: Option<LaunchTarget>,
}

pub(super) fn wire(ui: &Panel) {
    let data = ui.global::<SettingsPageData>();
    data.on_edit_app(|index, remove| {
        with_settings(move |page, ui| {
            let entry = if index < 0 {
                None
            } else {
                let Some(entry) = page.editor.snapshot.portable.get(index as usize) else {
                    return;
                };
                Some(entry.clone())
            };
            page.open_editor(ui, entry, remove);
        })
    });
    data.on_cancel_app(|| {
        with_settings(|page, ui| {
            page.cancel_app_editor(ui);
        })
    });
    data.on_save_app(|| with_settings(SettingsPage::save_program));
    data.on_browse_app(|| {
        with_settings(|_, ui| {
            let data = ui.global::<SettingsPageData>();
            let Some(hwnd) = crate::bar_win::hwnd_of(ui.window()) else {
                data.set_editor_error("不能选择文件".into());
                return;
            };
            match crate::file_pick::pick_exe(hwnd) {
                Ok(Some(path)) => data.set_app_path(path.to_string_lossy().as_ref().into()),
                Ok(None) => {}
                Err(e) => data.set_editor_error(e.into()),
            }
        })
    });
}

impl SettingsPage {
    pub(crate) fn cancel_app_editor(&mut self, ui: &Panel) -> bool {
        let data = ui.global::<SettingsPageData>();
        if data.get_section() != 4 || data.get_editor() == 0 {
            return false;
        }
        if !data.get_saving_app() {
            self.list_programs(ui);
        }
        true
    }

    pub(super) fn list_programs(&mut self, ui: &Panel) {
        let data = ui.global::<SettingsPageData>();
        if data.get_saving_app() {
            return;
        }
        data.set_editor(0);
        data.set_editor_error("".into());
        self.editor = Editor::default();
        let Some(apps) = self.apps.as_ref() else {
            data.set_editor_error("应用索引不可用".into());
            return;
        };
        let snapshot = apps.app_catalog();
        let mut names = Vec::new();
        let mut targets = Vec::new();
        for entry in &snapshot.portable {
            let key = launch_key(&entry.target);
            let aliases = snapshot.aliases_for(&key);
            let mut name = entry.name.clone();
            if snapshot.hidden.iter().any(|h| h.launch_key == key) {
                name.push_str(" · 已隐藏");
            }
            if !aliases.is_empty() {
                name.push_str("  ·  ");
                name.push_str(&aliases);
            }
            names.push(name.into());
            let target = match &entry.target {
                LaunchTarget::Path { path, args, .. } => format!("{} {args}", path.display()),
                _ => String::new(),
            };
            targets.push(target.into());
        }
        data.set_app_names(ModelRc::new(VecModel::from(names)));
        data.set_app_targets(ModelRc::new(VecModel::from(targets)));
        self.editor.snapshot = snapshot;
    }

    pub(crate) fn edit_result(&mut self, ui: &Panel, entry: AppEntry, remove: bool) {
        let data = ui.global::<SettingsPageData>();
        if data.get_saving_app() {
            return;
        }
        data.set_section(4);
        self.cancel_recording(ui);
        self.list_programs(ui);
        self.open_editor(ui, Some(entry), remove);
    }

    fn open_editor(&mut self, ui: &Panel, entry: Option<AppEntry>, remove: bool) {
        let data = ui.global::<SettingsPageData>();
        if data.get_saving_app() || self.apps.is_none() {
            return;
        }
        let key = entry.as_ref().map(|e| launch_key(&e.target));
        let custom = key.as_ref().and_then(|key| {
            self.editor
                .snapshot
                .portable
                .iter()
                .find(|e| launch_key(&e.target) == *key)
        });
        if remove && custom.is_none() {
            data.set_editor_error("自定义入口已移除".into());
            return;
        }
        let name = entry.as_ref().map_or("", |e| e.name.as_str());
        let (mode, title) = if remove {
            (3, format!("移除「{name}」？"))
        } else if custom.is_some() {
            (1, "编辑程序与别名".into())
        } else if entry.is_some() {
            (2, format!("设置别名 · {name}"))
        } else {
            (1, "添加程序".into())
        };
        data.set_editor_error("".into());
        data.set_editor_title(title.into());
        data.set_app_name(name.into());
        data.set_app_alias(
            key.as_ref()
                .map(|k| self.editor.snapshot.aliases_for(k))
                .unwrap_or_default()
                .into(),
        );
        if let Some(LaunchTarget::Path {
            path,
            args,
            working_directory,
        }) = custom.map(|e| &e.target)
        {
            data.set_app_path(path.to_string_lossy().as_ref().into());
            data.set_app_args(args.as_str().into());
            data.set_app_dir(
                working_directory
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
                    .into(),
            );
        } else {
            data.set_app_path("".into());
            data.set_app_args("".into());
            data.set_app_dir("".into());
        }
        self.editor.target = entry.map(|e| e.target);
        data.set_editor(mode);
    }

    fn save_program(&mut self, ui: &Panel) {
        let data = ui.global::<SettingsPageData>();
        let Some(apps) = self.apps.clone() else {
            return;
        };
        let mode = data.get_editor();
        if mode == 0 || data.get_saving_app() {
            return;
        }
        let before = self.editor.snapshot.clone();
        let target = self.editor.target.clone();
        let form = PortableForm {
            name: data.get_app_name().to_string(),
            path: data.get_app_path().to_string(),
            directory: data.get_app_dir().to_string(),
            args: data.get_app_args().to_string(),
            aliases: data.get_app_alias().to_string(),
        };
        data.set_saving_app(true);
        data.set_editor_error("".into());
        let spawned = std::thread::Builder::new()
            .name("lanwork-save-program".into())
            .spawn(move || {
                let result = (|| {
                    let mut next = before.clone();
                    match (mode, target.as_ref()) {
                        (1, old) => next.edit_portable(old.map(launch_key).as_deref(), &form)?,
                        (2, Some(t)) => next.set_aliases(t, &form.aliases),
                        (3, Some(t)) => next.remove_portable(&launch_key(t))?,
                        _ => return Err("请重新选择程序".into()),
                    }
                    apps.save_app_catalog(&before, next)
                })();
                let _ = slint::invoke_from_event_loop(move || {
                    with_settings(move |page, ui| {
                        let data = ui.global::<SettingsPageData>();
                        data.set_saving_app(false);
                        match result {
                            Ok(()) => {
                                page.list_programs(ui);
                                // 索引发布回调统一刷新应用墙、隐藏名单和普通搜索。
                            }
                            Err(e) => data.set_editor_error(e.into()),
                        }
                    })
                });
            });
        if spawned.is_err() {
            data.set_saving_app(false);
            data.set_editor_error("保存未启动，请重试".into());
        }
    }
}
