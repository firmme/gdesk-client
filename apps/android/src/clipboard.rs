use super::*;

// The JNI worker queues a single bounded payload. The input channel carries
// only a notification, never image bytes or a path supplied by the network.
static OUT: Mutex<Option<(i64, u8, Vec<u8>)>> = Mutex::new(None);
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
        let Ok(data) = env.convert_byte_array(&data) else {
            return 0;
        };
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let Some((generation, tx)) = &*active else {
            return 0;
        };
        if *generation != id {
            return 0;
        }
        let mut out = OUT.lock().unwrap_or_else(|e| e.into_inner());
        *out = Some((id, kind as u8, data));
        if tx.try_send(format!("clip-send {id}")).is_err() {
            *out = None;
            return 0;
        }
        1
    }))
    .unwrap_or(0)
}
pub(super) fn clear(id: i64) {
    OUT.lock()
        .unwrap_or_else(|e| e.into_inner())
        .take_if(|entry| entry.0 == id);
}
pub(super) fn take(id: i64) -> Option<(u8, Vec<u8>)> {
    OUT.lock()
        .unwrap_or_else(|e| e.into_inner())
        .take_if(|entry| entry.0 == id)
        .map(|(_, kind, data)| (8 | kind, data))
}
pub(super) async fn run(
    c: &quinn::Connection,
    mut jobs: mpsc::Receiver<(u8, Vec<u8>)>,
    event: &Event<'_>,
) -> Result<()> {
    let Some(mut job) = jobs.recv().await else {
        return Ok(());
    };
    let (mut tx, mut rx) = c.open_bi().await?;
    tx.set_priority(-2)?;
    tx.write_all(b"CLP1").await?;
    let mut greeting = [0; 4];
    timeout(Duration::from_secs(5), rx.read_exact(&mut greeting)).await??;
    ensure!(&greeting == b"CLP1");
    loop {
        let (kind, data) = job;
        timeout(Duration::from_secs(60), async {
            tx.write_u8(kind).await?;
            tx.write_u32(data.len() as u32).await?;
            tx.write_all(&data).await?;
            let reply = rx.read_u8().await?;
            let n = rx.read_u32().await? as usize;
            ensure!(
                n <= 32 * 1024 * 1024
                    && (reply == 6 && n <= 4096 || kind == 4 && matches!(reply, 9 | 10 | 40))
            );
            let mut bytes = vec![0; n];
            rx.read_exact(&mut bytes).await?;
            event(&format!("media {reply}"), &bytes)
        })
        .await??;
        let Some(next) = jobs.recv().await else {
            return Ok(());
        };
        job = next;
    }
}
