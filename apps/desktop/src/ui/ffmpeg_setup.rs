use super::*;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Default)]
pub(super) struct Setup {
    checked: bool,
    open: bool,
    job: Option<Receiver<Result<PathBuf>>>,
    status: Option<Result<PathBuf, String>>,
}

impl Setup {
    pub(super) fn busy(&self) -> bool { self.job.is_some() }

    pub(super) fn tick(&mut self, ctx: &egui::Context, offer: bool) -> bool {
        if !self.checked {
            self.checked = true;
            self.open = offer && !admin::elevated() && service::find_ffmpeg().is_err();
        }
        let mut ready = false;
        if let Some(job) = &self.job {
            match job.try_recv() {
                Ok(result) => {
                    self.job = None;
                    ready = result.is_ok();
                    self.status = Some(result.map_err(|e| format!("{e:#}")));
                }
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    self.status = Some(Err("安装任务意外退出，请重试".into()));
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if self.open {
            egui::Modal::new("ffmpeg_install_offer".into()).show(ctx, |ui| {
                ui.set_width(370.);
                ui.heading("准备 FFmpeg");
                ui.label("Windows 远程桌面需要 FFmpeg 编解码。");
                if matches!(self.status, Some(Ok(_))) {
                    self.controls(ui);
                    if ui.button("完成").clicked() {
                        self.open = false;
                    }
                } else {
                    self.controls(ui);
                    if ui
                        .button(if self.job.is_some() {
                            "后台继续"
                        } else {
                            "暂不安装"
                        })
                        .clicked()
                    {
                        self.open = false;
                    }
                }
            });
        }
        ready
    }

    pub(super) fn controls(&mut self, ui: &mut egui::Ui) {
        match &self.status {
            Some(Ok(_)) => {
                ui.label("FFmpeg 已就绪，H.264 编码验证通过。");
            }
            Some(Err(error)) => {
                ui.label(error);
            }
            None => {}
        }
        if self.job.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在通过 WinGet 安装并验证 FFmpeg…");
            });
        } else if !matches!(self.status, Some(Ok(_))) && !admin::elevated() {
            ui.label(
                "同意后由 WinGet 安装 Gyan FFmpeg Essentials（GPL-3.0），仅用于当前 Windows 用户。",
            );
            ui.hyperlink_to("查看 FFmpeg 许可证", "https://www.ffmpeg.org/legal.html");
            if ui.button("同意并安装 FFmpeg").clicked() {
                self.start();
            }
        }
    }

    fn start(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.status = None;
        match std::thread::Builder::new()
            .name("ffmpeg-install".into())
            .spawn(move || {
                let _ = tx.send(service::install_ffmpeg_with_winget());
            }) {
            Ok(_) => self.job = Some(rx),
            Err(e) => self.status = Some(Err(format!("无法启动安装任务：{e}"))),
        }
    }
}
