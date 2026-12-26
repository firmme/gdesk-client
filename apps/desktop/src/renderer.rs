//! NV12 stays packed until the final draw. One texture pair per desktop.
use eframe::{egui, egui_wgpu as ew};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use wgpu::*;
pub struct Frame {
    pub decoded_at: std::time::Instant,
    pub size: [usize; 2],
    pub source_size: Option<[u32; 2]>,
    pub data: Vec<u8>,
}
#[derive(Default)]
pub struct Surface {
    pub crop: Crop,
    pub pixel_exact: bool,
    pub pixel_pan: egui::Vec2,
    pub native_span: egui::Vec2,
    mapping: Option<(egui::Vec2,egui::Vec2)>,
    state: Option<Arc<Renderer>>,
    source_size: Option<[u32; 2]>,
    draws: Arc<AtomicU64>,
}
#[derive(Default, Clone, Copy)]
pub struct Crop {
    pub offset: egui::Vec2,
    extra: f32,
}
impl Crop {
    pub fn scale(self) -> f32 {
        1. + self.extra
    }
    pub fn map(self, uv: egui::Vec2) -> egui::Vec2 {
        self.offset + uv / self.scale()
    }
    pub fn pinch(&mut self, anchor: egui::Vec2, factor: f32) {
        let old = self.map(anchor);
        self.extra = (self.scale() * factor).clamp(1., 5.) - 1.;
        self.offset = (old - anchor / self.scale())
            .clamp(egui::Vec2::ZERO, egui::Vec2::splat(1. - 1. / self.scale()));
    }
}
struct Renderer {
    crop: Buffer,
    size: [usize; 2],
    pipeline: RenderPipeline,
    textures: [Texture; 2],
    // Keep the upload alive if egui discards a layout pass before prepare.
    pending: std::sync::Mutex<Option<Frame>>,
    spare: std::sync::Mutex<Option<Frame>>,
    group: BindGroup,
}
const SHADER: &str = r#"
@group(0) @binding(3) var<uniform> crop:vec4f;
@group(0) @binding(0) var luma:texture_2d<f32>;
@group(0) @binding(1) var chroma:texture_2d<f32>;
@group(0) @binding(2) var linear_filter:sampler;
struct Vertex { @builtin(position) pos:vec4f, @location(0) tc:vec2f }
@vertex fn vs(@builtin(vertex_index) i:u32)->Vertex{
 let p=vec2f(f32((i<<1u)&2u),f32(i&2u));
 return Vertex(vec4f(p*2.-1.,0.,1.),crop.xy+vec2f(p.x,1.-p.y)*crop.zw);
}
@fragment fn fs(v:Vertex)->@location(0) vec4f{
 let y=1.16438*(textureSample(luma,linear_filter,v.tc).r-16./255.);
 let uv=textureSample(chroma,linear_filter,v.tc).rg-vec2f(128./255.);
 return vec4f(y+1.79274*uv.y,y-.21325*uv.x-.53291*uv.y,y+2.11240*uv.x,1.);
}
"#;
impl Renderer {
    fn new(gpu: &ew::RenderState, size: [usize; 2]) -> Self {
        let d = &gpu.device;
        let shader = d.create_shader_module(ShaderModuleDescriptor {
            label: Some("NV12"),
            source: ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = d.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("NV12 BT.709"),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(gpu.target_format.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let textures = std::array::from_fn(|i| {
            d.create_texture(&TextureDescriptor {
                label: Some("NV12 plane"),
                size: Extent3d {
                    width: (size[0] >> i) as u32,
                    height: (size[1] >> i) as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: if i == 0 {
                    TextureFormat::R8Unorm
                } else {
                    TextureFormat::Rg8Unorm
                },
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[],
            })
        });
        let sampler = d.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let crop = d.create_buffer(&BufferDescriptor {
            label: Some("Local zoom"),
            size: 16,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = d.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 3,
                    resource: crop.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(
                        &textures[0].create_view(&Default::default()),
                    ),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(
                        &textures[1].create_view(&Default::default()),
                    ),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::Sampler(&sampler),
                },
            ],
        });
        Self {
            size,
            crop,
            pipeline,
            textures,
            pending: Default::default(),
            spare: Default::default(),
            group,
        }
    }
}
struct Draw {
    uv_origin:egui::Vec2,
    uv_span:egui::Vec2,
    renderer: Arc<Renderer>,
    uploaded: std::sync::Mutex<Option<std::time::Instant>>,
    draws: Arc<AtomicU64>,
}
impl ew::CallbackTrait for Draw {
    fn prepare(
        &self,
        _: &Device,
        q: &Queue,
        _: &ew::ScreenDescriptor,
        _: &mut CommandEncoder,
        _: &mut ew::CallbackResources,
    ) -> Vec<CommandBuffer> {
        let params = [
            self.uv_origin.x,
            self.uv_origin.y,
            self.uv_span.x,
            self.uv_span.y,
        ];
        q.write_buffer(
            &self.renderer.crop,
            0,
            params.map(f32::to_ne_bytes).as_flattened(),
        );
        if let Some(f) = self.renderer.pending.lock().unwrap().take() {
            let [w, h] = f.size;
            let (y, uv) = f.data.split_at(w * h);
            for (t, plane) in self.renderer.textures.iter().zip([y, uv]) {
                q.write_texture(
                    t.as_image_copy(),
                    plane,
                    TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w as u32),
                        rows_per_image: None,
                    },
                    t.size(),
                );
            }
            // write_texture has copied both planes. Return the allocation to the decoder.
            *self.uploaded.lock().unwrap() = Some(f.decoded_at);
            *self.renderer.spare.lock().unwrap() = Some(f);
        }
        Vec::new()
    }
    fn paint(
        &self,
        _: egui::PaintCallbackInfo,
        pass: &mut RenderPass<'static>,
        _: &ew::CallbackResources,
    ) {
        pass.set_pipeline(&self.renderer.pipeline);
        pass.set_bind_group(0, &self.renderer.group, &[]);
        pass.draw(0..3, 0..1);
        if let Some(_decoded_at) = self.uploaded.lock().unwrap().take() {
            self.draws.fetch_add(1, Ordering::Relaxed);
            #[cfg(not(test))]
            crate::trace("draw", _decoded_at.elapsed().as_micros() as u64);
        }
    }
}
fn display_rect(canvas: egui::Rect, size: [usize; 2], source: Option<[u32; 2]>) -> egui::Rect {
    let source = source
        .map(|[w, h]| [w as usize, h as usize])
        .unwrap_or(size);
    let dim = egui::vec2(source[0].max(1) as f32, source[1].max(1) as f32);
    let fitted = dim * (canvas.size().max(egui::Vec2::ZERO) / dim).min_elem();
    egui::Rect::from_center_size(canvas.center(), fitted)
}

