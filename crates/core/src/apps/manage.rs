//! 编辑用户目录的副本。只有整份验证通过后才由调度层写盘。
use super::{AppAlias, AppEntry, AppSource, LaunchTarget, UserCatalog, launch_key};
use std::path::PathBuf;

#[derive(Clone, Debug, Default)]
pub struct PortableForm {
    pub name: String,
    pub path: String,
    pub args: String,
    pub directory: String,
    pub aliases: String,
}

fn clean(value: &str) -> &str {
    value
        .trim()
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(value.trim())
        .trim()
}

impl UserCatalog {
    pub fn aliases_for(&self, key: &str) -> String {
        self.aliases
            .iter()
            .filter(|a| launch_key(&a.target) == key)
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn set_aliases(&mut self, target: &LaunchTarget, text: &str) {
        let key = launch_key(target);
        self.aliases.retain(|a| launch_key(&a.target) != key);
        let mut seen = std::collections::HashSet::new();
        for name in text
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty() && seen.insert(s.to_lowercase()))
        {
            self.aliases.push(AppAlias {
                name: name.into(),
                target: target.clone(),
            });
        }
    }

    pub fn remove_portable(&mut self, key: &str) -> Result<(), String> {
        let index = self
            .portable
            .iter()
            .position(|e| launch_key(&e.target) == key)
            .ok_or("找不到自定义入口")?;
        let old = self.portable.remove(index);
        self.set_aliases(&old.target, "");
        Ok(())
    }

    pub fn edit_portable(
        &mut self,
        old_key: Option<&str>,
        form: &PortableForm,
    ) -> Result<(), String> {
        let path = PathBuf::from(clean(&form.path));
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
            || !path.is_file()
        {
            return Err("请选择存在的 .exe 程序，或粘贴完整路径".into());
        }
        let dir = clean(&form.directory);
        let working_directory = (!dir.is_empty()).then(|| PathBuf::from(dir));
        if working_directory
            .as_ref()
            .is_some_and(|d| !d.is_absolute() || !d.is_dir())
        {
            return Err("工作目录不存在，请修改或留空".into());
        }
        let target = LaunchTarget::Path {
            path: path.clone(),
            args: form.args.trim().into(),
            working_directory,
        };
        let key = launch_key(&target);
        if Some(key.as_str()) != old_key
            && self.portable.iter().any(|e| launch_key(&e.target) == key)
        {
            return Err("程序和参数相同的入口已存在，请编辑原入口".into());
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("程序名称无效")?;
        let name = if form.name.trim().is_empty() {
            stem
        } else {
            form.name.trim()
        }
        .to_owned();
        let mut entry = AppEntry {
            name: name.clone(),
            source: AppSource::Portable,
            target: target.clone(),
            icon_path: None,
            icon_index: 0,
            source_path: Some(path.clone()),
            alternate_names: vec![],
        };
        // 同目标的系统入口可能已有别名。新增便携覆盖时保留它们。
        let mut aliases = form.aliases.clone();
        if old_key != Some(key.as_str()) {
            aliases.push(',');
            aliases.push_str(&self.aliases_for(&key));
        }
        if let Some(old) = old_key {
            let slot = self
                .portable
                .iter_mut()
                .find(|e| launch_key(&e.target) == old)
                .ok_or("入口已变化，请重新打开")?;
            entry.alternate_names = slot.alternate_names.clone();
            entry.icon_path = slot.icon_path.clone();
            entry.icon_index = slot.icon_index;
            *slot = entry;
            self.aliases.retain(|a| launch_key(&a.target) != old);
            if let Some(hidden) = self.hidden.iter_mut().find(|h| h.launch_key == old) {
                hidden.launch_key = key.clone();
                hidden.name = name;
            }
        } else {
            self.portable.push(entry);
        }
        if old_key.is_some_and(|old| old != key) {
            let mut seen = std::collections::HashSet::new();
            self.hidden.retain(|h| seen.insert(h.launch_key.clone()));
        }
        self.set_aliases(&target, &aliases);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_edits_roundtrip_and_do_not_delete_files() {
        let dir = crate::storage::test_temp::TempDir::new();
        let exe = dir.path().join("Sample.exe");
        std::fs::write(&exe, []).unwrap();
        let mut form = PortableForm {
            path: format!("\"{}\"", exe.display()),
            aliases: "abc，ABC, 应用".into(),
            ..Default::default()
        };
        let mut cat = UserCatalog::default();
        cat.edit_portable(None, &form).unwrap();
        assert_eq!(cat.aliases.len(), 2);
        let key = launch_key(&cat.portable[0].target);
        assert!(cat.edit_portable(None, &form).is_err());
        form.args = "--other".into();
        cat.edit_portable(None, &form).unwrap();
        let before = cat.clone();
        assert!(cat.edit_portable(Some(&key), &form).is_err());
        assert_eq!(cat, before);
        form.args = "--repair".into();
        form.directory = dir.path().display().to_string();
        cat.hidden.push(super::super::HiddenApp {
            launch_key: key.clone(),
            name: "Sample".into(),
        });
        cat.edit_portable(Some(&key), &form).unwrap();
        let new = launch_key(&cat.portable[0].target);
        assert_eq!(cat.hidden[0].launch_key, new);
        assert_eq!(cat.aliases_for(&new), "abc, 应用");
        let file = dir.path().join("apps.json");
        super::super::save_user_catalog(&file, &cat).unwrap();
        assert_eq!(super::super::load_user_catalog(&file).unwrap(), cat);
        cat.remove_portable(&new).unwrap();
        assert!(exe.is_file());
        assert_eq!(cat.portable.len(), 1);
        form.path = "missing.exe".into();
        assert!(cat.edit_portable(None, &form).is_err());
    }
}
