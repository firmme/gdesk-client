//! Each viewer can opt in to future clipboard changes. Use a separate
//! low-priority stream so a screenshot cannot queue in front of key-up.
use crate::tools::PanelRef;
use anyhow::{Context, Result};
use futures_util::StreamExt;
use image::{ImageDecoder, ImageEncoder};
use std::{io::Cursor, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
const MAX: usize = 32 * 1024 * 1024;
const PIXELS: u64 = 24_000_000;
mod bulk;
mod copy_gesture;
pub(crate) use copy_gesture::{CopyFlow, begin_remote_copy};
mod files;

/// Local file handles for accepted Windows assistance must have the rights of
/// the consenting interactive user, not those of the SYSTEM capture service.
#[derive(Default, Clone, Copy)]
struct FileAccess {
    #[cfg(windows)]
    assisted_service: bool,
}
impl FileAccess {
    fn for_session(caller: bool, kind: Option<protocol::Kind>) -> Self {
        #[cfg(windows)]
        { Self { assisted_service: !caller && kind == Some(protocol::Kind::Assist) && crate::service::is_host() } }
        #[cfg(not(windows))]
        { let _ = (caller, kind); Self::default() }
    }
    fn local<T>(self, operation: impl FnOnce() -> Result<T>) -> Result<T> {
        #[cfg(windows)]
        if self.assisted_service {
            return crate::service::app_worker::with_assist_user(|_| operation());
        }
        operation()
    }
    fn staging(self, prefix: &str) -> Result<tempfile::TempDir> {
        #[cfg(windows)]
        if self.assisted_service {
            return crate::service::app_worker::assist_clipboard_staging(prefix);
        }
        Ok(tempfile::Builder::new().prefix(prefix).tempdir()?)
    }
}
mod stream_files;
#[cfg(windows)]
mod windows_files;
pub use bulk::{cancel_bulk, queue_bulk};
const FILES: u8 = 32;
const PASTE: u8 = 64;
const PASTED: u8 = 65;
pub fn has_media() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable;
        // CF_HDROP, CF_DIB, CF_DIBV5, CF_BITMAP and registered PNG.
        use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
        [
            15,
            8,
            17,
            2,
            RegisterClipboardFormatW(windows_sys::w!("PNG")),
        ]
        .into_iter()
        .any(|id| id != 0 && IsClipboardFormatAvailable(id) != 0)
    }
    #[cfg(target_os = "macos")]
    mac::has_media()
}
pub const TEXT: u8 = 1;
pub const IMAGE: u8 = 2;
#[cfg(target_os = "macos")]
#[path = "macos/clipboard.rs"]
mod mac;

#[cfg(target_os = "macos")]
pub fn sequence() -> u32 {
    mac::Pasteboard::General.count()
}
#[cfg(windows)]
pub fn sequence() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

fn encode(img: arboard::ImageData<'_>) -> Result<Vec<u8>> {
    anyhow::ensure!(
        (img.width as u64).saturating_mul(img.height as u64) <= PIXELS,
        "图像尺寸过大"
    );
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes).write_image(
        &img.bytes,
        img.width as _,
        img.height as _,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(bytes)
}
fn decode(bytes: &[u8]) -> Result<arboard::ImageData<'static>> {
    let decoder = image::codecs::png::PngDecoder::new(Cursor::new(bytes))?;
    let (w, h) = decoder.dimensions();
    anyhow::ensure!(
        w as u64 * h as u64 <= PIXELS
            && matches!(
                decoder.color_type(),
                image::ColorType::Rgb8 | image::ColorType::Rgba8
            )
    );
    // Opaque mobile screenshots can be encoded as RGB.
    let rgba = image::DynamicImage::from_decoder(decoder)?
        .into_rgba8()
        .into_raw();
    Ok(arboard::ImageData {
        width: w as _,
        height: h as _,
        bytes: rgba.into(),
    })
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Send,
    Paste(u32),
    Mirror(u32),
    Changed { source: u32, local: u32 },
    CopySelection { ticket: u64, local: u32 },
    Fetch,
    Test,
}

const FETCH: u8 = 4;
const TEST: u8 = 5;
const STATUS: u8 = 6;
const MANUAL: u8 = 8;
const NOTICE: u8 = 16;
const MEDIA_OFFER: u8 = 17; // only a clipboard generation; no data or paths

