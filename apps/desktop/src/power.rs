//! An idle host may turn off its monitor. Only an authorized desktop session
//! requests display power. Dropping the guard also handles async cancellation.
#[cfg(windows)]
pub struct Awake(std::sync::mpsc::Sender<()>);

#[cfg(windows)]
impl Awake {
    pub fn request(display: bool) -> Option<Self> {
        use windows_sys::Win32::System::Power::*;
        // Execution state belongs to a thread. A Tokio future can migrate.
        let (stop, wait) = std::sync::mpsc::channel();
        let (ready, started) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("gdesk-power".into())
            .spawn(move || unsafe {
                let flags = ES_CONTINUOUS
                    | ES_SYSTEM_REQUIRED
                    | if display { ES_DISPLAY_REQUIRED } else { 0 };
                let ok = SetThreadExecutionState(flags) != 0;
                if ready.send(ok).is_ok() && ok {
                    let _ = wait.recv();
                }
                SetThreadExecutionState(ES_CONTINUOUS);
            })
            .ok()?;
        started.recv().ok()?.then_some(Self(stop))
    }
}

#[cfg(windows)]
impl Drop for Awake {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[cfg(target_os = "macos")]
pub struct Awake(u32);

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn uh_awake(display: bool) -> u32;
    fn uh_release_power(id: u32);
}

#[cfg(target_os = "macos")]
impl Awake {
    pub fn request(display: bool) -> Option<Self> {
        let id = unsafe { uh_awake(display) };
        (id != 0).then_some(Self(id))
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        unsafe { uh_release_power(self.0) }
    }
}
