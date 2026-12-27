use jni::{
    JNIEnv,
    objects::{JByteArray, JObject, JString, JValue},
};
use mobile_controller::{ControllerTx, Identity, commands};
use std::cell::RefCell;
use std::sync::Mutex;

static ACTIVE: Mutex<Option<(i64, ControllerTx)>> = Mutex::new(None);

fn active(id: i64) -> Option<ControllerTx> {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|(generation, tx)| (*generation == id).then(|| tx.clone()))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_gblg_udphole_Main_command(
    mut env: JNIEnv,
    _: JObject,
    id: i64,
    cmd: JString,
)->jni::sys::jboolean {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(cmd) = env.get_string(&cmd) else{return false;};
        active(id).is_some_and(|tx|tx.send(cmd.into()).is_ok())
    })).unwrap_or(false) as jni::sys::jboolean
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_gblg_udphole_Main_queueInput(
    mut env: JNIEnv, _: JObject, id:i64, payload:JString,
)->jni::sys::jboolean {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(raw)=env.get_string(&payload) else{return false;};
        let Ok(batch)=serde_json::from_str::<Vec<String>>(&raw.to_string_lossy()) else{return false;};
        active(id).is_some_and(|tx|tx.send_input_batch(batch).is_ok())
    })).unwrap_or(false) as jni::sys::jboolean
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_gblg_udphole_Main_runClient(
    env: JNIEnv,
    obj: JObject,
    id: i64,
    seed: JByteArray,
    tablet: jni::sys::jboolean,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(bytes) = env.convert_byte_array(seed) else {
            return;
        };
        let Ok(seed) = <[u8; 32]>::try_from(bytes) else {
            return;
        };
        let (tx, rx) = commands(id);
        if let Some((_, old)) = ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace((id, tx))
        {
            old.stop();
        }
        let env = RefCell::new(env);
        let event = |text: &str, bytes: &[u8]| -> anyhow::Result<()> {
            let mut env = env.borrow_mut();
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            let res = env.with_local_frame(8, |env| -> anyhow::Result<()> {
                let s = env.new_string(text)?;
                let b = env.byte_array_from_slice(bytes)?;
                env.call_method(
                    &obj,
                    "event",
                    "(JLjava/lang/String;[B)V",
                    &[JValue::Long(id), JValue::Object(&s), JValue::Object(&b)],
                )?;
                Ok(())
            });
            if res.is_err() && env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            res
        };
        if let Err(e) = rx.run(if tablet != 0 { Identity::AndroidTablet } else { Identity::Android }, seed, env!("CARGO_PKG_VERSION"), &event) {
            let _ = event(&format!("error {e}"), &[]);
        }
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if active
            .as_ref()
            .is_some_and(|(generation, _)| *generation == id)
        {
            *active = None;
        }
    }));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_gblg_udphole_Main_sendMedia(
    env: JNIEnv,
    _: JObject,
    id: i64,
    kind: i32,
    data: JByteArray,
) -> u8 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !matches!(kind, 2 | 32) || !matches!(env.get_array_length(&data), Ok(1..=8388608)) {
            return 0;
        }
        let Some(tx) = active(id) else {
            return 0;
        };
        env.convert_byte_array(&data)
            .is_ok_and(|bytes| tx.legacy_media(kind, bytes).is_ok()) as u8
    }))
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_gblg_udphole_Main_queueClipboardBulk(
    env: JNIEnv,
    _: JObject,
    id: i64,
    kind: i32,
    data: JByteArray,
) -> u8 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let limit = if kind == 2 {
            8 * 1024 * 1024
        } else {
            256 * 1024
        };
        if !matches!(env.get_array_length(&data), Ok(n) if n > 0 && n <= limit) {
            return 0;
        }
        let Some(tx) = active(id) else {
            return 0;
        };
        env.convert_byte_array(&data)
            .is_ok_and(|bytes| tx.clipboard(kind, bytes).is_ok()) as u8
    }))
    .unwrap_or(0)
}

/// Local-only callbacks on the concrete Android API grant. Never routed from a peer.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_gblg_udphole_HostNative_signal(
    mut env:JNIEnv,_:JObject,id:i64,sid:JString,kind:JString,body:JString
)->u8{
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
        let Some(tx)=active(id) else{return 0};
        let (Ok(sid),Ok(kind),Ok(body))=(env.get_string(&sid),env.get_string(&kind),env.get_string(&body))else{return 0};
        tx.host_signal(&String::from(sid),&String::from(kind),&String::from(body)) as u8
    })).unwrap_or(0)
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_gblg_udphole_HostNative_video(
    mut env:JNIEnv,_:JObject,id:i64,sid:JString,epoch:i32,sw:i32,sh:i32,w:i32,h:i32,
    key:u8,csd:JByteArray,data:JByteArray,
)->u8{
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
        let Some(tx)=active(id) else{return 0};
        if epoch<=0 || !(1..=16384).contains(&sw)||!(1..=16384).contains(&sh)||
            !(2..=4096).contains(&w)||!(2..=4096).contains(&h)||
            !matches!(env.get_array_length(&csd),Ok(0..=65536))||
            !matches!(env.get_array_length(&data),Ok(1..=4194304)){return 0}
        let Ok(sid)=env.get_string(&sid) else{return 0};
        let(Ok(csd),Ok(bytes))=(env.convert_byte_array(&csd),env.convert_byte_array(&data))else{return 0};
        tx.host_video(&String::from(sid),mobile_controller::HostFrame{
            epoch:epoch as u32,source:[sw as u32,sh as u32],size:[w as u32,h as u32],key:key!=0,csd,bytes,
        }) as u8
    })).unwrap_or(0)
}
