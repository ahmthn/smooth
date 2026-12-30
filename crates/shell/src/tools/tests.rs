use super::action::ToolAction;
use super::capture::{disconnect, expire_if_due, finish, renew, try_begin, LEASE_DURATION};
use std::time::{Duration, Instant};
use ultrass_platform::{ipc, single_instance};

#[test]
fn parse_tool_actions() {
    for (name, action) in [("snip", ToolAction::Snip), ("fullscreen", ToolAction::Fullscreen), ("dashboard", ToolAction::Dashboard), ("editor", ToolAction::Editor { file: None })] {
        assert_eq!(ToolAction::parse_cli(&[name.into()]), Ok(action));
    }
}

#[test]
fn capture_tool_cli_round_trips() {
    for (name, action) in [("ocr", ToolAction::Ocr), ("scroll", ToolAction::Scroll), ("color", ToolAction::ColorPicker), ("window", ToolAction::Window { hwnd: 0 })] {
        assert_eq!(ToolAction::parse_cli(&[name.into()]).unwrap(), action);
        assert_eq!(action.cli_args(), ["--tool", name]);
    }
    let args = ["window".into(), "--hwnd".into(), "123456".into()];
    let action = ToolAction::parse_cli(&args).unwrap();
    assert_eq!(action, ToolAction::Window { hwnd: 123456 });
    assert_eq!(action.cli_args(), ["--tool", "window", "--hwnd", "123456"]);
    assert!(ToolAction::parse_cli(&["window".into(), "--hwnd".into(), "bad".into()]).is_err());
}

#[test]
fn editor_file_preserves_the_path() {
    let path = r"C:\Ekran Görüntüleri\test 1.png";
    let args = ["editor".into(), "--file".into(), path.into()];
    let action = ToolAction::parse_cli(&args).unwrap();
    assert_eq!(action, ToolAction::Editor { file: Some(path.into()) });
    let command = action.cli_args();
    assert_eq!(command[0], "--tool");
    assert_eq!(command[1..], args);
}

#[test]
fn invalid_tool_arguments_are_rejected() {
    for args in [&[][..], &["unknown"], &["snip", "extra"], &["fullscreen", "extra"], &["dashboard", "extra"], &["editor", "--file"], &["editor", "--file", ""], &["editor", "--other", "x"]] {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        assert!(ToolAction::parse_cli(&args).is_err(), "{args:?}");
    }
    assert_eq!(super::run_cli(&[]), 2);
}

#[test]
fn scoped_names_are_distinct_from_standalone_ultrass() {
    let scope = ipc::instance_scope();
    assert!(!scope.is_empty());
    assert_eq!(ipc::tool_ui_pipe_name(), format!(r"\\.\pipe\smooth_ultrass_tool_ui_{scope}"));
    assert_eq!(ipc::tool_shell_pipe_name(), format!(r"\\.\pipe\smooth_ultrass_tool_shell_{scope}"));
    assert_eq!(single_instance::tool_ui_mutex_name(), format!(r"Local\Smooth_UltraSS_Tool_UI_{scope}"));
    assert_eq!(single_instance::tool_capture_mutex_name(), format!(r"Local\Smooth_UltraSS_Tool_Capture_{scope}"));
}

#[test]
fn busy_rejects_second_capture() {
    let now = Instant::now();
    let mut slot = None;
    assert!(try_begin(&mut slot, 1, 100, now));
    assert!(!try_begin(&mut slot, 2, 200, now + Duration::from_secs(1)));
    let lease = slot.as_ref().unwrap();
    assert_eq!((lease.id, lease.pid, lease.deadline), (1, 100, now + LEASE_DURATION));
}

#[test]
fn stale_finish_ignored() {
    let mut slot = None;
    assert!(try_begin(&mut slot, 2, 100, Instant::now()));
    assert!(!finish(&mut slot, 100, 1));
    assert!(!finish(&mut slot, 999, 2));
    assert!(finish(&mut slot, 100, 2));
    assert!(slot.is_none());
    assert!(!finish(&mut slot, 100, 2));
}

#[test]
fn timeout_expires_lease() {
    let now = Instant::now();
    let mut slot = None;
    assert!(try_begin(&mut slot, 1, 100, now));
    let deadline = now + Duration::from_secs(5);
    assert!(!expire_if_due(&mut slot, deadline - Duration::from_millis(1)));
    assert!(expire_if_due(&mut slot, deadline));
    assert!(slot.is_none());
    assert!(!expire_if_due(&mut slot, deadline));
}

