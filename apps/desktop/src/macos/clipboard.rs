use super::*;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardAccessBehavior, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF,
};
use objc2_foundation::{NSData, NSString};

#[derive(Clone)]
pub(super) enum Pasteboard {
    General,
    Private(String),
}

impl Pasteboard {
    // Resolve the board on the calling worker. Never move AppKit objects
    // between the QUIC runtime and the blocking pool.
    fn with<T>(&self, f: impl FnOnce(&NSPasteboard) -> T) -> T {
        autoreleasepool(|_| {
            let board = match self {
                Self::General => NSPasteboard::generalPasteboard(),
                Self::Private(name) => NSPasteboard::pasteboardWithName(&NSString::from_str(name)),
            };
            f(&board)
        })
    }
    fn private() -> Self {
        autoreleasepool(|_| {
            Self::Private(NSPasteboard::pasteboardWithUniqueName().name().to_string())
        })
    }
    fn release(&self) {
        if matches!(self, Self::Private(_)) {
            self.with(|board| unsafe {
                let _: () = objc2::msg_send![board, releaseGlobally];
            });
        }
    }
}

impl Board for Pasteboard {
    fn media(&self) -> bool {
        self.with(|board| board.types().is_some_and(|types| {
            types.containsObject(&NSString::from_str("public.file-url"))
                || types.containsObject(unsafe { NSPasteboardTypePNG })
                || types.containsObject(unsafe { NSPasteboardTypeTIFF })
        }))
    }
    fn count(&self) -> u32 {
        self.with(|board| board.changeCount() as u32)
    }
    fn read(&self, flags: u8) -> Result<(u8, Vec<u8>)> {
        self.with(|board| {
            if objc2::available!(macos = 15.4)
                && board.accessBehavior() == NSPasteboardAccessBehavior::AlwaysDeny
            {
                anyhow::bail!("读取失败，请在系统设置中允许 GDesk 从其他应用粘贴");
            }
            let types = board.types().context("读取失败，请检查粘贴权限")?;
            let has = |ty: &NSString| types.containsObject(ty);
            if flags & IMAGE != 0 {
                if has(unsafe { NSPasteboardTypePNG })
                    && let Some(data) = board.dataForType(unsafe { NSPasteboardTypePNG })
                {
                    anyhow::ensure!(data.len() <= MAX, "图像超过 32 MiB");
                    let bytes = data.to_vec();
                    let decoder = image::codecs::png::PngDecoder::new(Cursor::new(bytes.as_slice()))?;
                    let (w, h) = decoder.dimensions();
                    anyhow::ensure!(w as u64 * h as u64 <= PIXELS, "图像尺寸过大");
                    if matches!(decoder.color_type(), image::ColorType::Rgb8 | image::ColorType::Rgba8) {
                        // The receiver validates the full image. Keep native PNG bytes intact.
                        return Ok((IMAGE, bytes));
                    }
                    let pixels = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
                    return Ok((IMAGE, encode(arboard::ImageData {
                        width: w as _, height: h as _, bytes: pixels.into_raw().into(),
                    })?));
                }
                if matches!(self, Self::General) && has(unsafe { NSPasteboardTypeTIFF }) {
                    return Ok((
                        IMAGE,
                        encode(
                            arboard::Clipboard::new()?
                                .get_image()
                                .context("读取 TIFF 失败，请检查粘贴权限")?,
                        )?,
                    ));
                }
            }
            if flags & TEXT != 0 && has(unsafe { NSPasteboardTypeString }) {
                let text = board
                    .stringForType(unsafe { NSPasteboardTypeString })
                    .context("读取文本失败，请检查粘贴权限")?;
                return Ok((TEXT, text.to_string().into_bytes()));
            }
            anyhow::bail!("剪贴板为空或格式不支持，请复制已启用的文本或图片")
        })
    }
    fn write(&self, kind: u8, data: Vec<u8>) -> Result<u32> {
        self.with(|board| {
            // Validate before clearing. Publish concrete data, with no lazy
            // provider that needs a worker's run loop after it has returned.
            let ok = match kind {
                TEXT => {
                    let text = NSString::from_str(std::str::from_utf8(&data)?);
                    board.clearContents();
                    board.setString_forType(&text, unsafe { NSPasteboardTypeString })
                }
                IMAGE => {
                    decode(&data)?;
                    let png = NSData::with_bytes(&data);
                    board.clearContents();
                    board.setData_forType(Some(&png), unsafe { NSPasteboardTypePNG })
                }
                _ => anyhow::bail!("无效格式"),
            };
            anyhow::ensure!(ok, "系统剪贴板拒绝写入");
            Ok(board.changeCount() as u32)
        })
    }
    fn test(&self) -> String {
        probe()
    }
}

