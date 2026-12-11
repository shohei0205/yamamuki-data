use eframe::{
    egui::{self, Pos2, Rect},
    egui_wgpu::{self, RenderState, wgpu},
};
use wgpu::util::DeviceExt;

use yamamuki_terrain_view::direct_material::{GSI_RELIEF, elevation_shader};

pub(crate) fn relief_legend(ui: &mut egui::Ui) {
    ui.collapsing("色別標高の凡例", |ui| {
        ui.horizontal_wrapped(|ui| {
            for (height, [r, g, b]) in GSI_RELIEF {
                if matches!(height, 0 | 100 | 300 | 1000 | 2000 | 3000 | 4000) {
                    ui.colored_label(egui::Color32::from_rgb(r, g, b), "■");
                    ui.label(format!("{height} m"));
                }
            }
        });
        ui.hyperlink_to(
            "国土地理院の凡例",
            "https://cyberjapandata.gsi.go.jp/legend/Relief_hanrei.png",
        );
    });
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture_layout: wgpu::BindGroupLayout,
    settings_layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    shade_pipeline: wgpu::RenderPipeline,
    srgb: bool,
}

#[derive(Clone)]
pub struct Texture {
    pub view: wgpu::TextureView,
    binding: wgpu::BindGroup,
}

impl Renderer {
    pub fn new(state: &RenderState) -> Self {
        Self::for_target(&state.device, &state.queue, state.target_format)
    }

    fn for_target(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let binding = |ty| wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("elevation texture"),
            entries: &[binding(wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            })],
        });
        let settings_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("elevation settings"),
            entries: &[binding(wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(32),
            })],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("elevation"),
            bind_group_layouts: &[&texture_layout, &settings_layout],
            push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("elevation"),
            source: wgpu::ShaderSource::Wgsl(
                format!("{}\n{}", include_str!("elevation.wgsl"), elevation_shader()).into(),
            ),
        });
        let pipeline = |entry, blend, write_mask| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("elevation"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: 16,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2],
                    }],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend),
                        write_mask,
                    })],
                }),
                multiview: None,
                cache: None,
            })
        };
        Self {
            device: device.clone(),
            queue: queue.clone(),
            texture_layout,
            settings_layout,
            pipeline: pipeline(
                "fragment",
                wgpu::BlendState::ALPHA_BLENDING,
                wgpu::ColorWrites::ALL,
            ),
            shade_pipeline: pipeline(
                "shade",
                wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::Dst,
                        dst_factor: wgpu::BlendFactor::Src,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent::REPLACE,
                },
                wgpu::ColorWrites::COLOR,
            ),
            srgb: format.is_srgb(),
        }
    }

    pub fn upload(&self, side: u32, values: &[u8]) -> Texture {
        let size = wgpu::Extent3d {
            width: side,
            height: side,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("elevation values"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            values,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(side),
                rows_per_image: None,
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        let binding = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("elevation tile"),
            layout: &self.texture_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        Texture { view, binding }
    }

    pub fn paint(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        tiles: Vec<([Pos2; 4], Texture)>,
        settings: [f32; 7],
        multiply: bool,
    ) {
        if tiles.is_empty() || !rect.is_positive() {
            return;
        }
        painter.add(egui_wgpu::Callback::new_paint_callback(
            rect,
            self.draw(rect, tiles, settings, multiply),
        ));
    }

    fn draw(
        &self,
        rect: Rect,
        tiles: Vec<([Pos2; 4], Texture)>,
        settings: [f32; 7],
        multiply: bool,
    ) -> Draw {
        let data: Vec<_> = settings
            .into_iter()
            .chain([if self.srgb { 1. } else { 0. }])
            .flat_map(f32::to_le_bytes)
            .collect();
        let uniform = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("elevation settings"),
                contents: &data,
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let settings = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("elevation settings"),
            layout: &self.settings_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        let mut vertices = Vec::with_capacity(tiles.len() * 96);
        let mut textures = Vec::with_capacity(tiles.len());
        for (corners, texture) in tiles {
            let uv = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]];
            for i in [0, 1, 2, 0, 2, 3] {
                let x = 2. * (corners[i].x - rect.left()) / rect.width() - 1.;
                let y = 1. - 2. * (corners[i].y - rect.top()) / rect.height();
                vertices.extend(
                    [x, y, uv[i][0], uv[i][1]]
                        .into_iter()
                        .flat_map(f32::to_le_bytes),
                );
            }
            textures.push(texture.binding);
        }
        let vertices = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("elevation map quads"),
                contents: &vertices,
                usage: wgpu::BufferUsages::VERTEX,
            });
        Draw {
            vertices,
            textures,
            settings,
            pipeline: if multiply {
                &self.shade_pipeline
            } else {
                &self.pipeline
            }
            .clone(),
        }
    }
}

