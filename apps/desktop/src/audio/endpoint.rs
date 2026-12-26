//! Windows WASAPI loopback is captured before the endpoint mute. Preserve
//! the user's previous mute state and use an independent process to restore
//! it even if the controlled worker is terminated unexpectedly.
use anyhow::{Context, Result};
use std::{path::PathBuf, process::Command, time::Duration, os::windows::process::CommandExt};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        Media::Audio::{eConsole,eRender, IMMDeviceEnumerator,MMDeviceEnumerator,Endpoints::IAudioEndpointVolume},
        System::{Com::{CoInitializeEx,CoUninitialize,CoCreateInstance,CoTaskMemFree,CLSCTX_ALL,COINIT_MULTITHREADED},
                 Threading::{OpenProcess,WaitForSingleObject,PROCESS_SYNCHRONIZE,CREATE_NO_WINDOW}},
    },
};
struct Com(bool);
impl Com {
    fn enter()->Self { Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() }) }
}
impl Drop for Com {fn drop(&mut self){if self.0{unsafe{CoUninitialize()}}}}
fn enumerate()->Result<IMMDeviceEnumerator>{Ok(unsafe{CoCreateInstance(&MMDeviceEnumerator,None,CLSCTX_ALL)?})}
fn endpoint(id:&str)->Result<IAudioEndpointVolume>{
    let wide:Vec<u16>=id.encode_utf16().chain(Some(0)).collect();
    Ok(unsafe{enumerate()?.GetDevice(PCWSTR(wide.as_ptr()))?.Activate(CLSCTX_ALL,None)?})
}
pub struct Mute {
    volume: IAudioEndpointVolume,
    marker: Option<PathBuf>,
    _com: Com,
}
impl Mute {
    pub fn new()->Result<Self> {
        let com=Com::enter();
        let device=unsafe{enumerate()?.GetDefaultAudioEndpoint(eRender,eConsole)?};
        let volume:IAudioEndpointVolume=unsafe{device.Activate(CLSCTX_ALL,None)?};
        if unsafe{volume.GetMute()?.as_bool()} {
            return Ok(Self{volume,marker:None,_com:com});
        }
        let id=unsafe{
            let raw=device.GetId()?;
            let id=raw.to_string();
            CoTaskMemFree(Some(raw.0.cast()));
            id?
        };
        // Serialize GDesk's muting of an endpoint, including worker processes.
        let tag=blake3::hash(id.as_bytes()).to_hex().to_string();
        let marker=std::env::temp_dir().join(format!("gdesk-audio-{}.lease",&tag[..24]));
        let mut lease=std::fs::OpenOptions::new().create_new(true).write(true).open(&marker)
            .context("audio endpoint already leased")?;
        use std::io::Write;
        let token=format!("{}:{}",std::process::id(),rand::random::<u64>());
        lease.write_all(token.as_bytes())?;
        drop(lease);
        let ready=marker.with_extension("ready");
        let _=std::fs::remove_file(&ready);
        let launch=Command::new(std::env::current_exe()?)
          .arg("--audio-restore-guard").arg(std::process::id().to_string()).arg(&id)
          .arg(&marker).arg(&token).creation_flags(CREATE_NO_WINDOW.0).spawn();
        if launch.is_err(){let _=std::fs::remove_file(&marker);launch?;unreachable!()}
        for _ in 0..50 {
            if std::fs::read_to_string(&ready).ok().as_deref()==Some(&token) {break;}
            std::thread::sleep(Duration::from_millis(10));
        }
        if std::fs::read_to_string(&ready).ok().as_deref()!=Some(&token){
            let _=std::fs::remove_file(&marker); anyhow::bail!("audio restore guard unavailable");
        }
        let guard=Self{volume,marker:Some(marker),_com:com};
        unsafe{guard.volume.SetMute(true,std::ptr::null())?}
        Ok(guard)
    }
}
impl Drop for Mute {
    fn drop(&mut self){
        if let Some(marker)=self.marker.take(){
            if unsafe{self.volume.SetMute(false,std::ptr::null())}.is_ok() {
                let _=std::fs::remove_file(marker);
            }
        }
    }
}
pub fn restore_helper()->bool{
    let a:Vec<_>=std::env::args_os().collect();
    if !a.get(1).is_some_and(|v|v=="--audio-restore-guard"){return false}
    if a.len()!=6{return true}
    let Some(pid)=a[2].to_str().and_then(|v|v.parse::<u32>().ok()) else{return true};
    let Some(id)=a[3].to_str() else{return true};
    let path=PathBuf::from(&a[4]);
    let Some(token)=a[5].to_str() else{return true};
    let tag=blake3::hash(id.as_bytes()).to_hex().to_string();
    if path!=std::env::temp_dir().join(format!("gdesk-audio-{}.lease",&tag[..24])){return true}
    let matches=||std::fs::read_to_string(&path).ok().as_deref()==Some(token);
    if !matches(){return true}
    let Ok(handle)=(unsafe{OpenProcess(PROCESS_SYNCHRONIZE,false,pid)}) else {return true};
    let ready=path.with_extension("ready");
    if std::fs::write(&ready,token).is_err(){unsafe{let _=CloseHandle(handle);}return true}
    while matches(){
        if unsafe{WaitForSingleObject(handle,100)}==WAIT_OBJECT_0{
            let _com=Com::enter();
            if matches() && let Ok(volume)=endpoint(id){
                let _=unsafe{volume.SetMute(false,std::ptr::null())};
            }
            if matches(){let _=std::fs::remove_file(&path);}
            break;
        }
    }
    unsafe{let _=CloseHandle(handle);}
    if std::fs::read_to_string(&ready).ok().as_deref()==Some(token){let _=std::fs::remove_file(&ready);}
    true
}

