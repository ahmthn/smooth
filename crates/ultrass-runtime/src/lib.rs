//! On-demand Smooth Glass tool UI runtime (`smooth.exe --tool <action>`).
//! Runs in an isolated child process so heavy capture/super-res/editor buffers
//! never bloat or crash Smooth Shell, and exits ~2s after all windows close.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use ultrass_platform::ipc::{
    pipe_exists, send_capture_message, send_tool_command, serve_json_pipe, tool_shell_pipe_name,
    tool_ui_pipe_name, PipeStop,
};
use ultrass_platform::single_instance::{CaptureGuard, ToolInstanceGuard};
use ultrass_protocol::{CaptureMessage, NoticeKind, ToolAction, ToolCommand, ToolResponse};
use ultrass_storage::{set_data_root, Settings};
use ultrass_ui::capture_controller::{CaptureController, CaptureCoordinator, CapturePermit, Request};
use ultrass_ui::compositor::UiRuntime;
use ultrass_ui::dashboard::{drain_dash_events, DashboardWindow};
use ultrass_ui::pin_window::has_open_pin_windows;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::*;

const IDLE_GRACE: Duration = Duration::from_secs(2);
const PREPARE_TIMEOUT: Duration = Duration::from_millis(1500);
const RENEW_INTERVAL: Duration = Duration::from_secs(2);
const RENEW_TIMEOUT: Duration = Duration::from_millis(600);
const FINISH_TIMEOUT: Duration = Duration::from_millis(400);

static NEXT_CAPTURE_ID: AtomicU64 = AtomicU64::new(1);

/// Coordinates overlay hiding and Pill notifications with Smooth Shell over its scoped named pipe.
/// Spawns a lightweight 2s heartbeat while the permit is held (e.g. during scrolling capture)
/// and sends `CaptureFinished` on drop.
struct ShellCaptureCoordinator {
    shell_pipe: String,
    shell_expected: bool,
    notify_tx: Mutex<mpsc::Sender<CaptureMessage>>,
}

impl ShellCaptureCoordinator {
    fn new(shell_expected: bool) -> Self {
        let shell_pipe = tool_shell_pipe_name();
        let (tx, rx) = mpsc::channel::<CaptureMessage>();
        let pipe = shell_pipe.clone();
        std::thread::spawn(move || {
            while let Ok(msg) = rx.recv() {
                let _ = send_capture_message(&pipe, &msg, FINISH_TIMEOUT);
            }
        });
        Self {
            shell_pipe,
            shell_expected,
            notify_tx: Mutex::new(tx),
        }
    }
}

impl CaptureCoordinator for ShellCaptureCoordinator {
    fn handles_notifications(&self) -> bool {
        true
    }

    fn notify(
        &self,
        id: u64,
        title: &str,
        detail: &str,
        kind: NoticeKind,
        duration_ms: u32,
    ) -> bool {
        if !self.handles_notifications() {
            return false;
        }
        if let Ok(tx) = self.notify_tx.lock() {
            let _ = tx.send(CaptureMessage::Notify {
                id,
                title: title.to_string(),
                detail: detail.to_string(),
                kind,
                duration_ms,
            });
        }
        true
    }

    fn clear_toast(&self, id: u64) {
        if !self.handles_notifications() {
            return;
        }
        if let Ok(tx) = self.notify_tx.lock() {
            let _ = tx.send(CaptureMessage::ClearToast { id });
        }
    }

