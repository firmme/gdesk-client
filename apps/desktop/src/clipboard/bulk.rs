//! Application-initiated image and file transfers on a separate QUIC stream.
use super::*;
use crate::tools::Panel;
use anyhow::ensure;
use std::time::Duration as Time;
use tokio::time::{sleep, timeout};

const PUSH: u8 = 1;
const PULL: u8 = 2;
const PULL_COPY: u8 = 3;
const PULL_OFFER: u8 = 5;
const NO_MEDIA: u8 = 3;
const LARGE_FILES: u8 = 4;
const COPY_LOOKAHEAD: u64 = 8 * 1024 * 1024;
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
    p.clip_copy.clear();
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
    Files(Vec<std::path::PathBuf>, FileAccess),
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
            Payload::Files(paths, board.file_access())
        };
        ensure!(board.count() == expected, "剪贴板已改变，请重新粘贴");
        Ok(payload)
    })
    .await?
}

async fn large_batch(value: &Payload) -> Result<bool> {
    match value {
        Payload::Files(paths, access) => {
            let paths = paths.clone();
            let access = *access;
            tokio::task::spawn_blocking(move || access.local(|| stream_files::larger_than(&paths, COPY_LOOKAHEAD)))
                .await?
        }
        Payload::Inline(..) => Ok(false),
    }
}

async fn send_source(
    tx: &mut quinn::SendStream,
    content: Payload,
    rate: u64,
    mut update: impl FnMut(usize),
) -> Result<()> {
    match content {
        Payload::Files(paths, access) => {
            tx.write_u8(FILES).await?;
            stream_files::send(access, tx, paths, rate, &mut update).await?;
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
    access: FileAccess,
    rx: &mut quinn::RecvStream,
    mut update: impl FnMut(usize),
) -> Result<Received> {
    let kind = timeout(IDLE, rx.read_u8()).await??;
    if kind == FILES {
        let (dir, paths) = stream_files::receive(access, rx, &mut update).await?;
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
) -> Result<u32> {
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
            Received::Files(dir, paths) => board.publish_files_at(dir, &paths, dst_seq),
            Received::Inline(kind, data) => board.write(kind, data),
        }
    })
    .await?
}

enum Completion {
    Sent,
    Fetched(u32),
    NoMedia,
}

async fn viewer_one(
    board: impl Board,
    c: &quinn::Connection,
    p: &PanelRef,
    request: Request,
    epoch: u64,
) -> Result<Completion> {
    let baseline = match request {
        Request::Paste(seq)
        | Request::Mirror(seq)
        | Request::Changed { local: seq, .. }
        | Request::CopySelection { local: seq, .. } => seq,
        _ => board.count(),
    };
    let outgoing = match request {
        Request::Paste(_) | Request::Mirror(_) | Request::Send => Some(
            read_source(
                board.clone(),
                baseline,
                matches!(request, Request::Paste(_) | Request::Mirror(_)),
            )
            .await?,
        ),
        Request::Fetch | Request::Changed { .. } | Request::CopySelection { .. } => None,
        Request::Test => unreachable!(),
    };
    if let (Request::Mirror(seq), Some(source)) = (request, &outgoing)
        && large_batch(source).await?
    {
        // No network bytes until the controller returns to the destination window.
        timeout(Time::from_secs(120), async {
            while {
                let q = p.lock().unwrap();
                !q.clip_copy.viewer_focused && q.paste_wait != Some(seq)
            } {
                sleep(Time::from_millis(40)).await;
            }
        })
        .await
        .context("等待粘贴已过期")?;
        ensure!(board.count() == seq, "本机剪贴板已改变");
    }
    let (mut tx, mut rx) = timeout(IDLE, c.open_bi()).await??;
    tx.set_priority(-8)?;
    let copy = matches!(
        request,
        Request::CopySelection { .. } | Request::Changed { .. }
    );
    if let Request::CopySelection { ticket, .. } = request {
        tx.write_u8(PULL_COPY).await?;
        tx.write_u64(ticket).await?;
    } else if let Request::Changed { source, .. } = request {
        tx.write_u8(PULL_OFFER).await?;
        tx.write_u32(source).await?;
    } else {
        tx.write_u8(if outgoing.is_some() { PUSH } else { PULL })
            .await?;
    }
    match timeout(IDLE, rx.read_u8()).await?? {
        READY => {}
        NO_MEDIA if copy => {
            tx.finish()?;
            return Ok(Completion::NoMedia);
        }
        LARGE_FILES if copy => {
            {
                let mut panel = p.lock().unwrap();
                ensure!(panel.clip_bulk_epoch == epoch && panel.clip_bulk_busy);
                panel.clip_copy.deferred = true;
            }
            status(p, "远端文件已复制，切回本机时取回".into());
            timeout(Time::from_secs(120), async {
                while !p.lock().unwrap().clip_copy.local_target {
                    sleep(Time::from_millis(40)).await;
                }
            })
            .await
            .context("等待取回已过期，请重新复制")?;
            ensure!(board.count() == baseline, "本机剪贴板已改变，未覆盖");
            tx.write_u8(READY).await?;
            p.lock().unwrap().clip_copy.deferred = false;
        }
        _ => anyhow::bail!("对端未开启同步，或复制内容已改变"),
    }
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
        Ok(Completion::Sent)
    } else {
        tx.finish()?;
        let value = receive_source(board.file_access(), &mut rx, progress).await?;
        ensure!(
            !copy || !matches!(value, Received::Inline(TEXT, _)),
            "远端复制格式已改变"
        );
        let seq = publish(board, baseline, value, p.clone(), Some(epoch)).await?;
        Ok(Completion::Fetched(seq))
    }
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

