//! 用 `IShellLinkW` 读出目标、参数、工作目录和图标。写快捷方式只给测试和测量用。
//!
//! 目标文件不存在时不收录，即使带 `System.AppUserModel.ID`；
//! 同一商店应用仍由 `shell:AppsFolder` 按 AUMID 进入索引。

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    IShellItem, IShellLinkW, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY, ShellLink,
};
use windows::core::Interface;

use super::comutil::{self, expand_env, unquote};
use super::store::take_pwstr;
use crate::apps::model::push_alternate;
use crate::apps::rules::{indexed_game_url, internet_shortcut_url, is_uninstaller};
use crate::apps::{AppEntry, AppSource, LaunchTarget};

/// 快捷方式目标。目标文件已经不在时仍返回快捷方式里写下的路径。`.url` 返回网址。
pub(crate) fn peek_target(path: &Path) -> (Option<PathBuf>, Option<String>) {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return (None, None);
    };
    if ext.eq_ignore_ascii_case("url") {
        let bytes = std::fs::read(path).unwrap_or_default();
        let url = internet_shortcut_url(&bytes);
        return (None, url);
    }
    if !ext.eq_ignore_ascii_case("lnk") {
        return (None, None);
    }
    let Some(link) = open_link(path) else {
        return (None, None);
    };
    // SLGP_RAWPATH：目标已经删除时仍取快捷方式里的原始路径。
    let raw = read_path(&link, 0x4);
    let text = unquote(raw.trim());
    if text.is_empty() {
        return (None, None);
    }
    let expanded = expand_env(text);
    let target = PathBuf::from(expanded.trim());
    if target.as_os_str().is_empty() {
        (None, None)
    } else {
        (Some(target), None)
    }
}

fn open_link(path: &Path) -> Option<IShellLinkW> {
    comutil::ensure_com().ok()?;
    let wide = comutil::wide_path(path);
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let persist: IPersistFile = link.cast().ok()?;
    unsafe { persist.Load(comutil::pcwstr(&wide), STGM_READ) }.ok()?;
    Some(link)
}

pub(crate) fn read_indexed_file(path: &Path) -> Option<AppEntry> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("lnk") {
        read_shortcut(path)
    } else if ext.eq_ignore_ascii_case("url") {
        read_url_shortcut(path)
    } else {
        None
    }
}

pub(crate) fn read_shortcut(path: &Path) -> Option<AppEntry> {
    comutil::ensure_com().ok()?;
    let stem = file_stem(path);
    if stem.is_empty() {
        return None;
    }
    let wide = comutil::wide_path(path);
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let persist: IPersistFile = link.cast().ok()?;
    // SAFETY: 路径在调用期间有效。只读打开，不解析、不弹界面。
    unsafe { persist.Load(comutil::pcwstr(&wide), STGM_READ) }.ok()?;

    let target = read_text(&link, LinkField::Path);
    let args = read_text(&link, LinkField::Arguments).trim().to_owned();
    let work = read_text(&link, LinkField::WorkingDirectory);
    let (icon_path, icon_index) = read_icon(&link);

    let working_directory = {
        let expanded = expand_env(work.trim());
        let trimmed = expanded.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        }
    };

    // SLGP_RAWPATH (0x4) 作为回退，兼容只保存环境变量路径、GetPath(0) 返回空的快捷方式。
    let file = existing_target(&target).or_else(|| existing_target(&read_path(&link, 0x4)))?;
    let name = localized_display_name(path).unwrap_or(stem);
    if name.trim().is_empty() {
        return None;
    }
    let shortcut_name = file_name(path);
    let target_name = file_name(&file);
    if is_uninstaller(&name, &target_name, &shortcut_name) {
        return None;
    }
    let mut alternate_names = Vec::new();
    push_alternate(&mut alternate_names, &name, &shortcut_name);
    push_alternate(&mut alternate_names, &name, &target_name);
    Some(AppEntry {
        name,
        source: AppSource::StartMenu,
        target: LaunchTarget::Path {
            path: file,
            args,
            working_directory,
        },
        icon_path,
        icon_index,
        source_path: Some(path.to_path_buf()),
        alternate_names,
    })
}

