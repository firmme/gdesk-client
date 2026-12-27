//! Scoped, reference-counted lease for a global macOS Dock preference.
//! Never restart Dock. Persist rollback before sending the native shortcut.
use std::{sync::Mutex,time::{Duration,Instant}};
use crate::layout_journal::Lease;

const KIND:&str="mac-dock";
unsafe extern "C" {
    fn gd_dock_autohide()->i32;
}

pub(super) fn read()->Option<bool>{
    match unsafe{gd_dock_autohide()}{0=>Some(false),1=>Some(true),_=>None}
}

fn set(wanted:bool)->bool {
    match read(){Some(value) if value==wanted=>return true,Some(_)=>(),None=>return false}
    if super::app_desktop_state()!=protocol::app_window::DesktopState::Ready || !crate::service::accessibility(){return false;}
    // The existing native keyboard worker emits explicit modifier releases.
    // Flag-only events can leave the combined session modifier state stuck.
    let (worker,blocked,_)=super::InputWorker::spawn();
    for (key,down) in [(18,true),(91,true),(68,true),(68,false),(91,false),(18,false)] {
        worker.send(super::InputCmd::Action(super::Action::Key(key,down)));
        std::thread::sleep(Duration::from_millis(15));
    }
    drop(worker);
    if *blocked.borrow(){return false;}
    let deadline=Instant::now()+Duration::from_millis(1200);
    loop {
        if read()==Some(wanted) {return true;}
        if Instant::now()>=deadline {return false;}
        std::thread::sleep(Duration::from_millis(60));
    }
}

#[derive(serde::Serialize,serde::Deserialize)]
struct Original {auto_hide:bool}
impl Original {fn restore(self)->bool {set(self.auto_hide)}}

#[derive(Default)]
struct State {owners:usize,rollback:Option<Lease>}
static STATE:Mutex<State>=Mutex::new(State{owners:0,rollback:None});

fn recover_orphans()->bool {crate::layout_journal::recover(KIND,Original::restore)}
pub(super) fn recover()->bool {
    let state=STATE.lock().unwrap_or_else(|e|e.into_inner());
    state.owners!=0 || recover_orphans()
}

pub(super) struct AutoHide;
impl AutoHide {
    pub(super) fn acquire()->Self {
        let mut state=STATE.lock().unwrap_or_else(|e|e.into_inner());
        if state.owners==0 {
            // Resolve an abandoned lease before sampling the original state.
            // If locked/permissions prevent recovery, leave it for the regular
            // recovery scan rather than recording the temporary setting as original.
            if recover_orphans() && read()==Some(false) {
                match Lease::save(KIND,&Original{auto_hide:false}) {
                    Ok(lease)=>{
                        state.rollback=Some(lease);
                        if !set(true){eprintln!("GDesk: Dock auto-hide could not be confirmed; preserving rollback");}
                    }
                    Err(error)=>eprintln!("GDesk: Dock rollback journal unavailable: {error:#}"),
                }
            }
        }
        state.owners+=1;
        Self
    }
}
impl Drop for AutoHide {
    fn drop(&mut self) {
        let mut state=STATE.lock().unwrap_or_else(|e|e.into_inner());
        state.owners-=1;
        if state.owners==0 && let Some(lease)=state.rollback.take() {
            if set(false) {lease.clear();}
            else {eprintln!("GDesk: Dock restoration delayed; will retry from journal");}
            // If the desktop is locked or the process crashes, the unlocked
            // journal is replayed after login/unlock by the existing scanner.
        }
    }
}

#[test]
#[ignore="temporarily changes and restores actual macOS Dock preference; requires unlocked accessibility-authorized Mac"]
fn real_dock_lease_roundtrip()->anyhow::Result<()> {
    anyhow::ensure!(recover(),"orphaned Dock rollback unavailable");
    let original=read().ok_or_else(||anyhow::anyhow!("Dock preference unavailable"))?;
    let first=AutoHide::acquire();
    anyhow::ensure!(read()==Some(true),"Dock auto-hide could not be activated");
    let second=AutoHide::acquire();
    drop(first);
    anyhow::ensure!(read()==Some(true),"first release restored another active owner");
    drop(second);
    anyhow::ensure!(read()==Some(original),"last release failed to restore original Dock setting");
    if !original {
        // Simulate a user who already uses auto-hide. Keep a separate rollback
        // lease for this real test so failures cannot leave their setting altered.
        let cleanup=Lease::save(KIND,&Original{auto_hide:false})?;
        anyhow::ensure!(set(true),"could not prepare already-auto-hidden test state");
        let owner=AutoHide::acquire();drop(owner);
        let preserved=read()==Some(true);
        if set(false){cleanup.clear();}else{anyhow::bail!("test state restoration failed");}
        anyhow::ensure!(preserved,"an already-auto-hidden Dock was incorrectly changed on exit");
    }
    Ok(())
}

#[test]
#[ignore="uses a separate authorized test process to simulate abrupt termination; restores actual Dock preference"]
fn real_dock_lease_process_loss()->anyhow::Result<()> {
    if std::env::var_os("GDESK_DOCK_CRASH_FIXTURE").is_some() {
        let _lease=AutoHide::acquire();
        anyhow::ensure!(read()==Some(true),"Dock lease did not activate");
        std::process::exit(77); // deliberately bypass Drop in this test helper only
    }
    anyhow::ensure!(recover(),"existing orphan recovery failed");
    let original=read().ok_or_else(||anyhow::anyhow!("cannot read Dock preference"))?;
    let test=format!("{}::real_dock_lease_process_loss",module_path!().split_once("::").unwrap().1);
    let child=std::process::Command::new(std::env::current_exe()?)
        .args(["--exact",&test,"--ignored","--nocapture"])
        .env("GDESK_DOCK_CRASH_FIXTURE","1").status()?;
    anyhow::ensure!(recover(),"crashed lease restoration failed");
    anyhow::ensure!(child.code()==Some(77),"test helper did not reach abrupt exit");
    anyhow::ensure!(read()==Some(original),"Dock preference was not restored after helper exit");
    eprintln!("abrupt test helper exit restored original Dock auto-hide={original}");
    Ok(())
}
