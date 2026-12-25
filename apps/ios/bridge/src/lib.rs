//! Small audited FFI surface. No platform-specific transport or alternate login path.
use mobile_controller::{ControllerRx, ControllerTx, Identity, SubmitError, commands};
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle, ThreadId},
};
use zeroize::Zeroizing;

pub type GDeskEventFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, *const u8, usize, *const u8, usize);
#[derive(Clone, Copy)]
struct Sink {
    callback: GDeskEventFn,
    ctx: *mut c_void,
}
// The C contract keeps ctx alive until destroy joins; calls for a single handle
// are serialized on its worker. Rust never dereferences this pointer.
unsafe impl Send for Sink {}
impl Sink {
    fn emit(self, h: u64, generation: u64, name: &str, data: &[u8]) {
        unsafe {
            (self.callback)(
                self.ctx,
                h,
                generation,
                name.as_ptr(),
                name.len(),
                data.as_ptr(),
                data.len(),
            )
        }
    }
}
type Creator = (Zeroizing<[u8; 32]>, Identity, Option<String>, Sink);
struct State {
    pending: Option<Creator>,
    tx: Option<ControllerTx>,
    worker: Option<JoinHandle<()>>,
    worker_id: Option<ThreadId>,
    joining: bool,
    destroyed: bool,
}
struct Entry {
    state: Mutex<State>,
    done: Condvar,
}
static ENTRIES: LazyLock<Mutex<BTreeMap<u64, Arc<Entry>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);
const BAD: i32 = -1;
const CLOSED: i32 = -2;
const FULL: i32 = -3;
const FAIL: i32 = -4;
const SELF: i32 = -5;
fn guard<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn lookup(h: u64) -> Option<Arc<Entry>> {
    guard(&ENTRIES).get(&h).cloned()
}
fn code(r: Result<(), SubmitError>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(SubmitError::Closed) => CLOSED,
        Err(SubmitError::Full) => FULL,
        Err(SubmitError::Invalid) => BAD,
    }
}
fn catch(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(FAIL)
}
// SAFETY: as in the public header, each non-null pointer must address len readable bytes
// throughout its call. No borrowed C byte buffers are retained.
unsafe fn bytes<'a>(p: *const u8, n: usize, limit: usize) -> Option<&'a [u8]> {
    if p.is_null() || n == 0 || n > limit {
        None
    } else {
        Some(unsafe { std::slice::from_raw_parts(p, n) })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn gdesk_ios_abi_version() -> u32 {
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gdesk_ios_create(
    seed: *const u8,
    n: usize,
    device: *const u8,
    len: usize,
    callback: Option<GDeskEventFn>,
    ctx: *mut c_void,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(cb) = callback else { return 0 };
        let Some(s) = (unsafe { bytes(seed, n, 32) }).and_then(|s| <[u8; 32]>::try_from(s).ok())
        else {
            return 0;
        };
        // Retain the ABI and legacy family-only values. A new Swift client
        // supplies family + newline + a bounded display-only marketing name.
        let Some(raw)=(unsafe { bytes(device,len,96) }).and_then(|b|std::str::from_utf8(b).ok()) else{return 0;};
        let (family,model)=raw.split_once('\n').map_or((raw,None),|(f,m)|(f,Some(m)));
        let kind=match family{"iPhone"=>Identity::IPhone,"iPad"=>Identity::IPad,_=>return 0};
        let model=model.filter(|m|m.starts_with(family) && m.len()<=64 &&
            m.bytes().all(|b|b.is_ascii_alphanumeric()||b" -+.,()[]".contains(&b))).map(str::to_owned);
        let mut map = guard(&ENTRIES);
        if map.len() >= 16 {
            return 0;
        }
        let h = NEXT.fetch_add(1, Ordering::Relaxed);
        if h == 0 || h > i64::MAX as u64 {
            return 0;
        }
        map.insert(
            h,
            Arc::new(Entry {
                state: Mutex::new(State {
                    pending: Some((Zeroizing::new(s), kind, model, Sink { callback: cb, ctx })),
                    tx: None,
                    worker: None,
                    worker_id: None,
                    joining: false,
                    destroyed: false,
                }),
                done: Condvar::new(),
            }),
        );
        h
    }))
    .unwrap_or(0)
}

type Runner = Box<
    dyn FnOnce(
            ControllerRx,
            Identity,
            [u8; 32],
            Option<String>,
            &mobile_controller::Event<'_>,
        ) -> Result<(), String>
        + Send,
