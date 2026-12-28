//! `shell:AppsFolder` 里打包应用的 AUMID。显示名用 Shell 的普通显示名。
//! 同一文件夹里的桌面应用来自开始菜单快捷方式，由开始菜单来源收录，这里跳过。
//! 同时跳过隐藏属性项、缺少有效显示名或仅剩未解析 `ms-resource:` 的系统组件。

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemServices::{SFGAO_HIDDEN, SFGAO_NONENUMERATED};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, IShellItem2, SHCreateItemFromParsingName,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::{GUID, Interface, PWSTR, w};

use super::comutil;
use crate::apps::rules::{StoreItemDecision, classify_store_item, store_alternate_names};
use crate::apps::{AppEntry, AppSource, LaunchTarget};

/// `PKEY_AppUserModel_ID`。
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

pub(crate) fn read_store() -> Result<Vec<AppEntry>, String> {
    comutil::ensure_com()?;
    // SAFETY: 解析名是常量。绑定枚举器后逐项读取显示名，字符串由 CoTaskMemFree 释放。
    let root: IShellItem = unsafe { SHCreateItemFromParsingName(w!("shell:AppsFolder"), None) }
        .map_err(|err| format!("商店应用文件夹打不开: {err}"))?;
    let enumerator: IEnumShellItems = unsafe { root.BindToHandler(None, &BHID_EnumItems) }
        .map_err(|err| format!("商店应用枚举失败: {err}"))?;
    let mut entries = Vec::new();
    loop {
        let mut fetched = 0u32;
        let mut items = [None];
        let next = unsafe { enumerator.Next(&mut items, Some(&mut fetched)) };
        let step = match next {
            Err(err) => Err(format!("商店应用枚举中断: {err}")),
            Ok(()) if fetched == 0 => Ok(ShellNext::End),
            Ok(()) => match items[0].take().and_then(|item| read_item(&item)) {
                Some(entry) => Ok(ShellNext::Item(entry)),
                None => continue,
            },
        };
        if !push_store_item(&mut entries, step)? {
            break;
        }
    }
    Ok(entries)
}

/// 枚举 `shell:AppsFolder` 并返回逐项分类统计，供 Windows 实测与回归验证排查漏项。
#[cfg(test)]
pub(crate) struct AppsFolderAudit {
    pub total: usize,
    pub accepted: Vec<AppEntry>,
    pub missing_aumid: usize,
    pub hidden: usize,
    pub not_package_aumid: usize,
    pub invalid_display_name: usize,
}

#[cfg(test)]
pub(crate) fn audit_apps_folder() -> Result<AppsFolderAudit, String> {
    comutil::ensure_com()?;
    let root: IShellItem = unsafe { SHCreateItemFromParsingName(w!("shell:AppsFolder"), None) }
        .map_err(|err| format!("商店应用文件夹打不开: {err}"))?;
    let enumerator: IEnumShellItems = unsafe { root.BindToHandler(None, &BHID_EnumItems) }
        .map_err(|err| format!("商店应用枚举失败: {err}"))?;
    let mut audit = AppsFolderAudit {
        total: 0,
        accepted: Vec::new(),
        missing_aumid: 0,
        hidden: 0,
        not_package_aumid: 0,
        invalid_display_name: 0,
    };
    loop {
        let mut fetched = 0u32;
        let mut items = [None];
        let next = unsafe { enumerator.Next(&mut items, Some(&mut fetched)) };
        match next {
            Err(err) => return Err(format!("商店应用枚举中断: {err}")),
            Ok(()) if fetched == 0 => break,
            Ok(()) => {
                let Some(item) = items[0].take() else {
                    continue;
                };
                audit.total += 1;
                let (decision, entry) = inspect_item(&item);
                match decision {
                    StoreItemDecision::Accepted => {
                        if let Some(entry) = entry {
                            audit.accepted.push(entry);
                        }
                    }
                    StoreItemDecision::MissingAumid => audit.missing_aumid += 1,
                    StoreItemDecision::Hidden => audit.hidden += 1,
                    StoreItemDecision::NotPackageAumid => audit.not_package_aumid += 1,
                    StoreItemDecision::InvalidDisplayName => audit.invalid_display_name += 1,
                }
            }
        }
    }
    Ok(audit)
}

/// `Next` 的一次结果。中途的错误必须整次失败，不能把已经拿到的条目当成完整结果。
enum ShellNext<T> {
    Item(T),
    End,
}

