//! Optional window discovery uses independent QUIC streams. A slow preview
//! cannot hold up release, switch, decode acknowledgements or clipboard data.
use anyhow::Result;
use protocol::app_window::{MAX_WINDOWS, PickerUpdate};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const INITIAL: u64 = i64::MAX as u64;
pub const CATALOG_MASK: u64 = 1u64 << 63;

pub async fn request(c: &quinn::Connection, id: u64) -> Result<()> {
    let mut tx = c.open_uni().await?;
    tx.write_u64(id).await?;
    tx.finish()?;
    Ok(())
}

pub async fn receive(c: &quinn::Connection, mut update: impl FnMut(u64, PickerUpdate) -> Result<()>) -> Result<()> {
    loop {
        let mut input = c.accept_uni().await?;
        let Ok(id) = input.read_u64().await else { continue };
        while let Ok(len) = input.read_u32().await {
            if len > 1024 * 1024 {
                update(id, PickerUpdate::Unavailable)?;
                break;
            }
            let mut data = vec![0; len as usize];
            if input.read_exact(&mut data).await.is_err() { break; }
            let Ok(mut packet) = serde_json::from_slice::<PickerUpdate>(&data) else {
                update(id, PickerUpdate::Unavailable)?;
                break;
            };
            match &mut packet {
                PickerUpdate::Windows(rows) => {
                    rows.truncate(MAX_WINDOWS);
                    rows.retain(|w| w.id != 0 && w.pid != 0 && w.title.len() <= 768);
                }
                PickerUpdate::Art(items) => {
                    items.truncate(protocol::app_window::MAX_WINDOW_ART);
                    for item in items { item.sanitize(); }
                }
                PickerUpdate::Catalog(apps) => {
                    apps.truncate(protocol::app_window::MAX_SCAN_APPS);
                    apps.retain(|app|app.validate());
                }
                PickerUpdate::Unavailable => {}
            }
            update(id, packet)?;
        }
    }
}