#[cfg(target_os = "macos")]
fn snapshot(flags: u8) -> Result<(u8, Vec<u8>)> {
    mac::Pasteboard::General.read(flags)
}

#[cfg(windows)]
fn snapshot(flags: u8) -> Result<(u8, Vec<u8>)> {
    let mut cb = arboard::Clipboard::new().context("读取失败，无法打开剪贴板")?;
    let mut failure = None;
    if flags & IMAGE != 0 {
        match cb.get_image() {
            Ok(img) => return Ok((IMAGE, encode(img)?)),
            Err(arboard::Error::ContentNotAvailable) => {}
            Err(e) => failure = Some(e),
        }
    }
    if flags & TEXT != 0 {
        match cb.get_text() {
            Ok(text) => return Ok((TEXT, text.into_bytes())),
            Err(arboard::Error::ContentNotAvailable) => {}
            Err(e) => failure = Some(e),
        }
    }
    if let Some(e) = failure {
        anyhow::bail!("读取失败，请检查剪贴板访问权限（{e}）")
    }
    anyhow::bail!("剪贴板为空或格式不支持，请复制已启用的文本或图片")
}

pub fn legacy_read() -> Result<String> {
    let (_, bytes) = snapshot(TEXT)?;
    let text = String::from_utf8(bytes)?;
    anyhow::ensure!(
        serde_json::to_vec(&text)?.len() < 4_194_240,
        "旧版对端文本过长"
    );
    Ok(text)
}
pub fn legacy_write(text: String) -> String {
    if text.is_empty() {
        return "对端未返回可用文本".into();
    }
    match apply(TEXT, text.into_bytes()) {
        Ok(_) => "已获取文本".into(),
        Err(e) => format!("写入失败 {e}"),
    }
}

fn probe() -> String {
    #[cfg(target_os = "macos")]
    if mac::test_write().is_err() {
        return "临时剪贴板写入失败".into();
    }
    match snapshot(TEXT | IMAGE) {
        Ok((TEXT, _)) => "可读取文本".into(),
        Ok(_) => "可读取图片".into(),
        Err(e) => e.to_string(),
    }
}

async fn packet(tx: &mut quinn::SendStream, kind: u8, data: &[u8]) -> Result<()> {
    anyhow::ensure!(data.len() <= MAX);
    tokio::time::timeout(Duration::from_secs(45), async {
        tx.write_u8(kind).await?;
        tx.write_u32(data.len() as u32).await?;
        tx.write_all(data).await?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("对端未响应，剪贴板发送超时")??;
    Ok(())
}

trait Board: Clone + Send + Sync + 'static {
    fn file_access(&self) -> FileAccess { FileAccess::default() }
    fn count(&self) -> u32;
    fn read(&self, flags: u8) -> Result<(u8, Vec<u8>)>;
    fn write(&self, kind: u8, data: Vec<u8>) -> Result<u32>;
    fn test(&self) -> String;
    fn media(&self) -> bool {
        false
    }
    fn last_write(&self) -> u32 {
        0
    }
    fn paths(&self) -> Result<Vec<std::path::PathBuf>> {
        Ok(Vec::new())
    }
    fn publish_files(&self, _dir: tempfile::TempDir, _paths: &[std::path::PathBuf]) -> Result<u32> {
        anyhow::bail!("不支持文件剪贴板")
    }
    fn publish_files_at(&self, dir: tempfile::TempDir, paths: &[std::path::PathBuf], expected: u32) -> Result<u32> {
        anyhow::ensure!(self.count() == expected, "本机剪贴板已改变，未覆盖");
        self.publish_files(dir, paths)
    }
}
#[derive(Clone, Default)]
pub(crate) struct WriteGate(std::sync::Arc<WriteGateInner>);

#[derive(Default)]
struct WriteGateInner {
    closed: std::sync::atomic::AtomicBool,
    writer: std::sync::Mutex<()>,
}

impl WriteGate {
    fn write<T>(&self, write: impl FnOnce() -> Result<T>) -> Result<T> {
        let _guard = self
            .0
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("剪贴板写入已停止"))?;
        anyhow::ensure!(
            !self.0.closed.load(std::sync::atomic::Ordering::Acquire),
            "剪贴板写入已停止"
        );
        write()
    }

    pub(crate) async fn close(&self) -> Result<()> {
        self.0
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            drop(
                state
                    .0
                    .writer
                    .lock()
                    .map_err(|_| anyhow::anyhow!("无法确认剪贴板写入已停止"))?,
            );
            Ok(())
        })
        .await?
    }
}

