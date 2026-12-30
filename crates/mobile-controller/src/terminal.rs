//! Android Terminal v2 controller: multi-tab QUIC binary framing, vt100 ANSI/CJK cell snapshots, and resize.
use super::{Event, read, write};
use anyhow::{Result, anyhow, bail, ensure};
use quinn::{Connection, RecvStream, SendStream};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    sync::mpsc,
    time::timeout,
};

const TERM_PROTOCOL_VERSION: u16 = 2;
const STREAM_CONTROL: u8 = b'V';
const STREAM_TAB_V2: u8 = b'T';
const FRAME_DATA: u8 = 1;
const FRAME_RESIZE: u8 = 2;
const FRAME_CLOSE: u8 = 3;
const FRAME_EXIT: u8 = 4;
const MAX_FRAME_LEN: usize = 65_536;
const SCROLLBACK_LINES: usize = 4000;

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(1);

enum TabMsg {
    Input(Vec<u8>),
    Scroll(usize),
    Refresh,
    Close,
}

struct TabSender {
    input: mpsc::Sender<TabMsg>,
    size: tokio::sync::watch::Sender<(u16, u16)>,
}

enum OutEvent {
    Text(String),
    Screen { tab_id: u64, data: Vec<u8> },
}

async fn write_frame(s: &mut SendStream, kind: u8, payload: &[u8]) -> Result<()> {
    ensure!(payload.len() <= MAX_FRAME_LEN, "终端帧过大");
    let mut header = [0u8; 5];
    header[0] = kind;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    s.write_all(&header).await?;
    if !payload.is_empty() {
        s.write_all(payload).await?;
    }
    Ok(())
}

// Keep the in-flight read inside the stream. Losing a select branch must
// never drop a partially consumed header or payload.
fn frames(b: &mut RecvStream) -> impl futures_util::Stream<Item = Result<Option<(u8, Vec<u8>)>>> {
    futures_util::stream::unfold(b, |b| async move { Some((read_frame(b).await, b)) })
}

async fn read_frame(b: &mut RecvStream) -> Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 5];
    match b.read_exact(&mut header).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let kind = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    ensure!(len <= MAX_FRAME_LEN, "终端帧长度无效");
    let mut buf = vec![0u8; len];
    if len > 0 {
        b.read_exact(&mut buf).await?;
    }
    Ok(Some((kind, buf)))
}

fn ansi_256_argb(idx: u8) -> u32 {
    const ANSI16: [u32; 16] = [
        0xFF24292F, 0xFFF85149, 0xFF3FB950, 0xFFD29922, 0xFF58A6FF, 0xFFBC8CFF, 0xFF39C5CF,
        0xFFC9D1D9, 0xFF6E7681, 0xFFFF7B72, 0xFF56D364, 0xFFE3B341, 0xFF79C0FF, 0xFFD2A8FF,
        0xFF56D4DD, 0xFFF0F6FC,
    ];
    if idx < 16 {
        return ANSI16[idx as usize];
    }
    if idx < 232 {
        let n = idx - 16;
        let r = n / 36;
        let g = (n % 36) / 6;
        let b = n % 6;
        let c = |v: u8| -> u32 { if v == 0 { 0 } else { 55 + u32::from(v) * 40 } };
        return 0xFF00_0000 | (c(r) << 16) | (c(g) << 8) | c(b);
    }
    let v = 8 + u32::from(idx - 232) * 10;
    0xFF00_0000 | (v << 16) | (v << 8) | v
}

fn map_argb(c: vt100::Color, is_fg: bool, bold: bool) -> u32 {
    const BG_DEFAULT: u32 = 0xFF14181F;
    const FG_DEFAULT: u32 = 0xFFE4EAF2;
    match c {
        vt100::Color::Default => {
            if is_fg {
                FG_DEFAULT
            } else {
                BG_DEFAULT
            }
        }
        vt100::Color::Rgb(r, g, b) => {
            0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
        }
        vt100::Color::Idx(mut idx) => {
            if is_fg && bold && idx < 8 {
                idx += 8;
            }
            ansi_256_argb(idx)
        }
    }
}

