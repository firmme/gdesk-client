//! Application-initiated image and file transfers on a separate QUIC stream.
use super::*;
use crate::tools::Panel;
use anyhow::ensure;
use std::time::Duration as Time;
use tokio::time::{sleep, timeout};

const PUSH: u8 = 1;
const PULL: u8 = 2;
const READY: u8 = 1;
const DONE: u8 = 2;
const FAILED: u8 = 0;
const IDLE: Time = Time::from_secs(20);
const WHOLE: Time = Time::from_secs(3600);
const CHUNK: usize = 64 * 1024;

pub fn queue_bulk(p: &mut Panel, request: Request) -> bool {
    if !p.clip_bulk || !p.clip_lazy || p.clip_bulk_busy || request == Request::Test {
        return false;
    }
    p.clip_bulk_request = Some(request);
    p.clip_bulk_busy = true;
    p.clip_bulk_bytes = 0;
    true
}

pub fn cancel_bulk(p: &mut Panel) {
    p.clip_bulk_epoch = p.clip_bulk_epoch.wrapping_add(1);
    p.clip_bulk_request = None;
    p.clip_bulk_busy = false;
    p.paste_ready = None;
    p.paste_wait = None;
}

fn status(p: &PanelRef, message: String) {
    let repaint = {
        let mut p = p.lock().unwrap();
        p.clip_status = message;
        p.repaint.clone()
    };
    if let Some((ctx, id)) = repaint {
        ctx.request_repaint_of(id);
    }
}

fn rate(c: &quinn::Connection) -> u64 {
    if c.remote_address().ip().is_loopback() {
        768 * 1024
    } else {
        3 * 1024 * 1024
    }
}

enum Payload {
    Files(Vec<std::path::PathBuf>),
    Inline(u8, Vec<u8>),
}

async fn read_source(board: impl Board, expected: u32, media_only: bool) -> Result<Payload> {
    tokio::task::spawn_blocking(move || {
        ensure!(board.count() == expected, "剪贴板已改变，请重新粘贴");
        let paths = board.paths()?;
        let payload = if paths.is_empty() {
            let (kind, bytes) = board.read(IMAGE | if media_only { 0 } else { TEXT })?;
            ensure!(bytes.len() <= MAX, "图片超过 32 MiB");
            Payload::Inline(kind, bytes)
        } else {
            Payload::Files(paths)
        };
        ensure!(board.count() == expected, "剪贴板已改变，请重新粘贴");
        Ok(payload)
    })
    .await?
}

async fn send_source(
    tx: &mut quinn::SendStream,
    content: Payload,
    rate: u64,
    mut update: impl FnMut(usize),
) -> Result<()> {
    match content {
        Payload::Files(paths) => {
            tx.write_u8(FILES).await?;
            stream_files::send(tx, paths, rate, &mut update).await?;
        }
        Payload::Inline(kind, data) => {
            tx.write_u8(kind).await?;
            tx.write_u32(data.len() as u32).await?;
            for chunk in data.chunks(CHUNK) {
                sleep(Time::from_secs_f64(chunk.len() as f64 / rate as f64)).await;
                timeout(IDLE, tx.write_all(chunk)).await??;
                update(chunk.len());
            }
        }
    }
    tx.finish()?;
    Ok(())
}

enum Received {
    Files(tempfile::TempDir, Vec<std::path::PathBuf>),
    Inline(u8, Vec<u8>),
}

async fn receive_source(
    rx: &mut quinn::RecvStream,
    mut update: impl FnMut(usize),
) -> Result<Received> {
    let kind = timeout(IDLE, rx.read_u8()).await??;
    if kind == FILES {
        let (dir, paths) = stream_files::receive(rx, &mut update).await?;
        return Ok(Received::Files(dir, paths));
    }
    ensure!(matches!(kind, IMAGE | TEXT), "对端未提供可粘贴的内容");
    let total = timeout(IDLE, rx.read_u32()).await?? as usize;
    ensure!(total <= MAX);
    let mut bytes = vec![0; total];
    for chunk in bytes.chunks_mut(CHUNK) {
        timeout(IDLE, rx.read_exact(chunk)).await??;
        update(chunk.len());
    }
    ensure!(
        timeout(IDLE, rx.read_chunk(1, true)).await??.is_none(),
        "剪贴板数据长度异常"
    );
    Ok(Received::Inline(kind, bytes))
}