#[derive(Clone, Default)]
pub(crate) struct PublishedFiles(std::sync::Arc<std::sync::Mutex<Option<tempfile::TempDir>>>);

#[derive(Clone, Default)]
struct SystemBoard {
    access: FileAccess,
    staged: PublishedFiles,
    writes: WriteGate,
    last_write: std::sync::Arc<std::sync::atomic::AtomicU32>,
}
impl SystemBoard {
    fn mark_write(&self, seq: u32) -> u32 {
        self.last_write
            .store(seq, std::sync::atomic::Ordering::Relaxed);
        seq
    }
}
impl Board for SystemBoard {
    fn file_access(&self) -> FileAccess { self.access }
    fn media(&self) -> bool {
        has_media()
    }
    fn paths(&self) -> Result<Vec<std::path::PathBuf>> {
        match arboard::Clipboard::new()?.get().file_list() {
            Ok(paths) => Ok(paths),
            Err(arboard::Error::ContentNotAvailable) => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn publish_files(&self, dir: tempfile::TempDir, paths: &[std::path::PathBuf]) -> Result<u32> {
        self.publish_files_at(dir, paths, sequence())
    }
    fn publish_files_at(&self, dir: tempfile::TempDir, paths: &[std::path::PathBuf], expected: u32) -> Result<u32> {
        self.writes.write(|| {
            // Clipboard file URLs outlive the viewer window. Keep the latest published
            // directory until another file list is published or the GDesk process exits.
            let mut staged = self.staged.0.lock().unwrap();
            #[cfg(windows)]
            let seq = windows_files::publish(paths, Some(expected), |seq| { self.mark_write(seq); })?;
            #[cfg(not(windows))]
            let seq = {
                anyhow::ensure!(sequence() == expected, "本机剪贴板已改变，未覆盖");
                arboard::Clipboard::new()?.set().file_list(paths)?;
                self.mark_write(sequence())
            };
            *staged = Some(dir);
            Ok(seq)
        })
    }
    fn count(&self) -> u32 {
        sequence()
    }
    fn read(&self, flags: u8) -> Result<(u8, Vec<u8>)> {
        if flags & FILES != 0
            && let Ok(paths) = arboard::Clipboard::new()?.get().file_list()
            && !paths.is_empty()
        {
            return Ok((FILES, self.access.local(|| files::pack(paths))?));
        }
        snapshot(flags)
    }
    fn write(&self, kind: u8, data: Vec<u8>) -> Result<u32> {
        if kind == FILES {
            let (dir, paths) = files::unpack_with_access(&data, self.access)?;
            return self.publish_files(dir, &paths);
        }
        self.writes
            .write(|| apply(kind, data).map(|seq| self.mark_write(seq)))
    }
    fn last_write(&self) -> u32 {
        self.last_write.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn test(&self) -> String {
        probe()
    }
}

async fn manual(
    board: impl Board,
    flags: u8,
    tx: &mut quinn::SendStream,
) -> Result<Option<String>> {
    match tokio::task::spawn_blocking(move || board.read(flags)).await? {
        Ok((kind, data)) if data.len() <= MAX => {
            packet(tx, MANUAL | kind, &data).await?;
            Ok(None)
        }
        Ok(_) => Ok(Some("超过 32 MiB".into())),
        Err(e) => Ok(Some(e.to_string())),
    }
}
#[cfg(target_os = "macos")]
fn apply(kind: u8, bytes: Vec<u8>) -> Result<u32> {
    mac::Pasteboard::General.write(kind, bytes)
}

#[cfg(windows)]
fn apply(kind: u8, bytes: Vec<u8>) -> Result<u32> {
    let mut cb = arboard::Clipboard::new()?;
    match kind {
        TEXT => cb.set_text(String::from_utf8(bytes)?)?,
        IMAGE => cb.set_image(decode(&bytes)?)?,
        _ => anyhow::bail!("无效格式"),
    }
    Ok(sequence())
}
async fn receive(rx: &mut quinn::RecvStream) -> Result<(u8, Vec<u8>)> {
    let kind = rx.read_u8().await?;
    let n = rx.read_u32().await? as usize;
    anyhow::ensure!(n <= MAX);
    let mut bytes = vec![0; n];
    rx.read_exact(&mut bytes).await?;
    Ok((kind, bytes))
}
async fn sync(
    board: impl Board,
    c: &quinn::Connection,
    p: &PanelRef,
    caller: bool,
    enable_bulk: bool,
) -> Result<()> {
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (mut tx, mut rx) = if caller {
        while {
            let panel = p.lock().unwrap();
            panel.clipboard == 0 && panel.clip_request.is_none()
        } {
            tick.tick().await;
        }
        c.open_bi().await?
    } else {
        c.accept_bi().await?
    };
    // Share bandwidth with video (-2) so a busy encoder cannot starve
    // the clipboard handshake. Input remains higher priority (+10).
    tx.set_priority(-2)?;
    // Opening a QUIC stream alone doesn't mean an older host can consume it.
    const HELLO: &[u8; 4] = b"CLP1";
    let mut hello = [0; 4];
    if caller {
        tx.write_all(HELLO).await?;
    }
    tokio::time::timeout(Duration::from_secs(5), rx.read_exact(&mut hello))
        .await
        .map_err(|_| anyhow::anyhow!("对端未响应，请确认双方均已更新"))??;
    anyhow::ensure!(&hello == HELLO);
    if !caller {
        tx.write_all(HELLO).await?;
    }
    if enable_bulk && p.lock().unwrap().clip_bulk {
        let bulk_board = board.clone();
        tokio::select! {
            result = control(board, p, caller, tx, rx, tick) => result,
            result = bulk::run(bulk_board, c, p, caller) => result,
        }
    } else {
        control(board, p, caller, tx, rx, tick).await
    }
}
async fn control(
    board: impl Board,
    p: &PanelRef,
    caller: bool,
    mut tx: quinn::SendStream,
    rx: quinn::RecvStream,
    mut tick: tokio::time::Interval,
) -> Result<()> {
    let mut incoming = std::pin::pin!(futures_util::stream::unfold(rx, |mut rx| async move {
        Some((receive(&mut rx).await, rx))
    }));
    let enhanced = p.lock().unwrap().enhanced;
    let mut flags = 0;
    let mut last = board.count();
    let mut retry = (0, 0);
    let mut pending = None;
    let mut local = String::new();
    loop {
        let incoming_packet = tokio::select! {
            incoming_packet=incoming.next()=>incoming_packet,
            _=tick.tick()=>None
        };
        if let Some(packet_in) = incoming_packet {
            let (kind, data) = packet_in?;
            let format = kind & !(MANUAL | PASTE);
            let paste = kind == (PASTE | format) && !caller && matches!(format, IMAGE | FILES);
            let manual_data =
                (kind == (MANUAL | format) || paste) && matches!(format, TEXT | IMAGE | FILES);
            if !caller && kind == 0 && data.len() == 1 {
                flags = data[0] & 3;
                let mut panel = p.lock().unwrap();
                panel.clip_bulk_remote = panel.clip_bulk && data[0] & FILES != 0;
                if !panel.clip_bulk_remote {
                    panel.clip_copy.clear();
                }
                last = board.count();
            } else if kind == MEDIA_OFFER {
                if caller && data.len() == 4 {
                    let seq = u32::from_be_bytes(data[..].try_into().unwrap());
                    let local_seq = board.count();
                    // If this side has just copied but the polling tick hasn't seen it
                    // yet, prefer the local user's selection rather than overwriting it.
                    if seq != 0 && (local_seq == last || local_seq == board.last_write()) {
                        copy_gesture::queue_change(&mut p.lock().unwrap(), local_seq, Some(seq));
                    }
                }
            } else if enhanced && !caller && kind == FETCH {
                if let Some(error) = manual(
                    board.clone(),
                    TEXT | IMAGE | if data == [FILES] { FILES } else { 0 },
                    &mut tx,
                )
                .await?
                {
                    packet(&mut tx, STATUS, error.as_bytes()).await?;
                }
            } else if enhanced && !caller && kind == TEST {
                let report = tokio::task::spawn_blocking({
                    let board = board.clone();
                    move || board.test()
                })
                .await?;
                packet(&mut tx, STATUS, report.as_bytes()).await?;
            } else if enhanced && caller && matches!(kind, STATUS | NOTICE | PASTED) {
                let mut panel = p.lock().unwrap();
                if kind == STATUS || kind == PASTED {
                    if let Some((Request::Paste(seq), _)) = pending {
                        if kind == PASTED
                            && panel.paste_wait == Some(seq)
                            && panel.clip_lazy
                            && !panel.view_only
                        {
                            panel.paste_ready = Some(seq);
                        }
                        if panel.paste_wait == Some(seq) {
                            panel.paste_wait = None;
                        }
                    }
                    pending = None;
                }
                if !panel.view_only {
                    let prefix = if kind == STATUS {
                        std::mem::take(&mut local)
                    } else {
                        String::new()
                    };
                    panel.clip_status = format!(
                        "{prefix}对端 · {}",
                        String::from_utf8_lossy(&data[..data.len().min(512)])
                    );
                }
            } else {
                let allowed = if manual_data {
                    enhanced && (!caller || matches!(pending, Some((Request::Fetch, _))))
                } else {
                    matches!(kind, TEXT | IMAGE)
                        && flags & kind != 0
                        && (!caller || p.lock().unwrap().clipboard & kind != 0)
                };
                if !allowed || (caller && p.lock().unwrap().view_only) {
                    continue;
                }
                if manual_data && caller {
                    pending = None;
                }
                let mut written = false;
                let status = match tokio::task::spawn_blocking({
                    let board = board.clone();
                    move || board.write(format, data)
                })
                .await?
                {
                    Ok(n) => {
                        last = n;
                        written = true;
                        "已写入剪贴板".to_owned()
                    }
                    Err(e) => format!("写入失败 {e}"),
                };
                if !caller && enhanced {
                    packet(
                        &mut tx,
                        if paste && written {
                            PASTED
                        } else if manual_data {
                            STATUS
                        } else {
                            NOTICE
                        },
                        status.as_bytes(),
                    )
                    .await?;
                } else if pending.is_none() {
                    p.lock().unwrap().clip_status = status;
                }
            }
        } else {
            if caller {
                let (requested, baseline) = {
                    let mut panel = p.lock().unwrap();
                    (panel.clipboard, panel.clip_baseline.take())
                };
                if requested != flags || baseline.is_some() {
                    flags = requested;
                    last = baseline.unwrap_or_else(|| board.count());
                    let bulk = {
                        let panel = p.lock().unwrap();
                        panel.clip_bulk && panel.clip_lazy
                    };
                    packet(&mut tx, 0, &[flags | if bulk { FILES } else { 0 }]).await?;
                }
                if let Some((_, start)) = pending
                    && std::time::Instant::now().duration_since(start) > Duration::from_secs(60)
                {
                    anyhow::bail!("{local}对端未响应，请重连后重试")
                }
                let request = {
                    let mut panel = p.lock().unwrap();
                    if panel.view_only {
                        panel.clip_request = None;
                        pending = None;
                    }
                    if pending.is_none() {
                        panel.clip_request.take()
                    } else {
                        None
                    }
                };
                if let Some(request) = request {
                    local.clear();
                    let files = p.lock().unwrap().clip_files;
                    match request {
                        Request::Paste(seq) => {
                            if p.lock().unwrap().paste_wait != Some(seq) {
                                continue;
                            }
                            let copy = board.clone();
                            let result =
                                tokio::task::spawn_blocking(move || copy.read(FILES | IMAGE))
                                    .await?;
                            let enabled = {
                                let panel = p.lock().unwrap();
                                files
                                    && panel.clip_lazy
                                    && !panel.view_only
                                    && panel.paste_wait == Some(seq)
                            };
                            if !enabled || board.count() != seq {
                                let mut panel = p.lock().unwrap();
                                if panel.paste_wait == Some(seq) {
                                    panel.paste_wait = None;
                                }
                                panel.clip_status = "已取消粘贴".into();
                                continue;
                            }
                            match result {
                                Ok((kind, data)) if data.len() <= MAX => {
                                    packet(&mut tx, PASTE | kind, &data).await?
                                }
                                other => {
                                    let mut panel = p.lock().unwrap();
                                    panel.paste_wait = None;
                                    panel.clip_status = other
                                        .err()
                                        .map_or_else(|| "超过 32 MiB".into(), |e| e.to_string());
                                    continue;
                                }
                            }
                        }
                        Request::CopySelection { .. }
                        | Request::Changed { .. }
                        | Request::Mirror(_) => continue, // negotiated bulk stream only
                        Request::Test => {
                            local = format!(
                                "本机 · {}\n",
                                tokio::task::spawn_blocking({
                                    let board = board.clone();
                                    move || board.test()
                                })
                                .await?
                            );
                            packet(&mut tx, TEST, &[]).await?;
                        }
                        Request::Fetch => {
                            packet(&mut tx, FETCH, if files { &[FILES] } else { &[] }).await?
                        }
                        Request::Send => {
                            if let Some(error) = manual(
                                board.clone(),
                                TEXT | IMAGE | if files { FILES } else { 0 },
                                &mut tx,
                            )
                            .await?
                            {
                                p.lock().unwrap().clip_status = error;
                                continue;
                            }
                        }
                    }
                    pending = Some((request, std::time::Instant::now()));
                }
            }
            if flags == 0 {
                continue;
            }
            let current = board.count();
            if current == last || current == 0 || current == board.last_write() {
                continue;
            }
            // File/image owners can also advertise a filename or URL as text. A lazy
            // session must not overwrite a media clipboard with that representation.
            let media_session = {
                let panel = p.lock().unwrap();
                if caller {
                    panel.clip_lazy
                } else {
                    panel.clip_bulk_remote
                }
            };
            if flags == TEXT && media_session && board.media() {
                let notify_host = {
                    let mut panel = p.lock().unwrap();
                    if caller {
                        if panel.clip_copy.offers
                            && panel.clip_copy.remote_origin != Some(current)
                            && !copy_gesture::queue_change(&mut panel, current, None)
                        {
                            continue; // retry a fresh generation after an explicit transfer finishes
                        }
                        false
                    } else {
                        let enabled =
                            panel.clip_copy.offers && panel.can_share_clipboard() && panel.clip_bulk_remote;
                        if enabled {
                            panel.clip_copy.offered = Some(current);
                        }
                        enabled
                    }
                };
                if notify_host {
                    packet(&mut tx, MEDIA_OFFER, &current.to_be_bytes()).await?;
                }
                last = current;
                continue;
            }
            if caller {
                let mut panel = p.lock().unwrap();
                if panel.clip_copy.offers
                    && (panel.clip_copy.mirrored.is_some() || panel.clip_copy.active.is_some())
                {
                    cancel_bulk(&mut panel);
                }
            }
            let result = tokio::task::spawn_blocking({
                let board = board.clone();
                move || board.read(flags)
            })
            .await?;
            if board.count() != current || (caller && flags != p.lock().unwrap().clipboard) {
                continue;
            }
            // Some owners publish the change before rendering the data.
            if retry.0 != current {
                retry = (current, 0);
            }
            if result.is_err() && retry.1 < 2 {
                retry.1 += 1;
                continue;
            }
            last = current;
            let (status, failed) = match result {
                Ok((kind, bytes)) if bytes.len() <= MAX => {
                    packet(&mut tx, kind, &bytes).await?;
                    ("已发送".to_owned(), false)
                }
                Ok(_) => ("超过 32 MiB，已跳过".into(), true),
                Err(e) => (e.to_string(), true),
            };
            if !caller && enhanced && failed {
                packet(&mut tx, NOTICE, status.as_bytes()).await?;
            }
            if pending.is_none() {
                p.lock().unwrap().clip_status = status;
            }
        }
    }
}
pub async fn run(c: &quinn::Connection, p: &PanelRef, caller: bool, staged: PublishedFiles) {
    let (access, writes) = {
        let panel = p.lock().unwrap();
        (FileAccess::for_session(caller, panel.requested_kind), panel.clipboard_writes.clone())
    };
    let board = SystemBoard {
        access,
        staged,
        writes,
        ..Default::default()
    };
    if let Err(e) = sync(board, c, p, caller, true).await {
        let mut panel = p.lock().unwrap();
        panel.clip_closed = true;
        cancel_bulk(&mut panel);
        panel.clipboard = 0;
        panel.clip_status = format!("剪贴板连接中断 {e}，请重新连接");
    }
    std::future::pending::<()>().await
}
#[tokio::test]
async fn parking_waits_for_in_flight_clipboard_write_and_blocks_next() -> Result<()> {
    let gate = WriteGate::default();
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let writing = {
        let gate = gate.clone();
        tokio::task::spawn_blocking(move || {
            gate.write(|| {
                entered.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
        })
    };
    entered_rx.await?;
    let mut closing = std::pin::pin!(gate.close());
    assert!(futures_util::poll!(&mut closing).is_pending());
    assert!(gate.0.closed.load(std::sync::atomic::Ordering::Acquire));
    release.send(())?;
    writing.await??;
    closing.await?;
    assert!(
        gate.write(|| -> Result<()> { panic!("accepted write after parking") })
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn automatic_stream_requires_opt_in_and_can_be_disabled() -> Result<()> {
    let (_a, _b, c, d) = crate::tests::pair().await?;
    let panel = PanelRef::default();
    let copy = panel.clone();
    let task =
        tokio::spawn(async move { sync(SystemBoard::default(), &c, &copy, true, false).await });
    // Simulated peer verifies the handshake and immediately disables sync.
    // Never send anything to the system clipboard during this test.
    assert!(
        tokio::time::timeout(Duration::from_millis(100), d.accept_bi())
            .await
            .is_err()
    );
    panel.lock().unwrap().clipboard = TEXT | IMAGE;
    let (mut tx, mut rx) = tokio::time::timeout(Duration::from_secs(3), d.accept_bi()).await??;
    let mut header = [0; 4];
    rx.read_exact(&mut header).await?;
    assert_eq!(&header, b"CLP1");
    tx.write_all(b"CLP1").await?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), receive(&mut rx)).await??,
        (0, vec![3])
    );
    panel.lock().unwrap().clipboard = 0;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), receive(&mut rx)).await??,
        (0, vec![0])
    );
    task.abort();
    Ok(())
}
#[test]
fn png_roundtrip() {
    let img = arboard::ImageData {
        width: 2,
        height: 1,
        bytes: vec![0, 5, 6, 255, 255, 128, 0, 0].into(),
    };
    assert_eq!(
        decode(&encode(img.clone()).unwrap()).unwrap().bytes,
        img.bytes
    );
    let mut rgb = Vec::new();
    image::codecs::png::PngEncoder::new(&mut rgb)
        .write_image(&[1, 2, 3], 1, 1, image::ExtendedColorType::Rgb8)
        .unwrap();
    assert_eq!(decode(&rgb).unwrap().bytes.as_ref(), &[1, 2, 3, 255]);
    assert!(decode(b"invalid").is_err());
}

#[cfg(test)]
mod transfer_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::time::{sleep, timeout};

