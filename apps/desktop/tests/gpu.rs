use eframe::egui;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
#[path = "../src/renderer.rs"]
mod renderer;
struct Test {
    surface: renderer::Surface,
    done: Arc<AtomicBool>,
    count: u32,
}
impl eframe::App for Test {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.count += 1;
        if let Some(image) = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        }) {
            let [w, h] = image.size;
            self.done.store(
                self.surface.draws() == 1
                    && self.surface.take_spare().is_some()
                    && image[(w / 2, h / 2)].to_array().iter().all(|x| *x > 245),
                Ordering::SeqCst,
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.count > 180 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            let mut data = vec![16; 64 * 64];
            for row in data.as_chunks_mut::<64>().0.iter_mut().take(32) {
                row[..32].fill(235);
            }
            if self.count == 1 {
                ctx.request_discard("Exercise a skipped first paint");
                self.surface.crop.pinch(egui::Vec2::ZERO, 2.);
            }
            data.extend(vec![128; 64 * 32]);
            self.surface
                .paint(
                    ui,
                    frame.wgpu_render_state().unwrap(),
                    (self.count == 1).then_some(renderer::Frame {
                        decoded_at: std::time::Instant::now(),
                        size: [64, 64],
                        source_size: None,
                        data,
                    }),
                )
                .unwrap();
        });
        if self.count == 2 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        ctx.request_repaint();
    }
}
fn main() {
    if std::env::var_os("UH_TEST_GPU").is_none() {
        return;
    }
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let opt = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([200., 200.]),
        ..Default::default()
    };
    eframe::run_native(
        "UDPHole GPU test",
        opt,
        Box::new(move |_| {
            Ok(Box::new(Test {
                surface: Default::default(),
                done: d,
                count: 0,
            }))
        }),
    )
    .unwrap();
    assert!(done.load(Ordering::SeqCst), "NV12 shader output mismatch");
    println!("GPU white reference passed");
}