    fn prepare(&self) -> Result<CapturePermit, String> {
        let pipe_up = pipe_exists(&self.shell_pipe);
        if !pipe_up {
            if self.shell_expected {
                return Err("Smooth pencere koordinasyonu yanıt vermedi.".into());
            }
            return Ok(CapturePermit::noop());
        }

        let id = NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed);
        let pid = unsafe { GetCurrentProcessId() };
        let req = CaptureMessage::prepare(id, pid);
        match send_capture_message(&self.shell_pipe, &req, PREPARE_TIMEOUT) {
            Some(CaptureMessage::CaptureReady { id: ack }) if ack == id => {
                let stop_hb = Arc::new(AtomicBool::new(false));
                let stop_hb_bg = stop_hb.clone();
                let hb_pipe = self.shell_pipe.clone();
                std::thread::spawn(move || {
                    let mut elapsed = Duration::ZERO;
                    while !stop_hb_bg.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(100));
                        if stop_hb_bg.load(Ordering::Relaxed) {
                            break;
                        }
                        elapsed += Duration::from_millis(100);
                        if elapsed >= RENEW_INTERVAL {
                            elapsed = Duration::ZERO;
                            match send_capture_message(
                                &hb_pipe,
                                &CaptureMessage::CaptureRenew { id },
                                RENEW_TIMEOUT,
                            ) {
                                Some(CaptureMessage::CaptureReady { id: ack }) if ack == id => {}
                                _ => {
                                    // Lease lost; stop renewing so we do not spam or hide failure.
                                    break;
                                }
                            }
                        }
                    }
                });
                let pipe = self.shell_pipe.clone();
                Ok(CapturePermit::with_cleanup(move || {
                    stop_hb.store(true, Ordering::Relaxed);
                    let _ = send_capture_message(
                        &pipe,
                        &CaptureMessage::CaptureFinished { id },
                        FINISH_TIMEOUT,
                    );
                }))
            }
            Some(CaptureMessage::Busy) => Err("Başka bir ekran yakalama işlemi sürüyor.".into()),
            Some(CaptureMessage::CaptureFailed { reason, .. }) => Err(reason),
            _ => Err("Smooth çubuğu gizlenemedi (zaman aşımı).".into()),
        }
    }
}

fn reserve(cmd: ToolCommand) -> Option<(ToolCommand, Option<CaptureGuard>)> {
    let guard = if cmd.is_capture() {
        Some(CaptureGuard::acquire()?)
    } else {
        None
    };
    Some((cmd, guard))
}

