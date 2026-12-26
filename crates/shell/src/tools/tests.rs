use super::action::ToolAction;
use super::capture::{disconnect, expire_if_due, finish, try_begin, LEASE_DURATION};
use std::time::{Duration, Instant};
use ultrass_platform::{ipc, single_instance};

#[test]
fn parse_tool_actions() {
    for (name, action) in [("snip", ToolAction::Snip), ("fullscreen", ToolAction::Fullscreen), ("dashboard", ToolAction::Dashboard), ("editor", ToolAction::Editor { file: None })] {
        assert_eq!(ToolAction::parse_cli(&[name.into()]), Ok(action));
    }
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
