//! 卸载过滤、游戏链接、启动目录，以及应用菜单里两个文件夹动作的判断。
//!
//! 这些是实现选择，不是产品规则。可见行为以产品规格为准。
//! 过滤和游戏链接的调用方在 Windows 枚举里。非 Windows 构建只跑这里的单元测试。
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};

use super::model::{AppEntry, LaunchTarget, normalize_path_key, push_alternate};

/// Flow Launcher `HideUninstallersFilter` 的固定文件名。
const UNINSTALLER_FILE_NAMES: [&str; 4] = [
    "uninst.exe",
    "unins000.exe",
    "uninst000.exe",
    "uninstall.exe",
];

/// 同一拼写只留一次。Flow 的名单里有些词因语言不同而重复。
const UNINSTALLER_PREFIXES: [&str; 22] = [
    "uninstall",
    "卸载",
    "卸載",
    "видалити",
    "удалить",
    "désinstaller",
    "アンインストール",
    "deïnstalleren",
    "odinstaluj",
    "afinstallere",
    "deinstallieren",
    "삭제",
    "деинсталирај",
    "desinstalar",
    "disinstallare",
    "avinstallere",
    "odinštalovať",
    "kaldır",
    "odinstalovat",
    "إلغاء التثبيت",
    "gỡ bỏ",
    "הסרה",
];

const GAME_URL_PREFIXES: [&str; 3] = [
    "steam://run/",
    "steam://rungameid/",
    "com.epicgames.launcher://apps/",
];

/// 开始菜单、App Paths 和 PATH 上的卸载程序。商店应用和便携应用不调用这里。
#[must_use]
pub(crate) fn is_uninstaller(
    display_name: &str,
    target_file_name: &str,
    shortcut_file_name: &str,
) -> bool {
    let target = file_name_only(target_file_name);
    if UNINSTALLER_FILE_NAMES
        .iter()
        .any(|name| target.eq_ignore_ascii_case(name))
    {
        return true;
    }
    if ends_with_ignore_ascii(target, ".exe") && starts_with_prefix(target) {
        return true;
    }
    if starts_with_prefix(display_name.trim()) {
        return true;
    }
    let shortcut = file_name_only(shortcut_file_name);
    ends_with_ignore_ascii(shortcut, ".lnk") && starts_with_prefix(shortcut)
}

/// 前缀之后还有剩余时返回去掉首尾空白的原地址，否则 `None`。
#[must_use]
pub(crate) fn indexed_game_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for prefix in GAME_URL_PREFIXES {
        if let Some(rest) = lower.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// 打包应用的 AUMID：`<包名>_<13 位发布者 ID>!<应用 ID>`。
///
/// `shell:AppsFolder` 也列出开始菜单快捷方式带来的桌面应用，解析名是 `Chrome`
/// 这类自定 AUMID 或已知文件夹路径，不是快捷方式的目标路径，按启动目标去重合不上。
/// 这些应用已由开始菜单来源收录，商店来源只收这里返回 `true` 的条目。
#[must_use]
pub(crate) fn is_package_aumid(aumid: &str) -> bool {
    let Some((family, app)) = aumid.trim().split_once('!') else {
        return false;
    };
    let Some((name, publisher)) = family.rsplit_once('_') else {
        return false;
    };
    !app.is_empty()
        && !app.chars().any(char::is_whitespace)
        && !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-')
        && publisher.len() == 13
        && publisher.chars().all(|ch| ch.is_ascii_alphanumeric())
}

/// `shell:AppsFolder` 里某一项的过滤判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreItemDecision {
    Accepted,
    MissingAumid,
    Hidden,
    NotPackageAumid,
    InvalidDisplayName,
}

/// 商店应用的显示名必须已解析且可读，拒绝空白、未解析的 `ms-resource:` / `@{...}`
/// 以及直接退回原始 AUMID 的异常系统组件。
#[must_use]
pub(crate) fn is_valid_store_display_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ms-resource:") {
        return false;
    }
    if lower.starts_with("@{") && lower.contains("ms-resource:") {
        return false;
    }
    !is_package_aumid(trimmed)
}