/// Entry point invoked by `smooth.exe --tool <action>`.
/// `data_root` is Smooth's data directory; `shell_running` indicates whether Smooth Shell
/// is currently active for the same data root.
pub fn run_tool_action(data_root: PathBuf, action: ToolAction, shell_running: bool) -> i32 {
    set_data_root(data_root);
    let initial_cmd = ToolCommand::from_action(action);

    // If a tool UI process is already running for this scope, forward the command to it.
    let ui_pipe = tool_ui_pipe_name();
    let Some(_instance_guard) = ToolInstanceGuard::acquire() else {
        let _ = send_tool_command(&ui_pipe, &initial_cmd, Duration::from_millis(800));
        return 0;
    };

    let Some(first) = reserve(initial_cmd) else {
        return 0;
    };
    let Ok(rt) = UiRuntime::new() else {
        return 1;
    };

    let incoming = Arc::new(Mutex::new(vec![first]));
    let incoming_bg = incoming.clone();
    let main_tid = unsafe { GetCurrentThreadId() };
    let stop_pipe = PipeStop::new();
    let stop_bg = stop_pipe.clone();

    std::thread::spawn(move || {
        serve_json_pipe::<ToolCommand, ToolResponse, _>(
            ui_pipe,
            stop_bg,
            Arc::new(move |cmd: ToolCommand, _client_pid: u32| {
                let stop = matches!(cmd, ToolCommand::CloseUi);
                if cmd.is_capture() && CaptureGuard::busy() {
                    return (ToolResponse::Busy, true);
                }
                if let Some(entry) = reserve(cmd) {
                    if let Ok(mut q) = incoming_bg.lock() {
                        q.push(entry);
                    }
                    unsafe {
                        let _ = PostThreadMessageW(
                            main_tid,
                            WM_NULL,
                            Default::default(),
                            Default::default(),
                        );
                    }
                    (ToolResponse::Ok, !stop)
                } else {
                    (ToolResponse::Busy, true)
                }
            }),
        );
    });

    let mut dashboard: Option<Rc<RefCell<DashboardWindow>>> = None;
    let coordinator = Arc::new(ShellCaptureCoordinator::new(shell_running));
    let mut controller = CaptureController::with_coordinator(&rt.gfx, coordinator);
    let mut idle_since: Option<Instant> = None;
    let mut force_exit = false;

    let open_or_focus_dash = |dash: &mut Option<Rc<RefCell<DashboardWindow>>>| {
        if let Some(d) = dash.as_ref() {
            d.borrow().bring_to_front();
        } else if let Ok(d) = DashboardWindow::open(&rt.gfx, Settings::load_default()) {
            *dash = Some(d.into_live());
        }
    };

    let mut msg = MSG::default();

    loop {
        let cmds = incoming
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();

        for (cmd, guard) in cmds {
            idle_since = None;
            if cmd.is_capture() {
                controller.start(Request::Capture(cmd), dashboard.as_ref(), guard);
                continue;
            }
            match cmd {
                ToolCommand::ShowDashboard => open_or_focus_dash(&mut dashboard),
                ToolCommand::OpenEditor { file } => {
                    controller.open_editor(file, dashboard.as_ref());
                }
                ToolCommand::ShowToast { title, detail } => controller.notify(&title, &detail),
                ToolCommand::ReloadSettings => {
                    if let Some(d) = dashboard.as_ref() {
                        let mut d = d.borrow_mut();
                        d.settings = Settings::load_default();
                        d.paint();
                    }
                }
                ToolCommand::CloseUi => force_exit = true,
                ToolCommand::Ping => {}
                _ => {}
            }
        }

        for ev in drain_dash_events() {
            if let Some(d) = dashboard.as_ref() {
                d.borrow_mut().handle_event(ev);
                let dirty = {
                    let mut dm = d.borrow_mut();
                    let was = dm.settings_dirty;
                    dm.settings_dirty = false;
                    was
                };
                if dirty {
                    let pipe = tool_shell_pipe_name();
                    std::thread::spawn(move || {
                        for attempt in 0..3 {
                            if pipe_exists(&pipe)
                                && matches!(
                                    send_capture_message(
                                        &pipe,
                                        &CaptureMessage::SettingsChanged,
                                        FINISH_TIMEOUT,
                                    ),
                                    Some(CaptureMessage::CaptureReady { .. })
                                )
                            {
                                return;
                            }
                            if attempt < 2 {
                                std::thread::sleep(Duration::from_millis(250));
                            }
                        }
                    });
                }
                let request = d.borrow_mut().pending.take();
                if let Some(request) = request {
                    if matches!(request, Request::OpenEditor) {
                        controller.open_editor(None, Some(d));
                        d.borrow_mut().paint();
                    } else {
                        controller.start(request, Some(d), None);
                    }
                }
            }
        }

        if let Some(d) = dashboard.as_ref() {
            if d.borrow().should_close {
                dashboard = None;
                rt.gfx.trim();
            }
        }
        controller.poll(dashboard.as_ref());

        if force_exit {
            break;
        }

        let any_open = dashboard.is_some() || controller.active() || has_open_pin_windows();
        let timeout = if any_open {
            idle_since = None;
            if controller.active() {
                150
            } else {
                u32::MAX
            }
        } else {
            let started = *idle_since.get_or_insert_with(Instant::now);
            if started.elapsed() >= IDLE_GRACE {
                if incoming.lock().is_ok_and(|q| !q.is_empty()) {
                    continue;
                }
                break;
            }
            IDLE_GRACE.saturating_sub(started.elapsed()).as_millis() as u32
        };

        unsafe {
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break;
                }
                controller.message(&msg, dashboard.as_ref());
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            } else {
                MsgWaitForMultipleObjectsEx(None, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }

    stop_pipe.signal();

    drop(dashboard);
    drop(controller);
    rt.shutdown();
    0
}