#[test]
fn disconnect_recovers_active_lease() {
    let now = Instant::now();
    let mut slot = None;
    assert!(try_begin(&mut slot, 1, 100, now));
    assert!(!disconnect(&mut slot, 100, 2));
    assert!(!disconnect(&mut slot, 200, 1));
    assert!(disconnect(&mut slot, 100, 1));
    assert!(slot.is_none());
    assert!(try_begin(&mut slot, 2, 200, now));
}

#[test]
fn renew_extends_matching_lease() {
    let now = Instant::now();
    let mut slot = None;
    assert!(try_begin(&mut slot, 1, 100, now));
    let tick = now + Duration::from_secs(2);
    assert!(renew(&mut slot, 100, 1, tick));
    assert_eq!(slot.as_ref().unwrap().deadline, tick + LEASE_DURATION);
    assert!(!expire_if_due(&mut slot, now + LEASE_DURATION));
    assert!(expire_if_due(&mut slot, tick + LEASE_DURATION));
}

#[test]
fn renew_rejects_stale_pid_or_id() {
    let now = Instant::now();
    let mut slot = None;
    assert!(!renew(&mut slot, 100, 1, now));
    assert!(try_begin(&mut slot, 1, 100, now));
    for (pid, id) in [(101, 1), (0, 1), (100, 2)] {
        assert!(!renew(&mut slot, pid, id, now + Duration::from_secs(1)));
    }
    assert_eq!(slot.unwrap().deadline, now + LEASE_DURATION);
}

#[test]
fn renew_rejects_expired_lease() {
    let now = Instant::now();
    let mut slot = None;
    assert!(try_begin(&mut slot, 1, 100, now));
    let deadline = now + LEASE_DURATION;
    assert!(!renew(&mut slot, 100, 1, deadline));
    assert!(!renew(&mut slot, 100, 1, deadline + Duration::from_millis(1)));
    assert!(expire_if_due(&mut slot, deadline));
}

#[test]
fn expired_lease_allows_new_capture() {
    let now = Instant::now();
    let mut slot = None;
    assert!(try_begin(&mut slot, 1, 100, now));
    let next = now + LEASE_DURATION;
    assert!(try_begin(&mut slot, 2, 200, next));
    assert!(!disconnect(&mut slot, 100, 1));
    assert!(!finish(&mut slot, 100, 1));
    let lease = slot.as_ref().unwrap();
    assert_eq!((lease.id, lease.pid, lease.deadline), (2, 200, next + LEASE_DURATION));
}

#[test]
fn tool_toast_compact_height_and_warning_priority() {
    use crate::state::{Pill, Shot, State, To, Toast};
    use crate::views::bar::{pill_height, PILL_H};
    use ultrass_protocol::NoticeKind;

    let mut st = State::new(
        Default::default(),
        smooth_platform::util::SystemLook {
            dark: true,
            transparency: true,
            animations: true,
            h24: true,
            language: "en",
            accent: None,
        },
    );
    let now = Instant::now();
    let note = smooth_platform::notify::Note {
        id: 0,
        app: smooth_core::APP.into(),
        aumid: String::new(),
        title: "Metin (OCR)".into(),
        body: "12 karakter kopyalandı.".into(),
        at: 0,
        face: None,
        click: None,
        source: None,
        tray: None,
        asks: false,
    };

    // Tool toast uses compact 46px PILL_H matching Pill::Shot.
    st.toast = Some(Toast {
        note: note.clone(),
        until: now + Duration::from_secs(3),
        to: To::Dismiss,
        tool_id: Some(42),
        kind: Some(NoticeKind::Success),
        swatch: None,
    });
    assert_eq!(st.pill(1), Pill::Toast);
    assert_eq!(pill_height(&st, 1), PILL_H);

    // Warning tool toast takes precedence over a newer Pill::Shot.
    st.shot = Some(Shot { id: 1, until: now + Duration::from_secs(8), away: false });
    assert_eq!(st.pill(1), Pill::Shot);
    st.toast.as_mut().unwrap().kind = Some(NoticeKind::Warning);
    assert_eq!(st.pill(1), Pill::Toast);
    assert_eq!(pill_height(&st, 1), PILL_H);

    // Regular Windows notification keeps 62px height.
    st.shot = None;
    st.toast = Some(Toast {
        note,
        until: now + Duration::from_secs(3),
        to: To::Sender,
        tool_id: None,
        kind: None,
        swatch: None,
    });
    assert_eq!(st.pill(1), Pill::Toast);
    assert_eq!(pill_height(&st, 1), 62.0);
}