pub(super) fn test_write() -> Result<()> {
    let board = Pasteboard::private();
    let result = (|| {
        board.write(TEXT, b"UDPHole".to_vec())?;
        anyhow::ensure!(board.read(TEXT)?.1 == b"UDPHole");
        Ok(())
    })();
    board.release();
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_pasteboards_over_quic() -> Result<()> {
    use tokio::time::{sleep, timeout};
    let (_a, _b, c, d) = crate::tests::pair().await?;
    let viewer = Pasteboard::private();
    let host = Pasteboard::private();
    let p = PanelRef::default();
    let h = PanelRef::default();
    p.lock().unwrap().enhanced = true;
    h.lock().unwrap().enhanced = true;
    let check = async {
        let png = encode(arboard::ImageData {
            width: 1,
            height: 1,
            bytes: vec![20, 30, 40, 255].into(),
        })?;
        for auto in [false, true] {
            if auto {
                p.lock().unwrap().clipboard = TEXT | IMAGE;
                sleep(Duration::from_millis(800)).await;
            }
            for (src, dst, op) in [
                (&viewer, &host, Request::Send),
                (&host, &viewer, Request::Fetch),
            ] {
                for (kind, data) in [
                    (TEXT, "中文 🍎\nsecond line".as_bytes().to_vec()),
                    (IMAGE, png.clone()),
                ] {
                    let before = dst.count();
                    let n = src.write(kind, data.clone())?;
                    if !auto {
                        p.lock().unwrap().clip_request = Some(op);
                    }
                    timeout(Duration::from_secs(3), async {
                        while dst.count() == before {
                            sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .with_context(|| p.lock().unwrap().clip_status.clone())?;
                    assert_eq!(dst.read(kind)?.1, data);
                    assert_eq!(src.count(), n);
                }
            }
        }
        Ok(())
    };
    let result = tokio::select! {
        res=sync(viewer.clone(),&c,&p,true,false)=>res,
        res=sync(host.clone(),&d,&h,false,false)=>res,
        res=check=>res,
    };
    viewer.release();
    host.release();
    result
}

pub(super) fn has_media() -> bool {
    Pasteboard::General.media()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_copy_shortcut_fetches_image_on_private_pasteboards() -> Result<()> {
    let (_server, _client, c, d) = crate::tests::pair().await?;
    let viewer = Pasteboard::private();
    let host = Pasteboard::private();
    let p = PanelRef::default();
    let h = PanelRef::default();
    for item in [&p, &h] {
        let mut panel = item.lock().unwrap();
        panel.enhanced = true;
        panel.owner_desktop = true;
        panel.clip_bulk = true;
        panel.clip_copy.negotiated = true;
    }
    p.lock().unwrap().clip_lazy = true;
    p.lock().unwrap().clipboard = TEXT;
    let check = async {
        while !h.lock().unwrap().clip_bulk_remote {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let ticket = begin_remote_copy(&mut p.lock().unwrap(), viewer.count()).context("copy not queued")?;
        h.lock().unwrap().clip_copy.watch(ticket,host.count());
        let png=encode(arboard::ImageData {
            width:2, height:1, bytes:vec![230,10,20,255, 10,30,240,255].into()
        })?;
        host.write(IMAGE,png.clone())?;
        while p.lock().unwrap().clip_bulk_busy {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        anyhow::ensure!(viewer.read(IMAGE)?.1==png);
        anyhow::ensure!(p.lock().unwrap().clip_copy.already_remote(viewer.count()));
        Ok(())
    };
    let result = tokio::select! {
        r = sync(viewer.clone(),&c,&p,true,true) => r,
        r = sync(host.clone(),&d,&h,false,true) => r,
        r = tokio::time::timeout(Duration::from_secs(8),check) => r.map_err(anyhow::Error::from).and_then(|r|r),
    };
    host.release();
    viewer.release();
    result
}
