//! Opt-in native memory regression: production root and deferred viewers,
//! with local fixture state (no real service or account traffic).
use super::*;
use std::sync::{OnceLock, atomic::{AtomicUsize, Ordering}};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
#[repr(C)]
struct ProcessMemory {
    cb: u32, faults: u32, peak_ws: usize, ws: usize,
    quota_peak_paged: usize, quota_paged: usize, quota_peak_nonpaged: usize,
    quota_nonpaged: usize, pagefile: usize, peak_pagefile: usize, private: usize,
}
#[link(name="psapi")]
unsafe extern "system" {
    fn GetProcessMemoryInfo(process: *mut std::ffi::c_void, counters: *mut ProcessMemory, size: u32) -> i32;
}
static START: OnceLock<Instant> = OnceLock::new();
static LAST: Mutex<Option<Instant>> = Mutex::new(None);
static PEAK_STAGING: AtomicUsize = AtomicUsize::new(0);
static PEAK_COMMIT: AtomicUsize = AtomicUsize::new(0);
static VIEW_DRAWS: Mutex<Option<std::collections::HashMap<String,u64>>> = Mutex::new(None);

pub(super) fn active() -> bool { std::env::var_os("GDESK_MEMORY_QA_MODE").is_some() }
pub(super) fn mode() -> String { std::env::var("GDESK_MEMORY_QA_MODE").unwrap_or_default() }
pub(super) fn observe(gpu: &eframe::egui_wgpu::RenderState, ctx: &egui::Context, views: &HashMap<String,Arc<Mutex<View>>>) {
    if !active() { return; }
    let start=*START.get_or_init(Instant::now);
    let elapsed=start.elapsed();
    if elapsed.as_secs() >= 12 && elapsed.as_secs() < 48 {
        ctx.request_repaint_after(Duration::from_millis(16));
    }
    let now=Instant::now();
    let mut last=LAST.lock().unwrap();
    if last.is_some_and(|v| now.duration_since(v)<Duration::from_secs(2)) {return;}
    *last=Some(now);
    drop(last);
    let mut m: ProcessMemory=unsafe{std::mem::zeroed()};
    m.cb=std::mem::size_of::<ProcessMemory>() as u32;
    if unsafe {GetProcessMemoryInfo(GetCurrentProcess(),&mut m,m.cb)}==0 {return;}
    PEAK_COMMIT.fetch_max(m.private, Ordering::Relaxed);
    let draws=views.iter().map(|(sid,v)|(sid.clone(),v.lock().unwrap().surface.draws())).collect::<std::collections::HashMap<_,_>>();
    if !draws.is_empty() {
        let mut recorded=VIEW_DRAWS.lock().unwrap();
        for (sid,count) in &draws {
            recorded.get_or_insert_with(Default::default).insert(sid.clone(),*count);
        }
    }
    if let Some(report)=gpu.device.generate_allocator_report() {
        let mut groups=std::collections::BTreeMap::new();
        for a in &report.allocations {
            let e=groups.entry(a.name.as_str()).or_insert((0usize,0u64));
            e.0+=1; e.1+=a.size;
        }
        let staging=groups.get("(wgpu internal) Staging").map_or(0,|v|v.0);
        PEAK_STAGING.fetch_max(staging, Ordering::Relaxed);
        eprintln!("MEM_QA t={:.1} gen={} views={} ws={:.1} commit={:.1} gpu_live={:.1} gpu_reserved={:.1} alloc={} blocks={} staging={} draws={:?} names={:?}",
            elapsed.as_secs_f64(),ctx.cumulative_frame_nr(),views.len(),m.ws as f64/1048576.,m.private as f64/1048576.,
            report.total_allocated_bytes as f64/1048576., report.total_reserved_bytes as f64/1048576.,
            report.allocations.len(),report.blocks.len(),staging,draws,groups);
    } else {
        eprintln!("MEM_QA t={:.1} gen={} views={} ws={:.1} commit={:.1} allocator_report=unavailable",
            elapsed.as_secs_f64(),ctx.cumulative_frame_nr(),views.len(),m.ws as f64/1048576.,m.private as f64/1048576.);
    }
}
#[test]
#[ignore = "native production GUI memory soak; explicit GDESK_MEMORY_QA_MODE baseline/compact/poll"]
fn windows_ui_memory_soak() -> anyhow::Result<()> {
    anyhow::ensure!(active(), "explicit memory QA opt-in required");
    let state=Shared::default();
    {let mut m=state.lock().unwrap(); m.online=true; m.account_ready=true; m.user=Some(1); for n in 0..10 {m.peers.push(protocol::Device{id:format!("qa-device-{n}"),name:format!("QA device {n}"),online:n<8,machine:None,role:Some("svc".into()),last_seen:None,last_ip:None,app_version:Some("0.6.31".into()),form_factor:Some(["win_desktop","macbook","macmini","iphone","ipad","android_phone"][n%6].into()),permissions:None,desktop_session:None});}}
    let rt=tokio::runtime::Runtime::new()?;
    let _entered=rt.enter();
    let pending=rt.spawn(std::future::pending::<()>());
    let (tx,_rx)=tokio::sync::mpsc::channel(128);
    let control=state.clone();
    let pilot=std::thread::spawn(move || {
        while START.get().is_none() {std::thread::sleep(Duration::from_millis(50));}
        let entries=std::fs::read_dir(".").unwrap().filter_map(|e|e.ok()).map(|e|crate::files::FileEntry{
            name:e.file_name().to_string_lossy().into_owned(), is_dir:e.path().is_dir(), is_symlink:false,
            size:e.metadata().ok().map(|m|m.len()),modified:None,created:None,
        }).collect::<Vec<_>>();
        std::thread::sleep(Duration::from_secs(48));
        if std::env::var_os("GDESK_MEMORY_QA_DUAL").is_some() {
            // Actual GDesk deferred desktop viewers and NV12 upload callbacks.
            // Content is deterministic, so this is a renderer stress test, not
            // a network or end-to-end capture benchmark.
            let sids=["mem-desktop-a","mem-desktop-b"];
            let panels=sids.map(|_| {
                let mut p=Panel{kind:Some(Kind::Desktop),owner_desktop:true,windows_host:true,..Default::default()};
                p.video.started=Some(Instant::now());
                Arc::new(Mutex::new(p))
            });
            {let mut m=control.lock().unwrap();
                for (sid,p) in sids.iter().zip(panels.iter()) {
                    m.sessions.insert(sid.to_string(),format!("GDesk memory QA {sid}"));
                    m.panels.insert(sid.to_string(),p.clone());
                }
            }
            for frame in 0..480 {
                if frame==240 {
                    let mut m=control.lock().unwrap();m.sessions.remove(sids[0]);m.panels.remove(sids[0]);
                    eprintln!("MEM_QA first desktop closed");
                }
                for p in panels.iter().skip(if frame>=240 {1}else{0}) {
                    let mut p=p.lock().unwrap();
                    let mut data=p.spare.take().or_else(||p.frame.take()).map(|f|f.data)
                        .unwrap_or_else(||vec![128;1920*1080*3/2]);
                    data[..1920*1080].fill((16+frame%200) as u8);
                    p.frame=Some(crate::renderer::Frame {decoded_at:Instant::now(),size:[1920,1080],source_size:None,data});
                    p.decoded+=1;
                    if let Some((ctx,id))=&p.repaint {ctx.request_repaint_of(*id);}
                }
                std::thread::sleep(Duration::from_millis(33));
            }
            {let mut m=control.lock().unwrap();m.sessions.remove(sids[1]);m.panels.remove(sids[1]);}
            std::thread::sleep(Duration::from_secs(2));
        }
        for n in 0..6 {
            let sid=format!("mem-file-{n}");
            let files=crate::files::FileSessionState {ready:true,remote_platform:"windows".into(),
                remote_dir:"C:\\QA".into(),remote_entries:Arc::new(entries.clone()),remote_total:entries.len(),..Default::default()};
            let p=Panel{kind:Some(Kind::Files),files:Some(Arc::new(Mutex::new(files))),..Default::default()};
            {let mut m=control.lock().unwrap();m.sessions.insert(sid.clone(),format!("GDesk memory QA Files {n}"));m.panels.insert(sid.clone(),Arc::new(Mutex::new(p)));}
            std::thread::sleep(Duration::from_millis(2400));
            {let mut m=control.lock().unwrap();m.sessions.remove(&sid);m.panels.remove(&sid);}
            std::thread::sleep(Duration::from_millis(1200));
        }
        std::thread::sleep(Duration::from_secs(12));
        control.lock().unwrap().updates.restart=true;
    });
    show_window(state,tx,"memory-qa".into(),pending.abort_handle(),false)?;
    pilot.join().unwrap();
    let peak=PEAK_STAGING.load(Ordering::Relaxed);
    eprintln!("MEM_QA peak_staging={peak} peak_commit_mib={:.1} view_draws={:?}",
        PEAK_COMMIT.load(Ordering::Relaxed) as f64/1048576.,VIEW_DRAWS.lock().unwrap());
    if mode()=="bounded" {
        anyhow::ensure!(peak<=96, "too many simultaneously retained staging buffers: {peak}");
    }
    if std::env::var_os("GDESK_MEMORY_QA_DUAL").is_some() {
        let draws=VIEW_DRAWS.lock().unwrap();
        for sid in ["mem-desktop-a","mem-desktop-b"] {
            anyhow::ensure!(draws.as_ref().and_then(|d|d.get(sid)).copied().unwrap_or(0)>10,
                "{sid} failed to present enough video frames");
        }
    }
    Ok(())
}