#[test]
fn source_aspect_is_centered_and_letterbox_is_outside_pointer_region() {
    let canvas = egui::Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(1000., 600.));
    let r = display_rect(canvas, [1920, 1080], Some([2560, 1600]));
    assert_eq!(r.size(), egui::vec2(960., 600.));
    assert_eq!(r.center(), canvas.center());
    assert!(!r.contains(egui::pos2(10., 300.)));
    assert_eq!((r.center() - r.min) / r.size(), egui::vec2(0.5, 0.5));
    let portrait = display_rect(canvas, [1920, 1080], Some([1080, 1920]));
    assert_eq!(portrait.size(), egui::vec2(337.5, 600.));
    let fallback = display_rect(canvas, [1920, 1080], None);
    assert!((fallback.width() / fallback.height() - 16. / 9.).abs() < 1e-5);
}

// Map coded pixels to the monitor's physical pixels. Oversized images
// are cropped at the viewport, never rescaled to fit in pixel-exact mode.
fn pixel_rect(canvas:egui::Rect,size:[usize;2],ppp:f32)->(egui::Rect,egui::Vec2){
    let native=egui::vec2(size[0].max(1) as f32,size[1].max(1) as f32)/ppp.max(0.01);
    let visible=native.min(canvas.size().max(egui::Vec2::ZERO));
    (egui::Rect::from_center_size(canvas.center(),visible),visible/native)
}
#[test]
fn native_pixels_preserve_physical_scale_at_mixed_dpi(){
    let canvas=egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(800.,600.));
    let (rect,span)=pixel_rect(canvas,[1920,1080],2.);
    assert_eq!(rect.size(),egui::vec2(800.,540.));assert!((span.x-800./960.).abs()<1e-6);assert_eq!(span.y,1.);
    let (rect,span)=pixel_rect(canvas,[640,360],2.);assert_eq!(rect.size(),egui::vec2(320.,180.));assert_eq!(span,egui::Vec2::ONE);
}
impl Surface {
    pub fn set_pixel_exact(&mut self,value:bool){
        if self.pixel_exact!=value{self.pixel_exact=value;self.pixel_pan=egui::Vec2::splat(0.5);self.crop=Default::default();}
    }
    pub fn map_uv(&self,uv:egui::Vec2)->egui::Vec2{
        self.mapping.map(|(origin,span)|origin+uv*span).unwrap_or_else(||self.crop.map(uv))
    }
    pub fn take_spare(&self) -> Option<Frame> {
        self.state.as_ref()?.spare.lock().unwrap().take()
    }
    pub fn draws(&self) -> u64 {
        self.draws.load(Ordering::Relaxed)
    }
    pub fn paint(
        &mut self,
        ui: &mut egui::Ui,
        gpu: &ew::RenderState,
        image: Option<Frame>,
    ) -> Option<egui::Response> {
        if let Some(f) = &image
            && self.state.as_ref().is_none_or(|s| s.size != f.size)
        {
            self.state = Some(Arc::new(Renderer::new(gpu, f.size)));
        }
        let renderer = self.state.clone()?;
        if let Some(image) = image {
            self.source_size = image.source_size;
            *renderer.pending.lock().unwrap() = Some(image);
        }
        let (canvas, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
        let (rect,base_origin,base_span)=if self.pixel_exact {
            let (rect,span)=pixel_rect(canvas,renderer.size,ui.ctx().pixels_per_point());
            self.native_span=span;
            (rect,(egui::Vec2::ONE-span)*self.pixel_pan,span)
        } else {
            self.native_span=egui::Vec2::ONE;
            (display_rect(canvas,renderer.size,self.source_size),egui::Vec2::ZERO,egui::Vec2::ONE)
        };
        let uv_origin=base_origin+self.crop.offset*base_span;
        let uv_span=base_span/self.crop.scale();
        self.mapping=Some((uv_origin,uv_span));
        let response = ui.interact(
            rect,
            ui.id().with("remote-image"),
            egui::Sense::click_and_drag(),
        );
        ui.painter().add(ew::Callback::new_paint_callback(
            rect,
            Draw {
                uv_origin,uv_span,
                renderer,
                uploaded: Default::default(),
                draws: self.draws.clone(),
            },
        ));
        Some(response)
    }
}
