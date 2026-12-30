use lanwork_core::config::{QuietHours, is_quiet_now, parse_clock};
use lanwork_core::todos::{ToastLaunch, toast_launch};

#[test]
fn quiet_hours_boundaries_for_extension_notifications() {
    let overnight = Some(QuietHours {
        start: parse_clock("22:00").unwrap(),
        end: parse_clock("08:00").unwrap(),
    });
    assert!(!is_quiet_now(overnight, parse_clock("21:59").unwrap()));
    assert!(is_quiet_now(overnight, parse_clock("22:00").unwrap()));
    assert!(is_quiet_now(overnight, parse_clock("23:59").unwrap()));
    assert!(is_quiet_now(overnight, parse_clock("00:00").unwrap()));
    assert!(is_quiet_now(overnight, parse_clock("07:59").unwrap()));
    assert!(!is_quiet_now(overnight, parse_clock("08:00").unwrap()));

    let same_day = Some(QuietHours {
        start: parse_clock("09:00").unwrap(),
        end: parse_clock("17:00").unwrap(),
    });
    assert!(!is_quiet_now(same_day, parse_clock("08:59").unwrap()));
    assert!(is_quiet_now(same_day, parse_clock("09:00").unwrap()));
    assert!(is_quiet_now(same_day, parse_clock("16:59").unwrap()));
    assert!(!is_quiet_now(same_day, parse_clock("17:00").unwrap()));

    let equal = Some(QuietHours {
        start: parse_clock("10:00").unwrap(),
        end: parse_clock("10:00").unwrap(),
    });
    assert!(!is_quiet_now(equal, parse_clock("10:00").unwrap()));
    assert!(!is_quiet_now(None, parse_clock("23:00").unwrap()));
}

#[test]
fn legacy_toast_launch_semantics_remain_unchanged() {
    assert_eq!(toast_launch(""), None);
    assert_eq!(toast_launch("   "), None);
    assert_eq!(toast_launch("inbox"), Some(ToastLaunch::Inbox));
    assert_eq!(toast_launch(" inbox "), Some(ToastLaunch::Inbox));
    assert_eq!(
        toast_launch(" todo-42 "),
        Some(ToastLaunch::Item("todo-42".to_owned()))
    );
}