/// Encodes the visible `vt100::Screen` into a compact binary cell-span packet for fast Canvas drawing.
pub(crate) fn encode_screen(parser: &vt100::Parser) -> Vec<u8> {
    let screen = parser.screen();
    let (rows, cols) = screen.size();
    let (cr, cc) = screen.cursor_position();
    let mut flags = 0u8;
    if screen.hide_cursor() {
        flags |= 1;
    }
    if screen.application_cursor() {
        flags |= 2;
    }
    if screen.bracketed_paste() {
        flags |= 4;
    }
    let scrollback = screen.scrollback().min(u16::MAX as usize) as u16;

    let mut out = Vec::with_capacity(rows as usize * 64 + 16);
    out.extend_from_slice(&rows.to_be_bytes());
    out.extend_from_slice(&cols.to_be_bytes());
    out.extend_from_slice(&cr.to_be_bytes());
    out.extend_from_slice(&cc.to_be_bytes());
    out.push(flags);
    out.extend_from_slice(&scrollback.to_be_bytes());

    for r in 0..rows {
        let mut spans: Vec<(u16, u32, u32, u8, String)> = Vec::new();
        for c in 0..cols {
            let Some(cell) = screen.cell(r, c) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut fg = map_argb(cell.fgcolor(), true, cell.bold());
            let mut bg = map_argb(cell.bgcolor(), false, false);
            if cell.inverse() {
                std::mem::swap(&mut fg, &mut bg);
            }
            let mut style = 0u8;
            if cell.bold() {
                style |= 1;
            }
            if cell.underline() {
                style |= 2;
            }
            if cell.is_wide() {
                style |= 4;
            }
            let txt = cell.contents();
            let ch = if txt.is_empty() { " " } else { txt };
            // Skip trailing default-background empty spaces to keep packets tiny
            let is_blank_default = ch == " " && bg == 0xFF14181F && (style & 2) == 0;
            if is_blank_default {
                continue;
            }
            // Merge adjacent 1-cell spans sharing identical style & contiguous columns
            let merged = if (style & 4) == 0
                && let Some(last) = spans.last_mut()
                && (last.3 & 4) == 0
                && last.1 == fg
                && last.2 == bg
                && last.3 == style
                && last.0 as usize + last.4.chars().count() == c as usize
            {
                last.4.push_str(ch);
                true
            } else {
                false
            };
            if !merged {
                spans.push((c, fg, bg, style, ch.to_owned()));
            }
        }
        out.extend_from_slice(&(spans.len() as u16).to_be_bytes());
        for (col, fg, bg, style, text) in spans {
            let bytes = text.as_bytes();
            let len = bytes.len().min(u16::MAX as usize);
            out.extend_from_slice(&col.to_be_bytes());
            out.extend_from_slice(&fg.to_be_bytes());
            out.extend_from_slice(&bg.to_be_bytes());
            out.push(style);
            out.extend_from_slice(&(len as u16).to_be_bytes());
            out.extend_from_slice(&bytes[..len]);
        }
    }
    out
}

async fn handshake_v2(c: &Connection) -> Result<Value> {
    let (mut s, mut b) = c.open_bi().await?;
    s.write_u8(STREAM_CONTROL).await?;
    write(&mut s, &json!({"Hello": {"version": TERM_PROTOCOL_VERSION}}).to_string()).await?;
    s.finish()?;
    read(&mut b).await
}

