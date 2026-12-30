//! Versioned IPC protocol shared between Smooth Shell and `smooth.exe --tool`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ToolAction {
    Snip,
    Fullscreen,
    Window {
        #[serde(default)]
        hwnd: isize,
    },
    Scroll,
    Ocr,
    ColorPicker,
    Editor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<PathBuf>,
    },
    Dashboard,
}

impl ToolAction {
    pub fn is_capture(&self) -> bool {
        matches!(
            self,
            Self::Snip
                | Self::Fullscreen
                | Self::Window { .. }
                | Self::Scroll
                | Self::Ocr
                | Self::ColorPicker
        )
    }

    pub fn cli_args(&self) -> Vec<String> {
        match self {
            Self::Snip => vec!["--tool".into(), "snip".into()],
            Self::Fullscreen => vec!["--tool".into(), "fullscreen".into()],
            Self::Window { hwnd } if *hwnd != 0 => vec![
                "--tool".into(),
                "window".into(),
                "--hwnd".into(),
                hwnd.to_string(),
            ],
            Self::Window { .. } => vec!["--tool".into(), "window".into()],
            Self::Scroll => vec!["--tool".into(), "scroll".into()],
            Self::Ocr => vec!["--tool".into(), "ocr".into()],
            Self::ColorPicker => vec!["--tool".into(), "color".into()],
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
            return Err("missing tool action (expected: snip, fullscreen, window, scroll, ocr, color, editor, dashboard)".into());
        };
        match first {
            "snip" | "fullscreen" | "scroll" | "ocr" | "color" | "dashboard" => {
                if args.len() > 1 {
                    return Err(format!("unexpected extra argument for {first}: {}", args[1]));
                }
                Ok(match first {
                    "snip" => Self::Snip,
                    "fullscreen" => Self::Fullscreen,
                    "scroll" => Self::Scroll,
                    "ocr" => Self::Ocr,
                    "color" => Self::ColorPicker,
                    _ => Self::Dashboard,
                })
            }
            "window" => {
                if args.len() == 1 {
                    return Ok(Self::Window { hwnd: 0 });
                }
                if args.len() == 3 && args[1] == "--hwnd" {
                    let hwnd = args[2]
                        .parse::<isize>()
                        .map_err(|_| format!("invalid --hwnd value: {}", args[2]))?;
                    return Ok(Self::Window { hwnd });
                }
                Err("usage: smooth --tool window [--hwnd <id>]".into())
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
                "unknown tool action '{other}' (expected: snip, fullscreen, window, scroll, ocr, color, editor, dashboard)"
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
            ToolAction::Window { hwnd } => Self::CaptureActiveWindow { target_hwnd: hwnd },
            ToolAction::Scroll => Self::StartScrollingCapture,
            ToolAction::Ocr => Self::StartOcrSnip,
            ToolAction::ColorPicker => Self::OpenColorPicker,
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

/// Semantic category for Smooth Pill notifications sent by the tool process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    #[default]
    Info,
    Success,
    Warning,
    Error,
    Color,
    Countdown,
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
    CaptureRenew {
        id: u64,
    },
    CaptureFinished {
        id: u64,
    },
    CaptureFailed {
        id: u64,
        reason: String,
    },
    SettingsChanged,
    Notify {
        id: u64,
        title: String,
        detail: String,
        #[serde(default)]
        kind: NoticeKind,
        #[serde(default)]
        duration_ms: u32,
    },
    ClearToast {
        id: u64,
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
    fn cli_roundtrips_all_actions() {
        let cases = [
            ToolAction::Snip,
            ToolAction::Fullscreen,
            ToolAction::Window { hwnd: 0 },
            ToolAction::Window { hwnd: 123456 },
            ToolAction::Scroll,
            ToolAction::Ocr,
            ToolAction::ColorPicker,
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
        for msg in [
            CaptureMessage::prepare(7, 1234),
            CaptureMessage::CaptureRenew { id: 7 },
            CaptureMessage::CaptureFinished { id: 7 },
            CaptureMessage::SettingsChanged,
            CaptureMessage::Notify {
                id: 9,
                title: "Metin (OCR)".into(),
                detail: "42 karakter kopyalandı.".into(),
                kind: NoticeKind::Success,
                duration_ms: 2600,
            },
            CaptureMessage::ClearToast { id: 9 },
        ] {
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<CaptureMessage>(&json).unwrap(), msg);
        }
        let minimal = r#"{"msg":"notify","id":3,"title":"Test","detail":"Ok"}"#;
        assert_eq!(
            serde_json::from_str::<CaptureMessage>(minimal).unwrap(),
            CaptureMessage::Notify {
                id: 3,
                title: "Test".into(),
                detail: "Ok".into(),
                kind: NoticeKind::Info,
                duration_ms: 0,
            }
        );
    }
}