fn normalize_ws(source: &str) -> String {
    source.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn match_arm_calls(source: &str, arm_head: &str, expected: &str) -> bool {
    let mut lines = source.lines().skip_while(|line| {
        line.trim()
            .split_once("=>")
            .is_none_or(|(lhs, _)| lhs.trim() != arm_head)
    });
    let Some(first) = lines.next() else {
        return false;
    };
    let Some((_, after_arrow)) = first.split_once("=>") else {
        return false;
    };
    let mut depth: i32 = 0;
    let mut started_block = false;
    let mut body = String::new();
    for segment in std::iter::once(after_arrow).chain(lines) {
        let trimmed = segment.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let code = trimmed.split("//").next().unwrap_or("").trim();
        if code.is_empty() {
            continue;
        }
        body.push_str(code);
        body.push('\n');
        for ch in code.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    started_block = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if (started_block && depth <= 0) || (!started_block && code.ends_with(',')) {
            break;
        }
    }
    body.contains(expected)
}

fn check_notification_init_contract(
    host: &str,
    remind: &str,
    toast: &str,
    platform: &str,
    runtime: &str,
) {
    let panel_pos = host
        .find("panel::install(")
        .expect("host.rs should install panel");
    let toast_pos = host
        .find("crate::toast::install(store.clone(), installed);")
        .expect("host.rs should install general notifications");
    let remind_pos = host
        .find("crate::remind::install(todos.clone(), config.clone(), store.clone());")
        .expect("host.rs should install todo reminders");
    assert!(
        panel_pos < toast_pos && toast_pos < remind_pos,
        "panel must install before toast, and toast before remind"
    );
    assert!(host.contains("crate::platform::take_activator_error()"));

    for forbidden in [
        "toast::prepare",
        "toast::take_runtime_error",
        "toast::flush_pending",
        "request_resume_activator",
    ] {
        assert!(
            !remind.contains(forbidden),
            "remind.rs should not own {forbidden}"
        );
    }

    assert!(toast.contains("pub(crate) fn install(store: Store, installed: bool)"));
    assert!(!toast.contains("pub(crate) fn prepare("));
    assert!(toast.contains("static INSTALLED: AtomicBool"));
    assert!(toast.contains("static RESUMED: Cell<bool>"));
    assert!(toast.contains("fn flush_runtime_errors()"));
    assert!(toast.contains("fn drain_if_ready<T>"));
    assert!(toast.contains("request_resume_activator"));
    assert!(toast.contains("0xE8E9_EF84_55BA_4A0C_B4DC_9F9F_4A28_068D"));
    assert!(toast.contains("REGCLS_SUSPENDED"));
    assert!(toast.contains("CoResumeClassObjects"));
    assert!(!toast.contains("implement(IAgileObject)"));
    assert!(!toast.contains("RegSetValue"));
    assert!(!toast.contains("CustomActivator"));

    let text_xml = toast
        .split("fn text_toast_xml(")
        .nth(1)
        .expect("text_toast_xml")
        .split("fn xml_escape(")
        .next()
        .expect("text_toast_xml body");
    assert!(
        !text_xml.contains("launch="),
        "extension toast XML must not carry todo launch attribute"
    );

    let platform_norm = normalize_ws(platform);
    assert!(
        platform_norm
            .contains("if register_activator && let Err(err) = crate::toast::register_activator()")
    );
    assert!(
        match_arm_calls(
            platform,
            "WM_RESUME_ACTIVATOR",
            "crate::toast::resume_activator();"
        ),
        "WM_RESUME_ACTIVATOR arm should call crate::toast::resume_activator()"
    );
    assert!(platform.contains("crate::toast::revoke_activator();"));

    assert!(runtime.contains("toast::show_text("));
    assert!(runtime.contains("toast::show_lines("));
    let flush = runtime
        .split("fn flush_notes(")
        .nth(1)
        .expect("flush_notes")
        .split("fn host_todos(")
        .next()
        .expect("flush_notes body");
    assert!(flush.contains("if quiet {"));
    assert!(flush.contains("session.take_deferred()"));
    assert!(flush.contains("session.take_popped()"));
}

#[test]
fn general_notification_init_is_decoupled_from_todo_reminders() {
    let host = include_str!("../src/host.rs");
    let remind = include_str!("../src/remind.rs");
    let toast = include_str!("../src/toast.rs");
    let platform = include_str!("../src/platform.rs");
    let runtime = include_str!("../src/tool_runtime.rs");
    check_notification_init_contract(host, remind, toast, platform, runtime);
}

#[test]
fn match_arm_check_ignores_line_endings_and_indentation() {
    let crlf_block = "match message {\r\n  WM_RESUME_ACTIVATOR => {\r\n\t\tcrate::toast::resume_activator();\r\n\t\tLRESULT(0)\r\n  }\r\n}\r\n";
    assert!(match_arm_calls(
        crlf_block,
        "WM_RESUME_ACTIVATOR",
        "crate::toast::resume_activator();"
    ));

    let lf_inline = "match message {\nWM_RESUME_ACTIVATOR => { crate::toast::resume_activator(); LRESULT(0) }\n}\n";
    assert!(match_arm_calls(
        lf_inline,
        "WM_RESUME_ACTIVATOR",
        "crate::toast::resume_activator();"
    ));

    let commented_only = "match message {\r\n    WM_RESUME_ACTIVATOR => {\r\n        // crate::toast::resume_activator();\r\n        LRESULT(0)\r\n    }\r\n    WM_OTHER => {\r\n        crate::toast::resume_activator();\r\n    }\r\n}\r\n";
    assert!(!match_arm_calls(
        commented_only,
        "WM_RESUME_ACTIVATOR",
        "crate::toast::resume_activator();"
    ));
}
