//! Workers own their WinRT apartment and send only plain data to the UI.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

pub fn active_jobs() -> usize {
    ACTIVE.load(Ordering::Acquire)
}

pub struct Job<T>(Receiver<Result<T, String>>);

impl<T> Job<T> {
    pub fn poll(&self) -> Option<Result<T, String>> {
        match self.0.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("Arka plan işlemi durdu.".into())),
        }
    }
}

struct WakeUi(u32);
impl Drop for WakeUi {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Release);
        unsafe {
            let _ = PostThreadMessageW(self.0, WM_NULL, Default::default(), Default::default());
        }
    }
}

pub fn spawn<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Job<T> {
    let (tx, rx) = channel();
    ACTIVE.fetch_add(1, Ordering::Relaxed);
    let wake = WakeUi(unsafe { GetCurrentThreadId() });
    let _ = std::thread::Builder::new()
        .name("UltraSS worker".into())
        .spawn(move || {
            let _wake = wake;
            let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| Err("Arka plan işlemi başarısız oldu.".into()));
            if initialized {
                unsafe {
                    RoUninitialize();
                }
            }
            let _ = tx.send(result);
        });
    Job(rx)
}

pub fn copy_text(text: String) -> Job<String> {
    spawn(move || {
        ultrass_platform::clipboard::copy_text(&text).map_err(|e| e.to_string())?;
        Ok(text)
    })
}
