//! 应用索引：开始菜单、App Paths、PATH、商店应用、用户目录、缓存和启动。
//!
//! 架构把应用枚举放在 `crates/core`，同时要求这里不依赖 Slint，也不依赖 Win32 窗口 API。
//! 枚举用到的是快捷方式、注册表、`shell:AppsFolder`、目录变更和 `ShellExecuteExW`，
//! 不创建窗口，所以留在本模块，不放进 `crates/app`。界面以后只调用这里。
//!
//! 便携应用、别名和隐藏的文件路径待定。调用方用 [`load_user_catalog`] 读入后交给
//! [`AppIndex::set_user_catalog`]。`AppIndex::refresh` 仍是进程内重建，设置页入口还没有。

mod cache;
mod catalog;
mod index;
mod model;
mod removal;
mod rules;

#[cfg(windows)]
mod windows;

pub use cache::{CACHE_FILE_NAME, CACHE_SCHEMA_VERSION, CacheStatus};
pub use catalog::{AppAlias, HiddenApp, UserCatalog, load_user_catalog, save_user_catalog};
pub use index::{
    AppHit, AppIndex, AppRefreshHandle, IndexError, RefreshFeedback, RefreshReport, WallEntry,
    format_refresh_feedback,
};
pub use model::{AppEntry, AppSource, LaunchTarget, SourceError, launch_key};
pub use removal::{
    AfterUninstall, AppFootprint, Confidence, EMPTY_LEFTOVER_STATUS, Leftover, LeftoverKind,
    MachineRoots, ObservedLeftovers, ObservedShortcut, PreparedUninstall, RemovalPlan,
    UninstallCommand, UninstallEnd, UninstallRecord, after_uninstall, deletion_allowed,
    empty_leftover_note, leftover_scan_log_line, plan_leftovers, registry_candidates,
    registry_delete_allowed, removal_plan,
};
pub use rules::{
    containing_folder, file_folder, shortcut_target_folder, supports_open_containing_folder,
    supports_run_as_admin,
};

/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)`。用户关掉 UAC 或「以其他用户身份运行」对话框时，Shell 返回这个值。
pub const CONSENT_CANCEL_HRESULT: i32 = 0x8007_04C7_u32.cast_signed();

/// 用户取消了提权或换用户的系统对话框。这不是启动失败。
#[must_use]
pub fn is_consent_cancel(hresult: i32) -> bool {
    hresult == CONSENT_CANCEL_HRESULT
}

#[cfg(test)]
#[cfg_attr(not(windows), allow(unused_imports))]
pub(crate) use index::{OpenOptions, open_with};

use std::time::Duration;

/// 测量用快捷方式目录。正式构建读取它，界面不暴露。
pub const EXTRA_SHORTCUT_DIR_ENV: &str = "LANWORK_EXTRA_SHORTCUT_DIR";

/// 开始菜单目录的变化在这段安静时间后合并成一次重建，另有 2 秒上限。
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(400);

#[cfg(windows)]
pub use windows::launch::launch;

#[cfg(windows)]
pub use windows::removal_io::{
    delete_leftover, launch_uninstall, machine_roots, observe_leftovers, read_uninstall_records,
};

#[cfg(all(windows, test))]
pub(crate) use windows::launch::launch_and_wait;

#[cfg(not(windows))]
#[derive(Debug)]
pub struct LaunchError {
    pub message: String,
    pub cancelled: bool,
}

#[cfg(not(windows))]
pub fn launch(_target: &LaunchTarget) -> Result<(), LaunchError> {
    Err(LaunchError {
        message: "应用启动只在 Windows 上可用".to_owned(),
        cancelled: false,
    })
}

#[cfg(not(windows))]
pub fn launch_elevated(_target: &LaunchTarget) -> Result<(), LaunchError> {
    Err(LaunchError {
        message: "应用启动只在 Windows 上可用".to_owned(),
        cancelled: false,
    })
}

#[cfg(not(windows))]
pub fn launch_as_user(_target: &LaunchTarget) -> Result<(), LaunchError> {
    Err(LaunchError {
        message: "应用启动只在 Windows 上可用".to_owned(),
        cancelled: false,
    })
}

#[cfg(windows)]
pub use windows::launch::{LaunchError, launch_as_user, launch_elevated};

#[cfg(test)]
mod cancel_tests {
    use super::is_consent_cancel;

    #[test]
    fn dismissing_consent_is_not_a_launch_failure() {
        assert!(is_consent_cancel(super::CONSENT_CANCEL_HRESULT));
        assert!(!is_consent_cancel(0));
        assert!(!is_consent_cancel(1223));
    }
}