async fn publish(
    board: impl Board,
    dst_seq: u32,
    value: Received,
    p: PanelRef,
    viewer_epoch: Option<u64>,
) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        {
            let panel = p.lock().unwrap();
            let allowed = match viewer_epoch {
                Some(epoch) => {
                    panel.clip_bulk_epoch == epoch
                        && panel.clip_bulk_busy
                        && !panel.view_only
                        && panel.clip_lazy
                }
                None => panel.clip_bulk_remote,
            };
            ensure!(allowed, "剪贴板同步已关闭或取消");
        }
        ensure!(board.count() == dst_seq, "本机剪贴板已改变，未覆盖");
        match value {
            Received::Files(dir, paths) => board.publish_files(dir, &paths)?,
            Received::Inline(kind, data) => board.write(kind, data)?,
        };
        Ok(())
    })
    .await?
}

async fn viewer_one(
    board: impl Board,
    c: &quinn::Connection,
    p: &PanelRef,
    request: Request,
    epoch: u64,
) -> Result<()> {
    let baseline = if let Request::Paste(seq) = request {
        seq
    } else {
        board.count()
    };
    let outgoing = match request {
        Request::Paste(_) | Request::Send => Some(
            read_source(
                board.clone(),
                baseline,
                matches!(request, Request::Paste(_)),
            )
            .await?,
        ),
        Request::Fetch => None,
        Request::Test => unreachable!(),
    };
    let (mut tx, mut rx) = timeout(IDLE, c.open_bi()).await??;
    tx.set_priority(-8)?;
    tx.write_u8(if outgoing.is_some() { PUSH } else { PULL })
        .await?;
    ensure!(
        timeout(IDLE, rx.read_u8()).await?? == READY,
        "对端未开启按需同步"
    );
    let mut transmitted = 0;
    let mut next_update = tokio::time::Instant::now();
    let progress = |n: usize| {
        transmitted += n as u64;
        let now = tokio::time::Instant::now();
        if now < next_update {
            return;
        }
        next_update = now + Time::from_millis(250);
        let repaint = {
            let mut p = p.lock().unwrap();
            if p.clip_bulk_epoch != epoch {
                return;
            }
            p.clip_bulk_bytes = transmitted;
            p.repaint.clone()
        };
        if let Some((ctx, id)) = repaint {
            ctx.request_repaint_of(id);
        }
    };
    if let Some(outgoing) = outgoing {
        send_source(&mut tx, outgoing, rate(c), progress).await?;
        ensure!(
            timeout(IDLE, rx.read_u8()).await?? == DONE,
            "对端未写入，可能已换剪贴板或取消"
        );
    } else {
        tx.finish()?;
        let value = receive_source(&mut rx, progress).await?;
        publish(board, baseline, value, p.clone(), Some(epoch)).await?;
    }
    Ok(())
}

async fn cancelled(p: &PanelRef, request: Request, epoch: u64) {
    loop {
        {
            let p = p.lock().unwrap();
            if p.view_only
                || !p.clip_lazy
                || !p.clip_bulk_busy
                || p.clip_bulk_epoch != epoch
                || matches!(request, Request::Paste(seq) if p.paste_wait != Some(seq))
            {
                return;
            }
        }
        sleep(Time::from_millis(40)).await;
    }
}

async fn host_one(
    board: impl Board,
    p: &PanelRef,
    c: &quinn::Connection,
    tx: &mut quinn::SendStream,
    rx: &mut quinn::RecvStream,
) -> Result<()> {
    tx.set_priority(-8)?;
    let command = timeout(IDLE, rx.read_u8()).await??;
    ensure!(matches!(command, PUSH | PULL));
    // CLP1 and this stream can arrive in either order when the switch was just enabled.
    for _ in 0..10 {
        if p.lock().unwrap().clip_bulk_remote {
            break;
        }
        sleep(Time::from_millis(25)).await;
    }
    ensure!(p.lock().unwrap().clip_bulk_remote);
    let baseline = board.count();
    tx.write_u8(READY).await?;
    if command == PUSH {
        let value = receive_source(rx, |_| {}).await?;
        publish(board, baseline, value, p.clone(), None).await?;
        tx.write_u8(DONE).await?;
        tx.finish()?;
    } else {
        let value = read_source(board, baseline, false).await?;
        send_source(tx, value, rate(c), |_| {}).await?;
    }
    Ok(())
}