>;
fn start(h: u64, run: Runner) -> i32 {
    let Some(entry) = lookup(h) else {
        return CLOSED;
    };
    let mut state = guard(&entry.state);
    if state.destroyed || state.joining {
        return CLOSED;
    }
    let Some((seed, kind, model, sink)) = state.pending.take() else {
        return if state.tx.is_some() { FULL } else { CLOSED };
    };
    let (tx, rx) = commands(h as i64);
    let worker = thread::Builder::new()
        .name("gdesk-ios-session".into())
        .spawn(move || {
            let generation = Cell::new(0);
            let event = |name: &str, data: &[u8]| -> anyhow::Result<()> {
                if let Some(gen_id) = name
                    .strip_prefix("video ")
                    .and_then(|s| s.split_ascii_whitespace().next())
                    .and_then(|s| s.parse().ok())
                {
                    generation.set(gen_id);
                }
                sink.emit(h, generation.get(), name, data);
                Ok(())
            };
            match catch_unwind(AssertUnwindSafe(|| run(rx, kind, *seed, model, &event))) {
                Ok(Ok(())) => (),
                Ok(Err(e)) => sink.emit(h, generation.get(), &format!("error {e}"), &[]),
                Err(_) => sink.emit(
                    h,
                    generation.get(),
                    "error Mobile controller stopped unexpectedly",
                    &[],
                ),
            }
            sink.emit(h, generation.get(), "closed", &[]);
        });
    match worker {
        Ok(worker) => {
            state.worker_id = Some(worker.thread().id());
            state.worker = Some(worker);
            state.tx = Some(tx);
            0
        }
        Err(_) => FAIL,
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn gdesk_ios_start(h: u64) -> i32 {
    catch(|| {
        start(
            h,
            Box::new(|rx, k, s, model, event| rx.run_named(k, s, env!("CARGO_PKG_VERSION"), model.as_deref(), event)),
        )
    })
}
fn sender(h: u64) -> Result<ControllerTx, i32> {
    let entry = lookup(h).ok_or(CLOSED)?;
    let state = guard(&entry.state);
    if state.destroyed || state.joining {
        return Err(CLOSED);
    }
    state.tx.clone().ok_or(CLOSED)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gdesk_ios_send(h: u64, p: *const u8, n: usize) -> i32 {
    catch(|| {
        let Some(s) =
            (unsafe { bytes(p, n, 1024 * 1024) }).and_then(|s| std::str::from_utf8(s).ok())
        else {
            return BAD;
        };
        match sender(h) {
            Ok(tx) => code(tx.send(s.to_owned())),
            Err(e) => e,
        }
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gdesk_ios_clipboard(h: u64, kind: i32, p: *const u8, n: usize) -> i32 {
    catch(|| {
        if !matches!(kind, 0 | 1 | 2 | 32) {
            return BAD;
        }
        let Some(data) = (unsafe {
            bytes(
                p,
                n,
                if kind == 2 {
                    8 * 1024 * 1024
                } else {
                    256 * 1024
                },
            )
        }) else {
            return BAD;
        };
        match sender(h) {
            Ok(tx) => code(tx.clipboard(kind, data.to_vec())),
            Err(e) => e,
        }
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn gdesk_ios_stop(h: u64) -> i32 {
    catch(|| {
        let Some(entry) = lookup(h) else {
            return CLOSED;
        };
        let mut s = guard(&entry.state);
        if s.destroyed {
            return CLOSED;
        }
        if let Some(tx) = &s.tx {
            tx.stop()
        } else {
            s.pending.take();
        }
        0
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn gdesk_ios_destroy(h: u64) -> i32 {
    catch(|| {
        let Some(entry) = lookup(h) else {
            return CLOSED;
        };
        let mut s = guard(&entry.state);
        if s.worker_id == Some(thread::current().id()) {
            return SELF;
        }
        while s.joining {
            s = entry.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if s.destroyed {
            return 0;
        }
        s.joining = true;
        s.pending.take();
        if let Some(tx) = s.tx.take() {
            tx.stop()
        }
        let worker = s.worker.take();
        drop(s);
        let ok = worker.is_none_or(|t| t.join().is_ok());
        let mut s = guard(&entry.state);
        s.worker_id = None;
        s.joining = false;
        s.destroyed = true;
        drop(s);
        entry.done.notify_all();
        guard(&ENTRIES).remove(&h);
        if ok { 0 } else { FAIL }
    })
}
#[cfg(test)]
mod tests;
