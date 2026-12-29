//! A local, opt-in event for consumers that need to distinguish GDesk's
//! explicit remote lock requests from ordinary Windows session locks.
//! The Windows lock itself is never conditional on successful event writing.
use serde::Serialize;
use std::{fs, io::{self, Write}, path::{Path, PathBuf}, time::{SystemTime, UNIX_EPOCH}};
use windows_sys::Win32::System::{RemoteDesktop::ProcessIdToSessionId, SystemInformation::GetTickCount64, Threading::GetCurrentProcessId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Event {
    version: u8,
    session_id: u32,
    utc_ms: u64,
    uptime_ms: u64,
    id: String,
    source: &'static str,
}

// Consumers opt in by creating this directory. No extra process, registry
// hooks, network traffic, or input collection on machines without consumers.
pub(crate) struct Attempt {
    path: PathBuf,
    id: String,
}
impl Attempt {
    pub(crate) fn begin(source: &'static str) -> Option<Self> {
        let dir = crate::service::data_dir().join("lock-events");
        // Do not emit remote events when already locked, or from session zero.
        if !dir.is_dir() || crate::desktop::app_desktop_state() != protocol::app_window::DesktopState::Ready {
            return None;
        }
        let mut session_id = 0;
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) } == 0 || session_id == 0 {
            return None;
        }
        let utc_ms = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()?;
        let uptime_ms = unsafe { GetTickCount64() };
        let event = Event { version: 1, session_id, utc_ms, uptime_ms,
            id: format!("{:016x}", rand::random::<u64>()), source };
        Self::publish(&dir, &event).ok()
    }
    fn publish(dir: &Path, event: &Event) -> io::Result<Self> {
        let path = dir.join(format!("remote-lock-{}.json", event.session_id));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, event)?;
        tmp.flush()?;
        tmp.persist(&path).map_err(|e| e.error)?;
        Ok(Self { path, id: event.id.clone() })
    }
    // Only cancel our own failed request, never an unrelated event.
    pub(crate) fn cancel(self) {
        if let Ok(bytes) = fs::read(&self.path) {
            if serde_json::from_slice::<serde_json::Value>(&bytes).ok()
                .and_then(|v| v.get("id").and_then(|id| id.as_str()).map(str::to_owned))
                .as_deref() == Some(self.id.as_str()) {
                let _ = fs::remove_file(self.path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_lock_events_replace_and_cancel_only_own_request() {
        let dir = tempfile::tempdir().unwrap();
        let mut event = Event { version: 1, session_id: 4, utc_ms: 1234,
            uptime_ms: 42, id: "first".into(), source: "disconnect" };
        let first = Attempt::publish(dir.path(), &event).unwrap();
        event.id = "second".into();
        event.source = "remote_shortcut";
        let second = Attempt::publish(dir.path(), &event).unwrap();
        first.cancel();
        let data = fs::read(&second.path).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(value["source"], "remote_shortcut");
        assert_eq!(value["session_id"], 4);
        assert_eq!(value["id"], "second");
        second.cancel();
        assert!(!dir.path().join("remote-lock-4.json").exists());
    }
}
