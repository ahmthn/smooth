//! Versioned IPC protocol shared between Smooth Shell and `smooth.exe --tool`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ToolAction {
    Snip,
    Fullscreen,
    Editor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<PathBuf>,
    },
    Dashboard,
}

impl ToolAction {
    pub fn is_capture(&self) -> bool {
        matches!(self, Self::Snip | Self::Fullscreen)
    }

    pub fn cli_args(&self) -> Vec<String> {
        match self {
            Self::Snip => vec!["--tool".into(), "snip".into()],
            Self::Fullscreen => vec!["--tool".into(), "fullscreen".into()],
            Self::Editor { file: Some(path) } => vec![
                "--tool".into(),
                "editor".into(),
                "--file".into(),
                path.to_string_lossy().into_owned(),
            ],
            Self::Editor { file: None } => vec!["--tool".into(), "editor".into()],
            Self::Dashboard => vec!["--tool".into(), "dashboard".into()],
        }
    }

    pub fn parse_cli(args: &[String]) -> Result<Self, String> {
        let Some(first) = args.first().map(|s| s.as_str()) else {
            return Err("missing tool action (expected: snip, fullscreen, editor, dashboard)".into());
        };
        match first {
            "snip" => {
                if args.len() > 1 {
                    return Err(format!("unexpected extra argument for snip: {}", args[1]));
                }
                Ok(Self::Snip)
            }
            "fullscreen" => {
                if args.len() > 1 {
                    return Err(format!(
                        "unexpected extra argument for fullscreen: {}",
                        args[1]
                    ));
                }
                Ok(Self::Fullscreen)
            }
            "dashboard" => {
                if args.len() > 1 {
                    return Err(format!(
                        "unexpected extra argument for dashboard: {}",
                        args[1]
                    ));
                }
                Ok(Self::Dashboard)
            }
            "editor" => {
                if args.len() == 1 {
                    return Ok(Self::Editor { file: None });
                }
                if args.len() == 3 && args[1] == "--file" {
                    let p = PathBuf::from(&args[2]);
                    if p.as_os_str().is_empty() {
                        return Err("--file path cannot be empty".into());
                    }
                    return Ok(Self::Editor { file: Some(p) });
                }
                Err("usage: smooth --tool editor [--file <path>]".into())
            }
            other => Err(format!(
                "unknown tool action '{other}' (expected: snip, fullscreen, editor, dashboard)"
            )),
        }
    }
}

/// Commands delivered to the on-demand `smooth.exe --tool` UI process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ToolCommand {
    ShowDashboard,
    StartRegionSnip,
    StartOcrSnip,
    StartScrollingCapture,
    OpenColorPicker,
    CaptureFullscreen,
    CaptureActiveWindow {
        #[serde(default)]
        target_hwnd: isize,
    },
    OpenEditor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<PathBuf>,
    },
    ShowToast {
        title: String,
        detail: String,
    },
    ReloadSettings,
    CloseUi,
    Ping,
}

impl ToolCommand {
    pub fn from_action(action: ToolAction) -> Self {
        match action {
            ToolAction::Snip => Self::StartRegionSnip,
            ToolAction::Fullscreen => Self::CaptureFullscreen,
            ToolAction::Editor { file } => Self::OpenEditor { file },
            ToolAction::Dashboard => Self::ShowDashboard,
        }
    }

    pub fn is_capture(&self) -> bool {
        matches!(
            self,
            Self::StartRegionSnip
                | Self::StartOcrSnip
                | Self::StartScrollingCapture
                | Self::CaptureFullscreen
                | Self::CaptureActiveWindow { .. }
                | Self::OpenColorPicker
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "res", rename_all = "snake_case")]
pub enum ToolResponse {
    Ok,
    Busy,
    Error { message: String },
}

/// Overlay visibility coordination protocol between the tool process and Smooth Shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "msg", rename_all = "snake_case")]
pub enum CaptureMessage {
    PrepareCapture {
        #[serde(default = "default_version")]
        version: u32,
        id: u64,
        pid: u32,
    },
    CaptureReady {
        id: u64,
    },
    CaptureFinished {
        id: u64,
    },
    CaptureFailed {
        id: u64,
        reason: String,
    },
    Busy,
}

fn default_version() -> u32 {
    PROTOCOL_VERSION
}

impl CaptureMessage {
    pub fn prepare(id: u64, pid: u32) -> Self {
        Self::PrepareCapture {
            version: PROTOCOL_VERSION,
            id,
            pid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_roundtrips_all_mvp_actions() {
        let cases = [
            ToolAction::Snip,
            ToolAction::Fullscreen,
            ToolAction::Dashboard,
            ToolAction::Editor { file: None },
            ToolAction::Editor {
                file: Some(PathBuf::from(r"C:\Temp\shot.png")),
            },
        ];
        for action in cases {
            let cli = action.cli_args();
            assert_eq!(cli[0], "--tool");
            let parsed = ToolAction::parse_cli(&cli[1..]).unwrap();
            assert_eq!(parsed, action);
        }
    }

    #[test]
    fn capture_message_roundtrips() {
        let prep = CaptureMessage::prepare(7, 1234);
        let json = serde_json::to_string(&prep).unwrap();
        assert_eq!(serde_json::from_str::<CaptureMessage>(&json).unwrap(), prep);
    }
}
