//! 同じフレームの地形と写真を GPU 上で比較する。山名や確認用の線は後から重ねる。
use eframe::{
    egui,
    egui_wgpu::{self, RenderState, wgpu},
};

pub struct Pipeline(wgpu::RenderPipeline, wgpu::Buffer);

fn crop(image: egui::Rect, visible: egui::Rect) -> [f32; 4] {
    let origin = (visible.min - image.min) / image.size();
    let size = visible.size() / image.size();
    [origin.x, origin.y, size.x, size.y]
}

fn upload(queue: &wgpu::Queue, buffer: &wgpu::Buffer, crop: [f32; 4], mode: u32, opacity: u8) {
    let mut bytes = [0u8; 24];
    for (slot, value) in bytes.chunks_exact_mut(4).zip(crop) {
        slot.copy_from_slice(&value.to_ne_bytes());
    }
    bytes[16..20].copy_from_slice(&mode.to_ne_bytes());
    bytes[20..].copy_from_slice(&(f32::from(opacity) / 100.).to_ne_bytes());
    queue.write_buffer(buffer, 0, &bytes);
}

impl Pipeline {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        // egui の登録済みテクスチャとサンプラーをそのまま使う。
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("photo comparison"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&layout, &layout],
            push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("photo_compare.wgsl"));
        Self(
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("photo comparison"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: 24,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![0=>Float32x4,1=>Uint32,2=>Float32],
                    }],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                multiview: None,
                cache: None,
            }),
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("photo comparison crop"),
                size: 24,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        )
    }
}

pub fn draw(
    cache: &mut Option<Pipeline>,
    state: &RenderState,
    image: egui::Rect,
    rect: egui::Rect,
    photo: egui::TextureId,
    terrain: egui::TextureId,
    edges: bool,
    opacity: u8,
) -> Option<egui::PaintCallback> {
    if !image.is_positive() || !rect.is_positive() {
        return None;
    }
    let renderer = state.renderer.read();
    let photo = renderer.texture(&photo)?.bind_group.clone();
    let terrain = renderer.texture(&terrain)?.bind_group.clone();
    let pipeline = cache.get_or_insert_with(|| Pipeline::new(&state.device, state.target_format));
    let mode = u32::from(edges) | (u32::from(state.target_format.is_srgb()) << 1);
    upload(&state.queue, &pipeline.1, crop(image, rect), mode, opacity);
    Some(egui_wgpu::Callback::new_paint_callback(
        rect,
        Draw {
            pipeline: pipeline.0.clone(),
            photo,
            terrain,
            parameters: pipeline.1.clone(),
        },
    ))
}

struct Draw {
    pipeline: wgpu::RenderPipeline,
    photo: wgpu::BindGroup,
    terrain: wgpu::BindGroup,
    parameters: wgpu::Buffer,
}

impl egui_wgpu::CallbackTrait for Draw {
    fn paint(
        &self,
        _: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _: &egui_wgpu::CallbackResources,
    ) {
        self.render(pass);
    }
}

impl Draw {
    fn render(&self, pass: &mut wgpu::RenderPass<'static>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.photo, &[]);
        pass.set_bind_group(1, &self.terrain, &[]);
        pass.set_vertex_buffer(0, self.parameters.slice(..));
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::util::DeviceExt;

    #[test]
    #[ignore = "GPU で写真と地形の輪郭と差分を検査する"]
    fn gpu_photo_comparison() {
        let instance = wgpu::Instance::default();
        let adapter =
            pollster::block_on(instance.request_adapter(&Default::default())).expect("GPU");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default(), None)).unwrap();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer = egui_wgpu::Renderer::new(&device, format, None, 1, false);
        let pipeline = Pipeline::new(&device, format);
        let size = wgpu::Extent3d {
            width: 32,
            height: 1,
            depth_or_array_layers: 1,
        };
        let mut input = |at: usize| {
            let data: Vec<_> = (0..32)
                .flat_map(|x| {
                    if at == 6 && x == 3 {
                        [43, 129, 201, 255]
                    } else if x >= at && x < 24 {
                        [255u8; 4]
                    } else {
                        [0, 0, 0, 255]
                    }
                })
                .collect();
            let texture = device.create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &data,
            );
            let id = renderer.register_native_texture(
                &device,
                &texture.create_view(&Default::default()),
                wgpu::FilterMode::Linear,
            );
            renderer.texture(&id).unwrap().bind_group.clone()
        };
        let draw = Draw {
            pipeline: pipeline.0,
            photo: input(6),
            terrain: input(14),
            parameters: pipeline.1,
        };
        for (mode, cropped, opacity) in [
            (0, false, 50),
            (1, false, 50),
            (0, true, 50),
            (1, true, 50),
            (0, false, 0),
            (0, false, 25),
            (0, false, 75),
            (0, false, 100),
            (1, false, 0),
            (1, false, 25),
            (1, false, 75),
            (1, false, 100),
        ] {
            let window = if cropped {
                [0.25, 0., 0.5, 1.]
            } else {
                [0., 0., 1., 1.]
            };
            upload(&queue, &draw.parameters, window, mode, opacity);
            let target = device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let readback = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 256,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &target.create_view(&Default::default()),
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color {
                                    r: 0.,
                                    g: 0.,
                                    b: 0.5,
                                    a: 1.,
                                }),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    })
                    .forget_lifetime();
                draw.render(&mut pass);
            }
            encoder.copy_texture_to_buffer(
                target.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: None,
                    },
                },
                size,
            );
            queue.submit([encoder.finish()]);
            let slice = readback.slice(..);
            let (send, recv) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                send.send(result).unwrap()
            });
            device.poll(wgpu::Maintain::Wait);
            recv.recv().unwrap().unwrap();
            let bytes = slice.get_mapped_range();

            let pixel = |x: usize| &bytes[x * 4..x * 4 + 3];
            if mode == 1 {
                // 地形の線がない場所では写真の色も写真だけにある輪郭も変わらない。
                if !cropped {
                    assert_eq!(pixel(3), [43, 129, 201]);
                    assert_eq!(pixel(5), [0; 3]);
                }
                assert_eq!(pixel(6), [255; 3]);
                assert_eq!(pixel(10), [255; 3]);
                let red = ((f32::from(opacity) / 100.).powi(2) * 255.).round() as u8;
                assert!(pixel(14)[0].abs_diff(red) <= 1);
                assert_eq!(&pixel(14)[1..], [255; 2]);
                if !cropped {
                    assert_eq!(pixel(24)[0], 0);
                    assert!(pixel(24)[1].abs_diff(255 - red) <= 1);
                }
            } else if opacity != 50 {
                // 10 番目の画素は写真が白、地形が黒。18 番目は両方白。
                let amount = (f32::from(opacity) / 50. - 1.).abs();
                let expected = 1. - amount + if opacity > 50 { amount } else { 0. };
                assert!(pixel(10)[0].abs_diff((expected * 255.).round() as u8) <= 1);
                if opacity == 0 || opacity == 100 {
                    assert_eq!(pixel(18), [255; 3]);
                }
            } else if cropped {
                assert_eq!(pixel(3), [255; 3]);
                assert_eq!(pixel(26), [255; 3]);
            } else {
                assert_eq!(pixel(10), [255; 3]);
                assert_eq!(pixel(18), [0; 3]);
            }
        }
    }
}