    #[derive(Default)]
    struct State {
        count: u32,
        kind: u8,
        data: Vec<u8>,
        fail: bool,
        busy_reads: usize,
    }
    #[derive(Default, Clone)]
    struct Memory(Arc<Mutex<State>>);
    impl Board for Memory {
        fn count(&self) -> u32 {
            self.0.lock().unwrap().count
        }
        fn read(&self, flags: u8) -> Result<(u8, Vec<u8>)> {
            let mut state = self.0.lock().unwrap();
            if state.busy_reads > 0 {
                state.busy_reads -= 1;
                anyhow::bail!("busy");
            }
            anyhow::ensure!(state.kind & flags != 0, "格式不支持");
            Ok((state.kind, state.data.clone()))
        }
        fn write(&self, kind: u8, data: Vec<u8>) -> Result<u32> {
            let mut state = self.0.lock().unwrap();
            anyhow::ensure!(!state.fail, "busy");
            if kind == IMAGE {
                decode(&data)?;
            }
            state.kind = kind;
            state.data = data;
            state.count += 1;
            Ok(state.count)
        }
        fn test(&self) -> String {
            "测试已响应".into()
        }
    }
    async fn until(check: impl Fn() -> bool) -> Result<()> {
        timeout(Duration::from_secs(4), async {
            while !check() {
                sleep(Duration::from_millis(10)).await
            }
        })
        .await?;
        Ok(())
    }
    #[tokio::test]
    async fn files_wait_for_paste_and_acknowledgement() -> Result<()> {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let viewer = Memory::default();
        let host = Memory::default();
        let p = PanelRef::default();
        let h = PanelRef::default();
        h.lock().unwrap().enhanced = true;
        {
            let mut panel = p.lock().unwrap();
            panel.enhanced = true;
            panel.clip_files = true;
            panel.clip_lazy = true;
        }
        let paste = |seq| {
            let mut panel = p.lock().unwrap();
            panel.paste_wait = Some(seq);
            panel.clip_request = Some(Request::Paste(seq));
        };
        let check = async {
            let seq = viewer.write(FILES, vec![1, 2])?;
            sleep(Duration::from_millis(300)).await;
            assert_eq!(host.count(), 0);
            paste(seq);
            until(|| p.lock().unwrap().paste_ready == Some(seq)).await?;
            assert_eq!(host.read(FILES)?.1, [1, 2]);
            p.lock().unwrap().paste_ready = None;
            host.0.lock().unwrap().fail = true;
            paste(viewer.write(FILES, vec![3])?);
            until(|| p.lock().unwrap().clip_status.contains("写入失败")).await?;
            assert!(p.lock().unwrap().paste_ready.is_none());
            host.0.lock().unwrap().fail = false;
            paste(seq);
            until(|| p.lock().unwrap().clip_status.contains("取消")).await?;
            assert_eq!(host.count(), 1);
            host.write(FILES, vec![4])?;
            p.lock().unwrap().clip_request = Some(Request::Fetch);
            until(|| viewer.read(FILES).unwrap().1 == [4]).await?;
            Ok(())
        };
        tokio::select! {
            res=sync(viewer.clone(),&c,&p,true,false)=>res,
            res=sync(host.clone(),&d,&h,false,false)=>res,
            res=check=>res,
        }
    }
    #[tokio::test]
    async fn manual_and_automatic_both_directions() -> Result<()> {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let viewer = Memory::default();
        let host = Memory::default();
        let p = PanelRef::default();
        let h = PanelRef::default();
        p.lock().unwrap().enhanced = true;
        h.lock().unwrap().enhanced = true;
        let request = |r| {
            let mut panel = p.lock().unwrap();
            panel.clip_status.clear();
            panel.clip_request = Some(r);
        };
        let status = |text: &str| p.lock().unwrap().clip_status.contains(text);
        let check = async {
            request(Request::Test);
            until(|| status("对端 · 测试已响应")).await?;
            assert_eq!((viewer.count(), host.count()), (0, 0));
            request(Request::Fetch);
            until(|| status("格式不支持")).await?;
            assert_eq!(viewer.count(), 0);
            let png = encode(arboard::ImageData {
                width: 1,
                height: 1,
                bytes: vec![1, 2, 3, 255].into(),
            })?;
            for auto in [false, true] {
                if auto {
                    viewer.write(TEXT, b"old local".to_vec())?;
                    host.write(TEXT, b"old remote".to_vec())?;
                    p.lock().unwrap().clipboard = TEXT | IMAGE;
                    sleep(Duration::from_millis(850)).await;
                    assert_eq!(viewer.read(TEXT)?.1, b"old local");
                    assert_eq!(host.read(TEXT)?.1, b"old remote");
                }
                for (kind, bytes) in [(TEXT, "测试🍎".as_bytes().to_vec()), (IMAGE, png.clone())]
                {
                    for (src, dst, op) in [
                        (&viewer, &host, Request::Send),
                        (&host, &viewer, Request::Fetch),
                    ] {
                        if auto {
                            src.0.lock().unwrap().busy_reads = 2;
                        }
                        let before = dst.count();
                        let n = src.write(kind, bytes.clone())?;
                        if !auto {
                            request(op);
                            until(|| status("已写入")).await?;
                        }
                        until(|| dst.count() > before).await?;
                        assert_eq!(dst.read(kind)?.1, bytes);
                        assert_eq!(src.count(), n);
                    }
                }
            }
            sleep(Duration::from_millis(800)).await;
            assert_eq!((viewer.count(), host.count()), (9, 9));
            host.0.lock().unwrap().fail = true;
            request(Request::Send);
            until(|| status("写入失败")).await?;
            Ok(())
        };
        tokio::select! {
            res=sync(viewer.clone(),&c,&p,true,false)=>res,
            res=sync(host.clone(),&d,&h,false,false)=>res,
            res=check=>res,
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn private_pasteboard_round_trip() {
    mac::test_write().unwrap();
}