struct Draw {
    vertices: wgpu::Buffer,
    textures: Vec<wgpu::BindGroup>,
    settings: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
}

impl egui_wgpu::CallbackTrait for Draw {
    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _resources: &egui_wgpu::CallbackResources,
    ) {
        self.draw(pass);
    }
}

impl Draw {
    fn draw(&self, pass: &mut wgpu::RenderPass<'static>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(1, &self.settings, &[]);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        for (index, texture) in self.textures.iter().enumerate() {
            pass.set_bind_group(0, texture, &[]);
            let start = index as u32 * 6;
            pass.draw(start..start + 6, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "GPUの描画結果を読み戻して確認する"]
    fn renders_webp_bands_with_transparent_nodata() {
        let mut samples = [255; 64];
        for row in samples.chunks_exact_mut(8) {
            row.copy_from_slice(&[0, 0, 2, 6, 22, 255, 255, 255]);
        }
        assert_eq!(
            render(&samples, [4, 1], [25., -50., 1., 0., 0., 0., 120.]),
            [
                45, 180, 180, 255, 113, 180, 45, 255, 180, 144, 45, 255, 0, 0, 0, 0
            ]
        );
    }

    #[test]
    #[ignore = "GPUの描画結果を読み戻して確認する"]
    fn gsi_relief_interpolates_colors_and_clamps_high_elevations() {
        let mut samples = [0; 64];
        for row in samples.chunks_exact_mut(8) {
            row.copy_from_slice(&[1, 1, 1, 8, 162, 222, 222, 222]);
        }
        assert_eq!(
            render(&samples, [4, 1], [25., -50., 1., 0., 0., 0., 120.]),
            [
                45, 99, 180, 255, 133, 180, 45, 255, 104, 38, 9, 255, 104, 38, 9, 255
            ]
        );
    }

    #[test]
    #[ignore = "富士山頂付近の高さによる色の差を GPU で確認する"]
    fn relief_distinguishes_the_summit_from_upper_slopes() {
        let samples = [142, 142, 142, 144, 150, 153, 153, 153].repeat(8);
        let pixels = render(&samples, [4, 1], [25., -50., 1., 0., 0., 0., 120.]);
        let red: Vec<_> = pixels.chunks_exact(4).map(|pixel| pixel[0]).collect();
        assert!(red.windows(2).all(|pair| pair[0] > pair[1]), "{red:?}");
        assert!(red[0] - red[3] >= 20);
    }

    #[test]
    #[ignore = "GPUの描画結果を読み戻して確認する"]
    fn webp_contours_do_not_speckle_at_quantized_plateaus() {
        let mut samples = [0; 64];
        for row in samples.chunks_exact_mut(8) {
            // 1,000 m の平坦部が 975 m の面に接する。
            row.copy_from_slice(&[42, 42, 42, 42, 41, 41, 41, 41]);
        }
        let [width, height] = [1031, 41];
        let image = render(
            &samples,
            [width, height],
            [25., -50., 0., 100., 0., 0., 120.],
        );
        for row in image.chunks_exact(width as usize * 4) {
            let ink: Vec<_> = row
                .chunks_exact(4)
                .enumerate()
                .filter_map(|(x, rgba)| (rgba[3] != 0).then_some(x))
                .collect();
            assert!(
                !ink.is_empty() && ink.len() <= 4,
                "等高線の外に画素がある: {ink:?}"
            );
            assert!(ink.iter().all(|&x| (450..=475).contains(&x)), "{ink:?}");
        }
    }

    #[test]
    #[ignore = "GPUの描画結果を読み戻して確認する"]
    fn hillshade_changes_with_slope_and_keeps_flat_values_uniform() {
        let mut samples = [0; 64];
        for row in samples.chunks_exact_mut(8) {
            row.copy_from_slice(&[2, 2, 2, 2, 18, 18, 18, 18]);
        }
        let shaded = render(&samples, [32, 4], [25., -50., 0., 0., 25., 0.7, 120.]);
        let row = &shaded[..128];
        assert!(
            row.chunks_exact(4)
                .all(|rgba| rgba[3] > 0 && rgba[0] == rgba[1] && rgba[1] == rgba[2])
        );
        assert_ne!(row[0], row[64]);
        assert_eq!(row[0], row[124]);
    }

    #[test]
    #[ignore = "拡大時の陰影の平滑化をGPUで確認する"]
    fn enlarged_hillshade_reduces_quantized_stair_steps() {
        let row: Vec<_> = (0..34).map(|x| 2 + x / 8).collect();
        let samples = row.repeat(34);
        let settings = [25., -50., 0., 0., 15., 1., 120.];
        let range = |height, blur_meters| {
            let mut settings = settings;
            settings[6] = blur_meters;
            let image = render(&samples, [256, height], settings);
            let row = (height as usize / 2) * 256 * 4;
            let values: Vec<_> = image[row..row + 256 * 4]
                .chunks_exact(4)
                .skip(64)
                .take(128)
                .map(|pixel| pixel[0])
                .collect();
            values.iter().max().unwrap() - values.iter().min().unwrap()
        };
        let ordinary = range(16, 120.);
        let fixed_high_lod = range(38, 120.);
        let moderately_enlarged = range(80, 120.);
        let enlarged = range(256, 120.);
        assert_eq!(range(256, 0.), ordinary);
        assert!(range(256, 180.) < enlarged);
        assert!(
            2 * u16::from(enlarged) < u16::from(ordinary),
            "階段の明暗差が残っている: {ordinary} → {enlarged}"
        );
        assert!(
            moderately_enlarged.abs_diff(enlarged) <= 1,
            "倍率によって段差の明暗差が戻った: {enlarged} → {moderately_enlarged}"
        );
        assert!(
            fixed_high_lod.abs_diff(enlarged) <= 1,
            "固定 LOD で段差の明暗差が戻った: {enlarged} → {fixed_high_lod}"
        );
    }

    #[test]
    #[ignore = "LOD 前後の陰影を GPU で比較する"]
    fn hillshade_keeps_the_same_ground_radius_across_levels() {
        let render_step = |source_side, meters_per_pixel| {
            let row: Vec<_> = (0..source_side)
                .map(|x| if x < source_side / 2 { 2 } else { 5 })
                .collect();
            render(
                &row.repeat(source_side),
                [128, 64],
                [25., -50., 0., 0., meters_per_pixel, 1., 120.],
            )
        };
        let fine = render_step(34, 15.);
        let coarse = render_step(18, 30.);
        let row = 32 * 128 * 4;
        for x in 48..80 {
            let red = row + x * 4;
            assert!(
                fine[red].abs_diff(coarse[red]) <= 3,
                "x={x}: {} → {}",
                fine[red],
                coarse[red]
            );
        }
    }

    #[test]
    #[ignore = "GPUの描画結果を読み戻して確認する"]
    fn hillshade_preserves_forest_hue_and_respects_strength() {
        let row: Vec<_> = (0..26).map(|x| if x < 13 { 2 } else { 18 }).collect();
        let samples = row.repeat(26);
        let forest = wgpu::Color {
            r: 0.30,
            g: 0.50,
            b: 0.20,
            a: 1.,
        };
        let render_strength = |strength| {
            render_on(
                &samples,
                [48, 24],
                [25., -50., 0., 0., 400., strength, 120.],
                Some(forest),
            )
        };
        let neutral = render_strength(0.);
        let weak = render_strength(0.25);
        let strong = render_strength(1.);
        let center = 24 * 4;
        assert!(
            neutral[center..center + 4]
                .iter()
                .zip([77, 128, 51, 255])
                .all(|(actual, expected)| actual.abs_diff(expected) <= 1)
        );
        assert_eq!(&strong[..4], &neutral[..4]);
        assert!(neutral[center + 1] < weak[center + 1] && weak[center + 1] < strong[center + 1]);
        assert!(strong[center + 1] > strong[center] && strong[center] > strong[center + 2]);
        assert_eq!(strong[center + 3], 255);
    }

    #[test]
    #[ignore = "GPUの描画結果を読み戻して確認する"]
    fn diagonal_contour_stays_connected_and_smooth_when_enlarged() {
        let mut samples = [0; 64];
        for (y, row) in samples.chunks_exact_mut(8).enumerate() {
            for (x, code) in row.iter_mut().enumerate() {
                *code = if x <= y { 46 } else { 45 };
            }
        }
        let width = 512;
        let image = render(
            &samples,
            [width, width],
            [25., -50., 0., 100., 0., 0., 120.],
        );
        let mut previous = None;
        let mut increments = Vec::new();
        for (y, row) in image
            .chunks_exact(width as usize * 4)
            .enumerate()
            .skip(32)
            .take(352)
        {
            let ink: Vec<_> = row
                .chunks_exact(4)
                .enumerate()
                .filter(|(_, rgba)| rgba[3] >= 32)
                .collect();
            assert!(
                !ink.is_empty() && ink.len() <= 4,
                "等高線が途切れるか太すぎる: y={y}, {ink:?}"
            );
            let weight: f32 = ink.iter().map(|(_, rgba)| f32::from(rgba[3])).sum();
            let center: f32 = ink
                .iter()
                .map(|(x, rgba)| *x as f32 * f32::from(rgba[3]))
                .sum::<f32>()
                / weight;
            if let Some(previous) = previous {
                increments.push(center - previous);
            }
            previous = Some(center);
        }
        assert!(
            increments
                .iter()
                .all(|&delta| (-0.05..2.5).contains(&delta))
        );
        assert!(increments.iter().filter(|&&delta| delta > 0.25).count() > 320);
    }

    #[test]
    #[ignore = "富士山頂付近の等高線をGPUで確認する"]
    fn fuji_3700_contour_survives_at_overview_and_close_range() {
        // スナップショットの富士山周辺から切り出した z8 の標高コード。
        let samples = [
            125, 131, 136, 139, 143, 144, 140, 136, 128, 134, 139, 144, 148, 147, 144, 141, 130,
            136, 142, 147, 151, 150, 149, 144, 126, 132, 141, 148, 149, 145, 150, 146, 126, 134,
            142, 149, 150, 148, 150, 145, 128, 135, 141, 147, 149, 149, 147, 143, 125, 132, 137,
            142, 144, 144, 142, 139, 123, 128, 133, 136, 138, 139, 137, 135,
        ];
        for size in [4, 48] {
            // 変換の基準標高をずらし、3,700 m より下の等高線を描かずに検査する。
            let pixels = render(
                &samples,
                [size, size],
                [25., -3650., 0., 100., 0., 0., 120.],
            );
            assert!(
                pixels.chunks_exact(4).any(|pixel| pixel[3] >= 32),
                "3,700 m の等高線が見えない: {size}"
            );
        }
    }

    fn render(samples: &[u8], size: [u32; 2], settings: [f32; 7]) -> Vec<u8> {
        render_on(samples, size, settings, None)
    }

    fn render_on(
        samples: &[u8],
        [width, height]: [u32; 2],
        settings: [f32; 7],
        base: Option<wgpu::Color>,
    ) -> Vec<u8> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default(), None)).unwrap();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let renderer = Renderer::for_target(&device, &queue, format);
        let source_side = samples.len().isqrt();
        let extra = crate::elevation::RASTER_HALO - 2;
        let padded_side = source_side + 2 * extra;
        let padded: Vec<_> = (0..padded_side)
            .flat_map(|y| {
                (0..padded_side).map(move |x| {
                    let y = y.saturating_sub(extra).min(source_side - 1);
                    let x = x.saturating_sub(extra).min(source_side - 1);
                    samples[y * source_side + x]
                })
            })
            .collect();
        let texture = renderer.upload(padded_side as u32, &padded);
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(width as f32, height as f32));
        let draw = renderer.draw(
            rect,
            vec![(
                [
                    rect.left_top(),
                    rect.right_top(),
                    rect.right_bottom(),
                    rect.left_bottom(),
                ],
                texture,
            )],
            settings,
            base.is_some(),
        );
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let stride = (width * 4).next_multiple_of(256);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride) * u64::from(height),
            mapped_at_creation: false,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let view = target.create_view(&Default::default());
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(base.unwrap_or(wgpu::Color::TRANSPARENT)),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            draw.draw(&mut pass);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            size,
        );
        queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (send, receive) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            send.send(result).unwrap()
        });
        device.poll(wgpu::Maintain::Wait);
        receive.recv().unwrap().unwrap();
        slice
            .get_mapped_range()
            .chunks_exact(stride as usize)
            .flat_map(|row| row[..width as usize * 4].iter().copied())
            .collect()
    }
}