fn read_url_shortcut(path: &Path) -> Option<AppEntry> {
    comutil::ensure_com().ok()?;
    let stem = file_stem(path);
    if stem.is_empty() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let raw = internet_shortcut_url(&bytes)?;
    let url = indexed_game_url(&raw)?;
    let name = localized_display_name(path).unwrap_or(stem);
    if name.trim().is_empty() {
        return None;
    }
    let shortcut_name = file_name(path);
    if is_uninstaller(&name, "", &shortcut_name) {
        return None;
    }
    let mut alternate_names = Vec::new();
    push_alternate(&mut alternate_names, &name, &shortcut_name);
    Some(AppEntry {
        name,
        source: AppSource::StartMenu,
        target: LaunchTarget::Url { url },
        icon_path: None,
        icon_index: 0,
        source_path: Some(path.to_path_buf()),
        alternate_names,
    })
}

#[cfg(test)]
pub(crate) fn save_shortcut(
    path: &Path,
    target: &Path,
    args: &str,
    working_directory: Option<&Path>,
) -> Result<(), String> {
    comutil::ensure_com()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|err| format!("创建快捷方式失败: {err}"))?;
    let target_wide = comutil::wide_path(target);
    unsafe { link.SetPath(comutil::pcwstr(&target_wide)) }
        .map_err(|err| format!("写入快捷方式目标失败: {err}"))?;
    if !args.is_empty() {
        let args_wide = comutil::wide_null(args);
        unsafe { link.SetArguments(comutil::pcwstr(&args_wide)) }
            .map_err(|err| format!("写入快捷方式参数失败: {err}"))?;
    }
    let work_wide;
    if let Some(dir) = working_directory {
        work_wide = comutil::wide_path(dir);
        unsafe { link.SetWorkingDirectory(comutil::pcwstr(&work_wide)) }
            .map_err(|err| format!("写入快捷方式工作目录失败: {err}"))?;
    }
    let persist: IPersistFile = link
        .cast()
        .map_err(|err| format!("快捷方式不能保存: {err}"))?;
    let file_wide = comutil::wide_path(path);
    unsafe { persist.Save(comutil::pcwstr(&file_wide), true) }
        .map_err(|err| format!("保存快捷方式失败: {err}"))?;
    Ok(())
}

enum LinkField {
    Path,
    Arguments,
    WorkingDirectory,
}

fn localized_display_name(path: &Path) -> Option<String> {
    let wide = comutil::wide_path(path);
    // SAFETY: 宽路径在调用期间有效，bind context 为空。失败时不保留接口。
    let item: IShellItem =
        unsafe { SHCreateItemFromParsingName(comutil::pcwstr(&wide), None) }.ok()?;
    // SAFETY: SIGDN_NORMALDISPLAY 只取显示名。返回的字符串由 take_pwstr 释放。
    let raw = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }.ok()?;
    let text = take_pwstr(raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().trim().to_owned())
        .unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().trim().to_owned())
        .unwrap_or_default()
}

fn read_path(link: &IShellLinkW, flags: u32) -> String {
    let mut buf = vec![0u16; 32768];
    // SAFETY: 缓冲区由本函数持有。pfd 为空，不取 WIN32_FIND_DATA。
    if unsafe { link.GetPath(&mut buf, std::ptr::null_mut(), flags) }.is_err() {
        return String::new();
    }
    comutil::wide_from_buf(&buf)
}

fn read_text(link: &IShellLinkW, field: LinkField) -> String {
    let mut buf = vec![0u16; 32768];
    let result = match field {
        // SAFETY: 缓冲区由本函数持有。pfd 为空，不取 WIN32_FIND_DATA。
        LinkField::Path => unsafe { link.GetPath(&mut buf, std::ptr::null_mut(), 0) },
        LinkField::Arguments => unsafe { link.GetArguments(&mut buf) },
        LinkField::WorkingDirectory => unsafe { link.GetWorkingDirectory(&mut buf) },
    };
    if result.is_err() {
        return String::new();
    }
    comutil::wide_from_buf(&buf)
}