// Observe only a copy initiated on this session. Never pull an old clipboard if
// the key was ignored or the selection was empty. Lookup on a dedicated stream
// also keeps key releases and video independent of file IO and transfer time.
async fn copied_source(
    board: impl Board,
    p: &PanelRef,
    ticket: u64,
) -> Result<Option<(u32, Payload, bool)>> {
    let start = tokio::time::Instant::now();
    while start.elapsed() < Time::from_secs(3) {
        let baseline = {
            let panel = p.lock().unwrap();
            ensure!(panel.clip_bulk_remote && panel.clip_copy.negotiated);
            panel.clip_copy.watched(ticket)
        };
        if let Some(before) = baseline {
            let seq = board.count();
            if seq != before && seq != 0 && seq != board.last_write() && board.media() {
                let value = read_source(board.clone(), seq, true).await?;
                let large = large_batch(&value).await?;
                return Ok(Some((seq, value, large)));
            }
            if seq != before && seq != 0 && !board.media() {
                return Ok(None); // Text is already handled by CLP1.
            }
        }
        sleep(Time::from_millis(20)).await;
    }
    Ok(None)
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
    ensure!(matches!(command, PUSH | PULL | PULL_COPY | PULL_OFFER));
    // CLP1 and this stream can arrive in either order when the switch was just enabled.
    for _ in 0..10 {
        if p.lock().unwrap().clip_bulk_remote {
            break;
        }
        sleep(Time::from_millis(25)).await;
    }
    ensure!(p.lock().unwrap().clip_bulk_remote);
    if command == PULL_COPY || command == PULL_OFFER {
        let selected = if command == PULL_OFFER {
            let seq = timeout(IDLE, rx.read_u32()).await??;
            {
                let q = p.lock().unwrap();
                ensure!(q.can_share_clipboard() && q.clip_copy.offers && q.clip_copy.offered == Some(seq));
            }
            ensure!(seq != 0 && seq == board.count() && seq != board.last_write() && board.media());
            let source = read_source(board.clone(), seq, true).await?;
            let large = large_batch(&source).await?;
            Some((seq, source, large))
        } else {
            let ticket = timeout(IDLE, rx.read_u64()).await??;
            copied_source(board.clone(), p, ticket).await?
        };
        let Some((seq, source, large)) = selected else {
            tx.write_u8(NO_MEDIA).await?;
            tx.finish()?;
            return Ok(());
        };
        if large {
            tx.write_u8(LARGE_FILES).await?;
            ensure!(timeout(Time::from_secs(125), rx.read_u8()).await?? == READY);
        } else {
            tx.write_u8(READY).await?;
        }
        ensure!(
            p.lock().unwrap().clip_bulk_remote && board.count() == seq,
            "复制内容已改变"
        );
        return send_source(tx, source, rate(c), |_| {}).await;
    }
    let baseline = board.count();
    tx.write_u8(READY).await?;
    if command == PUSH {
        let value = receive_source(board.file_access(), rx, |_| {}).await?;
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
                p.clip_copy.active = None;
                p.clip_copy.mirrored = None;
                p.clip_copy.deferred = false;
                if let Ok(Completion::Fetched(seq)) = &result {
                    p.clip_copy.remote_origin = Some(*seq);
                }
                if let Request::Paste(seq) | Request::Mirror(seq) = request {
                    if result.is_ok() {
                        p.clip_copy.remote_origin = Some(seq);
                    }
                    if result.is_ok() && p.clip_lazy && p.paste_wait == Some(seq) && !p.view_only {
                        p.paste_ready = Some(seq);
                    }
                    p.paste_wait = None;
                }
            }
            let message = match result {
                Ok(Completion::NoMedia) => continue,
                Ok(Completion::Fetched(_)) => "已复制到本机，可以粘贴".into(),
                Ok(Completion::Sent) => "已写入远端剪贴板，可以粘贴".into(),
                Err(e) => format!("剪贴板：{e}"),
            };
            p.lock().unwrap().clip_copy.notice = Some((message.clone(), std::time::Instant::now()));
            status(p, message);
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
        fn media(&self) -> bool {
            let b = self.0.lock().unwrap();
            !b.paths.is_empty() || matches!(b.data, Some((IMAGE, _)))
        }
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

    fn gesture_panels() -> (PanelRef, PanelRef) {
        let p = PanelRef::default();
        let h = PanelRef::default();
        for item in [&p, &h] {
            let mut q = item.lock().unwrap();
            q.owner_desktop = true;
            q.enhanced = true;
            q.clip_bulk = true;
            q.clip_copy.negotiated = true;
        }
        p.lock().unwrap().clip_lazy = true;
        p.lock().unwrap().clipboard = TEXT;
        (p, h)
    }

    fn dispatch_copy(p: &PanelRef, h: &PanelRef, local: u32, remote: u32) -> Result<()> {
        let ticket =
            begin_remote_copy(&mut p.lock().unwrap(), local).context("Copy not handled")?;
        // Same ordering as a viewer Copy event: first watch, then the application's normal copy.
        h.lock().unwrap().clip_copy.watch(ticket, remote);
        Ok(())
    }

    async fn copied_media_scenario(
        viewer: impl Board,
        check_files: impl Fn() -> Result<Vec<PathBuf>>,
    ) -> Result<()> {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let host = Mock::default();
        let (p, h) = gesture_panels();
        let src = tempfile::tempdir()?;
        #[cfg(target_os = "macos")]
        let root = src.path().canonicalize()?;
        #[cfg(not(target_os = "macos"))]
        let root = src.path().to_path_buf();
        let file = root.join("中文 fixture.txt");
        std::fs::write(&file, b"GDesk paste fixture")?;
        let png = encode(arboard::ImageData {
            width: 2,
            height: 1,
            bytes: vec![255, 0, 0, 255, 0, 255, 0, 255].into(),
        })?;
        let check = async {
            until(|| h.lock().unwrap().clip_bulk_remote).await?;
            // Existing remote clipboard is not read simply by connecting or pressing Copy without any selection.
            host.copy_files(vec![file.clone()]);
            dispatch_copy(&p, &h, viewer.count(), host.count())?;
            let before = viewer.count();
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            ensure!(viewer.count() == before);
            dispatch_copy(&p, &h, viewer.count(), host.count())?;
            host.copy_files(vec![file.clone()]);
            until(|| p.lock().unwrap().clip_copy.remote_origin.is_some()).await?;
            let received = check_files()?;
            ensure!(received.len() == 1 && received[0].file_name() == file.file_name());
            ensure!(std::fs::read(&received[0])? == b"GDesk paste fixture");
            ensure!(p.lock().unwrap().clip_copy.already_remote(viewer.count()));
            // Distinct source generation after a screenshot, even if text happens to be advertised too.
            dispatch_copy(&p, &h, viewer.count(), host.count())?;
            {
                let mut b = host.0.lock().unwrap();
                b.seq += 1;
                b.paths.clear();
                b.data = Some((IMAGE, png.clone()));
            }
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            let bytes = viewer.read(IMAGE)?.1;
            ensure!(decode(&bytes)?.bytes == decode(&png)?.bytes);
            Ok(())
        };
        tokio::select! {
            r=check=>r,
            r=sync(viewer.clone(),&c,&p,true,true)=>r,
            r=sync(host.clone(),&d,&h,false,true)=>r,
        }
    }

    #[tokio::test]
    async fn copy_gesture_files_and_images_no_stale_or_echo() -> Result<()> {
        let b = Mock::default();
        copied_media_scenario(b.clone(), || b.paths()).await
    }

    #[tokio::test]
    async fn large_remote_copy_waits_for_local_destination_and_preserves_newer_copy() -> Result<()>
    {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let viewer = Mock::default();
        let host = Mock::default();
        let (p, h) = gesture_panels();
        let src = tempfile::tempdir()?;
        #[cfg(target_os = "macos")]
        let base = src.path().canonicalize()?;
        #[cfg(not(target_os = "macos"))]
        let base = src.path().to_path_buf();
        let file = base.join("large.bin");
        std::fs::File::create(&file)?.set_len(COPY_LOOKAHEAD + 1)?;
        let check = async {
            until(|| h.lock().unwrap().clip_bulk_remote).await?;
            dispatch_copy(&p, &h, viewer.count(), host.count())?;
            host.copy_files(vec![file.clone()]);
            until(|| p.lock().unwrap().clip_copy.deferred).await?;
            sleep(Time::from_millis(120)).await;
            ensure!(p.lock().unwrap().clip_bulk_bytes == 0 && viewer.paths()?.is_empty());
            viewer.copy_text("a newer local copy");
            p.lock().unwrap().clip_copy.local_target = true;
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            ensure!(viewer.read(TEXT)?.1 == b"a newer local copy" && viewer.paths()?.is_empty());
            until(|| {
                host.read(TEXT)
                    .is_ok_and(|(_, v)| v == b"a newer local copy")
            })
            .await?;
            dispatch_copy(&p, &h, viewer.count(), host.count())?;
            host.copy_files(vec![file]);
            until(|| p.lock().unwrap().clip_copy.deferred).await?;
            p.lock().unwrap().clip_copy.local_target = true;
            timeout(Time::from_secs(40), async {
                while p.lock().unwrap().clip_bulk_busy {
                    sleep(Time::from_millis(20)).await;
                }
            })
            .await?;
            let files = viewer.paths()?;
            ensure!(
                files.len() == 1 && std::fs::metadata(&files[0])?.len() == COPY_LOOKAHEAD + 1,
                "transfer did not finish: {}",
                p.lock().unwrap().clip_status
            );
            Ok(())
        };
        tokio::select! { r=check=>r,r=sync(viewer.clone(),&c,&p,true,true)=>r,r=sync(host.clone(),&d,&h,false,true)=>r }
    }

    fn change_panels() -> (PanelRef, PanelRef) {
        let (p, h) = gesture_panels();
        for item in [&p, &h] {
            item.lock().unwrap().clip_copy.offers = true;
        }
        (p, h)
    }

    impl Mock {
        fn copy_image(&self, png: Vec<u8>) -> u32 {
            let mut b = self.0.lock().unwrap();
            b.seq += 1;
            b.paths.clear();
            b.data = Some((IMAGE, png));
            b.seq
        }
    }

    #[test]
    fn clipboard_automatic_changes_require_authorized_session_opt_in_and_full_desktop() {
        let (p, _) = change_panels();
        let mut p = p.lock().unwrap();
        p.owner_desktop = false;
        ensure_rejected(&mut p);
        p.owner_desktop = true;
        p.view_only = true;
        ensure_rejected(&mut p);
        p.view_only = false;
        p.app_window = true;
        ensure_rejected(&mut p);
        p.app_window = false;
        p.clipboard = 0;
        ensure_rejected(&mut p);
        p.clipboard = TEXT;
        p.clip_copy.offers = false;
        ensure_rejected(&mut p);
    }

    fn ensure_rejected(p: &mut Panel) {
        assert!(!super::super::copy_gesture::queue_change(p, 1, Some(2)));
        assert!(!super::super::copy_gesture::queue_change(p, 1, None));
        assert!(!p.clip_bulk_busy && p.clip_bulk_request.is_none());
    }

    #[tokio::test]
    async fn clipboard_changes_without_keyboard_or_manual_requests() -> Result<()> {
        clipboard_change_roundtrip(false).await
    }

    #[tokio::test]
    async fn accepted_assistance_reuses_clipboard_file_image_transport_both_directions() -> Result<()> {
        clipboard_change_roundtrip(true).await
    }

    fn use_assistance(viewer: &PanelRef, host: &PanelRef) {
        for panel in [viewer, host] {
            let mut panel = panel.lock().unwrap();
            panel.owner_desktop = false;
            panel.requested_kind = Some(protocol::Kind::Assist);
            assert!(panel.can_share_clipboard() && !panel.hot_switch);
        }
    }

    async fn clipboard_change_roundtrip(assistance: bool) -> Result<()> {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let (p, h) = change_panels();
        if assistance { use_assistance(&p, &h); }
        let view = Mock::default();
        let host = Mock::default();
        let tmp = tempfile::tempdir()?;
        #[cfg(target_os = "macos")]
        let root = tmp.path().canonicalize()?;
        #[cfg(not(target_os = "macos"))]
        let root = tmp.path().to_path_buf();
        let left = root.join("local.txt");
        let right = root.join("remote.txt");
        std::fs::write(&left, b"local file fixture")?;
        std::fs::write(&right, b"remote file fixture")?;
        let p1 = encode(arboard::ImageData {
            width: 1,
            height: 1,
            bytes: vec![7, 33, 88, 255].into(),
        })?;
        let p2 = encode(arboard::ImageData {
            width: 1,
            height: 1,
            bytes: vec![88, 33, 7, 255].into(),
        })?;
        let local_initial = view.copy_files(vec![left.clone()]);
        let remote_initial = host.copy_files(vec![right.clone()]);
        let check = async {
            until(|| h.lock().unwrap().clip_bulk_remote).await?;
            sleep(Time::from_millis(450)).await;
            ensure!(
                view.count() == local_initial && host.count() == remote_initial,
                "pre-session clipboard was transferred"
            );
            let old = host.count();
            view.copy_files(vec![left.clone()]);
            until(|| host.count() != old).await?;
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            let files = host.paths()?;
            ensure!(files.len() == 1 && files[0].file_name() == left.file_name());
            ensure!(std::fs::read(&files[0])? == b"local file fixture");
            let view_gen = view.count();
            let host_gen = host.count();
            sleep(Time::from_millis(500)).await;
            ensure!(
                view.count() == view_gen && host.count() == host_gen,
                "file echo"
            );
            host.copy_files(vec![right.clone()]);
            until(|| view.count() != view_gen).await?;
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            let files = view.paths()?;
            ensure!(files.len() == 1 && files[0].file_name() == right.file_name());
            ensure!(std::fs::read(&files[0])? == b"remote file fixture");
            let seq = host.count();
            view.copy_image(p1.clone());
            until(|| host.count() != seq).await?;
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            ensure!(decode(&host.read(IMAGE)?.1)?.bytes == decode(&p1)?.bytes);
            let seq = view.count();
            host.copy_image(p2.clone());
            until(|| view.count() != seq).await?;
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            ensure!(decode(&view.read(IMAGE)?.1)?.bytes == decode(&p2)?.bytes);
            let (a, b) = (view.count(), host.count());
            sleep(Time::from_millis(450)).await;
            ensure!(view.count() == a && host.count() == b, "image echo");
            p.lock().unwrap().clipboard = 0;
            p.lock().unwrap().clip_lazy = false;
            until(|| !h.lock().unwrap().clip_bulk_remote).await?;
            view.copy_files(vec![left]);
            host.copy_files(vec![right]);
            let (a, b) = (view.count(), host.count());
            sleep(Time::from_millis(450)).await;
            ensure!(
                view.count() == a && host.count() == b,
                "disabled session copied media"
            );
            Ok(())
        };
        tokio::select! {
            r=check=>r,
            r=sync(view.clone(),&c,&p,true,true)=>Err(anyhow::anyhow!("viewer ended: {r:?}")),
            r=sync(host.clone(),&d,&h,false,true)=>Err(anyhow::anyhow!("host ended: {r:?}")),
        }
    }

    #[test]
    fn clipboard_lookahead_threshold_is_total_batch_and_strictly_greater() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        #[cfg(target_os = "macos")]
        let root = tmp.path().canonicalize()?;
        #[cfg(not(target_os = "macos"))]
        let root = tmp.path().to_path_buf();
        let a = root.join("first.bin");
        let b = root.join("second.bin");
        std::fs::File::create(&a)?.set_len(COPY_LOOKAHEAD / 2)?;
        std::fs::File::create(&b)?.set_len(COPY_LOOKAHEAD / 2)?;
        assert!(!stream_files::larger_than(&[a.clone(), b.clone()], COPY_LOOKAHEAD)?);
        std::fs::File::create(&b)?.set_len(COPY_LOOKAHEAD / 2 + 1)?;
        assert!(stream_files::larger_than(&[a, b], COPY_LOOKAHEAD)?);
        Ok(())
    }

    #[tokio::test]
    async fn assistance_clipboard_large_automatic_jobs_defer_and_ack_one_paste() -> Result<()> {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let (p, h) = change_panels();
        use_assistance(&p, &h);
        let view = Mock::default();
        let host = Mock::default();
        let tmp = tempfile::tempdir()?;
        #[cfg(target_os = "macos")]
        let root = tmp.path().canonicalize()?;
        #[cfg(not(target_os = "macos"))]
        let root = tmp.path().to_path_buf();
        let file = root.join("large.bin");
        std::fs::File::create(&file)?.set_len(COPY_LOOKAHEAD + 1)?;
        let check = async {
            until(|| h.lock().unwrap().clip_bulk_remote).await?;
            let seq = view.copy_files(vec![file.clone()]);
            until(|| p.lock().unwrap().clip_copy.mirrored == Some(seq)).await?;
            sleep(Time::from_millis(300)).await;
            ensure!(p.lock().unwrap().clip_bulk_bytes == 0 && host.paths()?.is_empty());
            {
                let mut panel = p.lock().unwrap();
                panel.paste_wait = Some(seq);
                ensure!(panel.paste_ready.is_none());
            }
            sleep(Time::from_millis(350)).await;
            ensure!(p.lock().unwrap().paste_ready.is_none() && host.paths()?.is_empty());
            timeout(Time::from_secs(30), async {
                while p.lock().unwrap().paste_ready != Some(seq) {
                    sleep(Time::from_millis(20)).await;
                }
            })
            .await?;
            let paths = host.paths()?;
            ensure!(paths.len() == 1 && std::fs::metadata(&paths[0])?.len() == COPY_LOOKAHEAD + 1);
            {
                let mut panel = p.lock().unwrap();
                ensure!(panel.clip_copy.already_remote(seq) && !panel.clip_bulk_busy);
                ensure!(panel.paste_ready.take() == Some(seq) && panel.paste_wait.is_none());
                panel.clip_copy.viewer_focused = true;
            }
            sleep(Time::from_millis(450)).await;
            ensure!(
                p.lock().unwrap().paste_ready.is_none(),
                "duplicate paste ack"
            );
            host.copy_files(vec![file]);
            until(|| p.lock().unwrap().clip_copy.deferred).await?;
            sleep(Time::from_millis(300)).await;
            ensure!(p.lock().unwrap().clip_bulk_bytes == 0);
            view.copy_text("newer local text cancels automatic download");
            until(|| !p.lock().unwrap().clip_bulk_busy).await?;
            until(|| {
                host.read(TEXT)
                    .is_ok_and(|(_, data)| data == b"newer local text cancels automatic download")
            })
            .await?;
            ensure!(view.read(TEXT)?.1 == b"newer local text cancels automatic download");
            let file = root.join("large.bin");
            host.copy_files(vec![file]);
            until(|| p.lock().unwrap().clip_copy.deferred).await?;
            let old = view.count();
            p.lock().unwrap().clip_copy.local_target = true;
            timeout(Time::from_secs(30), async {
                while p.lock().unwrap().clip_bulk_busy {
                    sleep(Time::from_millis(20)).await;
                }
            })
            .await?;
            ensure!(
                view.count() != old
                    && std::fs::metadata(&view.paths()?[0])?.len() == COPY_LOOKAHEAD + 1
            );
            Ok(())
        };
        tokio::select! {
            r=check=>r,
            r=sync(view.clone(),&c,&p,true,true)=>Err(anyhow::anyhow!("viewer ended: {r:?}")),
            r=sync(host.clone(),&d,&h,false,true)=>Err(anyhow::anyhow!("host ended: {r:?}")),
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Requires its own process and an isolated, non-interactive window station"]
    fn native_windows_clipboard_gesture_in_private_station() -> Result<()> {
        ensure!(std::env::var("GDESK_ISOLATED_CLIP_TEST").as_deref() == Ok("1"));
        use windows_sys::Win32::System::StationsAndDesktops::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            WINSTA_ACCESSCLIPBOARD, WINSTA_CREATEDESKTOP, WINSTA_ENUMDESKTOPS,
            WINSTA_READATTRIBUTES,
        };
        const STATION_RIGHTS: u32 = (WINSTA_ACCESSCLIPBOARD
            | WINSTA_CREATEDESKTOP
            | WINSTA_READATTRIBUTES
            | WINSTA_ENUMDESKTOPS) as u32;
        const DESKTOP_RIGHTS: u32 =
            DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS;
        let name: Vec<u16> = format!(
            "GDeskClipFixture-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        )
        .encode_utf16()
        .chain(Some(0))
        .collect();
        // Fail before accessing a clipboard unless this process is on a *different* station.
        unsafe {
            let original = GetProcessWindowStation();
            let station = CreateWindowStationW(name.as_ptr(), 0, STATION_RIGHTS, std::ptr::null());
            ensure!(
                !station.is_null() && !original.is_null() && station != original,
                "private station: {}",
                std::io::Error::last_os_error()
            );
            ensure!(
                SetProcessWindowStation(station) != 0 && GetProcessWindowStation() == station,
                "switch station: {}",
                std::io::Error::last_os_error()
            );
            let desk = CreateDesktopW(
                windows_sys::w!("ClipFixture"),
                std::ptr::null(),
                std::ptr::null(),
                0,
                DESKTOP_RIGHTS,
                std::ptr::null(),
            );
            ensure!(
                !desk.is_null() && SetThreadDesktop(desk) != 0,
                "private desktop: {}",
                std::io::Error::last_os_error()
            );
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let app_lease = PublishedFiles::default();
        let board = SystemBoard {
            staged: app_lease.clone(),
            ..Default::default()
        };
        board.write(TEXT, b"synthetic isolated station".to_vec())?;
        let mut staged = Vec::new();
        rt.block_on(copied_media_scenario(board.clone(), || board.paths()))?;
        // A published file survives a session board drop (which used to invalidate CF_HDROP).
        let src = tempfile::tempdir()?;
        let file = src.path().join("after-session-close.txt");
        std::fs::write(&file, b"retained")?;
        staged.push(file.clone());
        // Real bitmap data first. Native file publish must replace all formats and
        // invalidate the old OLE clipboard object, not merely add CF_HDROP.
        arboard::Clipboard::new()?.set_image(arboard::ImageData {
            width: 1, height: 1, bytes: vec![5, 20, 100, 255].into(),
        })?;
        let seq = board.publish_files(src, &staged)?;
        ensure!(seq == board.count() && board.last_write() == seq);
        super::super::windows_files::assert_native_file_drop()?;
        drop(board);
        ensure!(
            arboard::Clipboard::new()?.get().file_list()? == staged
                && std::fs::read(&file)? == b"retained"
        );
        drop(app_lease);
        ensure!(!file.exists());
        Ok(())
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
