//! Windows 上的应用来源。COM 只在枚举线程初始化，不创建窗口。
//!
//! 便携应用和别名由索引从用户目录填入，不在这里枚举。

mod app_paths;
mod comutil;
pub(crate) mod launch;
mod path_env;
pub(crate) mod removal_io;
mod shortcut;
mod start_menu;
mod store;
pub(crate) mod watch;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use super::index::SourceEnumerator;
use super::model::{AppEntry, AppSource};

pub(crate) struct WindowsSources {
    extra: Option<PathBuf>,
    user: Vec<AppEntry>,
    common: Vec<AppEntry>,
    extra_entries: Vec<AppEntry>,
}

impl WindowsSources {
    pub(crate) fn new(extra: Option<PathBuf>) -> Self {
        Self {
            extra,
            user: Vec::new(),
            common: Vec::new(),
            extra_entries: Vec::new(),
        }
    }

    fn read_start_menu(&mut self) -> Result<Vec<AppEntry>, String> {
        let mut errors = Vec::new();
        match start_menu::read_user() {
            Ok(entries) => self.user = entries,
            Err(message) => errors.push(message),
        }
        match start_menu::read_common() {
            Ok(entries) => self.common = entries,
            Err(message) => errors.push(message),
        }
        if let Some(extra) = &self.extra {
            match start_menu::read_shortcut_dir_excluding(extra, &start_menu::startup_folders()) {
                Ok(entries) => self.extra_entries = entries,
                Err(message) => errors.push(message),
            }
        }
        let configured = 2 + usize::from(self.extra.is_some());
        if errors.len() == configured {
            return Err(errors.join("; "));
        }
        let mut entries = Vec::new();
        entries.extend(self.user.iter().cloned());
        entries.extend(self.common.iter().cloned());
        entries.extend(self.extra_entries.iter().cloned());
        Ok(entries)
    }
}

impl SourceEnumerator for WindowsSources {
    fn enumerate(&mut self, source: AppSource) -> Result<Vec<AppEntry>, String> {
        comutil::ensure_com()?;
        match source {
            AppSource::StartMenu => self.read_start_menu(),
            AppSource::AppPaths => app_paths::read_app_paths(),
            AppSource::Path => path_env::read_path_entries(),
            AppSource::Store => store::read_store(),
            AppSource::Portable | AppSource::Alias => Ok(Vec::new()),
        }
    }

    fn watch_directories(&self) -> Vec<PathBuf> {
        let _ = comutil::ensure_com();
        start_menu::watch_directories(self.extra.as_deref())
    }

    fn watch_shallow_directories(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let root = PathBuf::from(local);
            let packages = root.join("Packages");
            if packages.is_dir() {
                dirs.push(packages);
            }
            let aliases = root.join("Microsoft").join("WindowsApps");
            if aliases.is_dir() {
                dirs.push(aliases);
            }
        }
        dirs
    }

    fn watch_system_registry(&self) -> bool {
        true
    }
}