fn read_icon(link: &IShellLinkW) -> (Option<PathBuf>, i32) {
    let mut buf = vec![0u16; 32768];
    let mut index = 0i32;
    // SAFETY: 缓冲区和索引都由本函数持有。
    if unsafe { link.GetIconLocation(&mut buf, &mut index) }.is_err() {
        return (None, 0);
    }
    let text = expand_env(comutil::wide_from_buf(&buf).trim());
    let text = text.trim();
    if text.is_empty() {
        (None, index)
    } else {
        (Some(PathBuf::from(text)), index)
    }
}

fn existing_target(raw: &str) -> Option<PathBuf> {
    let text = unquote(raw);
    if text.is_empty() {
        return None;
    }
    let expanded = expand_env(text);
    let path = PathBuf::from(expanded.trim());
    if comutil::is_existing_file(&path) {
        Some(path)
    } else {
        None
    }
}

#[cfg(test)]
pub(crate) fn stamp_aumid(path: &Path, aumid: &str) -> Result<(), String> {
    let wide = comutil::wide_path(path);
    aumid_prop::write(&wide, aumid)
}

#[cfg(test)]
pub(crate) fn read_aumid(path: &Path) -> Option<String> {
    let wide = comutil::wide_path(path);
    aumid_prop::read(&wide)
}

#[cfg(test)]
mod aumid_prop {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::Win32::System::Com::StructuredStorage::{
        PropVariantClear, PropVariantToStringAlloc,
    };
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::{
        GPS_DEFAULT, GPS_READWRITE, IPropertyStore, SHGetPropertyStoreFromParsingName,
    };
    use windows::core::{GUID, PWSTR};

    use super::super::store::take_pwstr;
    use super::comutil;

    /// `PKEY_AppUserModel_ID`。不额外打开 EnhancedStorage 模块。
    const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
        pid: 5,
    };

    pub(super) fn read(lnk: &[u16]) -> Option<String> {
        let store: IPropertyStore =
            unsafe { SHGetPropertyStoreFromParsingName(comutil::pcwstr(lnk), None, GPS_DEFAULT) }
                .ok()?;
        let mut value = unsafe { store.GetValue(&PKEY_APP_USER_MODEL_ID) }.ok()?;
        let text = unsafe { PropVariantToStringAlloc(&value) }.ok();
        unsafe {
            let _ = PropVariantClear(&mut value);
        }
        let owned = take_pwstr(text?);
        let trimmed = owned.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    }

    pub(super) fn write(lnk: &[u16], aumid: &str) -> Result<(), String> {
        let store: IPropertyStore =
            unsafe { SHGetPropertyStoreFromParsingName(comutil::pcwstr(lnk), None, GPS_READWRITE) }
                .map_err(|err| format!("快捷方式属性打不开: {err}"))?;
        let mut value = lpwstr_variant(aumid)?;
        unsafe { store.SetValue(&PKEY_APP_USER_MODEL_ID, &value) }
            .map_err(|err| format!("写入 AppUserModelID 失败: {err}"))?;
        let committed = unsafe { store.Commit() };
        unsafe {
            let _ = PropVariantClear(&mut value);
        }
        committed.map_err(|err| format!("提交 AppUserModelID 失败: {err}"))
    }

    fn lpwstr_variant(
        text: &str,
    ) -> Result<windows::Win32::System::Com::StructuredStorage::PROPVARIANT, String> {
        let wide = comutil::wide_null(text);
        let bytes = wide.len() * std::mem::size_of::<u16>();
        let mem = unsafe { CoTaskMemAlloc(bytes) };
        if mem.is_null() {
            return Err("分配属性字符串失败".to_owned());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), mem.cast::<u16>(), wide.len());
        }
        let mut variant = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
        unsafe {
            let header = &mut variant.Anonymous.Anonymous;
            header.vt = VT_LPWSTR;
            header.Anonymous.pwszVal = PWSTR(mem.cast());
        }
        Ok(variant)
    }
}
