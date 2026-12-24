use super::*;

// The JNI worker queues a single bounded payload. The input channel carries
// only a notification, never image bytes or a path supplied by the network.
static OUT: Mutex<std::collections::BTreeMap<i64,(u8,Vec<u8>)>>=Mutex::new(std::collections::BTreeMap::new());
pub(super) fn enqueue(sender:&ControllerTx,kind:i32,data:Vec<u8>)->std::result::Result<(),SubmitError>{
    if !matches!(kind,2|32) || data.is_empty() || data.len()>8*1024*1024 {return Err(SubmitError::Invalid);}
    let mut out=OUT.lock().unwrap_or_else(|e|e.into_inner());
    if out.contains_key(&sender.id){return Err(SubmitError::Full);}
    out.insert(sender.id,(kind as u8,data));
    if let Err(e)=sender.send(format!("clip-send {}",sender.id)){out.remove(&sender.id); return Err(e);}
    Ok(())
}
pub(super) fn clear(id:i64){ OUT.lock().unwrap_or_else(|e|e.into_inner()).remove(&id); }
pub(super) fn take(id:i64)->Option<(u8,Vec<u8>)>{OUT.lock().unwrap_or_else(|e|e.into_inner()).remove(&id).map(|(k,v)|(8|k,v))}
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