pub(super) async fn run(
    board: impl Board,
    c: &quinn::Connection,
    p: &PanelRef,
    caller: bool,
) -> Result<()> {
    if caller {
        loop {
            let work = {
                let mut p = p.lock().unwrap();
                p.clip_bulk_request.take().map(|r| (r, p.clip_bulk_epoch))
            };
            let Some((request, epoch)) = work else {
                sleep(Time::from_millis(40)).await;
                continue;
            };
            let result = tokio::select! {
                result = timeout(WHOLE, viewer_one(board.clone(), c, p, request, epoch)) =>
                    result.unwrap_or_else(|_| Err(anyhow::anyhow!("剪贴板传输超时"))),
                () = cancelled(p, request, epoch) => Err(anyhow::anyhow!("已取消粘贴或传输")),
            };
            {
                let mut p = p.lock().unwrap();
                if p.clip_bulk_epoch != epoch {
                    continue;
                }
                p.clip_bulk_busy = false;
                if let Request::Paste(seq) = request {
                    if result.is_ok() && p.clip_lazy && p.paste_wait == Some(seq) && !p.view_only {
                        p.paste_ready = Some(seq);
                    }
                    p.paste_wait = None;
                }
            }
            status(
                p,
                match result {
                    Ok(()) if request == Request::Fetch => "已获取，可在本机粘贴".into(),
                    Ok(()) => "已发送剪贴板".into(),
                    Err(e) => format!("剪贴板：{e}"),
                },
            );
        }
    }
    loop {
        let (mut tx, mut rx) = c.accept_bi().await?;
        if !matches!(
            timeout(WHOLE, host_one(board.clone(), p, c, &mut tx, &mut rx)).await,
            Ok(Ok(()))
        ) {
            // Do not include peer-local paths or clipboard details in errors.
            let _ = timeout(IDLE, tx.write_u8(FAILED)).await;
            let _ = tx.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    #[derive(Default)]
    struct Contents {
        seq: u32,
        written: u32,
        data: Option<(u8, Vec<u8>)>,
        paths: Vec<PathBuf>,
        staged: Option<tempfile::TempDir>,
    }

    #[derive(Default, Clone)]
    struct Mock(Arc<Mutex<Contents>>);

    impl Mock {
        fn copy_text(&self, s: &str) {
            let mut b = self.0.lock().unwrap();
            b.seq += 1;
            b.paths.clear();
            b.data = Some((TEXT, s.as_bytes().to_vec()));
        }

        fn copy_files(&self, paths: Vec<PathBuf>) -> u32 {
            let mut b = self.0.lock().unwrap();
            b.seq += 1;
            b.paths = paths;
            b.data = None;
            b.seq
        }
    }

    impl Board for Mock {
        fn count(&self) -> u32 {
            self.0.lock().unwrap().seq
        }
        fn last_write(&self) -> u32 {
            self.0.lock().unwrap().written
        }
        fn test(&self) -> String {
            String::new()
        }
        fn paths(&self) -> Result<Vec<PathBuf>> {
            Ok(self.0.lock().unwrap().paths.clone())
        }
        fn read(&self, flags: u8) -> Result<(u8, Vec<u8>)> {
            let b = self.0.lock().unwrap();
            b.data
                .clone()
                .filter(|(kind, _)| flags & kind != 0)
                .context("No matching data")
        }
        fn write(&self, kind: u8, data: Vec<u8>) -> Result<u32> {
            let mut b = self.0.lock().unwrap();
            b.seq += 1;
            b.written = b.seq;
            b.paths.clear();
            b.data = Some((kind, data));
            Ok(b.seq)
        }
        fn publish_files(&self, dir: tempfile::TempDir, paths: &[PathBuf]) -> Result<u32> {
            let mut b = self.0.lock().unwrap();
            b.seq += 1;
            b.written = b.seq;
            b.paths = paths.to_vec();
            b.data = None;
            b.staged = Some(dir);
            Ok(b.seq)
        }
    }

    async fn until(check: impl Fn() -> bool) -> Result<()> {
        timeout(Time::from_secs(8), async {
            while !check() {
                sleep(Time::from_millis(20)).await;
            }
        })
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn desktop_clipboard_is_lazy_bidirectional_and_preserves_controls() -> Result<()> {
        let (_a, _b, viewer_quic, host_quic) = crate::tests::pair().await?;
        let viewer = Mock::default();
        let host = Mock::default();
        let p = PanelRef::default();
        let h = PanelRef::default();
        {
            let mut p = p.lock().unwrap();
            p.clip_bulk = true;
            p.clip_lazy = true;
            p.clipboard = TEXT;
            p.enhanced = true;
        }
        {
            let mut h = h.lock().unwrap();
            h.clip_bulk = true;
            h.enhanced = true;
        }
        // Take the forward desktop input stream before the negotiated clipboard stream.
        let (mut controls, _reply) = viewer_quic.open_bi().await?;
        controls.set_priority(10)?;
        controls.write_u8(0).await?;
        let (_input_reply, mut input) = host_quic.accept_bi().await?;
        assert_eq!(input.read_u8().await?, 0);
        let src = tempfile::tempdir()?;
        #[cfg(target_os = "macos")]
        let root = src.path().canonicalize()?;
        #[cfg(not(target_os = "macos"))]
        let root = src.path().to_path_buf();
        let file = root.join("截图.bin");
        let second = root.join("empty.txt");
        let bytes = vec![0xaf; 2 * 1024 * 1024];
        std::fs::write(&file, &bytes)?;
        std::fs::write(&second, [])?;
        let check = async {
            until(|| h.lock().unwrap().clip_bulk_remote).await?;
            let seq = viewer.copy_files(vec![file.clone(), second.clone()]);
            sleep(Time::from_millis(300)).await;
            assert!(host.paths()?.is_empty(), "copy alone transferred data");
            {
                let mut p = p.lock().unwrap();
                p.paste_wait = Some(seq);
                assert!(queue_bulk(&mut p, Request::Paste(seq)));
            }
            sleep(Time::from_millis(220)).await;
            assert!(p.lock().unwrap().clip_bulk_busy);
            assert!(host.paths()?.is_empty(), "partial files became visible");
            controls.write_u8(42).await?;
            assert_eq!(timeout(Time::from_secs(1), input.read_u8()).await??, 42);
            assert!(p.lock().unwrap().clip_bulk_busy);
            cancel_bulk(&mut p.lock().unwrap());
            sleep(Time::from_millis(150)).await;
            assert!(host.paths()?.is_empty(), "cancelled upload got published");
            {
                let mut p = p.lock().unwrap();
                p.paste_wait = Some(seq);
                assert!(queue_bulk(&mut p, Request::Paste(seq)));
            }
            until(|| p.lock().unwrap().paste_ready == Some(seq)).await?;
            let files = host.paths()?;
            assert_eq!(files.len(), 2);
            assert_eq!(std::fs::read(&files[0])?, bytes);
            assert_eq!(std::fs::metadata(&files[1])?.len(), 0);
            viewer.copy_text("新文本");
            until(|| {
                host.0
                    .lock()
                    .unwrap()
                    .data
                    .as_ref()
                    .is_some_and(|x| x.1 == "新文本".as_bytes())
            })
            .await?;
            host.copy_files(vec![file, second]);
            sleep(Time::from_millis(150)).await;
            assert!(viewer.paths()?.is_empty());
            assert!(queue_bulk(&mut p.lock().unwrap(), Request::Fetch));
            until(|| !viewer.paths().unwrap().is_empty()).await?;
            assert_eq!(std::fs::read(&viewer.paths()?[0])?, bytes);
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            let pixel = arboard::ImageData {
                width: 1,
                height: 1,
                bytes: vec![7, 33, 88, 255].into(),
            };
            let png = encode(pixel.clone())?;
            {
                let mut clipboard = host.0.lock().unwrap();
                clipboard.seq += 1;
                clipboard.paths.clear();
                clipboard.data = Some((IMAGE, png));
            }
            assert!(queue_bulk(&mut p.lock().unwrap(), Request::Fetch));
            until(|| {
                viewer
                    .0
                    .lock()
                    .unwrap()
                    .data
                    .as_ref()
                    .is_some_and(|x| x.0 == IMAGE)
            })
            .await?;
            assert_eq!(decode(&viewer.read(IMAGE)?.1)?.bytes, pixel.bytes);
            Ok(())
        };
        tokio::select! {
            r = check => r,
            r = sync(viewer.clone(), &viewer_quic, &p, true, true) => Err(anyhow::anyhow!("viewer ended: {r:?}")),
            r = sync(host.clone(), &host_quic, &h, false, true) => Err(anyhow::anyhow!("host ended: {r:?}")),
        }
    }

    #[tokio::test]
    async fn late_download_cannot_replace_a_new_clipboard() -> Result<()> {
        let board = Mock::default();
        board.copy_text("old");
        let baseline = board.count();
        board.copy_text("new");
        let p = PanelRef::default();
        {
            let mut p = p.lock().unwrap();
            p.clip_lazy = true;
            p.clip_bulk_busy = true;
            p.clip_bulk_bytes = 0;
        }
        assert!(
            publish(
                board.clone(),
                baseline,
                Received::Inline(TEXT, b"late".to_vec()),
                p,
                Some(0)
            )
            .await
            .is_err()
        );
        assert_eq!(board.read(TEXT)?.1, b"new");
        Ok(())
    }
}