pub async fn run(
    c: &Connection,
    mut actions: mpsc::Receiver<String>,
    event: &Event<'_>,
) -> Result<()> {
    let welcome = timeout(Duration::from_secs(8), handshake_v2(c)).await;
    let default_shell = match welcome {
        Ok(Ok(val)) if val.get("Welcome").is_some() => {
            let w = &val["Welcome"];
            if w["version"].as_u64() != Some(u64::from(TERM_PROTOCOL_VERSION)) {
                event(
                    &format!(
                        "termIncompatible 对端终端协议版本不兼容（需要 v{TERM_PROTOCOL_VERSION}），请升级对端 GDesk。"
                    ),
                    &[],
                )?;
                return Ok(());
            }
            event(&format!("termReady {w}"), &[])?;
            w["default_shell"].as_str().unwrap_or("").to_owned()
        }
        Ok(Ok(val)) if val.get("Error").is_some() => {
            let msg = val["Error"].as_str().unwrap_or("协议版本不兼容");
            event(&format!("termIncompatible {msg}"), &[])?;
            return Ok(());
        }
        Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
            if let Some(quinn::ConnectionError::ApplicationClosed(close)) = c.close_reason()
                && close.reason.as_ref() == b"consent"
            {
                bail!("对端未授权或协助验证码无效");
            }
            event(
                &format!(
                    "termIncompatible 对端客户端版本较旧，不支持新版交互式终端协议（v{TERM_PROTOCOL_VERSION}），请升级对端 GDesk。"
                ),
                &[],
            )?;
            return Ok(());
        }
    };

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<OutEvent>();
    let mut tab_txs: HashMap<u64, TabSender> = HashMap::new();
    let mut tab_tasks = tokio::task::JoinSet::new();
    let active_tab = Arc::new(Mutex::new(0u64));

    let spawn_tab = |tab_txs: &mut HashMap<u64, TabSender>,
                     tab_tasks: &mut tokio::task::JoinSet<()>,
                     shell_id: String,
                     rows: u16,
                     cols: u16| {
        let tab_id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
        let rows = rows.clamp(6, 200);
        let cols = cols.clamp(20, 400);
        let (in_tx, in_rx) = mpsc::channel::<TabMsg>(256);
        let (size, sizes) = tokio::sync::watch::channel((rows, cols));
        tab_txs.insert(tab_id, TabSender { input: in_tx, size });
        *active_tab.lock().unwrap() = tab_id;
        let conn = c.clone();
        let out = ev_tx.clone();
        let active_ref = active_tab.clone();
        tab_tasks.spawn(async move {
            run_tab(conn, out, active_ref, tab_id, shell_id, rows, cols, in_rx, sizes).await;
        });
        tab_id
    };

    // Open initial tab with sensible mobile default geometry; Java view immediately sends exact resize.
    spawn_tab(&mut tab_txs, &mut tab_tasks, default_shell, 28, 64);

    let res: Result<()> = loop {
        tokio::select! {
            biased;
            reason = c.closed() => break Err(reason.into()),
            Some(ev) = ev_rx.recv() => {
                match ev {
                    OutEvent::Text(s) => event(&s, &[])?,
                    OutEvent::Screen { tab_id, data } => {
                        event(&format!("termScreen {tab_id}"), &data)?;
                    }
                }
            }
            line = actions.recv() => {
                let Some(line) = line else { break Ok(()) };
                let Ok(cmd) = serde_json::from_str::<Value>(&line) else {
                    // Fallback plain text input to active tab
                    let tid = *active_tab.lock().unwrap();
                    if let Some(tx) = tab_txs.get(&tid) {
                        if tx.input.send_timeout(TabMsg::Input(line.into_bytes()), Duration::from_secs(2)).await.is_err() {
                            event("termNotice 输入未送达，请检查连接并核对命令", &[])?;
                        }
                    }
                    continue;
                };
                match cmd["op"].as_str().unwrap_or("") {
                    "open" => {
                        let shell = cmd["shell_id"].as_str().unwrap_or("").to_owned();
                        let rows = cmd["rows"].as_u64().unwrap_or(28) as u16;
                        let cols = cmd["cols"].as_u64().unwrap_or(64) as u16;
                        spawn_tab(&mut tab_txs, &mut tab_tasks, shell, rows, cols);
                    }
                    "close" => {
                        let tid = cmd["tab_id"].as_u64().unwrap_or(0);
                        if let Some(tx) = tab_txs.remove(&tid) {
                            let _ = tx.input.try_send(TabMsg::Close);
                        }
                    }
                    "active" => {
                        let tid = cmd["tab_id"].as_u64().unwrap_or(0);
                        *active_tab.lock().unwrap() = tid;
                        if let Some(tx) = tab_txs.get(&tid) {
                            let _ = tx.input.try_send(TabMsg::Refresh);
                        }
                    }
                    "input" => {
                        let tid = cmd["tab_id"].as_u64().unwrap_or_else(|| *active_tab.lock().unwrap());
                        let bytes = if let Some(h) = cmd["hex"].as_str() {
                            hex::decode(h).unwrap_or_default()
                        } else {
                            cmd["text"].as_str().unwrap_or("").as_bytes().to_vec()
                        };
                        if !bytes.is_empty()
                            && let Some(tx) = tab_txs.get(&tid)
                        {
                            if tx.input.send_timeout(TabMsg::Input(bytes), Duration::from_secs(2)).await.is_err() {
                                event("termNotice 输入未送达，请检查连接并核对命令", &[])?;
                            }
                        }
                    }
                    "resize" => {
                        let tid = cmd["tab_id"].as_u64().unwrap_or_else(|| *active_tab.lock().unwrap());
                        let rows = cmd["rows"].as_u64().unwrap_or(28) as u16;
                        let cols = cmd["cols"].as_u64().unwrap_or(64) as u16;
                        if let Some(tx) = tab_txs.get(&tid) {
                            tx.size.send_replace((rows, cols));
                        }
                    }
                    "scroll" => {
                        let tid = cmd["tab_id"].as_u64().unwrap_or_else(|| *active_tab.lock().unwrap());
                        let offset = cmd["offset"].as_u64().unwrap_or(0) as usize;
                        if let Some(tx) = tab_txs.get(&tid) {
                            let _ = tx.input.try_send(TabMsg::Scroll(offset));
                        }
                    }
                    _ => {}
                }
            }
            Some(_) = tab_tasks.join_next(), if !tab_tasks.is_empty() => {}
        }
    };

    tab_txs.clear();
    tab_tasks.abort_all();
    let _ = event("termDisconnected 终端连接已断开（不会自动重放未完成命令）", &[]);
    res
}