// Explicit local diagnostic: generate a low-amplitude tone and measure the
// loopback before/while muted. Never record or save any system audio.
pub fn test_crash_restore()->Result<()> {
    let _com=Com::enter();
    let ep:IAudioEndpointVolume=unsafe{enumerate()?.GetDefaultAudioEndpoint(eRender,eConsole)?.Activate(CLSCTX_ALL,None)?};
    anyhow::ensure!(!unsafe{ep.GetMute()?.as_bool()},"original endpoint muted; refusing crash test");
    let mut child=Command::new(std::env::current_exe()?).arg("--test-audio-crash-child").creation_flags(CREATE_NO_WINDOW.0).spawn()?;
    anyhow::ensure!(child.wait()?.success(),"crash child failed to start");
    for _ in 0..50 {
        if !unsafe{ep.GetMute()?.as_bool()}{println!("WASAPI forced process exit: endpoint restored");return Ok(())}
        std::thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("watchdog failed to restore audio");
}
pub fn test_crash_child()->Result<()> {
    let _guard=Mute::new()?;
    std::process::exit(0);
}
pub fn test_loopback()->Result<()> {
    use cpal::traits::{DeviceTrait,HostTrait,StreamTrait};
    use std::sync::{Arc,atomic::{AtomicU64,Ordering}};
    let _com=Com::enter();
    let ep:IAudioEndpointVolume=unsafe{enumerate()?.GetDefaultAudioEndpoint(eRender,eConsole)?.Activate(CLSCTX_ALL,None)?};
    anyhow::ensure!(!unsafe{ep.GetMute()?.as_bool()},"default audio device already muted; test skipped");
    let dev=cpal::default_host().default_output_device().context("no default render audio")?;
    let config:cpal::StreamConfig=dev.default_output_config()?.into();
    let rate=config.sample_rate.0;
    let channels=usize::from(config.channels);
    let samples=Arc::new(AtomicU64::new(0));
    let seen=samples.clone();
    let mut phase=0f32;
    let output=dev.build_output_stream(&config,move |buf:&mut [f32],_| {
        for frame in buf.chunks_mut(channels){
            let value=0.035*phase.sin();phase=(phase+std::f32::consts::TAU*440./rate as f32)%std::f32::consts::TAU;
            frame.fill(value);
        }
    }, |_|{},None)?;
    let input=dev.build_input_stream(&config,move |buf:&[f32],_|{
        seen.fetch_add(buf.iter().filter(|v| v.abs()>0.0005).count() as u64,Ordering::Relaxed);
    },|_|{},None)?;
    input.play()?;output.play()?;
    std::thread::sleep(Duration::from_millis(750));
    let both=samples.swap(0,Ordering::Relaxed);
    let mute=Mute::new()?;
    anyhow::ensure!(unsafe{ep.GetMute()?.as_bool()},"endpoint did not mute");
    std::thread::sleep(Duration::from_millis(750));
    let only=samples.swap(0,Ordering::Relaxed);
    drop(output);drop(input);drop(mute);
    anyhow::ensure!(!unsafe{ep.GetMute()?.as_bool()},"endpoint mute was not restored");
    println!("WASAPI real tone both={both} remote-only={only} restored=true");
    anyhow::ensure!(both>100 && only>100,"WASAPI loopback became silent");
    Ok(())
}
