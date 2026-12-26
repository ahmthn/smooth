use super::action::ToolAction;
use std::process::Command;
use ultrass_platform::ipc;
use ultrass_protocol::ToolCommand;

/// Launches or forwards to `smooth.exe --tool` on a background thread so
/// Smooth Shell's UI thread never blocks on pipe I/O or process creation.
pub fn spawn(action: ToolAction) {
    let data_dir = smooth_platform::util::data_dir();
    std::thread::spawn(move || {
        ultrass_storage::set_data_root(data_dir);
        let pipe = ipc::tool_ui_pipe_name();
        let cmd = ToolCommand::from_action(action.clone());
        if ipc::try_send_tool_command_once(&pipe, &cmd) {
            return;
        }
        if let Err(e) = std::env::current_exe().and_then(|exe| Command::new(exe).args(action.cli_args()).spawn()) {
            eprintln!("Smooth aracı başlatılamadı: {e}");
        }
    });
}
