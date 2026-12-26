// macOS update handoff. The existing authorized device identity travels only
// through inherited anonymous pipes, never arguments, environment or files.
// The non-secret journal protects against interruption between bundle swaps.
use super::*;
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    process::Child,
    sync::{Arc, OnceLock},
};
use zeroize::Zeroizing;

const MEMORY: &str = "--gdesk-memory-handoff";
const RECOVERY: &str = "--gdesk-recovery-handoff";
const PROBE: &str = "--gdesk-keychain-probe";
const RECORD: &str = "update-pending.json";
const REQUIREMENT: &str = r#"identifier "fun.gblg.udphole" and certificate leaf = H"489423f80aafe25506c67570ad2d6087ff1fa930""#;
const ONLINE_TIMEOUT: Duration = Duration::from_secs(45);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);
static KEY: OnceLock<Arc<SigningKey>> = OnceLock::new();
static ONLINE: OnceLock<()> = OnceLock::new();
static RELAUNCH_REQUESTED: OnceLock<()> = OnceLock::new();

fn record_path() -> PathBuf { crate::identity::home().join(RECORD) }
fn update_lock() -> Result<Option<File>> {
    use std::fs::TryLockError;
    let f = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .mode(0o600).open(crate::identity::home().join("update.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}
fn private_stage(stage: &Path, dest: &Path) -> bool {
    stage_for(stage, dest) && fs::symlink_metadata(stage).is_ok_and(|m|
        m.uid() == unsafe { libc::geteuid() } && m.permissions().mode() & 0o077 == 0)
}
fn write_marker(stage: &Path, name: &str) -> Result<()> {
    match OpenOptions::new().write(true).create_new(true).mode(0o600).open(stage.join(name)) {
        Ok(f) => { f.sync_all()?; Ok(()) },
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && regular(&stage.join(name)) => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn has(stage: &Path, name: &str) -> bool { regular(&stage.join(name)) }

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Journal {
    dest: PathBuf,
    stage: PathBuf,
    old_version: String,
    new_version: String,
    old_hash: String,
    new_hash: String,
    screen: bool,
    accessibility: bool,
}
impl Journal {
    fn verify_paths(&self, dest: &Path) -> Result<()> {
        ensure!(self.dest == dest && private_stage(&self.stage, dest), "更新恢复路径无效");
        ensure!(Version::parse(&self.new_version)? > Version::parse(&self.old_version)?, "更新恢复版本无效");
        Ok(())
    }
    fn old_at(&self, p: &Path) -> bool {
        Version::parse(&self.old_version).ok().and_then(|v| validate(p,&v).ok()).as_ref() == Some(&self.old_hash)
    }
    fn new_at(&self, p: &Path) -> bool {
        Version::parse(&self.new_version).ok().and_then(|v| validate(p,&v).ok()).as_ref() == Some(&self.new_hash)
    }
}
fn journal() -> Result<Option<Journal>> {
    let path = record_path();
    match fs::read(&path) {
        Ok(b) => Ok(Some(serde_json::from_slice(&b).context("更新恢复记录损坏")?)),
        Err(e) if e.kind()==io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn clear_journal() -> Result<()> {
    match fs::remove_file(record_path()) {
        Ok(()) => Ok(File::open(crate::identity::home())?.sync_all()?),
        Err(e) if e.kind()==io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn record_failure(s: &str) { let _=fs::write(failure_path(),s); }

pub(crate) fn remember_key(key: Arc<SigningKey>) { let _ = KEY.set(key); }
fn pipe_seed() -> Result<Zeroizing<[u8;32]>> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    ensure!(unsafe { libc::fstat(libc::STDIN_FILENO, stat.as_mut_ptr()) } == 0, "更新交接管道不可用");
    ensure!(unsafe { stat.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFIFO, "更新交接必须使用匿名管道");
    let mut seed = Zeroizing::new([0u8;32]);
    // Avoid std::io::Stdin's persistent internal buffer: read directly into
    // the zeroizing array and close the sole inherited pipe descriptor.
    let mut offset=0;
    let result=(|| {
        while offset<seed.len() {
            let n=unsafe {libc::read(libc::STDIN_FILENO,seed[offset..].as_mut_ptr().cast(),seed.len()-offset)};
            if n<0 {let e=io::Error::last_os_error();if e.kind()==io::ErrorKind::Interrupted{continue;}return Err(e.into());}
            ensure!(n>0,"更新交接管道已断开");
            offset+=n as usize;
        }
        Ok::<_,anyhow::Error>(())
    })();
    use std::os::fd::AsRawFd;
    let null=File::open("/dev/null")?;
    ensure!(unsafe {libc::dup2(null.as_raw_fd(),libc::STDIN_FILENO)}==libc::STDIN_FILENO,"无法关闭更新交接管道");
    result?;
    Ok(seed)
}
fn signed_child(pid: u32) -> Result<()> {
    use security_framework::os::macos::code_signing::{Flags, GuestAttributes, SecCode, SecRequirement};
    let mut attrs=GuestAttributes::new();
    attrs.set_pid(i32::try_from(pid)?);
    let code=SecCode::copy_guest_with_attribues(None,&attrs,Flags::NONE)?;
    let req: SecRequirement=REQUIREMENT.parse()?;
    code.check_validity(Flags::NONE,&req).context("启动进程的固定签名校验失败")
}
fn stop(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_none() { child.kill()?; }
    child.wait()?;
    Ok(())
}
fn hand_pipe(mut command: Command, seed: &[u8;32]) -> Result<Child> {
    let mut child=command.stdin(Stdio::piped()).spawn()?;
    let result=(|| {
        // Validate the actual child process BEFORE handing over any material.
        signed_child(child.id())?;
        let mut pipe=child.stdin.take().context("无法获得更新交接管道")?;
        pipe.write_all(seed)?;
        drop(pipe);
        Ok::<_,anyhow::Error>(())
    })();
    if let Err(e)=result { let _=stop(&mut child); return Err(e); }
    Ok(child)
}
pub(super) fn spawn_helper(mut command: Command, stage: &Path) -> Result<()> {
    let key=KEY.get().context("当前进程尚未持有设备身份，取消更新")?;
    command.arg(if crate::service::screen_access() {"1"} else {"0"}).arg(if crate::service::accessibility() {"1"} else {"0"});
    let mut child=hand_pipe(command,key.as_bytes())?;
    let end=Instant::now()+Duration::from_secs(10);
    loop {
        if has(stage,"helper-ok") { return Ok(()) }
        if child.try_wait()?.is_some() {
            let reason=take_failure().unwrap_or_else(||"更新助手未报告原因".into());
            bail!("更新助手未确认接收身份，旧版保持运行：{reason}")
        }
        if Instant::now()>=end { let _=stop(&mut child); bail!("更新助手接收超时，旧版保持运行") }
        thread::sleep(Duration::from_millis(100));
    }
}
fn launch(dest: &Path, stage: Option<&Path>, seed: &[u8;32]) -> Result<Child> {
    let mut c=quiet(&dest.join("Contents/MacOS/GDesk"));
    if let Some(stage)=stage { c.arg(STARTED).arg(stage).arg(MEMORY); }
    else { c.arg(RECOVERY); }
    hand_pipe(c,seed)
}
fn handoff_stage() -> Option<PathBuf> {
    let mut a=std::env::args_os().skip(1);
    if a.next().as_deref()!=Some(OsStr::new(STARTED)) {return None;}
    let stage=PathBuf::from(a.next()?);
    if a.next().as_deref()!=Some(OsStr::new(MEMORY)) || a.next().is_some(){return None;}
    Some(stage)
}
pub(crate) fn is_update_handoff() -> bool { handoff_stage().is_some() }
fn recovery_args() -> bool { std::env::args_os().nth(1).as_deref()==Some(OsStr::new(RECOVERY)) }
pub(super) fn is_handoff() -> bool { handoff_stage().is_some() || recovery_args() }

// Consume the authenticated private pipe before potentially blocking instance
// acquisition, then validate the journal and public identity. No normal launch
// reads stdin or falls back to unauthenticated material.
pub(crate) fn receive_key(url: &str) -> Result<Option<SigningKey>> {
    if !is_handoff() { return Ok(None); }
    let stage=handoff_stage();
    let result=(||{
        let seed=pipe_seed()?;
        if let Some(stage)=&stage {
            let dest=target()?;
            let j=journal()?.context("缺少更新恢复记录")?;
            j.verify_paths(&dest)?;
            ensure!(j.stage==*stage && j.new_at(&dest) && j.old_at(&stage.join(OLD)), "更新交接不匹配");
        }
        Ok::<_,anyhow::Error>(Some(crate::identity::handoff_key(url,&seed)?))
    })();
    if let Err(e)=&result {
        if let (Some(stage),Ok(dest))=(&stage,target()) {
            if private_stage(stage,&dest){let _=fs::write(stage.join("startup-error"),format!("{e}"));}
        }
    }
    result
}
pub(crate) fn authorize_in_background(url:&str) {
    if !is_handoff(){return;}
    let url=url.to_owned();
    let stage=handoff_stage();
    thread::spawn(move || {
        let result=crate::identity::existing_keychain_key(&url);
        if let Some(stage)=stage {
            let _=write_marker(&stage,if result.is_ok() {"keychain-read"} else {"keychain-denied"});
        }
    });
}
pub(crate) fn instance_error() {
    if let (Some(stage),Ok(dest))=(handoff_stage(),target()){
        if private_stage(&stage,&dest){let _=fs::write(stage.join("startup-error"),"新版未取得单实例锁");}
    }
}
// Called only after the authenticated registration AND account status response.
// Do not treat a GUI window appearing or only receiving a challenge as ready.
pub(crate) fn mark_online() {
    if ONLINE.get().is_some() {return;}
    let Some(stage)=handoff_stage() else {return;};
    let Ok(Some(j))=journal() else {return;};
    if j.stage!=stage {return;}
    // This transient process was spawned directly to inherit the anonymous
    // identity pipe. macOS can accept preflight yet refuse actual SCK capture
    // in this launch context. Confirm authenticated registration here; the
    // normal LaunchServices process must perform its own OS permission checks.
    if write_marker(&stage,"online").is_ok() { let _=ONLINE.set(()); }
}
// A successful supervisor clears the journal only after the new process has
// registered and a separate noninteractive Keychain probe succeeds. Keep the
// pipe recipient alive until then, then restart once via LaunchServices.
// On rollback the supervisor stops this exact process before clearing it.
fn committed_handoff(online: bool, journal_gone: bool, handoff: bool) -> bool {
    online && journal_gone && handoff
}
pub(crate) fn take_committed_relaunch() -> bool {
    if RELAUNCH_REQUESTED.get().is_some() || ONLINE.get().is_none() || handoff_stage().is_none() {return false;}
    if !committed_handoff(true, matches!(journal(), Ok(None)), true) { return false; }
    RELAUNCH_REQUESTED.set(()).is_ok()
}

// Run as a separate process: an Allow-once approval must not be mistaken for a
// durable grant. Disabling interaction here affects only this short-lived probe.
pub(crate) fn probe_mode() -> bool {
    if std::env::args_os().nth(1).as_deref()!=Some(OsStr::new(PROBE)){return false;}
    let ok=security_framework::os::macos::keychain::SecKeychain::disable_user_interaction()
        .ok().is_some_and(|_guard|crate::identity::existing_keychain_key(crate::URL).is_ok());
    std::process::exit(if ok {0} else {1});
}
fn probe(dest: &Path) -> bool {
    let Ok(mut p)=quiet(&dest.join("Contents/MacOS/GDesk")).arg(PROBE).spawn() else {return false;};
    let end=Instant::now()+Duration::from_secs(4);
    loop {
        match p.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now()<end => thread::sleep(Duration::from_millis(100)),
            _ => {let _=stop(&mut p);return false;}
        }
    }
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum Decision { Wait, Commit, Rollback }
fn decision_with_limits(online_elapsed: Option<Duration>, elapsed: Duration, alive: bool, denied: bool, durable: bool, online_timeout:Duration, approval_timeout:Duration) -> Decision {
    if !alive || denied {return Decision::Rollback;}
    if let Some(since_online)=online_elapsed {
        if durable {return Decision::Commit;}
        if since_online>=approval_timeout {return Decision::Rollback;}
    } else if elapsed>=online_timeout {return Decision::Rollback;}
    Decision::Wait
}
fn await_commit(child: &mut Child, j: &Journal, online_timeout:Duration, approval_timeout:Duration) -> Result<()> {
    let start=Instant::now();
    let mut online=None;
    let mut last_probe=None;
    loop {
        if has(&j.stage,"startup-error"){bail!("新版启动失败：{}",fs::read_to_string(j.stage.join("startup-error")).unwrap_or_default());}
        if has(&j.stage,"online") && online.is_none() {online=Some(Instant::now());}
        let mut durable=false;
        if online.is_some() && has(&j.stage,"keychain-read") &&
            last_probe.is_none_or(|t:Instant|t.elapsed()>=Duration::from_secs(3)) {
            durable=probe(&j.dest);last_probe=Some(Instant::now());
        }
        let alive=child.try_wait()?.is_none();
        match decision_with_limits(online.map(|t|t.elapsed()),start.elapsed(),alive,has(&j.stage,"keychain-denied"),durable,online_timeout,approval_timeout) {
            Decision::Commit=>return Ok(()),
            Decision::Rollback=>bail!("新版未确认上线或钥匙串持续授权，已取消升级"),
            Decision::Wait=>thread::sleep(Duration::from_millis(200)),
        }
    }
}

pub(super) fn apply(pid:u32, stage:&Path, dest:&Path, version:&Version, fingerprint:&str, grants:(bool,bool)) -> Result<()> {
    ensure!(unsafe {libc::getppid()}==i32::try_from(pid)?, "更新助手不是旧版的直接子进程");
    ensure!(private_stage(stage,dest), "更新暂存目录权限不安全");
    let _lock=update_lock()?.context("另一个更新正在进行")?;
    ensure!(journal()?.is_none(), "已有未完成的更新，请先恢复");
    let seed=pipe_seed()?;
    let _=crate::identity::handoff_key(crate::URL,&seed)?;
    let old=Version::parse(super::super::CURRENT)?;
    let j=Journal{dest:dest.to_owned(),stage:stage.to_owned(),old_version:old.to_string(),
        new_version:version.to_string(),old_hash:validate(dest,&old)?,new_hash:fingerprint.to_owned(),
        screen:grants.0, accessibility:grants.1};
    write_marker(stage,"helper-ok")?;
    wait_for_parent(pid)?;
    transact(&j,&seed,ONLINE_TIMEOUT,APPROVAL_TIMEOUT)
}
fn transact(j:&Journal,seed:&[u8;32],online_timeout:Duration,approval_timeout:Duration) -> Result<()> {
    let dest=&j.dest;
    let stage=&j.stage;
    // No old process remains. Record the reversible step before atomic swap.
    if let Err(e)=crate::preferences::save(RECORD,j).and_then(|_|Ok(File::open(crate::identity::home())?.sync_all()?)) { reopen(dest);return Err(e); }
    if let Err(e)=replace(dest,stage) {
        let _=clear_journal();reopen(dest);return Err(e)
    }
    let mut child=None;
    let result=(|| {
        ensure!(j.new_at(dest) && j.old_at(&stage.join(OLD)), "更新替换后校验失败");
        child=Some(launch(dest,Some(stage),seed)?);
        await_commit(child.as_mut().unwrap(),j,online_timeout,approval_timeout)
    })();
    if let Err(e)=result {
        // Kill only the exact child we spawned; never swap a running bundle.
        if let Some(c)=&mut child {stop(c).context("无法确认新版退出，保留旧版及恢复记录")?;}
        ensure!(j.old_at(&stage.join(OLD)), "旧版备份校验失败，保留恢复记录");
        rollback(dest,stage)?;
        clear_journal()?;
        record_failure(&format!("更新失败，已还原旧版 · {e}"));
        if launch(dest,None,seed).is_ok() {
            if j.new_at(&stage.join(PAYLOAD)) { let _=fs::remove_dir_all(stage); }
        } else {reopen(dest);}
        return Err(e);
    }
    clear_journal()?;
    // The child is online and a separate, noninteractive process could read
    // the original Keychain item. Only now may we discard rollback data.
    let _=fs::remove_dir_all(stage);
    Ok(())
}

fn recover_bundle(j:&Journal,dest:&Path)->Result<bool> {
    j.verify_paths(dest)?;
    if j.old_at(dest){clear_journal()?;return Ok(false);}
    ensure!(j.new_at(dest) && j.old_at(&j.stage.join(OLD)), "无法安全校验中断更新的旧版");
    rollback(dest,&j.stage)?;
    clear_journal()?;
    Ok(true)
}

// Invoked with the normal app instance lock held, before any Keychain access.
// If power loss killed the in-memory supervisor, restore the verified previous
// bundle without requiring a new password. The journal never contains a seed.
pub(crate) fn preflight() -> Result<bool> {
    if is_handoff(){return Ok(false);}
    if journal()?.is_none(){return Ok(false);}
    let dest=target()?;
    let Some(_lock)=update_lock()? else{return Ok(true);};
    let Some(j)=journal()? else{return Ok(false);};
    j.verify_paths(&dest)?;
    if !recover_bundle(&j,&dest)? {return Ok(false);}
    record_failure("检测到上次更新中断，已恢复原版本");
    let pid=std::process::id().to_string();
    quiet(Path::new("/bin/sh")).args(["-c",r#"n=0; while kill -0 "$1" 2>/dev/null; do n=$((n+1)); [ "$n" -lt 200 ] || exit 1; sleep 0.1; done; exec /usr/bin/open -n -a "$2""#,"gdesk-rollback"])
        .arg(pid).arg(dest).spawn()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn only_committed_pipe_recipient_needs_normal_launch() {
        assert!(committed_handoff(true,true,true));
        assert!(!committed_handoff(true,false,true));
        assert!(!committed_handoff(false,true,true));
        assert!(!committed_handoff(true,true,false));
    }
    #[test] fn watchdog_requires_both_online_and_durable_keychain() {
        let s=Duration::from_secs;
        let decide=|o,e,a,d,k|decision_with_limits(o,e,a,d,k,ONLINE_TIMEOUT,APPROVAL_TIMEOUT);
        assert_eq!(decide(None,s(10),true,false,true),Decision::Wait);
        assert_eq!(decide(None,s(45),true,false,false),Decision::Rollback);
        assert_eq!(decide(Some(s(1)),s(10),true,false,false),Decision::Wait);
        assert_eq!(decide(Some(s(1)),s(10),true,false,true),Decision::Commit);
        assert_eq!(decide(Some(s(120)),s(130),true,false,false),Decision::Rollback);
        assert_eq!(decide(Some(s(1)),s(10),false,false,true),Decision::Rollback);
        assert_eq!(decide(Some(s(1)),s(10),true,true,true),Decision::Rollback);
    }
    #[test] fn rust_child_pipe_is_anonymous_and_readable() {
        const CHILD:&str="GDESK_PIPE_FIXTURE";
        if let Some(level)=std::env::var_os(CHILD) {
            let seed=pipe_seed().unwrap();
            assert!(seed.iter().all(|x| *x==0xA5));
            if level=="1" {
                let mut child=Command::new(std::env::current_exe().unwrap())
                    .args(["--exact","updates::install::mac_handoff::tests::rust_child_pipe_is_anonymous_and_readable"])
                    .env(CHILD,"2").stdin(Stdio::piped()).spawn().unwrap();
                child.stdin.take().unwrap().write_all(&*seed).unwrap();
                assert!(child.wait().unwrap().success());
            }
            return;
        }
        let mut child=Command::new(std::env::current_exe().unwrap())
            .args(["--exact","updates::install::mac_handoff::tests::rust_child_pipe_is_anonymous_and_readable"])
            .env(CHILD,"1").stdin(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(&[0xA5;32]).unwrap();
        assert!(child.wait().unwrap().success());
    }
    #[test] fn journal_contains_no_key_material() {
        let j=Journal{dest:"/test/GDesk.app".into(),stage:"/test/.gdesk-update-test".into(),
            old_version:"1.0.0".into(),new_version:"1.0.1".into(),old_hash:"old".into(),new_hash:"new".into(),
            screen:true,accessibility:true};
        let v=serde_json::to_value(j).unwrap();
        assert_eq!(v.as_object().unwrap().len(),8);
        assert!(v.get("seed").is_none() && v.get("key").is_none());
    }
}

#[cfg(test)]
mod native_acceptance {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    const CHILD_ENV: &str="GDESK_MAC_UPDATE_QA_CHILD";
    const TEST_ROOT: &str="GDESK_MAC_UPDATE_QA_ROOT";
    const PID_FILE: &str="GDESK_MAC_UPDATE_QA_PID";
    const TEST_NAME: &str="updates::install::mac_handoff::native_acceptance::signed_pipe_swap_and_rollback";

    // This signed fixture ONLY consumes a public dummy test pattern, never a
    // real user device key. It exercises the exact production child signature,
    // anonymous pipe, atomic swap, watchdog, and rollback functions.
    fn fixture(app:&Path,version:&str,mode:&str)->Result<()> {
        let bin=app.join("Contents/MacOS/GDesk");
        fs::create_dir_all(bin.parent().unwrap())?;
        fs::write(app.join("Contents/Info.plist"),format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>GDesk</string><key>CFBundleIdentifier</key><string>fun.gblg.udphole</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"#))?;
        let source=app.parent().unwrap().join(format!("fixture-{mode}.c"));
        fs::write(&source,r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <signal.h>
#include <limits.h>
#ifndef MODE
#define MODE "old"
#endif
static void mark(const char *dir,const char *name){
 char p[PATH_MAX];snprintf(p,sizeof(p),"%s/%s",dir,name);int f=open(p,O_WRONLY|O_CREAT|O_EXCL,0600);if(f>=0)close(f);
}
int main(int argc,char **argv){
 if(argc>1 && strcmp(argv[1],"--gdesk-keychain-probe")==0)
  return strcmp(MODE,"once")==0 ? 3:0;
 unsigned char b[32];size_t i=0;while(i<sizeof(b)){ssize_t n=read(0,b+i,sizeof(b)-i);if(n<=0)return 10;i+=n;}
 for(i=0;i<sizeof(b);i++)if(b[i]!=0xA5)return 11;
 memset(b,0,sizeof(b));
 const char *path=getenv("GDESK_MAC_UPDATE_QA_PID");
 if(path){FILE *p=fopen(path,"w"); if(p){fprintf(p,"%d %s",getpid(),MODE);fclose(p);}}
 if(argc>1 && strcmp(argv[1],"--gdesk-recovery-handoff")==0){
  sleep(15);return 0;
 }
 if(argc!=4)return 12;
 if(strcmp(MODE,"crash")==0)return 13;
 if(strcmp(MODE,"timeout")!=0)mark(argv[2],"online");
 if(strcmp(MODE,"denied")==0)mark(argv[2],"keychain-denied");
 if(strcmp(MODE,"success")==0||strcmp(MODE,"once")==0)mark(argv[2],"keychain-read");
 sleep(15);return 0;
}
"#)?;
        ensure!(Command::new("/usr/bin/clang").arg("-O2").arg(format!("-DMODE=\"{mode}\"")).arg(&source)
            .arg("-o").arg(&bin).status()?.success(),"fixture compile failed");
        ensure!(Command::new("/usr/bin/codesign").args(["--force","--sign","489423F80AAFE25506C67570AD2D6087FF1FA930"])
            .arg(app).status()?.success(),"fixture signing failed");
        Ok(())
    }
    #[test]
    #[ignore = "requires the local GDesk signing certificate; only disposable bundles and a public dummy test pattern"]
    fn signed_pipe_swap_and_rollback()->Result<()> {
        if std::env::var_os(CHILD_ENV).is_none(){
            let root=tempfile::tempdir()?;
            let home=root.path().join("home");fs::create_dir(&home)?;
            let result=Command::new(std::env::current_exe()?).args(["--exact",TEST_NAME,"--ignored","--nocapture"])
                .env(CHILD_ENV,"1").env(TEST_ROOT,root.path()).env("UDPHOLE_HOME",&home)
                .env(PID_FILE,root.path().join("pid")).status()?;
            ensure!(result.success(),"native acceptance subprocess failed");
            return Ok(());
        }
        let root=PathBuf::from(std::env::var_os(TEST_ROOT).context("fixture root missing")?);
        ensure!(crate::identity::home()==root.join("home"),"fixture must never use actual account");
        let pidfile=root.join("pid");
        // Different signed executable must not receive even the dummy pattern.
        assert!(hand_pipe(quiet(Path::new("/bin/cat")),&[0xA5;32]).is_err());
        println!("unexpected code identity rejected before sending pipe bytes");
        for mode in ["success","crash","denied","timeout","once"] {
            let root=root.join(mode);fs::create_dir(&root)?;
            let dest=root.join("GDesk.app");fixture(&dest,"1.0.0","old")?;
            let stage=root.join(".gdesk-update-native-test");
            fs::DirBuilder::new().mode(0o700).create(&stage)?;
            fixture(&stage.join(PAYLOAD),"1.0.1",mode)?;
            // fixture source is only test material; production ZIP validator
            // restricts accepted app files before any swap.
            let j=Journal{dest:dest.clone(),stage:stage.clone(),old_version:"1.0.0".into(),
                new_version:"1.0.1".into(),old_hash:validate(&dest,&Version::parse("1.0.0")?)?,
                new_hash:validate(&stage.join(PAYLOAD),&Version::parse("1.0.1")?)?,
                screen:false,accessibility:false};
            let _=fs::remove_file(&pidfile);
            let start=Instant::now();
            let answer=transact(&j,&[0xA5;32],Duration::from_secs(2),Duration::from_secs(2));
            let expected=if mode=="success"{mode}else{"old"};
            let deadline=Instant::now()+Duration::from_secs(3);
            let pid=loop{
                let found=fs::read_to_string(&pidfile).ok().and_then(|s|s.split_once(' ').map(|(p,m)|(p.to_owned(),m.to_owned())))
                    .and_then(|(p,m)|if m==expected{p.parse::<u32>().ok()}else{None});
                if let Some(pid)=found {break pid;}
                if Instant::now()>deadline {bail!("signed fixture did not acknowledge {expected}: {answer:?}");}
                thread::sleep(Duration::from_millis(40));
            };
            // Clean only the exact verified test child. No actual GDesk app
            // process, preference, Keychain item or network connection touched.
            signed_child(pid)?;
            unsafe{libc::kill(i32::try_from(pid)?,libc::SIGTERM);libc::waitpid(i32::try_from(pid)?,std::ptr::null_mut(),0);}
            ensure!(answer.is_ok()==(mode=="success"),"unexpected outcome for {mode}: {answer:?}");
            ensure!(journal()?.is_none(),"journal remained for {mode}");
            if mode=="success"{ensure!(j.new_at(&dest) && !stage.exists(),"commit not preserved");}
            else{ensure!(j.old_at(&dest),"rollback failed for {mode}");}
            println!("signed native case {mode}: {} in {:.2}s",if mode=="success"{"commit"}else{"rollback"},start.elapsed().as_secs_f64());
        }
        let recovery=root.join("interrupted");fs::create_dir(&recovery)?;
        let recovery=recovery.canonicalize()?;
        let live=recovery.join("GDesk.app");fixture(&live,"1.0.0","old")?;
        let stage=recovery.join(".gdesk-update-powerloss");
        fs::DirBuilder::new().mode(0o700).create(&stage)?;
        fixture(&stage.join(PAYLOAD),"1.0.1","success")?;
        let j=Journal{dest:live.clone(),stage:stage.clone(),old_version:"1.0.0".into(),new_version:"1.0.1".into(),
            old_hash:validate(&live,&Version::parse("1.0.0")?)?,new_hash:validate(&stage.join(PAYLOAD),&Version::parse("1.0.1")?)?,
            screen:false,accessibility:false};
        crate::preferences::save(RECORD,&j)?;
        replace(&live,&stage)?;
        // Simulated hard interruption: no helper, pipe or in-memory seed.
        assert!(recover_bundle(&j,&live)?);
        assert!(j.old_at(&live) && journal()?.is_none());
        println!("interrupted swap recovered prior signed bundle without a seed");
        Ok(())
    }
}