#[allow(clippy::too_many_arguments)]
async fn run_tab(
    c: Connection,
    out: mpsc::UnboundedSender<OutEvent>,
    active_tab: Arc<Mutex<u64>>,
    tab_id: u64,
    shell_id: String,
    mut rows: u16,
    mut cols: u16,
    mut in_rx: mpsc::Receiver<TabMsg>,
    mut sizes: tokio::sync::watch::Receiver<(u16, u16)>,
) {
    let _ = out.send(OutEvent::Text(format!(
        "termTab {}",
        json!({"id": tab_id, "title": shell_id, "status": "connecting", "rows": rows, "cols": cols})
    )));

    let setup: Result<(SendStream, RecvStream, String)> = async {
        let (mut s, mut b) = c.open_bi().await?;
        let _ = s.set_priority(-5);
        s.write_u8(STREAM_TAB_V2).await?;
        write(
            &mut s,
            &json!({"shell_id": shell_id, "rows": rows, "cols": cols}).to_string(),
        )
        .await?;
        let reply = read(&mut b).await?;
        if let Some(started) = reply.get("Started") {
            let label = started["shell_label"].as_str().unwrap_or("Shell").to_owned();
            Ok((s, b, label))
        } else {
            let msg = reply["Error"].as_str().unwrap_or("启动远端终端失败");
            Err(anyhow!("{msg}"))
        }
    }
    .await;

    let (mut s, mut b, label) = match setup {
        Ok(v) => v,
        Err(e) => {
            let _ = out.send(OutEvent::Text(format!(
                "termTab {}",
                json!({"id": tab_id, "title": shell_id, "status": "disconnected", "error": e.to_string(), "rows": rows, "cols": cols})
            )));
            return;
        }
    };

    let _ = out.send(OutEvent::Text(format!(
        "termTab {}",
        json!({"id": tab_id, "title": label, "status": "running", "rows": rows, "cols": cols})
    )));

    let mut parser = vt100::Parser::new(rows, cols, SCROLLBACK_LINES);
    let mut dirty = true;
    let mut tick = tokio::time::interval(Duration::from_millis(33));

    let incoming = frames(&mut b);
    tokio::pin!(incoming);
    loop {
        tokio::select! {
            Ok(()) = sizes.changed() => {
                let (r, c) = *sizes.borrow_and_update();
                let r = r.clamp(6, 200);
                let c = c.clamp(20, 400);
                rows = r;
                cols = c;
                parser.screen_mut().set_size(r, c);
                let mut payload = [0u8; 4];
                payload[0..2].copy_from_slice(&r.to_be_bytes());
                payload[2..4].copy_from_slice(&c.to_be_bytes());
                if write_frame(&mut s, FRAME_RESIZE, &payload).await.is_err() {
                    let _ = out.send(OutEvent::Text(format!(
                        "termTab {}",
                        json!({"id": tab_id, "title": label, "status": "disconnected", "error": "连接已断开", "rows": rows, "cols": cols})
                    )));
                    return;
                }
                dirty = true;
            }
            msg = in_rx.recv() => {
                match msg {
                    Some(TabMsg::Input(bytes)) => {
                        parser.screen_mut().set_scrollback(0);
                        for chunk in bytes.chunks(MAX_FRAME_LEN) {
                            if write_frame(&mut s, FRAME_DATA, chunk).await.is_err() {
                                let _ = out.send(OutEvent::Text(format!(
                                    "termTab {}",
                                    json!({"id": tab_id, "title": label, "status": "disconnected", "error": "连接已断开", "rows": rows, "cols": cols})
                                )));
                                return;
                            }
                        }
                    }
                    Some(TabMsg::Scroll(offset)) => {
                        parser.screen_mut().set_scrollback(offset.min(SCROLLBACK_LINES));
                        dirty = true;
                    }
                    Some(TabMsg::Refresh) => {
                        dirty = true;
                    }
                    Some(TabMsg::Close) | None => {
                        let _ = write_frame(&mut s, FRAME_CLOSE, &[]).await;
                        let _ = s.finish();
                        let _ = out.send(OutEvent::Text(format!(
                            "termTab {}",
                            json!({"id": tab_id, "title": label, "status": "closed", "rows": rows, "cols": cols})
                        )));
                        return;
                    }
                }
            }
            Some(frame) = futures_util::StreamExt::next(&mut incoming) => {
                match frame {
                    Ok(Some((FRAME_DATA, bytes))) => {
                        parser.process(&bytes);
                        if bytes.windows(4).any(|w| w == b"\x1b[6n") {
                            let (r, col) = parser.screen().cursor_position();
                            let reply = format!("\x1b[{};{}R", r + 1, col + 1);
                            let _ = write_frame(&mut s, FRAME_DATA, reply.as_bytes()).await;
                        }
                        dirty = true;
                    }
                    Ok(Some((FRAME_EXIT, payload))) => {
                        let code = if payload.len() == 4 {
                            i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                        } else {
                            0
                        };
                        let _ = out.send(OutEvent::Screen {
                            tab_id,
                            data: encode_screen(&parser),
                        });
                        let _ = out.send(OutEvent::Text(format!(
                            "termTab {}",
                            json!({"id": tab_id, "title": label, "status": "exited", "exit_code": code, "rows": rows, "cols": cols})
                        )));
                        return;
                    }
                    Ok(None) | Err(_) => {
                        let _ = out.send(OutEvent::Text(format!(
                            "termTab {}",
                            json!({"id": tab_id, "title": label, "status": "disconnected", "error": "远端终端已关闭", "rows": rows, "cols": cols})
                        )));
                        return;
                    }
                    _ => {}
                }
            }
            _ = tick.tick(), if dirty => {
                if *active_tab.lock().unwrap() == tab_id {
                    let _ = out.send(OutEvent::Screen {
                        tab_id,
                        data: encode_screen(&parser),
                    });
                }
                dirty = false;
            }
        }
    }
}