/// 返回 `Ok(false)` 表示枚举结束。`Err` 时调用方丢掉 `entries`。
fn push_store_item<T>(
    entries: &mut Vec<T>,
    step: Result<ShellNext<T>, String>,
) -> Result<bool, String> {
    match step? {
        ShellNext::End => Ok(false),
        ShellNext::Item(item) => {
            entries.push(item);
            Ok(true)
        }
    }
}

fn read_item(item: &IShellItem) -> Option<AppEntry> {
    inspect_item(item).1
}

fn inspect_item(item: &IShellItem) -> (StoreItemDecision, Option<AppEntry>) {
    let aumid = display_name(item, SIGDN_PARENTRELATIVEPARSING).or_else(|| property_aumid(item));
    let name = display_name(item, SIGDN_NORMALDISPLAY);
    let hidden = is_hidden_item(item);
    let decision = classify_store_item(aumid.as_deref(), name.as_deref(), hidden);
    if decision != StoreItemDecision::Accepted {
        return (decision, None);
    }
    let aumid = aumid.expect("checked by classify_store_item");
    let name = name.expect("checked by classify_store_item");
    let alternate_names = store_alternate_names(&name, &aumid);
    (
        StoreItemDecision::Accepted,
        Some(AppEntry {
            name,
            source: AppSource::Store,
            target: LaunchTarget::Aumid { aumid },
            icon_path: None,
            icon_index: 0,
            source_path: None,
            alternate_names,
        }),
    )
}

fn is_hidden_item(item: &IShellItem) -> bool {
    let mask = SFGAO_HIDDEN | SFGAO_NONENUMERATED;
    // SAFETY: GetAttributes 只读 Shell 项属性位，不分配内存。
    match unsafe { item.GetAttributes(mask) } {
        Ok(flags) => (flags & mask).0 != 0,
        Err(_) => false,
    }
}

fn property_aumid(item: &IShellItem) -> Option<String> {
    let item2: IShellItem2 = item.cast().ok()?;
    // SAFETY: PKEY_APP_USER_MODEL_ID 为静态常量；返回的 PWSTR 由 take_pwstr 释放。
    let raw = unsafe { item2.GetString(&PKEY_APP_USER_MODEL_ID) }.ok()?;
    let text = take_pwstr(raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn display_name(item: &IShellItem, kind: windows::Win32::UI::Shell::SIGDN) -> Option<String> {
    let raw = unsafe { item.GetDisplayName(kind) }.ok()?;
    let text = take_pwstr(raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

pub(crate) fn take_pwstr(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let text = unsafe { ptr.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(ptr.0.cast())) };
    text
}

#[cfg(test)]
mod tests {
    use super::{ShellNext, push_store_item};
    use crate::apps::model::{SourceAttempt, SourceSnapshots, apply_source_results};
    use crate::apps::{AppEntry, AppSource, LaunchTarget};

    fn entry(name: &str) -> AppEntry {
        AppEntry {
            name: name.to_owned(),
            source: AppSource::Store,
            target: LaunchTarget::Aumid {
                aumid: format!("Test.{name}_8wekyb3d8bbwe!App"),
            },
            icon_path: None,
            icon_index: 0,
            source_path: None,
            alternate_names: Vec::new(),
        }
    }

    #[test]
    fn mid_enumeration_error_keeps_the_previous_store_snapshot() {
        let previous = entry("上次");
        let mut partial = Vec::new();
        push_store_item(&mut partial, Ok(ShellNext::Item(entry("半次")))).unwrap();
        let failed = push_store_item::<AppEntry>(&mut partial, Err("商店应用枚举中断".to_owned()));
        assert!(failed.is_err());
        let mut snapshots = SourceSnapshots::from_entries(std::slice::from_ref(&previous));
        let outcome = apply_source_results(
            &mut snapshots,
            &[SourceAttempt {
                source: AppSource::Store,
                result: Err(failed.unwrap_err()),
            }],
        );
        assert_eq!(snapshots.store, vec![previous]);
        assert_eq!(outcome.errors.len(), 1);
        assert_eq!(outcome.errors[0].source, AppSource::Store);
        assert!(outcome.entries.iter().any(|item| item.name == "上次"));
        assert!(outcome.entries.iter().all(|item| item.name != "半次"));
    }
}
