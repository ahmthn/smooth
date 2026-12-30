use crate::jobs::{Link, Msg};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use ultrass_platform::ipc;
use ultrass_protocol::CaptureMessage;

pub struct BrokerHandle {
    stop: ipc::PipeStop,
}

impl Drop for BrokerHandle {
    fn drop(&mut self) {
        self.stop.signal();
    }
}

pub fn start(link: Link) -> BrokerHandle {
    ultrass_storage::set_data_root(smooth_platform::util::data_dir());
    let pipe_name = ipc::tool_shell_pipe_name();
    let stop = ipc::PipeStop::new();
    let handle = BrokerHandle { stop: stop.clone() };

    std::thread::spawn(move || {
        let handler = Arc::new(move |message: CaptureMessage, client_pid: u32| {
            let clamp_str = |s: String, max: usize| -> String { s.chars().take(max).collect() };
            let response = match message {
                CaptureMessage::PrepareCapture { id, .. } => {
                    if client_pid == 0 {
                        CaptureMessage::CaptureFailed { id, reason: "İstemci kimliği doğrulanamadı".into() }
                    } else {
                        let (tx, rx) = mpsc::sync_channel(1);
                        link.send(Msg::ToolPrepare { id, pid: client_pid, reply: tx });
                        rx.recv_timeout(Duration::from_millis(1200)).unwrap_or_else(|_| CaptureMessage::CaptureFailed { id, reason: "Smooth yanıt vermedi".into() })
                    }
                }
                CaptureMessage::CaptureRenew { id } => {
                    if client_pid == 0 {
                        CaptureMessage::CaptureFailed { id, reason: "İstemci kimliği doğrulanamadı".into() }
                    } else {
                        let (tx, rx) = mpsc::sync_channel(1);
                        link.send(Msg::ToolRenew { id, pid: client_pid, reply: tx });
                        rx.recv_timeout(Duration::from_millis(800)).unwrap_or_else(|_| CaptureMessage::CaptureFailed { id, reason: "Lease yenilenemedi".into() })
                    }
                }
                CaptureMessage::CaptureFinished { id } => {
                    if client_pid != 0 {
                        link.send(Msg::ToolFinished { id, pid: client_pid });
                    }
                    CaptureMessage::CaptureReady { id }
                }
                CaptureMessage::SettingsChanged => {
                    link.send(Msg::ToolSettingsChanged);
                    CaptureMessage::CaptureReady { id: 0 }
                }
                CaptureMessage::Notify { id, title, detail, kind, duration_ms } => {
                    link.send(Msg::ToolNotify {
                        id,
                        title: clamp_str(title, 120),
                        detail: clamp_str(detail, 240),
                        kind,
                        duration_ms: duration_ms.min(30_000),
                    });
                    CaptureMessage::CaptureReady { id }
                }
                CaptureMessage::ClearToast { id } => {
                    link.send(Msg::ToolClearToast { id });
                    CaptureMessage::CaptureReady { id }
                }
                _ => CaptureMessage::CaptureFailed { id: 0, reason: "Unsupported message".into() },
            };
            (response, true)
        });
        ipc::serve_json_pipe::<CaptureMessage, CaptureMessage, _>(pipe_name, stop, handler);
    });
    handle
}
