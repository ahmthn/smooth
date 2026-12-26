pub mod clipboard;
pub mod icons;
pub mod ipc;
pub mod shell_helpers;
pub mod single_instance;
pub mod sound;
pub mod wallpaper;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("Windows hatası: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("IO hatası: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Message(String),
}