#[must_use]
pub(crate) fn classify_store_item(
    aumid: Option<&str>,
    display_name: Option<&str>,
    hidden: bool,
) -> StoreItemDecision {
    let Some(aumid) = aumid.map(str::trim).filter(|text| !text.is_empty()) else {
        return StoreItemDecision::MissingAumid;
    };
    if hidden {
        return StoreItemDecision::Hidden;
    }
    if !is_package_aumid(aumid) {
        return StoreItemDecision::NotPackageAumid;
    }
    let Some(name) = display_name else {
        return StoreItemDecision::InvalidDisplayName;
    };
    if !is_valid_store_display_name(name) {
        return StoreItemDecision::InvalidDisplayName;
    }
    StoreItemDecision::Accepted
}

const GENERIC_STORE_TOKENS: [&str; 11] = [
    "app",
    "application",
    "client",
    "desktop",
    "store",
    "windows",
    "microsoft",
    "main",
    "default",
    "entry",
    "start",
];

fn is_useful_store_token(token: &str) -> bool {
    let trimmed = token.trim();
    if trimmed.len() < 2 || trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    if trimmed.contains('{') || trimmed.contains('}') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("appx") {
        return false;
    }
    !GENERIC_STORE_TOKENS.contains(&lower.as_str())
}

/// 从打包应用 AUMID 提取可搜索的英文备用名，避免引入 `Microsoft`、`App` 等噪声词。
#[must_use]
pub(crate) fn store_alternate_names(display_name: &str, aumid: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some((family, app)) = aumid.trim().split_once('!') else {
        return out;
    };
    let Some((pkg_name, _publisher)) = family.rsplit_once('_') else {
        return out;
    };
    if let Some(leaf) = pkg_name.rsplit('.').next()
        && is_useful_store_token(leaf)
    {
        push_alternate(&mut out, display_name, leaf);
        if leaf
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("windows"))
            && leaf.len() > 7
        {
            let suffix = &leaf[7..];
            if suffix.len() >= 3
                && suffix.as_bytes()[0].is_ascii_alphabetic()
                && !suffix.eq_ignore_ascii_case("app")
            {
                push_alternate(&mut out, display_name, suffix);
            }
        }
    }
    if let Some(app_leaf) = app.rsplit('.').next()
        && is_useful_store_token(app_leaf)
    {
        push_alternate(&mut out, display_name, app_leaf);
    }
    out
}

