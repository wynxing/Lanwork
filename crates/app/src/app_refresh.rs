//! 索引发布后，应用墙与搜索条的更新规则。无须 Win32 窗口即可验证。
use crate::AppWall;
use lanwork_core::apps::{AppEntry, RemovalPlan, WallEntry};
use lanwork_core::search::{classify_prefix, looks_like_local_path};

pub(crate) fn should_requery(text: &str, preedit: &str) -> bool {
    preedit.is_empty()
        && !text.trim().is_empty()
        && !looks_like_local_path(text)
        && !classify_prefix(text).is_capture()
}

/// 先使旧菜单命令失效，再通知界面，最后替换列表。已确认的操作独立持有目标。
pub(crate) fn replace_wall_entries(
    ui: &AppWall,
    target: &mut Option<(AppEntry, RemovalPlan)>,
    current: &mut Vec<WallEntry>,
    next: Vec<WallEntry>,
) {
    *target = None;
    ui.set_menu_open(false);
    *current = next;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_only_resubmits_normal_search_outside_composition() {
        for text in [
            "",
            " ",
            r"C:\tmp",
            r"C:\tmp\",
            "d:/work",
            r"\\server\share",
            "~/docs",
            "%TEMP%",
            "/note 正文",
            "+ 计划",
        ] {
            assert!(!should_requery(text, ""), "{text}");
        }
        assert!(!should_requery("计算", "qi"));
        assert!(should_requery("计算器", ""));
        assert!(should_requery("code", ""));
    }
}
