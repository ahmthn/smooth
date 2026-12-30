//! The mobile hotspot of Windows, which shares the connection that is in use.
use windows::Networking::Connectivity::NetworkInformation;
use windows::Networking::NetworkOperators::{NetworkOperatorTetheringManager as Manager, TetheringOperationStatus, TetheringOperationalState as State};

pub const PAGE: &str = "ms-settings:network-mobilehotspot";

/// Snapshot of Windows mobile hotspot state for the quick-settings tile.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HotspotState {
    /// Confirmed Windows state (`None` when hotspot cannot be used here).
    pub enabled: Option<bool>,
    /// Target state while a user-initiated switch is in flight.
    pub pending: Option<bool>,
    /// Number of connected clients while hotspot is on.
    pub clients: Option<u32>,
    /// Access point SSID while hotspot is on.
    pub ssid: Option<String>,
    /// Whether Windows reports an ongoing transition.
    pub transitioning: bool,
}

impl HotspotState {
    /// Visual on/off state, reflecting an in-flight target immediately.
    pub fn active(&self) -> bool {
        self.pending.unwrap_or(self.enabled == Some(true))
    }
    /// Whether a switch or OS transition is currently in progress.
    pub fn busy(&self) -> bool {
        self.pending.is_some() || self.transitioning
    }
    /// Apply a fresh reading from Windows without clobbering an active in-flight target.
    pub fn apply(&mut self, reading: Reading) {
        match reading {
            Reading::Unavailable => {
                self.enabled = None;
                self.clients = None;
                self.ssid = None;
                self.transitioning = false;
            }
            Reading::Off => {
                self.enabled = Some(false);
                self.clients = None;
                self.ssid = None;
                self.transitioning = false;
            }
            Reading::On { clients, ssid } => {
                self.enabled = Some(true);
                self.clients = clients;
                self.ssid = ssid;
                self.transitioning = false;
            }
            Reading::InTransition => {
                self.transitioning = true;
            }
        }
    }
}

/// Raw reading from `NetworkOperatorTetheringManager`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    Unavailable,
    Off,
    On { clients: Option<u32>, ssid: Option<String> },
    InTransition,
}

fn manager() -> Option<Manager> {
    Manager::CreateFromConnectionProfile(&NetworkInformation::GetInternetConnectionProfile().ok()?).ok()
}

/// Read the current hotspot state. Client count and SSID are queried only while active.
pub fn read() -> Reading {
    let Some(m) = manager() else { return Reading::Unavailable };
    match m.TetheringOperationalState().ok() {
        Some(State::Off) => Reading::Off,
        Some(State::On) => {
            let clients = m.ClientCount().ok();
            let ssid = m.GetCurrentAccessPointConfiguration().ok().and_then(|c| c.Ssid().ok()).map(|s| s.to_string()).filter(|s| !s.is_empty());
            Reading::On { clients, ssid }
        }
        Some(State::InTransition) => Reading::InTransition,
        _ => Reading::Unavailable,
    }
}

/// Whether that worked. It takes a few seconds, so callers should run it off the network loop thread.
pub fn switch(on: bool) -> bool {
    let done = || {
        let m = manager()?;
        let a = if on { m.StartTetheringAsync() } else { m.StopTetheringAsync() };
        a.ok()?.join().ok()?.Status().ok()
    };
    done() == Some(TetheringOperationStatus::Success)
}