/// 读 `.url` 正文。只取 `[InternetShortcut]` 段内的第一条非空 `URL=`。
/// UTF-16 LE/BE 带 BOM 时按对应端序解码，其余按 UTF-8。
#[must_use]
pub(crate) fn internet_shortcut_url(bytes: &[u8]) -> Option<String> {
    let text = decode_shortcut_text(bytes);
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if let Some(name) = section_name(line) {
            in_section = name.eq_ignore_ascii_case("InternetShortcut");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("url") {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn section_name(line: &str) -> Option<&str> {
    let line = line.trim();
    if line.len() >= 2 && line.starts_with('[') && line.ends_with(']') {
        Some(line[1..line.len() - 1].trim())
    } else {
        None
    }
}

/// 规范化路径与排除名单中的某一项相同。不看最后一段的名字。
#[must_use]
pub(crate) fn is_excluded_directory(dir: &Path, excluded: &[PathBuf]) -> bool {
    if excluded.is_empty() {
        return false;
    }
    let key = normalize_path_key(dir);
    if key.is_empty() {
        return false;
    }
    excluded.iter().any(|item| normalize_path_key(item) == key)
}

/// 有本地 exe 时可以提权。商店应用和协议链接不行，原因见架构文档。
#[must_use]
pub fn supports_run_as_admin(target: &LaunchTarget) -> bool {
    matches!(target, LaunchTarget::Path { .. })
}

/// 有本地 exe 且父目录非空。协议链接的这个动作待定，这里不提供。
#[must_use]
pub fn supports_open_containing_folder(target: &LaunchTarget) -> bool {
    containing_folder(target).is_some()
}

/// 目标 exe 的父目录。不是快捷方式所在的目录。
#[must_use]
pub fn containing_folder(target: &LaunchTarget) -> Option<PathBuf> {
    let LaunchTarget::Path { path, .. } = target else {
        return None;
    };
    parent_dir(path)
}

/// 索引文件所在的目录。没有记下快捷方式路径时，路径目标退回 exe 自己的目录。
#[must_use]
pub fn file_folder(entry: &AppEntry) -> Option<PathBuf> {
    let path = entry
        .source_path
        .as_deref()
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| match &entry.target {
            LaunchTarget::Path { path, .. } if !path.as_os_str().is_empty() => Some(path.as_path()),
            _ => None,
        })?;
    parent_dir(path)
}

/// 快捷方式目标所在的目录。不是快捷方式时，或目标不是本地路径时，没有这一项。
#[must_use]
pub fn shortcut_target_folder(entry: &AppEntry) -> Option<PathBuf> {
    let source = entry.source_path.as_ref()?;
    let ext = source.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("lnk") {
        return None;
    }
    containing_folder(&entry.target)
}

fn parent_dir(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() {
        None
    } else {
        Some(parent.to_path_buf())
    }
}

fn file_name_only(text: &str) -> &str {
    let text = text.trim().trim_matches('"');
    text.rsplit(['\\', '/']).next().unwrap_or(text)
}

fn starts_with_prefix(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let lowered = text.to_lowercase();
    UNINSTALLER_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(&prefix.to_lowercase()))
}

fn ends_with_ignore_ascii(text: &str, suffix: &str) -> bool {
    if suffix.len() > text.len() {
        return false;
    }
    let start = text.len() - suffix.len();
    text.is_char_boundary(start) && text[start..].eq_ignore_ascii_case(suffix)
}

fn decode_shortcut_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return utf16_units(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return utf16_units(&bytes[2..], false);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn utf16_units(bytes: &[u8], little: bool) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if little {
                u16::from_le_bytes(*pair)
            } else {
                u16::from_be_bytes(*pair)
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::super::model::AppSource;
    use super::*;

    fn path_target(path: &str) -> LaunchTarget {
        LaunchTarget::Path {
            path: PathBuf::from(path),
            args: String::new(),
            working_directory: None,
        }
    }

    #[test]
    fn exact_uninstaller_file_names_are_filtered() {
        for name in [
            r"C:\App\unins000.exe",
            "uninst.exe",
            "UNINSTALL.EXE",
            "uninst000.exe",
        ] {
            assert!(is_uninstaller("工具", name, "工具.lnk"), "{name}");
        }
    }

    #[test]
    fn prefixed_exe_and_display_name_are_filtered() {
        assert!(is_uninstaller(
            "某程序",
            r"D:\App\Uninstall 某程序.exe",
            "某程序.lnk"
        ));
        assert!(is_uninstaller(
            "卸载 某程序",
            r"D:\App\helper.exe",
            "helper.lnk"
        ));
        assert!(is_uninstaller(
            "Remove helper",
            r"D:\App\helper.exe",
            "Uninstall helper.lnk"
        ));
        assert!(!is_uninstaller("微信", r"D:\WeChat\WeChat.exe", "微信.lnk"));
        assert!(!is_uninstaller(
            "My Uninstall",
            r"D:\App\helper.exe",
            "helper.lnk"
        ));
    }

    #[test]
    fn only_package_aumids_count_as_store_apps() {
        assert!(is_package_aumid(
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        ));
        assert!(is_package_aumid(
            "OpenAI.ChatGPT-Desktop_2p2nqsd0c76g0!ChatGPT"
        ));
        assert!(is_package_aumid(
            "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel"
        ));
        assert!(is_package_aumid(
            "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"
        ));
        assert!(is_package_aumid(
            "TelegramMessengerLLP.TelegramDesktop_t4vj0pshhgkwm!Telegram.TelegramDesktop.Store"
        ));
        assert!(!is_package_aumid("Chrome"));
        assert!(!is_package_aumid("Chrome._crx_abcdefghijklmnop"));
        assert!(!is_package_aumid(
            r"{6D809377-6AF0-444B-8957-A3773F02200E}\Google\Chrome\Application\chrome.exe"
        ));
        assert!(!is_package_aumid("Microsoft.Windows.Explorer"));
        assert!(!is_package_aumid("Name_8wekyb3d8bbwe!"));
        assert!(!is_package_aumid("Name_short!App"));
        assert!(!is_package_aumid(".LeadingDot_8wekyb3d8bbwe!App"));
        assert!(!is_package_aumid("TrailingDot._8wekyb3d8bbwe!App"));
        assert!(!is_package_aumid("Valid.Name_8wekyb3d8bbwe!Bad App"));
    }

    #[test]
    fn store_item_classification_filters_hidden_and_unresolved_components() {
        assert_eq!(
            classify_store_item(
                Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
                Some("计算器"),
                false,
            ),
            StoreItemDecision::Accepted
        );
        assert_eq!(
            classify_store_item(None, Some("计算器"), false),
            StoreItemDecision::MissingAumid
        );
        assert_eq!(
            classify_store_item(
                Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
                Some("计算器"),
                true,
            ),
            StoreItemDecision::Hidden
        );
        assert_eq!(
            classify_store_item(Some("Chrome"), Some("Google Chrome"), false),
            StoreItemDecision::NotPackageAumid
        );
        assert_eq!(
            classify_store_item(
                Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
                None,
                false,
            ),
            StoreItemDecision::InvalidDisplayName
        );
        assert_eq!(
            classify_store_item(
                Some("Microsoft.SystemComp_8wekyb3d8bbwe!App"),
                Some("ms-resource:AppDisplayName"),
                false,
            ),
            StoreItemDecision::InvalidDisplayName
        );
        assert_eq!(
            classify_store_item(
                Some("Microsoft.SystemComp_8wekyb3d8bbwe!App"),
                Some("@{Microsoft.SystemComp_1.0.0.0_x64__8wekyb3d8bbwe?ms-resource://Pkg/Name}"),
                false,
            ),
            StoreItemDecision::InvalidDisplayName
        );
        assert_eq!(
            classify_store_item(
                Some("Microsoft.SystemComp_8wekyb3d8bbwe!App"),
                Some("Microsoft.SystemComp_8wekyb3d8bbwe!App"),
                false,
            ),
            StoreItemDecision::InvalidDisplayName
        );
    }

    #[test]
    fn store_alternate_names_expose_clean_english_tokens_without_noise() {
        assert_eq!(
            store_alternate_names("计算器", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            vec!["WindowsCalculator".to_owned(), "Calculator".to_owned()]
        );
        assert_eq!(
            store_alternate_names("终端", "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
            vec!["WindowsTerminal".to_owned(), "Terminal".to_owned()]
        );
        assert_eq!(
            store_alternate_names("ChatGPT", "OpenAI.ChatGPT-Desktop_2p2nqsd0c76g0!ChatGPT"),
            vec!["ChatGPT-Desktop".to_owned()]
        );
        assert_eq!(
            store_alternate_names("Spotify", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
            vec!["SpotifyMusic".to_owned()]
        );
        let generic = store_alternate_names("商店应用", "Microsoft.App_8wekyb3d8bbwe!AppX1234abcd");
        assert!(generic.is_empty(), "噪声词不应加入备用名: {generic:?}");
    }

    #[test]
    fn game_urls_keep_steam_and_epic_only() {
        assert_eq!(
            indexed_game_url("  steam://rungameid/570  ").as_deref(),
            Some("steam://rungameid/570")
        );
        assert!(indexed_game_url("STEAM://RUN/10").is_some());
        assert!(indexed_game_url("com.epicgames.launcher://apps/Foo").is_some());
        assert!(indexed_game_url("https://store.steampowered.com/app/570").is_none());
        assert!(indexed_game_url("http://example.com").is_none());
        assert!(indexed_game_url("steam://open/main").is_none());
        assert!(indexed_game_url("steam://run/").is_none());
        assert!(indexed_game_url("steam://rungameid").is_none());
        assert!(indexed_game_url("com.epicgames.launcher://store").is_none());
    }

    #[test]
    fn internet_shortcut_reads_the_first_url_line_in_its_section() {
        let text = "[InternetShortcut]\r\nIconFile=game.ico\r\nURL=steam://rungameid/570\r\n";
        assert_eq!(
            internet_shortcut_url(text.as_bytes()).as_deref(),
            Some("steam://rungameid/570")
        );
        let mut utf16 = vec![0xFF, 0xFE];
        for unit in "[InternetShortcut]\nURL=steam://run/12\n".encode_utf16() {
            utf16.extend(unit.to_le_bytes());
        }
        assert_eq!(
            internet_shortcut_url(&utf16).as_deref(),
            Some("steam://run/12")
        );
        assert!(internet_shortcut_url(b"[InternetShortcut]\nIconFile=a.ico\n").is_none());
        let outside = "[Other]\r\nURL=steam://run/9\r\nURL=steam://rungameid/1\r\n";
        assert!(internet_shortcut_url(outside.as_bytes()).is_none());
        let later = "[Other]\r\nURL=https://evil.example/\r\n[InternetShortcut]\r\nURL=\r\nURL=steam://rungameid/570\r\n[Other]\r\nURL=steam://run/9\r\n";
        assert_eq!(
            internet_shortcut_url(later.as_bytes()).as_deref(),
            Some("steam://rungameid/570")
        );
    }

    #[test]
    fn exclusion_uses_the_path_not_the_folder_name() {
        let startup = PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\启动");
        let excluded = [startup.clone()];
        assert!(is_excluded_directory(&startup, &excluded));
        assert!(is_excluded_directory(
            Path::new(r"c:/programdata/microsoft/windows/start menu/programs/启动"),
            &excluded
        ));
        assert!(!is_excluded_directory(
            Path::new(r"D:\Games\Startup"),
            &excluded
        ));
        assert!(!is_excluded_directory(
            Path::new(r"D:\Games\启动"),
            &excluded
        ));
        assert!(!is_excluded_directory(&startup, &[]));
    }

    #[test]
    fn admin_and_containing_folder_follow_the_target_kind() {
        let exe = path_target("C:/App/tool.exe");
        assert!(supports_run_as_admin(&exe));
        assert!(supports_open_containing_folder(&exe));
        assert_eq!(
            containing_folder(&exe).as_deref(),
            Some(Path::new("C:/App"))
        );
        assert!(containing_folder(&path_target("tool.exe")).is_none());
        let store = LaunchTarget::Aumid {
            aumid: "App".into(),
        };
        let url = LaunchTarget::Url {
            url: "steam://rungameid/1".into(),
        };
        assert!(!supports_run_as_admin(&store));
        assert!(!supports_open_containing_folder(&store));
        assert!(!supports_run_as_admin(&url));
        assert!(!supports_open_containing_folder(&url));
        assert!(containing_folder(&url).is_none());
    }

    fn sample_entry(target: LaunchTarget, source_path: Option<&str>) -> AppEntry {
        AppEntry {
            name: "示例".into(),
            source: AppSource::StartMenu,
            target,
            icon_path: None,
            icon_index: 0,
            source_path: source_path.map(PathBuf::from),
            alternate_names: Vec::new(),
        }
    }

    #[test]
    fn file_folder_is_the_indexed_file_and_target_folder_needs_a_shortcut() {
        let exe = path_target("C:/App/tool.exe");
        let direct = sample_entry(exe.clone(), Some("C:/App/tool.exe"));
        assert_eq!(file_folder(&direct).as_deref(), Some(Path::new("C:/App")));
        assert!(shortcut_target_folder(&direct).is_none());

        let shortcut = sample_entry(
            exe,
            Some("C:/ProgramData/Microsoft/Windows/Start Menu/Programs/工具.lnk"),
        );
        assert_eq!(
            file_folder(&shortcut).as_deref(),
            Some(Path::new(
                "C:/ProgramData/Microsoft/Windows/Start Menu/Programs"
            ))
        );
        assert_eq!(
            shortcut_target_folder(&shortcut).as_deref(),
            Some(Path::new("C:/App"))
        );

        let link = sample_entry(
            LaunchTarget::Url {
                url: "steam://rungameid/570".into(),
            },
            Some("C:/Users/me/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Game.url"),
        );
        assert!(file_folder(&link).is_some());
        assert!(shortcut_target_folder(&link).is_none());

        let store = sample_entry(
            LaunchTarget::Aumid {
                aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
            },
            None,
        );
        assert!(file_folder(&store).is_none());
        assert!(shortcut_target_folder(&store).is_none());

        let cached = sample_entry(path_target("D:/Bin/app.exe"), None);
        assert_eq!(file_folder(&cached).as_deref(), Some(Path::new("D:/Bin")));
        assert!(shortcut_target_folder(&cached).is_none());
    }
}
