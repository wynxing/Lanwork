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

#[test]
fn general_notification_init_is_decoupled_from_todo_reminders() {
    let host = include_str!("../src/host.rs");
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

    let remind = include_str!("../src/remind.rs");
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

    let toast = include_str!("../src/toast.rs");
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

    let platform = include_str!("../src/platform.rs");
    assert!(
        platform
            .contains("if register_activator && let Err(err) = crate::toast::register_activator()")
    );
    assert!(
        platform
            .contains("WM_RESUME_ACTIVATOR => {\n            crate::toast::resume_activator();")
    );
    assert!(platform.contains("crate::toast::revoke_activator();"));

    let runtime = include_str!("../src/tool_runtime.rs");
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
